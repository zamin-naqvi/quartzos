//! Virtual memory manager.
//!
//! Adopts the page tables the bootloader built (CR3 already points at them) and
//! drives them through an `OffsetPageTable` whose physical window is the HHDM.
//! Frames for new page tables come from the [`crate::pmm`]. Provides mapping,
//! unmapping, protection changes, translation, and a bump allocator of kernel
//! virtual space for uncached MMIO (used by the APIC).

use core::sync::atomic::{AtomicU64, Ordering};

use spin::Mutex;
use x86_64::registers::control::Cr3;
use x86_64::structures::paging::mapper::MapToError;
use x86_64::structures::paging::{
    FrameAllocator, Mapper, OffsetPageTable, Page, PageTable, PageTableFlags, PhysFrame, Size4KiB,
    Translate,
};
use x86_64::{PhysAddr, VirtAddr};

use crate::pmm;

static HHDM: AtomicU64 = AtomicU64::new(0);
static MAPPER: Mutex<Option<OffsetPageTable<'static>>> = Mutex::new(None);

/// Next free virtual address for MMIO mappings (grows upward).
static MMIO_NEXT: AtomicU64 = AtomicU64::new(0xffff_a000_0000_0000);

/// HHDM virtual address of a physical address.
#[inline]
pub fn phys_to_virt(phys: u64) -> u64 {
    HHDM.load(Ordering::Relaxed) + phys
}

/// Frame allocator that pulls zeroed frames from the PMM.
pub struct PmmFrameAllocator;

unsafe impl FrameAllocator<Size4KiB> for PmmFrameAllocator {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        let phys = pmm::alloc_frame()?;
        unsafe { core::ptr::write_bytes(phys_to_virt(phys) as *mut u8, 0, 4096) };
        Some(PhysFrame::containing_address(PhysAddr::new(phys)))
    }
}

/// Initialize the VMM from the current CR3 and the HHDM offset.
pub fn init(hhdm: u64) {
    HHDM.store(hhdm, Ordering::Relaxed);
    let (l4_frame, _) = Cr3::read();
    let l4_virt = hhdm + l4_frame.start_address().as_u64();
    // SAFETY: the level-4 table is mapped through the HHDM and lives for the
    // lifetime of the kernel.
    let l4: &'static mut PageTable = unsafe { &mut *(l4_virt as *mut PageTable) };
    let mapper = unsafe { OffsetPageTable::new(l4, VirtAddr::new(hhdm)) };
    *MAPPER.lock() = Some(mapper);
}

fn with_mapper<R>(f: impl FnOnce(&mut OffsetPageTable<'static>) -> R) -> R {
    let mut guard = MAPPER.lock();
    f(guard.as_mut().expect("vmm not initialized"))
}

/// Map a single 4 KiB page `virt -> phys` with `flags`.
pub fn map(virt: u64, phys: u64, flags: PageTableFlags) -> Result<(), MapToError<Size4KiB>> {
    with_mapper(|m| {
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(virt));
        let frame = PhysFrame::<Size4KiB>::containing_address(PhysAddr::new(phys));
        let mut fa = PmmFrameAllocator;
        unsafe { m.map_to(page, frame, flags, &mut fa)?.flush() };
        Ok(())
    })
}

/// Unmap a single page (the backing frame is not freed).
pub fn unmap(virt: u64) {
    with_mapper(|m| {
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(virt));
        if let Ok((_frame, flush)) = m.unmap(page) {
            flush.flush();
        }
    });
}

/// Change the flags on an existing mapping.
pub fn protect(virt: u64, flags: PageTableFlags) {
    with_mapper(|m| {
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(virt));
        if let Ok(flush) = unsafe { m.update_flags(page, flags) } {
            flush.flush();
        }
    });
}

/// Translate a virtual address to physical, if mapped.
pub fn translate(virt: u64) -> Option<u64> {
    with_mapper(|m| m.translate_addr(VirtAddr::new(virt)).map(|p| p.as_u64()))
}

/// Map `size` bytes of device MMIO at `phys` into kernel space, uncached.
/// Returns the virtual base (preserving the sub-page offset of `phys`).
pub fn map_mmio(phys: u64, size: u64) -> u64 {
    let flags = PageTableFlags::PRESENT
        | PageTableFlags::WRITABLE
        | PageTableFlags::NO_EXECUTE
        | PageTableFlags::NO_CACHE;

    let page_off = phys & 0xfff;
    let base_phys = phys - page_off;
    let pages = (page_off + size).div_ceil(4096);
    let span = pages * 4096;
    let virt_base = MMIO_NEXT.fetch_add(span, Ordering::Relaxed);

    for i in 0..pages {
        let _ = map(virt_base + i * 4096, base_phys + i * 4096, flags);
    }
    virt_base + page_off
}
