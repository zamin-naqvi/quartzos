//! Preemptive scheduler: kernel threads and user threads.
//!
//! Each thread owns a kernel stack (with a guard page, see `kstack`), an FPU
//! state, and the CR3 of its address space (the kernel's for kernel threads).
//! A context switch saves RFLAGS and the callee-saved registers on the old
//! thread's kernel stack, stores its stack pointer, loads the new one, switches
//! CR3 if the address space differs, and restores the new thread's registers.
//!
//! States: `Running` (exactly one), `Ready` (in the run queue), `Blocked`
//! (waiting on an IPC object or a child), `Sleeping` (until a deadline), `Dead`
//! (reaped on a later switch; a thread can't free the stack it runs on).
//! When nothing is ready the idle thread halts the CPU until the next
//! interrupt.
//!
//! Every scheduler entry point runs with interrupts disabled, and the state
//! lives in an [`IrqMutex`]. The timer interrupt (`tick`) preempts the running
//! thread every tick, round-robin.
//!
//! Multicore: every CPU runs this scheduler from its own timer. Each thread
//! belongs to one CPU and only ever runs there: kernel threads (the desktop,
//! drivers) on the BSP, and all threads of a user process on the CPU it was
//! given when it started (the least busy one, preferring the APs). Because
//! an address space is only ever live on one CPU, page-table changes never
//! need cross-CPU TLB shootdowns, and a thread being switched out can't be
//! picked up by another CPU before its registers are saved. Waking a thread
//! that belongs to an idle CPU sends that CPU a reschedule IPI.
//! The state is one global lock (`SCHED`); each CPU has its own run queue,
//! current thread and idle thread inside it.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::cpu::{self, FpuState};
use crate::kstack::KernelStack;
use crate::percpu::{self, MAX_CPUS};
use crate::sync::IrqMutex;
use crate::{gdt, syscall, vmm};

pub type Tid = u64;

/// Timer frequency; one tick is one scheduling quantum.
pub const TICK_HZ: u32 = 250;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Running,
    Ready,
    Blocked,
    Sleeping,
    Dead,
}

/// What a thread does the first time it runs.
enum Start {
    None,
    Kernel(fn()),
    User { rip: u64, rsp: u64, a0: u64, a1: u64, a2: u64 },
    /// Every general register (Linux processes: exec, fork children,
    /// clone threads), in `syscall::Frame` order.
    UserFull(Box<[u64; 16]>),
}

struct Thread {
    pid: u64, // 0 = kernel thread
    name: &'static str,
    state: State,
    rsp: u64,
    cr3: u64,
    kstack: Option<KernelStack>, // None for the boot thread
    fpu: Box<FpuState>,
    queued: bool,
    wake_at: u64,
    /// Sleeping as a timed wait (OBJECT_WAIT): IPC wakeups end it early.
    /// Plain sleeps (SLEEP_MS) only end at their deadline or on kill.
    timed_wait: bool,
    ticks: u64,
    kill: bool,
    start: Start,
    /// The CPU this thread runs on (never changes).
    cpu: usize,
    /// Runs a Linux program (Linux system-call numbers).
    linux: bool,
    /// FS segment base (thread-local storage of Linux programs).
    fs_base: u64,
}

impl Thread {
    fn kstack_top(&self) -> u64 {
        self.kstack.as_ref().map_or(0, |k| k.top())
    }
}

struct Scheduler {
    // Boxed so a thread's `rsp` field keeps its address while the map changes.
    threads: BTreeMap<Tid, Box<Thread>>,
    runq: [VecDeque<Tid>; MAX_CPUS],
    sleepers: Vec<Tid>,
    /// Per CPU: the running thread and the idle thread (0 = CPU not in use).
    current: [Tid; MAX_CPUS],
    idle: [Tid; MAX_CPUS],
    /// CPUs taking part (indices 0..online).
    online: usize,
    next_tid: Tid,
    total_ticks: u64,
    idle_ticks: u64,
    /// Per CPU: ticks and idle ticks (for per-core load graphs).
    cpu_ticks: [(u64, u64); MAX_CPUS],
}

