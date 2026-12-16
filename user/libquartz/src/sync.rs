//! Locks for multi-threaded processes (ABI v3), built on futexes.
//!
//! An uncontended lock or unlock is one atomic instruction; the kernel is only
//! entered to sleep (`FUTEX_WAIT`) or to wake a sleeper (`FUTEX_WAKE`). User
//! threads all run on one CPU today, so spinning would only burn the time
//! slice of the thread holding the lock: contended paths sleep at once.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering};

use quartz_abi::WAIT_FOREVER;

use crate::sys::{self, nr, Error, Result};

/// Sleep while `*word == expected`.
///
/// Returns `Ok(true)` when woken by [`futex_wake`] (or spuriously),
/// `Ok(false)` on timeout, and `Err(WouldBlock)` at once if the value already
/// differs. Callers must re-check their condition in a loop.
pub fn futex_wait(word: &AtomicU32, expected: u32, timeout_ms: Option<u64>) -> Result<bool> {
    let t = timeout_ms.unwrap_or(WAIT_FOREVER);
    let r = unsafe { sys::syscall3(nr::FUTEX_WAIT, word.as_ptr() as u64, expected as u64, t) };
    sys::check(r).map(|v| v == 0)
}

/// Wake up to `count` threads sleeping on `word`. Returns how many woke.
pub fn futex_wake(word: &AtomicU32, count: u32) -> u32 {
    let r = unsafe { sys::syscall2(nr::FUTEX_WAKE, word.as_ptr() as u64, count as u64) };
    sys::check(r).unwrap_or(0) as u32
}

// ------------------------------------------------------------------ RawMutex

/// A lock without data. 0 = free, 1 = held, 2 = held and someone may sleep.
pub struct RawMutex {
    state: AtomicU32,
}

impl RawMutex {
    pub const fn new() -> Self {
        RawMutex { state: AtomicU32::new(0) }
    }

    pub fn try_lock(&self) -> bool {
        self.state.compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed).is_ok()
    }

    pub fn lock(&self) {
        if self.try_lock() {
            return;
        }
        // Mark contended; whoever unlocks will wake one sleeper.
        while self.state.swap(2, Ordering::Acquire) != 0 {
            match futex_wait(&self.state, 2, None) {
                Ok(_) | Err(Error::WouldBlock) => {}
                // Being killed: the process is ending, stop waiting.
                Err(_) => crate::process::exit(130),
            }
        }
    }

    /// # Safety
    /// The caller must hold the lock.
    pub unsafe fn unlock(&self) {
        if self.state.swap(0, Ordering::Release) == 2 {
            futex_wake(&self.state, 1);
        }
    }
}

impl Default for RawMutex {
    fn default() -> Self {
        Self::new()
    }
}

// --------------------------------------------------------------------- Mutex

/// A mutual-exclusion lock protecting a `T`.
pub struct Mutex<T: ?Sized> {
    raw: RawMutex,
    data: UnsafeCell<T>,
}

unsafe impl<T: ?Sized + Send> Send for Mutex<T> {}
unsafe impl<T: ?Sized + Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(v: T) -> Self {
        Mutex { raw: RawMutex::new(), data: UnsafeCell::new(v) }
    }

    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }
}

impl<T: ?Sized> Mutex<T> {
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.raw.lock();
        MutexGuard { m: self }
    }

    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.raw.try_lock().then(|| MutexGuard { m: self })
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.data.get_mut()
    }
}

impl<T: Default> Default for Mutex<T> {
    fn default() -> Self {
        Mutex::new(T::default())
    }
}

pub struct MutexGuard<'a, T: ?Sized> {
    m: &'a Mutex<T>,
}

unsafe impl<T: ?Sized + Sync> Sync for MutexGuard<'_, T> {}

impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.m.data.get() }
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.m.data.get() }
    }
}

impl<T: ?Sized> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        unsafe { self.m.raw.unlock() }
    }
}

// ------------------------------------------------------------------- Condvar

/// A condition variable: wait for a change made under a [`Mutex`].
///
/// A sequence counter makes the unlock-and-sleep step safe: a notify that
/// lands between releasing the mutex and `FUTEX_WAIT` changes the counter, so
/// the wait returns at once instead of missing it.
pub struct Condvar {
    seq: AtomicU32,
}

impl Condvar {
    pub const fn new() -> Self {
        Condvar { seq: AtomicU32::new(0) }
    }

    /// Release the lock, sleep until notified, re-take the lock. May wake
    /// spuriously: use it in a loop that re-checks the condition.
    pub fn wait<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        self.wait_timeout(guard, None).0
    }

    /// Like [`wait`](Self::wait) with a limit; the flag is `true` if the time
    /// ran out without a notify.
    pub fn wait_timeout<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>, ms: Option<u64>) -> (MutexGuard<'a, T>, bool) {
        let seen = self.seq.load(Ordering::Relaxed);
        let m = guard.m;
        drop(guard);
        let timed_out = match futex_wait(&self.seq, seen, ms) {
            Ok(woken) => !woken,
            Err(Error::WouldBlock) => false,
            Err(_) => crate::process::exit(130),
        };
        // Re-take as "contended": other waiters may be queued on the mutex.
        while m.raw.state.swap(2, Ordering::Acquire) != 0 {
            let _ = futex_wait(&m.raw.state, 2, None);
        }
        (MutexGuard { m }, timed_out)
    }

    pub fn notify_one(&self) {
        self.seq.fetch_add(1, Ordering::Release);
        futex_wake(&self.seq, 1);
    }

    pub fn notify_all(&self) {
        self.seq.fetch_add(1, Ordering::Release);
        futex_wake(&self.seq, u32::MAX);
    }
}

impl Default for Condvar {
    fn default() -> Self {
        Self::new()
    }
}
