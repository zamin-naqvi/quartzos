//! Local APIC + I/O APIC, a PIT-calibrated TSC clock, and a periodic timer.
//!
//! We use the xAPIC MMIO interface (always present under QEMU), mapped uncached
//! through the VMM. The Local APIC timer is calibrated against the legacy PIT
//! and driven periodically at sched::TICK_HZ (vector 0x20). The keyboard IRQ is routed
//! through the I/O APIC to vector 0x21. A monotonic millisecond clock is derived
//! from the TSC, also calibrated against the PIT, and used to pace animation.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use x86_64::instructions::port::Port;

use crate::acpi::Madt;
use crate::vmm;

// Interrupt vectors.
pub const TIMER_VECTOR: u8 = 0x20;
pub const KEYBOARD_VECTOR: u8 = 0x21;
pub const MOUSE_VECTOR: u8 = 0x2C;
pub const SPURIOUS_VECTOR: u8 = 0xFF;
/// Inter-processor interrupt: "a thread of yours became ready, reschedule".
pub const RESCHED_VECTOR: u8 = 0x40;

// LAPIC register offsets (bytes).
const LAPIC_ID: u32 = 0x020;
const LAPIC_EOI: u32 = 0x0B0;
const LAPIC_SVR: u32 = 0x0F0;
const LAPIC_ICR_LOW: u32 = 0x300;
const LAPIC_ICR_HIGH: u32 = 0x310;
const LAPIC_LVT_TIMER: u32 = 0x320;
const LAPIC_TIMER_INIT: u32 = 0x380;
const LAPIC_TIMER_CUR: u32 = 0x390;
const LAPIC_TIMER_DIV: u32 = 0x3E0;

const TIMER_PERIODIC: u32 = 1 << 17;
const TIMER_MASKED: u32 = 1 << 16;
const TIMER_DIV_16: u32 = 0x3;

static LAPIC_VIRT: AtomicU64 = AtomicU64::new(0);
static IOAPIC_VIRT: AtomicU64 = AtomicU64::new(0);
static IOAPIC_GSI_BASE: AtomicU32 = AtomicU32::new(0);
static TSC_PER_MS: AtomicU64 = AtomicU64::new(0);
static BOOT_TSC: AtomicU64 = AtomicU64::new(0);
static BSP_APIC_ID: AtomicU32 = AtomicU32::new(0);
static TICKS: AtomicU64 = AtomicU64::new(0);
/// Timer period in LAPIC counts (same on every CPU), set by [`init`].
static TIMER_PERIOD: AtomicU32 = AtomicU32::new(0);

/// Local APIC ID of the CPU running this code.
#[inline]
pub fn this_id() -> u32 {
    if LAPIC_VIRT.load(Ordering::Relaxed) == 0 {
        return 0;
    }
    read_id()
}

/// Start this CPU's periodic scheduler timer (APs; the BSP's starts in
/// [`init`]).
pub fn start_timer_this_cpu() {
    lapic_write(LAPIC_TIMER_DIV, TIMER_DIV_16);
    lapic_write(LAPIC_LVT_TIMER, TIMER_VECTOR as u32 | TIMER_PERIODIC);
    lapic_write(LAPIC_TIMER_INIT, TIMER_PERIOD.load(Ordering::Relaxed).max(1));
}

/// Ask another CPU to reschedule (fixed delivery of [`RESCHED_VECTOR`]).
/// Call with interrupts disabled.
pub fn send_resched(dest_apic_id: u32) {
    send_ipi(dest_apic_id, 0x0000_4000 | RESCHED_VECTOR as u32);
}

#[inline]
fn rdtsc() -> u64 {
    let (lo, hi): (u32, u32);
    unsafe {
        core::arch::asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack));
    }
    ((hi as u64) << 32) | lo as u64
}

/// The firmware left the Local APICs in x2APIC mode (common on laptops):
/// registers are MSRs (0x800 + offset / 16), not MMIO.
static X2APIC: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const IA32_APIC_BASE: u32 = 0x1B;

#[inline]
fn x2() -> bool {
    X2APIC.load(Ordering::Relaxed)
}

#[inline]
fn lapic_read(reg: u32) -> u32 {
    if x2() {
        return unsafe { x86_64::registers::model_specific::Msr::new(0x800 + reg / 16).read() } as u32;
    }
    let base = LAPIC_VIRT.load(Ordering::Relaxed);
    unsafe { ((base + reg as u64) as *const u32).read_volatile() }
}