impl Scheduler {
    /// The running thread of the calling CPU.
    fn cur(&self) -> Tid {
        self.current[percpu::this_cpu()]
    }

    /// CPU for a new thread of process `pid`: the CPU its other threads use,
    /// else the least busy CPU (the BSP counts the desktop and drivers, so
    /// apps go to the APs first).
    fn pick_cpu(&self, pid: u64) -> usize {
        if pid == 0 || self.online <= 1 {
            return 0;
        }
        if let Some(t) = self.threads.values().find(|t| t.pid == pid && t.state != State::Dead) {
            return t.cpu;
        }
        let mut load = [0usize; MAX_CPUS];
        load[0] = 3;
        for t in self.threads.values() {
            if t.pid != 0 && t.state != State::Dead {
                load[t.cpu] += 1;
            }
        }
        (0..self.online).min_by_key(|&c| (load[c], c == 0)).unwrap_or(0)
    }
}

static SCHED: IrqMutex<Option<Scheduler>> = IrqMutex::new(None);
static ENABLED: AtomicBool = AtomicBool::new(false);
static NOW_TICKS: AtomicU64 = AtomicU64::new(0);

fn with<R>(f: impl FnOnce(&mut Scheduler) -> R) -> R {
    let mut g = SCHED.lock();
    f(g.as_mut().expect("scheduler not initialized"))
}

/// Save the old context and load the new one. System V args: `save` (where to
/// store the old RSP) in RDI, `load` (new RSP) in RSI, new CR3 in RDX.
#[unsafe(naked)]
unsafe extern "C" fn context_switch(save: *mut u64, load: u64, cr3: u64) {
    core::arch::naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "pushfq",
        "mov [rdi], rsp",
        "mov rsp, rsi",
        // Both stacks live in the shared kernel half, so switching CR3 after
        // the stack switch is safe. Skip it (and the TLB flush) if unchanged.
        "mov rax, cr3",
        "cmp rax, rdx",
        "je 2f",
        "mov cr3, rdx",
        "2:",
        "popfq",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    );
}

/// Drop to ring 3 at `rip` with stack `rsp` and the entry arguments in
/// rdi/rsi/rdx. Every other register is zeroed so no kernel value leaks.
#[unsafe(naked)]
unsafe extern "C" fn enter_user(rip: u64, rsp: u64, a0: u64, a1: u64, a2: u64) -> ! {
    core::arch::naked_asm!(
        "push {ss}",
        "push rsi",
        "push 0x202",   // RFLAGS: IF=1
        "push {cs}",
        "push rdi",
        "mov rdi, rdx",
        "mov rsi, rcx",
        "mov rdx, r8",
        "xor eax, eax",
        "xor ebx, ebx",
        "xor ecx, ecx",
        "xor ebp, ebp",
        "xor r8d, r8d",
        "xor r9d, r9d",
        "xor r10d, r10d",
        "xor r11d, r11d",
        "xor r12d, r12d",
        "xor r13d, r13d",
        "xor r14d, r14d",
        "xor r15d, r15d",
        "iretq",
        ss = const gdt::USER_SS as u64,
        cs = const gdt::USER_CS as u64,
    );
}

