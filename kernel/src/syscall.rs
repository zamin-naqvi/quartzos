//! System-call entry (the `syscall` instruction) and dispatch.
//!
//! The ABI is defined in the `quartz_abi` crate and specified in docs/ABI.md.
//!
//! Entry path: `SYSCALL` jumps to [`syscall_entry`] in ring 0 with interrupts
//! masked (FMASK clears IF), RCX = user RIP, R11 = user RFLAGS, and the user
//! stack still loaded. The stub switches to the current thread's kernel stack,
//! saves the user registers into a [`Frame`], and calls [`dispatch`], which runs
//! with interrupts enabled so long calls stay preemptible. On the way out the
//! stub restores registers and returns with `SYSRETQ`.
//!
//! Per-CPU state without `swapgs`: every CPU has its own entry stub (its
//! `LSTAR`), which uses that CPU's kernel-stack and user-RSP slots. The slots
//! are only touched with interrupts disabled.
//!
//! Every pointer from user space is validated against the current page tables
//! (present, USER, and WRITABLE for outputs) and copied into or out of a kernel
//! buffer before use. The kernel never keeps a user pointer.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use quartz_abi::{layout, nr, Error, ExitStatus, ProcInfo, RecvInfo, SysInfo, MAX_MESSAGE, NONBLOCK};
use x86_64::registers::model_specific::{Efer, EferFlags, LStar, SFMask};
use x86_64::registers::rflags::RFlags;
use x86_64::VirtAddr;

use crate::ipc::{Object, Port, RecvError, Shm};
use crate::{aspace, gdt, process, sched, serial_print};

use crate::percpu::MAX_CPUS;

/// Per-CPU kernel stack top and user-RSP scratch for the entry stubs.
#[allow(clippy::declare_interior_mutable_const)]
const Z: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
static SYSCALL_KSTACK: [AtomicU64; MAX_CPUS] = [Z; MAX_CPUS];
#[no_mangle]
static SYSCALL_USER_RSP: [AtomicU64; MAX_CPUS] = [Z; MAX_CPUS];

/// Per CPU: the running thread is a Linux program (set on every switch).
#[allow(clippy::declare_interior_mutable_const)]
const F: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static LINUX_CPU: [core::sync::atomic::AtomicBool; MAX_CPUS] = [F; MAX_CPUS];

pub fn set_linux_cpu(cpu: usize, on: bool) {
    LINUX_CPU[cpu].store(on, Ordering::Relaxed);
}

/// Called by the scheduler on every switch, on CPU `cpu` (interrupts
/// disabled).
pub fn set_kernel_stack(cpu: usize, top: u64) {
    SYSCALL_KSTACK[cpu].store(top, Ordering::Relaxed);
}

/// One entry stub per CPU: each CPU's `LSTAR` points at its own, which uses
/// that CPU's slots. No `swapgs`/GS base is needed, so nothing user mode can
/// set (a GS selector) ever steers the kernel stack.
macro_rules! entry_stub {
    ($name:ident, $cpu:expr) => {
        #[unsafe(naked)]
        unsafe extern "C" fn $name() {
            core::arch::naked_asm!(
                "mov [rip + SYSCALL_USER_RSP + {off}], rsp",
                "mov rsp, [rip + SYSCALL_KSTACK + {off}]",
                "push qword ptr [rip + SYSCALL_USER_RSP + {off}]",
                "jmp {common}",
                off = const $cpu * 8,
                common = sym syscall_common,
            );
        }
    };
}
entry_stub!(syscall_entry0, 0);
entry_stub!(syscall_entry1, 1);
entry_stub!(syscall_entry2, 2);
entry_stub!(syscall_entry3, 3);
entry_stub!(syscall_entry4, 4);
entry_stub!(syscall_entry5, 5);
entry_stub!(syscall_entry6, 6);
entry_stub!(syscall_entry7, 7);
entry_stub!(syscall_entry8, 8);
entry_stub!(syscall_entry9, 9);
entry_stub!(syscall_entry10, 10);
entry_stub!(syscall_entry11, 11);
entry_stub!(syscall_entry12, 12);
entry_stub!(syscall_entry13, 13);
entry_stub!(syscall_entry14, 14);
entry_stub!(syscall_entry15, 15);

