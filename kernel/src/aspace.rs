//! User address spaces.
//!
//! Each process owns a PML4. Entries 256..512 (the kernel half) are copied from
//! the kernel's PML4 and point at the same, never-freed L3 tables (see
//! `vmm::prepare_shared_kernel_half`), so kernel code, heap and stacks are
//! mapped identically in every address space — but without the USER bit, so
//! ring 3 can't touch them. Entries 0..256 (the user half) are private.
//!
//! Every user page is mapped 4 KiB, with the USER bit, and W^X: a page is
//! never both writable and executable. Leaf frames are owned by the address
//! space and freed with it, except pages marked [`SHARED`] (shared-memory
//! objects), which belong to their [`Shm`](crate::ipc::Shm) object.
//!
//! Page tables are edited through the HHDM, so an address space can be built
//! while a different one is active.

use alloc::sync::Arc;
use alloc::vec::Vec;

use quartz_abi::{layout, Error};
use x86_64::registers::control::Cr3;

use crate::ipc::Shm;
use crate::{pmm, vmm};

const P: u64 = 1;
const RW: u64 = 1 << 1;
const US: u64 = 1 << 2;
const PS: u64 = 1 << 7;
/// Software bit: the frame is owned by a shared-memory object.
pub const SHARED: u64 = 1 << 9;
const NX: u64 = 1 << 63;
const ADDR: u64 = 0x000f_ffff_ffff_f000;

/// Per-process cap on mapped user pages (128 MiB) so one program can't
/// exhaust physical memory.
pub const MAX_USER_PAGES: usize = 32 * 1024;

#[inline]
fn table(phys: u64) -> *mut u64 {
    vmm::phys_to_virt(phys) as *mut u64
}

#[inline]
fn idx(va: u64, level: u32) -> usize {
    ((va >> (12 + 9 * level)) & 0x1ff) as usize
}

fn zeroed_frame() -> Result<u64, Error> {
    let f = pmm::alloc_frame().ok_or(Error::NoMemory)?;
    unsafe { core::ptr::write_bytes(table(f) as *mut u8, 0, 4096) };
    Ok(f)
}

/// Walk `pml4` for `va` and return the leaf entry plus the AND of the USER and
/// WRITABLE bits along the path. `None` if any level is missing.
pub fn walk(pml4: u64, va: u64) -> Option<(u64, bool, bool)> {
    let mut t = pml4;
    let (mut user, mut write) = (true, true);
    for level in (1..=3).rev() {
        let e = unsafe { table(t).add(idx(va, level)).read() };
        if e & P == 0 || e & PS != 0 {
            return None; // user mappings never use huge pages
        }
        user &= e & US != 0;
        write &= e & RW != 0;
        t = e & ADDR;
    }
    let e = unsafe { table(t).add(idx(va, 0)).read() };
    if e & P == 0 {
        return None;
    }
    Some((e, user && e & US != 0, write && e & RW != 0))
}

struct ShmMapping {
    va: u64,
    pages: usize,
    /// Keeps the object (and its frames) alive while mapped.
    _obj: Arc<Shm>,
}

pub struct AddressSpace {
    pml4: u64,
    pages: usize,
    /// Most pages this space may hold (Linux programs get more).
    pub limit: usize,
    /// Pages may be writable and executable at once (Linux programs with a
    /// JIT compiler: Chrome's V8, Wine). Native programs keep strict W^X.
    pub allow_wx: bool,
    shm: Vec<ShmMapping>,
}

impl AddressSpace {
    pub fn new() -> Result<AddressSpace, Error> {
        let pml4 = zeroed_frame()?;
        let k = table(vmm::kernel_pml4());
        let u = table(pml4);
        for i in 256..512 {
            unsafe { u.add(i).write(k.add(i).read()) };
        }
        Ok(AddressSpace { pml4, pages: 0, limit: MAX_USER_PAGES, allow_wx: false, shm: Vec::new() })
    }

    pub fn pml4(&self) -> u64 {
        self.pml4
    }

