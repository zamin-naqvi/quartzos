//! Kernel stacks with guard pages.
//!
//! Every thread gets its own kernel stack in a dedicated virtual region. Each
//! slot is [`SLOT_SIZE`] bytes: the lowest page stays unmapped (the guard), the
//! rest is backed by PMM frames. Overflowing a stack hits the guard page and
//! faults (escalating to the double-fault handler on its IST stack) instead of
//! silently corrupting whatever sits below it.
//!
//! The region lives in the shared kernel half of every address space, so a
//! thread's kernel stack stays valid whatever CR3 is loaded.

use alloc::vec::Vec;
use x86_64::structures::paging::PageTableFlags as F;

use crate::sync::IrqMutex;
use crate::{pmm, vmm};

const REGION_BASE: u64 = 0xffff_d000_0000_0000;
/// Usable stack per thread.
pub const STACK_SIZE: u64 = 64 * 1024;
const SLOT_SIZE: u64 = STACK_SIZE + 4096; // + guard page
const MAX_SLOTS: usize = 4096;

struct Slots {
    next: usize,
    free: Vec<usize>,
}

static SLOTS: IrqMutex<Slots> = IrqMutex::new(Slots { next: 0, free: Vec::new() });

pub struct KernelStack {
    slot: usize,
}

impl KernelStack {
    pub fn new() -> Option<KernelStack> {
        let slot = {
            let mut s = SLOTS.lock();
            match s.free.pop() {
                Some(i) => i,
                None if s.next < MAX_SLOTS => {
                    s.next += 1;
                    s.next - 1
                }
                None => return None,
            }
        };
        let base = REGION_BASE + slot as u64 * SLOT_SIZE + 4096; // skip guard
        let pages = STACK_SIZE / 4096;
        for i in 0..pages {
            let Some(frame) = pmm::alloc_frame() else {
                // roll back what we mapped
                for j in 0..i {
                    release_page(base + j * 4096);
                }
                SLOTS.lock().free.push(slot);
                return None;
            };
            unsafe { core::ptr::write_bytes(vmm::phys_to_virt(frame) as *mut u8, 0, 4096) };
            if vmm::map(base + i * 4096, frame, F::PRESENT | F::WRITABLE | F::NO_EXECUTE).is_err() {
                pmm::free_frame(frame);
                for j in 0..i {
                    release_page(base + j * 4096);
                }
                SLOTS.lock().free.push(slot);
                return None;
            }
        }
        Some(KernelStack { slot })
    }

    /// Lowest usable address (just above the guard page).
    pub fn bottom(&self) -> u64 {
        REGION_BASE + self.slot as u64 * SLOT_SIZE + 4096
    }

    /// Initial stack pointer (16-byte aligned).
    pub fn top(&self) -> u64 {
        self.bottom() + STACK_SIZE
    }
}

fn release_page(virt: u64) {
    if let Some(phys) = vmm::translate(virt) {
        vmm::unmap(virt);
        pmm::free_frame(phys & !0xfff);
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        let base = self.bottom();
        for i in 0..STACK_SIZE / 4096 {
            release_page(base + i * 4096);
        }
        SLOTS.lock().free.push(self.slot);
    }
}
