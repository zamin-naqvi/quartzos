//! Address-space construction for the handoff.
//!
//! While UEFI boot services are still live, memory is identity-mapped, so every
//! physical address we allocate is also a valid pointer. We exploit that to
//! build a fresh set of page tables with three regions:
//!
//!   * **Identity map** of the low 4 GiB, so execution survives the `CR3` switch
//!     (our bootloader code runs in low physical memory).
//!   * **HHDM**: the same low 4 GiB mapped again at [`HHDM_OFFSET`], giving the
//!     kernel a window onto all physical RAM.
//!   * **Kernel image**: each `PT_LOAD` segment mapped W^X at its higher-half
//!     virtual address.
//!
//! We return the physical address of the PML4 plus the kernel entry point.

use boot_protocol::HHDM_OFFSET;
use uefi::boot::{self, AllocateType, MemoryType};
use x86_64::structures::paging::{
    FrameAllocator, Mapper, OffsetPageTable, Page, PageTable, PageTableFlags, PhysFrame, Size2MiB,
    Size4KiB,
};
use x86_64::{PhysAddr, VirtAddr};
use xmas_elf::program::Type as PhType;
use xmas_elf::ElfFile;

/// Always identity- and HHDM-map at least the low 4 GiB (RAM + the usual
/// MMIO: LAPIC, I/O APIC, ACPI tables). More is mapped when the machine has
/// RAM above 4 GiB (see [`ram_top`]), so the bootloader's own code survives
/// the CR3 switch wherever the firmware loaded it.
const MAP_LIMIT: u64 = 4 * 1024 * 1024 * 1024; // 4 GiB
/// Highest address handed to [`boot::allocate_pages`]: everything the kernel
/// reaches through its HHDM (page tables, stack, boot info) stays below 4 GiB.
pub const ALLOC_MAX: u64 = MAP_LIMIT - 1;
const PAGE_4K: u64 = 4096;
const PAGE_2M: u64 = 2 * 1024 * 1024;

/// Dedicated virtual base for the framebuffer, mapped write-combining (see
/// `map_framebuffer`). Kept separate from the HHDM so its caching type does not
/// collide with the write-back HHDM mapping of the same physical pages.
pub const FB_VIRT_BASE: u64 = 0xffff_9000_0000_0000;

/// Result of preparing the kernel address space.
pub struct Prepared {
    /// Physical address of the top-level PML4 (load into `CR3`).
    pub pml4_phys: u64,
    /// Kernel virtual entry point.
    pub entry: u64,
    /// Physical base of the loaded kernel image.
    pub kernel_phys_base: u64,
    /// Virtual base of the loaded kernel image.
    pub kernel_virt_base: u64,
    /// Virtual address of the (write-combining) framebuffer mapping.
    pub fb_virt: u64,
}

/// Frame allocator backed by UEFI `allocate_pages`. Hands out zeroed 4 KiB frames.
struct BootFrameAllocator;

unsafe impl FrameAllocator<Size4KiB> for BootFrameAllocator {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        let ptr = boot::allocate_pages(AllocateType::MaxAddress(ALLOC_MAX), MemoryType::LOADER_DATA, 1).ok()?;
        let addr = ptr.as_ptr() as u64;
        unsafe { core::ptr::write_bytes(addr as *mut u8, 0, PAGE_4K as usize) };
        Some(PhysFrame::containing_address(PhysAddr::new(addr)))
    }
}

/// Allocate `count` contiguous, zeroed 4 KiB pages; return the physical base.
fn alloc_pages(count: usize) -> u64 {
    let ptr = boot::allocate_pages(AllocateType::MaxAddress(ALLOC_MAX), MemoryType::LOADER_DATA, count)
        .expect("allocate_pages failed");
    let addr = ptr.as_ptr() as u64;
    unsafe { core::ptr::write_bytes(addr as *mut u8, 0, count * PAGE_4K as usize) };
    addr
}

/// Build the kernel address space, load the kernel ELF, and map the framebuffer.
pub fn prepare(kernel_elf: &[u8], fb_phys: u64, fb_size: u64) -> Prepared {
    let mut falloc = BootFrameAllocator;

    // Fresh PML4 (identity-accessible while boot services live).
    let pml4_phys = falloc
        .allocate_frame()
        .expect("no frame for PML4")
        .start_address()
        .as_u64();
    let pml4: &mut PageTable = unsafe { &mut *(pml4_phys as *mut PageTable) };

    // Offset 0: physical == virtual under UEFI identity mapping.
    let mut mapper = unsafe { OffsetPageTable::new(pml4, VirtAddr::new(0)) };

    map_low_memory(&mut mapper, &mut falloc);
    let fb_virt = map_framebuffer(&mut mapper, &mut falloc, fb_phys, fb_size);
    let (entry, kphys, kvirt) = load_kernel(kernel_elf, &mut mapper, &mut falloc);

    Prepared {
        pml4_phys,
        entry,
        kernel_phys_base: kphys,
        kernel_virt_base: kvirt,
        fb_virt,
    }
}