    pub fn pages(&self) -> usize {
        self.pages
    }

    fn is_current(&self) -> bool {
        Cr3::read().0.start_address().as_u64() == self.pml4
    }

    /// Leaf entry slot for `va`, creating intermediate tables as needed.
    fn leaf_slot(&mut self, va: u64) -> Result<*mut u64, Error> {
        let mut t = self.pml4;
        for level in (1..=3).rev() {
            let slot = unsafe { table(t).add(idx(va, level)) };
            let e = unsafe { slot.read() };
            t = if e & P == 0 {
                let f = zeroed_frame()?;
                // Intermediate entries are permissive; the leaf decides.
                unsafe { slot.write(f | P | RW | US) };
                f
            } else {
                e & ADDR
            };
        }
        Ok(unsafe { table(t).add(idx(va, 0)) })
    }

    fn check_va(va: u64) -> Result<(), Error> {
        if va & 0xfff != 0 || va < layout::IMAGE_MIN || va >= layout::USER_TOP {
            return Err(Error::InvalidArgument);
        }
        Ok(())
    }

    /// Map frame `phys` at `va`. The caller keeps ownership semantics in mind:
    /// unless `shared`, the frame becomes owned by this address space.
    pub fn map(&mut self, va: u64, phys: u64, writable: bool, exec: bool, shared: bool) -> Result<(), Error> {
        Self::check_va(va)?;
        if writable && exec && !self.allow_wx {
            return Err(Error::InvalidArgument); // W^X
        }
        if self.pages >= self.limit {
            return Err(Error::LimitReached);
        }
        let slot = self.leaf_slot(va)?;
        if unsafe { slot.read() } & P != 0 {
            return Err(Error::AlreadyExists);
        }
        let mut e = (phys & ADDR) | P | US;
        if writable {
            e |= RW;
        }
        if !exec {
            e |= NX;
        }
        if shared {
            e |= SHARED;
        }
        unsafe { slot.write(e) };
        self.pages += 1;
        if self.is_current() {
            x86_64::instructions::tlb::flush(x86_64::VirtAddr::new(va));
        }
        Ok(())
    }

    /// Allocate a zeroed frame and map it at `va`. Returns the frame.
    pub fn map_new(&mut self, va: u64, writable: bool, exec: bool) -> Result<u64, Error> {
        let f = zeroed_frame()?;
        if let Err(e) = self.map(va, f, writable, exec, false) {
            pmm::free_frame(f);
            return Err(e);
        }
        Ok(f)
    }

    /// Remove the mapping at `va`; frees the frame unless it is shared.
    pub fn unmap(&mut self, va: u64) -> bool {
        let Some(slot) = self.existing_leaf(va) else { return false };
        let e = unsafe { slot.read() };
        if e & P == 0 {
            return false;
        }
        unsafe { slot.write(0) };
        self.pages -= 1;
        if self.is_current() {
            x86_64::instructions::tlb::flush(x86_64::VirtAddr::new(va));
        }
        if e & SHARED == 0 {
            pmm::free_frame(e & ADDR);
        }
        true
    }

    fn existing_leaf(&self, va: u64) -> Option<*mut u64> {
        let mut t = self.pml4;
        for level in (1..=3).rev() {
            let e = unsafe { table(t).add(idx(va, level)).read() };
            if e & P == 0 {
                return None;
            }
            t = e & ADDR;
        }
        Some(unsafe { table(t).add(idx(va, 0)) })
    }

    pub fn is_mapped(&self, va: u64) -> bool {
        self.existing_leaf(va).is_some_and(|s| unsafe { s.read() } & P != 0)
    }

    /// True if no page in `[va, va+len)` is mapped.
    pub fn range_free(&self, va: u64, len: u64) -> bool {
        let mut a = va;
        while a < va + len {
            if self.is_mapped(a) {
                return false;
            }
            a += 4096;
        }
        true
    }

