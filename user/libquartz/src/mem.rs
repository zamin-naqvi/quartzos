//! Memory: the process heap and raw mappings.
//!
//! The heap lives at `layout::HEAP_BASE` and grows in 256 KiB steps by asking
//! the kernel for the next contiguous range (`VM_MAP` with a fixed address).

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};

use linked_list_allocator::Heap;
use quartz_abi::{layout, VM_WRITE};

use crate::sys::{self, nr, Result};

const GROW: usize = 256 * 1024;

/// Map `size` bytes of zeroed memory (read/write, never executable).
pub fn map(size: usize) -> Result<&'static mut [u8]> {
    let va = sys::check(unsafe { sys::syscall3(nr::VM_MAP, 0, size as u64, VM_WRITE) })?;
    Ok(unsafe { core::slice::from_raw_parts_mut(va as *mut u8, size) })
}

/// Unmap memory from [`map`] or [`crate::ipc::Shm::map`].
///
/// # Safety
/// Nothing may use the memory afterwards.
pub unsafe fn unmap(ptr: *mut u8, size: usize) -> Result<()> {
    sys::check(sys::syscall2(nr::VM_UNMAP, ptr as u64, size as u64)).map(|_| ())
}

fn map_at(va: u64, size: usize) -> bool {
    sys::check(unsafe { sys::syscall3(nr::VM_MAP, va, size as u64, VM_WRITE) }).is_ok()
}

/// Single-threaded processes (ABI v1), so a flag that catches re-entrancy is
/// enough; it turns an accidental nested allocation into a clean abort.
struct ProcessHeap {
    heap: UnsafeCell<Heap>,
    busy: AtomicBool,
}

unsafe impl Sync for ProcessHeap {}

impl ProcessHeap {
    fn with<R>(&self, f: impl FnOnce(&mut Heap) -> R) -> R {
        if self.busy.swap(true, Ordering::Acquire) {
            crate::process::debug_log("libquartz: re-entrant allocation\n");
            crate::process::exit(102);
        }
        let r = f(unsafe { &mut *self.heap.get() });
        self.busy.store(false, Ordering::Release);
        r
    }
}

#[global_allocator]
static HEAP: ProcessHeap = ProcessHeap { heap: UnsafeCell::new(Heap::empty()), busy: AtomicBool::new(false) };

pub(crate) fn init_heap() {
    if map_at(layout::HEAP_BASE, GROW) {
        HEAP.with(|h| unsafe { h.init(layout::HEAP_BASE as *mut u8, GROW) });
    }
}

unsafe impl GlobalAlloc for ProcessHeap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        self.with(|h| {
            loop {
                if let Ok(p) = h.allocate_first_fit(l) {
                    return p.as_ptr();
                }
                // Grow contiguously by at least the request.
                let need = (l.size() + l.align()).div_ceil(GROW) * GROW;
                let top = h.top() as u64;
                if h.size() == 0 || top + need as u64 > layout::HEAP_MAX || !map_at(top, need) {
                    return core::ptr::null_mut();
                }
                h.extend(need);
            }
        })
    }

    unsafe fn dealloc(&self, ptr: *mut u8, l: Layout) {
        if let Some(p) = NonNull::new(ptr) {
            self.with(|h| h.deallocate(p, l));
        }
    }
}
