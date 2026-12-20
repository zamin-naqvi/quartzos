//! CPU feature detection (CPUID) and per-thread FPU/SSE state.
//!
//! The kernel itself is compiled soft-float and never touches x87/SSE
//! registers. User programs may, so every thread owns a 512-byte FXSAVE area
//! that the scheduler saves and restores on each context switch. Without this,
//! one process could read (or corrupt) another's vector registers.

use core::arch::x86_64::__cpuid;

use alloc::boxed::Box;
use spin::Once;
use x86_64::registers::control::{Cr0, Cr0Flags, Cr4, Cr4Flags};

/// A few features we care about.
#[derive(Clone, Copy)]
pub struct Features {
    pub vendor: [u8; 12],
    pub apic: bool,
    pub x2apic: bool,
    pub tsc: bool,
    pub tsc_deadline: bool,
    pub sse2: bool,
    pub fxsr: bool,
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
        fxsr: leaf1.edx & (1 << 24) != 0,
        sse2: leaf1.edx & (1 << 26) != 0,
        x2apic: leaf1.ecx & (1 << 21) != 0,
        tsc_deadline: leaf1.ecx & (1 << 24) != 0,
    }
}

/// RDRAND instruction available.
pub fn has_rdrand() -> bool {
    unsafe { core::arch::x86_64::__cpuid(1) }.ecx & (1 << 30) != 0
}

impl Features {
    /// Vendor string as `&str` (ASCII).
    pub fn vendor_str(&self) -> &str {
        core::str::from_utf8(&self.vendor).unwrap_or("unknown")
    }

    /// Feature bitmask as reported to user space (see docs/ABI.md, SysInfo).
    pub fn abi_bits(&self) -> u64 {
        (self.apic as u64) | (self.x2apic as u64) << 1 | (self.tsc as u64) << 2 | (self.sse2 as u64) << 3
    }
}

/// 512-byte FXSAVE image, 16-byte aligned as the instruction requires.
#[repr(C, align(16))]
#[derive(Clone)]
pub struct FpuState(pub [u8; 512]);

/// Clean FPU/SSE state (after FNINIT, default MXCSR) that new threads start from.
static FPU_TEMPLATE: Once<FpuState> = Once::new();

/// Enable x87/SSE for user code and capture the initial FPU state.
///
/// CR0: clear EM (no emulation), set MP, clear TS (no lazy switching; we save
/// eagerly). CR4: OSFXSR (FXSAVE/FXRSTOR + SSE enabled) and OSXMMEXCPT (SIMD
/// exceptions raise #XM instead of #UD).
pub fn init_fpu() {
    let f = detect();
    assert!(f.fxsr && f.sse2, "CPU lacks FXSR/SSE2, which x86-64 guarantees");
    unsafe {
        let mut cr0 = Cr0::read();
        cr0.remove(Cr0Flags::EMULATE_COPROCESSOR | Cr0Flags::TASK_SWITCHED);
        cr0.insert(Cr0Flags::MONITOR_COPROCESSOR);
        Cr0::write(cr0);
        let mut cr4 = Cr4::read();
        cr4.insert(Cr4Flags::OSFXSR | Cr4Flags::OSXMMEXCPT_ENABLE);
        Cr4::write(cr4);

        let mxcsr: u32 = 0x1F80; // all SIMD exceptions masked, round-to-nearest
        core::arch::asm!("fninit", "ldmxcsr [{}]", in(reg) &mxcsr, options(nostack));
        let mut st = FpuState([0; 512]);
        fxsave(&mut st);
        FPU_TEMPLATE.call_once(|| st);
    }
}

/// A fresh, heap-allocated FPU state for a new thread.
pub fn new_fpu_state() -> Box<FpuState> {
    Box::new(FPU_TEMPLATE.get().expect("fpu not initialized").clone())
}

#[inline]
pub unsafe fn fxsave(st: *mut FpuState) {
    core::arch::asm!("fxsave64 [{}]", in(reg) st, options(nostack, preserves_flags));
}

#[inline]
pub unsafe fn fxrstor(st: *const FpuState) {
    core::arch::asm!("fxrstor64 [{}]", in(reg) st, options(nostack, preserves_flags));
}

/// The processor's marketing name (CPUID 0x80000002..4), e.g.
/// "11th Gen Intel(R) Core(TM) i7-1185G7 @ 3.00GHz".
pub fn brand() -> alloc::string::String {
    use core::arch::x86_64::__cpuid;
    let max = __cpuid(0x8000_0000).eax;
    if max < 0x8000_0004 {
        return alloc::string::String::new();
    }
    let mut b = alloc::vec::Vec::with_capacity(48);
    for leaf in 0x8000_0002u32..=0x8000_0004 {
        let r = __cpuid(leaf);
        for v in [r.eax, r.ebx, r.ecx, r.edx] {
            b.extend_from_slice(&v.to_le_bytes());
        }
    }
    let s: alloc::string::String = b.iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
    s.trim().into()
}