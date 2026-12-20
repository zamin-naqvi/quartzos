//! Processes: an isolated address space, a handle table, and one thread.
//!
//! Lifecycle: `spawn` loads an ELF from the boot image into a fresh address
//! space, builds the initial stack (argc/argv), and starts its thread. The
//! process ends by calling `EXIT`, by a CPU exception in user mode, or by
//! `KILL` from an ancestor. On exit its handles are closed, its address space
//! is freed, and it becomes a zombie holding only its [`ExitStatus`] until the
//! parent collects it with `WAIT`. If the parent is gone (or is the kernel and
//! never waits), it is reaped immediately. Children of an exiting process are
//! re-parented to the kernel and reaped when they exit.
//!
//! Limits: one thread per process (threads API comes later), at most
//! [`MAX_PROCESSES`] live processes, [`quartz_abi::MAX_HANDLES`] handles each,
//! and `aspace::MAX_USER_PAGES` pages of memory each.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use quartz_abi::{exit_kind, layout, pstate, Error, ExitStatus, ProcInfo, SysInfo, MAX_HANDLES, VM_WRITE};

use crate::aspace::{self, AddressSpace};
use crate::ipc::{Endpoint, Object};
use crate::sched::{self, State, Tid};
use crate::sync::IrqMutex;
use crate::{bootfs, elf, serial_println, vmm};

pub const MAX_PROCESSES: usize = 64;

/// How a process ended.
#[derive(Clone, Copy, Debug)]
pub enum Exit {
    Code(i32),
    Fault { vector: u8, addr: u64 },
    Killed,
}

impl Exit {
    fn status(self) -> ExitStatus {
        match self {
            Exit::Code(c) => ExitStatus { kind: exit_kind::EXITED, code: c, fault_addr: 0 },
            Exit::Fault { vector, addr } => ExitStatus { kind: exit_kind::FAULT, code: vector as i32, fault_addr: addr },
            Exit::Killed => ExitStatus { kind: exit_kind::KILLED, code: 0, fault_addr: 0 },
        }
    }
}

pub struct HandleTable {
    slots: Vec<Option<Object>>,
}

impl HandleTable {
    fn new() -> Self {
        Self { slots: Vec::new() }
    }

    /// Handles are `index + 1`, so 0 always means "no handle".
    fn insert(&mut self, obj: Object) -> Result<u64, Error> {
        if let Some(i) = self.slots.iter().position(Option::is_none) {
            self.slots[i] = Some(obj);
            return Ok(i as u64 + 1);
        }
        if self.slots.len() >= MAX_HANDLES {
            return Err(Error::LimitReached);
        }
        self.slots.push(Some(obj));
        Ok(self.slots.len() as u64)
    }

    fn slot(&mut self, h: u64) -> Result<&mut Option<Object>, Error> {
        if h == 0 {
            return Err(Error::BadHandle);
        }
        match self.slots.get_mut(h as usize - 1) {
            Some(s @ Some(_)) => Ok(s),
            _ => Err(Error::BadHandle),
        }
    }

    fn get(&mut self, h: u64) -> Result<Object, Error> {
        Ok(self.slot(h)?.clone().unwrap())
    }

    fn take(&mut self, h: u64) -> Result<Object, Error> {
        Ok(self.slot(h)?.take().unwrap())
    }

}

struct Process {
    ppid: u64,
    name: String,
    /// Main thread (reported by PROC_LIST).
    tid: Tid,
    /// Every live thread, the main one included.
    threads: Vec<Tid>,
    /// Set by the first thread that ends the process; the teardown runs when
    /// the last thread has left.
    pending_exit: Option<ExitStatus>,
    /// CPU ticks of threads that already ended.
    dead_ticks: u64,
    aspace: Option<AddressSpace>,
    handles: HandleTable,
    exit: Option<ExitStatus>,
    /// Threads blocked in WAIT on this process.
    waiters: Vec<Tid>,
    /// Bump pointer for kernel-placed mappings.
    mmap_next: u64,
    /// Reap on exit instead of leaving a zombie (orphans re-parented to the
    /// kernel). Processes the kernel spawns itself keep their zombie until the
    /// kernel collects it with `kernel_child_exited`.
    auto_reap: bool,
}

