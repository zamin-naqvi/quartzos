//! selftest: end-to-end checks of the process, syscall, isolation and IPC
//! subsystems, run as an ordinary user process.
//!
//! Prints one PASS/FAIL line per check and a summary; exits with the number
//! of failures. Every line is also written to the kernel log so automated
//! runs can read results from the serial port.
//!
//! Helper modes used by the tests themselves:
//!   selftest child-shm     receive a shared-memory handle, verify, reply
//!   selftest child-echo    echo messages on the bootstrap channel
//!   selftest child-thr-ret     main returns 7 while a thread still sleeps
//!   selftest child-thr-last    main thread leaves first; last thread exits 9
//!   selftest child-thr-fault   a second thread dereferences null
//!   selftest child-thr-park    threads park on a futex forever (to be killed)

#![no_std]
#![no_main]

use libquartz::abi::{exit_kind, layout, nr, Error, ExitStatus, CHANNEL_QUEUE_DEPTH, MAX_HANDLES, MAX_MESSAGE};
use libquartz::ipc::Handle;
use libquartz::prelude::*;
use libquartz::sync::{futex_wait, futex_wake};
use libquartz::{bootstrap_raw, fs, mem, sys};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, Ordering};

extern crate alloc;

libquartz::entry!(main);

struct T {
    pass: u32,
    fail: u32,
}

impl T {
    fn check(&mut self, name: &str, ok: bool, detail: &str) {
        let line = if ok {
            self.pass += 1;
            format!("  \x1b[32mPASS\x1b[0m {name}\n")
        } else {
            self.fail += 1;
            format!("  \x1b[31mFAIL\x1b[0m {name}: {detail}\n")
        };
        print!("{line}");
        let log = if ok { format!("selftest: PASS {name}\n") } else { format!("selftest: FAIL {name}: {detail}\n") };
        process::debug_log(&log);
    }
    fn section(&self, s: &str) {
        println!("\x1b[1m{s}\x1b[0m");
    }
}

fn main(args: Args) -> i32 {
    match args.get(1) {
        Some("child-shm") => return child_shm(),
        Some("child-echo") => return child_echo(),
        Some("child-thr-ret") => return child_thr_ret(),
        Some("child-thr-last") => child_thr_last(),
        Some("child-thr-fault") => return child_thr_fault(),
        Some("child-thr-park") => return child_thr_park(),
        _ => {}
    }
    let t0 = process::clock_ms();
    let mut t = T { pass: 0, fail: 0 };
    println!("\x1b[1mQuartzOS self-test\x1b[0m (pid {})", process::getpid());
    syscalls(&mut t);
    memory(&mut t);
    isolation(&mut t);
    ipc(&mut t);
    processes(&mut t);
    abi_v2(&mut t);
    abi_v3(&mut t);
    let dt = process::clock_ms() - t0;
    let summary = format!("{} passed, {} failed ({} ms)", t.pass, t.fail, dt);
    if t.fail == 0 {
        println!("\x1b[32m{summary}\x1b[0m");
    } else {
        println!("\x1b[31m{summary}\x1b[0m");
    }
    process::debug_log(&format!("selftest: SUMMARY {summary}\n"));
    t.fail as i32
}

fn raw(n: u64, a: [u64; 5]) -> Result<u64, Error> {
    sys::check(unsafe { sys::syscall5(n, a[0], a[1], a[2], a[3], a[4]) })
}

// -------------------------------------------------------------------- ABI v2

