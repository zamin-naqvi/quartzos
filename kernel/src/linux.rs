//! Linux binary compatibility: runs x86-64 Linux programs unmodified.
//!
//! A Linux process is an ordinary QuartzOS process whose threads are marked
//! `linux` in the scheduler; their `syscall` instructions arrive here with
//! Linux numbers and Linux argument rules instead of the QuartzOS ABI. This
//! module keeps the Linux-only state per process (file descriptors, working
//! directory, program break, process group) and translates:
//!
//! - files: a Linux directory tree over QuartzOS storage (`/home` is the
//!   writable home, `/bin` holds the BusyBox tools, `/etc` and `/lib` come
//!   from `linux/` in the boot image, `/tmp` is `home/.tmp`, `/dev/null`,
//!   `/dev/tty`, `/dev/urandom` ...);
//! - the terminal: fds 0-2 are the QuartzOS console with a small line
//!   discipline (canonical mode with echo, or raw mode for line editors);
//! - memory: `brk`, anonymous and file-backed `mmap`, `mprotect`;
//! - processes: `fork`/`vfork`/`clone` (copying the address space; threads
//!   share it), `execve` (also `#!` scripts), `wait4`, `exit_group`;
//! - TLS (`arch_prctl`), futexes, time, `uname`, `getrandom`, `poll`/`select`.
//!
//! Programs may be statically or dynamically linked (the ELF interpreter
//! named in `PT_INTERP` is loaded from `/lib`, like Linux does). Not done
//! yet: signal handlers (accepted, never run), sockets, shared file
//! mappings, `/proc` beyond `/proc/self/exe`.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use quartz_abi::{exit_kind, layout, Error, ExitStatus, MAX_MESSAGE};
use spin::Mutex;

use crate::aspace::AddressSpace;
use crate::ipc::{Endpoint, Object, RecvError};
use crate::syscall::{copy_in, copy_out, Frame};
use crate::{bootfs, memfs, process, sched, serial_println};

const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const ESRCH: i64 = 3;
const EINTR: i64 = 4;
const EIO: i64 = 5;
const ENOEXEC: i64 = 8;
const EBADF: i64 = 9;
const ECHILD: i64 = 10;
const EAGAIN: i64 = 11;
const ENOMEM: i64 = 12;
const EACCES: i64 = 13;
const EFAULT: i64 = 14;
const EEXIST: i64 = 17;
const ENOTDIR: i64 = 20;
const EISDIR: i64 = 21;
const EINVAL: i64 = 22;
const EMFILE: i64 = 24;
const ENOTTY: i64 = 25;
const ENOSPC: i64 = 28;
const ESPIPE: i64 = 29;
const EROFS: i64 = 30;
const EPIPE: i64 = 32;
const ERANGE: i64 = 34;
const ENAMETOOLONG: i64 = 36;
const ENOSYS: i64 = 38;
const ENOTEMPTY: i64 = 39;
const EAFNOSUPPORT: i64 = 97;
const ETIMEDOUT: i64 = 110;

type R = Result<u64, i64>;

fn errno(e: Error) -> i64 {
    match e {
        Error::NotFound => ENOENT,
        Error::NoMemory | Error::LimitReached => ENOMEM,
        Error::BadAddress => EFAULT,
        Error::AlreadyExists => EEXIST,
        Error::PermissionDenied => EACCES,
        Error::InvalidArgument => EINVAL,
        Error::WouldBlock => EAGAIN,
        Error::Interrupted => EINTR,
        Error::NoSuchProcess => ESRCH,
        Error::TooLarge => ENOSPC,
        Error::NotExecutable => ENOEXEC,
        _ => EIO,
    }
}

/// Load address of position-independent programs.
const PIE_BASE: u64 = 0x0000_0055_5555_4000;
/// Load address of the ELF interpreter (`ld-linux-x86-64.so.2`).
const INTERP_BASE: u64 = 0x0000_007f_0000_0000;
/// Stack mapped for the main thread.
const STACK_BYTES: u64 = 1024 * 1024;
/// Linux thread ids of threads other than the main one: tid + this.
const TID_OFFSET: u64 = 100_000;
const UID: u32 = 1000;

// ------------------------------------------------------------------ state

/// The terminal a Linux program reads from: line discipline state shared by
/// every process on the same console.
struct Tty {
    ready: VecDeque<u8>,
    edit: Vec<u8>,
    eof: bool,
    /// Kernel `struct termios` (36 bytes): iflag oflag cflag lflag line cc[19].
    termios: [u8; 36],
    pgrp: u64,
}

impl Tty {
    fn new() -> Self {
        let mut t = [0u8; 36];
        t[0..4].copy_from_slice(&0x0500u32.to_le_bytes()); // ICRNL | IXON
        t[4..8].copy_from_slice(&0x0005u32.to_le_bytes()); // OPOST | ONLCR
        t[8..12].copy_from_slice(&0x00bfu32.to_le_bytes()); // B38400 CS8 CREAD
        t[12..16].copy_from_slice(&0x8a3bu32.to_le_bytes()); // ISIG ICANON ECHO ECHOE ECHOK IEXTEN ECHOCTL ECHOKE
        let cc = [3u8, 0x1c, 0x7f, 0x15, 4, 0, 1, 0, 0x11, 0x13, 0x1a, 0, 0x12, 0x0f, 0x17, 0x16, 0];
        t[17..17 + cc.len()].copy_from_slice(&cc);
        Tty { ready: VecDeque::new(), edit: Vec::new(), eof: false, termios: t, pgrp: 0 }
    }
    fn lflag(&self) -> u32 {
        u32::from_le_bytes(self.termios[12..16].try_into().unwrap())
    }
    fn canon(&self) -> bool {
        self.lflag() & 2 != 0
    }
    fn echo(&self) -> bool {
        self.lflag() & 8 != 0
    }
    fn isig(&self) -> bool {
        self.lflag() & 1 != 0
    }
}

static TTYS: Mutex<BTreeMap<usize, Arc<Mutex<Tty>>>> = Mutex::new(BTreeMap::new());

fn tty_for(ep: &Arc<Endpoint>) -> Arc<Mutex<Tty>> {
    let key = Arc::as_ptr(ep) as usize;
    TTYS.lock().entry(key).or_insert_with(|| Arc::new(Mutex::new(Tty::new()))).clone()
}

struct Pipe {
    buf: Mutex<VecDeque<u8>>,
    readers: AtomicUsize,
    writers: AtomicUsize,
}

const PIPE_CAP: usize = 64 * 1024;

struct PipeEnd {
    p: Arc<Pipe>,
    write: bool,
}

impl PipeEnd {
    fn new(p: &Arc<Pipe>, write: bool) -> Self {
        if write {
            p.writers.fetch_add(1, Ordering::SeqCst);
        } else {
            p.readers.fetch_add(1, Ordering::SeqCst);
        }
        PipeEnd { p: p.clone(), write }
    }
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        if self.write {
            self.p.writers.fetch_sub(1, Ordering::SeqCst);
        } else {
            self.p.readers.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

struct FileOpen {
    /// QuartzOS path (`home/...`, or a boot-image path).
    path: String,
    /// Boot-image contents (read-only files are not copied).
    stat: Option<&'static [u8]>,
    data: Vec<u8>,
    pos: usize,
    flags: u32,
    dirty: bool,
}

impl FileOpen {
    fn bytes(&self) -> &[u8] {
        self.stat.unwrap_or(&self.data)
    }
    fn flush(&mut self) {
        if self.dirty {
            self.dirty = false;
            if let Err(e) = memfs::write(&self.path, &self.data, false) {
                serial_println!("linux: could not save {}: {}", self.path, e.name());
            }
        }
    }
}

impl Drop for FileOpen {
    fn drop(&mut self) {
        self.flush();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Dev {
    Null,
    Zero,
    Tty,
    Random,
}

enum Open {
    /// Chrome's DevTools pipe (fd 3 in, fd 4 out) over the bootstrap channel
    Cdp(Arc<Endpoint>, Vec<u8>),
    Sock(SockEnd),
    Tcp(TcpSock),
    /// a Unix socket with nothing behind it (D-Bus, sound servers)
    Unbound,
    Dns(VecDeque<Vec<u8>>),
    Event(Arc<EventObj>, bool),
    /// shared memory, read position, read-only
    Mem(Arc<MemObj>, usize, bool),
    Epoll(EpollSet),
    Inotify,
    Tty(Option<Arc<Endpoint>>),
    Dev(Dev),
    File(FileOpen),
    Dir { path: String, ents: Vec<(String, u8)>, pos: usize },
    Pipe(PipeEnd),
}

type Desc = Arc<Mutex<Open>>;

#[derive(Clone)]
struct Fd {
    d: Desc,
    cloexec: bool,
}

#[derive(Clone)]
struct Lx {
    fds: Vec<Option<Fd>>,
    cwd: String,
    brk_base: u64,
    brk: u64,
    console: Option<Arc<Endpoint>>,
    exe: String,
    pgid: u64,
    umask: u32,
}

static PROCS: Mutex<BTreeMap<u64, Arc<Mutex<Lx>>>> = Mutex::new(BTreeMap::new());

#[derive(Clone)]
pub struct VmState {
    vmas: Vmas,
    mmap_next: u64,
}

static VMS: crate::sync::IrqMutex<BTreeMap<u64, Arc<crate::sync::IrqMutex<VmState>>>> = crate::sync::IrqMutex::new(BTreeMap::new());

fn my_vm() -> Arc<crate::sync::IrqMutex<VmState>> {
    let pid = sched::current_pid();
    VMS.lock().entry(pid).or_insert_with(|| Arc::new(crate::sync::IrqMutex::new(VmState { vmas: BTreeMap::new(), mmap_next: MMAP_START }))).clone()
}
/// CLONE_CHILD_CLEARTID / set_tid_address: thread -> address to clear on exit.
static CLEAR_TID: Mutex<BTreeMap<u64, u64>> = Mutex::new(BTreeMap::new());

fn me() -> Arc<Mutex<Lx>> {
    let pid = sched::current_pid();
    let l = PROCS.lock().get(&pid).cloned();
    match l {
        Some(l) => l,
        None => process::exit_current(process::Exit::Killed),
    }
}

/// The process ended: drop its descriptors (saving written files, closing
/// pipes) and release the terminal's foreground group if it held it.
pub fn forget(pid: u64) {
    let vm = VMS.lock().remove(&pid);
    drop(vm);
    let lx = PROCS.lock().remove(&pid);
    if let Some(lx) = lx {
        let (fds, console, pgid) = {
            let mut l = lx.lock();
            (core::mem::take(&mut l.fds), l.console.clone(), l.pgid)
        };
        drop(fds);
        if let Some(ep) = console {
            let t = tty_for(&ep);
            let mut t = t.lock();
            if t.pgrp == pgid && pgid == pid {
                t.pgrp = 0;
            }
        }
    }
}

fn get_fd(fd: u64) -> Result<Desc, i64> {
    let lx = me();
    let l = lx.lock();
    l.fds.get(fd as u32 as usize).and_then(|f| f.as_ref()).map(|f| f.d.clone()).ok_or(EBADF)
}

fn add_fd(l: &mut Lx, d: Desc, cloexec: bool, min: usize) -> R {
    let mut i = min;
    while i < l.fds.len() && l.fds[i].is_some() {
        i += 1;
    }
    if i >= 1024 {
        return Err(EMFILE);
    }
    if i >= l.fds.len() {
        l.fds.resize(i + 1, None);
    }
    l.fds[i] = Some(Fd { d, cloexec });
    Ok(i as u64)
}

// ------------------------------------------------------------ user memory

fn rd(ptr: u64, len: usize) -> Result<Vec<u8>, i64> {
    fault_in(ptr, len as u64, false);
    copy_in(ptr, len as u64, 1 << 26).map_err(|_| EFAULT)
}

fn wr(ptr: u64, data: &[u8]) -> Result<(), i64> {
    fault_in(ptr, data.len() as u64, true);
    copy_out(ptr, data).map_err(|_| EFAULT)
}

fn rd_u64(ptr: u64) -> Result<u64, i64> {
    Ok(u64::from_le_bytes(rd(ptr, 8)?.try_into().unwrap()))
}

fn cstr(ptr: u64) -> Result<String, i64> {
    if ptr == 0 {
        return Err(EFAULT);
    }
    let mut out = Vec::new();
    let mut p = ptr;
    while out.len() < 4096 {
        let n = (4096 - (p & 0xfff)) as usize;
        let chunk = rd(p, n)?;
        if let Some(i) = chunk.iter().position(|&b| b == 0) {
            out.extend_from_slice(&chunk[..i]);
            return Ok(String::from_utf8_lossy(&out).into_owned());
        }
        out.extend_from_slice(&chunk);
        p += n as u64;
    }
    Err(ENAMETOOLONG)
}

fn str_array(ptr: u64) -> Result<Vec<String>, i64> {
    let mut v = Vec::new();
    if ptr == 0 {
        return Ok(v);
    }
    for i in 0..4096u64 {
        let p = rd_u64(ptr + i * 8)?;
        if p == 0 {
            return Ok(v);
        }
        v.push(cstr(p)?);
    }
    Err(EINVAL)
}

// ---------------------------------------------------------------- random

fn random_u64() -> u64 {
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut r: u64 = 0;
    let mut ok: u8 = 0;
    if crate::cpu::has_rdrand() {
        unsafe {
            core::arch::asm!("rdrand {r}", "setc {ok}", r = out(reg) r, ok = out(reg_byte) ok, options(nomem, nostack));
        }
    }
    if ok != 0 {
        return r;
    }
    // splitmix64 over the TSC
    let tsc = unsafe { core::arch::x86_64::_rdtsc() };
    let mut z = STATE.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed).wrapping_add(tsc);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

pub(crate) fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(n + 8);
    while v.len() < n {
        v.extend_from_slice(&random_u64().to_le_bytes());
    }
    v.truncate(n);
    v
}

// ------------------------------------------------------------------ time

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Unix time in milliseconds (the real-time clock read once, then the
/// monotonic clock).
fn unix_ms() -> u64 {
    static BASE: AtomicU64 = AtomicU64::new(0);
    let mut b = BASE.load(Ordering::Relaxed);
    if b == 0 {
        let t = crate::rtc::now();
        let days = days_from_civil(t.year as i64, t.month as i64, t.day as i64);
        let secs = days * 86_400 + t.hour as i64 * 3600 + t.min as i64 * 60 + t.sec as i64;
        b = (secs as u64 * 1000).saturating_sub(crate::apic::now_ms()).max(1);
        BASE.store(b, Ordering::Relaxed);
    }
    b + crate::apic::now_ms()
}

fn timespec_ms(ptr: u64) -> Result<u64, i64> {
    let b = rd(ptr, 16)?;
    let sec = i64::from_le_bytes(b[0..8].try_into().unwrap());
    let nsec = i64::from_le_bytes(b[8..16].try_into().unwrap());
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(EINVAL);
    }
    Ok((sec as u64).saturating_mul(1000).saturating_add((nsec as u64).div_ceil(1_000_000)))
}

fn put_timespec(ptr: u64, ms: u64) -> Result<(), i64> {
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&(ms / 1000).to_le_bytes());
    b[8..16].copy_from_slice(&((ms % 1000) * 1_000_000).to_le_bytes());
    wr(ptr, &b)
}

// ----------------------------------------------------------------- paths

fn applets() -> &'static BTreeSet<String> {
    static A: spin::Once<BTreeSet<String>> = spin::Once::new();
    A.call_once(|| {
        let text = bootfs::get("linux/applets").unwrap_or(b"");
        String::from_utf8_lossy(text).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
    })
}

/// Is `name` a tool BusyBox provides?
pub fn is_applet(name: &str) -> bool {
    name == "busybox" || applets().contains(name)
}

fn normalize(cwd: &str, p: &str) -> String {
    let full = if p.starts_with('/') { p.to_string() } else { format!("{cwd}/{p}") };
    let mut parts: Vec<&str> = Vec::new();
    for c in full.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            x => parts.push(x),
        }
    }
    let mut s = String::from("/");
    s.push_str(&parts.join("/"));
    s
}

/// What a Linux path refers to.
#[derive(Clone)]
enum Node {
    /// QuartzOS directory ("" = root; `@bin`, `@dev`, `@proc`, `@usr` are
    /// synthetic).
    Dir(String),
    File(String),
    Dev(Dev),
    /// Does not exist; `Some` = could be created at that QuartzOS path.
    Missing(Option<String>),
}

fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(a, _)| a)
}

fn is_dir(p: &str) -> bool {
    if p.is_empty() || p == "home" {
        return true;
    }
    let pre = format!("{p}/");
    memfs::list().iter().any(|e| *e == pre) || bootfs::entries().iter().any(|e| e.path.starts_with(&pre))
}

fn file_exists(p: &str) -> bool {
    memfs::size(p).is_some() || bootfs::get(p).is_some()
}

fn node_for(p: String) -> Node {
    if file_exists(&p) {
        return Node::File(p);
    }
    if is_dir(&p) {
        return Node::Dir(p);
    }
    let creatable = p.starts_with("home/") && is_dir(parent(&p));
    Node::Missing(if creatable { Some(p) } else { None })
}