struct Table {
    procs: BTreeMap<u64, Process>,
    next_pid: u64,
}

static TABLE: IrqMutex<Table> = IrqMutex::new(Table { procs: BTreeMap::new(), next_pid: 1 });

fn with_proc<R>(pid: u64, f: impl FnOnce(&mut Process) -> Result<R, Error>) -> Result<R, Error> {
    let mut t = TABLE.lock();
    let p = t.procs.get_mut(&pid).ok_or(Error::NoSuchProcess)?;
    if p.exit.is_some() {
        return Err(Error::NoSuchProcess);
    }
    f(p)
}

// ----------------------------------------------------------------- handles

pub fn insert_handle(pid: u64, obj: Object) -> Result<u64, Error> {
    with_proc(pid, |p| p.handles.insert(obj))
}

pub fn get_handle(pid: u64, h: u64) -> Result<Object, Error> {
    with_proc(pid, |p| p.handles.get(h))
}

pub fn take_handle(pid: u64, h: u64) -> Result<Object, Error> {
    with_proc(pid, |p| p.handles.take(h))
}

pub fn close_handle(pid: u64, h: u64) -> Result<(), Error> {
    // Drop the object outside the table lock (its Drop may wake threads or
    // take other locks).
    let obj = take_handle(pid, h)?;
    drop(obj);
    Ok(())
}

pub fn channel(pid: u64, h: u64) -> Result<Arc<Endpoint>, Error> {
    match get_handle(pid, h)? {
        Object::Channel(e) => Ok(e),
        _ => Err(Error::WrongHandleType),
    }
}

// ----------------------------------------------------------------- spawning

/// Build the initial user stack: argv strings, the argv pointer array, and a
/// 16-byte aligned stack pointer. Returns (rsp, argv_ptr).
fn build_stack(aspace: &mut AddressSpace, argv: &[&[u8]]) -> Result<(u64, u64), Error> {
    let top = layout::STACK_TOP;
    let bottom = top - layout::STACK_SIZE;
    let mut va = bottom;
    while va < top {
        aspace.map_new(va, true, false)?;
        va += 4096;
    }
    // Strings at the very top.
    let mut sp = top;
    let mut ptrs = Vec::with_capacity(argv.len() + 1);
    for arg in argv.iter().rev() {
        sp -= arg.len() as u64 + 1;
        let mut s = arg.to_vec();
        s.push(0);
        aspace.write_bytes(sp, &s)?;
        ptrs.push(sp);
    }
    ptrs.reverse();
    ptrs.push(0);
    sp &= !0xf;
    sp -= ptrs.len() as u64 * 8;
    sp &= !0xf;
    let argv_ptr = sp;
    let mut bytes = Vec::with_capacity(ptrs.len() * 8);
    for p in &ptrs {
        bytes.extend_from_slice(&p.to_le_bytes());
    }
    aspace.write_bytes(argv_ptr, &bytes)?;
    if top - sp > 64 * 1024 {
        return Err(Error::TooLarge);
    }
    Ok((sp, argv_ptr))
}

/// Marker every native QuartzOS program carries (libquartz and the C SDK
/// runtime); an ELF from `home/` without it is run as a Linux program.
pub const NATIVE_MARK: &[u8] = b"QuartzOS-native-ABI";

fn is_native(file: &[u8]) -> bool {
    file.windows(NATIVE_MARK.len()).any(|w| w == NATIVE_MARK)
}