fn abi_v2(t: &mut T) {
    use libquartz::abi::win;
    t.section("ABI v2: wait, files, windows");
    let v = process::sys_info().abi_version;
    t.check("SYS_INFO reports ABI v2 or later", v >= 2, &format!("got {v}"));

    // OBJECT_WAIT: timeout, then readiness, then the right index.
    if let (Ok((a, b)), Ok((c, d))) = (Channel::pair(), Channel::pair()) {
        let hs = [b.0.raw(), d.0.raw()];
        let t0 = process::clock_ms();
        let r = libquartz::ipc::wait(&hs, 40);
        let dt = process::clock_ms() - t0;
        t.check("OBJECT_WAIT times out", r == Err(Error::WouldBlock) && dt >= 40 && dt < 200, &format!("{r:?} after {dt} ms"));
        let _ = c.send(b"x");
        let r = libquartz::ipc::wait(&hs, 1000);
        t.check("OBJECT_WAIT reports the ready handle", r == Ok(1), &format!("{r:?}"));
        drop(a);
        let r = libquartz::ipc::wait(&hs[..1], 1000);
        t.check("OBJECT_WAIT wakes on peer close", r == Ok(0), &format!("{r:?}"));
        let r = libquartz::ipc::wait(&[], 0);
        t.check("OBJECT_WAIT with no handles -> InvalidArgument", r == Err(Error::InvalidArgument), &format!("{r:?}"));
    }

    // home/ filesystem
    let dir = format!("home/selftest-{}", process::getpid());
    let file = format!("{dir}/a.txt");
    let ok = fs::mkdir(&dir).is_ok()
        && fs::write(&file, b"hello").is_ok()
        && fs::append(&file, b" world").is_ok()
        && fs::read(&file).ok().as_deref() == Some(b"hello world".as_slice());
    t.check("home/: mkdir, write, append, read back", ok, "");
    let listed = fs::read_dir(&dir).iter().any(|e| e.name == "a.txt" && e.size == 11);
    t.check("home/: read_dir lists the file with its size", listed, "");
    let r = fs::write("bin/shell", b"x");
    t.check("writing outside home/ -> PermissionDenied", r == Err(Error::PermissionDenied), &format!("{r:?}"));
    let r = fs::write("home/../bin/x", b"x");
    t.check("path traversal rejected", r.is_err(), &format!("{r:?}"));
    let r = fs::write("home/no-such-dir/x", b"x");
    t.check("write into a missing folder -> NotFound", r == Err(Error::NotFound), &format!("{r:?}"));
    let ok = fs::delete(&dir).is_ok() && fs::read(&file).is_err() && fs::read_dir(&dir).is_empty();
    t.check("home/: deleting a folder removes its contents", ok, "");

    // Window protocol: open a window, get an id, receive settings, close.
    let w = (|| -> Result<bool, Error> {
        let ch = libquartz::ipc::connect(win::PORT)?;
        let shm = Shm::create(64 * 48 * 4)?;
        let mut m = Vec::new();
        for v in [win::CREATE, 64, 48, 0] {
            m.extend_from_slice(&v.to_le_bytes());
        }
        m.extend_from_slice(b"selftest");
        ch.send_with(&m, shm.0.dup()?)?;
        let mut b = [0u8; 256];
        let mut id = None;
        let mut got_settings = false;
        for _ in 0..4 {
            libquartz::ipc::wait(&[ch.0.raw()], 2000)?;
            let r = ch.try_recv(&mut b)?;
            match win::word(&b[..r.len], 0) {
                Some(win::CREATED) => id = win::word(&b[..r.len], 1),
                Some(win::SETTINGS) => got_settings = win::Settings::decode(&b[..r.len]).is_some(),
                _ => {}
            }
            if id.is_some() && got_settings {
                break;
            }
        }
        let id = id.ok_or(Error::NotFound)?;
        let mut close = Vec::new();
        close.extend_from_slice(&win::CLOSE.to_le_bytes());
        close.extend_from_slice(&id.to_le_bytes());
        ch.send(&close)?;
        Ok(got_settings)
    })();
    t.check("window protocol: create, settings broadcast, close", w == Ok(true), &format!("{w:?}"));
    // A window buffer smaller than the window must be refused (no reply).
    let bad = (|| -> Result<bool, Error> {
        let ch = libquartz::ipc::connect(win::PORT)?;
        let shm = Shm::create(4096)?;
        let mut m = Vec::new();
        for v in [win::CREATE, 400, 400, 0] {
            m.extend_from_slice(&v.to_le_bytes());
        }
        ch.send_with(&m, shm.0.dup()?)?;
        let mut b = [0u8; 256];
        let mut created = false;
        while libquartz::ipc::wait(&[ch.0.raw()], 300).is_ok() {
            if let Ok(r) = ch.try_recv(&mut b) {
                created |= win::word(&b[..r.len], 0) == Some(win::CREATED);
            } else {
                break;
            }
        }
        Ok(!created)
    })();
    t.check("window protocol: undersized buffer refused", bad == Ok(true), &format!("{bad:?}"));

    // Programs written in C and C++ (sdk/c) run on the same ABI.
    if fs::size("bin/chello").is_ok() {
        match run_quiet("chello", &["x", "y"]) {
            Ok((st, out)) => {
                t.check("C program: exit code = argc - 1", st.kind == exit_kind::EXITED && st.code == 2, &process::describe(&st));
                t.check("C program: printf, heap and files", out.contains("argv[2] = y") && out.contains("heap + sort: ok") && out.contains("file round trip: ok"), &out);
            }
            Err(e) => t.check("C program runs", false, e.name()),
        }
        match run_quiet("cxxdemo", &[]) {
            Ok((st, out)) => t.check(
                "C++ program: classes, virtuals, templates, lambdas, global ctors",
                st.code == 0 && out.contains("global constructor ran: yes") && out.contains("total area 34"),
                &out,
            ),
            Err(e) => t.check("C++ program runs", false, e.name()),
        }
        match run_quiet("cthreads", &[]) {
            Ok((st, out)) => t.check(
                "C program: threads, mutex and condition variable",
                st.code == 0 && out.contains("counter: ok 40000") && out.contains("condvar: ok 125250"),
                &out,
            ),
            Err(e) => t.check("C threads program runs", false, e.name()),
        }
    }
}