fn ensure_tmp() {
    if !is_dir("home/.tmp") {
        let _ = memfs::mkdir("home/.tmp");
    }
}

fn map_path(lp: &str, exe: &str) -> Node {
    match lp {
        "/" => return Node::Dir(String::new()),
        "/dev/null" => return Node::Dev(Dev::Null),
        "/dev/zero" => return Node::Dev(Dev::Zero),
        "/dev/tty" | "/dev/console" | "/dev/stdin" | "/dev/stdout" | "/dev/stderr" | "/dev/pts/0" => return Node::Dev(Dev::Tty),
        "/dev/urandom" | "/dev/random" => return Node::Dev(Dev::Random),
        "/dev" => return Node::Dir("@dev".into()),
        "/proc" | "/proc/self" => return Node::Dir("@proc".into()),
        "/usr" => return Node::Dir("@usr".into()),
        "/bin" | "/usr/bin" | "/sbin" | "/usr/sbin" | "/usr/local/bin" => return Node::Dir("@bin".into()),
        "/proc/self/exe" => {
            return if exe.is_empty() || exe == "/proc/self/exe" { Node::Missing(None) } else { map_path(exe, "") };
        }
        "/tmp" => {
            ensure_tmp();
            return Node::Dir("home/.tmp".into());
        }
        _ => {}
    }
    if let Some(t) = lp.strip_prefix("/tmp/") {
        ensure_tmp();
        return node_for(format!("home/.tmp/{t}"));
    }
    for pre in ["/bin/", "/usr/bin/", "/sbin/", "/usr/sbin/", "/usr/local/bin/"] {
        if let Some(name) = lp.strip_prefix(pre) {
            if !name.contains('/') {
                let own = format!("linux/bin/{name}");
                if bootfs::get(&own).is_some() {
                    return Node::File(own);
                }
                if is_applet(name) {
                    return Node::File("linux/busybox".into());
                }
                return Node::Missing(None);
            }
        }
    }
    if lp == "/etc" {
        return Node::Dir("linux/etc".into());
    }
    for (pre, to) in [("/opt", "linux/opt"), ("/usr/share", "linux/share"), ("/usr/local/share", "linux/share")] {
        if lp == pre {
            return Node::Dir(to.into());
        }
        if let Some(t) = lp.strip_prefix(pre).and_then(|t| t.strip_prefix('/')) {
            return node_for(format!("{to}/{t}"));
        }
    }
    if let Some(t) = lp.strip_prefix("/etc/") {
        return node_for(format!("linux/etc/{t}"));
    }
    for lib in ["/usr/lib64", "/usr/lib", "/lib64", "/lib"] {
        if lp == lib {
            return Node::Dir("linux/lib".into());
        }
        if let Some(t) = lp.strip_prefix(lib).and_then(|t| t.strip_prefix('/')) {
            return node_for(format!("linux/lib/{t}"));
        }
    }
    node_for(lp[1..].to_string())
}

fn resolve(path: &str) -> (String, Node) {
    let lx = me();
    let (cwd, exe) = {
        let l = lx.lock();
        (l.cwd.clone(), l.exe.clone())
    };
    let abs = normalize(&cwd, path);
    let n = map_path(&abs, &exe);
    (abs, n)
}

/// Resolve `path` relative to directory fd `dirfd` (AT_FDCWD = -100).
fn resolve_at(dirfd: u64, path: &str) -> Result<(String, Node), i64> {
    if path.starts_with('/') || dirfd as i32 == -100 {
        return Ok(resolve(path));
    }
    let d = get_fd(dirfd)?;
    let base = match &*d.lock() {
        Open::Dir { path, .. } => linux_path_of(path),
        _ => return Err(ENOTDIR),
    };
    Ok(resolve(&format!("{base}/{path}")))
}

/// Linux path of a QuartzOS directory (for `fchdir` and `*at`).
fn linux_path_of(p: &str) -> String {
    match p {
        "" => "/".into(),
        "@bin" => "/bin".into(),
        "@dev" => "/dev".into(),
        "@proc" => "/proc".into(),
        "@usr" => "/usr".into(),
        "linux/etc" => "/etc".into(),
        "linux/lib" => "/lib".into(),
        "home/.tmp" => "/tmp".into(),
        _ => {
            if let Some(t) = p.strip_prefix("home/.tmp/") {
                format!("/tmp/{t}")
            } else if let Some(t) = p.strip_prefix("linux/etc/") {
                format!("/etc/{t}")
            } else if let Some(t) = p.strip_prefix("linux/lib/") {
                format!("/lib/{t}")
            } else {
                format!("/{p}")
            }
        }
    }
}

fn list_dir(d: &str) -> Vec<(String, u8)> {
    const DT_DIR: u8 = 4;
    const DT_REG: u8 = 8;
    const DT_CHR: u8 = 2;
    let mut out: Vec<(String, u8)> = vec![(".".into(), DT_DIR), ("..".into(), DT_DIR)];
    match d {
        "@bin" => {
            out.push(("busybox".into(), DT_REG));
            for a in applets() {
                out.push((a.clone(), DT_REG));
            }
            return out;
        }
        "@dev" => {
            for n in ["null", "zero", "tty", "console", "urandom", "random"] {
                out.push((n.into(), DT_CHR));
            }
            return out;
        }
        "@proc" => {
            out.push(("self".into(), DT_DIR));
            return out;
        }
        "@usr" => {
            out.push(("bin".into(), DT_DIR));
            out.push(("lib".into(), DT_DIR));
            return out;
        }
        _ => {}
    }
    let pre = if d.is_empty() { String::new() } else { format!("{d}/") };
    let mut seen: BTreeMap<String, u8> = BTreeMap::new();
    let mut add = |path: &str| {
        if let Some(rest) = path.strip_prefix(pre.as_str()) {
            if rest.is_empty() {
                return;
            }
            match rest.split_once('/') {
                Some((first, _)) => {
                    seen.insert(first.to_string(), DT_DIR);
                }
                None => {
                    seen.entry(rest.to_string()).or_insert(DT_REG);
                }
            }
        }
    };
    for e in bootfs::entries() {
        add(&e.path);
    }
    for e in memfs::list() {
        add(&e);
    }
    if d.is_empty() {
        for n in ["home", "dev", "tmp", "bin", "usr", "etc", "proc", "lib"] {
            seen.insert(n.into(), DT_DIR);
        }
        seen.remove("linux");
    }
    if d == "home" {
        seen.remove(".tmp");
    }
    out.extend(seen);
    out
}

fn file_bytes(p: &str) -> Option<(Option<&'static [u8]>, Vec<u8>)> {
    if let Some(d) = memfs::read(p) {
        return Some((None, d));
    }
    bootfs::get(p).map(|s| (Some(s), Vec::new()))
}

fn is_exec_file(p: &str) -> bool {
    if p.starts_with("linux/busybox") || p.starts_with("linux/bin/") || p.starts_with("bin/") {
        return true;
    }
    match file_bytes(p) {
        Some((Some(s), _)) => s.starts_with(b"\x7fELF") || s.starts_with(b"#!"),
        Some((None, d)) => d.starts_with(b"\x7fELF") || d.starts_with(b"#!"),
        None => false,
    }
}

// ------------------------------------------------------------------ stat

fn ino(p: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in p.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    h | 1
}

/// Linux `struct stat` (144 bytes).
fn stat_bytes(mode: u32, size: u64, ino: u64, rdev: u64) -> [u8; 144] {
    let mut b = [0u8; 144];
    let now = unix_ms() / 1000;
    b[0..8].copy_from_slice(&0x2au64.to_le_bytes());
    b[8..16].copy_from_slice(&ino.to_le_bytes());
    b[16..24].copy_from_slice(&1u64.to_le_bytes());
    b[24..28].copy_from_slice(&mode.to_le_bytes());
    b[28..32].copy_from_slice(&UID.to_le_bytes());
    b[32..36].copy_from_slice(&UID.to_le_bytes());
    b[40..48].copy_from_slice(&rdev.to_le_bytes());
    b[48..56].copy_from_slice(&size.to_le_bytes());
    b[56..64].copy_from_slice(&4096u64.to_le_bytes());
    b[64..72].copy_from_slice(&size.div_ceil(512).to_le_bytes());
    for o in [72usize, 88, 104] {
        b[o..o + 8].copy_from_slice(&now.to_le_bytes());
    }
    b
}

fn stat_node(n: &Node) -> Result<[u8; 144], i64> {
    Ok(match n {
        Node::Dir(p) => stat_bytes(0o040755, 4096, ino(p), 0),
        Node::File(p) => {
            let size = memfs::size(p).or_else(|| bootfs::get(p).map(|d| d.len())).unwrap_or(0);
            let mode = if is_exec_file(p) { 0o100755 } else { 0o100644 };
            stat_bytes(mode, size as u64, ino(p), 0)
        }
        Node::Dev(d) => {
            let rdev = match d {
                Dev::Null => 1 << 8 | 3,
                Dev::Zero => 1 << 8 | 5,
                Dev::Random => 1 << 8 | 9,
                Dev::Tty => 136 << 8,
            };
            stat_bytes(0o020666, 0, rdev + 7, rdev)
        }
        Node::Missing(_) => return Err(ENOENT),
    })
}

fn stat_open(o: &Open) -> [u8; 144] {
    match o {
        Open::Tty(_) => stat_bytes(0o020620, 0, 99, 136 << 8),
        Open::Dev(d) => stat_node(&Node::Dev(*d)).unwrap_or([0; 144]),
        Open::File(f) => {
            let mode = if f.bytes().starts_with(b"\x7fELF") { 0o100755 } else { 0o100644 };
            stat_bytes(mode, f.bytes().len() as u64, ino(&f.path), 0)
        }
        Open::Dir { path, .. } => stat_bytes(0o040755, 4096, ino(path), 0),
        Open::Pipe(_) => stat_bytes(0o010600, 0, 77, 0),
        Open::Mem(m, _, _) => stat_bytes(0o100600, m.size.load(Ordering::SeqCst) as u64, Arc::as_ptr(m) as u64, 0),
        Open::Sock(_) | Open::Tcp(_) | Open::Unbound | Open::Dns(_) => stat_bytes(0o140777, 0, 78, 0),
        _ => stat_bytes(0o000600, 0, 79, 0),
    }
}

// ------------------------------------------------------------------ open

const O_ACCMODE: u32 = 3;
const O_CREAT: u32 = 0x40;
const O_EXCL: u32 = 0x80;
const O_TRUNC: u32 = 0x200;
const O_APPEND: u32 = 0x400;
const O_DIRECTORY: u32 = 0x1_0000;
const O_CLOEXEC: u32 = 0x8_0000;

fn open_node(n: Node, flags: u32, console: &Option<Arc<Endpoint>>) -> Result<Open, i64> {
    let write = flags & O_ACCMODE != 0;
    match n {
        Node::Dir(p) => {
            if write {
                return Err(EISDIR);
            }
            let ents = list_dir(&p);
            Ok(Open::Dir { path: p, ents, pos: 0 })
        }
        Node::Dev(Dev::Tty) => Ok(Open::Tty(console.clone())),
        Node::Dev(d) => Ok(Open::Dev(d)),
        Node::File(p) => {
            if flags & O_DIRECTORY != 0 {
                return Err(ENOTDIR);
            }
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return Err(EEXIST);
            }
            if write && !p.starts_with("home/") {
                return Err(EROFS);
            }
            let (stat, mut data) = file_bytes(&p).ok_or(ENOENT)?;
            let mut dirty = false;
            if write && flags & O_TRUNC != 0 && !data.is_empty() {
                data.clear();
                dirty = true;
            }
            let pos = if flags & O_APPEND != 0 { data.len() } else { 0 };
            Ok(Open::File(FileOpen { path: p, stat: if write { None } else { stat }, data, pos, flags, dirty }))
        }
        Node::Missing(Some(p)) if flags & O_CREAT != 0 => {
            memfs::write(&p, &[], false).map_err(errno)?;
            Ok(Open::File(FileOpen { path: p, stat: None, data: Vec::new(), pos: 0, flags, dirty: false }))
        }
        Node::Missing(_) if flags & O_CREAT != 0 => Err(EACCES),
        Node::Missing(_) => Err(ENOENT),
    }
}

fn sys_open(dirfd: u64, path: u64, flags: u64) -> R {
    let path = cstr(path)?;
    let (abs, n) = resolve_at(dirfd, &path)?;
    let lx = me();
    let cloexec = flags as u32 & O_CLOEXEC != 0;
    let special = {
        let l = lx.lock();
        let p = abs.replace(&format!("/proc/{}/", sched::current_pid()), "/proc/self/");
        proc_file(&p, &l)
    };
    if let Some(data) = special {
        let o = Open::File(FileOpen { path: String::new(), stat: None, data, pos: 0, flags: 0, dirty: false });
        let mut l = lx.lock();
        return add_fd(&mut l, Arc::new(Mutex::new(o)), cloexec, 0);
    }
    let selffd = abs.strip_prefix("/proc/self/fd/").or_else(|| abs.strip_prefix(&format!("/proc/{}/fd/", sched::current_pid())).map(|s| s));
    if let Some(n) = selffd.and_then(|s| s.parse::<u32>().ok()) {
        let d = get_fd(n as u64)?;
        let o = match &*d.lock() {
            Open::Mem(m, _, _) => Some(Open::Mem(m.clone(), 0, flags as u32 & O_ACCMODE == 0)),
            _ => None,
        };
        let d = match o {
            Some(o) => Arc::new(Mutex::new(o)),
            None => d,
        };
        let mut l = lx.lock();
        return add_fd(&mut l, d, cloexec, 0);
    }
    if let Some(name) = abs.strip_prefix("/dev/shm/") {
        let m = {
            let mut s = SHM_NAMES.lock();
            match s.get(name) {
                Some(m) => m.clone(),
                None if flags as u32 & O_CREAT != 0 => {
                    let m = MemObj::new();
                    s.insert(name.into(), m.clone());
                    m
                }
                None => return Err(ENOENT),
            }
        };
        let mut l = lx.lock();
        return add_fd(&mut l, Arc::new(Mutex::new(Open::Mem(m, 0, false))), cloexec, 0);
    }
    let console = lx.lock().console.clone();
    let o = open_node(n, flags as u32, &console)?;
    let mut l = lx.lock();
    add_fd(&mut l, Arc::new(Mutex::new(o)), flags as u32 & O_CLOEXEC != 0, 0)
}

// ------------------------------------------------------------ terminal

/// Terminal size the desktop's Terminal window reports.
pub static TERM_COLS: AtomicUsize = AtomicUsize::new(80);
pub static TERM_ROWS: AtomicUsize = AtomicUsize::new(30);

fn tty_write(ep: &Option<Arc<Endpoint>>, data: &[u8]) -> R {
    let Some(ep) = ep else {
        crate::serial_print!("{}", String::from_utf8_lossy(data));
        return Ok(data.len() as u64);
    };
    for chunk in data.chunks(MAX_MESSAGE) {
        let mut tries = 0;
        loop {
            match ep.send(chunk.to_vec(), None) {
                Ok(()) => break,
                Err((Error::QueueFull, _)) if tries < 10_000 => {
                    tries += 1;
                    if sched::kill_pending() {
                        return Err(EINTR);
                    }
                    sched::sleep_ms(1);
                }
                Err(_) => return Err(EIO),
            }
        }
    }
    Ok(data.len() as u64)
}

fn tty_read(ep: &Option<Arc<Endpoint>>, cap: usize) -> Result<Vec<u8>, i64> {
    let Some(ep) = ep else { return Ok(Vec::new()) };
    let tty = tty_for(ep);
    loop {
        {
            let mut t = tty.lock();
            if !t.ready.is_empty() {
                let n = cap.min(t.ready.len());
                if t.canon() {
                    // one line at a time
                    let end = t.ready.iter().position(|&b| b == b'\n').map_or(n, |i| (i + 1).min(n));
                    return Ok(t.ready.drain(..end).collect());
                }
                return Ok(t.ready.drain(..n).collect());
            }
            if t.eof {
                t.eof = false;
                return Ok(Vec::new());
            }
        }
        let msg = match ep.recv(MAX_MESSAGE, true) {
            Ok(m) => m,
            Err(RecvError::PeerClosed) => return Ok(Vec::new()),
            Err(RecvError::Interrupted) => return Err(EINTR),
            Err(_) => return Err(EIO),
        };
        let mut echo: Vec<u8> = Vec::new();
        let mut interrupt = false;
        {
            let mut t = tty.lock();
            let (canon, do_echo, isig) = (t.canon(), t.echo(), t.isig());
            for &b in &msg.data {
                if isig && b == 0x03 {
                    t.edit.clear();
                    t.ready.clear();
                    echo.extend_from_slice(b"^C\n");
                    interrupt = true;
                    break;
                }
                if !canon {
                    t.ready.push_back(b);
                    if do_echo {
                        echo.push(b);
                    }
                    continue;
                }
                match b {
                    0x04 => {
                        if t.edit.is_empty() {
                            t.eof = true;
                        } else {
                            let e = core::mem::take(&mut t.edit);
                            t.ready.extend(e);
                        }
                    }
                    0x08 | 0x7f => {
                        if t.edit.pop().is_some() && do_echo {
                            echo.extend_from_slice(b"\x08 \x08");
                        }
                    }
                    0x15 => {
                        while t.edit.pop().is_some() {
                            if do_echo {
                                echo.extend_from_slice(b"\x08 \x08");
                            }
                        }
                    }
                    b'\r' | b'\n' => {
                        let mut e = core::mem::take(&mut t.edit);
                        e.push(b'\n');
                        t.ready.extend(e);
                        if do_echo {
                            echo.push(b'\n');
                        }
                    }
                    _ => {
                        t.edit.push(b);
                        if do_echo {
                            echo.push(b);
                        }
                    }
                }
            }
        }
        if !echo.is_empty() {
            let _ = tty_write(&Some(ep.clone()), &echo);
        }
        if interrupt {
            // SIGINT's default action
            process::exit_current(process::Exit::Killed);
        }
    }
}

