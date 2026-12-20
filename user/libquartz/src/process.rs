//! Processes, time and system information.

use alloc::vec;
use alloc::vec::Vec;

use quartz_abi::{ExitStatus, ProcInfo, SysInfo, NONBLOCK};

use crate::ipc::Handle;
use crate::sys::{self, nr, Result};

pub type Pid = u64;

/// Terminate the calling process.
pub fn exit(code: i32) -> ! {
    unsafe { sys::syscall1(nr::EXIT, code as i64 as u64) };
    loop {
        core::hint::spin_loop();
    }
}

pub fn yield_now() {
    unsafe { sys::syscall0(nr::YIELD) };
}

pub fn sleep_ms(ms: u64) {
    unsafe { sys::syscall1(nr::SLEEP_MS, ms) };
}

/// Monotonic milliseconds since boot.
pub fn clock_ms() -> u64 {
    unsafe { sys::syscall0(nr::CLOCK_MS) }
}

pub fn getpid() -> Pid {
    unsafe { sys::syscall0(nr::GETPID) }
}

/// Write to the kernel log (serial port).
pub fn debug_log(s: &str) {
    unsafe { sys::syscall2(nr::DEBUG_LOG, s.as_ptr() as u64, s.len() as u64) };
}

/// Start a program from the boot image. `path` may be a bare name, resolved
/// in `bin/`. `handle` is moved into the child as its bootstrap handle.
pub fn spawn(path: &str, args: &[&str], handle: Option<Handle>) -> Result<Pid> {
    let mut packed = Vec::new();
    for a in args {
        packed.extend_from_slice(a.as_bytes());
        packed.push(0);
    }
    let raw_h = handle.map_or(0, Handle::into_raw);
    let r = unsafe {
        sys::syscall5(nr::SPAWN, path.as_ptr() as u64, path.len() as u64, packed.as_ptr() as u64, packed.len() as u64, raw_h)
    };
    match sys::check(r) {
        Ok(pid) => Ok(pid),
        Err(e) => {
            // The kernel leaves the handle open on failure; the Rust API
            // consumed it, so close it here.
            if raw_h != 0 {
                drop(unsafe { Handle::from_raw(raw_h) });
            }
            Err(e)
        }
    }
}

fn wait_raw(pid: Pid, flags: u64) -> Result<ExitStatus> {
    let mut st = ExitStatus::default();
    sys::check(unsafe { sys::syscall3(nr::WAIT, pid, &mut st as *mut _ as u64, flags) })?;
    Ok(st)
}

/// Block until child `pid` exits; reaps it.
pub fn wait(pid: Pid) -> Result<ExitStatus> {
    wait_raw(pid, 0)
}

/// `Err(WouldBlock)` if the child is still running.
pub fn try_wait(pid: Pid) -> Result<ExitStatus> {
    wait_raw(pid, NONBLOCK)
}

/// Terminate a descendant process.
pub fn kill(pid: Pid) -> Result<()> {
    sys::check(unsafe { sys::syscall1(nr::KILL, pid) }).map(|_| ())
}

pub fn proc_list() -> Vec<ProcInfo> {
    let mut v = vec![ProcInfo::zeroed(); 64];
    let n = unsafe { sys::syscall2(nr::PROC_LIST, v.as_mut_ptr() as u64, v.len() as u64) };
    let n = sys::check(n).unwrap_or(0) as usize;
    v.truncate(n.min(64));
    v
}

/// Wall-clock date and time from the real-time clock (no time zones yet).
pub fn time_now() -> quartz_abi::DateTime {
    let mut t = quartz_abi::DateTime::default();
    unsafe { sys::syscall1(nr::TIME_NOW, &mut t as *mut _ as u64) };
    t
}

/// Set the computer's clock.
pub fn set_time(t: &quartz_abi::DateTime) -> Result<()> {
    let r = unsafe { sys::syscall1(nr::TIME_SET, t as *const _ as u64) };
    sys::check(r).map(|_| ())
}

/// Scheduler tick counters since boot (for CPU-usage displays).
pub fn cpu_times() -> quartz_abi::CpuTimes {
    let mut t = quartz_abi::CpuTimes::default();
    unsafe { sys::syscall1(nr::CPU_TIMES, &mut t as *mut _ as u64) };
    t
}

/// Save `home/` and power the machine off. Returns only if that failed.
pub fn power_off() -> Result<()> {
    sys::check(unsafe { sys::syscall1(nr::POWER, quartz_abi::POWER_OFF) }).map(|_| ())
}

/// Save `home/` and restart the machine.
pub fn restart() -> Result<()> {
    sys::check(unsafe { sys::syscall1(nr::POWER, quartz_abi::POWER_RESTART) }).map(|_| ())
}

fn text_call(num: u64) -> alloc::string::String {
    let mut buf = alloc::vec![0u8; 16 * 1024];
    let n = unsafe { sys::syscall2(num, buf.as_mut_ptr() as u64, buf.len() as u64) };
    let n = sys::check(n).unwrap_or(0) as usize;
    buf.truncate(n.min(buf.len()));
    alloc::string::String::from_utf8_lossy(&buf).into_owned()
}

/// Disks and partitions for the installer (`DISK_REPORT`).
pub fn disk_report() -> alloc::string::String {
    text_call(nr::DISK_REPORT)
}

/// Progress of a running install (`INSTALL_STATUS`).
pub fn install_status() -> alloc::string::String {
    text_call(nr::INSTALL_STATUS)
}

/// Start installing QuartzOS (`INSTALL`).
pub fn install(disk: u32, first: u64, sectors: u64, flags: u32) -> Result<()> {
    let r = unsafe { sys::syscall4(nr::INSTALL, disk as u64, first, sectors, flags as u64) };
    sys::check(r).map(|_| ())
}

/// The kernel's hardware report (`HW_INFO`): `key=value` lines.
pub fn hw_info() -> alloc::string::String {
    let mut buf = alloc::vec![0u8; 16 * 1024];
    let n = unsafe { sys::syscall2(nr::HW_INFO, buf.as_mut_ptr() as u64, buf.len() as u64) };
    let n = sys::check(n).unwrap_or(0) as usize;
    if n > buf.len() {
        buf.resize(n, 0);
        let m = unsafe { sys::syscall2(nr::HW_INFO, buf.as_mut_ptr() as u64, buf.len() as u64) };
        let m = sys::check(m).unwrap_or(0) as usize;
        buf.truncate(m.min(buf.len()));
    } else {
        buf.truncate(n);
    }
    alloc::string::String::from_utf8_lossy(&buf).into_owned()
}

pub fn sys_info() -> SysInfo {
    let mut s = SysInfo::default();
    unsafe { sys::syscall1(nr::SYS_INFO, &mut s as *mut _ as u64) };
    s
}

/// Human-readable description of an exit status.
pub fn describe(st: &ExitStatus) -> alloc::string::String {
    use quartz_abi::exit_kind;
    match st.kind {
        exit_kind::EXITED => alloc::format!("exited with code {}", st.code),
        exit_kind::FAULT => {
            let name = match st.code {
                0 => "divide error",
                3 => "breakpoint",
                6 => "invalid opcode",
                13 => "general protection fault",
                14 => "page fault",
                _ => "exception",
            };
            alloc::format!("killed by {} (vector {}, addr {:#x})", name, st.code, st.fault_addr)
        }
        _ => alloc::string::String::from("killed"),
    }
}