const ENTRIES: [unsafe extern "C" fn(); MAX_CPUS] = [
    syscall_entry0,
    syscall_entry1,
    syscall_entry2,
    syscall_entry3,
    syscall_entry4,
    syscall_entry5,
    syscall_entry6,
    syscall_entry7,
    syscall_entry8,
    syscall_entry9,
    syscall_entry10,
    syscall_entry11,
    syscall_entry12,
    syscall_entry13,
    syscall_entry14,
    syscall_entry15,
];

/// Registers saved by the entry stub, in push order reversed (lowest address
/// first). `rax` carries the syscall number in and the result out.
#[repr(C)]
pub struct Frame {
    pub rax: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub r10: u64,
    pub r8: u64,
    pub r9: u64,
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub rbx: u64,
    pub rbp: u64,
    pub r11: u64, // user RFLAGS
    pub rcx: u64, // user RIP
    pub rsp: u64, // user RSP
}

/// Shared part of the entry path: the per-CPU stub has switched to the
/// kernel stack and pushed the user RSP.
#[unsafe(naked)]
unsafe extern "C" fn syscall_common() {
    core::arch::naked_asm!(
        "push rcx",
        "push r11",
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "push r9",
        "push r8",
        "push r10",
        "push rdx",
        "push rsi",
        "push rdi",
        "push rax",
        // 16 pushes from a 16-byte aligned top: rsp is aligned for the call.
        "mov rdi, rsp",
        "call {dispatch}",
        "cli",
        "pop rax",
        "pop rdi",
        "pop rsi",
        "pop rdx",
        "pop r10",
        "pop r8",
        "pop r9",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "pop r11",
        "pop rcx",
        "pop rsp",
        "sysretq",
        dispatch = sym dispatch,
    );
}

/// Program the SYSCALL MSRs (BSP).
pub fn init() {
    init_cpu(0);
}

/// Program the SYSCALL MSRs on the calling CPU, index `cpu`.
pub fn init_cpu(cpu: usize) {
    unsafe {
        Efer::update(|f| f.insert(EferFlags::SYSTEM_CALL_EXTENSIONS));
        // STAR[47:32] = kernel CS (SS = +8); STAR[63:48] = 0x10 so that
        // SYSRET's CS = 0x20|3 and SS = 0x18|3 (see gdt.rs).
        let star = (0x10u64 << 48) | ((gdt::KERNEL_CS as u64) << 32);
        crate::hwguard::wrmsr(0xC000_0081, star);
        LStar::write(VirtAddr::new(ENTRIES[cpu] as *const () as u64));
        // Mask IF (no interrupts until we are on the kernel stack), DF (the
        // ABI requires it clear), TF and AC.
        SFMask::write(RFlags::INTERRUPT_FLAG | RFlags::DIRECTION_FLAG | RFlags::TRAP_FLAG | RFlags::ALIGNMENT_CHECK);
    }
}

// ------------------------------------------------------------ user memory

/// Check that `[ptr, ptr+len)` is user memory mapped in the current address
/// space (and writable, if `write`).
///
/// With threads, another thread of the process could unmap the range between
/// the check and the access, so every check-then-access runs with interrupts
/// off (user threads are scheduled on one CPU, so nothing else runs).
pub(crate) fn check_user(ptr: u64, len: u64, write: bool) -> Result<(), Error> {
    if len == 0 {
        return Ok(());
    }
    let end = ptr.checked_add(len).ok_or(Error::BadAddress)?;
    if ptr < layout::IMAGE_MIN || end > layout::USER_TOP {
        return Err(Error::BadAddress);
    }
    let cr3 = x86_64::registers::control::Cr3::read().0.start_address().as_u64();
    let mut page = ptr & !0xfff;
    while page < end {
        match aspace::walk(cr3, page) {
            Some((_, true, w)) if w || !write => {}
            _ => return Err(Error::BadAddress),
        }
        page += 4096;
    }
    Ok(())
}

pub(crate) fn copy_in(ptr: u64, len: u64, limit: usize) -> Result<Vec<u8>, Error> {
    if len as usize > limit {
        return Err(Error::TooLarge);
    }
    let mut v = vec![0u8; len as usize];
    crate::sync::without_interrupts(|| {
        check_user(ptr, len, false)?;
        if len > 0 {
            unsafe { core::ptr::copy_nonoverlapping(ptr as *const u8, v.as_mut_ptr(), len as usize) };
        }
        Ok(())
    })?;
    Ok(v)
}