fn tty_readable(ep: &Option<Arc<Endpoint>>) -> bool {
    let Some(ep) = ep else { return true };
    let t = tty_for(ep);
    let t = t.lock();
    !t.ready.is_empty() || t.eof || ep.pending() > 0 || ep.peer_closed()
}

// -------------------------------------------------------------- read/write

fn do_read(d: &Desc, cap: usize) -> Result<Vec<u8>, i64> {
    let kind = match &*d.lock() {
        Open::Cdp(..) => 6,
        Open::Sock(_) | Open::Tcp(_) | Open::Unbound => 1,
        Open::Event(..) => 2,
        Open::Mem(..) => 3,
        Open::Dns(_) => 4,
        Open::Epoll(_) | Open::Inotify => 5,
        _ => 0,
    };
    match kind {
        1 => return sock_read(d, cap, false, false).map(|r| r.0),
        2 => loop {
            {
                let o = d.lock();
                let Open::Event(e, nb) = &*o else { unreachable!() };
                let mut c = e.count.lock();
                if *c > 0 {
                    let v = if e.sema { 1 } else { *c };
                    *c -= v;
                    return Ok(v.to_le_bytes().to_vec());
                }
                if *nb {
                    return Err(EAGAIN);
                }
            }
            if sched::kill_pending() {
                return Err(EINTR);
            }
            sched::sleep_ms(1);
        },
        3 => {
            let mut o = d.lock();
            let Open::Mem(m, pos, _) = &mut *o else { unreachable!() };
            let v = m.read(*pos, cap);
            *pos += v.len();
            return Ok(v);
        }
        4 => {
            let mut o = d.lock();
            let Open::Dns(q) = &mut *o else { unreachable!() };
            return q.pop_front().ok_or(EAGAIN);
        }
        5 => return Err(EAGAIN),
        6 => loop {
            let ep = {
                let mut o = d.lock();
                let Open::Cdp(ep, buf) = &mut *o else { unreachable!() };
                if !buf.is_empty() {
                    let n = cap.min(buf.len());
                    return Ok(buf.drain(..n).collect());
                }
                ep.clone()
            };
            match ep.recv(MAX_MESSAGE, true) {
                Ok(m) => {
                    let mut o = d.lock();
                    if let Open::Cdp(_, buf) = &mut *o {
                        buf.extend_from_slice(&m.data);
                    }
                }
                Err(RecvError::Interrupted) => return Err(EINTR),
                Err(_) => return Ok(Vec::new()),
            }
        },
        _ => {}
    }
    // Terminal and pipe reads block: do not hold the descriptor lock then.
    let (tty, pipe) = {
        let o = d.lock();
        match &*o {
            Open::Tty(ep) => (Some(ep.clone()), None),
            Open::Pipe(p) if !p.write => (None, Some(p.p.clone())),
            _ => (None, None),
        }
    };
    if let Some(ep) = tty {
        return tty_read(&ep, cap);
    }
    if let Some(p) = pipe {
        loop {
            {
                let mut b = p.buf.lock();
                if !b.is_empty() {
                    let n = cap.min(b.len());
                    return Ok(b.drain(..n).collect());
                }
            }
            if p.writers.load(Ordering::SeqCst) == 0 {
                return Ok(Vec::new());
            }
            if sched::kill_pending() {
                return Err(EINTR);
            }
            sched::sleep_ms(1);
        }
    }
    let mut o = d.lock();
    match &mut *o {
        Open::Dev(Dev::Null) => Ok(Vec::new()),
        Open::Dev(Dev::Zero) => Ok(vec![0; cap]),
        Open::Dev(Dev::Random) => Ok(random_bytes(cap.min(1 << 20))),
        Open::File(f) => {
            if f.flags & O_ACCMODE == 1 {
                return Err(EBADF);
            }
            let data = f.bytes();
            let start = f.pos.min(data.len());
            let n = (data.len() - start).min(cap);
            let v = data[start..start + n].to_vec();
            f.pos += n;
            Ok(v)
        }
        Open::Dir { .. } => Err(EISDIR),
        _ => Err(EBADF),
    }
}

fn do_write(d: &Desc, data: &[u8]) -> R {
    {
        let mut o = d.lock();
        match &mut *o {
            Open::Sock(_) | Open::Tcp(_) | Open::Unbound => {
                drop(o);
                return sock_write(d, data.to_vec(), Vec::new());
            }
            Open::Cdp(ep, _) => {
                let ep = Some(ep.clone());
                drop(o);
                return tty_write(&ep, data);
            }
            Open::Event(e, _) => {
                if data.len() < 8 {
                    return Err(EINVAL);
                }
                *e.count.lock() += u64::from_le_bytes(data[..8].try_into().unwrap());
                return Ok(8);
            }
            Open::Mem(m, pos, _) => {
                m.write(*pos, data).ok_or(ENOMEM)?;
                *pos += data.len();
                return Ok(data.len() as u64);
            }
            Open::Dns(q) => {
                if let Some(r) = dns_answer(data) {
                    q.push_back(r);
                }
                return Ok(data.len() as u64);
            }
            _ => {}
        }
    }
    let (tty, pipe) = {
        let o = d.lock();
        match &*o {
            Open::Tty(ep) => (Some(ep.clone()), None),
            Open::Pipe(p) if p.write => (None, Some(p.p.clone())),
            _ => (None, None),
        }
    };
    if let Some(ep) = tty {
        return tty_write(&ep, data);
    }
    if let Some(p) = pipe {
        let mut done = 0;
        while done < data.len() {
            if p.readers.load(Ordering::SeqCst) == 0 {
                return if done > 0 { Ok(done as u64) } else { Err(EPIPE) };
            }
            {
                let mut b = p.buf.lock();
                let room = PIPE_CAP.saturating_sub(b.len());
                let n = room.min(data.len() - done);
                b.extend(&data[done..done + n]);
                done += n;
            }
            if done < data.len() {
                if sched::kill_pending() {
                    return Err(EINTR);
                }
                sched::sleep_ms(1);
            }
        }
        return Ok(done as u64);
    }
    let mut o = d.lock();
    match &mut *o {
        Open::Dev(_) => Ok(data.len() as u64),
        Open::File(f) => {
            if f.flags & O_ACCMODE == 0 {
                return Err(EBADF);
            }
            if f.flags & O_APPEND != 0 {
                f.pos = f.data.len();
            }
            let end = f.pos + data.len();
            if end > quartz_abi::MAX_FILE {
                return Err(ENOSPC);
            }
            if f.data.len() < end {
                f.data.resize(end, 0);
            }
            let p = f.pos;
            f.data[p..end].copy_from_slice(data);
            f.pos = end;
            f.dirty = true;
            Ok(data.len() as u64)
        }
        Open::Dir { .. } => Err(EISDIR),
        _ => Err(EBADF),
    }
}

/// (readable, writable) right now.
fn ready(d: &Desc) -> (bool, bool) {
    let o = d.lock();
    match &*o {
        Open::Tty(ep) => {
            let ep = ep.clone();
            drop(o);
            (tty_readable(&ep), true)
        }
        Open::Pipe(p) => {
            let n = p.p.buf.lock().len();
            if p.write {
                (false, p.p.readers.load(Ordering::SeqCst) == 0 || n < PIPE_CAP)
            } else {
                (n > 0 || p.p.writers.load(Ordering::SeqCst) == 0, false)
            }
        }
        Open::Cdp(ep, buf) => (!buf.is_empty() || ep.pending() > 0 || ep.peer_closed(), true),
        Open::Sock(s) => (s.readable(), s.peer_open() || true),
        Open::Tcp(t) => (!t.rx.is_empty() || t.eof || t.k.is_some_and(|k| crate::net::tcp_readable(t.owner, k)), t.k.is_some()),
        Open::Event(e, _) => (*e.count.lock() > 0, true),
        Open::Dns(q) => (!q.is_empty(), true),
        Open::Epoll(_) | Open::Inotify | Open::Unbound => (false, true),
        _ => (true, true),
    }
}

// ------------------------------------------------------------- loading

struct Loaded {
    entry: u64,
    phdr: u64,
    phent: u64,
    phnum: u64,
    end: u64,
    interp: Option<String>,
}

fn u16_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?) as u64)
}
fn u32_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?) as u64)
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?).into()
}

/// Map an ELF executable or shared object (`ET_DYN` at `dyn_base`).
fn load_elf(a: &mut AddressSpace, f: &[u8], dyn_base: u64) -> Result<Loaded, i64> {
    if f.len() < 64 || &f[0..4] != b"\x7fELF" || f[4] != 2 || f[5] != 1 {
        return Err(ENOEXEC);
    }
    let ty = u16_at(f, 16).ok_or(ENOEXEC)?;
    if u16_at(f, 18) != Some(0x3e) || !(ty == 2 || ty == 3) {
        return Err(ENOEXEC);
    }
    let bias = if ty == 3 { dyn_base } else { 0 };
    let entry = u64_at(f, 24).ok_or(ENOEXEC)? + bias;
    let phoff = u64_at(f, 32).ok_or(ENOEXEC)? as usize;
    let phent = u16_at(f, 54).ok_or(ENOEXEC)? as usize;
    let phnum = u16_at(f, 56).ok_or(ENOEXEC)? as usize;
    if phent < 56 || phnum == 0 || phnum > 128 || phoff + phent * phnum > f.len() {
        return Err(ENOEXEC);
    }
    let mut pages: BTreeMap<u64, (bool, bool)> = BTreeMap::new();
    let mut segs = Vec::new();
    let (mut phdr, mut interp, mut end) = (0u64, None, 0u64);
    for i in 0..phnum {
        let p = phoff + i * phent;
        let kind = u32_at(f, p).unwrap_or(0);
        let flags = u32_at(f, p + 4).unwrap_or(0);
        let off = u64_at(f, p + 8).unwrap_or(0);
        let va = u64_at(f, p + 16).unwrap_or(0) + bias;
        let filesz = u64_at(f, p + 32).unwrap_or(0);
        let memsz = u64_at(f, p + 40).unwrap_or(0);
        match kind {
            1 if memsz > 0 => {
                if filesz > memsz || off + filesz > f.len() as u64 || va < 0x1000 || va + memsz > layout::STACK_TOP - STACK_BYTES - 0x10_0000 {
                    return Err(ENOEXEC);
                }
                let (w, x) = (flags & 2 != 0, flags & 1 != 0);
                let mut pg = va & !0xfff;
                while pg < va + memsz {
                    let e = pages.entry(pg).or_insert((false, false));
                    e.0 |= w;
                    e.1 |= x;
                    pg += 4096;
                }
                segs.push((va, off, filesz));
                if off <= phoff as u64 && (phoff as u64) < off + filesz {
                    phdr = va + (phoff as u64 - off);
                }
                end = end.max(va + memsz);
            }
            3 => {
                let s = f.get(off as usize..(off + filesz) as usize).ok_or(ENOEXEC)?;
                let s = s.split(|&b| b == 0).next().unwrap_or(b"");
                interp = Some(String::from_utf8_lossy(s).into_owned());
            }
            6 => phdr = va,
            _ => {}
        }
    }
    if segs.is_empty() {
        return Err(ENOEXEC);
    }
    for (&pg, &(w, x)) in &pages {
        // W^X: a page that is both keeps W (code is never written at load time)
        a.map_new(pg, w, x && !w).map_err(errno)?;
    }
    for (va, off, filesz) in segs {
        a.write_bytes(va, &f[off as usize..(off + filesz) as usize]).map_err(errno)?;
    }
    Ok(Loaded { entry, phdr, phent: phent as u64, phnum: phnum as u64, end, interp })
}

/// Build the Linux initial stack (argc, argv, envp, auxv, strings).
fn build_stack(a: &mut AddressSpace, argv: &[String], envp: &[String], m: &Loaded, base: u64, execfn: &str) -> Result<u64, i64> {
    let top = layout::STACK_TOP;
    let mut va = top - STACK_BYTES;
    while va < top {
        a.map_new(va, true, false).map_err(errno)?;
        va += 4096;
    }
    let mut sp = top;
    let mut push_str = |a: &mut AddressSpace, s: &[u8]| -> Result<u64, i64> {
        sp -= s.len() as u64 + 1;
        let mut v = s.to_vec();
        v.push(0);
        a.write_bytes(sp, &v).map_err(errno)?;
        Ok(sp)
    };
    let execfn_p = push_str(a, execfn.as_bytes())?;
    let platform = push_str(a, b"x86_64")?;
    let mut envs = Vec::new();
    for e in envp.iter().rev() {
        envs.push(push_str(a, e.as_bytes())?);
    }
    envs.reverse();
    let mut args = Vec::new();
    for s in argv.iter().rev() {
        args.push(push_str(a, s.as_bytes())?);
    }
    args.reverse();
    let rnd = push_str(a, &random_bytes(16))? ;
    if top - sp > 256 * 1024 {
        return Err(E2BIG);
    }
    let hwcap = unsafe { core::arch::x86_64::__cpuid(1) }.edx as u64;
    let aux: [(u64, u64); 18] = [
        (3, m.phdr),
        (4, m.phent),
        (5, m.phnum),
        (6, 4096),
        (7, base),
        (8, 0),
        (9, m.entry),
        (11, UID as u64),
        (12, UID as u64),
        (13, UID as u64),
        (14, UID as u64),
        (15, platform),
        (16, hwcap),
        (17, 100),
        (23, 0),
        (25, rnd),
        (31, execfn_p),
        (0, 0),
    ];
    let mut words: Vec<u64> = Vec::new();
    words.push(argv.len() as u64);
    words.extend(&args);
    words.push(0);
    words.extend(&envs);
    words.push(0);
    for (k, v) in aux {
        words.push(k);
        words.push(v);
    }
    let mut sp = (sp - 64 - words.len() as u64 * 8) & !0xf;
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    a.write_bytes(sp, &bytes).map_err(errno)?;
    sp &= !0xf;
    Ok(sp)
}

const E2BIG: i64 = 7;

/// A file's contents by Linux path (for the interpreter and `execve`).
/// Boot-image files are used in place (Chrome and FFmpeg are hundreds of
/// megabytes); files from home/ are copied.
fn read_linux_file(lp: &str, exe: &str) -> Result<(String, alloc::borrow::Cow<'static, [u8]>), i64> {
    match map_path(lp, exe) {
        Node::File(p) => match file_bytes(&p) {
            Some((Some(s), _)) => Ok((p, alloc::borrow::Cow::Borrowed(s))),
            Some((None, d)) => Ok((p, alloc::borrow::Cow::Owned(d))),
            None => Err(ENOENT),
        },
        Node::Dir(_) => Err(EACCES),
        _ => Err(ENOENT),
    }
}

/// New address space with `file` loaded: (aspace, entry, stack, brk base).
fn build_image(file: &[u8], argv: &[String], envp: &[String], execfn: &str) -> Result<(AddressSpace, u64, u64, u64), i64> {
    let mut a = AddressSpace::new().map_err(errno)?;
    a.limit = LINUX_PAGES;
    a.allow_wx = true;
    let main = load_elf(&mut a, file, PIE_BASE)?;
    let (entry, base) = match &main.interp {
        Some(ip) => {
            let (_, data) = read_linux_file(ip, "").map_err(|e| {
                serial_println!("linux: {execfn} needs {ip}, which is not installed");
                e
            })?;
            let il = load_elf(&mut a, &data, INTERP_BASE)?;
            (il.entry, INTERP_BASE)
        }
        None => (main.entry, 0),
    };
    let sp = build_stack(&mut a, argv, envp, &main, base, execfn)?;
    let brk = (main.end + 0xfff) & !0xfff;
    Ok((a, entry, sp, brk))
}

