//! Calling UEFI runtime services (firmware variables) after boot.
//!
//! The loader never calls SetVirtualAddressMap, so the firmware's runtime
//! code still expects physical addressing. For each call we switch this CPU
//! to a page table that maps the first 64 GiB of physical memory 1:1 (plus
//! the kernel's half as usual), with interrupts off and the SSE state saved,
//! then switch back. Used by the installer to add a "QuartzOS" boot entry.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::{pmm, vmm};

static RT: AtomicU64 = AtomicU64::new(0);
static IDENT: spin::Mutex<u64> = spin::Mutex::new(0);

/// EFI_GLOBAL_VARIABLE {8BE4DF61-93CA-11D2-AA0D-00E098032B8C}.
pub const GLOBAL: [u8; 16] = crate::blk::guid("8BE4DF61-93CA-11D2-AA0D-00E098032B8C");
/// Non-volatile, boot-service and runtime access.
pub const NV_BS_RT: u32 = 7;

pub fn init(runtime_phys: u64) {
    RT.store(runtime_phys, Ordering::Release);
}

pub fn available() -> bool {
    RT.load(Ordering::Acquire) != 0
}

fn frame() -> Option<u64> {
    let p = pmm::alloc_frame()?;
    unsafe { core::ptr::write_bytes(vmm::phys_to_virt(p) as *mut u8, 0, 4096) };
    Some(p)
}

/// The identity + kernel-half page table (built once).
fn ident_pml4() -> Option<u64> {
    let mut g = IDENT.lock();
    if *g != 0 {
        return Some(*g);
    }
    let pml4 = frame()?;
    let kp = vmm::phys_to_virt(vmm::kernel_pml4()) as *const u64;
    let np = vmm::phys_to_virt(pml4) as *mut u64;
    for i in 256..512 {
        unsafe { *np.add(i) = *kp.add(i) };
    }
    let pdpt = frame()?;
    unsafe { *np = pdpt | 3 };
    for gb in 0..64u64 {
        let pd = frame()?;
        unsafe { *(vmm::phys_to_virt(pdpt) as *mut u64).add(gb as usize) = pd | 3 };
        let pdv = vmm::phys_to_virt(pd) as *mut u64;
        for i in 0..512u64 {
            unsafe { *pdv.add(i as usize) = (gb << 30 | i << 21) | 0x83 }; // present, writable, 2 MiB
        }
    }
    *g = pml4;
    Some(pml4)
}

#[repr(C, align(16))]
struct Fx([u8; 512]);

/// Run `f` with the identity map active on this CPU.
unsafe fn physical_mode<R>(f: impl FnOnce() -> R) -> Option<R> {
    let pml4 = ident_pml4()?;
    let were = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();
    let mut fx = Fx([0; 512]);
    let old: u64;
    core::arch::asm!("mov {}, cr3", out(reg) old, options(nostack, preserves_flags));
    core::arch::asm!("fxsave64 [{}]", in(reg) fx.0.as_mut_ptr(), options(nostack, preserves_flags));
    core::arch::asm!("mov cr3, {}", in(reg) pml4, options(nostack, preserves_flags));
    let r = f();
    core::arch::asm!("mov cr3, {}", in(reg) old, options(nostack, preserves_flags));
    core::arch::asm!("fxrstor64 [{}]", in(reg) fx.0.as_ptr(), options(nostack, preserves_flags));
    if were {
        x86_64::instructions::interrupts::enable();
    }
    Some(r)
}

type GetVar = unsafe extern "efiapi" fn(*const u16, *const [u8; 16], *mut u32, *mut usize, *mut u8) -> usize;
type SetVar = unsafe extern "efiapi" fn(*const u16, *const [u8; 16], u32, usize, *const u8) -> usize;

fn service(offset: u64) -> Option<u64> {
    let rt = RT.load(Ordering::Acquire);
    if rt == 0 {
        return None;
    }
    let p = unsafe { core::ptr::read_volatile(vmm::phys_to_virt(rt + offset) as *const u64) };
    (p != 0).then_some(p)
}

fn utf16z(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(core::iter::once(0)).collect()
}

/// Read a firmware variable: Some((data, attributes)), None if missing.
pub fn get(name: &str, vendor: &[u8; 16]) -> Option<(Vec<u8>, u32)> {
    let f: GetVar = unsafe { core::mem::transmute(service(72)?) };
    let n = utf16z(name);
    let mut buf = alloc::vec![0u8; 4096];
    let mut size = buf.len();
    let mut attrs = 0u32;
    let st = unsafe { physical_mode(|| f(n.as_ptr(), vendor, &mut attrs, &mut size, buf.as_mut_ptr()))? };
    if st != 0 {
        return None;
    }
    buf.truncate(size);
    Some((buf, attrs))
}

/// Write a firmware variable. Err(status) on failure.
pub fn set(name: &str, vendor: &[u8; 16], attrs: u32, data: &[u8]) -> Result<(), usize> {
    let f: SetVar = unsafe { core::mem::transmute(service(88).ok_or(usize::MAX)?) };
    let n = utf16z(name);
    let st = unsafe { physical_mode(|| f(n.as_ptr(), vendor, attrs, data.len(), data.as_ptr())).ok_or(usize::MAX)? };
    if st == 0 {
        Ok(())
    } else {
        Err(st)
    }
}
