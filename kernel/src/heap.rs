//! Kernel heap: a linked-list allocator backing the global allocator.
//!
//! We claim a range of kernel virtual address space, back it with physical
//! frames from the PMM, and hand it to `linked_list_allocator`. Once this is
//! initialized the kernel can use `alloc` types (`Box`, `Vec`, `String`, ...).
//!
//! The allocator is wrapped in an [`IrqMutex`] so allocation is safe from any
//! context, including the scheduler running inside the timer interrupt.

use core::alloc::{GlobalAlloc, Layout};
use core::ptr::NonNull;

use linked_list_allocator::Heap;
use x86_64::structures::paging::PageTableFlags as Flags;

use crate::sync::IrqMutex;
use crate::{pmm, vmm};

/// Virtual base of the kernel heap.
pub const HEAP_BASE: u64 = 0xffff_c000_0000_0000;
/// Heap size (32 MiB) — large enough for a full-screen double buffer.
pub const HEAP_SIZE: usize = 32 * 1024 * 1024;

struct KernelHeap(IrqMutex<Heap>);

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.0
            .lock()
            .allocate_first_fit(layout)
            .map_or(core::ptr::null_mut(), |p| p.as_ptr())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some(p) = NonNull::new(ptr) {
            self.0.lock().deallocate(p, layout);
        }
    }
}

#[global_allocator]
static ALLOCATOR: KernelHeap = KernelHeap(IrqMutex::new(Heap::empty()));

/// Map the heap region and initialize the allocator.
pub fn init() {
    let flags = Flags::PRESENT | Flags::WRITABLE | Flags::NO_EXECUTE;
    let pages = HEAP_SIZE / 4096;
    for i in 0..pages as u64 {
        let frame = pmm::alloc_frame().expect("out of physical memory for heap");
        vmm::map(HEAP_BASE + i * 4096, frame, flags).expect("failed to map heap page");
    }
    // SAFETY: the region is freshly mapped, writable, and used by nothing else.
    unsafe { ALLOCATOR.0.lock().init(HEAP_BASE as *mut u8, HEAP_SIZE) };
}

/// (used, free) heap bytes.
pub fn stats() -> (usize, usize) {
    let h = ALLOCATOR.0.lock();
    (h.used(), h.free())
}