pub(crate) fn copy_out(ptr: u64, data: &[u8]) -> Result<(), Error> {
    crate::sync::without_interrupts(|| {
        check_user(ptr, data.len() as u64, true)?;
        if !data.is_empty() {
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len()) };
        }
        Ok(())
    })
}

pub(crate) fn copy_out_struct<T: Copy>(ptr: u64, v: &T) -> Result<(), Error> {
    let bytes = unsafe { core::slice::from_raw_parts(v as *const T as *const u8, core::mem::size_of::<T>()) };
    copy_out(ptr, bytes)
}

fn copy_in_str(ptr: u64, len: u64, limit: usize) -> Result<String, Error> {
    let v = copy_in(ptr, len, limit)?;
    String::from_utf8(v).map_err(|_| Error::InvalidArgument)
}

// ------------------------------------------------------------- OBJECT_WAIT

fn object_wait(ptr: u64, count: u64, timeout_ms: u64) -> Result<u64, Error> {
    let n = count as usize;
    if n == 0 || n > quartz_abi::MAX_WAIT {
        return Err(Error::InvalidArgument);
    }
    let raw = copy_in(ptr, n as u64 * 8, quartz_abi::MAX_WAIT * 8)?;
    let pid = sched::current_pid();
    let mut objs = Vec::with_capacity(n);
    for c in raw.chunks_exact(8) {
        let h = u64::from_le_bytes(c.try_into().unwrap());
        match process::get_handle(pid, h)? {
            o @ (Object::Channel(_) | Object::Port(_)) => objs.push(o),
            Object::Shm(_) => return Err(Error::WrongHandleType),
        }
    }
    let forever = timeout_ms == quartz_abi::WAIT_FOREVER;
    let deadline = crate::apic::now_ms().saturating_add(if forever { 0 } else { timeout_ms });
    let tid = sched::current_tid();
    loop {
        if sched::kill_pending() {
            return Err(Error::Interrupted);
        }
        let remaining = deadline.saturating_sub(crate::apic::now_ms());
        let poll_only = !forever && remaining == 0;
        // Mark ourselves blocked *before* checking, with interrupts off, so a
        // wakeup between the check and the switch can't be lost.
        let ready = crate::sync::without_interrupts(|| {
            if !poll_only {
                if forever {
                    sched::prepare_block();
                } else {
                    sched::prepare_block_timeout(remaining);
                }
            }
            for (i, o) in objs.iter().enumerate() {
                let r = match o {
                    Object::Channel(e) => e.ready_or_register(tid),
                    Object::Port(p) => p.ready_or_register(tid),
                    Object::Shm(_) => false,
                };
                if r {
                    sched::cancel_block();
                    return Some(i);
                }
            }
            None
        });
        if let Some(i) = ready {
            return Ok(i as u64);
        }
        if poll_only {
            return Err(Error::WouldBlock);
        }
        sched::block();
    }
}

// ---------------------------------------------------------------- dispatch

extern "C" fn dispatch(f: &mut Frame) {
    x86_64::instructions::interrupts::enable();

    // SYSRETQ to a non-canonical RIP faults in ring 0 with the user stack
    // loaded. User pages never reach USER_TOP, so this can't happen for a
    // genuine return address; refuse anyway.
    if f.rcx >= layout::USER_TOP {
        process::exit_current(process::Exit::Fault { vector: 13, addr: f.rcx });
    }

    if LINUX_CPU[crate::percpu::this_cpu()].load(Ordering::Relaxed) {
        crate::linux::syscall(f);
    } else {
        let r = handle(f.rax, [f.rdi, f.rsi, f.rdx, f.r10, f.r8, f.r9]);
        f.rax = match r {
            Ok(v) => v,
            Err(e) => e.as_raw(),
        };
    }

    if sched::kill_pending() {
        process::exit_current(process::Exit::Killed);
    }
    x86_64::instructions::interrupts::disable();
}

