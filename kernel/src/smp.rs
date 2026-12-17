//! Symmetric multiprocessing: bring the application processors online.
//!
//! The BSP copies the [`trampoline`](../trampoline.asm) to a fixed low page,
//! patches it with the kernel CR3, the AP entry address, and a per-AP stack,
//! then wakes each AP in turn with an INIT-SIPI-SIPI and waits (with a timeout)
//! for it to check in. Each AP loads the shared GDT/IDT, enables its Local APIC,
//! records itself, and waits for the scheduler to start; then it takes its
//! own GDT/TSS and SYSCALL entry, becomes an idle thread and runs user
//! processes from its own timer (see sched.rs). Bring-up is serial, so the
//! single trampoline stack slot is never contended. The BSP never blocks
//! indefinitely.

use core::sync::atomic::{AtomicU32, Ordering};

use x86_64::registers::control::Cr3;

use crate::acpi::Madt;
use crate::{apic, cpu, gdt, interrupts, percpu, pmm, sched, serial_println, syscall};

/// Physical page the trampoline is copied to (SIPI vector 0x08). Inside the
/// low 1 MiB the PMM keeps reserved.
const TRAMP_PHYS: u64 = 0x8000;
const OFF_CR3: u64 = 0x10;
const OFF_ENTRY: u64 = 0x18;
const OFF_STACK: u64 = 0x20;
const AP_STACK_PAGES: usize = 16; // 64 KiB per AP

static TRAMPOLINE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/trampoline.bin"));
static AP_UP: AtomicU32 = AtomicU32::new(0);

/// Bring up all application processors listed in the MADT. Returns the number
/// that checked in (excluding the BSP).
pub fn bring_up(madt: &Madt, hhdm: u64) -> usize {
    let bsp = apic::bsp_id();

    // Install and patch the trampoline.
    let tramp = (hhdm + TRAMP_PHYS) as *mut u8;
    unsafe {
        core::ptr::copy_nonoverlapping(TRAMPOLINE.as_ptr(), tramp, TRAMPOLINE.len());
        let cr3 = Cr3::read().0.start_address().as_u64();
        ((hhdm + TRAMP_PHYS + OFF_CR3) as *mut u64).write(cr3);
        ((hhdm + TRAMP_PHYS + OFF_ENTRY) as *mut u64).write(ap_main as *const () as u64);
    }
    let vector = (TRAMP_PHYS / 0x1000) as u8;

    let mut started = 0usize;
    for i in 0..madt.cpu_count {
        let id = madt.cpu_apic_ids[i];
        if id == bsp {
            continue;
        }

        // Fresh stack for this AP, published into the trampoline.
        let Some(stack_phys) = pmm::alloc_contiguous(AP_STACK_PAGES) else {
            serial_println!("smp : out of memory for AP {} stack", id);
            break;
        };
        let stack_top = hhdm + stack_phys + (AP_STACK_PAGES * 4096) as u64;
        unsafe { ((hhdm + TRAMP_PHYS + OFF_STACK) as *mut u64).write(stack_top) };

        let before = AP_UP.load(Ordering::SeqCst);
        apic::send_init(id);
        apic::delay_ms(10);
        apic::send_sipi(id, vector);
        apic::delay_ms(1);
        apic::send_sipi(id, vector);

        // Wait up to 100 ms for this AP to check in.
        let deadline = apic::now_ms() + 100;
        while AP_UP.load(Ordering::SeqCst) == before && apic::now_ms() < deadline {
            core::hint::spin_loop();
        }
        if AP_UP.load(Ordering::SeqCst) > before {
            started += 1;
        } else {
            serial_println!("smp : AP {} did not respond", id);
        }
    }
    started
}

/// Entry point for each application processor (called from the trampoline in
/// 64-bit mode, on the kernel's page tables).
extern "C" fn ap_main() -> ! {
    gdt::load_on_ap();
    interrupts::init();
    apic::enable_this_lapic();
    AP_UP.fetch_add(1, Ordering::SeqCst);

    // Wait (interrupts off, nothing to do yet) until the BSP has started
    // the scheduler, then join it: own GDT/TSS, FPU, SYSCALL entry, idle
    // thread, timer.
    while !sched::started() {
        core::hint::spin_loop();
    }
    let Some(cpu) = percpu::register_ap() else {
        // more CPUs than the scheduler uses: stay parked
        loop {
            x86_64::instructions::interrupts::disable();
            x86_64::instructions::hlt();
        }
    };
    gdt::init_ap(cpu);
    cpu::init_fpu();
    syscall::init_cpu(cpu);
    sched::init_ap(cpu);
    apic::start_timer_this_cpu();
    serial_println!("smp : cpu {} (apic {}) is scheduling", cpu, apic::this_id());
    x86_64::instructions::interrupts::enable();
    loop {
        x86_64::instructions::hlt();
    }
}