/// Drop to ring 3 with every register from `regs` (`syscall::Frame` order:
/// rax rdi rsi rdx r10 r8 r9 r15 r14 r13 r12 rbx rbp r11 rcx rsp; rcx is the
/// entry point, r11 the RFLAGS).
#[unsafe(naked)]
unsafe extern "C" fn enter_user_full(regs: *const u64) -> ! {
    core::arch::naked_asm!(
        "mov rax, rdi",
        "push {ss}",
        "push qword ptr [rax + 120]",
        "mov rcx, [rax + 104]",
        "and rcx, 0xcd5", // arithmetic flags and DF only
        "or rcx, 0x202",  // IF on
        "push rcx",
        "push {cs}",
        "push qword ptr [rax + 112]",
        "mov rdi, [rax + 8]",
        "mov rsi, [rax + 16]",
        "mov rdx, [rax + 24]",
        "mov r10, [rax + 32]",
        "mov r8, [rax + 40]",
        "mov r9, [rax + 48]",
        "mov r15, [rax + 56]",
        "mov r14, [rax + 64]",
        "mov r13, [rax + 72]",
        "mov r12, [rax + 80]",
        "mov rbx, [rax + 88]",
        "mov rbp, [rax + 96]",
        "mov r11, [rax + 104]",
        "mov rcx, [rax + 112]",
        "mov rax, [rax]",
        "iretq",
        ss = const gdt::USER_SS as u64,
        cs = const gdt::USER_CS as u64,
    );
}

/// First code every new thread runs (entered with interrupts disabled).
extern "C" fn thread_start() -> ! {
    let start = with(|s| {
        let cur = s.cur();
        let t = s.threads.get_mut(&cur).unwrap();
        core::mem::replace(&mut t.start, Start::None)
    });
    match start {
        Start::Kernel(f) => {
            x86_64::instructions::interrupts::enable();
            f();
            exit_current();
        }
        Start::User { rip, rsp, a0, a1, a2 } => unsafe { enter_user(rip, rsp, a0, a1, a2) },
        Start::UserFull(regs) => {
            let r: [u64; 16] = *regs;
            drop(regs);
            unsafe { enter_user_full(r.as_ptr()) }
        }
        Start::None => panic!("thread started twice"),
    }
}

fn idle_main() {
    loop {
        x86_64::instructions::interrupts::enable();
        x86_64::instructions::hlt();
    }
}

/// Register the boot context as the "desktop" kernel thread and create the
/// idle thread.
pub fn init() {
    let kcr3 = vmm::kernel_pml4();
    let mut threads = BTreeMap::new();
    threads.insert(
        1,
        Box::new(Thread {
            pid: 0,
            name: "desktop",
            state: State::Running,
            rsp: 0,
            cr3: kcr3,
            kstack: None,
            fpu: cpu::new_fpu_state(),
            queued: false,
            wake_at: 0,
            timed_wait: false,
            ticks: 0,
            kill: false,
            start: Start::None,
            cpu: 0,
            linux: false,
            fs_base: 0,
        }),
    );
    let mut current = [0; MAX_CPUS];
    current[0] = 1;
    *SCHED.lock() = Some(Scheduler {
        threads,
        runq: [const { VecDeque::new() }; MAX_CPUS],
        sleepers: Vec::new(),
        current,
        idle: [0; MAX_CPUS],
        online: 1,
        next_tid: 2,
        total_ticks: 0,
        idle_ticks: 0,
        cpu_ticks: [(0, 0); MAX_CPUS],
    });
    let idle = spawn_kernel("idle", idle_main).expect("no memory for the idle thread");
    with(|s| {
        s.idle[0] = idle;
        // The idle thread is never queued; it runs only when the queue is empty.
        s.runq[0].retain(|&t| t != idle);
        s.threads.get_mut(&idle).unwrap().queued = false;
    });
}

/// Join the scheduler on application processor `cpu`: the calling boot
/// context becomes that CPU's idle thread. Returns once registered; the
/// caller then enables interrupts and halts, and its timer does the rest.
pub fn init_ap(cpu: usize) {
    let kcr3 = vmm::kernel_pml4();
    let fpu = cpu::new_fpu_state();
    with(|s| {
        let tid = s.next_tid;
        s.next_tid += 1;
        s.threads.insert(
            tid,
            Box::new(Thread {
                pid: 0,
                name: "idle",
                state: State::Running,
                rsp: 0,
                cr3: kcr3,
                kstack: None,
                fpu,
                queued: false,
                wake_at: 0,
                timed_wait: false,
                ticks: 0,
                kill: false,
                start: Start::None,
                cpu,
                linux: false,
                fs_base: 0,
            }),
        );
        s.current[cpu] = tid;
        s.idle[cpu] = tid;
        s.online = s.online.max(cpu + 1);
    });
}