fn default_env() -> Vec<String> {
    [
        "PATH=/bin:/usr/bin:/sbin:/usr/sbin",
        "HOME=/home",
        "USER=you",
        "LOGNAME=you",
        "SHELL=/bin/sh",
        "TERM=vt102",
        "PWD=/home",
        "LANG=C.UTF-8",
        "HOSTNAME=quartz",
        "PS1=\\u@quartz:\\w\\$ ",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn start_regs(entry: u64, sp: u64) -> [u64; 16] {
    let mut r = [0u64; 16];
    r[13] = 0x202;
    r[14] = entry;
    r[15] = sp;
    r
}

/// Linux view of a QuartzOS program path.
fn linux_name(p: &str) -> String {
    if p == "linux/busybox" {
        return "/bin/busybox".into();
    }
    if let Some(n) = p.strip_prefix("linux/opt/") {
        return format!("/opt/{n}");
    }
    if let Some(n) = p.strip_prefix("linux/bin/") {
        return format!("/bin/{n}");
    }
    format!("/{p}")
}

/// Start a Linux program (from `process::spawn`).
pub fn spawn(path: &str, file: &[u8], args: &[&[u8]], bootstrap: Option<Object>, parent: u64) -> Result<u64, Error> {
    let exe = linux_name(path);
    let mut argv = vec![exe.clone()];
    for a in args {
        argv.push(String::from_utf8_lossy(a).into_owned());
    }
    let (aspace, entry, sp, brk) = build_image(file, &argv, &default_env(), &exe).map_err(|e| {
        serial_println!("linux: cannot start {path}: errno {e}");
        if e == ENOENT { Error::NotFound } else { Error::NotExecutable }
    })?;
    let console = match &bootstrap {
        Some(Object::Channel(ep)) => Some(ep.clone()),
        _ => None,
    };
    let pid = process::register(parent, &exe, aspace, vec![bootstrap])?;
    let tty: Desc = Arc::new(Mutex::new(Open::Tty(console.clone())));
    let cdp = args.iter().any(|a| *a == b"--remote-debugging-pipe");
    let fds: Vec<Option<Fd>> = match (&console, cdp) {
        // a program driven over Chrome's DevTools pipe: the channel carries
        // the protocol; its own output goes to the kernel log
        (Some(ep), true) => {
            let null: Desc = Arc::new(Mutex::new(Open::Dev(Dev::Null)));
            let log: Desc = Arc::new(Mutex::new(Open::Tty(None)));
            let pipe: Desc = Arc::new(Mutex::new(Open::Cdp(ep.clone(), Vec::new())));
            vec![Some(Fd { d: null, cloexec: false }), Some(Fd { d: log.clone(), cloexec: false }), Some(Fd { d: log, cloexec: false }), Some(Fd { d: pipe.clone(), cloexec: false }), Some(Fd { d: pipe, cloexec: false })]
        }
        _ => (0..3).map(|_| Some(Fd { d: tty.clone(), cloexec: false })).collect(),
    };
    // A shell starts in /home; a tool started from the QuartzOS shell starts
    // at / so its paths mean the same as QuartzOS paths (home/Downloads/...).
    let interactive = args.is_empty() || args.first().is_some_and(|a| *a == b"sh" || *a == b"ash");
    let cwd = if interactive { "/home" } else { "/" };
    VMS.lock().insert(pid, Arc::new(crate::sync::IrqMutex::new(VmState { vmas: BTreeMap::new(), mmap_next: MMAP_START })));
    let lx = Lx { fds, cwd: cwd.into(), brk_base: brk, brk, console, exe: exe.clone(), pgid: pid, umask: 0o022 };
    PROCS.lock().insert(pid, Arc::new(Mutex::new(lx)));
    match process::start_linux_thread(pid, start_regs(entry, sp), 0) {
        Ok(_) => {
            serial_println!("linux: started pid {pid} {exe} (entry {entry:#x})");
            Ok(pid)
        }
        Err(e) => {
            PROCS.lock().remove(&pid);
            process::unregister(pid);
            Err(e)
        }
    }
}

// ------------------------------------------------------------- dispatch

/// The last system calls of each Linux process (printed when it crashes).
static TRACE: crate::sync::IrqMutex<BTreeMap<u64, VecDeque<(u64, u64, u64, u64, u64, u64, i64)>>> = crate::sync::IrqMutex::new(BTreeMap::new());

/// Print the last system calls of `pid` (after a crash).
pub fn dump_trace(pid: u64) {
    let t = TRACE.lock().remove(&pid);
    if let Some(t) = t {
        for (nr, a0, a1, a2, a3, a4, r) in t {
            serial_println!("linux: trace {nr} ({a0:#x}, {a1:#x}, {a2:#x}, {a3:#x}, {a4:#x}) = {r}");
        }
    }
}

/// Entry from `syscall::dispatch` for threads of Linux processes.
pub fn syscall(f: &mut Frame) {
    let nr = f.rax;
    let a = [f.rdi, f.rsi, f.rdx, f.r10, f.r8, f.r9];
    let pid = sched::current_pid();
    let r = match nr {
        59 => sys_execve(f, a[0], a[1], a[2]),
        322 => match cstr(a[1]) {
            Ok(p) if p.starts_with('/') || a[0] as i32 == -100 => sys_execve_path(f, p, a[2], a[3]),
            Ok(_) => Err(ENOSYS),
            Err(e) => Err(e),
        },
        56 => sys_clone(f, a[0], a[1], a[2], a[3], a[4]),
        57 | 58 => sys_clone(f, 17, 0, 0, 0, 0),
        _ => call(nr, a),
    };
    f.rax = match r {
        Ok(v) => v,
        Err(e) => (-e) as u64,
    };
    let mut t = TRACE.lock();
    let q = t.entry(pid).or_default();
    if q.len() >= 40 {
        q.pop_front();
    }
    q.push_back((nr, a[0], a[1], a[2], a[3], a[4], f.rax as i64));
}

fn unsupported(nr: u64) -> R {
    static SEEN: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
    if SEEN.lock().insert(nr) {
        serial_println!("linux: pid {} used unsupported system call {nr}", sched::current_pid());
    }
    Err(ENOSYS)
}

fn call(nr: u64, a: [u64; 6]) -> R {
    match nr {
        0 => {
            let d = get_fd(a[0])?;
            let v = do_read(&d, (a[2] as usize).min(1 << 20))?;
            wr(a[1], &v)?;
            Ok(v.len() as u64)
        }
        1 => {
            let d = get_fd(a[0])?;
            let data = rd(a[1], (a[2] as usize).min(1 << 20))?;
            do_write(&d, &data)
        }
        2 => sys_open(-100i64 as u64, a[0], a[1]),
        85 => sys_open(-100i64 as u64, a[0], (O_CREAT | O_TRUNC | 1) as u64), // creat
        257 => sys_open(a[0], a[1], a[2]),
        3 => {
            let lx = me();
            let mut l = lx.lock();
            match l.fds.get_mut(a[0] as u32 as usize) {
                Some(s @ Some(_)) => {
                    let old = s.take();
                    drop(l);
                    drop(old);
                    Ok(0)
                }
                _ => Err(EBADF),
            }
        }
        4 | 6 => {
            let p = cstr(a[0])?;
            let (_, n) = resolve(&p);
            wr(a[1], &stat_node(&n)?)?;
            Ok(0)
        }
        5 => {
            let d = get_fd(a[0])?;
            let st = stat_open(&d.lock());
            wr(a[1], &st)?;
            Ok(0)
        }
        262 => {
            let p = cstr(a[1])?;
            if p.is_empty() && a[3] & 0x1000 != 0 {
                let d = get_fd(a[0])?;
                let st = stat_open(&d.lock());
                wr(a[2], &st)?;
                return Ok(0);
            }
            let (_, n) = resolve_at(a[0], &p)?;
            wr(a[2], &stat_node(&n)?)?;
            Ok(0)
        }
        8 => sys_lseek(a[0], a[1] as i64, a[2]),
        9 => sys_mmap(a[0], a[1], a[2], a[3], a[4], a[5]),
        10 => sys_mprotect(a[0], a[1], a[2]),
        11 => sys_munmap(a[0], a[1]),
        28 => sys_madvise(a[0], a[1], a[2]),
        41 => sys_socket(a[0], a[1], a[2]),
        42 => sys_connect(a[0], a[1], a[2]),
        43 | 288 => Err(EAGAIN), // accept: nothing listens
        44 => {
            let d = get_fd(a[0])?;
            let data = rd(a[1], (a[2] as usize).min(1 << 22))?;
            sock_write(&d, data, Vec::new())
        }
        45 => {
            let d = get_fd(a[0])?;
            let (v, _) = sock_read(&d, (a[2] as usize).min(1 << 22), a[3] & 0x40 != 0, a[3] & 2 != 0)?;
            wr(a[1], &v)?;
            if a[4] != 0 && a[5] != 0 {
                wr(a[5], &0u32.to_le_bytes())?;
            }
            Ok(v.len() as u64)
        }
        46 => sys_sendmsg(a[0], a[1], a[2]),
        307 => {
            // sendmmsg (glibc sends the A and AAAA queries together)
            let n = a[2].min(64);
            let mut done = 0;
            for i in 0..n {
                let hdr = a[1] + i * 64;
                let r = sys_sendmsg(a[0], hdr, a[3])?;
                wr(hdr + 56, &(r as u32).to_le_bytes())?;
                done += 1;
            }
            Ok(done)
        }
        47 => sys_recvmsg(a[0], a[1], a[2]),
        48 | 49 | 50 | 54 => Ok(0), // shutdown, bind, listen, setsockopt
        51 | 52 => {
            if a[1] != 0 {
                let mut b = [0u8; 16];
                b[0] = 2;
                wr(a[1], &b)?;
                wr(a[2], &16u32.to_le_bytes())?;
            }
            Ok(0)
        }
        53 => sys_socketpair(a[0], a[1], a[2], a[3]),
        55 => {
            if a[3] != 0 {
                wr(a[3], &0u32.to_le_bytes())?;
                wr(a[4], &4u32.to_le_bytes())?;
            }
            Ok(0)
        }
        213 | 291 => sys_epoll_create(if nr == 291 { a[0] } else { 0 }),
        233 => sys_epoll_ctl(a[0], a[1], a[2], a[3]),
        232 | 281 => sys_epoll_wait(a[0], a[1], a[2], a[3] as i32 as i64),
        441 => sys_epoll_wait(a[0], a[1], a[2], if a[3] == 0 { -1 } else { timespec_ms(a[3])? as i64 }),
        284 | 290 => sys_eventfd(a[0], if nr == 290 { a[1] } else { 0 }),
        319 => {
            if a[1] & !(0x1f | 0x3f << 26) != 0 {
                return Err(EINVAL); // unknown flags (Chrome probes with ~0)
            }
            sys_memfd(a[1])
        }
        253 | 294 => {
            let lx = me();
            let mut l = lx.lock();
            add_fd(&mut l, Arc::new(Mutex::new(Open::Inotify)), nr == 294 && a[0] & 0x8_0000 != 0, 0)
        }
        254 => Ok(1),
        255 => Ok(0),
        203 | 141 | 140 | 160 | 285 | 221 | 26 | 325 | 149 | 150 => Ok(0),
        12 => sys_brk(a[0]),
        13 => {
            if a[2] != 0 {
                wr(a[2], &[0u8; 32])?;
            }
            Ok(0)
        }
        14 => {
            if a[2] != 0 {
                wr(a[2], &vec![0u8; (a[3] as usize).clamp(8, 128)])?;
            }
            Ok(0)
        }
        16 => sys_ioctl(a[0], a[1], a[2]),
        17 | 18 => sys_pio(nr == 18, a[0], a[1], a[2], a[3]),
        19 | 20 => sys_iov(nr == 20, a[0], a[1], a[2]),
        21 => sys_access(-100i64 as u64, a[0], a[1]),
        269 | 439 => sys_access(a[0], a[1], a[2]),
        22 | 293 => sys_pipe(a[0], if nr == 293 { a[1] } else { 0 }),
        23 => sys_select(a[0], a[1], a[2], a[3], if a[4] != 0 { Some(timeval_ms(a[4])?) } else { None }),
        270 => sys_select(a[0], a[1], a[2], a[3], if a[4] != 0 { Some(timespec_ms(a[4])?) } else { None }),
        7 => sys_poll(a[0], a[1], if (a[2] as i32) < 0 { None } else { Some(a[2] as u32 as u64) }),
        271 => sys_poll(a[0], a[1], if a[2] != 0 { Some(timespec_ms(a[2])?) } else { None }),
        24 => {
            sched::yield_now();
            Ok(0)
        }
        25 => Err(ENOMEM),
        27 | 151 | 152 => Ok(0),
        32 => sys_dup(a[0], None, 0),
        33 => sys_dup(a[0], Some(a[1]), 0),
        292 => {
            if a[0] == a[1] {
                return Err(EINVAL);
            }
            sys_dup(a[0], Some(a[1]), a[2])
        }
        34 => loop {
            if sched::kill_pending() {
                return Err(EINTR);
            }
            sched::sleep_ms(100);
        },
        35 => {
            let ms = timespec_ms(a[0])?;
            sched::sleep_ms(ms);
            if a[1] != 0 {
                wr(a[1], &[0u8; 16])?;
            }
            Ok(0)
        }
        230 => {
            let t = timespec_ms(a[2])?;
            let ms = if a[1] & 1 != 0 {
                let now = if a[0] == 0 { unix_ms() } else { crate::apic::now_ms() };
                t.saturating_sub(now)
            } else {
                t
            };
            sched::sleep_ms(ms);
            Ok(0)
        }
        37 => Ok(0),
        39 => Ok(sched::current_pid()),
        110 => Ok(process::ppid(sched::current_pid())),
        186 => Ok(linux_tid()),
        40 => sys_sendfile(a[0], a[1], a[2], a[3]),
        60 => sys_exit_thread(a[0] as i32),
        231 => process::exit_current(process::Exit::Code(a[0] as i32 & 0xff)),
        61 => sys_wait4(a[0] as i64, a[1], a[2], a[3]),
        62 => sys_kill(a[0] as i64, a[1]),
        200 | 234 => {
            let me_pid = sched::current_pid();
            let target = if nr == 234 { a[1] } else { a[0] };
            let sig = if nr == 234 { a[2] } else { a[1] };
            if sig == 0 {
                return Ok(0);
            }
            if target == me_pid || target == linux_tid() {
                serial_println!("linux: pid {me_pid} ended itself with signal {sig}");
                dump_trace(me_pid);
                process::exit_current(process::Exit::Killed);
            }
            Ok(0)
        }
        63 => sys_uname(a[0]),
        72 => sys_fcntl(a[0], a[1], a[2]),
        74 | 75 | 162 => {
            if nr != 162 {
                let d = get_fd(a[0])?;
                let mut g = d.lock();
                if let Open::File(f) = &mut *g {
                    f.flush();
                }
            }
            Ok(0)
        }
        76 => {
            let p = cstr(a[0])?;
            let (_, n) = resolve(&p);
            match n {
                Node::File(p) if p.starts_with("home/") => {
                    let mut d = memfs::read(&p).unwrap_or_default();
                    d.resize(a[1] as usize, 0);
                    memfs::write(&p, &d, false).map_err(errno)?;
                    Ok(0)
                }
                Node::File(_) => Err(EROFS),
                _ => Err(ENOENT),
            }
        }
        77 => {
            let d = get_fd(a[0])?;
            let mut g = d.lock();
            let r = match &mut *g {
                Open::Mem(m, _, _) => m.truncate(a[1] as usize).map(|_| 0).ok_or(ENOMEM),
                Open::File(f) if f.flags & O_ACCMODE != 0 => {
                    f.data.resize((a[1] as usize).min(quartz_abi::MAX_FILE), 0);
                    f.dirty = true;
                    Ok(0)
                }
                _ => Err(EINVAL),
            };
            r
        }
        _ => call2(nr, a),
    }
}

fn call2(nr: u64, a: [u64; 6]) -> R {
    match nr {
        // known and deliberately absent: rseq, clone3, statx, getdents,
        // io_uring, landlock (callers fall back)
        78 | 334 | 435 | 332 | 425 | 444 => Err(ENOSYS),
        217 => sys_getdents64(a[0], a[1], a[2]),
        79 => {
            let cwd = me().lock().cwd.clone();
            if cwd.len() + 1 > a[1] as usize {
                return Err(ERANGE);
            }
            let mut b = cwd.into_bytes();
            b.push(0);
            wr(a[0], &b)?;
            Ok(b.len() as u64)
        }
        80 => {
            let p = cstr(a[0])?;
            let (abs, n) = resolve(&p);
            match n {
                Node::Dir(_) => {
                    me().lock().cwd = abs;
                    Ok(0)
                }
                Node::Missing(_) => Err(ENOENT),
                _ => Err(ENOTDIR),
            }
        }
        81 => {
            let d = get_fd(a[0])?;
            let p = match &*d.lock() {
                Open::Dir { path, .. } => linux_path_of(path),
                _ => return Err(ENOTDIR),
            };
            me().lock().cwd = p;
            Ok(0)
        }
        82 => sys_rename(-100i64 as u64, a[0], -100i64 as u64, a[1]),
        264 | 316 => sys_rename(a[0], a[1], a[2], a[3]),
        83 => sys_mkdir(-100i64 as u64, a[0]),
        258 => sys_mkdir(a[0], a[1]),
        84 => sys_unlink(-100i64 as u64, a[0], true),
        87 => sys_unlink(-100i64 as u64, a[0], false),
        263 => sys_unlink(a[0], a[1], a[2] & 0x200 != 0),
        86 | 88 | 265 | 266 | 133 | 259 => Err(EPERM),
        89 => sys_readlink(-100i64 as u64, a[0], a[1], a[2]),
        267 => sys_readlink(a[0], a[1], a[2], a[3]),
        90 | 91 | 92 | 93 | 94 | 260 | 268 | 280 | 132 | 235 => Ok(0),
        95 => {
            let lx = me();
            let mut l = lx.lock();
            let old = l.umask;
            l.umask = a[0] as u32 & 0o777;
            Ok(old as u64)
        }
        96 => {
            if a[0] != 0 {
                let ms = unix_ms();
                let mut b = [0u8; 16];
                b[0..8].copy_from_slice(&(ms / 1000).to_le_bytes());
                b[8..16].copy_from_slice(&((ms % 1000) * 1000).to_le_bytes());
                wr(a[0], &b)?;
            }
            Ok(0)
        }
        201 => {
            let s = unix_ms() / 1000;
            if a[0] != 0 {
                wr(a[0], &s.to_le_bytes())?;
            }
            Ok(s)
        }
        228 => {
            let ms = if matches!(a[0], 0 | 5 | 8 | 11) { unix_ms() } else { crate::apic::now_ms() };
            put_timespec(a[1], ms)?;
            Ok(0)
        }
        229 => {
            if a[1] != 0 {
                put_timespec(a[1], 1)?;
            }
            Ok(0)
        }
        97 => sys_rlimit(a[0], a[1]),
        302 => {
            if a[3] != 0 {
                sys_rlimit(a[1], a[3])?;
            }
            Ok(0)
        }
        98 => {
            wr(a[1], &[0u8; 144])?;
            Ok(0)
        }
        99 => {
            let si = process::sys_info();
            let mut b = [0u8; 112];
            b[0..8].copy_from_slice(&(crate::apic::now_ms() / 1000).to_le_bytes());
            b[32..40].copy_from_slice(&si.mem_total.to_le_bytes());
            b[40..48].copy_from_slice(&si.mem_free.to_le_bytes());
            b[80..82].copy_from_slice(&(si.process_count as u16).to_le_bytes());
            b[104..108].copy_from_slice(&1u32.to_le_bytes());
            wr(a[0], &b)?;
            Ok(0)
        }
        100 => {
            if a[0] != 0 {
                wr(a[0], &[0u8; 32])?;
            }
            Ok(crate::apic::now_ms() / 10)
        }
        102 | 104 | 107 | 108 => Ok(UID as u64),
        105 | 106 | 113 | 114 | 116 | 117 | 119 | 122 | 123 => Ok(0),
        115 => Ok(0),
        118 | 120 => {
            for p in [a[0], a[1], a[2]] {
                if p != 0 {
                    wr(p, &UID.to_le_bytes())?;
                }
            }
            Ok(0)
        }
        109 => {
            let pid = sched::current_pid();
            let target = if a[0] == 0 { pid } else { a[0] };
            let pg = if a[1] == 0 { target } else { a[1] };
            let l = PROCS.lock().get(&target).cloned().ok_or(ESRCH)?;
            l.lock().pgid = pg;
            Ok(0)
        }
        111 => Ok(me().lock().pgid),
        121 => {
            let pid = if a[0] == 0 { sched::current_pid() } else { a[0] };
            let l = PROCS.lock().get(&pid).cloned().ok_or(ESRCH)?;
            let g = l.lock().pgid;
            Ok(g)
        }
        112 => {
            let pid = sched::current_pid();
            me().lock().pgid = pid;
            Ok(pid)
        }
        124 => Ok(me().lock().pgid),
        131 => {
            if a[1] != 0 {
                let mut b = [0u8; 24];
                b[8..12].copy_from_slice(&2u32.to_le_bytes()); // SS_DISABLE
                wr(a[1], &b)?;
            }
            Ok(0)
        }
        15 => Err(ENOSYS),
        135 => Ok(0),
        137 | 138 => {
            let mut b = [0u8; 120];
            b[0..8].copy_from_slice(&0x0102_1994u64.to_le_bytes());
            b[8..16].copy_from_slice(&4096u64.to_le_bytes());
            let (used, _) = memfs::usage();
            let total = (quartz_abi::HOME_CAPACITY / 4096) as u64;
            b[16..24].copy_from_slice(&total.to_le_bytes());
            let free = total.saturating_sub(used as u64 / 4096);
            b[24..32].copy_from_slice(&free.to_le_bytes());
            b[32..40].copy_from_slice(&free.to_le_bytes());
            b[64..72].copy_from_slice(&255u64.to_le_bytes());
            b[72..80].copy_from_slice(&4096u64.to_le_bytes());
            wr(a[1], &b)?;
            Ok(0)
        }
        157 => {
            if a[0] == 16 && a[1] != 0 {
                wr(a[1], b"linux\0")?;
            }
            Ok(0)
        }
        158 => match a[0] {
            0x1002 => {
                sched::set_fs_base(a[1]);
                Ok(0)
            }
            0x1003 => {
                wr(a[1], &sched::fs_base().to_le_bytes())?;
                Ok(0)
            }
            _ => Err(EINVAL),
        },
        202 => sys_futex(a[0], a[1], a[2], a[3], a[4]),
        204 => {
            let n = (a[1] as usize).min(128);
            let mut m = vec![0u8; n];
            if n > 0 {
                m[0] = 1;
            }
            wr(a[2], &m)?;
            Ok(n as u64)
        }
        203 => Ok(0),
        309 => {
            if a[0] != 0 {
                wr(a[0], &0u32.to_le_bytes())?;
            }
            if a[1] != 0 {
                wr(a[1], &0u32.to_le_bytes())?;
            }
            Ok(0)
        }
        218 => {
            CLEAR_TID.lock().insert(sched::current_tid(), a[0]);
            Ok(linux_tid())
        }
        273 => Ok(0),
        318 => {
            let n = (a[1] as usize).min(1 << 20);
            wr(a[0], &random_bytes(n))?;
            Ok(n as u64)
        }
        436 => {
            let lx = me();
            let mut l = lx.lock();
            let hi = (a[1] as usize).min(l.fds.len().saturating_sub(1));
            let mut taken = Vec::new();
            for i in a[0] as usize..=hi {
                if a[2] & 4 != 0 {
                    if let Some(Some(f)) = l.fds.get_mut(i) {
                        f.cloexec = true;
                    }
                } else if let Some(s) = l.fds.get_mut(i) {
                    taken.push(s.take());
                }
            }
            drop(l);
            drop(taken);
            Ok(0)
        }
        _ => unsupported(nr),
    }
}

// ---------------------------------------------------------- file calls

fn sys_lseek(fd: u64, off: i64, whence: u64) -> R {
    let d = get_fd(fd)?;
    let mut o = d.lock();
    match &mut *o {
        Open::File(f) => {
            let base = match whence {
                0 => 0,
                1 => f.pos as i64,
                2 => f.bytes().len() as i64,
                _ => return Err(EINVAL),
            };
            let n = base + off;
            if n < 0 {
                return Err(EINVAL);
            }
            f.pos = n as usize;
            Ok(n as u64)
        }
        Open::Dir { pos, .. } => {
            if whence == 0 && off >= 0 {
                *pos = off as usize;
                Ok(off as u64)
            } else {
                Err(EINVAL)
            }
        }
        Open::Dev(_) => Ok(0),
        _ => Err(ESPIPE),
    }
}

fn sys_pio(write: bool, fd: u64, buf: u64, n: u64, off: u64) -> R {
    let d = get_fd(fd)?;
    let mut o = d.lock();
    let Open::File(f) = &mut *o else { return Err(ESPIPE) };
    let off = off as usize;
    if write {
        if f.flags & O_ACCMODE == 0 {
            return Err(EBADF);
        }
        let data = rd(buf, (n as usize).min(1 << 20))?;
        let end = off + data.len();
        if end > quartz_abi::MAX_FILE {
            return Err(ENOSPC);
        }
        if f.data.len() < end {
            f.data.resize(end, 0);
        }
        f.data[off..end].copy_from_slice(&data);
        f.dirty = true;
        Ok(data.len() as u64)
    } else {
        let data = f.bytes();
        let s = off.min(data.len());
        let k = (data.len() - s).min(n as usize);
        let v = data[s..s + k].to_vec();
        drop(o);
        wr(buf, &v)?;
        Ok(k as u64)
    }
}

fn sys_iov(write: bool, fd: u64, iov: u64, cnt: u64) -> R {
    let d = get_fd(fd)?;
    let mut total = 0u64;
    for i in 0..cnt.min(1024) {
        let base = rd_u64(iov + i * 16)?;
        let len = rd_u64(iov + i * 16 + 8)? as usize;
        if len == 0 {
            continue;
        }
        if write {
            let data = rd(base, len.min(1 << 20))?;
            let n = do_write(&d, &data)?;
            total += n;
            if (n as usize) < data.len() {
                break;
            }
        } else {
            let v = do_read(&d, len.min(1 << 20))?;
            wr(base, &v)?;
            total += v.len() as u64;
            if v.len() < len {
                break;
            }
        }
    }
    Ok(total)
}

fn sys_sendfile(out: u64, inp: u64, offp: u64, count: u64) -> R {
    let src = get_fd(inp)?;
    let dst = get_fd(out)?;
    let data = if offp != 0 {
        let off = rd_u64(offp)? as usize;
        let o = src.lock();
        let Open::File(f) = &*o else { return Err(EINVAL) };
        let b = f.bytes();
        let s = off.min(b.len());
        let v = b[s..(s + count as usize).min(b.len())].to_vec();
        drop(o);
        wr(offp, &((off + v.len()) as u64).to_le_bytes())?;
        v
    } else {
        do_read(&src, (count as usize).min(1 << 20))?
    };
    do_write(&dst, &data)
}

fn sys_access(dirfd: u64, path: u64, mode: u64) -> R {
    let p = cstr(path)?;
    let (_, n) = resolve_at(dirfd, &p)?;
    match n {
        Node::Missing(_) => Err(ENOENT),
        Node::File(p) => {
            if mode & 2 != 0 && !p.starts_with("home/") {
                return Err(EROFS);
            }
            if mode & 1 != 0 && !is_exec_file(&p) {
                return Err(EACCES);
            }
            Ok(0)
        }
        Node::Dir(p) => {
            if mode & 2 != 0 && !(p == "home" || p.starts_with("home/")) {
                return Err(EROFS);
            }
            Ok(0)
        }
        Node::Dev(_) => Ok(0),
    }
}

fn sys_pipe(fds: u64, flags: u64) -> R {
    let p = Arc::new(Pipe { buf: Mutex::new(VecDeque::new()), readers: AtomicUsize::new(0), writers: AtomicUsize::new(0) });
    let r: Desc = Arc::new(Mutex::new(Open::Pipe(PipeEnd::new(&p, false))));
    let w: Desc = Arc::new(Mutex::new(Open::Pipe(PipeEnd::new(&p, true))));
    let cloexec = flags & O_CLOEXEC as u64 != 0;
    let lx = me();
    let mut l = lx.lock();
    let a = add_fd(&mut l, r, cloexec, 0)?;
    let b = match add_fd(&mut l, w, cloexec, 0) {
        Ok(b) => b,
        Err(e) => {
            l.fds[a as usize] = None;
            return Err(e);
        }
    };
    drop(l);
    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&(a as u32).to_le_bytes());
    out[4..8].copy_from_slice(&(b as u32).to_le_bytes());
    wr(fds, &out)?;
    Ok(0)
}

fn sys_dup(fd: u64, to: Option<u64>, flags: u64) -> R {
    let lx = me();
    let mut l = lx.lock();
    let fd = fd as u32 as u64;
    let d = l.fds.get(fd as usize).and_then(|f| f.as_ref()).map(|f| f.d.clone()).ok_or(EBADF)?;
    let cloexec = flags & O_CLOEXEC as u64 != 0;
    let to = to.map(|t| t as u32 as u64);
    match to {
        None => add_fd(&mut l, d, false, 0),
        Some(t) => {
            if t == fd {
                return Ok(t);
            }
            if t >= 1024 {
                return Err(EBADF);
            }
            if l.fds.len() <= t as usize {
                l.fds.resize(t as usize + 1, None);
            }
            let old = l.fds[t as usize].replace(Fd { d, cloexec });
            drop(l);
            drop(old);
            Ok(t)
        }
    }
}

fn sys_fcntl(fd: u64, cmd: u64, arg: u64) -> R {
    let lx = me();
    let mut l = lx.lock();
    let ent = l.fds.get_mut(fd as u32 as usize).and_then(|f| f.as_mut()).ok_or(EBADF)?;
    match cmd {
        0 | 1030 => {
            let d = ent.d.clone();
            add_fd(&mut l, d, cmd == 1030, arg as usize)
        }
        1 => Ok(ent.cloexec as u64),
        2 => {
            ent.cloexec = arg & 1 != 0;
            Ok(0)
        }
        3 => {
            let d = ent.d.clone();
            drop(l);
            let fl = match &*d.lock() {
                Open::File(f) => f.flags as u64 & !(O_CLOEXEC as u64),
                Open::Pipe(p) => p.write as u64,
                Open::Mem(_, _, ro) => if *ro { 0 } else { 2 },
                Open::Dir { .. } => 0,
                _ => 2,
            };
            Ok(fl)
        }
        4 | 5 | 6 | 7 | 8 | 9 => Ok(0),
        1031 | 1032 => Ok(PIPE_CAP as u64),
        1033 | 1034 => {
            let d = ent.d.clone();
            drop(l);
            let o = d.lock();
            match &*o {
                Open::Mem(m, _, _) => {
                    if cmd == 1033 {
                        m.seals.fetch_or(arg as u32, Ordering::SeqCst);
                        Ok(0)
                    } else {
                        Ok(m.seals.load(Ordering::SeqCst) as u64)
                    }
                }
                _ => Err(EINVAL),
            }
        }
        _ => Err(EINVAL),
    }
}

fn sys_getdents64(fd: u64, buf: u64, cap: u64) -> R {
    let d = get_fd(fd)?;
    let mut o = d.lock();
    let Open::Dir { ents, pos, .. } = &mut *o else { return Err(ENOTDIR) };
    let mut out = Vec::new();
    while *pos < ents.len() {
        let (name, ty) = &ents[*pos];
        let reclen = (19 + name.len() + 1 + 7) & !7;
        if out.len() + reclen > cap as usize {
            break;
        }
        let start = out.len();
        out.extend_from_slice(&ino(name).to_le_bytes());
        out.extend_from_slice(&((*pos + 1) as u64).to_le_bytes());
        out.extend_from_slice(&(reclen as u16).to_le_bytes());
        out.push(*ty);
        out.extend_from_slice(name.as_bytes());
        out.resize(start + reclen, 0);
        *pos += 1;
    }
    if out.is_empty() && *pos < ents.len() {
        return Err(EINVAL);
    }
    drop(o);
    wr(buf, &out)?;
    Ok(out.len() as u64)
}

fn home_path(n: &Node) -> Result<String, i64> {
    match n {
        Node::File(p) | Node::Dir(p) if p.starts_with("home/") => Ok(p.clone()),
        Node::Missing(Some(p)) => Ok(p.clone()),
        Node::Missing(None) => Err(ENOENT),
        _ => Err(EROFS),
    }
}

fn sys_mkdir(dirfd: u64, path: u64) -> R {
    let p = cstr(path)?;
    let (_, n) = resolve_at(dirfd, &p)?;
    match n {
        Node::Missing(Some(p)) => memfs::mkdir(&p).map(|_| 0).map_err(errno),
        Node::Missing(None) => Err(ENOENT),
        _ => Err(EEXIST),
    }
}

fn sys_unlink(dirfd: u64, path: u64, dir: bool) -> R {
    let p = cstr(path)?;
    let (_, n) = resolve_at(dirfd, &p)?;
    match &n {
        Node::Dir(d) if dir => {
            let q = home_path(&n)?;
            if list_dir(d).len() > 2 {
                return Err(ENOTEMPTY);
            }
            memfs::delete(&q).map(|_| 0).map_err(errno)
        }
        Node::Dir(_) => Err(EISDIR),
        Node::File(_) if dir => Err(ENOTDIR),
        Node::File(_) => {
            let q = home_path(&n)?;
            memfs::delete(&q).map(|_| 0).map_err(errno)
        }
        Node::Missing(_) => Err(ENOENT),
        Node::Dev(_) => Err(EPERM),
    }
}

fn sys_rename(odir: u64, old: u64, ndir: u64, new: u64) -> R {
    let (o, n) = (cstr(old)?, cstr(new)?);
    let (_, on) = resolve_at(odir, &o)?;
    let (_, nn) = resolve_at(ndir, &n)?;
    let src = home_path(&on)?;
    let dst = match &nn {
        Node::Dir(_) => return Err(EISDIR),
        other => home_path(other)?,
    };
    match on {
        Node::File(_) => {
            let data = memfs::read(&src).ok_or(ENOENT)?;
            memfs::write(&dst, &data, false).map_err(errno)?;
            memfs::delete(&src).map_err(errno)?;
            Ok(0)
        }
        Node::Dir(_) => {
            // move every entry below the directory
            memfs::mkdir(&dst).map_err(errno)?;
            let pre = format!("{src}/");
            let mut all = memfs::list();
            all.sort();
            for e in all {
                if let Some(rest) = e.strip_prefix(pre.as_str()) {
                    let target = format!("{dst}/{rest}");
                    if let Some(t) = target.strip_suffix('/') {
                        let _ = memfs::mkdir(t);
                    } else if let Some(d) = memfs::read(&e) {
                        memfs::write(&target, &d, false).map_err(errno)?;
                    }
                }
            }
            memfs::delete(&src).map_err(errno)?;
            Ok(0)
        }
        _ => Err(ENOENT),
    }
}

fn sys_readlink(dirfd: u64, path: u64, buf: u64, cap: u64) -> R {
    let p = cstr(path)?;
    let (abs, n) = resolve_at(dirfd, &p)?;
    if abs == "/proc/self/exe" {
        let exe = me().lock().exe.clone();
        let b = exe.as_bytes();
        let k = b.len().min(cap as usize);
        wr(buf, &b[..k])?;
        return Ok(k as u64);
    }
    match n {
        Node::Missing(_) => Err(ENOENT),
        _ => Err(EINVAL),
    }
}

fn sys_rlimit(res: u64, out: u64) -> R {
    let (cur, max) = match res {
        3 => (8u64 << 20, u64::MAX),
        7 => (1024, 4096),
        _ => (u64::MAX, u64::MAX),
    };
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&cur.to_le_bytes());
    b[8..16].copy_from_slice(&max.to_le_bytes());
    wr(out, &b)?;
    Ok(0)
}

