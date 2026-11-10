//! Interrupt Descriptor Table and CPU exception handlers.
//!
//! Phase 2 scope: install handlers for the CPU exceptions so faults are caught
//! and reported cleanly instead of escalating to a triple fault and reboot.
//! Breakpoints (`#BP`) are recoverable (we log and return); the serious faults
//! print a diagnostic and halt. Hardware IRQs (timer/keyboard via the APIC) land
//! later in this phase.

use spin::Lazy;
use x86_64::instructions::port::Port;
use x86_64::structures::idt::{InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode};

use crate::serial_println;
use crate::{apic, gdt};

static IDT: Lazy<InterruptDescriptorTable> = Lazy::new(|| {
    let mut idt = InterruptDescriptorTable::new();
    idt.breakpoint.set_handler_fn(breakpoint_handler);
    idt.divide_error.set_handler_fn(divide_error_handler);
    idt.invalid_opcode.set_handler_fn(invalid_opcode_handler);
    idt.general_protection_fault
        .set_handler_fn(general_protection_handler);
    idt.page_fault.set_handler_fn(page_fault_handler);
    unsafe {
        idt.double_fault
            .set_handler_fn(double_fault_handler)
            .set_stack_index(gdt::DOUBLE_FAULT_IST_INDEX);
    }
    // Hardware IRQs routed through the APIC.
    idt[apic::TIMER_VECTOR].set_handler_fn(timer_handler);
    idt[apic::KEYBOARD_VECTOR].set_handler_fn(keyboard_handler);
    idt[apic::MOUSE_VECTOR].set_handler_fn(mouse_handler);
    idt[apic::SPURIOUS_VECTOR].set_handler_fn(spurious_handler);
    idt
});

/// Load the IDT.
pub fn init() {
    IDT.load();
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
        x86_64::instructions::hlt();
    }
}

extern "x86-interrupt" fn breakpoint_handler(frame: InterruptStackFrame) {
    // Recoverable: log and return to the instruction after INT3.
    serial_println!(
        "[#BP] breakpoint at {:#018x} - caught, continuing",
        frame.instruction_pointer.as_u64()
    );
}

extern "x86-interrupt" fn divide_error_handler(frame: InterruptStackFrame) {
    report("#DE divide error", &frame);
    halt();
}

extern "x86-interrupt" fn invalid_opcode_handler(frame: InterruptStackFrame) {
    report("#UD invalid opcode", &frame);
    halt();
}

extern "x86-interrupt" fn general_protection_handler(frame: InterruptStackFrame, code: u64) {
    report("#GP general protection fault", &frame);
    serial_println!("  error  : {:#x}", code);
    halt();
}

extern "x86-interrupt" fn page_fault_handler(frame: InterruptStackFrame, code: PageFaultErrorCode) {
    report("#PF page fault", &frame);
    serial_println!("  addr   : {:#018x}", x86_64::registers::control::Cr2::read_raw());
    serial_println!("  code   : {:?}", code);
    halt();
}

extern "x86-interrupt" fn double_fault_handler(frame: InterruptStackFrame, _code: u64) -> ! {
    report("#DF DOUBLE FAULT", &frame);
    halt();
}

extern "x86-interrupt" fn timer_handler(_frame: InterruptStackFrame) {
    apic::on_tick();
    apic::eoi();
    crate::sched::tick(); // may context-switch to another thread
}

extern "x86-interrupt" fn keyboard_handler(_frame: InterruptStackFrame) {
    let scancode: u8 = unsafe { Port::new(0x60).read() };
    crate::kbd::on_scancode(scancode);
    apic::eoi();
}

extern "x86-interrupt" fn mouse_handler(_frame: InterruptStackFrame) {
    let byte: u8 = unsafe { Port::new(0x60).read() };
    crate::mouse::on_byte(byte);
    apic::eoi();
}

extern "x86-interrupt" fn spurious_handler(_frame: InterruptStackFrame) {
    // Spurious interrupts need no EOI.
}