#[inline]
fn lapic_write(reg: u32, val: u32) {
    if x2() {
        crate::hwguard::wrmsr(0x800 + reg / 16, val as u64);
        return;
    }
    let base = LAPIC_VIRT.load(Ordering::Relaxed);
    unsafe { ((base + reg as u64) as *mut u32).write_volatile(val) };
}

/// x2APIC IDs are the whole register; xAPIC IDs sit in bits 24..31.
#[inline]
fn read_id() -> u32 {
    let v = lapic_read(LAPIC_ID);
    if x2() {
        v
    } else {
        v >> 24
    }
}

fn ioapic_write(reg: u32, val: u32) {
    let base = IOAPIC_VIRT.load(Ordering::Relaxed);
    unsafe {
        (base as *mut u32).write_volatile(reg);
        ((base + 0x10) as *mut u32).write_volatile(val);
    }
}

/// Signal end-of-interrupt to the Local APIC.
#[inline]
pub fn eoi() {
    lapic_write(LAPIC_EOI, 0);
}

/// Monotonic milliseconds since [`init`].
pub fn now_ms() -> u64 {
    let per_ms = TSC_PER_MS.load(Ordering::Relaxed).max(1);
    (rdtsc() - BOOT_TSC.load(Ordering::Relaxed)) / per_ms
}

/// Calibrated TSC rate in kHz.
pub fn tsc_khz() -> u64 {
    TSC_PER_MS.load(Ordering::Relaxed)
}

