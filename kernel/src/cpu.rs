//! CPU feature detection via CPUID.

use core::arch::x86_64::__cpuid;

/// A few features we care about.
#[derive(Clone, Copy)]
pub struct Features {
    pub vendor: [u8; 12],
    pub apic: bool,
    pub x2apic: bool,
    pub tsc: bool,
    pub tsc_deadline: bool,
    pub sse2: bool,
}

/// Detect CPU vendor and selected features.
pub fn detect() -> Features {
    let leaf0 = __cpuid(0);
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());

    let leaf1 = __cpuid(1);
    Features {
        vendor,
        tsc: leaf1.edx & (1 << 4) != 0,
        apic: leaf1.edx & (1 << 9) != 0,
        sse2: leaf1.edx & (1 << 26) != 0,
        x2apic: leaf1.ecx & (1 << 21) != 0,
        tsc_deadline: leaf1.ecx & (1 << 24) != 0,
    }
}

impl Features {
    /// Vendor string as `&str` (ASCII).
    pub fn vendor_str(&self) -> &str {
        core::str::from_utf8(&self.vendor).unwrap_or("unknown")
    }
}