/// Start `path` as a child of `parent` (0 = kernel): a program from the boot
/// image (`bin/` is native, `linux/` holds Linux programs) or an executable
/// in `home/` (native if it carries [`NATIVE_MARK`], else Linux).
/// `bootstrap` is moved into the child's handle table.
pub fn spawn(path: &str, args: &[&[u8]], bootstrap: Option<Object>, parent: u64) -> Result<u64, Error> {
    if let Some((full, file)) = bootfs::find_program(path) {
        if full.starts_with("linux/") {
            return crate::linux::spawn(full, file, args, bootstrap, parent);
        }
        return spawn_native(full, file, args, bootstrap, parent);
    }
    let p = path.trim_start_matches("./").trim_start_matches('/');
    let data = crate::memfs::read(p).ok_or(Error::NotFound)?;
    if data.len() < 64 || &data[..4] != b"\x7fELF" {
        return Err(Error::NotExecutable);
    }
    if is_native(&data) {
        let full: &'static str = alloc::boxed::Box::leak(String::from(p).into_boxed_str());
        spawn_native(full, &data, args, bootstrap, parent)
    } else {
        let data: &'static [u8] = alloc::boxed::Box::leak(data.into_boxed_slice());
        crate::linux::spawn(p, data, args, bootstrap, parent)
    }
}

fn live_limit() -> Result<(), Error> {
    let t = TABLE.lock();
    let live = t.procs.values().filter(|p| p.exit.is_none()).count();
    if live >= MAX_PROCESSES {
        return Err(Error::LimitReached);
    }
    Ok(())
}

/// Add a process with no threads yet (Linux programs; the caller starts its
/// threads with [`start_linux_thread`]).
pub fn register(parent: u64, name: &str, aspace: AddressSpace, handles: Vec<Option<Object>>) -> Result<u64, Error> {
    live_limit()?;
    let mut t = TABLE.lock();
    let pid = t.next_pid;
    t.next_pid += 1;
    t.procs.insert(
        pid,
        Process {
            ppid: parent,
            name: String::from(name.rsplit('/').next().unwrap_or(name)),
            tid: 0,
            threads: Vec::new(),
            pending_exit: None,
            dead_ticks: 0,
            aspace: Some(aspace),
            handles: HandleTable { slots: handles },
            exit: None,
            waiters: Vec::new(),
            mmap_next: layout::MMAP_BASE,
            auto_reap: false,
        },
    );
    Ok(pid)
}

/// Throw away a process that never got a thread.
pub fn unregister(pid: u64) {
    let p = TABLE.lock().procs.remove(&pid);
    drop(p);
}

/// Start a thread of Linux process `pid` with the given registers.
pub fn start_linux_thread(pid: u64, regs: [u64; 16], fs_base: u64) -> Result<u64, Error> {
    let cr3 = with_proc(pid, |p| {
        if p.pending_exit.is_some() {
            return Err(Error::NoSuchProcess);
        }
        if p.threads.len() >= quartz_abi::MAX_THREADS {
            return Err(Error::LimitReached);
        }
        Ok(p.aspace.as_ref().ok_or(Error::NoSuchProcess)?.pml4())
    })?;
    let tid = sched::spawn_linux(pid, cr3, regs, fs_base).ok_or(Error::NoMemory)?;
    let mut t = TABLE.lock();
    match t.procs.get_mut(&pid) {
        Some(p) if p.pending_exit.is_none() => {
            if p.tid == 0 {
                p.tid = tid;
            }
            p.threads.push(tid);
            Ok(tid)
        }
        _ => {
            drop(t);
            sched::request_kill(tid);
            Err(Error::NoSuchProcess)
        }
    }
}

/// Copy process `pid` (Linux `fork`): its memory, its handles, its name.
/// Returns the new pid; no thread runs in it yet. `set_tid` is an address in
/// the copy that receives the new pid (CLONE_CHILD_SETTID).
pub fn fork(pid: u64, set_tid: Option<u64>) -> Result<u64, Error> {
    live_limit()?;
    let (aspace, slots, name) = with_proc(pid, |p| {
        let a = p.aspace.as_ref().ok_or(Error::NoSuchProcess)?.duplicate()?;
        Ok((a, p.handles.slots.clone(), p.name.clone()))
    })?;
    let child = register(pid, &name, aspace, slots)?;
    if let Some(addr) = set_tid {
        let _ = with_aspace(child, |a, _| a.write_bytes(addr, &(child as u32).to_le_bytes()));
    }
    Ok(child)
}

/// Run `f` on the address space of `pid` (with its mmap bump pointer).
pub fn with_aspace<R>(pid: u64, f: impl FnOnce(&mut AddressSpace, &mut u64) -> Result<R, Error>) -> Result<R, Error> {
    with_proc(pid, |p| {
        let a = p.aspace.as_mut().ok_or(Error::NoSuchProcess)?;
        f(a, &mut p.mmap_next)
    })
}

