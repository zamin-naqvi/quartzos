//! CPU temperature watchdog: read-only.
//!
//! Reads the package's digital thermal sensor (IA32_PACKAGE_THERM_STATUS,
//! distance below TjMax from MSR_TEMPERATURE_TARGET) every two seconds.
//! It never writes a thermal, power or fan register: the CPU's own
//! throttling stays in charge. At TjMax - 3 for three readings in a row it
//! saves home/ and shuts the computer down. Off in virtual machines (they
//! have no sensor) and when CPUID says there is none.

use core::sync::atomic::{AtomicU32, Ordering};

use crate::{sched, serial_println};

static TEMP: AtomicU32 = AtomicU32::new(0);
static TJMAX: AtomicU32 = AtomicU32::new(0);

fn rdmsr(m: u32) -> u64 {
    unsafe { x86_64::registers::model_specific::Msr::new(m).read() }
}

/// (degrees C now, TjMax), if the sensor works.
pub fn reading() -> Option<(u32, u32)> {
    let t = TEMP.load(Ordering::Relaxed);
    (t != 0).then(|| (t, TJMAX.load(Ordering::Relaxed)))
}

pub fn supported() -> bool {
    if crate::hwguard::virtual_machine() {
        return false;
    }
    let f = unsafe { core::arch::x86_64::__cpuid(0) };
    // Intel only; CPUID.06H:EAX bit 0 = digital sensor, bit 6 = package sensor
    if f.ebx != 0x756e_6547 || f.eax < 6 {
        return false;
    }
    let t = unsafe { core::arch::x86_64::__cpuid(6) }.eax;
    t & 1 != 0 && t & (1 << 6) != 0
}

pub fn main() {
    let tj = ((rdmsr(0x1a2) >> 16) & 0xff) as u32;
    let tj = if (80..=115).contains(&tj) { tj } else { 100 };
    TJMAX.store(tj, Ordering::Relaxed);
    serial_println!("temp: watching the CPU package sensor (TjMax {tj} C)");
    let mut hot = 0;
    loop {
        let st = rdmsr(0x1b1);
        {
            let below = ((st >> 16) & 0x7f) as u32;
            let t = tj.saturating_sub(below);
            TEMP.store(t, Ordering::Relaxed);
            if t + 3 >= tj {
                hot += 1;
                serial_println!("temp: {t} C (limit {tj} C), reading {hot} of 3");
                if hot >= 3 {
                    serial_println!("temp: too hot; saving and shutting down");
                    crate::power::shutdown();
                }
            } else {
                hot = 0;
            }
        }
        sched::sleep_ms(2000);
    }
}