/// Map the framebuffer at [`FB_VIRT_BASE`] with write-combining caching (PAT
/// index 1, which the bootloader programs to WC before handoff). Write-back
/// caching would leave pixel writes stranded in the CPU cache, invisible to the
/// display controller. Returns the virtual address of the first pixel.
fn map_framebuffer(
    mapper: &mut OffsetPageTable,
    falloc: &mut BootFrameAllocator,
    fb_phys: u64,
    fb_size: u64,
) -> u64 {
    // PWT set, PCD clear, PAT clear -> PAT index 1 (= WC after we program PAT).
    let flags = PageTableFlags::PRESENT
        | PageTableFlags::WRITABLE
        | PageTableFlags::NO_EXECUTE
        | PageTableFlags::HUGE_PAGE
        | PageTableFlags::WRITE_THROUGH;

    let base_phys = fb_phys & !(PAGE_2M - 1);
    let offset = fb_phys - base_phys;
    let end = fb_phys + fb_size;

    let mut phys = base_phys;
    while phys < end {
        let frame = PhysFrame::<Size2MiB>::containing_address(PhysAddr::new(phys));
        let page =
            Page::<Size2MiB>::containing_address(VirtAddr::new(FB_VIRT_BASE + (phys - base_phys)));
        unsafe {
            mapper
                .map_to(page, frame, flags, falloc)
                .expect("framebuffer map failed")
                .ignore();
        }
        phys += PAGE_2M;
    }

    FB_VIRT_BASE + offset
}

/// End of the highest RAM region in the firmware memory map (2 MiB aligned).
/// MMIO ranges are ignored (they can sit at huge addresses).
fn ram_top() -> u64 {
    use uefi::mem::memory_map::{MemoryMap, MemoryType as T};
    let Ok(map) = boot::memory_map(MemoryType::LOADER_DATA) else { return MAP_LIMIT };
    let mut top = 0u64;
    for d in map.entries() {
        let ram = matches!(
            d.ty,
            T::CONVENTIONAL | T::LOADER_CODE | T::LOADER_DATA | T::BOOT_SERVICES_CODE | T::BOOT_SERVICES_DATA | T::RUNTIME_SERVICES_CODE | T::RUNTIME_SERVICES_DATA | T::ACPI_RECLAIM | T::ACPI_NON_VOLATILE
        );
        if ram {
            top = top.max(d.phys_start + d.page_count * PAGE_4K);
        }
    }
    // cap at 1 TiB (keeps the page tables small on huge machines)
    top.min(1 << 40).div_ceil(PAGE_2M) * PAGE_2M
}

/// Identity-map and HHDM-map physical memory using 2 MiB pages: the low
/// 4 GiB plus all RAM above it.
fn map_low_memory(mapper: &mut OffsetPageTable, falloc: &mut BootFrameAllocator) {
    let identity_flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::HUGE_PAGE;
    let hhdm_flags = identity_flags | PageTableFlags::NO_EXECUTE;

    let limit = MAP_LIMIT.max(ram_top());
    let mut phys = 0u64;
    while phys < limit {
        let frame = PhysFrame::<Size2MiB>::containing_address(PhysAddr::new(phys));

        let id_page = Page::<Size2MiB>::containing_address(VirtAddr::new(phys));
        unsafe {
            mapper
                .map_to(id_page, frame, identity_flags, falloc)
                .expect("identity map failed")
                .ignore();
        }

        let hhdm_page = Page::<Size2MiB>::containing_address(VirtAddr::new(HHDM_OFFSET + phys));
        unsafe {
            mapper
                .map_to(hhdm_page, frame, hhdm_flags, falloc)
                .expect("hhdm map failed")
                .ignore();
        }

        phys += PAGE_2M;
    }
}

/// Parse the kernel ELF, copy each `PT_LOAD` segment into freshly allocated
/// physical frames, and map them W^X at their link-time virtual addresses.
/// Returns `(entry, kernel_phys_base, kernel_virt_base)`.
fn load_kernel(
    kernel_elf: &[u8],
    mapper: &mut OffsetPageTable,
    falloc: &mut BootFrameAllocator,
) -> (u64, u64, u64) {
    let elf = ElfFile::new(kernel_elf).expect("invalid kernel ELF");

    let mut kernel_phys_base = u64::MAX;
    let mut kernel_virt_base = u64::MAX;

    for ph in elf.program_iter() {
        if ph.get_type() != Ok(PhType::Load) {
            continue;
        }

        let vaddr = ph.virtual_addr();
        let mem_size = ph.mem_size();
        let file_size = ph.file_size();
        let offset = ph.offset();
        if mem_size == 0 {
            continue;
        }

        let page_offset = vaddr % PAGE_4K;
        let page_count = ((page_offset + mem_size + PAGE_4K - 1) / PAGE_4K) as usize;
        let seg_phys = alloc_pages(page_count); // zeroed (handles .bss tail)

        // Copy the on-file bytes to the correct offset within the allocation.
        let dst = (seg_phys + page_offset) as *mut u8;
        let src = &kernel_elf[offset as usize..(offset + file_size) as usize];
        unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dst, file_size as usize) };

        // Derive W^X flags from the segment's permissions.
        let mut flags = PageTableFlags::PRESENT;
        if ph.flags().is_write() {
            flags |= PageTableFlags::WRITABLE;
        }
        if !ph.flags().is_execute() {
            flags |= PageTableFlags::NO_EXECUTE;
        }

        let vstart = vaddr - page_offset;
        for i in 0..page_count as u64 {
            let page = Page::<Size4KiB>::containing_address(VirtAddr::new(vstart + i * PAGE_4K));
            let frame =
                PhysFrame::<Size4KiB>::containing_address(PhysAddr::new(seg_phys + i * PAGE_4K));
            unsafe {
                mapper
                    .map_to(page, frame, flags, falloc)
                    .expect("kernel segment map failed")
                    .ignore();
            }
        }

        kernel_phys_base = kernel_phys_base.min(seg_phys);
        kernel_virt_base = kernel_virt_base.min(vstart);
    }

    let entry = elf.header.pt2.entry_point();
    (entry, kernel_phys_base, kernel_virt_base)
}