    /// Copy `data` to user address `va` through the HHDM (works whether or not
    /// this address space is active). Pages must already be mapped.
    pub fn write_bytes(&self, va: u64, data: &[u8]) -> Result<(), Error> {
        let mut done = 0usize;
        while done < data.len() {
            let a = va + done as u64;
            let (e, _, _) = walk(self.pml4, a).ok_or(Error::BadAddress)?;
            let off = (a & 0xfff) as usize;
            let n = (4096 - off).min(data.len() - done);
            let dst = (vmm::phys_to_virt(e & ADDR) + off as u64) as *mut u8;
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr().add(done), dst, n) };
            done += n;
        }
        Ok(())
    }

    /// A private copy of every user page (Linux `fork`). Shared-memory pages
    /// are not copied.
    pub fn duplicate(&self) -> Result<AddressSpace, Error> {
        let mut out = AddressSpace::new()?;
        out.limit = self.limit;
        out.allow_wx = self.allow_wx;
        let l4 = table(self.pml4);
        for i4 in 0..256u64 {
            let e4 = unsafe { l4.add(i4 as usize).read() };
            if e4 & P == 0 {
                continue;
            }
            let l3 = table(e4 & ADDR);
            for i3 in 0..512u64 {
                let e3 = unsafe { l3.add(i3 as usize).read() };
                if e3 & P == 0 {
                    continue;
                }
                let l2 = table(e3 & ADDR);
                for i2 in 0..512u64 {
                    let e2 = unsafe { l2.add(i2 as usize).read() };
                    if e2 & P == 0 {
                        continue;
                    }
                    let l1 = table(e2 & ADDR);
                    for i1 in 0..512u64 {
                        let e1 = unsafe { l1.add(i1 as usize).read() };
                        if e1 & P == 0 || e1 & SHARED != 0 {
                            continue;
                        }
                        let va = i4 << 39 | i3 << 30 | i2 << 21 | i1 << 12;
                        let f = pmm::alloc_frame().ok_or(Error::NoMemory)?;
                        unsafe {
                            core::ptr::copy_nonoverlapping(table(e1 & ADDR) as *const u8, table(f) as *mut u8, 4096);
                        }
                        let slot = out.leaf_slot(va)?;
                        unsafe { slot.write((e1 & !ADDR) | f) };
                        out.pages += 1;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Change the permissions of mapped pages in `[va, va+len)` (W^X: a
    /// writable page loses exec). Unmapped pages are skipped.
    pub fn protect(&mut self, va: u64, len: u64, writable: bool, exec: bool) {
        let cur = self.is_current();
        let mut a = va & !0xfff;
        while a < va.saturating_add(len) {
            if let Some(slot) = self.existing_leaf(a) {
                let e = unsafe { slot.read() };
                if e & P != 0 {
                    let mut n = e & !(RW | NX);
                    if writable {
                        n |= RW;
                    }
                    if !exec || (writable && !self.allow_wx) {
                        n |= NX;
                    }
                    unsafe { slot.write(n) };
                    if cur {
                        x86_64::instructions::tlb::flush(x86_64::VirtAddr::new(a));
                    }
                }
            }
            a += 4096;
        }
    }

    /// Mapped pages in `[va, va+len)`, found by walking the tables (fast for
    /// huge, mostly empty ranges).
    pub fn present_pages(&self, va: u64, len: u64) -> Vec<u64> {
        let mut out = Vec::new();
        let end = va.saturating_add(len).min(layout::USER_TOP);
        let mut a = va & !0xfff;
        while a < end {
            let mut t = self.pml4;
            let mut skip = 0u64;
            for level in (1..=3).rev() {
                let e = unsafe { table(t).add(idx(a, level)).read() };
                if e & P == 0 {
                    skip = 1u64 << (12 + 9 * level);
                    break;
                }
                t = e & ADDR;
            }
            if skip != 0 {
                a = (a & !(skip - 1)) + skip;
                continue;
            }
            let e = unsafe { table(t).add(idx(a, 0)).read() };
            if e & P != 0 {
                out.push(a);
            }
            a += 4096;
        }
        out
    }

    /// Copy user memory out through the HHDM (pages must be mapped).
    pub fn read_bytes(&self, va: u64, out: &mut [u8]) -> Result<(), Error> {
        let mut done = 0usize;
        while done < out.len() {
            let a = va + done as u64;
            let (e, _, _) = walk(self.pml4, a).ok_or(Error::BadAddress)?;
            let off = (a & 0xfff) as usize;
            let n = (4096 - off).min(out.len() - done);
            let src = (vmm::phys_to_virt(e & ADDR) + off as u64) as *const u8;
            unsafe { core::ptr::copy_nonoverlapping(src, out.as_mut_ptr().add(done), n) };
            done += n;
        }
        Ok(())
    }

    /// Map every page of `obj` at `va` (whole object, writable, never exec).
    pub fn map_shm(&mut self, va: u64, obj: Arc<Shm>) -> Result<(), Error> {
        let frames = obj.frames();
        for (i, &f) in frames.iter().enumerate() {
            if let Err(e) = self.map(va + i as u64 * 4096, f, true, false, true) {
                for j in 0..i {
                    self.unmap(va + j as u64 * 4096);
                }
                return Err(e);
            }
        }
        self.shm.push(ShmMapping { va, pages: frames.len(), _obj: obj });
        Ok(())
    }

    /// Unmap `[va, va+len)`. A shared-memory mapping can only be removed as a
    /// whole. Returns the number of pages removed.
    pub fn unmap_range(&mut self, va: u64, len: u64) -> Result<usize, Error> {
        if va & 0xfff != 0 || len == 0 || va.checked_add(len).is_none_or(|e| e > layout::USER_TOP) {
            return Err(Error::InvalidArgument);
        }
        let pages = len.div_ceil(4096) as usize;
        if let Some(i) = self.shm.iter().position(|m| m.va == va) {
            if self.shm[i].pages != pages {
                return Err(Error::InvalidArgument);
            }
            for p in 0..pages {
                self.unmap(va + p as u64 * 4096);
            }
            self.shm.swap_remove(i);
            return Ok(pages);
        }
        // Refuse to tear a hole in a shared mapping.
        for m in &self.shm {
            let (s, e) = (m.va, m.va + m.pages as u64 * 4096);
            if va < e && va + pages as u64 * 4096 > s {
                return Err(Error::InvalidArgument);
            }
        }
        let mut n = 0;
        for p in 0..pages {
            if self.unmap(va + p as u64 * 4096) {
                n += 1;
            }
        }
        Ok(n)
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        if self.is_current() {
            // Never free the tables we are running on.
            unsafe { switch_to(vmm::kernel_pml4()) };
        }
        let l4 = table(self.pml4);
        for i4 in 0..256 {
            let e4 = unsafe { l4.add(i4).read() };
            if e4 & P == 0 {
                continue;
            }
            let l3 = table(e4 & ADDR);
            for i3 in 0..512 {
                let e3 = unsafe { l3.add(i3).read() };
                if e3 & P == 0 {
                    continue;
                }
                let l2 = table(e3 & ADDR);
                for i2 in 0..512 {
                    let e2 = unsafe { l2.add(i2).read() };
                    if e2 & P == 0 {
                        continue;
                    }
                    let l1 = table(e2 & ADDR);
                    for i1 in 0..512 {
                        let e1 = unsafe { l1.add(i1).read() };
                        if e1 & P != 0 && e1 & SHARED == 0 {
                            pmm::free_frame(e1 & ADDR);
                        }
                    }
                    pmm::free_frame(e2 & ADDR);
                }
                pmm::free_frame(e3 & ADDR);
            }
            pmm::free_frame(e4 & ADDR);
        }
        pmm::free_frame(self.pml4);
        // self.shm drops here, releasing the shared objects.
    }
}

/// Load `pml4` into CR3.
///
/// # Safety
/// `pml4` must be a valid top-level table containing the kernel half.
pub unsafe fn switch_to(pml4: u64) {
    core::arch::asm!("mov cr3, {}", in(reg) pml4, options(nostack, preserves_flags));
}
