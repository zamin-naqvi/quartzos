//! Raw system calls (ABI v1). Prefer the typed wrappers in the other modules.

use core::arch::asm;

pub use quartz_abi::{decode, nr, Error};

pub type Result<T> = core::result::Result<T, Error>;

#[inline(always)]
pub unsafe fn syscall0(n: u64) -> u64 {
    let r;
    asm!("syscall", inlateout("rax") n => r, lateout("rcx") _, lateout("r11") _, options(nostack));
    r
}

#[inline(always)]
pub unsafe fn syscall1(n: u64, a0: u64) -> u64 {
    let r;
    asm!("syscall", inlateout("rax") n => r, in("rdi") a0, lateout("rcx") _, lateout("r11") _, options(nostack));
    r
}

#[inline(always)]
pub unsafe fn syscall2(n: u64, a0: u64, a1: u64) -> u64 {
    let r;
    asm!("syscall", inlateout("rax") n => r, in("rdi") a0, in("rsi") a1,
         lateout("rcx") _, lateout("r11") _, options(nostack));
    r
}

#[inline(always)]
pub unsafe fn syscall3(n: u64, a0: u64, a1: u64, a2: u64) -> u64 {
    let r;
    asm!("syscall", inlateout("rax") n => r, in("rdi") a0, in("rsi") a1, in("rdx") a2,
         lateout("rcx") _, lateout("r11") _, options(nostack));
    r
}

#[inline(always)]
pub unsafe fn syscall4(n: u64, a0: u64, a1: u64, a2: u64, a3: u64) -> u64 {
    let r;
    asm!("syscall", inlateout("rax") n => r, in("rdi") a0, in("rsi") a1, in("rdx") a2, in("r10") a3,
         lateout("rcx") _, lateout("r11") _, options(nostack));
    r
}

#[inline(always)]
pub unsafe fn syscall5(n: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64) -> u64 {
    let r;
    asm!("syscall", inlateout("rax") n => r, in("rdi") a0, in("rsi") a1, in("rdx") a2, in("r10") a3,
         in("r8") a4, lateout("rcx") _, lateout("r11") _, options(nostack));
    r
}

/// Decode a raw result.
#[inline]
pub fn check(raw: u64) -> Result<u64> {
    decode(raw)
}