/// Has the BSP started scheduling (so APs may join)?
pub fn started() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// CPUs the scheduler runs on.
pub fn online_cpus() -> usize {
    SCHED.lock().as_ref().map_or(1, |s| s.online)
}

fn new_thread(pid: u64, name: &'static str, cr3: u64, start: Start) -> Option<Tid> {
    new_thread_ex(pid, name, cr3, start, false, 0)
}

fn new_thread_ex(pid: u64, name: &'static str, cr3: u64, start: Start, linux: bool, fs_base: u64) -> Option<Tid> {
    let kstack = KernelStack::new()?;
    let top = kstack.top();
    // Initial frame popped by context_switch: rflags, r15..rbp, return address.
    // `ret` lands in thread_start with rsp = top - 8, as if it had been called.
    let rsp = top - 16 - 7 * 8;
    unsafe {
        let slots = rsp as *mut u64;
        slots.write(0x2); // RFLAGS: reserved bit only, IF=0
        for i in 1..7 {
            slots.add(i).write(0);
        }
        slots.add(7).write(thread_start as *const () as u64);
        slots.add(8).write(0);
    }
    let fpu = cpu::new_fpu_state();
    Some(with(|s| {
        let tid = s.next_tid;
        s.next_tid += 1;
        // before inserting, so the new thread doesn't find itself
        let cpu = s.pick_cpu(pid);
        s.threads.insert(
            tid,
            Box::new(Thread {
                pid,
                name,
                state: State::Ready,
                rsp,
                cr3,
                kstack: Some(kstack),
                fpu,
                queued: true,
                wake_at: 0,
                timed_wait: false,
                ticks: 0,
                kill: false,
                start,
                cpu,
                linux,
                fs_base,
            }),
        );
        s.runq[cpu].push_back(tid);
        kick(s, cpu);
        tid
    }))
}

/// A thread of `cpu` became ready: if that is another CPU sitting in its
/// idle thread, interrupt it so it runs the thread now (not at its next
/// tick). Called with the scheduler lock held (interrupts off).
fn kick(s: &Scheduler, cpu: usize) {
    if cpu != percpu::this_cpu() && cpu < s.online && s.current[cpu] == s.idle[cpu] && ENABLED.load(Ordering::Relaxed) {
        crate::apic::send_resched(percpu::apic_id(cpu));
    }
}

/// Create a kernel thread running `f`.
pub fn spawn_kernel(name: &'static str, f: fn()) -> Option<Tid> {
    new_thread(0, name, vmm::kernel_pml4(), Start::Kernel(f))
}

/// Create the first thread of a user process.
pub fn spawn_user(pid: u64, cr3: u64, rip: u64, rsp: u64, args: [u64; 3]) -> Option<Tid> {
    new_thread(pid, "user", cr3, Start::User { rip, rsp, a0: args[0], a1: args[1], a2: args[2] })
}

/// Start a thread of a Linux process with every register given (`regs` in
/// `syscall::Frame` order; rcx = entry point, rsp = stack, r11 = RFLAGS).
pub fn spawn_linux(pid: u64, cr3: u64, regs: [u64; 16], fs_base: u64) -> Option<Tid> {
    new_thread_ex(pid, "linux", cr3, Start::UserFull(Box::new(regs)), true, fs_base)
}

/// Set the running thread's FS base (Linux `arch_prctl(ARCH_SET_FS)`).
pub fn set_fs_base(v: u64) {
    crate::sync::without_interrupts(|| {
        with(|s| {
            let cur = s.cur();
            s.threads.get_mut(&cur).unwrap().fs_base = v;
        });
        crate::hwguard::wrmsr(0xC000_0100, v);
    });
}