/// Swap in a new address space for the calling process (Linux `execve`) and
/// switch to it. The old one is freed.
pub fn replace_aspace(new: AddressSpace, name: &str) -> Result<(), Error> {
    let pid = sched::current_pid();
    let pml4 = new.pml4();
    let old = with_proc(pid, |p| {
        p.name = String::from(name.rsplit('/').next().unwrap_or(name));
        p.mmap_next = layout::MMAP_BASE;
        Ok(p.aspace.replace(new))
    })?;
    crate::sync::without_interrupts(|| {
        unsafe { aspace::switch_to(pml4) };
        sched::set_current_cr3(pml4);
    });
    drop(old);
    Ok(())
}

/// First thread of `pid` (its Linux thread id is the pid).
pub fn main_tid(pid: u64) -> u64 {
    TABLE.lock().procs.get(&pid).map_or(0, |p| p.tid)
}

pub fn ppid(pid: u64) -> u64 {
    TABLE.lock().procs.get(&pid).map_or(0, |p| p.ppid)
}

/// Wait for any child of `caller` (Linux `wait4(-1)`): (pid, status).
pub fn wait_any(caller: u64, blocking: bool) -> Result<(u64, ExitStatus), Error> {
    let me = sched::current_tid();
    loop {
        {
            let mut t = TABLE.lock();
            let mut any = false;
            let mut done = None;
            for (&cpid, c) in t.procs.iter() {
                if c.ppid == caller {
                    any = true;
                    if c.exit.is_some() {
                        done = Some(cpid);
                        break;
                    }
                }
            }
            if let Some(cpid) = done {
                for c in t.procs.values_mut() {
                    c.waiters.retain(|&w| w != me);
                }
                let st = t.procs.remove(&cpid).and_then(|p| p.exit).unwrap();
                return Ok((cpid, st));
            }
            if !any {
                return Err(Error::NoSuchProcess);
            }
            if !blocking {
                return Err(Error::WouldBlock);
            }
            if sched::kill_pending() {
                return Err(Error::Interrupted);
            }
            for c in t.procs.values_mut() {
                if c.ppid == caller && !c.waiters.contains(&me) {
                    c.waiters.push(me);
                }
            }
            sched::prepare_block();
        }
        sched::block();
    }
}

fn spawn_native(full: &'static str, file: &[u8], args: &[&[u8]], bootstrap: Option<Object>, parent: u64) -> Result<u64, Error> {
    let img = elf::parse(file)?;

    {
        let t = TABLE.lock();
        let live = t.procs.values().filter(|p| p.exit.is_none()).count();
        if live >= MAX_PROCESSES {
            return Err(Error::LimitReached);
        }
    }

    let mut aspace = AddressSpace::new()?;
    elf::load(file, &img, &mut aspace)?;

    // argv[0] is the resolved path.
    let mut argv: Vec<&[u8]> = Vec::with_capacity(args.len() + 1);
    argv.push(full.as_bytes());
    argv.extend_from_slice(args);
    let (rsp, argv_ptr) = build_stack(&mut aspace, &argv)?;

    let mut handles = HandleTable::new();
    let boot_h = match bootstrap {
        Some(obj) => handles.insert(obj)?,
        None => 0,
    };

    let name = String::from(full.rsplit('/').next().unwrap_or(full));
    let cr3 = aspace.pml4();
    let pid = {
        let mut t = TABLE.lock();
        let pid = t.next_pid;
        t.next_pid += 1;
        t.procs.insert(
            pid,
            Process {
                ppid: parent,
                name,
                tid: 0,
                threads: Vec::new(),
                pending_exit: None,
                dead_ticks: 0,
                aspace: Some(aspace),
                handles,
                exit: None,
                waiters: Vec::new(),
                mmap_next: layout::MMAP_BASE,
                auto_reap: false,
            },
        );
        pid
    };

    match sched::spawn_user(pid, cr3, img.entry, rsp, [argv.len() as u64, argv_ptr, boot_h]) {
        Some(tid) => {
            if let Some(p) = TABLE.lock().procs.get_mut(&pid) {
                p.tid = tid;
                p.threads.push(tid);
            }
            serial_println!("proc: spawned pid {} '{}' (parent {}, entry {:#x})", pid, full, parent, img.entry);
            Ok(pid)
        }
        None => {
            let p = TABLE.lock().procs.remove(&pid);
            drop(p);
            Err(Error::NoMemory)
        }
    }
}

