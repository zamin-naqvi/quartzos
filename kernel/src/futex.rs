//! Futexes: user-space locks that only enter the kernel to sleep or wake.
//!
//! `FUTEX_WAIT(addr, expected)` sleeps the calling thread if the `u32` at
//! `addr` still holds `expected`; `FUTEX_WAKE(addr, n)` wakes up to `n`
//! sleepers. Waiters are keyed by (process, address), so the same virtual
//! address in two processes never collides.
//!
//! The compare and the registration happen with interrupts disabled, so on the
//! single scheduling CPU no other thread can change the value in between and a
//! wake can't be lost. Like every futex implementation, a waiter may also
//! return without a matching wake (callers re-check their condition in a loop).

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use quartz_abi::{Error, WAIT_FOREVER};

use crate::sched::{self, Tid};
use crate::sync::IrqMutex;

static WAITERS: IrqMutex<BTreeMap<(u64, u64), Vec<Tid>>> = IrqMutex::new(BTreeMap::new());

/// Returns 0 if woken, 1 on timeout. `addr` must be 4-byte aligned; it is
/// checked against the current address space here.
pub fn wait(pid: u64, addr: u64, expected: u32, timeout_ms: u64) -> Result<u64, Error> {
    let tid = sched::current_tid();
    crate::sync::without_interrupts(|| {
        crate::syscall::check_user(addr, 4, false)?;
        let v = unsafe { core::ptr::read_volatile(addr as *const u32) };
        if v != expected {
            return Err(Error::WouldBlock);
        }
        if sched::kill_pending() {
            return Err(Error::Interrupted);
        }
        WAITERS.lock().entry((pid, addr)).or_default().push(tid);
        if timeout_ms == WAIT_FOREVER {
            sched::prepare_block();
        } else {
            sched::prepare_block_timeout(timeout_ms.max(1));
        }
        Ok(())
    })?;
    sched::block();
    // Still registered = nobody woke us (timeout, kill or a spurious wake).
    let still = {
        let mut w = WAITERS.lock();
        let mut found = false;
        if let Some(list) = w.get_mut(&(pid, addr)) {
            if let Some(i) = list.iter().position(|&t| t == tid) {
                list.swap_remove(i);
                found = true;
            }
            if list.is_empty() {
                w.remove(&(pid, addr));
            }
        }
        found
    };
    if sched::kill_pending() {
        return Err(Error::Interrupted);
    }
    Ok(still as u64)
}

/// Wake up to `count` waiters on (pid, addr). Returns how many were woken.
pub fn wake(pid: u64, addr: u64, count: u64) -> u64 {
    let woken: Vec<Tid> = {
        let mut w = WAITERS.lock();
        let Some(list) = w.get_mut(&(pid, addr)) else { return 0 };
        let n = (count as usize).min(list.len());
        let out: Vec<Tid> = list.drain(..n).collect();
        if list.is_empty() {
            w.remove(&(pid, addr));
        }
        out
    };
    for &t in &woken {
        sched::wake(t);
    }
    woken.len() as u64
}

/// Drop every waiter record of a process (it exited).
pub fn forget_process(pid: u64) {
    WAITERS.lock().retain(|k, _| k.0 != pid);
}