pub fn fs_base() -> u64 {
    with(|s| s.threads.get(&s.cur()).map_or(0, |t| t.fs_base))
}

/// Mark the running thread as native or Linux (exec between the two).
pub fn set_linux(on: bool) {
    with(|s| {
        let cur = s.cur();
        s.threads.get_mut(&cur).unwrap().linux = on;
    });
    crate::syscall::set_linux_cpu(percpu::this_cpu(), on);
}

/// Enable preemptive scheduling.
pub fn start() {
    ENABLED.store(true, Ordering::SeqCst);
}

/// Pick the next thread and switch to it. Interrupts must be disabled.
fn schedule() {
    let mut reaped: Vec<Box<Thread>> = Vec::new();
    let switch = {
        let mut g = SCHED.lock();
        let s = g.as_mut().unwrap();
        let cpu = percpu::this_cpu();

        // Free this CPU's dead threads other than the one we are running on
        // (their stacks were only ever live in this CPU's TLB).
        let cur = s.current[cpu];
        let dead: Vec<Tid> = s
            .threads
            .iter()
            .filter(|(t, th)| **t != cur && th.state == State::Dead && th.cpu == cpu)
            .map(|(t, _)| *t)
            .collect();
        for t in dead {
            reaped.push(s.threads.remove(&t).unwrap());
        }

        let idle = s.idle[cpu];
        {
            let t = s.threads.get_mut(&cur).unwrap();
            if t.state == State::Running {
                t.state = State::Ready;
                if cur != idle && !t.queued {
                    t.queued = true;
                    s.runq[cpu].push_back(cur);
                }
            }
        }
        let next = loop {
            match s.runq[cpu].pop_front() {
                Some(n) => {
                    let Some(t) = s.threads.get_mut(&n) else { continue };
                    t.queued = false;
                    if t.state == State::Ready {
                        break n;
                    }
                }
                None => break idle,
            }
        };
        s.threads.get_mut(&next).unwrap().state = State::Running;
        if next == cur {
            None
        } else {
            s.current[cpu] = next;
            let n = s.threads.get(&next).unwrap();
            let top = n.kstack_top();
            if top != 0 {
                gdt::set_kernel_stack(cpu, top);
                syscall::set_kernel_stack(cpu, top);
            }
            let load = n.rsp;
            let cr3 = n.cr3;
            syscall::set_linux_cpu(cpu, n.linux);
            if n.linux || n.fs_base != 0 {
                crate::hwguard::wrmsr(0xC000_0100, n.fs_base);
            }
            let fpu_next: *const FpuState = &*n.fpu;
            let p = s.threads.get_mut(&cur).unwrap();
            let save: *mut u64 = &mut p.rsp;
            let fpu_prev: *mut FpuState = &mut *p.fpu;
            Some((save, load, cr3, fpu_prev, fpu_next))
        }
    };
    drop(reaped);
    if let Some((save, load, cr3, fpu_prev, fpu_next)) = switch {
        // The boxed threads stay alive: neither `cur` nor `next` is Dead-and-
        // not-current, so neither can be reaped before we switch.
        unsafe {
            cpu::fxsave(fpu_prev);
            cpu::fxrstor(fpu_next);
            context_switch(save, load, cr3);
        }
    }
}

/// Timer interrupt hook: account the tick, wake sleepers, preempt.
pub fn tick() {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let cpu = percpu::this_cpu();
    if cpu == 0 {
        NOW_TICKS.fetch_add(1, Ordering::Relaxed);
    }
    let now = crate::apic::now_ms();
    with(|s| {
        // CPU time is counted on every CPU: busy = 1 - idle/total.
        s.total_ticks += 1;
        let cur = s.current[cpu];
        s.cpu_ticks[cpu].0 += 1;
        if cur == s.idle[cpu] {
            s.idle_ticks += 1;
            s.cpu_ticks[cpu].1 += 1;
        }
        s.threads.get_mut(&cur).unwrap().ticks += 1;
        let mut i = 0;
        while i < s.sleepers.len() {
            let tid = s.sleepers[i];
            let due = s.threads.get(&tid).map_or(true, |t| t.state != State::Sleeping || t.wake_at <= now);
            if due {
                s.sleepers.swap_remove(i);
                make_ready(s, tid);
            } else {
                i += 1;
            }
        }
    });
    schedule();
}