fn handle(nr: u64, a: [u64; 6]) -> Result<u64, Error> {
    match nr {
        nr::DEBUG_LOG => {
            let data = copy_in(a[0], a[1], 64 * 1024)?;
            let pid = sched::current_pid();
            let text = String::from_utf8_lossy(&data);
            serial_print!("[pid {pid}] {text}");
            Ok(0)
        }
        nr::EXIT => process::exit_current(process::Exit::Code(a[0] as i32)),
        nr::YIELD => {
            sched::yield_now();
            Ok(0)
        }
        nr::SLEEP_MS => {
            sched::sleep_ms(a[0].min(24 * 3600 * 1000));
            Ok(0)
        }
        nr::CLOCK_MS => Ok(crate::apic::now_ms()),
        nr::GETPID => Ok(sched::current_pid()),
        nr::SPAWN => {
            let path = copy_in_str(a[0], a[1], 256)?;
            let args = copy_in(a[2], a[3], 4096)?;
            let pid = sched::current_pid();
            // Move semantics: the child gets the object; the caller's handle
            // is closed only on success, so on failure it is untouched.
            let handle = if a[4] != 0 { Some(process::get_handle(pid, a[4])?) } else { None };
            let argv: Vec<&[u8]> = args.split(|&b| b == 0).filter(|s| !s.is_empty()).collect();
            let child = process::spawn(&path, &argv, handle, pid)?;
            if a[4] != 0 {
                let _ = process::close_handle(pid, a[4]);
            }
            Ok(child)
        }
        nr::WAIT => {
            let st: ExitStatus = process::wait(sched::current_pid(), a[0], a[2] & NONBLOCK == 0)?;
            if a[1] != 0 {
                copy_out_struct(a[1], &st)?;
            }
            Ok(0)
        }
        nr::KILL => process::kill(sched::current_pid(), a[0]).map(|_| 0),
        nr::DISK_REPORT | nr::INSTALL_STATUS => {
            let text = if nr == nr::DISK_REPORT { crate::install::report() } else { crate::install::status() };
            let b = text.as_bytes();
            let n = (a[1] as usize).min(b.len());
            if n > 0 {
                copy_out(a[0], &b[..n])?;
            }
            Ok(b.len() as u64)
        }
        nr::INSTALL => crate::install::start(a[0] as u32, a[1], a[2], a[3] as u32).map(|_| 0).map_err(|m| {
            crate::serial_println!("install: refused: {m}");
            Error::InvalidArgument
        }),
        nr::HW_INFO => {
            let text = crate::hwinfo::report();
            let b = text.as_bytes();
            let n = (a[1] as usize).min(b.len());
            if n > 0 {
                copy_out(a[0], &b[..n])?;
            }
            Ok(b.len() as u64)
        }
        nr::PROC_LIST => {
            let cap = (a[1] as usize).min(256);
            let list = process::list();
            let n = list.len().min(cap);
            if n > 0 {
                let size = core::mem::size_of::<ProcInfo>();
                let bytes = unsafe { core::slice::from_raw_parts(list.as_ptr() as *const u8, n * size) };
                copy_out(a[0], bytes)?;
            }
            Ok(list.len() as u64)
        }
        nr::SYS_INFO => {
            let info: SysInfo = process::sys_info();
            copy_out_struct(a[0], &info)?;
            Ok(0)
        }
        nr::VM_MAP => process::vm_map(sched::current_pid(), a[0], a[1], a[2]),
        nr::VM_UNMAP => process::vm_unmap(sched::current_pid(), a[0], a[1]).map(|n| n as u64),
        nr::THREAD_CREATE => process::thread_create(sched::current_pid(), a[0], a[1], a[2]),
        nr::THREAD_EXIT => process::thread_exit(a[0] as i32),
        nr::TIME_NOW => {
            let t = crate::rtc::now();
            let dt = quartz_abi::DateTime {
                year: t.year,
                month: t.month,
                day: t.day,
                hour: t.hour,
                min: t.min,
                sec: t.sec,
                weekday: t.wday,
            };
            copy_out_struct(a[0], &dt)?;
            Ok(0)
        }
        nr::NET_INFO => {
            let text = crate::net::info();
            let b = text.as_bytes();
            let n = (a[1] as usize).min(b.len());
            if n > 0 {
                copy_out(a[0], &b[..n])?;
            }
            Ok(b.len() as u64)
        }
        nr::NET_RESOLVE => {
            let name = copy_in_str(a[0], a[1], 255)?;
            crate::net::resolve(&name).map(|ip| ip as u64).map_err(|_| Error::NotFound)
        }
        nr::NET_PING => crate::net::ping(a[0] as u32, a[1].clamp(100, 10_000)).map_err(|_| Error::WouldBlock),
        nr::TCP_CONNECT => crate::net::tcp_connect(sched::current_pid(), a[0] as u32, a[1] as u16).map(|k| k as u64).map_err(|_| Error::PeerClosed),
        nr::TCP_SEND => {
            let data = copy_in(a[1], a[2], 64 * 1024)?;
            crate::net::tcp_send(sched::current_pid(), a[0] as usize, &data).map(|n| n as u64).map_err(|_| Error::PeerClosed)
        }
        nr::TCP_RECV => {
            let mut buf = alloc::vec![0u8; (a[2] as usize).min(64 * 1024)];
            let n = crate::net::tcp_recv(sched::current_pid(), a[0] as usize, &mut buf, a[3].clamp(1, 60_000)).map_err(|e| if e == "timed out" { Error::WouldBlock } else { Error::PeerClosed })?;
            if n > 0 {
                copy_out(a[1], &buf[..n])?;
            }
            Ok(n as u64)
        }
        nr::WIFI => match a[0] {
            0 | 4 => {
                let text = if a[0] == 0 { crate::wifi::info_lines() } else { crate::wifi::log_text() };
                let b = text.as_bytes();
                let n = (a[2] as usize).min(b.len());
                if n > 0 {
                    copy_out(a[1], &b[..n])?;
                }
                Ok(b.len() as u64)
            }
            1 => {
                crate::wifi::request(crate::wifi::Req::Scan);
                Ok(0)
            }
            2 => {
                let ssid = copy_in_str(a[1], a[2], 32)?;
                let pass = copy_in_str(a[3], a[4], 63)?;
                crate::wifi::request(crate::wifi::Req::Connect(ssid, pass));
                Ok(0)
            }
            3 => {
                crate::wifi::request(crate::wifi::Req::Disconnect);
                Ok(0)
            }
            _ => Err(Error::InvalidArgument),
        },
        nr::RANDOM => {
            let n = (a[1] as usize).min(64 * 1024);
            copy_out(a[0], &crate::linux::random_bytes(n))?;
            Ok(n as u64)
        }
        nr::TCP_CLOSE => {
            crate::net::tcp_close(sched::current_pid(), a[0] as usize);
            Ok(0)
        }
        nr::TIME_SET => {
            let raw = copy_in(a[0], core::mem::size_of::<quartz_abi::DateTime>() as u64, 64)?;
            let d: quartz_abi::DateTime = unsafe { core::ptr::read_unaligned(raw.as_ptr() as *const quartz_abi::DateTime) };
            let t = crate::rtc::DateTime { sec: d.sec, min: d.min, hour: d.hour, day: d.day, month: d.month, year: d.year, wday: 0 };
            crate::rtc::set(&t).map(|_| 0).map_err(|_| Error::InvalidArgument)
        }
        nr::CPU_TIMES => {
            let (total, idle) = sched::tick_totals();
            let ct = quartz_abi::CpuTimes { total, idle, kernel: sched::kernel_ticks() };
            copy_out_struct(a[0], &ct)?;
            Ok(0)
        }
        nr::POWER => match a[0] {
            quartz_abi::POWER_OFF => {
                crate::power::shutdown();
                Err(Error::NotFound) // no working power-off method
            }
            quartz_abi::POWER_RESTART => crate::power::restart(),
            _ => Err(Error::InvalidArgument),
        },
        nr::AUDIO_WRITE => {
            let n = (a[1] as usize).min(48_000);
            let data = copy_in(a[0], n as u64 * 2, 96_000)?;
            let samples: Vec<i16> = data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
            if !crate::hda::present() {
                return Err(Error::NotFound);
            }
            Ok(crate::hda::write(sched::current_pid(), &samples) as u64)
        }
        nr::AUDIO_READ => {
            if !crate::hda::has_input() {
                return Err(Error::NotFound);
            }
            let cap = (a[1] as usize).min(48_000);
            let mut buf = vec![0i16; cap];
            let n = crate::hda::read(&mut buf);
            let bytes: Vec<u8> = buf[..n].iter().flat_map(|s| s.to_le_bytes()).collect();
            copy_out(a[0], &bytes)?;
            Ok(n as u64)
        }
        nr::AUDIO_INFO => {
            let flags = crate::hda::present() as u32 | (crate::hda::has_input() as u32) << 1 | (crate::hda::capturing() as u32) << 2;
            let info = quartz_abi::AudioInfo {
                flags,
                rate: crate::hda::RATE,
                channels: crate::hda::CHANNELS,
                volume: crate::hda::volume(),
                queued: crate::hda::queued(sched::current_pid()) as u32,
                level: crate::hda::input_level(),
            };
            copy_out_struct(a[0], &info)?;
            Ok(0)
        }
        nr::CAMERA_INFO => {
            let mut info = quartz_abi::CameraInfo::default();
            let (seq, kind, w, h, _) = crate::uvc::latest_info();
            let present = crate::uvc::PRESENT.load(core::sync::atomic::Ordering::Acquire);
            let streaming = crate::uvc::STREAMING.load(core::sync::atomic::Ordering::Acquire);
            info.flags = present as u32 | (streaming as u32) << 1;
            info.format = kind;
            info.width = w;
            info.height = h;
            info.seq = seq;
            info.dropped = crate::uvc::dropped();
            let name = crate::uvc::NAME.lock().clone();
            let n = name.len().min(47);
            info.name[..n].copy_from_slice(&name.as_bytes()[..n]);
            let err = crate::uvc::error();
            let n = err.len().min(63);
            info.error[..n].copy_from_slice(&err.as_bytes()[..n]);
            copy_out_struct(a[0], &info)?;
            Ok(0)
        }
        nr::CAMERA_START => {
            if !crate::uvc::PRESENT.load(core::sync::atomic::Ordering::Acquire) {
                return Err(Error::NotFound);
            }
            crate::uvc::request(true, a[0] as u32, a[1] as u32);
            Ok(0)
        }
        nr::CAMERA_STOP => {
            crate::uvc::request(false, 0, 0);
            Ok(0)
        }
        nr::CAMERA_FRAME => {
            crate::uvc::LAST_POLL_MS.store(crate::apic::now_ms(), core::sync::atomic::Ordering::Relaxed);
            let (seq, kind, w, h, len) = crate::uvc::latest_info();
            if seq == 0 || seq == a[3] {
                return Err(Error::WouldBlock);
            }
            let info = quartz_abi::FrameInfo { seq, format: kind, width: w, height: h, len: len as u32 };
            if a[2] != 0 {
                copy_out_struct(a[2], &info)?;
            }
            if (a[1] as usize) < len {
                return Err(Error::BufferTooSmall);
            }
            let Some((data, _, _, _, _)) = crate::uvc::copy_latest(a[3], a[1] as usize) else { return Err(Error::WouldBlock) };
            copy_out(a[0], &data)?;
            Ok(data.len() as u64)
        }
        nr::FUTEX_WAIT => {
            if a[0] & 3 != 0 {
                return Err(Error::InvalidArgument);
            }
            crate::futex::wait(sched::current_pid(), a[0], a[1] as u32, a[2])
        }
        nr::FUTEX_WAKE => {
            if a[0] & 3 != 0 {
                return Err(Error::InvalidArgument);
            }
            Ok(crate::futex::wake(sched::current_pid(), a[0], a[1]))
        }
        nr::CHANNEL_CREATE => {
            check_user(a[0], 16, true)?;
            let (x, y) = crate::ipc::channel_pair();
            let pid = sched::current_pid();
            let hx = process::insert_handle(pid, Object::Channel(x))?;
            let hy = match process::insert_handle(pid, Object::Channel(y)) {
                Ok(h) => h,
                Err(e) => {
                    let _ = process::close_handle(pid, hx);
                    return Err(e);
                }
            };
            copy_out_struct(a[0], &[hx, hy])?;
            Ok(0)
        }
        nr::CHANNEL_SEND => {
            let pid = sched::current_pid();
            let ep = process::channel(pid, a[0])?;
            let data = copy_in(a[1], a[2], MAX_MESSAGE)?;
            let moved = if a[3] != 0 {
                if a[3] == a[0] {
                    return Err(Error::InvalidArgument);
                }
                Some(process::get_handle(pid, a[3])?)
            } else {
                None
            };
            // Close the sender's handle only once the message is queued, so a
            // failed send leaves it exactly as it was.
            ep.send(data, moved).map_err(|(e, _)| e)?;
            if a[3] != 0 {
                let _ = process::close_handle(pid, a[3]);
            }
            Ok(0)
        }
        nr::CHANNEL_RECV => {
            let pid = sched::current_pid();
            let ep = process::channel(pid, a[0])?;
            let cap = (a[2] as usize).min(MAX_MESSAGE);
            check_user(a[1], cap as u64, true)?;
            if a[3] != 0 {
                check_user(a[3], core::mem::size_of::<RecvInfo>() as u64, true)?;
            }
            let msg = match ep.recv(cap, a[4] & NONBLOCK == 0) {
                Ok(m) => m,
                Err(RecvError::WouldBlock) => return Err(Error::WouldBlock),
                Err(RecvError::PeerClosed) => return Err(Error::PeerClosed),
                Err(RecvError::Interrupted) => return Err(Error::Interrupted),
                Err(RecvError::TooSmall(n)) => {
                    if a[3] != 0 {
                        copy_out_struct(a[3], &RecvInfo { len: n as u64, handle: 0 })?;
                    }
                    return Err(Error::BufferTooSmall);
                }
            };
            let len = msg.data.len();
            let h = match msg.handle {
                Some(obj) => match process::insert_handle(pid, obj) {
                    Ok(h) => h,
                    Err(_) => 0, // handle table full: the attached handle is dropped
                },
                None => 0,
            };
            copy_out(a[1], &msg.data)?;
            if a[3] != 0 {
                copy_out_struct(a[3], &RecvInfo { len: len as u64, handle: h })?;
            }
            Ok(len as u64)
        }
        nr::HANDLE_CLOSE => process::close_handle(sched::current_pid(), a[0]).map(|_| 0),
        nr::HANDLE_DUP => {
            let pid = sched::current_pid();
            let obj = process::get_handle(pid, a[0])?;
            process::insert_handle(pid, obj)
        }
        nr::PORT_CREATE => {
            let name = copy_in_str(a[0], a[1], quartz_abi::MAX_PORT_NAME)?;
            let port = Port::create(&name)?;
            process::insert_handle(sched::current_pid(), Object::Port(port))
        }
        nr::PORT_CONNECT => {
            let name = copy_in_str(a[0], a[1], quartz_abi::MAX_PORT_NAME)?;
            let ep = Port::connect(&name)?;
            process::insert_handle(sched::current_pid(), Object::Channel(ep))
        }
        nr::PORT_ACCEPT => {
            let pid = sched::current_pid();
            let port = match process::get_handle(pid, a[0])? {
                Object::Port(p) => p,
                _ => return Err(Error::WrongHandleType),
            };
            let ep = port.accept(a[1] & NONBLOCK == 0)?;
            process::insert_handle(pid, Object::Channel(ep))
        }
        nr::SHM_CREATE => {
            let shm = Shm::create(a[0])?;
            process::insert_handle(sched::current_pid(), Object::Shm(shm))
        }
        nr::SHM_MAP => {
            if a[1] != 0 {
                check_user(a[1], 8, true)?;
            }
            let (va, size) = process::shm_map(sched::current_pid(), a[0])?;
            if a[1] != 0 {
                copy_out_struct(a[1], &size)?;
            }
            Ok(va)
        }
        nr::OBJECT_WAIT => object_wait(a[0], a[1], a[2]),
        nr::FS_LIST => {
            let mut s = String::new();
            for e in crate::bootfs::entries() {
                s.push_str(&e.path);
                s.push('\n');
            }
            for p in crate::memfs::list() {
                s.push_str(&p);
                s.push('\n');
            }
            let n = s.len().min(a[1] as usize);
            copy_out(a[0], &s.as_bytes()[..n])?;
            Ok(s.len() as u64)
        }
        nr::FS_READ => {
            let path = copy_in_str(a[0], a[1], 256)?;
            let owned;
            let data: &[u8] = if let Some(d) = crate::memfs::read(&path) {
                owned = d;
                &owned
            } else {
                crate::bootfs::get(&path).ok_or(Error::NotFound)?
            };
            if a[3] == 0 {
                return Ok(data.len() as u64);
            }
            let off = (a[4] as usize).min(data.len());
            let n = (data.len() - off).min(a[3] as usize).min(1 << 20);
            copy_out(a[2], &data[off..off + n])?;
            Ok(n as u64)
        }
        nr::FS_WRITE => {
            let path = copy_in_str(a[0], a[1], 256)?;
            let data = copy_in(a[2], a[3], quartz_abi::MAX_FILE)?;
            crate::memfs::write(&path, &data, a[4] & quartz_abi::FS_APPEND != 0).map(|_| 0)
        }
        nr::FS_DELETE => {
            let path = copy_in_str(a[0], a[1], 256)?;
            crate::memfs::delete(&path).map(|_| 0)
        }
        nr::FS_MKDIR => {
            let path = copy_in_str(a[0], a[1], 256)?;
            crate::memfs::mkdir(&path).map(|_| 0)
        }
        _ => Err(Error::UnknownSyscall),
    }
}