fn sys_uname(buf: u64) -> R {
    let mut b = [0u8; 390];
    for (i, s) in ["Linux", "quartz", "6.8.0-quartzos", "#1 SMP QuartzOS Linux compatibility", "x86_64", "(none)"].iter().enumerate() {
        b[i * 65..i * 65 + s.len()].copy_from_slice(s.as_bytes());
    }
    wr(buf, &b)?;
    Ok(0)
}

fn sys_ioctl(fd: u64, req: u64, arg: u64) -> R {
    let d = get_fd(fd)?;
    let ep = match &*d.lock() {
        Open::Tty(ep) => ep.clone(),
        _ => return Err(ENOTTY),
    };
    let Some(ep) = ep else { return Err(ENOTTY) };
    let tty = tty_for(&ep);
    match req {
        0x5401 => {
            let t = tty.lock().termios;
            wr(arg, &t)?;
            Ok(0)
        }
        0x5402..=0x5404 => {
            let b = rd(arg, 36)?;
            tty.lock().termios.copy_from_slice(&b);
            Ok(0)
        }
        0x5413 => {
            let mut b = [0u8; 8];
            b[0..2].copy_from_slice(&(TERM_ROWS.load(Ordering::Relaxed) as u16).to_le_bytes());
            b[2..4].copy_from_slice(&(TERM_COLS.load(Ordering::Relaxed) as u16).to_le_bytes());
            wr(arg, &b)?;
            Ok(0)
        }
        0x540f => {
            let mine = me().lock().pgid;
            let g = tty.lock().pgrp;
            // a group whose leader is gone no longer owns the terminal
            let g = if g != 0 && PROCS.lock().contains_key(&g) { g } else { mine };
            wr(arg, &(g as u32).to_le_bytes())?;
            Ok(0)
        }
        0x5410 => {
            let g = u32::from_le_bytes(rd(arg, 4)?.try_into().unwrap()) as u64;
            tty.lock().pgrp = g;
            Ok(0)
        }
        0x5429 => {
            wr(arg, &(me().lock().pgid as u32).to_le_bytes())?;
            Ok(0)
        }
        0x540e | 0x5414 | 0x5421 | 0x540b | 0x5422 => Ok(0),
        0x541b => {
            let n = tty.lock().ready.len() + ep.pending();
            wr(arg, &(n as u32).to_le_bytes())?;
            Ok(0)
        }
        _ => Err(EINVAL),
    }
}

