//! Per-CPU identity: a small CPU index (0 = BSP) for each Local APIC ID.
//!
//! Each processor finds itself by reading its Local APIC ID and looking it
//! up here. Per-CPU state (scheduler current/idle threads, run queues, TSS,
//! syscall stack slots) is kept in arrays indexed by this number.

use core::sync::atomic::{AtomicU32, AtomicU8, AtomicUsize, Ordering};

use crate::apic;

/// Most CPUs the scheduler uses; extra processors stay parked.
pub const MAX_CPUS: usize = 16;

const NONE: u8 = 0xff;
#[allow(clippy::declare_interior_mutable_const)]
const UNSET: AtomicU8 = AtomicU8::new(NONE);
static APIC_TO_CPU: [AtomicU8; 256] = [UNSET; 256];
#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU32 = AtomicU32::new(0);
static CPU_TO_APIC: [AtomicU32; MAX_CPUS] = [ZERO; MAX_CPUS];
/// CPUs registered so far (the BSP is index 0).
static COUNT: AtomicUsize = AtomicUsize::new(1);

/// Record the BSP as CPU 0 (after the APIC is up).
pub fn init_bsp() {
    let id = apic::this_id();
    APIC_TO_CPU[(id & 0xff) as usize].store(0, Ordering::SeqCst);
    CPU_TO_APIC[0].store(id, Ordering::SeqCst);
}

/// Give the calling AP the next CPU index. `None` if there are already
/// [`MAX_CPUS`] (that AP then stays parked).
pub fn register_ap() -> Option<usize> {
    let id = apic::this_id();
    let n = COUNT.fetch_add(1, Ordering::SeqCst);
    if n >= MAX_CPUS {
        return None;
    }
    CPU_TO_APIC[n].store(id, Ordering::SeqCst);
    APIC_TO_CPU[(id & 0xff) as usize].store(n as u8, Ordering::SeqCst);
    Some(n)
}

/// Index of the CPU running this code (0 before the APIC is set up).
#[inline]
pub fn this_cpu() -> usize {
    match APIC_TO_CPU[(apic::this_id() & 0xff) as usize].load(Ordering::Relaxed) {
        NONE => 0,
        n => n as usize,
    }
}

/// Local APIC ID of CPU `cpu`.
pub fn apic_id(cpu: usize) -> u32 {
    CPU_TO_APIC[cpu.min(MAX_CPUS - 1)].load(Ordering::Relaxed)
}
