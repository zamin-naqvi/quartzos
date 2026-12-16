//! Interrupt-safe locking.
//!
//! [`IrqMutex`] is a spinlock that disables interrupts on the local CPU for as
//! long as it is held, and restores the previous interrupt state on release.
//!
//! Why: on a single CPU, a plain spinlock shared between thread code and an
//! interrupt handler (or the scheduler, which runs from the timer interrupt)
//! deadlocks if the interrupt arrives while the thread holds the lock: the
//! handler spins forever on a lock whose owner can never run again. Masking
//! interrupts while the lock is held makes that impossible. Every lock that can
//! be reached from interrupt context (scheduler, allocators, page tables, input
//! buffers, serial log, IPC objects) uses this type.
//!
//! SMP note: processes currently run on the bootstrap processor only. When the
//! scheduler goes multicore, the spin part already provides cross-CPU mutual
//! exclusion; the interrupt masking keeps the local-CPU guarantee.

use core::ops::{Deref, DerefMut};

use spin::{Mutex, MutexGuard};
use x86_64::instructions::interrupts;

pub struct IrqMutex<T> {
    inner: Mutex<T>,
}

pub struct IrqGuard<'a, T> {
    guard: Option<MutexGuard<'a, T>>,
    restore: bool,
}

impl<T> IrqMutex<T> {
    pub const fn new(value: T) -> Self {
        Self { inner: Mutex::new(value) }
    }

    pub fn lock(&self) -> IrqGuard<'_, T> {
        let restore = interrupts::are_enabled();
        interrupts::disable();
        IrqGuard { guard: Some(self.inner.lock()), restore }
    }

    /// Lock only if it is free right now (for paths that must never spin).
    #[allow(dead_code)]
    pub fn try_lock(&self) -> Option<IrqGuard<'_, T>> {
        let restore = interrupts::are_enabled();
        interrupts::disable();
        match self.inner.try_lock() {
            Some(g) => Some(IrqGuard { guard: Some(g), restore }),
            None => {
                if restore {
                    interrupts::enable();
                }
                None
            }
        }
    }
}

impl<T> Deref for IrqGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.guard.as_ref().unwrap()
    }
}

impl<T> DerefMut for IrqGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.guard.as_mut().unwrap()
    }
}

impl<T> Drop for IrqGuard<'_, T> {
    fn drop(&mut self) {
        // Release the lock before re-enabling interrupts.
        self.guard.take();
        if self.restore {
            interrupts::enable();
        }
    }
}

/// Run `f` with interrupts disabled, restoring the previous state afterwards.
pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    interrupts::without_interrupts(f)
}
