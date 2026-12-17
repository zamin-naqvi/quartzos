//! On-screen boot log.
//!
//! Real PCs usually have no serial port, so until the splash starts every
//! log line (`serial_println!`) is also drawn on the framebuffer: white
//! monospace text on black. A panic or kernel fault turns it back on, so a
//! failure is always readable on screen instead of a black display.
//! No heap, no locks of its own (callers hold the serial lock).

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use boot_protocol::Framebuffer;
use noto_sans_mono_bitmap::{get_raster, get_raster_width, FontWeight, RasterHeight};

const SIZE: RasterHeight = RasterHeight::Size16;
const LINE: usize = 18;
const MARGIN: usize = 12;

static ON: AtomicBool = AtomicBool::new(false);
static ADDR: AtomicU64 = AtomicU64::new(0);
static W: AtomicUsize = AtomicUsize::new(0);
static H: AtomicUsize = AtomicUsize::new(0);
static STRIDE: AtomicUsize = AtomicUsize::new(0);
static SHIFTS: AtomicU64 = AtomicU64::new(0);
static COL: AtomicUsize = AtomicUsize::new(0);
static ROW: AtomicUsize = AtomicUsize::new(0);

/// Start drawing the log on `fb` (clears it to black).
pub fn init(fb: &Framebuffer) {
    if fb.addr == 0 || fb.width == 0 || fb.height == 0 {
        return;
    }
    ADDR.store(fb.addr, Ordering::Relaxed);
    W.store(fb.width as usize, Ordering::Relaxed);
    H.store(fb.height as usize, Ordering::Relaxed);
    STRIDE.store((fb.pitch / 4) as usize, Ordering::Relaxed);
    SHIFTS.store((fb.red_shift as u64) | (fb.green_shift as u64) << 8 | (fb.blue_shift as u64) << 16, Ordering::Relaxed);
    clear();
    ON.store(true, Ordering::Relaxed);
}

/// Stop drawing (the splash and desktop own the screen now).
pub fn disable() {
    ON.store(false, Ordering::Relaxed);
}

/// Draw again from the top of the screen (panic / kernel fault).
pub fn force() {
    if ADDR.load(Ordering::Relaxed) == 0 {
        return;
    }
    if !ON.swap(true, Ordering::Relaxed) {
        // the screen belongs to the desktop: start a clean page
        clear();
    }
}

fn pixel(r: u8, g: u8, b: u8) -> u32 {
    let s = SHIFTS.load(Ordering::Relaxed);
    (r as u32) << (s & 0xff) | (g as u32) << ((s >> 8) & 0xff) | (b as u32) << ((s >> 16) & 0xff)
}

fn clear() {
    let (a, w, h, st) = (ADDR.load(Ordering::Relaxed) as *mut u32, W.load(Ordering::Relaxed), H.load(Ordering::Relaxed), STRIDE.load(Ordering::Relaxed));
    let black = pixel(0, 0, 0);
    for y in 0..h {
        for x in 0..w {
            unsafe { a.add(y * st + x).write_volatile(black) };
        }
    }
    COL.store(0, Ordering::Relaxed);
    ROW.store(0, Ordering::Relaxed);
}

fn newline() {
    COL.store(0, Ordering::Relaxed);
    let rows = (H.load(Ordering::Relaxed).saturating_sub(MARGIN * 2)) / LINE;
    let r = ROW.load(Ordering::Relaxed) + 1;
    if r >= rows.max(1) {
        // full: start over at the top (reading back VRAM to scroll is slow)
        clear();
    } else {
        ROW.store(r, Ordering::Relaxed);
    }
}

fn draw_char(c: char) {
    let adv = get_raster_width(FontWeight::Regular, SIZE);
    let w = W.load(Ordering::Relaxed);
    if MARGIN + (COL.load(Ordering::Relaxed) + 1) * adv > w.saturating_sub(MARGIN) {
        newline();
    }
    let (a, st) = (ADDR.load(Ordering::Relaxed) as *mut u32, STRIDE.load(Ordering::Relaxed));
    let x0 = MARGIN + COL.load(Ordering::Relaxed) * adv;
    let y0 = MARGIN + ROW.load(Ordering::Relaxed) * LINE;
    let g = get_raster(c, FontWeight::Regular, SIZE).or_else(|| get_raster('?', FontWeight::Regular, SIZE));
    if let Some(g) = g {
        let gw = g.width();
        for (i, &v) in g.pixels().iter().enumerate() {
            let (x, y) = (x0 + i % gw, y0 + i / gw);
            if x < w && y < H.load(Ordering::Relaxed) {
                unsafe { a.add(y * st + x).write_volatile(pixel(v, v, v)) };
            }
        }
    }
    COL.fetch_add(1, Ordering::Relaxed);
}

/// Mirror log text (called from the serial printer).
pub fn write(s: &str) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    for c in s.chars() {
        match c {
            '\n' => newline(),
            '\r' => {}
            c => draw_char(c),
        }
    }
    unsafe { core::arch::asm!("sfence", options(nostack, preserves_flags)) };
}