// -------------------------------------------------------------- termination

fn log_exit(pid: u64, how: Exit) {
    match how {
        Exit::Code(c) => serial_println!("proc: pid {} exited with code {}", pid, c),
        Exit::Fault { vector, addr } => {
            serial_println!("proc: pid {} killed by exception {} at {:#x}", pid, vector, addr)
        }
        Exit::Killed => serial_println!("proc: pid {} killed", pid),
    }
}

/// End the calling thread only (THREAD_EXIT). The last thread ending ends the
/// process with `code`.
pub fn thread_exit(code: i32) -> ! {
    let pid = sched::current_pid();
    let me = sched::current_tid();
    // Interrupts stay off from here until the thread is gone: once it has left
    // `threads`, the last thread may free the address space, so this one must
    // not be preempted while still running on that CR3.
    let irq = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();
    let last = {
        let mut t = TABLE.lock();
        let p = t.procs.get_mut(&pid).expect("current process missing");
        if p.threads.len() > 1 && p.pending_exit.is_none() {
            p.threads.retain(|&x| x != me);
            p.dead_ticks += sched::thread_state(me).map_or(0, |s| s.1);
            false
        } else {
            true
        }
    };
    if last {
        if irq {
            x86_64::instructions::interrupts::enable();
        }
        exit_current(Exit::Code(code));
    }
    unsafe { aspace::switch_to(vmm::kernel_pml4()) };
    sched::set_current_cr3(vmm::kernel_pml4());
    sched::exit_current();
}

/// Start another thread in process `pid`.
pub fn thread_create(pid: u64, entry: u64, stack: u64, arg: u64) -> Result<u64, Error> {
    let ok_addr = |a: u64| a >= layout::IMAGE_MIN && a < layout::USER_TOP;
    if !ok_addr(entry) || !ok_addr(stack) || stack & 0xf != 0 {
        return Err(Error::InvalidArgument);
    }
    let cr3 = with_proc(pid, |p| {
        if p.pending_exit.is_some() {
            return Err(Error::NoSuchProcess);
        }
        if p.threads.len() >= quartz_abi::MAX_THREADS {
            return Err(Error::LimitReached);
        }
        Ok(p.aspace.as_ref().ok_or(Error::NoSuchProcess)?.pml4())
    })?;
    let tid = sched::spawn_user(pid, cr3, entry, stack, [arg, 0, 0]).ok_or(Error::NoMemory)?;
    let mut t = TABLE.lock();
    match t.procs.get_mut(&pid) {
        Some(p) if p.pending_exit.is_none() => {
            p.threads.push(tid);
            Ok(tid)
        }
        _ => {
            drop(t);
            sched::request_kill(tid); // raced with process exit: let it die at once
            Err(Error::NoSuchProcess)
        }
    }
}

