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
/// Smallest heap (enough for a 1280x800 desktop).
const HEAP_MIN: usize = 32 * 1024 * 1024;
/// Largest heap (the virtual window reserved for it).
const HEAP_MAX: usize = 1024 * 1024 * 1024;

static SIZE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Has the heap been set up (can `alloc` be used)?
pub fn ready() -> bool {
    SIZE.load(core::sync::atomic::Ordering::Relaxed) != 0
}

/// Heap size chosen at boot.
pub fn size() -> usize {
    SIZE.load(core::sync::atomic::Ordering::Relaxed)
}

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

/// Map the heap region and initialize the allocator. The desktop keeps about
/// six full-screen buffers (back buffer, diff shadow, wallpaper, blur, ...),
/// so the heap grows with the screen: `screen_bytes` is width*height*4.
/// It never takes more than half the free memory.
pub fn init(screen_bytes: usize) {
    // the screen buffers, plus 1/32 of RAM for everything else (file data,
    // the log, window lists), within [32 MiB, 512 MiB] and half of free RAM
    let free = pmm::free_frames() * 4096;
    let want = (24 * 1024 * 1024 + screen_bytes * 7 + free / 32).max(HEAP_MIN);
    let size = want.min(HEAP_MAX).min((free / 2).max(HEAP_MIN)) & !0xfff;
    let flags = Flags::PRESENT | Flags::WRITABLE | Flags::NO_EXECUTE;
    let pages = size / 4096;
    for i in 0..pages as u64 {
        let frame = pmm::alloc_frame().expect("out of physical memory for heap");
        vmm::map(HEAP_BASE + i * 4096, frame, flags).expect("failed to map heap page");
    }
    // SAFETY: the region is freshly mapped, writable, and used by nothing else.
    unsafe { ALLOCATOR.0.lock().init(HEAP_BASE as *mut u8, size) };
    SIZE.store(size, core::sync::atomic::Ordering::Relaxed);
}

/// (used, free) heap bytes.
pub fn stats() -> (usize, usize) {
    let h = ALLOCATOR.0.lock();
    (h.used(), h.free())
}