fn timeval_ms(ptr: u64) -> Result<u64, i64> {
    let b = rd(ptr, 16)?;
    let s = i64::from_le_bytes(b[0..8].try_into().unwrap()).max(0) as u64;
    let us = i64::from_le_bytes(b[8..16].try_into().unwrap()).max(0) as u64;
    Ok(s * 1000 + us.div_ceil(1000))
}

fn sys_poll(fds: u64, n: u64, timeout: Option<u64>) -> R {
    if n > 1024 {
        return Err(EINVAL);
    }
    let raw = rd(fds, n as usize * 8)?;
    let deadline = timeout.map(|t| crate::apic::now_ms() + t);
    loop {
        let mut out = raw.clone();
        let mut count = 0;
        for i in 0..n as usize {
            let e = &mut out[i * 8..i * 8 + 8];
            let fd = i32::from_le_bytes(e[0..4].try_into().unwrap());
            let ev = u16::from_le_bytes(e[4..6].try_into().unwrap());
            let mut rev = 0u16;
            if fd >= 0 {
                match get_fd(fd as u64) {
                    Ok(d) => {
                        let (r, w) = ready(&d);
                        if r && ev & 1 != 0 {
                            rev |= 1;
                        }
                        if w && ev & 4 != 0 {
                            rev |= 4;
                        }
                    }
                    Err(_) => rev = 0x20,
                }
            }
            e[6..8].copy_from_slice(&rev.to_le_bytes());
            if rev != 0 {
                count += 1;
            }
        }
        let expired = deadline.is_some_and(|d| crate::apic::now_ms() >= d);
        if count > 0 || expired {
            wr(fds, &out)?;
            return Ok(count);
        }
        if sched::kill_pending() {
            return Err(EINTR);
        }
        sched::sleep_ms(2);
    }
}

fn sys_select(n: u64, rfds: u64, wfds: u64, efds: u64, timeout: Option<u64>) -> R {
    let n = n.min(1024) as usize;
    let bytes = n.div_ceil(64) * 8;
    let rin = if rfds != 0 { rd(rfds, bytes)? } else { vec![0; bytes] };
    let win = if wfds != 0 { rd(wfds, bytes)? } else { vec![0; bytes] };
    let deadline = timeout.map(|t| crate::apic::now_ms() + t);
    loop {
        let (mut rout, mut wout) = (vec![0u8; bytes], vec![0u8; bytes]);
        let mut count = 0;
        for fd in 0..n {
            let (wr_, ww) = (rin[fd / 8] >> (fd % 8) & 1 != 0, win[fd / 8] >> (fd % 8) & 1 != 0);
            if !wr_ && !ww {
                continue;
            }
            let d = get_fd(fd as u64)?;
            let (r, w) = ready(&d);
            if wr_ && r {
                rout[fd / 8] |= 1 << (fd % 8);
                count += 1;
            }
            if ww && w {
                wout[fd / 8] |= 1 << (fd % 8);
                count += 1;
            }
        }
        let expired = deadline.is_some_and(|d| crate::apic::now_ms() >= d);
        if count > 0 || expired {
            if rfds != 0 {
                wr(rfds, &rout)?;
            }
            if wfds != 0 {
                wr(wfds, &wout)?;
            }
            if efds != 0 {
                wr(efds, &vec![0u8; bytes])?;
            }
            return Ok(count);
        }
        if sched::kill_pending() {
            return Err(EINTR);
        }
        sched::sleep_ms(2);
    }
}

// --------------------------------------------------------------- memory

fn sys_brk(want: u64) -> R {
    let lx = me();
    let mut l = lx.lock();
    if want < l.brk_base || want > l.brk_base + (1 << 30) {
        return Ok(l.brk);
    }
    let pid = sched::current_pid();
    let (old_top, new_top) = ((l.brk + 0xfff) & !0xfff, (want + 0xfff) & !0xfff);
    let ok = process::with_aspace(pid, |a, _| {
        if new_top > old_top {
            let mut p = old_top;
            while p < new_top {
                if let Err(e) = a.map_new(p, true, false) {
                    let mut q = old_top;
                    while q < p {
                        a.unmap(q);
                        q += 4096;
                    }
                    return Err(e);
                }
                p += 4096;
            }
        } else {
            let mut p = new_top;
            while p < old_top {
                a.unmap(p);
                p += 4096;
            }
        }
        Ok(())
    });
    if ok.is_ok() {
        l.brk = want;
    }
    Ok(l.brk)
}

// --------------------------------------------------------------- threads

fn linux_tid() -> u64 {
    let pid = sched::current_pid();
    let tid = sched::current_tid();
    if process::main_tid(pid) == tid {
        pid
    } else {
        tid + TID_OFFSET
    }
}

fn sys_futex(addr: u64, op: u64, val: u64, timeout: u64, _addr2: u64) -> R {
    let pid = sched::current_pid();
    fault_in(addr, 4, false);
    if addr & 3 != 0 {
        return Err(EINVAL);
    }
    match op & 0x7f {
        0 | 9 => {
            let ms = if timeout == 0 {
                quartz_abi::WAIT_FOREVER
            } else {
                let t = timespec_ms(timeout)?;
                if op & 0x7f == 9 {
                    let now = if op & 256 != 0 { unix_ms() } else { crate::apic::now_ms() };
                    t.saturating_sub(now).max(1)
                } else {
                    t.max(1)
                }
            };
            match crate::futex::wait(pid, addr, val as u32, ms) {
                Ok(0) => Ok(0),
                Ok(_) => Err(ETIMEDOUT),
                Err(Error::WouldBlock) => Err(EAGAIN),
                Err(Error::Interrupted) => Err(EINTR),
                Err(e) => Err(errno(e)),
            }
        }
        1 | 10 => Ok(crate::futex::wake(pid, addr, val.min(i32::MAX as u64))),
        3 | 4 | 5 => Ok(crate::futex::wake(pid, addr, u32::MAX as u64)),
        _ => Err(ENOSYS),
    }
}

fn clear_tid_on_exit() {
    let tid = sched::current_tid();
    if let Some(addr) = CLEAR_TID.lock().remove(&tid) {
        if addr != 0 && wr(addr, &0u32.to_le_bytes()).is_ok() {
            crate::futex::wake(sched::current_pid(), addr, 1);
        }
    }
}

fn sys_exit_thread(code: i32) -> ! {
    clear_tid_on_exit();
    process::thread_exit(code & 0xff)
}

fn wait_status(st: &ExitStatus) -> u32 {
    match st.kind {
        exit_kind::EXITED => (st.code as u32 & 0xff) << 8,
        exit_kind::FAULT => match st.code {
            0 => 8,
            6 => 4,
            _ => 11,
        },
        _ => 9,
    }
}

fn sys_wait4(pid: i64, status: u64, options: u64, rusage: u64) -> R {
    let caller = sched::current_pid();
    let block = options & 1 == 0;
    let r = if pid <= 0 {
        process::wait_any(caller, block)
    } else {
        process::wait(caller, pid as u64, block).map(|st| (pid as u64, st))
    };
    match r {
        Ok((cpid, st)) => {
            if status != 0 {
                wr(status, &wait_status(&st).to_le_bytes())?;
            }
            if rusage != 0 {
                wr(rusage, &[0u8; 144])?;
            }
            Ok(cpid)
        }
        Err(Error::WouldBlock) => Ok(0),
        Err(Error::Interrupted) => Err(EINTR),
        Err(_) => Err(ECHILD),
    }
}

fn sys_kill(pid: i64, sig: u64) -> R {
    let me_pid = sched::current_pid();
    if pid <= 0 || sig == 0 || sig == 17 || sig == 18 || sig == 20 || sig == 21 || sig == 22 || sig == 28 {
        if pid > 0 && sig == 0 && !process::kernel_child_running(pid as u64) && !PROCS.lock().contains_key(&(pid as u64)) {
            return Err(ESRCH);
        }
        return Ok(0); // no signal delivery yet: ignorable signals and groups
    }
    if pid as u64 == me_pid {
        process::exit_current(process::Exit::Killed);
    }
    process::kill(me_pid, pid as u64).map(|_| 0).map_err(|e| if e == Error::NoSuchProcess { ESRCH } else { EPERM })
}

// ------------------------------------------------------- exec and clone

fn sys_execve(f: &mut Frame, path: u64, argv: u64, envp: u64) -> R {
    let p = cstr(path)?;
    sys_execve_path(f, p, argv, envp)
}

fn sys_execve_path(f: &mut Frame, path: String, argv: u64, envp: u64) -> R {
    let mut args = str_array(argv)?;
    let env = str_array(envp)?;
    if args.is_empty() {
        args.push(path.clone());
    }
    let (abs, _) = resolve(&path);
    let exe_now = me().lock().exe.clone();
    let (mut qpath, mut data) = read_linux_file(&abs, &exe_now)?;
    let mut exe = abs.clone();
    // `#!interpreter [arg]` scripts (one level)
    if data.starts_with(b"#!") {
        let line_end = data.iter().position(|&b| b == b'\n').unwrap_or(data.len()).min(256);
        let line = String::from_utf8_lossy(&data[2..line_end]).trim().to_string();
        let mut parts = line.splitn(2, char::is_whitespace);
        let interp = parts.next().unwrap_or("").to_string();
        if interp.is_empty() {
            return Err(ENOEXEC);
        }
        let mut na = vec![interp.clone()];
        if let Some(arg) = parts.next() {
            let arg = arg.trim();
            if !arg.is_empty() {
                na.push(arg.to_string());
            }
        }
        na.push(abs.clone());
        na.extend(args.into_iter().skip(1));
        args = na;
        let (ia, _) = resolve(&interp);
        let (q, d) = read_linux_file(&ia, &exe_now)?;
        qpath = q;
        data = d;
        exe = ia;
    }
    if !data.starts_with(b"\x7fELF") {
        return Err(ENOEXEC);
    }
    if qpath.starts_with("bin/") {
        return Err(ENOEXEC); // a QuartzOS program, not a Linux one
    }
    let (aspace, entry, sp, brk) = build_image(&data, &args, &env, &exe)?;
    let name = args.first().cloned().unwrap_or_else(|| exe.clone());
    process::replace_aspace(aspace, &name).map_err(errno)?;
    VMS.lock().insert(sched::current_pid(), Arc::new(crate::sync::IrqMutex::new(VmState { vmas: BTreeMap::new(), mmap_next: MMAP_START })));
    {
        let lx = me();
        let mut l = lx.lock();
        let mut closed = Vec::new();
        for s in l.fds.iter_mut() {
            if s.as_ref().is_some_and(|x| x.cloexec) {
                closed.push(s.take());
            }
        }
        l.brk_base = brk;
        l.brk = brk;
        l.exe = exe;
        drop(l);
        drop(closed);
    }
    CLEAR_TID.lock().remove(&sched::current_tid());
    sched::set_fs_base(0);
    let regs = start_regs(entry, sp);
    unsafe { core::ptr::write(f as *mut Frame as *mut [u64; 16], regs) };
    Ok(0)
}

const CLONE_VM: u64 = 0x100;
const CLONE_VFORK: u64 = 0x4000;
const CLONE_THREAD: u64 = 0x1_0000;
const CLONE_SETTLS: u64 = 0x8_0000;
const CLONE_PARENT_SETTID: u64 = 0x10_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x20_0000;
const CLONE_CHILD_SETTID: u64 = 0x100_0000;

fn sys_clone(f: &mut Frame, flags: u64, stack: u64, ptid: u64, ctid: u64, tls: u64) -> R {
    let pid = sched::current_pid();
    let mut regs: [u64; 16] = unsafe { core::ptr::read(f as *const Frame as *const [u64; 16]) };
    regs[0] = 0;
    if stack != 0 {
        regs[15] = stack;
    }
    let fs = if flags & CLONE_SETTLS != 0 { tls } else { sched::fs_base() };
    if flags & CLONE_THREAD != 0 {
        if flags & CLONE_VM == 0 {
            return Err(EINVAL);
        }
        let tid = process::start_linux_thread(pid, regs, fs).map_err(errno)?;
        let ltid = tid + TID_OFFSET;
        if flags & CLONE_CHILD_CLEARTID != 0 {
            CLEAR_TID.lock().insert(tid, ctid);
        }
        if flags & (CLONE_PARENT_SETTID | CLONE_CHILD_SETTID) != 0 {
            let t = (ltid as u32).to_le_bytes();
            if flags & CLONE_PARENT_SETTID != 0 {
                let _ = wr(ptid, &t);
            }
            if flags & CLONE_CHILD_SETTID != 0 {
                let _ = wr(ctid, &t);
            }
        }
        return Ok(ltid);
    }
    // fork / vfork: a copy of the whole process (vfork too: the child only
    // runs until it calls execve or _exit, so a copy behaves the same)
    let _ = CLONE_VFORK;
    let child = process::fork(pid, if flags & CLONE_CHILD_SETTID != 0 { Some(ctid) } else { None }).map_err(errno)?;
    let lx = me().lock().clone();
    PROCS.lock().insert(child, Arc::new(Mutex::new(lx)));
    let vs = my_vm().lock().clone();
    VMS.lock().insert(child, Arc::new(crate::sync::IrqMutex::new(vs)));
    match process::start_linux_thread(child, regs, fs) {
        Ok(tid) => {
            if flags & CLONE_CHILD_CLEARTID != 0 {
                CLEAR_TID.lock().insert(tid, ctid);
            }
            if flags & CLONE_PARENT_SETTID != 0 {
                let _ = wr(ptid, &(child as u32).to_le_bytes());
            }
            Ok(child)
        }
        Err(e) => {
            PROCS.lock().remove(&child);
            process::unregister(child);
            Err(errno(e))
        }
    }
}

