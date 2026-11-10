//! Kernel heap: a linked-list allocator backing the global allocator.
//!
//! We claim a range of kernel virtual address space, back it with physical
//! frames from the PMM, and hand it to `linked_list_allocator`. Once this is
//! initialized the kernel can use `alloc` types (`Box`, `Vec`, `String`, ...).

use linked_list_allocator::LockedHeap;
use x86_64::structures::paging::PageTableFlags as Flags;

use crate::{pmm, vmm};

/// Virtual base of the kernel heap.
pub const HEAP_BASE: u64 = 0xffff_c000_0000_0000;
/// Heap size (32 MiB) — large enough for a full-screen double buffer.
pub const HEAP_SIZE: usize = 32 * 1024 * 1024;

#[global_allocator]
static ALLOCATOR: LockedHeap = LockedHeap::empty();

/// Map the heap region and initialize the allocator.
pub fn init() {
    let flags = Flags::PRESENT | Flags::WRITABLE | Flags::NO_EXECUTE;
    let pages = HEAP_SIZE / 4096;
    for i in 0..pages as u64 {
        let frame = pmm::alloc_frame().expect("out of physical memory for heap");
        vmm::map(HEAP_BASE + i * 4096, frame, flags).expect("failed to map heap page");
    }
    // SAFETY: the region is freshly mapped, writable, and used by nothing else.
    unsafe { ALLOCATOR.lock().init(HEAP_BASE as *mut u8, HEAP_SIZE) };
}
