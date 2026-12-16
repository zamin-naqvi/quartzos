//! Physical memory manager: a bitmap frame allocator.
//!
//! Built from the firmware memory map the bootloader handed us. One bit per 4
//! KiB frame (1 = used, 0 = free). The bitmap itself lives in the first usable
//! region large enough to hold it, reached through the HHDM. A "next free" hint
//! keeps single-frame allocation close to O(1) in the common case.
//!
//! Only `Usable` regions are ever handed out; the kernel image, page tables,
//! stack, boot info, and ACPI/reserved memory stay off-limits because we never
//! free them here.

use boot_protocol::{BootInfo, MemoryKind};
use crate::sync::IrqMutex;

/// Physical frame size (4 KiB).
pub const FRAME_SIZE: u64 = 4096;
/// Highest physical address reachable through the HHDM (see boot/src/paging.rs).
const HHDM_LIMIT: u64 = 4 * 1024 * 1024 * 1024;

struct Bitmap {
    /// Backing store: one bit per frame, reached via the HHDM.
    words: &'static mut [u64],
    total_frames: usize,
    used_frames: usize,
    next_hint: usize,
}

impl Bitmap {
    #[inline]
    fn test(&self, i: usize) -> bool {
        self.words[i / 64] & (1 << (i % 64)) != 0
    }
    #[inline]
    fn set(&mut self, i: usize) {
        self.words[i / 64] |= 1 << (i % 64);
    }
    #[inline]
    fn clear(&mut self, i: usize) {
        self.words[i / 64] &= !(1 << (i % 64));
    }

    fn alloc(&mut self) -> Option<u64> {
        let n = self.total_frames;
        // Search from the hint, then wrap.
        for probe in 0..n {
            let i = (self.next_hint + probe) % n;
            if !self.test(i) {
                self.set(i);
                self.used_frames += 1;
                self.next_hint = (i + 1) % n;
                return Some(i as u64 * FRAME_SIZE);
            }
        }
        None
    }

    fn alloc_contiguous(&mut self, count: usize) -> Option<u64> {
        if count == 0 {
            return None;
        }
        let n = self.total_frames;
        let mut run_start = 0usize;
        let mut run = 0usize;
        for i in 0..n {
            if self.test(i) {
                run = 0;
                run_start = i + 1;
            } else {
                run += 1;
                if run == count {
                    for j in run_start..run_start + count {
                        self.set(j);
                    }
                    self.used_frames += count;
                    return Some(run_start as u64 * FRAME_SIZE);
                }
            }
        }
        None
    }

    fn free(&mut self, phys: u64) {
        let i = (phys / FRAME_SIZE) as usize;
        debug_assert!(self.test(i), "double free of frame {i}");
        self.clear(i);
        self.used_frames -= 1;
        if i < self.next_hint {
            self.next_hint = i;
        }
    }
}

static PMM: IrqMutex<Option<Bitmap>> = IrqMutex::new(None);

/// Initialize the allocator from the boot memory map.
pub fn init(boot_info: &BootInfo) {
    let hhdm = boot_info.hhdm_offset;
    let regions = unsafe { boot_info.memory_map() };

    // Highest address contained in any usable region -> frame count.
    let mut max_addr = 0u64;
    for r in regions {
        if r.kind == MemoryKind::Usable {
            max_addr = max_addr.max(r.start + r.len);
        }
    }
    // The bootloader's HHDM only covers the low 4 GiB, and the kernel reaches
    // every frame it hands out through the HHDM. Never manage frames above it.
    let max_addr = max_addr.min(HHDM_LIMIT);
    let total_frames = (max_addr / FRAME_SIZE) as usize;
    let words_needed = total_frames.div_ceil(64);
    let bitmap_bytes = (words_needed * 8) as u64;

    // Find a usable region big enough to hold the bitmap, preferring one above
    // the low 1 MiB (which we keep reserved for AP trampolines / legacy use).
    let pick = |min_start: u64| {
        regions
            .iter()
            .find(|r| r.kind == MemoryKind::Usable && r.start >= min_start && r.len >= bitmap_bytes)
            .map(|r| r.start)
    };
    let bm_phys = pick(0x10_0000)
        .or_else(|| pick(0))
        .expect("no region large enough for the frame bitmap");

    // SAFETY: bm_phys is a usable, HHDM-mapped region of at least bitmap_bytes.
    let words: &'static mut [u64] =
        unsafe { core::slice::from_raw_parts_mut((hhdm + bm_phys) as *mut u64, words_needed) };
    // Start all-used; free the usable regions below.
    words.iter_mut().for_each(|w| *w = u64::MAX);

    let mut bitmap = Bitmap {
        words,
        total_frames,
        used_frames: total_frames,
        next_hint: 0,
    };

    for r in regions {
        if r.kind != MemoryKind::Usable {
            continue;
        }
        let first = r.start.div_ceil(FRAME_SIZE);
        let last = ((r.start + r.len).min(max_addr)) / FRAME_SIZE; // exclusive
        for i in first..last {
            let i = i as usize;
            if i < total_frames && bitmap.test(i) {
                bitmap.clear(i);
                bitmap.used_frames -= 1;
            }
        }
    }

    // Reserve the bitmap's own frames and the null frame.
    let bm_first = (bm_phys / FRAME_SIZE) as usize;
    let bm_last = ((bm_phys + bitmap_bytes).div_ceil(FRAME_SIZE)) as usize;
    for i in bm_first..bm_last {
        if !bitmap.test(i) {
            bitmap.set(i);
            bitmap.used_frames += 1;
        }
    }
    // Reserve the low 1 MiB (real-mode IVT/BIOS area and AP trampoline space).
    let low_frames = (0x10_0000 / FRAME_SIZE as usize).min(total_frames);
    for i in 0..low_frames {
        if !bitmap.test(i) {
            bitmap.set(i);
            bitmap.used_frames += 1;
        }
    }

    *PMM.lock() = Some(bitmap);
}

/// Allocate one physical frame, returning its physical address.
pub fn alloc_frame() -> Option<u64> {
    PMM.lock().as_mut().and_then(Bitmap::alloc)
}

/// Allocate `count` physically contiguous frames; returns the base address.
pub fn alloc_contiguous(count: usize) -> Option<u64> {
    PMM.lock().as_mut().and_then(|b| b.alloc_contiguous(count))
}

/// Free a physical frame previously returned by [`alloc_frame`].
pub fn free_frame(phys: u64) {
    if let Some(b) = PMM.lock().as_mut() {
        b.free(phys);
    }
}

/// (free_frames, used_frames, total_frames).
pub fn stats() -> (usize, usize, usize) {
    match PMM.lock().as_ref() {
        Some(b) => (b.total_frames - b.used_frames, b.used_frames, b.total_frames),
        None => (0, 0, 0),
    }
}

/// Count of currently free frames.
pub fn free_frames() -> usize {
    let (free, _, _) = stats();
    free
}