/// Terminate the running process. Never returns.
///
/// With several threads, the first caller records the reason and asks every
/// other thread to stop; each one leaves at its next safe point and calls this
/// again. Only the last one tears the process down, so the address space is
/// never freed while another thread of the process might still use it.
pub fn exit_current(how: Exit) -> ! {
    let pid = sched::current_pid();
    if pid == 0 {
        panic!("kernel thread called process exit");
    }
    let me = sched::current_tid();
    // See `thread_exit`: no preemption between leaving `threads` and dying.
    let irq = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();
    let (last, others) = {
        let mut t = TABLE.lock();
        let p = t.procs.get_mut(&pid).expect("current process missing");
        let first = p.pending_exit.is_none();
        if first {
            p.pending_exit = Some(how.status());
        }
        p.threads.retain(|&x| x != me);
        p.dead_ticks += sched::thread_state(me).map_or(0, |s| s.1);
        let others = if first { p.threads.clone() } else { Vec::new() };
        if first {
            log_exit(pid, how);
        }
        (p.threads.is_empty(), others)
    };
    for tid in others {
        sched::request_kill(tid);
    }
    if !last {
        unsafe { aspace::switch_to(vmm::kernel_pml4()) };
        sched::set_current_cr3(vmm::kernel_pml4());
        sched::exit_current();
    }
    if irq {
        x86_64::instructions::interrupts::enable();
    }

    // Detach everything under the lock, then drop it outside: closing handles
    // can wake other threads, and freeing the address space takes the PMM lock.
    let (aspace, handles, waiters, orphaned_zombies) = {
        let mut t = TABLE.lock();
        let ppid;
        let auto_reap;
        let taken;
        {
            let p = t.procs.get_mut(&pid).expect("current process missing");
            ppid = p.ppid;
            auto_reap = p.auto_reap;
            p.exit = p.pending_exit;
            taken = (p.aspace.take(), core::mem::replace(&mut p.handles, HandleTable::new()), core::mem::take(&mut p.waiters));
        }
        // Re-parent children to the kernel; collect the ones already dead.
        let mut dead_children = Vec::new();
        for (cpid, c) in t.procs.iter_mut() {
            if c.ppid == pid {
                c.ppid = 0;
                c.auto_reap = true;
                if c.exit.is_some() {
                    dead_children.push(*cpid);
                }
            }
        }
        let mut orphaned = Vec::new();
        for c in dead_children {
            if let Some(p) = t.procs.remove(&c) {
                orphaned.push(p);
            }
        }
        // Nobody will wait for us: reap now.
        let collector = if ppid == 0 {
            !auto_reap // the kernel collects its own children
        } else {
            t.procs.get(&ppid).is_some_and(|p| p.exit.is_none())
        };
        if !collector {
            if let Some(p) = t.procs.remove(&pid) {
                orphaned.push(p);
            }
        }
        (taken.0, taken.1, taken.2, orphaned)
    };

    crate::futex::forget_process(pid);
    if matches!(how, Exit::Fault { .. }) {
        crate::linux::dump_trace(pid);
    }
    crate::linux::forget(pid);

    // Leave the process's address space before freeing it.
    unsafe { aspace::switch_to(vmm::kernel_pml4()) };
    sched::set_current_cr3(vmm::kernel_pml4());
    drop(aspace);
    drop(handles);
    drop(orphaned_zombies);
    for w in waiters {
        sched::wake(w);
    }
    sched::exit_current();
}

/// Is `ancestor` an ancestor of `pid` (or the kernel, which is everyone's)?
fn is_ancestor(t: &Table, ancestor: u64, mut pid: u64) -> bool {
    if ancestor == 0 {
        return true;
    }
    for _ in 0..MAX_PROCESSES + 1 {
        let Some(p) = t.procs.get(&pid) else { return false };
        if p.ppid == ancestor {
            return true;
        }
        if p.ppid == 0 {
            return false;
        }
        pid = p.ppid;
    }
    false
}

/// Terminate a descendant of `caller`.
pub fn kill(caller: u64, pid: u64) -> Result<(), Error> {
    let tids = {
        let t = TABLE.lock();
        let p = t.procs.get(&pid).ok_or(Error::NoSuchProcess)?;
        if p.exit.is_some() {
            return Err(Error::NoSuchProcess);
        }
        if pid == caller || !is_ancestor(&t, caller, pid) {
            return Err(Error::PermissionDenied);
        }
        p.threads.clone()
    };
    for tid in tids {
        sched::request_kill(tid);
    }
    Ok(())
}

/// Wait for child `pid` of `caller` and reap it.
pub fn wait(caller: u64, pid: u64, blocking: bool) -> Result<ExitStatus, Error> {
    loop {
        {
            let mut t = TABLE.lock();
            let p = t.procs.get_mut(&pid).ok_or(Error::NoSuchProcess)?;
            if p.ppid != caller {
                return Err(Error::PermissionDenied);
            }
            if let Some(st) = p.exit {
                t.procs.remove(&pid);
                return Ok(st);
            }
            if !blocking {
                return Err(Error::WouldBlock);
            }
            if sched::kill_pending() {
                return Err(Error::Interrupted);
            }
            let me = sched::current_tid();
            if !p.waiters.contains(&me) {
                p.waiters.push(me);
            }
            sched::prepare_block();
        }
        sched::block();
    }
}

