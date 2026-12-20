//! Interrupt Descriptor Table, CPU exception handlers, and hardware IRQs.
//!
//! Exceptions are routed by where they happened:
//! * **User mode (ring 3):** the faulting process is terminated with an
//!   `ExitStatus` of kind FAULT (vector + address) and the CPU moves on to the
//!   next thread. The kernel and every other process keep running.
//! * **Kernel mode:** a kernel bug. Report the state on serial and halt.
//!
//! All IDT gates have DPL 0, so a user `int n` instruction raises #GP and the
//! process is terminated rather than reaching a handler directly.

use spin::Lazy;
use x86_64::instructions::port::Port;
use x86_64::structures::idt::{InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode};
use x86_64::PrivilegeLevel;

use crate::process::{self, Exit};
use crate::serial_println;
use crate::{apic, gdt, sched};

static IDT: Lazy<InterruptDescriptorTable> = Lazy::new(|| {
    let mut idt = InterruptDescriptorTable::new();
    idt.divide_error.set_handler_fn(divide_error);
    idt.debug.set_handler_fn(debug);
    idt.non_maskable_interrupt.set_handler_fn(nmi);
    idt.breakpoint.set_handler_fn(breakpoint);
    idt.overflow.set_handler_fn(overflow);
    idt.bound_range_exceeded.set_handler_fn(bound_range);
    idt.invalid_opcode.set_handler_fn(invalid_opcode);
    idt.device_not_available.set_handler_fn(device_not_available);
    idt.invalid_tss.set_handler_fn(invalid_tss);
    idt.segment_not_present.set_handler_fn(segment_not_present);
    idt.stack_segment_fault.set_handler_fn(stack_segment);
    idt.general_protection_fault.set_handler_fn(general_protection);
    idt.page_fault.set_handler_fn(page_fault);
    idt.x87_floating_point.set_handler_fn(x87_fp);
    idt.alignment_check.set_handler_fn(alignment_check);
    idt.machine_check.set_handler_fn(machine_check);
    idt.simd_floating_point.set_handler_fn(simd_fp);
    unsafe {
        idt.double_fault
            .set_handler_fn(double_fault)
            .set_stack_index(gdt::DOUBLE_FAULT_IST_INDEX);
    }
    // Hardware IRQs routed through the APIC.
    idt[apic::TIMER_VECTOR].set_handler_fn(timer_handler);
    idt[apic::KEYBOARD_VECTOR].set_handler_fn(keyboard_handler);
    idt[apic::MOUSE_VECTOR].set_handler_fn(mouse_handler);
    idt[apic::SPURIOUS_VECTOR].set_handler_fn(spurious_handler);
    idt[apic::RESCHED_VECTOR].set_handler_fn(resched_handler);
    idt
});

/// Load the IDT.
pub fn init() {
    IDT.load();
}

fn from_user(frame: &InterruptStackFrame) -> bool {
    frame.code_segment.rpl() == PrivilegeLevel::Ring3
}

fn report(kind: &str, frame: &InterruptStackFrame) {
    serial_println!("");
    serial_println!("*** CPU EXCEPTION: {} ***", kind);
    serial_println!("  rip    : {:#018x}", frame.instruction_pointer.as_u64());
    serial_println!("  cs     : {:#06x}", frame.code_segment.0);
    serial_println!("  rflags : {:#018x}", frame.cpu_flags.bits());
    serial_println!("  rsp    : {:#018x}", frame.stack_pointer.as_u64());
    serial_println!("  ss     : {:#06x}", frame.stack_segment.0);
}

fn halt() -> ! {
    loop {
        x86_64::instructions::interrupts::disable();
        x86_64::instructions::hlt();
    }
}

/// Common path for an exception: terminate the process if it came from user
/// mode, otherwise report and halt.
fn fault(kind: &str, vector: u8, frame: &InterruptStackFrame, addr: Option<u64>) {
    if from_user(frame) {
        let a = addr.unwrap_or(frame.instruction_pointer.as_u64());
        let sp = frame.stack_pointer.as_u64();
        let top = crate::syscall::copy_in(sp, 8, 8).ok().map(|v| u64::from_le_bytes(v[..8].try_into().unwrap()));
        serial_println!(
            "proc: pid {} {} at rip {:#x} (addr {:#x}, rsp {:#x}, [rsp] {:#x?})",
            sched::current_pid(),
            kind,
            frame.instruction_pointer.as_u64(),
            a,
            sp,
            top
        );
        crate::linux::dump_trace(sched::current_pid());
        process::exit_current(Exit::Fault { vector, addr: a });
    }
    report(kind, frame);
    if let Some(a) = addr {
        serial_println!("  addr   : {:#018x}", a);
    }
    halt();
}

extern "x86-interrupt" fn breakpoint(frame: InterruptStackFrame) {
    if from_user(&frame) {
        fault("#BP breakpoint", 3, &frame, None);
    }
    // Kernel: recoverable; log and return to the instruction after INT3.
    serial_println!("[#BP] breakpoint at {:#018x} - caught, continuing", frame.instruction_pointer.as_u64());
}