/// Wake a Blocked/Sleeping thread. It goes to the *front* of the run queue
/// (a wake-up boost): threads that sleep or wait on I/O — the desktop, the
/// shell, servers — run as soon as their event arrives instead of waiting
/// behind every CPU-bound thread's full time slice. CPU-bound threads still
/// get every tick the interactive ones don't use.
fn make_ready(s: &mut Scheduler, tid: Tid) {
    let mut kick_cpu = None;
    if let Some(t) = s.threads.get_mut(&tid) {
        if matches!(t.state, State::Blocked | State::Sleeping) {
            t.state = State::Ready;
            if !t.queued {
                t.queued = true;
                s.runq[t.cpu].push_front(tid);
                kick_cpu = Some(t.cpu);
            }
        }
    }
    if let Some(c) = kick_cpu {
        kick(s, c);
    }
}

/// Reschedule IPI from another CPU: a thread of ours became ready.
pub fn resched_ipi() {
    if ENABLED.load(Ordering::Relaxed) {
        schedule();
    }
}

/// Give the CPU to the next ready thread.
pub fn yield_now() {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    crate::sync::without_interrupts(schedule);
}

pub fn is_idle(tid: Tid) -> bool {
    SCHED.lock().as_ref().is_some_and(|s| tid != 0 && s.idle.contains(&tid))
}

pub fn current_tid() -> Tid {
    SCHED.lock().as_ref().map_or(0, |s| s.cur())
}

/// Process id of the running thread (0 for kernel threads).
pub fn current_pid() -> u64 {
    // 0 (kernel) before the scheduler exists, e.g. during boot self-tests.
    SCHED.lock().as_ref().map_or(0, |s| s.threads.get(&s.cur()).map_or(0, |t| t.pid))
}

/// Mark the running thread Blocked. Call while holding the lock of the object
/// it waits on (so interrupts are already off), after registering as a waiter;
/// then release the lock and call [`block`].
pub fn prepare_block() {
    with(|s| {
        let cur = s.cur();
        let t = s.threads.get_mut(&cur).unwrap();
        if t.state == State::Running {
            t.state = State::Blocked;
        }
    });
}

/// Like [`prepare_block`], but also wake after `ms` milliseconds.
pub fn prepare_block_timeout(ms: u64) {
    let deadline = crate::apic::now_ms() + ms;
    with(|s| {
        let cur = s.cur();
        let t = s.threads.get_mut(&cur).unwrap();
        if t.state == State::Running {
            t.state = State::Sleeping;
            t.timed_wait = true;
            t.wake_at = deadline;
            s.sleepers.push(cur);
        }
    });
}

/// Undo `prepare_block*` when the condition turned out to be met already.
pub fn cancel_block() {
    with(|s| {
        let cur = s.cur();
        let t = s.threads.get_mut(&cur).unwrap();
        if matches!(t.state, State::Blocked | State::Sleeping | State::Ready) {
            t.state = State::Running;
        }
    });
}

/// Switch away if the running thread is still Blocked/Sleeping. If a waker
/// already made it Ready (between `prepare_block` and here), return.
pub fn block() {
    crate::sync::without_interrupts(|| {
        let blocked = with(|s| {
            matches!(s.threads.get(&s.cur()).map(|t| t.state), Some(State::Blocked) | Some(State::Sleeping))
        });
        if blocked {
            schedule();
        } else {
            with(|s| {
                let cur = s.cur();
                let t = s.threads.get_mut(&cur).unwrap();
                if t.state == State::Ready {
                    t.state = State::Running;
                }
            });
        }
    });
}

