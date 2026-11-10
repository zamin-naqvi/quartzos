//! Kernel entry point.
//!
//! Phase 1 scope: receive the boot handoff, bring up serial logging, report what
//! the bootloader gave us, paint the framebuffer, then idle. Everything else
//! (GDT/IDT, memory managers, scheduler, ...) builds on top of this in later
//! phases.

#![no_std]
#![no_main]

mod framebuffer;
mod serial;

use boot_protocol::{BootInfo, MemoryKind, BOOT_MAGIC, BOOT_PROTOCOL_REVISION};
use core::panic::PanicInfo;

use crate::framebuffer::Display;

/// The entry point our bootloader jumps to. Receives a pointer to [`BootInfo`]
/// in `RDI` (System V calling convention) on a fresh stack.
///
/// # Safety
/// Called exactly once by the bootloader with a valid, mapped `boot_info`.
#[no_mangle]
pub extern "C" fn _start(boot_info: &'static BootInfo) -> ! {
    serial::init();
    serial_println!();
    serial_println!("=== kernel alive ===");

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
            "WAR: boot protocol revision {} (kernel expects {})",
            boot_info.revision,
            BOOT_PROTOCOL_REVISION
        );
    }

    serial_println!("boot magic     : OK ({:#018x})", boot_info.magic);
    serial_println!("hhdm offset    : {:#018x}", boot_info.hhdm_offset);
    serial_println!(
        "kernel phys    : {:#018x}  virt {:#018x}",
        boot_info.kernel_phys_base,
        boot_info.kernel_virt_base
    );
    serial_println!("rsdp           : {:#018x}", boot_info.rsdp_addr);

    let fb = &boot_info.framebuffer;
    serial_println!(
        "framebuffer    : {}x{} pitch={} bpp={} @ {:#018x}",
        fb.width,
        fb.height,
        fb.pitch,
        fb.bpp,
        fb.addr
    );

    report_memory(boot_info);

    // Paint something so a successful boot is visible on the display too.
    if fb.addr != 0 && fb.width != 0 {
        let mut display = unsafe { Display::new(fb) };
        display.clear(0x10, 0x14, 0x20); // dark slate background
        let bar_h = display.height() / 10;
        display.fill_rect(0, 0, display.width(), bar_h, 0x3a, 0x7b, 0xff); // top accent bar
        // a little centered square in an accent color
        let s = (display.height() / 6).max(1);
        let cx = display.width() / 2 - s / 2;
        let cy = display.height() / 2 - s / 2;
        display.fill_rect(cx, cy, s, s, 0xff, 0x9f, 0x1c);
        serial_println!("framebuffer    : painted test pattern");
    }

    serial_println!("=== phase 1 complete: halting ===");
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
        "memory map     : {} regions, {} usable ({} MiB free)",
        regions.len(),
        usable_regions,
        usable_bytes / (1024 * 1024)
    );
}

/// Disable interrupts and park the CPU forever.
fn halt() -> ! {
    loop {
        x86_64::instructions::hlt();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // Best-effort: the serial lock may be held, so print through a fresh port.
    let mut port = serial::SerialPort::new(0x3F8);
    use core::fmt::Write;
    let _ = writeln!(port, "\n*** KERNEL PANIC ***\n{info}");
    halt();
}