// ------------------------------------------------------------------ syscalls

fn syscalls(t: &mut T) {
    t.section("system calls");
    let info = process::sys_info();
    t.check("SYS_INFO reports ABI v1 or later", info.abi_version >= 1, &format!("got {}", info.abi_version));
    t.check("GETPID returns a pid", process::getpid() > 0, "pid 0");

    let a = process::clock_ms();
    process::sleep_ms(50);
    let b = process::clock_ms();
    t.check("SLEEP_MS sleeps at least the requested time", b - a >= 50, &format!("slept {} ms", b - a));
    t.check("SLEEP_MS does not oversleep (< 200 ms for 50)", b - a < 200, &format!("slept {} ms", b - a));

    let r = raw(999, [0; 5]);
    t.check("unknown syscall -> UnknownSyscall", r == Err(Error::UnknownSyscall), &format!("{r:?}"));

    let r = raw(nr::DEBUG_LOG, [0xffff_ffff_8000_0000, 16, 0, 0, 0]);
    t.check("kernel pointer rejected -> BadAddress", r == Err(Error::BadAddress), &format!("{r:?}"));
    let r = raw(nr::DEBUG_LOG, [0, 16, 0, 0, 0]);
    t.check("null pointer rejected -> BadAddress", r == Err(Error::BadAddress), &format!("{r:?}"));
    let r = raw(nr::DEBUG_LOG, [0x0000_7000_0000_0000, 16, 0, 0, 0]);
    t.check("unmapped pointer rejected -> BadAddress", r == Err(Error::BadAddress), &format!("{r:?}"));
    let r = raw(nr::DEBUG_LOG, [u64::MAX - 4, 16, 0, 0, 0]);
    t.check("overflowing range rejected", r == Err(Error::BadAddress), &format!("{r:?}"));

    // A kernel output into read-only memory (our own code) must be refused.
    let code = main as *const () as u64;
    let r = raw(nr::SYS_INFO, [code, 0, 0, 0, 0]);
    t.check("output to read-only page -> BadAddress", r == Err(Error::BadAddress), &format!("{r:?}"));

    let r = raw(nr::HANDLE_CLOSE, [9999, 0, 0, 0, 0]);
    t.check("closing a bogus handle -> BadHandle", r == Err(Error::BadHandle), &format!("{r:?}"));
    let r = raw(nr::HANDLE_CLOSE, [0, 0, 0, 0, 0]);
    t.check("handle 0 is never valid", r == Err(Error::BadHandle), &format!("{r:?}"));
}

// -------------------------------------------------------------------- memory

fn memory(t: &mut T) {
    t.section("memory");
    match mem::map(1 << 20) {
        Ok(m) => {
            for (i, b) in m.iter_mut().enumerate().step_by(4096) {
                *b = (i / 4096) as u8;
            }
            let ok = m.iter().step_by(4096).enumerate().all(|(i, &b)| b == i as u8) && m[1] == 0;
            t.check("VM_MAP 1 MiB: zeroed, writable", ok, "pattern mismatch");
            let r = unsafe { mem::unmap(m.as_mut_ptr(), 1 << 20) };
            t.check("VM_UNMAP releases it", r.is_ok(), &format!("{r:?}"));
        }
        Err(e) => t.check("VM_MAP 1 MiB", false, e.name()),
    }
    let r = raw(nr::VM_MAP, [0xffff_8000_0000_0000, 4096, 1, 0, 0]);
    t.check("VM_MAP into kernel space refused", r == Err(Error::InvalidArgument), &format!("{r:?}"));
    let r = raw(nr::VM_MAP, [layout::IMAGE_BASE, 4096, 1, 0, 0]);
    t.check("VM_MAP over the program image refused", r.is_err(), &format!("{r:?}"));
    let r = raw(nr::VM_UNMAP, [layout::IMAGE_BASE, 4096, 0, 0, 0]);
    t.check("VM_UNMAP of program code refused", r.is_err(), &format!("{r:?}"));

    // Heap growth past the first chunk.
    let v: Vec<u64> = (0..1_000_000u64).collect();
    let sum: u64 = v.iter().sum();
    t.check("heap grows to 8 MB (Vec of 1M u64)", sum == 999_999 * 1_000_000 / 2, "wrong sum");
    drop(v);

    let r = raw(nr::VM_MAP, [0, 512 * 1024 * 1024, 1, 0, 0]);
    t.check("oversized VM_MAP refused", r.is_err(), &format!("{r:?}"));
}

// ----------------------------------------------------------------- isolation

fn run_quiet(prog: &str, args: &[&str]) -> Result<(ExitStatus, String), Error> {
    let (mine, theirs) = Channel::pair()?;
    let pid = process::spawn(prog, args, Some(theirs.0))?;
    let st = process::wait(pid)?;
    let mut out = String::new();
    let mut buf = vec![0u8; MAX_MESSAGE];
    while let Ok(r) = mine.try_recv(&mut buf) {
        out.push_str(&String::from_utf8_lossy(&buf[..r.len]));
    }
    Ok((st, out))
}

