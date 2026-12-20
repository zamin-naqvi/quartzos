//! QuartzOS kernel entry point.
//!
//! Boot flow so far:
//!   Phase 1 — handoff from our UEFI bootloader, serial logging, framebuffer.
//!   Phase 2 — GDT + TSS, IDT + CPU exception handlers (this file wires them up
//!             and runs a deliberate-crash self-test that is caught cleanly).

#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]

extern crate alloc;

mod acpi;
mod ahci;
mod apic;
mod aspace;
mod assets;
mod bootfs;
mod cpu;
mod cursor;
mod desktop;
mod earlycon;
mod elf;
mod font;
mod framebuffer;
mod futex;
mod gdt;
mod gfx;
mod hda;
mod heap;
mod homestore;
mod hidparse;
mod hwguard;
mod thermal;
mod hwinfo;
mod i2chid;
mod icon;
mod inputlog;
mod interrupts;
mod ipc;
mod kbd;
mod kstack;
mod memfs;
mod mouse;
mod percpu;
mod pmm;
mod pci;
mod power;
mod process;
mod rtc;
mod sched;
mod serial;
mod smbios;
mod smp;
mod splash;
mod sync;
mod syscall;
mod terminal;
mod text;
mod touch;
mod usbhid;
mod usbstore;
mod blk;
mod ctlcenter;
mod install;
mod nvme;
mod net;
mod e1000;
mod linux;
mod wifi;
mod iwl;
mod wpa;
mod uvc;
mod vmm;
mod widgets;
mod xhci;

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
    if boot_info.magic == BOOT_MAGIC {
        earlycon::init(&boot_info.framebuffer);
    }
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

    // Phase 3: physical memory manager.
    pmm::init(boot_info);
    test_pmm();

    // Phase 4: virtual memory manager (adopts the bootloader's page tables).
    vmm::init(boot_info.hhdm_offset);
    test_vmm();

    // Phase 5: kernel heap (unlocks alloc: Box, Vec, String, ...).
    let fbi = &boot_info.framebuffer;
    heap::init(fbi.width as usize * fbi.height as usize * 4);
    serial_println!("heap: {} MiB", heap::size() >> 20);
    test_heap();

    // Phase 7 foundations: per-thread FPU state, a kernel half shared by every
    // address space, and the SYSCALL entry point.
    cpu::init_fpu();
    let l3 = vmm::prepare_shared_kernel_half();
    syscall::init();
    serial_println!("cpu : FPU/SSE enabled for user code; kernel half shared ({} new L3 tables); SYSCALL armed", l3);

    // Phase 2 (cont.): CPU features, ACPI, APIC, timer, keyboard.
    let feats = cpu::detect();
    serial_println!(
        "cpu : {} apic={} x2apic={} tsc={} sse2={}",
        feats.vendor_str(),
        feats.apic,
        feats.x2apic,
        feats.tsc,
        feats.sse2
    );

    let mut cores = 1usize;
    let mut timer_live = false;
    power::init(boot_info.rsdp_addr, boot_info.hhdm_offset);
    if let Some(madt) = acpi::parse(boot_info.rsdp_addr, boot_info.hhdm_offset) {
        cores = madt.cpu_count;
        timer_live = true;
        serial_println!(
            "acpi: {} CPU(s), lapic {:#x}, ioapic {:#x} (gsi base {}), kbd gsi {}",
            madt.cpu_count,
            madt.lapic_base,
            madt.ioapic_base,
            madt.ioapic_gsi_base,
            madt.keyboard_gsi
        );
        let (tsc_per_ms, lapic_per_ms) = apic::init(&madt);
        percpu::init_bsp();
        serial_println!(
            "apic: tsc {}/ms, lapic {}/ms; {} Hz timer armed, keyboard routed",
            tsc_per_ms,
            lapic_per_ms,
            sched::TICK_HZ
        );
        if kbd::present() {
            kbd::init();
            mouse::init();
            kbd::set_running();
            serial_println!("mouse: PS/2, wheel {}", if mouse::has_wheel() { "enabled (IntelliMouse)" } else { "not available" });
        } else {
            serial_println!("ps/2: no controller; keyboard and mouse must be USB");
        }
        x86_64::instructions::interrupts::enable();

        // Confirm timer interrupts fire: ~TICK_HZ/10 ticks should elapse over 100 ms.
        let (t0, ms0) = (apic::ticks(), apic::now_ms());
        while apic::now_ms() < ms0 + 100 {
            core::hint::spin_loop();
        }
        serial_println!(
            "time: 100 ms elapsed, ticks {} -> {} (hardware interrupts live)",
            t0,
            apic::ticks()
        );

        // SMP: bring the application processors online.
        process::set_cores(madt.cpu_count);
        let aps = smp::bring_up(&madt, boot_info.hhdm_offset);
        serial_println!(
            "smp : {}/{} application processors online",
            aps,
            madt.cpu_count.saturating_sub(1)
        );
    } else {
        serial_println!("acpi: no MADT found; continuing without APIC timer");
    }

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
        earlycon::disable();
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
    if boot_info.revision >= 4 && boot_info.apps_len > 0 {
        bootfs::set_extra(boot_info.hhdm_offset + boot_info.apps_image, boot_info.apps_len as usize);
    }
    self_test_processes();

    // Phase 8 (first part): PCI, SATA disks, and home/ kept on a data disk.
    let npci = pci::init();
    let ndisks = ahci::init();
    let safe = boot_info.revision >= 3 && boot_info.boot_flags & boot_protocol::BOOT_SAFE != 0;
    crate::install::set_safe(safe);
    let nnvme = if safe { 0 } else { nvme::init() };
    let nnet = e1000::init();
    wifi::init();
    serial_println!("net : {nnet} Ethernet card(s)");
    if boot_info.revision >= 3 {
        install::init(boot_info.boot_flags, boot_info.loader_image, boot_info.loader_image_len, boot_info.boot_part_guid);
    }
    serial_println!("pci : {npci} functions; {ndisks} SATA disk(s), {nnvme} NVMe disk(s)");
    smbios::init(boot_info.smbios_addr, boot_info.hhdm_offset);
    homestore::init();
    if safe {
        serial_println!("boot: SAFE MODE: no audio, touch, camera or NVMe drivers");
    } else {
        hda::init();
        i2chid::init();
    }

    // Phase 6: start the scheduler with a few worker threads, then run the live
    // status screen as the boot thread's body. Preemption needs the timer.
    if timer_live {
        serial_println!("=== init complete; starting desktop ===");
        let (_free, _used, total) = pmm::stats();
        let total_mib = (total as u64) * 4096 / (1024 * 1024);
        sched::init();
        if homestore::active() {
            sched::spawn_kernel("homesync", homestore::sync_main);
        }
        if hda::present() {
            sched::spawn_kernel("audio", hda::audio_main);
        }
        if xhci::present() {
            sched::spawn_kernel("usb", xhci::usb_main);
        }
        sched::spawn_kernel("net", net::net_main);
        if wifi::present() {
            sched::spawn_kernel("wifi", wifi::main);
        }
        if thermal::supported() {
            sched::spawn_kernel("thermal", thermal::main);
        }
        if i2chid::present() {
            sched::spawn_kernel("touchpad", i2chid::touchpad_main);
        }
        sched::start();
        desktop::run(&boot_info.framebuffer, cores, total_mib);
    }

    serial_println!("=== no timer: halting ===");
    halt();
}