// ------------------------------------------- memory on demand (VMAs)
//
// Linux programs reserve far more address space than they touch (Chrome
// reserves over a terabyte). Anonymous and file mappings are recorded as
// areas; a page is allocated (and filled from the file) on its first touch,
// in the page-fault handler or when a system call reads or writes it.

const PR: u8 = 1;
const PW: u8 = 2;
const PX: u8 = 4;
const MMAP_START: u64 = 0x0000_2000_0000_0000;
const MMAP_END: u64 = 0x0000_7000_0000_0000;
/// Pages a Linux process may have (4 GiB).
const LINUX_PAGES: usize = 1 << 20;

/// File bytes behind part of an area: address `va0` shows `data[off..off+len]`.
#[derive(Clone)]
struct FileMap {
    data: &'static [u8],
    va0: u64,
    off: u64,
    len: u64,
}

#[derive(Clone)]
struct Vma {
    end: u64,
    prot: u8,
    file: Option<FileMap>,
    shm: Option<Arc<MemObj>>,
}

type Vmas = BTreeMap<u64, Vma>;

/// Remove `[s, e)` from the areas (splitting them); returns the removed pieces.
fn vma_cut(v: &mut Vmas, s: u64, e: u64) -> Vec<(u64, Vma)> {
    let keys: Vec<u64> = v.range(..e).filter(|(_, a)| a.end > s).map(|(k, _)| *k).collect();
    let mut out = Vec::new();
    for k in keys {
        let a = v.remove(&k).unwrap();
        if k < s {
            v.insert(k, Vma { end: s, ..a.clone() });
        }
        if a.end > e {
            v.insert(e, a.clone());
        }
        out.push((k.max(s), Vma { end: a.end.min(e), ..a }));
    }
    out
}

fn vma_find(v: &Vmas, addr: u64) -> Option<(u64, Vma)> {
    v.range(..=addr).next_back().filter(|(_, a)| addr < a.end).map(|(k, a)| (*k, a.clone()))
}

fn populate(a: &mut AddressSpace, page: u64, v: &Vma) -> Result<(), Error> {
    let w = v.prot & PW != 0;
    let x = v.prot & PX != 0 && (!w || a.allow_wx);
    let f = a.map_new(page, w, x)?;
    if let Some(fm) = &v.file {
        let (s, e) = (page.max(fm.va0), (page + 4096).min(fm.va0 + fm.len));
        if s < e {
            let src = &fm.data[(fm.off + s - fm.va0) as usize..(fm.off + e - fm.va0) as usize];
            let dst = crate::vmm::phys_to_virt(f) + (s - page);
            unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dst as *mut u8, src.len()) };
        }
    }
    Ok(())
}

/// A user page fault in a Linux process: true if it was a first touch of
/// an area page (now mapped), false if it is a real fault.
pub fn page_fault(addr: u64, err: u64) -> bool {
    let pid = sched::current_pid();
    let Some(vm) = VMS.lock().get(&pid).cloned() else { return false };
    let found = vma_find(&vm.lock().vmas, addr);
    let Some((_, v)) = found else { return false };
    let (write, fetch) = (err & 2 != 0, err & 16 != 0);
    if err & 1 != 0 || v.prot == 0 || (write && v.prot & PW == 0) || (fetch && v.prot & PX == 0) {
        return false;
    }
    let page = addr & !0xfff;
    process::with_aspace(pid, |a, _| if a.is_mapped(page) { Ok(()) } else { populate(a, page, &v) }).is_ok()
}

/// Make sure the pages of `[ptr, ptr+len)` exist before the kernel copies.
fn fault_in(ptr: u64, len: u64, write: bool) {
    if len == 0 || ptr >= layout::USER_TOP {
        return;
    }
    let cr3 = x86_64::registers::control::Cr3::read().0.start_address().as_u64();
    let mut p = ptr & !0xfff;
    let end = ptr.saturating_add(len).min(layout::USER_TOP);
    while p < end {
        let ok = matches!(crate::aspace::walk(cr3, p), Some((_, true, w)) if w || !write);
        if !ok && !page_fault(p, if write { 2 } else { 0 }) {
            return;
        }
        p += 4096;
    }
}

fn prot_of(prot: u64) -> u8 {
    let mut p = (prot & 7) as u8;
    if p & (PW | PX) != 0 {
        p |= PR;
    }
    p
}