fn isolation(t: &mut T) {
    t.section("isolation (each must kill only the faulting process)");
    let cases: [(&str, i32); 11] = [
        ("null", 14),
        ("kread", 14),
        ("kwrite", 14),
        ("wx", 14),
        ("priv", 13),
        ("cr3", 13),
        ("int", 13),
        ("io", 13),
        ("ud", 6),
        ("div", 0),
        ("stack", 14),
    ];
    for (mode, vector) in cases {
        let name = format!("fault {mode} -> exception {vector}");
        match run_quiet("fault", &[mode]) {
            Ok((st, _)) => t.check(
                &name,
                st.kind == exit_kind::FAULT && st.code == vector,
                &format!("got {}", process::describe(&st)),
            ),
            Err(e) => t.check(&name, false, e.name()),
        }
    }
    let alive = process::sys_info().uptime_ms > 0;
    t.check("kernel and this process survived all faults", alive, "");
}

// ----------------------------------------------------------------------- IPC

fn child_shm() -> i32 {
    // Bootstrap = channel. Receive a message carrying an shm handle.
    let ch = Channel(unsafe { Handle::from_raw(bootstrap_raw()) });
    let mut buf = [0u8; 64];
    let Ok(r) = ch.recv(&mut buf) else { return 10 };
    let Some(h) = r.handle else { return 11 };
    let shm = Shm(h);
    let Ok(mem) = shm.map() else { return 12 };
    if mem.len() < 8192 || mem[0] != 0xAB || mem[8191] != 0xCD {
        return 13;
    }
    mem[1] = 0x42; // reply through shared memory
    let _ = ch.send(b"done");
    let _ = ch.recv(&mut buf); // wait for parent to read
    0
}

fn child_echo() -> i32 {
    let ch = Channel(unsafe { Handle::from_raw(bootstrap_raw()) });
    let mut buf = vec![0u8; MAX_MESSAGE];
    loop {
        match ch.recv(&mut buf) {
            Ok(r) => {
                if &buf[..r.len] == b"stop" {
                    return 0;
                }
                if ch.send_all(&buf[..r.len]).is_err() {
                    return 3;
                }
            }
            Err(_) => return 0,
        }
    }
}