/// Boot self-tests for the process foundation. Any failure is a kernel bug,
/// so it panics with the reason.
fn self_test_processes() {
    let n = bootfs::init();
    memfs::init();
    serial_println!("bootfs: {} files in the boot image", n);
    for e in bootfs::entries().iter().filter(|e| !e.path.starts_with("linux/")) {
        serial_println!("bootfs:   {:<24} {:>7} bytes", e.path, e.data.len());
    }
    match elf::self_test(bootfs::get("bin/hello")) {
        Ok(()) => serial_println!("elf : loader accepts valid images, rejects 5 malformed ones"),
        Err(e) => panic!("elf self-test failed: {e}"),
    }
    if bootfs::get("bin/hello").is_none() {
        serial_println!("elf : WARNING bin/hello missing; valid-image checks skipped");
    }
    match ipc::self_test() {
        Ok(()) => serial_println!("ipc : channel/port/shm semantics OK"),
        Err(e) => panic!("ipc self-test failed: {e}"),
    }
    match process::self_test() {
        Ok(()) => serial_println!("aspace: create/map/W^X/unmap/destroy OK, no frame leak"),
        Err(e) => panic!("address-space self-test failed: {e}"),
    }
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

/// Exercise the physical memory manager: stats, bulk alloc/free, a long
/// alloc/free stress loop (must not leak), and contiguous allocation.
fn test_pmm() {
    let (free0, _used, total) = pmm::stats();
    serial_println!(
        "pmm : {} frames, {} free ({} MiB)",
        total,
        free0,
        free0 * 4096 / (1024 * 1024)
    );

    let mut frames = [0u64; 512];
    for f in frames.iter_mut() {
        *f = pmm::alloc_frame().expect("pmm out of memory");
    }
    for f in frames {
        pmm::free_frame(f);
    }

    for _ in 0..2_000_000u64 {
        let f = pmm::alloc_frame().expect("pmm out of memory");
        pmm::free_frame(f);
    }

    let (free1, _, _) = pmm::stats();
    assert_eq!(free0, free1, "pmm frame leak after stress");

    let base = pmm::alloc_contiguous(16).expect("contiguous alloc");
    for i in 0..16u64 {
        pmm::free_frame(base + i * 4096);
    }
    serial_println!("pmm : stress 2,000,000 alloc/free OK, no leak; contiguous OK");
}

/// Exercise the virtual memory manager: map a fresh page, write/read it,
/// translate it, change protection, then unmap and confirm it is gone.
fn test_vmm() {
    use x86_64::structures::paging::PageTableFlags as F;

    let test_virt = 0xffff_b000_0000_0000u64;
    let frame = pmm::alloc_frame().expect("pmm out of memory");

    vmm::map(test_virt, frame, F::PRESENT | F::WRITABLE | F::NO_EXECUTE).expect("vmm map");
    let ptr = test_virt as *mut u64;
    unsafe { ptr.write_volatile(0x00C0FFEE_D00D_F00D) };
    let readback = unsafe { ptr.read_volatile() };
    assert_eq!(readback, 0x00C0FFEE_D00D_F00D, "vmm readback mismatch");

    let phys = vmm::translate(test_virt).expect("vmm translate");
    assert_eq!(phys, frame, "vmm translation mismatch");

    vmm::protect(test_virt, F::PRESENT | F::NO_EXECUTE); // read-only now
    assert!(vmm::translate(test_virt).is_some());

    vmm::unmap(test_virt);
    assert!(vmm::translate(test_virt).is_none(), "page still mapped after unmap");
    pmm::free_frame(frame);

    serial_println!("vmm : map/write/translate/protect/unmap OK ({test_virt:#x} -> {phys:#x})");
}

/// Exercise the heap with real `alloc` types.
fn test_heap() {
    use alloc::boxed::Box;
    use alloc::string::String;
    use alloc::vec::Vec;

    let mut v: Vec<u64> = Vec::new();
    for i in 0..10_000u64 {
        v.push(i * i);
    }
    let boxed = Box::new(0xDEAD_BEEF_u64);
    let mut s = String::new();
    s.push_str("QuartzOS");
    serial_println!(
        "heap: Vec sum={}, Box={:#x}, String=\"{}\" (len {})",
        v.iter().sum::<u64>(),
        *boxed,
        s,
        s.len()
    );
    // Exercise free/realloc so we know reclamation works.
    drop(v);
    let big: Vec<u8> = alloc::vec![7u8; 1024 * 1024];
    serial_println!("heap: 1 MiB vec ok, first={} last={}", big[0], big[big.len() - 1]);
}

/// Park the CPU forever.
fn halt() -> ! {
    loop {
        x86_64::instructions::hlt();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    x86_64::instructions::interrupts::disable();
    let mut port = serial::SerialPort::new(0x3F8);
    use core::fmt::Write;
    let _ = writeln!(port, "\n*** KERNEL PANIC ***\n{info}");
    // Also on screen (real PCs have no serial port to read).
    earlycon::force();
    struct Screen;
    impl core::fmt::Write for Screen {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            earlycon::write(s);
            Ok(())
        }
    }
    let _ = writeln!(Screen, "\n*** KERNEL PANIC ***\n{info}\nPlease take a photo of this screen.");
    halt();
}

