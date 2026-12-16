//! Threads (ABI v3).
//!
//! ```ignore
//! let h = thread::spawn(|| 6 * 7)?;
//! assert_eq!(h.join(), 42);
//! ```
//!
//! Every thread shares the process's address space, heap and handles. A
//! panic in any thread ends the whole process (exit code 101), and
//! [`process::exit`](crate::process::exit) from any thread ends all of them.
//! Returning from `main` ends the process even if other threads still run.
//!
//! Each thread gets its own stack from `VM_MAP` (default
//! [`DEFAULT_STACK`]); the mapping below it is left unmapped by the kernel's
//! allocator, so an overflow faults instead of corrupting a neighbour. A
//! finishing thread unmaps its own stack and exits without touching it again.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::sync::{futex_wait, futex_wake};
use crate::sys::{self, nr, Result};

/// Stack size for [`spawn`].
pub const DEFAULT_STACK: usize = 256 * 1024;
const MIN_STACK: usize = 16 * 1024;

struct Packet<T> {
    /// 0 while running, 1 once `result` is written.
    done: AtomicU32,
    result: UnsafeCell<Option<T>>,
}

unsafe impl<T: Send> Sync for Packet<T> {}
unsafe impl<T: Send> Send for Packet<T> {}

/// Owned permission to wait for a thread. Dropping it detaches the thread.
pub struct JoinHandle<T> {
    packet: Arc<Packet<T>>,
    tid: u64,
}

impl<T> JoinHandle<T> {
    /// Kernel thread id.
    pub fn tid(&self) -> u64 {
        self.tid
    }

    pub fn is_finished(&self) -> bool {
        self.packet.done.load(Ordering::Acquire) != 0
    }

    /// Wait for the thread to finish and take its return value.
    pub fn join(self) -> T {
        while self.packet.done.load(Ordering::Acquire) == 0 {
            let _ = futex_wait(&self.packet.done, 0, None);
        }
        // `done` is set only after `result` is written, and only once.
        unsafe { (*self.packet.result.get()).take().expect("thread result taken twice") }
    }
}

/// Thread options.
pub struct Builder {
    stack_size: usize,
}

impl Default for Builder {
    fn default() -> Self {
        Self::new()
    }
}

impl Builder {
    pub fn new() -> Self {
        Builder { stack_size: DEFAULT_STACK }
    }

    pub fn stack_size(mut self, bytes: usize) -> Self {
        self.stack_size = bytes;
        self
    }

    pub fn spawn<F, T>(self, f: F) -> Result<JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let size = self.stack_size.max(MIN_STACK).div_ceil(4096) * 4096;
        let stack = crate::mem::map(size)?;
        let base = stack.as_mut_ptr() as u64;

        let packet = Arc::new(Packet { done: AtomicU32::new(0), result: UnsafeCell::new(None) });
        let theirs = packet.clone();
        let body: Box<dyn FnOnce() + Send> = Box::new(move || {
            let r = f();
            unsafe { *theirs.result.get() = Some(r) };
            theirs.done.store(1, Ordering::Release);
            futex_wake(&theirs.done, u32::MAX);
        });
        let start = Box::into_raw(Box::new(Start { body, stack: base, size: size as u64 }));
        // The kernel enters with rsp = top (page aligned) and rdi = start.
        let r = unsafe { sys::syscall3(nr::THREAD_CREATE, trampoline as *const () as u64, base + size as u64, start as u64) };
        match sys::check(r) {
            Ok(tid) => Ok(JoinHandle { packet, tid }),
            Err(e) => {
                unsafe {
                    drop(Box::from_raw(start));
                    let _ = crate::mem::unmap(base as *mut u8, size);
                }
                Err(e)
            }
        }
    }
}

/// Start a thread running `f` with the default stack.
pub fn spawn<F, T>(f: F) -> Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    Builder::new().spawn(f)
}

/// End the calling thread. If it is the last one, the process exits with
/// `code`. Its stack is not freed (use a returning closure for that).
pub fn exit(code: i32) -> ! {
    unsafe { sys::syscall1(nr::THREAD_EXIT, code as u64) };
    unreachable!()
}

pub fn yield_now() {
    unsafe { sys::syscall0(nr::YIELD) };
}

struct Start {
    body: Box<dyn FnOnce() + Send>,
    stack: u64,
    size: u64,
}

#[repr(C)]
struct StackRange {
    addr: u64,
    size: u64,
}

/// Runs the closure; returns the stack to unmap (in rax:rdx).
extern "C" fn thread_main(start: *mut Start) -> StackRange {
    let Start { body, stack, size } = *unsafe { Box::from_raw(start) };
    body();
    StackRange { addr: stack, size }
}

/// Entry point of every thread: run, then unmap the stack and exit using only
/// registers (nothing touches the stack after `VM_UNMAP`).
#[unsafe(naked)]
unsafe extern "C" fn trampoline() -> ! {
    core::arch::naked_asm!(
        "and rsp, -16",
        "call {main}",
        "mov rdi, rax",
        "mov rsi, rdx",
        "mov eax, {unmap}",
        "syscall",
        "xor edi, edi",
        "mov eax, {exit}",
        "syscall",
        "ud2",
        main = sym thread_main,
        unmap = const nr::VM_UNMAP,
        exit = const nr::THREAD_EXIT,
    );
}