/// Timer ticks since boot (sched::TICK_HZ per second).
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Called by the timer interrupt handler (counts the BSP's ticks only, so
/// the rate stays `TICK_HZ` however many CPUs run timers).
pub fn on_tick() {
    if crate::percpu::this_cpu() != 0 {
        return;
    }
    TICKS.fetch_add(1, Ordering::Relaxed);
}

/// Bring up the Local APIC + I/O APIC, calibrate the clock, start the timer,
/// and route the keyboard IRQ. Returns calibration info for logging.
pub fn init(madt: &Madt) -> (u64, u32) {
    let base_msr = unsafe { x86_64::registers::model_specific::Msr::new(IA32_APIC_BASE).read() };
    if base_msr & (1 << 10) != 0 {
        X2APIC.store(true, Ordering::Relaxed);
        crate::serial_println!("apic: firmware enabled x2APIC mode; using MSR access");
    }
    // Map the LAPIC and I/O APIC MMIO windows uncached.
    crate::hwguard::allow_mmio(madt.lapic_base, 0x1000);
    crate::hwguard::allow_mmio(madt.ioapic_base, 0x1000);
    let lapic_virt = vmm::map_mmio(madt.lapic_base, 0x1000);
    LAPIC_VIRT.store(lapic_virt, Ordering::Relaxed);
    if madt.ioapic_base != 0 {
        let io_virt = vmm::map_mmio(madt.ioapic_base, 0x1000);
        IOAPIC_VIRT.store(io_virt, Ordering::Relaxed);
        IOAPIC_GSI_BASE.store(madt.ioapic_gsi_base, Ordering::Relaxed);
    }

    // Mask the legacy PICs so they do not deliver spurious IRQs.
    mask_legacy_pic();

    BSP_APIC_ID.store(read_id(), Ordering::Relaxed);

    // Software-enable the LAPIC and set the spurious vector.
    lapic_write(LAPIC_SVR, 0x100 | SPURIOUS_VECTOR as u32);

    let (tsc_per_ms, lapic_per_ms) = calibrate();
    TSC_PER_MS.store(tsc_per_ms, Ordering::Relaxed);
    BOOT_TSC.store(rdtsc(), Ordering::Relaxed);

    // Start the periodic scheduler timer (sched::TICK_HZ).
    lapic_write(LAPIC_TIMER_DIV, TIMER_DIV_16);
    lapic_write(LAPIC_LVT_TIMER, TIMER_VECTOR as u32 | TIMER_PERIODIC);
    let period = (lapic_per_ms as u64 * 1000 / crate::sched::TICK_HZ as u64).max(1) as u32;
    TIMER_PERIOD.store(period, Ordering::Relaxed);
    lapic_write(LAPIC_TIMER_INIT, period);

    // Route the keyboard and mouse to the BSP.
    if IOAPIC_VIRT.load(Ordering::Relaxed) != 0 {
        let bsp = BSP_APIC_ID.load(Ordering::Relaxed);
        route_irq(madt.keyboard_gsi, KEYBOARD_VECTOR, bsp);
        route_irq(madt.mouse_gsi, MOUSE_VECTOR, bsp);
    }

    (tsc_per_ms, lapic_per_ms)
}

/// Calibrate the TSC and LAPIC timer. Returns `(tsc_per_ms,
/// lapic_ticks_per_ms)`.
///
/// First against a one-shot PIT interval (exact, works in VMs and most
/// PCs). Newer Intel laptops often clock-gate the PIT, so its output never
/// fires: that wait is bounded, and then the TSC rate comes from CPUID
/// (leaf 0x15 crystal ratio, else leaf 0x16 base MHz) and the LAPIC timer is
/// measured against the TSC.
fn calibrate() -> (u64, u32) {
    if let Some(r) = calibrate_pit() {
        return r;
    }
    crate::serial_println!("apic: the PIT does not tick here; using the CPU's reported TSC rate");
    let tsc_per_ms = cpuid_tsc_khz().unwrap_or_else(|| {
        crate::serial_println!("apic: CPUID has no TSC rate either; assuming 2 GHz");
        2_000_000
    });
    // Count the LAPIC timer over 30 ms of TSC time.
    lapic_write(LAPIC_TIMER_DIV, TIMER_DIV_16);
    lapic_write(LAPIC_LVT_TIMER, TIMER_MASKED);
    lapic_write(LAPIC_TIMER_INIT, 0xFFFF_FFFF);
    let t0 = rdtsc();
    while rdtsc() - t0 < tsc_per_ms * 30 {
        core::hint::spin_loop();
    }
    let cur = lapic_read(LAPIC_TIMER_CUR);
    lapic_write(LAPIC_TIMER_INIT, 0);
    let lapic_per_ms = ((0xFFFF_FFFFu32 - cur) as u64 / 30) as u32;
    (tsc_per_ms, lapic_per_ms.max(1))
}

/// TSC frequency in kHz from CPUID, if the CPU reports it.
fn cpuid_tsc_khz() -> Option<u64> {
    use core::arch::x86_64::__cpuid;
    let max = unsafe { __cpuid(0) }.eax;
    if max >= 0x15 {
        let l = unsafe { __cpuid(0x15) };
        let (den, num, mut crystal) = (l.eax as u64, l.ebx as u64, l.ecx as u64);
        if crystal == 0 && max >= 0x16 && num != 0 && den != 0 {
            // crystal = base frequency * den / num
            let base_mhz = (unsafe { __cpuid(0x16) }.eax & 0xffff) as u64;
            crystal = base_mhz * 1_000_000 * den / num;
        }
        if den != 0 && num != 0 && crystal != 0 {
            let khz = crystal * num / den / 1000;
            if khz > 100_000 {
                return Some(khz);
            }
        }
    }
    if max >= 0x16 {
        let mhz = (unsafe { __cpuid(0x16) }.eax & 0xffff) as u64;
        if mhz >= 100 {
            return Some(mhz * 1000);
        }
    }
    None
}

/// PIT channel 2 one-shot over 30 ms. `None` if it never finishes or gives
/// an impossible rate.
fn calibrate_pit() -> Option<(u64, u32)> {
    const MS: u64 = 30;
    let pit_count: u16 = (1_193_182u64 * MS / 1000) as u16;

    lapic_write(LAPIC_TIMER_DIV, TIMER_DIV_16);
    lapic_write(LAPIC_LVT_TIMER, TIMER_MASKED);

    let mut p61 = Port::<u8>::new(0x61);
    let mut cmd = Port::<u8>::new(0x43);
    let mut ch2 = Port::<u8>::new(0x42);

    unsafe {
        // Speaker off, gate low (counter loaded but not counting yet).
        let v = p61.read() & 0xFC;
        crate::hwguard::out8(0x61, v);
        crate::hwguard::out8(0x43, 0xB0); // channel 2, lo/hi, mode 0, binary
        crate::hwguard::out8(0x42, (pit_count & 0xFF) as u8);
        crate::hwguard::out8(0x42, (pit_count >> 8) as u8);

        // Arm the LAPIC countdown and snapshot the TSC, then open the gate.
        lapic_write(LAPIC_TIMER_INIT, 0xFFFF_FFFF);
        let tsc0 = rdtsc();
        let v = p61.read() & 0xFC;
        crate::hwguard::out8(0x61, v | 1); // gate high -> start counting

        // Wait for PIT OUT (bit 5). Each port read takes ~0.5-1 us, so this
        // bound is a few seconds at worst, far above the 30 ms needed.
        let mut spins = 0u32;
        while p61.read() & 0x20 == 0 {
            spins += 1;
            if spins > 4_000_000 {
                lapic_write(LAPIC_TIMER_INIT, 0);
                return None;
            }
        }

        let tsc1 = rdtsc();
        let lapic_cur = lapic_read(LAPIC_TIMER_CUR);
        lapic_write(LAPIC_TIMER_INIT, 0); // stop

        let tsc_per_ms = (tsc1 - tsc0) / MS;
        let lapic_per_ms = ((0xFFFF_FFFFu32 - lapic_cur) as u64 / MS) as u32;
        // under 100 MHz means the PIT ran far too fast (or not at all)
        if tsc_per_ms < 100_000 || lapic_per_ms == 0 {
            return None;
        }
        Some((tsc_per_ms, lapic_per_ms))
    }
}

/// Program an I/O APIC redirection entry: `gsi` -> `vector`, delivered to
/// `apic_id`, fixed delivery, active-high, edge-triggered, unmasked.
fn route_irq(gsi: u32, vector: u8, apic_id: u32) {
    let index = 0x10 + (gsi - IOAPIC_GSI_BASE.load(Ordering::Relaxed)) * 2;
    ioapic_write(index + 1, apic_id << 24);
    ioapic_write(index, vector as u32);
}

/// The bootstrap processor's Local APIC ID.
pub fn bsp_id() -> u32 {
    BSP_APIC_ID.load(Ordering::Relaxed)
}

/// Software-enable the Local APIC of the current CPU (used by APs).
pub fn enable_this_lapic() {
    if x2() {
        // same mode as the BSP (enable + x2APIC)
        unsafe {
            let mut m = x86_64::registers::model_specific::Msr::new(IA32_APIC_BASE);
            let v = m.read();
            if v & (1 << 10) == 0 {
                let _ = &mut m;
        crate::hwguard::wrmsr(IA32_APIC_BASE, v | (1 << 11) | (1 << 10));
            }
        }
    }
    lapic_write(LAPIC_SVR, 0x100 | SPURIOUS_VECTOR as u32);
}

/// Busy-wait `ms` milliseconds using the monotonic clock.
pub fn delay_ms(ms: u64) {
    let target = now_ms() + ms;
    while now_ms() < target {
        core::hint::spin_loop();
    }
}

fn send_ipi(dest_apic_id: u32, low: u32) {
    if x2() {
        // one 64-bit ICR MSR, destination in the high half; no busy bit
        crate::hwguard::wrmsr(0x830, (dest_apic_id as u64) << 32 | low as u64);
        return;
    }
    lapic_write(LAPIC_ICR_HIGH, dest_apic_id << 24);
    lapic_write(LAPIC_ICR_LOW, low);
    // Wait (bounded) for the delivery-status bit to clear.
    for _ in 0..1_000_000 {
        if lapic_read(LAPIC_ICR_LOW) & (1 << 12) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
}

/// Send an INIT IPI to a processor.
pub fn send_init(dest_apic_id: u32) {
    send_ipi(dest_apic_id, 0x0000_4500);
}

/// Send a STARTUP IPI pointing at the trampoline page `vector`.
pub fn send_sipi(dest_apic_id: u32, vector: u8) {
    send_ipi(dest_apic_id, 0x0000_4600 | vector as u32);
}

/// Remap and mask the legacy 8259 PICs.
fn mask_legacy_pic() {
    let mut a1 = Port::<u8>::new(0x21);
    let mut b1 = Port::<u8>::new(0xA1);
    unsafe {
        let _ = (&mut a1, &mut b1);
        crate::hwguard::out8(0x21, 0xFF);
        crate::hwguard::out8(0xA1, 0xFF);
    }
}
