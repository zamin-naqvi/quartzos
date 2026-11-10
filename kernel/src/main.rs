//! QuartzOS kernel entry point.
//!
//! Boot flow so far:
//!   Phase 1 — handoff from our UEFI bootloader, serial logging, framebuffer.
//!   Phase 2 — GDT + TSS, IDT + CPU exception handlers (this file wires them up
//!             and runs a deliberate-crash self-test that is caught cleanly).

#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]

mod assets;
mod framebuffer;
mod gdt;
mod interrupts;
mod serial;
mod splash;
mod text;

use boot_protocol::{BootInfo, MemoryKind, BOOT_MAGIC, BOOT_PROTOCOL_REVISION};
use core::panic::PanicInfo;

use crate::framebuffer::Display;

/// Entry point our bootloader jumps to, with `&BootInfo` in `RDI`.
///
/// # Safety
/// Called once by the bootloader with a valid, mapped `boot_info`.
#[no_mangle]
pub extern "C" fn _start(boot_info: &'static BootInfo) -> ! {
    serial::init();
    serial_println!();
    serial_println!("=== QuartzOS booting ===");

    if boot_info.magic != BOOT_MAGIC {
        serial_println!(
            "FATAL: bad boot magic {:#018x} (expected {:#018x})",
            boot_info.magic,
            BOOT_MAGIC
        );
        halt();
    }
    if boot_info.revision != BOOT_PROTOCOL_REVISION {
        serial_println!(
            "WARN: boot protocol revision {} (kernel expects {})",
            boot_info.revision,
            BOOT_PROTOCOL_REVISION
        );
    }

    // Phase 2: processor tables.
    gdt::init();
    interrupts::init();
    serial_println!("GDT + TSS loaded; IDT installed");

    // Boot splash: logo, wordmark, loading bar.
    let fb = &boot_info.framebuffer;
    serial_println!(
        "framebuffer: {}x{} pitch={} @ {:#018x}",
        fb.width,
        fb.height,
        fb.pitch,
        fb.addr
    );
    if fb.addr != 0 && fb.width != 0 {
        let mut display = unsafe { Display::new(fb) };
        splash::show(&mut display);
        serial_println!("splash: shown");

        // Read back pixels we painted: confirms writes reach the framebuffer
        // memory (isolates write-correctness from display/capture timing).
        let base = fb.addr as *const u32;
        let per_line = (fb.pitch / 4) as usize;
        let center = (fb.height as usize / 2) * per_line + (fb.width as usize / 2);
        let (p0, pc) = unsafe { (base.read_volatile(), base.add(center).read_volatile()) };
        serial_println!("fb readback: [0,0]={:#010x} [center]={:#010x}", p0, pc);
    }

    // Deliberate-crash self-test: a breakpoint must be caught and execution
    // must continue past it. This proves the IDT path works end to end.
    serial_println!("self-test: triggering #BP breakpoint ...");
    x86_64::instructions::interrupts::int3();
    serial_println!("self-test: survived the breakpoint, exceptions work");

    report_memory(boot_info);

    serial_println!("=== phase 2 complete: halting ===");
    halt();
}

/// Summarize the memory map and tally usable RAM.
fn report_memory(boot_info: &BootInfo) {
    let regions = unsafe { boot_info.memory_map() };
    let mut usable_bytes: u64 = 0;
    let mut usable_regions = 0u64;
    for r in regions {
        if r.kind == MemoryKind::Usable {
            usable_bytes += r.len;
            usable_regions += 1;
        }
    }
    serial_println!(
        "memory map : {} regions, {} usable ({} MiB free)",
        regions.len(),
        usable_regions,
        usable_bytes / (1024 * 1024)
    );
}

/// Park the CPU forever.
fn halt() -> ! {
    loop {
        x86_64::instructions::hlt();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    let mut port = serial::SerialPort::new(0x3F8);
    use core::fmt::Write;
    let _ = writeln!(port, "\n*** KERNEL PANIC ***\n{info}");
    halt();
}