fn ipc(t: &mut T) {
    t.section("IPC");
    // Local channel semantics.
    match Channel::pair() {
        Ok((a, b)) => {
            let ok = a.send(b"hello").is_ok();
            let mut buf = [0u8; 16];
            let got = b.try_recv(&mut buf).map(|r| buf[..r.len] == *b"hello").unwrap_or(false);
            t.check("channel send/recv", ok && got, "mismatch");
            let r = b.try_recv(&mut buf).err();
            t.check("empty channel -> WouldBlock", r == Some(Error::WouldBlock), &format!("{r:?}"));
            let big = vec![0u8; MAX_MESSAGE + 1];
            let r = a.send(&big).err();
            t.check("oversized message -> TooLarge", r == Some(Error::TooLarge), &format!("{r:?}"));
            for _ in 0..CHANNEL_QUEUE_DEPTH {
                let _ = a.send(b"x");
            }
            let r = a.send(b"x").err();
            t.check("full queue -> QueueFull", r == Some(Error::QueueFull), &format!("{r:?}"));
            drop(b);
            let r = a.send(b"x").err();
            t.check("send after peer closed -> PeerClosed", r == Some(Error::PeerClosed), &format!("{r:?}"));
        }
        Err(e) => t.check("channel create", false, e.name()),
    }

    // Cross-process messaging over a bootstrap channel.
    match Channel::pair() {
        Ok((mine, theirs)) => match process::spawn("selftest", &["child-echo"], Some(theirs.0)) {
            Ok(pid) => {
                let mut ok = true;
                let mut buf = vec![0u8; MAX_MESSAGE];
                let t0 = process::clock_ms();
                for i in 0..200u32 {
                    let msg = format!("message {i}");
                    if mine.send_all(msg.as_bytes()).is_err() {
                        ok = false;
                        break;
                    }
                    match mine.recv(&mut buf) {
                        Ok(r) if buf[..r.len] == *msg.as_bytes() => {}
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                let dt = process::clock_ms() - t0;
                let _ = mine.send(b"stop");
                let st = process::wait(pid);
                t.check(
                    &format!("200 round trips with a child process ({dt} ms)"),
                    ok && st.map(|s| s.kind == exit_kind::EXITED && s.code == 0).unwrap_or(false),
                    "echo mismatch or child failed",
                );
            }
            Err(e) => t.check("spawn echo child", false, e.name()),
        },
        Err(e) => t.check("channel create", false, e.name()),
    }

    // Shared memory + handle transfer.
    let shm_ok = (|| -> Result<bool, Error> {
        let shm = Shm::create(8192)?;
        let mem = shm.map()?;
        mem[0] = 0xAB;
        mem[8191] = 0xCD;
        let (mine, theirs) = Channel::pair()?;
        let pid = process::spawn("selftest", &["child-shm"], Some(theirs.0))?;
        let dup = shm.0.dup()?;
        mine.send_with(b"shm", dup)?;
        let mut buf = [0u8; 16];
        let r = mine.recv(&mut buf)?;
        let replied = &buf[..r.len] == b"done" && mem[1] == 0x42;
        let _ = mine.send(b"ok");
        let st = process::wait(pid)?;
        Ok(replied && st.kind == exit_kind::EXITED && st.code == 0)
    })();
    t.check(
        "shared memory handle passed to a child; writes visible both ways",
        shm_ok == Ok(true),
        &format!("{shm_ok:?}"),
    );

    // Named service port, served by a separate program.
    let svc = format!("selftest-echo-{}", process::getpid());
    let port_ok = (|| -> Result<bool, Error> {
        let (_mine, theirs) = Channel::pair()?;
        let server = process::spawn("echod", &[svc.as_str()], Some(theirs.0))?;
        let mut ch = None;
        for _ in 0..200 {
            match libquartz::ipc::connect(&svc) {
                Ok(c) => {
                    ch = Some(c);
                    break;
                }
                Err(_) => process::sleep_ms(5),
            }
        }
        let ch = ch.ok_or(Error::NotFound)?;
        let mut buf = [0u8; 64];
        let mut ok = true;
        for i in 0..50 {
            let m = format!("svc {i}");
            ch.send_all(m.as_bytes())?;
            let r = ch.recv(&mut buf)?;
            ok &= buf[..r.len] == *m.as_bytes();
        }
        ch.send(b"quit")?;
        let st = process::wait(server)?;
        Ok(ok && st.kind == exit_kind::EXITED && st.code == 0)
    })();
    t.check("named port: connect to echod, 50 requests, clean shutdown", port_ok == Ok(true), &format!("{port_ok:?}"));

    // A failed send must leave the attached handle with the sender.
    let kept = (|| -> Result<bool, Error> {
        let shm = Shm::create(4096)?;
        let (a, b) = Channel::pair()?;
        drop(b);
        let r = raw(nr::CHANNEL_SEND, [a.0.raw(), b"x".as_ptr() as u64, 1, shm.0.raw(), 0]);
        Ok(r == Err(Error::PeerClosed) && shm.map().is_ok())
    })();
    t.check("failed send keeps the attached handle", kept == Ok(true), &format!("{kept:?}"));

    let r = libquartz::ipc::connect("no-such-service").err();
    t.check("connect to unknown port -> NotFound", r == Some(Error::NotFound), &format!("{r:?}"));
    let r = Port::create("bad name!").err();
    t.check("invalid port name rejected", r == Some(Error::InvalidArgument), &format!("{r:?}"));

    // Handle-table limit.
    let mut hs = Vec::new();
    let mut limit_hit = None;
    for _ in 0..MAX_HANDLES {
        match Channel::pair() {
            Ok(p) => hs.push(p),
            Err(e) => {
                limit_hit = Some(e);
                break;
            }
        }
    }
    let n = hs.len();
    drop(hs);
    t.check(
        "handle table enforces its limit",
        limit_hit == Some(Error::LimitReached),
        &format!("created {n} pairs, then {limit_hit:?}"),
    );
    let again = Channel::pair().is_ok();
    t.check("handles are reusable after closing", again, "create failed after releasing");
}

// ----------------------------------------------------------------- processes

fn processes(t: &mut T) {
    t.section("processes and scheduling");

    match run_quiet("hello", &["a", "b c", "--exit", "7"]) {
        Ok((st, out)) => {
            t.check("spawn + argv + exit code", st.kind == exit_kind::EXITED && st.code == 7, &process::describe(&st));
            t.check("child output arrives on its console", out.contains("argv[2] = b c"), &out);
        }
        Err(e) => t.check("spawn hello", false, e.name()),
    }
    let r = process::spawn("no-such-program", &[], None).err();
    t.check("spawn missing program -> NotFound", r == Some(Error::NotFound), &format!("{r:?}"));
    let r = process::spawn("readme.txt", &[], None).err();
    t.check("spawn a non-ELF file -> NotExecutable", r == Some(Error::NotExecutable), &format!("{r:?}"));
    t.check("boot image lists bin/shell", fs::list().iter().any(|p| p == "bin/shell"), "missing");

    // Three CPU-bound processes at once must interleave.
    let mut chans = Vec::new();
    let mut pids = Vec::new();
    for _ in 0..3 {
        if let Ok((mine, theirs)) = Channel::pair() {
            if let Ok(pid) = process::spawn("spin", &["300"], Some(theirs.0)) {
                pids.push(pid);
                chans.push(mine);
            }
        }
    }
    let mut spans = Vec::new();
    for (pid, ch) in pids.iter().zip(chans.iter()) {
        let st = process::wait(*pid);
        let mut buf = [0u8; 128];
        if let (Ok(st), Ok(r)) = (st, ch.try_recv(&mut buf)) {
            let line = String::from_utf8_lossy(&buf[..r.len]).into_owned();
            let field = |k: &str| {
                line.split_whitespace().find_map(|w| w.strip_prefix(k)).and_then(|v| v.parse::<u64>().ok())
            };
            if st.code == 0 {
                if let (Some(s), Some(e)) = (field("start="), field("end=")) {
                    spans.push((s, e));
                }
            }
        }
    }
    let overlap = spans.len() == 3 && {
        let latest_start = spans.iter().map(|s| s.0).max().unwrap();
        let earliest_end = spans.iter().map(|s| s.1).min().unwrap();
        latest_start < earliest_end
    };
    t.check("3 CPU-bound processes run concurrently (time ranges overlap)", overlap, &format!("{spans:?}"));

    // Kill a running child.
    match process::spawn("spin", &["60000"], None) {
        Ok(pid) => {
            process::sleep_ms(30);
            let k = process::kill(pid);
            let st = process::wait(pid);
            t.check(
                "KILL terminates a running child",
                k.is_ok() && st.map(|s| s.kind == exit_kind::KILLED).unwrap_or(false),
                &format!("{k:?}"),
            );
        }
        Err(e) => t.check("spawn spin", false, e.name()),
    }

    // Permissions: our parent is not our descendant.
    let me = process::getpid();
    let ppid = process::proc_list().iter().find(|p| p.pid == me).map(|p| p.ppid).unwrap_or(0);
    if ppid != 0 {
        let r = process::kill(ppid).err();
        t.check("cannot kill a non-descendant -> PermissionDenied", r == Some(Error::PermissionDenied), &format!("{r:?}"));
        let r = process::wait(ppid).err();
        t.check("cannot wait for a non-child", r == Some(Error::PermissionDenied), &format!("{r:?}"));
    }
    let r = process::kill(me).err();
    t.check("cannot kill yourself via KILL", r == Some(Error::PermissionDenied), &format!("{r:?}"));

    // Many short-lived processes: everything must be reclaimed. Settle first
    // so threads from earlier tests have been reaped.
    process::sleep_ms(20);
    let free0 = process::sys_info().mem_free;
    let mut all_ok = true;
    for _ in 0..20 {
        match process::spawn("hello", &[], None).and_then(process::wait) {
            Ok(st) => all_ok &= st.code == 0,
            Err(_) => all_ok = false,
        }
    }
    process::sleep_ms(20); // let the kernel reap the dead threads' stacks
    let free1 = process::sys_info().mem_free;
    t.check("20 spawn/exit cycles succeed", all_ok, "");
    t.check(
        "no physical memory leaked across 20 process lifetimes",
        free1 == free0,
        &format!("free before {} KiB, after {} KiB", free0 / 1024, free1 / 1024),
    );
}

// -------------------------------------------------------------------- ABI v3

fn child_thr_ret() -> i32 {
    let _ = thread::spawn(|| process::sleep_ms(60_000));
    process::sleep_ms(10);
    7
}

fn child_thr_last() -> ! {
    let _ = thread::spawn(|| {
        process::sleep_ms(40);
        thread::exit(9)
    });
    thread::exit(0)
}

fn child_thr_fault() -> i32 {
    if let Ok(h) = thread::spawn(|| unsafe { core::ptr::read_volatile(core::ptr::null::<u64>()) }) {
        let _ = h.join();
    }
    0
}

fn child_thr_park() -> i32 {
    static PARK: AtomicU32 = AtomicU32::new(0);
    for _ in 0..3 {
        let _ = thread::spawn(|| loop {
            let _ = futex_wait(&PARK, 0, None);
        });
    }
    let _ = thread::spawn(|| loop {
        core::hint::spin_loop();
    });
    loop {
        let _ = futex_wait(&PARK, 0, None);
    }
}

fn my_pages() -> u64 {
    let me = process::getpid();
    process::proc_list().iter().find(|p| p.pid == me).map_or(0, |p| p.mem_pages)
}

fn abi_v3(t: &mut T) {
    use libquartz::abi::MAX_THREADS;
    t.section("ABI v3: threads and futexes");
    let v = process::sys_info().abi_version;
    t.check("SYS_INFO reports ABI v3", v == 3, &format!("got {v}"));

    let dt = process::time_now();
    let sane = (2000..2200).contains(&dt.year) && (1..=12).contains(&dt.month) && (1..=31).contains(&dt.day) && dt.hour < 24 && dt.min < 60 && dt.sec < 61 && dt.weekday < 7;
    t.check("TIME_NOW returns a valid date and time", sane, &format!("{dt:?}"));
    let a = process::cpu_times();
    process::sleep_ms(30);
    let b = process::cpu_times();
    let ok = a.total > 0 && a.idle <= a.total && a.kernel <= a.total && b.total > a.total && b.idle >= a.idle;
    t.check("CPU_TIMES counters are consistent and advance", ok, &format!("{a:?} then {b:?}"));
    let r = raw(nr::TIME_NOW, [0x10, 0, 0, 0, 0]);
    t.check("TIME_NOW to a bad pointer -> BadAddress", r == Err(Error::BadAddress), &format!("{r:?}"));

    let r = thread::spawn(|| 6 * 7).map(|h| h.join());
    t.check("spawn + join returns the thread's value", r == Ok(42), &format!("{r:?}"));

    // Shared counter: the lock must make 8 x 5000 increments exact. Yielding
    // with the lock held forces the contended (futex) path.
    let counter = Arc::new(Mutex::new(0u64));
    let mut hs = Vec::new();
    for _ in 0..8 {
        let c = counter.clone();
        if let Ok(h) = thread::Builder::new().stack_size(32 * 1024).spawn(move || {
            for i in 0..5000 {
                let mut g = c.lock();
                *g += 1;
                if i % 500 == 0 {
                    thread::yield_now();
                }
            }
        }) {
            hs.push(h);
        }
    }
    let n = hs.len();
    for h in hs {
        h.join();
    }
    let total = *counter.lock();
    t.check("8 threads x 5000 locked increments = 40000", n == 8 && total == 40000, &format!("{n} threads, total {total}"));

    // Heap from many threads at once.
    let mut hs = Vec::new();
    for k in 0..4u32 {
        if let Ok(h) = thread::spawn(move || {
            let mut ok = true;
            for i in 0..400u32 {
                let v: Vec<u32> = (0..(i % 97 + 1)).map(|x| x ^ k).collect();
                ok &= v.iter().enumerate().all(|(j, &x)| x == j as u32 ^ k);
                if i % 50 == 0 {
                    thread::yield_now();
                }
            }
            ok
        }) {
            hs.push(h);
        }
    }
    let all = hs.len() == 4 && hs.into_iter().all(|h| h.join());
    t.check("4 threads allocate and free concurrently", all, "");

    // Condvar: producer/consumer queue.
    let q = Arc::new((Mutex::new((Vec::<u32>::new(), false)), Condvar::new()));
    let q2 = q.clone();
    let consumer = thread::spawn(move || {
        let (m, cv) = &*q2;
        let mut sum = 0u64;
        let mut g = m.lock();
        loop {
            while let Some(x) = g.0.pop() {
                sum += x as u64;
            }
            if g.1 {
                return sum;
            }
            g = cv.wait(g);
        }
    });
    for i in 1..=200u32 {
        let (m, cv) = &*q;
        m.lock().0.push(i);
        cv.notify_one();
        if i % 40 == 0 {
            process::sleep_ms(1);
        }
    }
    {
        let (m, cv) = &*q;
        m.lock().1 = true;
        cv.notify_all();
    }
    let sum = consumer.map(|h| h.join());
    t.check("Condvar producer/consumer delivers everything", sum == Ok(20100), &format!("{sum:?}"));

    // Futex edge cases.
    let word = AtomicU32::new(0);
    let r = futex_wait(&word, 1, Some(10));
    t.check("FUTEX_WAIT with a changed value -> WouldBlock", r == Err(Error::WouldBlock), &format!("{r:?}"));
    let t0 = process::clock_ms();
    let r = futex_wait(&word, 0, Some(30));
    let dt = process::clock_ms() - t0;
    t.check("FUTEX_WAIT times out", r == Ok(false) && (30..200).contains(&dt), &format!("{r:?} after {dt} ms"));
    let a = word.as_ptr() as u64;
    let r = raw(nr::FUTEX_WAIT, [a + 1, 0, 10, 0, 0]);
    t.check("FUTEX_WAIT unaligned -> InvalidArgument", r == Err(Error::InvalidArgument), &format!("{r:?}"));
    let r = raw(nr::FUTEX_WAIT, [layout::IMAGE_MIN, 0, 10, 0, 0]);
    t.check("FUTEX_WAIT on unmapped memory -> BadAddress", r == Err(Error::BadAddress), &format!("{r:?}"));
    t.check("FUTEX_WAKE without waiters wakes 0", futex_wake(&word, 10) == 0, "");

    // Wake exactly one of several sleepers.
    static GATE: AtomicU32 = AtomicU32::new(0);
    static WOKE: AtomicU32 = AtomicU32::new(0);
    let mut hs = Vec::new();
    for _ in 0..3 {
        if let Ok(h) = thread::Builder::new().stack_size(16 * 1024).spawn(|| {
            while GATE.load(Ordering::Acquire) == 0 {
                let _ = futex_wait(&GATE, 0, None);
            }
            WOKE.fetch_add(1, Ordering::AcqRel);
        }) {
            hs.push(h);
        }
    }
    process::sleep_ms(20); // all three asleep
    let woken = futex_wake(&GATE, 1); // value still 0: the woken one sleeps again
    process::sleep_ms(20);
    GATE.store(1, Ordering::Release);
    let rest = futex_wake(&GATE, u32::MAX);
    for h in hs {
        h.join();
    }
    t.check(
        "FUTEX_WAKE(1) wakes one sleeper, then all",
        woken == 1 && rest == 3 && WOKE.load(Ordering::Acquire) == 3,
        &format!("woke {woken}, then {rest}"),
    );

    let r = raw(nr::THREAD_CREATE, [0, 0x10_0000, 0, 0, 0]);
    t.check("THREAD_CREATE with a null entry -> InvalidArgument", r == Err(Error::InvalidArgument), &format!("{r:?}"));
    let r = raw(nr::THREAD_CREATE, [layout::IMAGE_BASE, layout::HEAP_BASE + 8, 0, 0, 0]);
    t.check("THREAD_CREATE with a misaligned stack -> InvalidArgument", r == Err(Error::InvalidArgument), &format!("{r:?}"));

    // Thread limit: park threads until the kernel refuses one. Settle first so
    // threads that were just joined have left the kernel too.
    process::sleep_ms(10);
    static HOLD: AtomicU32 = AtomicU32::new(0);
    let mut hs = Vec::new();
    let mut err = None;
    for _ in 0..MAX_THREADS + 2 {
        match thread::Builder::new().stack_size(16 * 1024).spawn(|| {
            while HOLD.load(Ordering::Acquire) == 0 {
                let _ = futex_wait(&HOLD, 0, None);
            }
        }) {
            Ok(h) => hs.push(h),
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    let me = process::getpid();
    let listed = process::proc_list().iter().find(|p| p.pid == me).map_or(0, |p| p.threads);
    let made = hs.len();
    HOLD.store(1, Ordering::Release);
    futex_wake(&HOLD, u32::MAX);
    for h in hs {
        h.join();
    }
    t.check(
        "MAX_THREADS limit -> LimitReached",
        made == MAX_THREADS - 1 && err == Some(Error::LimitReached),
        &format!("made {made}, then {err:?}"),
    );
    t.check("PROC_LIST counts the threads", listed as usize == MAX_THREADS, &format!("listed {listed}"));

    // Finished threads give their stacks back.
    process::sleep_ms(10);
    let before = my_pages();
    for _ in 0..40 {
        if let Ok(h) = thread::spawn(|| 1) {
            h.join();
        }
    }
    process::sleep_ms(10);
    let after = my_pages();
    t.check(
        "40 thread lifetimes leave no stacks mapped",
        after <= before + 8,
        &format!("{before} -> {after} pages"),
    );

    // Whole-process semantics.
    let st = run_quiet("selftest", &["child-thr-ret"]).map(|r| r.0);
    t.check(
        "returning from main ends the process with other threads alive",
        st.is_ok_and(|s| s.kind == exit_kind::EXITED && s.code == 7),
        &st.map(|s| process::describe(&s)).unwrap_or_default(),
    );
    let st = run_quiet("selftest", &["child-thr-last"]).map(|r| r.0);
    t.check(
        "the last THREAD_EXIT ends the process with its code",
        st.is_ok_and(|s| s.kind == exit_kind::EXITED && s.code == 9),
        &st.map(|s| process::describe(&s)).unwrap_or_default(),
    );
    let st = run_quiet("selftest", &["child-thr-fault"]).map(|r| r.0);
    t.check(
        "a fault in any thread kills the whole process",
        st.is_ok_and(|s| s.kind == exit_kind::FAULT && s.code == 14),
        &st.map(|s| process::describe(&s)).unwrap_or_default(),
    );
    // Dead threads' kernel stacks are freed lazily: settle before the baseline.
    process::sleep_ms(20);
    let free0 = process::sys_info().mem_free;
    match process::spawn("selftest", &["child-thr-park"], None) {
        Ok(pid) => {
            process::sleep_ms(40);
            let threads = process::proc_list().iter().find(|p| p.pid == pid).map_or(0, |p| p.threads);
            let k = process::kill(pid);
            let st = process::wait(pid);
            t.check(
                "KILL ends every thread of a process",
                threads == 5 && k.is_ok() && st.is_ok_and(|s| s.kind == exit_kind::KILLED),
                &format!("{threads} threads, kill {k:?}"),
            );
        }
        Err(e) => t.check("spawn child-thr-park", false, e.name()),
    }
    process::sleep_ms(20);
    let free1 = process::sys_info().mem_free;
    t.check(
        "no memory leaked by a killed multi-threaded process",
        free1 == free0,
        &format!("free before {} KiB, after {} KiB", free0 / 1024, free1 / 1024),
    );
}