enum Back {
    Anon,
    Static(&'static [u8]),
    Copy(Vec<u8>),
    Shm(Arc<MemObj>),
}

fn sys_mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> R {
    if len == 0 || off & 0xfff != 0 {
        return Err(EINVAL);
    }
    let len = len.checked_add(0xfff).ok_or(ENOMEM)? & !0xfff;
    if len > 1 << 44 {
        return Err(ENOMEM);
    }
    let fixed = flags & 0x10 != 0;
    let noreplace = flags & 0x10_0000 != 0;
    let shared = flags & 3 == 1;
    let back = if flags & 0x20 != 0 {
        Back::Anon
    } else {
        let d = get_fd(fd)?;
        let o = d.lock();
        match &*o {
            Open::File(f) => match f.stat {
                Some(s) => Back::Static(s),
                None => {
                    let b = &f.data;
                    let s = (off as usize).min(b.len());
                    Back::Copy(b[s..(s + len as usize).min(b.len())].to_vec())
                }
            },
            Open::Mem(m, _, ro) => {
                if shared && *ro && prot & 2 != 0 {
                    return Err(EACCES);
                }
                if shared {
                    Back::Shm(m.clone())
                } else {
                    Back::Copy(m.read(off as usize, len as usize))
                }
            }
            Open::Dev(Dev::Zero) => Back::Anon,
            _ => return Err(ENODEV),
        }
    };
    let p = prot_of(prot);
    let vm = my_vm();
    let mut l = vm.lock();
    let va = if fixed || noreplace {
        if addr & 0xfff != 0 || addr < 0x10000 || addr.checked_add(len).is_none_or(|e| e > layout::USER_TOP) {
            return Err(EINVAL);
        }
        if noreplace && l.vmas.range(..addr + len).any(|(_, a)| a.end > addr) {
            return Err(EEXIST);
        }
        addr
    } else {
        let a = (l.mmap_next.max(MMAP_START) + 0xffff) & !0xffff;
        if a + len > MMAP_END {
            return Err(ENOMEM);
        }
        l.mmap_next = a + len + 0x1_0000;
        a
    };
    vma_cut(&mut l.vmas, va, va + len);
    let pid = sched::current_pid();
    let mut vma = Vma { end: va + len, prot: p, file: None, shm: None };
    let r = process::with_aspace(pid, |a, _| {
        for pg in a.present_pages(va, len) {
            a.unmap(pg);
        }
        match &back {
            Back::Anon => {}
            Back::Static(d) => {
                let o = (off as usize).min(d.len()) as u64;
                vma.file = Some(FileMap { data: d, va0: va, off: o, len: (d.len() as u64 - o).min(len) });
            }
            Back::Copy(v) => {
                let mut q = 0;
                while q < v.len() as u64 {
                    populate(a, va + q, &vma)?;
                    q += 4096;
                }
                a.write_bytes(va, v)?;
            }
            Back::Shm(m) => {
                let frames = m.frames_for(off as usize + len as usize).ok_or(Error::NoMemory)?;
                let (w, x) = (p & PW != 0, p & PX != 0 && (p & PW == 0 || a.allow_wx));
                for i in 0..(len / 4096) as usize {
                    a.map(va + i as u64 * 4096, frames[off as usize / 4096 + i], w, x, true)?;
                }
                vma.shm = Some(m.clone());
            }
        }
        Ok(())
    });
    r.map_err(errno)?;
    l.vmas.insert(va, vma);
    Ok(va)
}

fn sys_munmap(addr: u64, len: u64) -> R {
    if addr & 0xfff != 0 || len == 0 {
        return Err(EINVAL);
    }
    let len = (len + 0xfff) & !0xfff;
    let vm = my_vm();
    let mut l = vm.lock();
    let removed = vma_cut(&mut l.vmas, addr, addr.saturating_add(len));
    let pid = sched::current_pid();
    process::with_aspace(pid, |a, _| {
        for pg in a.present_pages(addr, len) {
            a.unmap(pg);
        }
        Ok(())
    })
    .map_err(errno)?;
    drop(l);
    drop(removed);
    Ok(0)
}

fn sys_mprotect(addr: u64, len: u64, prot: u64) -> R {
    if addr & 0xfff != 0 {
        return Err(EINVAL);
    }
    let len = (len + 0xfff) & !0xfff;
    let p = prot_of(prot);
    let vm = my_vm();
    let mut l = vm.lock();
    for (s, v) in vma_cut(&mut l.vmas, addr, addr.saturating_add(len)) {
        l.vmas.insert(s, Vma { prot: p, ..v });
    }
    let pid = sched::current_pid();
    process::with_aspace(pid, |a, _| {
        for pg in a.present_pages(addr, len) {
            a.protect(pg, 4096, p & PW != 0, p & PX != 0);
        }
        Ok(())
    })
    .map_err(errno)?;
    Ok(0)
}

fn sys_madvise(addr: u64, len: u64, advice: u64) -> R {
    if !matches!(advice, 4 | 8 | 9) {
        return Ok(0); // hints
    }
    // MADV_DONTNEED / FREE / REMOVE: the pages read as zero (or the file) again
    let len = (len + 0xfff) & !0xfff;
    let vm = my_vm();
    let l = vm.lock();
    let pid = sched::current_pid();
    process::with_aspace(pid, |a, _| {
        for pg in a.present_pages(addr, len) {
            match vma_find(&l.vmas, pg) {
                Some((_, v)) if v.shm.is_none() => {
                    a.unmap(pg);
                }
                Some(_) => {}
                None => a.write_bytes(pg, &[0u8; 4096])?,
            }
        }
        Ok(())
    })
    .map_err(errno)?;
    Ok(0)
}

// ------------------------------------------ shared memory, sockets, events

/// Memory shared between mappings (memfd_create, /dev/shm).
pub struct MemObj {
    frames: Mutex<Vec<u64>>,
    size: AtomicUsize,
    seals: core::sync::atomic::AtomicU32,
}

impl MemObj {
    fn new() -> Arc<MemObj> {
        Arc::new(MemObj { frames: Mutex::new(Vec::new()), size: AtomicUsize::new(0), seals: core::sync::atomic::AtomicU32::new(0) })
    }
    fn frames_for(&self, bytes: usize) -> Option<Vec<u64>> {
        let mut f = self.frames.lock();
        while f.len() * 4096 < bytes {
            let p = crate::pmm::alloc_frame()?;
            unsafe { core::ptr::write_bytes(crate::vmm::phys_to_virt(p) as *mut u8, 0, 4096) };
            f.push(p);
        }
        Some(f.clone())
    }
    fn read(&self, off: usize, len: usize) -> Vec<u8> {
        let size = self.size.load(Ordering::SeqCst);
        let end = (off + len).min(size);
        let mut out = vec![0u8; end.saturating_sub(off)];
        let f = self.frames.lock();
        for (i, b) in out.iter_mut().enumerate() {
            let a = off + i;
            if let Some(p) = f.get(a / 4096) {
                *b = unsafe { *((crate::vmm::phys_to_virt(*p) + (a % 4096) as u64) as *const u8) };
            }
        }
        out
    }
    fn write(&self, off: usize, data: &[u8]) -> Option<()> {
        let f = self.frames_for(off + data.len())?;
        for (i, b) in data.iter().enumerate() {
            let a = off + i;
            unsafe { *((crate::vmm::phys_to_virt(f[a / 4096]) + (a % 4096) as u64) as *mut u8) = *b };
        }
        self.size.fetch_max(off + data.len(), Ordering::SeqCst);
        Some(())
    }
    fn truncate(&self, n: usize) -> Option<()> {
        self.frames_for(n)?;
        self.size.store(n, Ordering::SeqCst);
        Some(())
    }
}

impl Drop for MemObj {
    fn drop(&mut self) {
        for p in self.frames.lock().drain(..) {
            crate::pmm::free_frame(p);
        }
    }
}

static SHM_NAMES: Mutex<BTreeMap<String, Arc<MemObj>>> = Mutex::new(BTreeMap::new());

struct Msg {
    data: Vec<u8>,
    fds: Vec<Desc>,
}

pub struct SockPair {
    q: [Mutex<VecDeque<Msg>>; 2],
    open: [core::sync::atomic::AtomicBool; 2],
}

pub struct SockEnd {
    p: Arc<SockPair>,
    side: usize,
    stream: bool,
    nb: bool,
}

impl Drop for SockEnd {
    fn drop(&mut self) {
        self.p.open[self.side].store(false, Ordering::SeqCst);
    }
}

impl SockEnd {
    fn pair(stream: bool, nb: bool) -> (SockEnd, SockEnd) {
        let p = Arc::new(SockPair {
            q: [Mutex::new(VecDeque::new()), Mutex::new(VecDeque::new())],
            open: [core::sync::atomic::AtomicBool::new(true), core::sync::atomic::AtomicBool::new(true)],
        });
        (SockEnd { p: p.clone(), side: 0, stream, nb }, SockEnd { p, side: 1, stream, nb })
    }
    fn peer_open(&self) -> bool {
        self.p.open[1 - self.side].load(Ordering::SeqCst)
    }
    fn readable(&self) -> bool {
        !self.p.q[self.side].lock().is_empty() || !self.peer_open()
    }
}

fn sock_send(p: &Arc<SockPair>, side: usize, data: Vec<u8>, fds: Vec<Desc>) -> R {
    if !p.open[1 - side].load(Ordering::SeqCst) {
        return Err(EPIPE);
    }
    let n = data.len();
    p.q[1 - side].lock().push_back(Msg { data, fds });
    Ok(n as u64)
}

/// Receive: (bytes, passed descriptors). `None` = would block.
fn sock_recv(p: &Arc<SockPair>, side: usize, stream: bool, cap: usize, peek: bool) -> Option<(Vec<u8>, Vec<Desc>)> {
    let mut q = p.q[side].lock();
    if q.is_empty() {
        return if p.open[1 - side].load(Ordering::SeqCst) { None } else { Some((Vec::new(), Vec::new())) };
    }
    if !stream || peek {
        let m = if peek { None } else { q.pop_front() };
        let (d, f) = match &m {
            Some(m) => (&m.data, &m.fds),
            None => (&q[0].data, &q[0].fds),
        };
        return Some((d[..d.len().min(cap)].to_vec(), if peek { Vec::new() } else { f.clone() }));
    }
    let mut out = Vec::new();
    let mut fds = Vec::new();
    while out.len() < cap {
        let Some(m) = q.front_mut() else { break };
        if !m.fds.is_empty() {
            if !out.is_empty() {
                break; // descriptors arrive with the start of their message
            }
            fds.append(&mut m.fds);
        }
        let take = (cap - out.len()).min(m.data.len());
        out.extend(m.data.drain(..take));
        if m.data.is_empty() {
            q.pop_front();
        }
        if !fds.is_empty() {
            break;
        }
    }
    Some((out, fds))
}

pub struct EventObj {
    count: Mutex<u64>,
    sema: bool,
}

pub struct TcpSock {
    k: Option<usize>,
    owner: u64,
    nb: bool,
    rx: Vec<u8>,
    eof: bool,
}

impl Drop for TcpSock {
    fn drop(&mut self) {
        if let Some(k) = self.k {
            crate::net::tcp_close(self.owner, k);
        }
    }
}

type EpollSet = Arc<Mutex<Vec<(i32, u32, u64)>>>;

/// Synthetic files under /proc and /sys.
fn proc_file(p: &str, l: &Lx) -> Option<Vec<u8>> {
    let si = process::sys_info();
    let pid = sched::current_pid();
    Some(match p {
        "/proc/self/cmdline" => {
            let mut v = l.exe.as_bytes().to_vec();
            v.push(0);
            v
        }
        "/proc/self/comm" => format!("{}\n", l.exe.rsplit('/').next().unwrap_or("prog")).into_bytes(),
        "/proc/self/maps" => {
            let mut s = String::new();
            let vm = my_vm();
            let vg = vm.lock();
            for (k, v) in vg.vmas.iter() {
                let pr = |b: u8, c: char| if v.prot & b != 0 { c } else { '-' };
                s.push_str(&format!("{:x}-{:x} {}{}{}p 00000000 00:00 0\n", k, v.end, pr(PR, 'r'), pr(PW, 'w'), pr(PX, 'x')));
            }
            s.push_str(&format!("{:x}-{:x} rw-p 00000000 00:00 0 [stack]\n", layout::STACK_TOP - STACK_BYTES, layout::STACK_TOP));
            s.into_bytes()
        }
        "/proc/self/status" => format!("Name:\t{}\nState:\tR (running)\nTgid:\t{pid}\nPid:\t{pid}\nPPid:\t{}\nUid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\nThreads:\t1\nVmRSS:\t100000 kB\n", l.exe.rsplit('/').next().unwrap_or(""), process::ppid(pid)).into_bytes(),
        "/proc/self/stat" => format!("{pid} (prog) R {} {pid} {pid} 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 0 0 0\n", process::ppid(pid)).into_bytes(),
        "/proc/self/statm" => b"25000 10000 1000 1 0 10000 0\n".to_vec(),
        "/proc/self/limits" => b"Limit Soft Limit Hard Limit Units\nMax open files 1024 4096 files\n".to_vec(),
        "/proc/self/auxv" => vec![0; 16],
        "/proc/meminfo" => format!("MemTotal:\t{} kB\nMemFree:\t{} kB\nMemAvailable:\t{} kB\nSwapTotal:\t0 kB\nSwapFree:\t0 kB\n", si.mem_total / 1024, si.mem_free / 1024, si.mem_free / 1024).into_bytes(),
        "/proc/cpuinfo" => {
            let mut s = String::new();
            for c in 0..si.cores.max(1) {
                s.push_str(&format!("processor\t: {c}\nvendor_id\t: GenuineIntel\nmodel name\t: {}\nflags\t\t: fpu sse sse2 ssse3 sse4_1 sse4_2 popcnt avx avx2\n\n", crate::cpu::brand()));
            }
            s.into_bytes()
        }
        "/proc/stat" => b"cpu  100 0 100 1000 0 0 0 0 0 0\n".to_vec(),
        "/proc/version" => b"Linux version 6.8.0-quartzos (QuartzOS Linux compatibility)\n".to_vec(),
        "/proc/sys/kernel/osrelease" => b"6.8.0-quartzos\n".to_vec(),
        "/proc/sys/kernel/random/boot_id" | "/proc/sys/kernel/random/uuid" => b"5a1c4f2e-3d0a-4f2e-9c62-0e5b7a1d4c33\n".to_vec(),
        "/proc/sys/kernel/yama/ptrace_scope" => b"1\n".to_vec(),
        "/proc/sys/vm/overcommit_memory" => b"0\n".to_vec(),
        "/proc/sys/fs/inotify/max_user_watches" => b"8192\n".to_vec(),
        "/sys/devices/system/cpu/online" | "/sys/devices/system/cpu/possible" | "/sys/devices/system/cpu/present" => format!("0-{}\n", si.cores.max(1) - 1).into_bytes(),
        "/etc/machine-id" | "/var/lib/dbus/machine-id" => b"5a1c4f2e3d0a4f2e9c620e5b7a1d4c33\n".to_vec(),
        _ => return None,
    })
}

fn sockaddr_in(addr: u64, len: u64) -> Result<(u32, u16), i64> {
    let b = rd(addr, len.min(16) as usize)?;
    if b.len() < 8 || u16::from_le_bytes([b[0], b[1]]) != 2 {
        return Err(EAFNOSUPPORT);
    }
    Ok((u32::from_be_bytes([b[4], b[5], b[6], b[7]]), u16::from_be_bytes([b[2], b[3]])))
}

fn sys_socket(domain: u64, ty: u64, _proto: u64) -> R {
    let nb = ty & 0x800 != 0;
    let cloexec = ty & 0x8_0000 != 0;
    let o = match (domain, ty & 0xf) {
        (2, 1) => Open::Tcp(TcpSock { k: None, owner: sched::current_pid(), nb, rx: Vec::new(), eof: false }),
        // unix sockets with an address (D-Bus, Pulse): nothing listens here
        (1, _) => Open::Unbound,
        (2, 2) => Open::Dns(VecDeque::new()),
        _ => return Err(EAFNOSUPPORT),
    };
    let lx = me();
    let mut l = lx.lock();
    add_fd(&mut l, Arc::new(Mutex::new(o)), cloexec, 0)
}

fn sys_socketpair(domain: u64, ty: u64, _proto: u64, out: u64) -> R {
    if domain != 1 {
        return Err(EAFNOSUPPORT);
    }
    let nb = ty & 0x800 != 0;
    let cloexec = ty & 0x8_0000 != 0;
    let (a, b) = SockEnd::pair(ty & 0xf == 1, nb);
    let lx = me();
    let mut l = lx.lock();
    let x = add_fd(&mut l, Arc::new(Mutex::new(Open::Sock(a))), cloexec, 0)?;
    let y = add_fd(&mut l, Arc::new(Mutex::new(Open::Sock(b))), cloexec, 0)?;
    drop(l);
    let mut v = [0u8; 8];
    v[..4].copy_from_slice(&(x as u32).to_le_bytes());
    v[4..].copy_from_slice(&(y as u32).to_le_bytes());
    wr(out, &v)?;
    Ok(0)
}

fn sys_connect(fd: u64, addr: u64, len: u64) -> R {
    let d = get_fd(fd)?;
    let mut o = d.lock();
    match &mut *o {
        Open::Tcp(t) => {
            let (ip, port) = sockaddr_in(addr, len)?;
            let k = crate::net::tcp_connect(t.owner, ip, port).map_err(|_| 111i64)?; // ECONNREFUSED
            t.k = Some(k);
            Ok(0)
        }
        Open::Unbound => Err(ENOENT),
        Open::Dns(_) => Ok(0),
        _ => Err(ENOTSOCK),
    }
}

const ENOTSOCK: i64 = 88;
const ENODEV: i64 = 19;

/// Receive on a socket-like descriptor: (data, fds), or EAGAIN.
fn sock_read(d: &Desc, cap: usize, nb_flag: bool, peek: bool) -> Result<(Vec<u8>, Vec<Desc>), i64> {
    loop {
        {
            let mut o = d.lock();
            match &mut *o {
                Open::Sock(s) => {
                    let (p, side, stream, nb) = (s.p.clone(), s.side, s.stream, s.nb);
                    drop(o);
                    if let Some(r) = sock_recv(&p, side, stream, cap, peek) {
                        return Ok(r);
                    }
                    if nb || nb_flag {
                        return Err(EAGAIN);
                    }
                }
                Open::Tcp(t) => {
                    let Some(k) = t.k else { return Err(107) }; // ENOTCONN
                    if t.rx.is_empty() && !t.eof {
                        let mut buf = vec![0u8; cap.min(64 * 1024)];
                        let wait = if t.nb || nb_flag { 1 } else { 60_000 };
                        match crate::net::tcp_recv(t.owner, k, &mut buf, wait) {
                            Ok(0) => t.eof = true,
                            Ok(n) => t.rx.extend_from_slice(&buf[..n]),
                            Err("timed out") => {
                                if t.nb || nb_flag {
                                    return Err(EAGAIN);
                                }
                                continue;
                            }
                            Err(_) => t.eof = true,
                        }
                    }
                    let n = cap.min(t.rx.len());
                    let v = if peek { t.rx[..n].to_vec() } else { t.rx.drain(..n).collect() };
                    return Ok((v, Vec::new()));
                }
                Open::Unbound => return Err(107),
                _ => return do_read(d, cap).map(|v| (v, Vec::new())),
            }
        }
        if sched::kill_pending() {
            return Err(EINTR);
        }
        sched::sleep_ms(1);
    }
}

fn sock_write(d: &Desc, data: Vec<u8>, fds: Vec<Desc>) -> R {
    let mut o = d.lock();
    match &mut *o {
        Open::Sock(s) => {
            let (p, side) = (s.p.clone(), s.side);
            drop(o);
            sock_send(&p, side, data, fds)
        }
        Open::Tcp(t) => {
            let Some(k) = t.k else { return Err(107) };
            let owner = t.owner;
            drop(o);
            crate::net::tcp_send(owner, k, &data).map(|n| n as u64).map_err(|_| EPIPE)
        }
        Open::Unbound => Err(107),
        _ => {
            drop(o);
            do_write(d, &data)
        }
    }
}

fn iov_gather(iov: u64, n: u64) -> Result<Vec<u8>, i64> {
    let mut v = Vec::new();
    for i in 0..n.min(1024) {
        let base = rd_u64(iov + i * 16)?;
        let len = rd_u64(iov + i * 16 + 8)? as usize;
        if len > 0 {
            v.extend(rd(base, len.min(1 << 22))?);
        }
    }
    Ok(v)
}

fn iov_total(iov: u64, n: u64) -> Result<usize, i64> {
    let mut t = 0;
    for i in 0..n.min(1024) {
        t += rd_u64(iov + i * 16 + 8)? as usize;
    }
    Ok(t)
}

fn iov_scatter(iov: u64, n: u64, mut data: &[u8]) -> Result<(), i64> {
    for i in 0..n.min(1024) {
        if data.is_empty() {
            break;
        }
        let base = rd_u64(iov + i * 16)?;
        let len = (rd_u64(iov + i * 16 + 8)? as usize).min(data.len());
        wr(base, &data[..len])?;
        data = &data[len..];
    }
    Ok(())
}

fn sys_sendmsg(fd: u64, msg: u64, _flags: u64) -> R {
    let d = get_fd(fd)?;
    let iov = rd_u64(msg + 16)?;
    let n = rd_u64(msg + 24)?;
    let ctl = rd_u64(msg + 32)?;
    let clen = rd_u64(msg + 40)?;
    let data = iov_gather(iov, n)?;
    let mut fds = Vec::new();
    if ctl != 0 && clen >= 16 {
        let c = rd(ctl, clen.min(4096) as usize)?;
        let mut o = 0;
        while o + 16 <= c.len() {
            let len = u64::from_le_bytes(c[o..o + 8].try_into().unwrap()) as usize;
            let (level, ty) = (i32::from_le_bytes(c[o + 8..o + 12].try_into().unwrap()), i32::from_le_bytes(c[o + 12..o + 16].try_into().unwrap()));
            if len < 16 || o + len > c.len() {
                break;
            }
            if level == 1 && ty == 1 {
                for k in (o + 16..o + len).step_by(4) {
                    if k + 4 <= o + len {
                        let f = u32::from_le_bytes(c[k..k + 4].try_into().unwrap());
                        fds.push(get_fd(f as u64)?);
                    }
                }
            }
            o += (len + 7) & !7;
        }
    }
    sock_write(&d, data, fds)
}

fn sys_recvmsg(fd: u64, msg: u64, flags: u64) -> R {
    let d = get_fd(fd)?;
    let iov = rd_u64(msg + 16)?;
    let n = rd_u64(msg + 24)?;
    let ctl = rd_u64(msg + 32)?;
    let clen = rd_u64(msg + 40)?;
    let cap = iov_total(iov, n)?;
    let (data, fds) = sock_read(&d, cap, flags & 0x40 != 0, flags & 2 != 0)?;
    iov_scatter(iov, n, &data)?;
    let mut used = 0u64;
    if !fds.is_empty() && ctl != 0 {
        let room = ((clen as usize).saturating_sub(16)) / 4;
        let lx = me();
        let mut l = lx.lock();
        let mut nums = Vec::new();
        for f in fds.into_iter().take(room) {
            nums.push(add_fd(&mut l, f, flags & 0x4000_0000 != 0, 0)? as u32);
        }
        drop(l);
        let len = 16 + nums.len() * 4;
        let mut c = Vec::new();
        c.extend_from_slice(&(len as u64).to_le_bytes());
        c.extend_from_slice(&1i32.to_le_bytes());
        c.extend_from_slice(&1i32.to_le_bytes());
        for x in nums {
            c.extend_from_slice(&x.to_le_bytes());
        }
        wr(ctl, &c)?;
        used = ((len + 7) & !7) as u64;
    }
    wr(msg + 40, &used.to_le_bytes())?;
    wr(msg + 48, &0u32.to_le_bytes())?;
    if rd_u64(msg)? != 0 {
        wr(msg + 8, &0u32.to_le_bytes())?;
    }
    Ok(data.len() as u64)
}

fn sys_eventfd(init: u64, flags: u64) -> R {
    if flags & !(1 | 0x800 | 0x8_0000) != 0 {
        return Err(EINVAL); // unknown flags (Chrome probes with ~0)
    }
    let e = Arc::new(EventObj { count: Mutex::new(init), sema: flags & 1 != 0 });
    let lx = me();
    let mut l = lx.lock();
    add_fd(&mut l, Arc::new(Mutex::new(Open::Event(e, flags & 0x800 != 0))), flags & 0x8_0000 != 0, 0)
}

fn sys_memfd(flags: u64) -> R {
    let lx = me();
    let mut l = lx.lock();
    add_fd(&mut l, Arc::new(Mutex::new(Open::Mem(MemObj::new(), 0, false))), flags & 1 != 0, 0)
}

fn sys_epoll_create(flags: u64) -> R {
    let lx = me();
    let mut l = lx.lock();
    add_fd(&mut l, Arc::new(Mutex::new(Open::Epoll(Arc::new(Mutex::new(Vec::new()))))), flags & 0x8_0000 != 0, 0)
}

fn epoll_set(fd: u64) -> Result<EpollSet, i64> {
    let d = get_fd(fd)?;
    let o = d.lock();
    match &*o {
        Open::Epoll(s) => Ok(s.clone()),
        _ => Err(EINVAL),
    }
}

fn sys_epoll_ctl(ep: u64, op: u64, fd: u64, ev: u64) -> R {
    let set = epoll_set(ep)?;
    get_fd(fd)?;
    let (events, data) = if ev != 0 {
        let b = rd(ev, 12)?;
        (u32::from_le_bytes(b[..4].try_into().unwrap()), u64::from_le_bytes(b[4..12].try_into().unwrap()))
    } else {
        (0, 0)
    };
    let mut s = set.lock();
    let pos = s.iter().position(|e| e.0 == fd as i32);
    match (op, pos) {
        (1, None) => s.push((fd as i32, events, data)),
        (1, Some(_)) => return Err(EEXIST),
        (2, Some(i)) => {
            s.remove(i);
        }
        (3, Some(i)) => s[i] = (fd as i32, events, data),
        _ => return Err(ENOENT),
    }
    Ok(0)
}

fn sys_epoll_wait(ep: u64, out: u64, max: u64, timeout: i64) -> R {
    let set = epoll_set(ep)?;
    let deadline = if timeout < 0 { None } else { Some(crate::apic::now_ms() + timeout as u64) };
    loop {
        let entries = set.lock().clone();
        let mut got = Vec::new();
        for (fd, want, data) in entries {
            let Ok(d) = get_fd(fd as u64) else {
                set.lock().retain(|e| e.0 != fd);
                continue;
            };
            let (r, w) = ready(&d);
            let hup = match &*d.lock() {
                Open::Sock(s) => !s.peer_open(),
                Open::Pipe(p) => !p.write && p.p.writers.load(Ordering::SeqCst) == 0,
                _ => false,
            };
            let mut ev = 0u32;
            if r && want & 1 != 0 {
                ev |= 1;
            }
            if w && want & 4 != 0 {
                ev |= 4;
            }
            if hup {
                ev |= 0x10 | (want & 0x2000);
            }
            if ev != 0 {
                got.push((ev, data));
                if got.len() as u64 >= max {
                    break;
                }
            }
        }
        if !got.is_empty() || deadline.is_some_and(|t| crate::apic::now_ms() >= t) {
            let mut b = Vec::new();
            for (e, d) in &got {
                b.extend_from_slice(&e.to_le_bytes());
                b.extend_from_slice(&d.to_le_bytes());
            }
            wr(out, &b)?;
            return Ok(got.len() as u64);
        }
        if sched::kill_pending() {
            return Err(EINTR);
        }
        sched::sleep_ms(1);
    }
}

/// Answer a DNS query (A records) through the network stack's resolver.
fn dns_answer(q: &[u8]) -> Option<Vec<u8>> {
    if q.len() < 17 {
        return None;
    }
    let mut i = 12;
    let mut name = String::new();
    while i < q.len() && q[i] != 0 {
        let l = q[i] as usize;
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(q.get(i + 1..i + 1 + l)?));
        i += 1 + l;
    }
    let qend = i + 5;
    let qtype = u16::from_be_bytes([*q.get(i + 1)?, *q.get(i + 2)?]);
    let mut r = q[..qend.min(q.len())].to_vec();
    r[2] = 0x81;
    r[3] = 0x80;
    let ip = if qtype == 1 { crate::net::resolve(&name).ok() } else { None };
    match ip {
        Some(ip) => {
            r[6..8].copy_from_slice(&1u16.to_be_bytes());
            r.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
            r.extend_from_slice(&ip.to_be_bytes());
        }
        None if qtype == 1 => r[3] = 0x83, // name error
        None => {}
    }
    Some(r)
}