/// Is a process the kernel started still running?
pub fn kernel_child_running(pid: u64) -> bool {
    TABLE.lock().procs.get(&pid).is_some_and(|p| p.exit.is_none())
}

/// Exit status of a finished child of the kernel, reaping it (used by the
/// desktop for the shell and the programs it launches).
pub fn kernel_child_exited(pid: u64) -> Option<ExitStatus> {
    let mut t = TABLE.lock();
    let st = t.procs.get(&pid)?.exit?;
    t.procs.remove(&pid);
    Some(st)
}

// ------------------------------------------------------------------ memory

fn find_free(p: &Process, size: u64) -> Result<u64, Error> {
    let a = p.aspace.as_ref().ok_or(Error::NoSuchProcess)?;
    let mut va = p.mmap_next;
    // Bounded linear search; the bump pointer usually lands on free space.
    for _ in 0..4096 {
        if va + size > layout::MMAP_MAX {
            va = layout::MMAP_BASE;
        }
        if a.range_free(va, size) {
            return Ok(va);
        }
        va += size + 4096;
    }
    Err(Error::NoMemory)
}

pub fn vm_map(pid: u64, hint: u64, size: u64, flags: u64) -> Result<u64, Error> {
    if size == 0 || size > 256 * 1024 * 1024 {
        return Err(Error::InvalidArgument);
    }
    let size = size.div_ceil(4096) * 4096;
    with_proc(pid, |p| {
        let va = if hint != 0 {
            let ok = hint & 0xfff == 0
                && hint >= layout::HEAP_BASE
                && hint.checked_add(size).is_some_and(|e| e <= layout::MMAP_MAX);
            if !ok {
                return Err(Error::InvalidArgument);
            }
            if !p.aspace.as_ref().unwrap().range_free(hint, size) {
                return Err(Error::AlreadyExists);
            }
            hint
        } else {
            find_free(p, size)?
        };
        let a = p.aspace.as_mut().unwrap();
        let mut off = 0;
        while off < size {
            if let Err(e) = a.map_new(va + off, flags & VM_WRITE != 0, false) {
                let mut u = 0;
                while u < off {
                    a.unmap(va + u);
                    u += 4096;
                }
                return Err(e);
            }
            off += 4096;
        }
        if hint == 0 {
            p.mmap_next = va + size + 4096; // leave a guard gap
        }
        Ok(va)
    })
}

pub fn vm_unmap(pid: u64, va: u64, size: u64) -> Result<usize, Error> {
    if va < layout::HEAP_BASE {
        return Err(Error::InvalidArgument); // the image and stack stay put
    }
    with_proc(pid, |p| p.aspace.as_mut().unwrap().unmap_range(va, size))
}

pub fn shm_map(pid: u64, h: u64) -> Result<(u64, u64), Error> {
    let shm = match get_handle(pid, h)? {
        Object::Shm(s) => s,
        _ => return Err(Error::WrongHandleType),
    };
    let size = shm.size();
    with_proc(pid, |p| {
        let va = find_free(p, size)?;
        p.aspace.as_mut().unwrap().map_shm(va, shm)?;
        p.mmap_next = va + size + 4096;
        Ok((va, size))
    })
}

// ---------------------------------------------------------- introspection