/// Event wakeup (IPC, child exit): ends a block or a timed wait, never a
/// plain sleep. Safe from any context.
pub fn wake(tid: Tid) {
    with(|s| {
        let ok = s.threads.get(&tid).is_some_and(|t| t.state == State::Blocked || (t.state == State::Sleeping && t.timed_wait));
        if ok {
            make_ready(s, tid);
        }
    });
}

/// Sleep the running thread for at least `ms` milliseconds (rounded up to
/// whole ticks). Returns early if the thread is being killed.
pub fn sleep_ms(ms: u64) {
    if !ENABLED.load(Ordering::Relaxed) {
        crate::apic::delay_ms(ms);
        return;
    }
    // Deadline on the millisecond clock, checked every tick: never wakes early.
    let deadline = crate::apic::now_ms() + ms.max(1);
    crate::sync::without_interrupts(|| {
        let sleep = with(|s| {
            let cur = s.cur();
            let t = s.threads.get_mut(&cur).unwrap();
            if t.kill {
                return false;
            }
            t.state = State::Sleeping;
            t.timed_wait = false;
            t.wake_at = deadline;
            s.sleepers.push(cur);
            true
        });
        if sleep {
            schedule();
        }
    });
}

/// End the running thread. Its stack is freed on a later switch.
pub fn exit_current() -> ! {
    x86_64::instructions::interrupts::disable();
    with(|s| {
        let cur = s.cur();
        let t = s.threads.get_mut(&cur).unwrap();
        t.state = State::Dead;
        // Its address space may already be gone; never switch back to it.
        t.cr3 = vmm::kernel_pml4();
    });
    schedule();
    unreachable!("dead thread rescheduled");
}

/// Ask a thread to terminate at its next safe point (return to user mode or
/// the end of a syscall). Wakes it if it is waiting.
pub fn request_kill(tid: Tid) {
    with(|s| {
        if let Some(t) = s.threads.get_mut(&tid) {
            t.kill = true;
        }
        make_ready(s, tid);
    });
}

/// Should the running thread terminate?
pub fn kill_pending() -> bool {
    with(|s| s.threads.get(&s.cur()).is_some_and(|t| t.kill))
}

/// The running thread switched address space (process exit).
pub fn set_current_cr3(cr3: u64) {
    with(|s| {
        let cur = s.cur();
        s.threads.get_mut(&cur).unwrap().cr3 = cr3;
    });
}

/// Per-thread snapshot for diagnostics.
pub struct ThreadInfo {
    pub tid: Tid,
    pub pid: u64,
    pub name: &'static str,
    pub state: State,
    pub ticks: u64,
}

pub fn threads() -> Vec<ThreadInfo> {
    with(|s| {
        s.threads
            .iter()
            .map(|(&tid, t)| ThreadInfo { tid, pid: t.pid, name: t.name, state: t.state, ticks: t.ticks })
            .collect()
    })
}

pub fn thread_state(tid: Tid) -> Option<(State, u64)> {
    with(|s| s.threads.get(&tid).map(|t| (t.state, t.ticks)))
}

/// (total ticks, idle ticks) since the scheduler started.
pub fn tick_totals() -> (u64, u64) {
    with(|s| (s.total_ticks, s.idle_ticks))
}

/// Ticks consumed by kernel threads other than idle.
pub fn kernel_ticks() -> u64 {
    with(|s| {
        let idle = s.idle;
        s.threads.iter().filter(|(t, th)| th.pid == 0 && !idle.contains(*t)).map(|(_, th)| th.ticks).sum()
    })
}

/// (ticks, idle ticks) of each online CPU.
pub fn cpu_ticks() -> Vec<(u64, u64)> {
    with(|s| s.cpu_ticks[..s.online.max(1)].to_vec())
}