extern "x86-interrupt" fn divide_error(frame: InterruptStackFrame) {
    fault("#DE divide error", 0, &frame, None);
}
extern "x86-interrupt" fn debug(frame: InterruptStackFrame) {
    fault("#DB debug", 1, &frame, None);
}
extern "x86-interrupt" fn nmi(frame: InterruptStackFrame) {
    serial_println!("NMI at {:#x}", frame.instruction_pointer.as_u64());
}
extern "x86-interrupt" fn overflow(frame: InterruptStackFrame) {
    fault("#OF overflow", 4, &frame, None);
}
extern "x86-interrupt" fn bound_range(frame: InterruptStackFrame) {
    fault("#BR bound range", 5, &frame, None);
}
extern "x86-interrupt" fn invalid_opcode(frame: InterruptStackFrame) {
    fault("#UD invalid opcode", 6, &frame, None);
}
extern "x86-interrupt" fn device_not_available(frame: InterruptStackFrame) {
    fault("#NM device not available", 7, &frame, None);
}
extern "x86-interrupt" fn invalid_tss(frame: InterruptStackFrame, code: u64) {
    fault("#TS invalid TSS", 10, &frame, Some(code));
}
extern "x86-interrupt" fn segment_not_present(frame: InterruptStackFrame, code: u64) {
    fault("#NP segment not present", 11, &frame, Some(code));
}
extern "x86-interrupt" fn stack_segment(frame: InterruptStackFrame, code: u64) {
    fault("#SS stack segment", 12, &frame, Some(code));
}
extern "x86-interrupt" fn general_protection(frame: InterruptStackFrame, code: u64) {
    if !from_user(&frame) {
        serial_println!("  #GP error code: {:#x}", code);
    }
    fault("#GP general protection", 13, &frame, None);
}
extern "x86-interrupt" fn page_fault(frame: InterruptStackFrame, code: PageFaultErrorCode) {
    let addr = x86_64::registers::control::Cr2::read_raw();
    if from_user(&frame) && crate::linux::page_fault(addr, code.bits()) {
        return; // first touch of a Linux program's memory area
    }
    if !from_user(&frame) {
        serial_println!("  #PF code: {:?}", code);
    }
    fault("#PF page fault", 14, &frame, Some(addr));
}
extern "x86-interrupt" fn x87_fp(frame: InterruptStackFrame) {
    fault("#MF x87 floating point", 16, &frame, None);
}
extern "x86-interrupt" fn alignment_check(frame: InterruptStackFrame, _code: u64) {
    fault("#AC alignment check", 17, &frame, None);
}
extern "x86-interrupt" fn machine_check(frame: InterruptStackFrame) -> ! {
    report("#MC MACHINE CHECK", &frame);
    halt();
}
extern "x86-interrupt" fn simd_fp(frame: InterruptStackFrame) {
    fault("#XM SIMD floating point", 19, &frame, None);
}

extern "x86-interrupt" fn double_fault(frame: InterruptStackFrame, _code: u64) -> ! {
    report("#DF DOUBLE FAULT", &frame);
    halt();
}

/// Watchdog: the same kernel thread interrupted in kernel mode on every tick
/// for 2 s means it is spinning (a bug). Report where, once per episode.
static WD_TID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static WD_TICKS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn watchdog(frame: &InterruptStackFrame) {
    use core::sync::atomic::Ordering::Relaxed;
    // Kernel threads all live on the BSP; the counters are not per CPU.
    if crate::percpu::this_cpu() != 0 {
        return;
    }
    if from_user(frame) {
        WD_TICKS.store(0, Relaxed);
        return;
    }
    let tid = sched::current_tid();
    // tid 0: before the scheduler starts (long boot self-tests are expected).
    if tid == 0 || tid != WD_TID.swap(tid, Relaxed) || sched::is_idle(tid) {
        WD_TICKS.store(0, Relaxed);
        return;
    }
    let n = WD_TICKS.fetch_add(1, Relaxed) + 1;
    if n == sched::TICK_HZ as u64 * 2 || n % (sched::TICK_HZ as u64 * 10) == 0 {
        serial_println!("watchdog: thread {} busy in kernel for {} ticks at rip {:#x}", tid, n, frame.instruction_pointer.as_u64());
    }
}

extern "x86-interrupt" fn timer_handler(frame: InterruptStackFrame) {
    apic::on_tick();
    apic::eoi();
    watchdog(&frame);
    sched::tick(); // may context-switch to another thread
    // Back on this thread, about to return to user mode: a safe point to
    // honour a pending kill.
    if from_user(&frame) && sched::kill_pending() {
        process::exit_current(Exit::Killed);
    }
}

extern "x86-interrupt" fn resched_handler(frame: InterruptStackFrame) {
    apic::eoi();
    sched::resched_ipi(); // may context-switch
    if from_user(&frame) && sched::kill_pending() {
        process::exit_current(Exit::Killed);
    }
}

extern "x86-interrupt" fn keyboard_handler(_frame: InterruptStackFrame) {
    crate::kbd::drain_i8042();
    apic::eoi();
}

extern "x86-interrupt" fn mouse_handler(_frame: InterruptStackFrame) {
    crate::mouse::IRQS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    crate::kbd::drain_i8042_aux_first();
    apic::eoi();
}

extern "x86-interrupt" fn spurious_handler(_frame: InterruptStackFrame) {
    // Spurious interrupts need no EOI.
}
