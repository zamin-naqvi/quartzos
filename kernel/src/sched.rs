//! Preemptive round-robin scheduler (Phase 6).
//!
//! Kernel threads each own a heap-allocated stack. A context switch saves the
//! callee-saved registers and stack pointer of the running thread and restores
//! the next one's. The APIC timer drives preemption: on each tick the timer
//! handler calls [`tick`], which rotates to the next thread. The boot context
//! becomes thread 0, so no thread is special.
//!
//! Scheduling runs on the BSP only for now; the APs stay parked.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use spin::Mutex;

/// Per-thread activity counters, exposed so the UI can visualize concurrency.
pub static WORKER_COUNTERS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

const STACK_SIZE: usize = 64 * 1024;

struct Thread {
    rsp: u64,
    entry: fn(),
    _stack: Option<Box<[u8]>>, // keeps the stack alive; None for the boot thread
}

struct Scheduler {
    threads: Vec<Thread>,
    current: usize,
}

static SCHED: Mutex<Option<Scheduler>> = Mutex::new(None);
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Switch CPU context: save callee-saved regs + RSP into `*save`, load `load`.
/// System V: `save` in RDI, `load` in RSI.
#[unsafe(naked)]
unsafe extern "C" fn context_switch(save: *mut u64, load: u64) {
    core::arch::naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov [rdi], rsp",
        "mov rsp, rsi",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    );
}

/// First code a new thread runs. We are entered with interrupts disabled (the
/// switch happened inside the timer handler), so read our entry before enabling
/// them, then run it.
extern "C" fn thread_bootstrap() -> ! {
    let entry = {
        let guard = SCHED.lock();
        let s = guard.as_ref().unwrap();
        s.threads[s.current].entry
    };
    x86_64::instructions::interrupts::enable();
    entry();
    // A thread entry should not return; park if it does.
    loop {
        x86_64::instructions::hlt();
    }
}

/// Register the current (boot) execution as thread 0.
pub fn init() {
    let boot = Thread {
        rsp: 0, // filled in on the first switch away
        entry: || {},
        _stack: None,
    };
    *SCHED.lock() = Some(Scheduler {
        threads: alloc::vec![boot],
        current: 0,
    });
}

/// Create a new thread that will run `entry`.
pub fn spawn(entry: fn()) {
    let mut stack = alloc::vec![0u8; STACK_SIZE].into_boxed_slice();
    let base = stack.as_mut_ptr() as u64;
    // Entry RSP must be 8 (mod 16) so the ABI holds after the initial `ret`.
    let top = ((base + STACK_SIZE as u64) & !0xF) - 8;

    // Build the initial frame the switch will pop: r15..rbp (zeros) then the
    // return address (the bootstrap), which `ret` jumps to.
    let rsp = top - 7 * 8;
    unsafe {
        let slots = rsp as *mut u64;
        for i in 0..6 {
            slots.add(i).write(0); // r15, r14, r13, r12, rbx, rbp
        }
        slots.add(6).write(thread_bootstrap as *const () as u64); // ret target
    }

    let mut guard = SCHED.lock();
    let s = guard.as_mut().unwrap();
    s.threads.push(Thread {
        rsp,
        entry,
        _stack: Some(stack),
    });
}

/// Enable preemptive scheduling.
pub fn start() {
    ENABLED.store(true, Ordering::SeqCst);
}

/// Voluntarily give the CPU to the next thread. Background threads call this
/// after a small batch of work so the interactive (desktop) thread is never
/// starved for a whole timer slice.
pub fn yield_now() {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let was = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();
    schedule();
    if was {
        x86_64::instructions::interrupts::enable();
    }
}

/// Called from the timer interrupt (interrupts disabled). Rotate to the next
/// thread if scheduling is enabled.
pub fn tick() {
    if ENABLED.load(Ordering::Relaxed) {
        schedule();
    }
}

fn schedule() {
    // Decide the switch under the lock, then release it before switching so the
    // thread we switch to can take the lock itself.
    let (save, load) = {
        let mut guard = SCHED.lock();
        let s = guard.as_mut().unwrap();
        if s.threads.len() < 2 {
            return;
        }
        let prev = s.current;
        let next = (prev + 1) % s.threads.len();
        s.current = next;
        let save = &mut s.threads[prev].rsp as *mut u64;
        let load = s.threads[next].rsp;
        (save, load)
    };
    unsafe { context_switch(save, load) };
}