pub fn list() -> Vec<ProcInfo> {
    let snapshot: Vec<(u64, u64, String, Tid, Vec<Tid>, u64, usize, bool)> = {
        let t = TABLE.lock();
        t.procs
            .iter()
            .map(|(&pid, p)| {
                (
                    pid,
                    p.ppid,
                    p.name.clone(),
                    p.tid,
                    p.threads.clone(),
                    p.dead_ticks,
                    p.aspace.as_ref().map_or(0, |a| a.pages()),
                    p.exit.is_some(),
                )
            })
            .collect()
    };
    snapshot
        .into_iter()
        .map(|(pid, ppid, name, tid, threads, dead_ticks, pages, exited)| {
            // The main thread may have left while others still run.
            let lead = if threads.contains(&tid) { tid } else { threads.first().copied().unwrap_or(tid) };
            let st = sched::thread_state(lead).map_or(State::Dead, |s| s.0);
            let ticks = dead_ticks + threads.iter().filter_map(|&t| sched::thread_state(t)).map(|s| s.1).sum::<u64>();
            let state = if exited {
                pstate::EXITED
            } else {
                match st {
                    State::Running => pstate::RUNNING,
                    State::Ready => pstate::READY,
                    State::Blocked => pstate::BLOCKED,
                    State::Sleeping => pstate::SLEEPING,
                    State::Dead => pstate::EXITED,
                }
            };
            let mut info = ProcInfo::zeroed();
            info.pid = pid;
            info.ppid = ppid;
            info.state = state;
            info.threads = threads.len() as u32;
            info.cpu_ticks = ticks;
            info.mem_pages = pages as u64;
            let n = name.len().min(31);
            info.name[..n].copy_from_slice(&name.as_bytes()[..n]);
            info
        })
        .collect()
}

static CORES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);

pub fn set_cores(n: usize) {
    CORES.store(n as u32, core::sync::atomic::Ordering::Relaxed);
}

static DISPLAY: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Record the screen size for `SYS_INFO` (the desktop calls this).
pub fn set_display(w: u32, h: u32) {
    DISPLAY.store((w.min(0xffff) << 16) | h.min(0xffff), core::sync::atomic::Ordering::Relaxed);
}

pub fn sys_info() -> SysInfo {
    let (free, _used, total) = crate::pmm::stats();
    let (heap_used, heap_free) = crate::heap::stats();
    let f = crate::cpu::detect();
    let live = TABLE.lock().procs.values().filter(|p| p.exit.is_none()).count();
    SysInfo {
        abi_version: quartz_abi::ABI_VERSION,
        cores: CORES.load(core::sync::atomic::Ordering::Relaxed),
        tick_hz: sched::TICK_HZ,
        process_count: live as u32,
        uptime_ms: crate::apic::now_ms(),
        mem_total: total as u64 * 4096,
        mem_free: free as u64 * 4096,
        kernel_heap_used: heap_used as u64,
        kernel_heap_total: (heap_used + heap_free) as u64,
        cpu_vendor: f.vendor,
        display: DISPLAY.load(core::sync::atomic::Ordering::Relaxed),
        cpu_features: f.abi_bits(),
    }
}

/// Boot-time self-test: create and destroy an address space with mappings and
/// confirm every frame comes back.
pub fn self_test() -> Result<(), &'static str> {
    let free0 = crate::pmm::stats().0;
    {
        let mut a = AddressSpace::new().map_err(|_| "aspace new")?;
        for i in 0..64u64 {
            a.map_new(layout::IMAGE_BASE + i * 4096, i % 2 == 0, i % 2 == 1).map_err(|_| "map")?;
        }
        if a.map_new(layout::IMAGE_BASE, true, false).is_ok() {
            return Err("double map accepted");
        }
        if a.map_new(layout::IMAGE_BASE + 0x100_0000, true, true).is_ok() {
            return Err("W+X page accepted");
        }
        if a.map_new(0xffff_ffff_8000_0000, true, false).is_ok() {
            return Err("kernel-half user mapping accepted");
        }
        a.write_bytes(layout::IMAGE_BASE + 4090, b"hello across pages").map_err(|_| "write_bytes")?;
        if !a.unmap(layout::IMAGE_BASE) || a.is_mapped(layout::IMAGE_BASE) {
            return Err("unmap");
        }
        let shm = crate::ipc::Shm::create(8192).map_err(|_| "shm")?;
        a.map_shm(layout::MMAP_BASE, shm).map_err(|_| "map_shm")?;
    }
    if crate::pmm::stats().0 != free0 {
        return Err("address space leaked frames");
    }
    Ok(())
}
