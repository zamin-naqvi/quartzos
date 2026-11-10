//! Double-buffered software canvas for the desktop.
//!
//! Everything is drawn into a heap-backed `Vec<u32>` in the framebuffer's pixel
//! format, then `present()` copies it to the write-combining framebuffer in one
//! pass. Drawing to RAM is fast and lets us redraw the whole desktop (wallpaper,
//! windows, dock, cursor) every frame without flicker.

use alloc::vec;
use alloc::vec::Vec;

use boot_protocol::Framebuffer;
use noto_sans_mono_bitmap::{get_raster, get_raster_width, FontWeight, RasterHeight};

pub use noto_sans_mono_bitmap::{FontWeight as Weight, RasterHeight as Size};

pub type Rgb = (u8, u8, u8);

pub struct Canvas {
    buf: Vec<u32>,
    w: usize,
    h: usize,
    rs: u32,
    gs: u32,
    bs: u32,
    fb_addr: u64,
    fb_stride: usize, // u32 per scanline
}

#[inline]
fn lerp(a: u8, b: u8, t: u32) -> u8 {
    ((a as u32 * (255 - t) + b as u32 * t) / 255) as u8
}

fn isqrt(n: i32) -> i32 {
    if n <= 0 {
        return 0;
    }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

impl Canvas {
    pub fn new(fb: &Framebuffer) -> Self {
        let w = fb.width as usize;
        let h = fb.height as usize;
        Self {
            buf: vec![0u32; w * h],
            w,
            h,
            rs: fb.red_shift as u32,
            gs: fb.green_shift as u32,
            bs: fb.blue_shift as u32,
            fb_addr: fb.addr,
            fb_stride: (fb.pitch / 4) as usize,
        }
    }

    pub fn width(&self) -> usize {
        self.w
    }
    pub fn height(&self) -> usize {
        self.h
    }

    #[inline]
    fn pack(&self, c: Rgb) -> u32 {
        (c.0 as u32) << self.rs | (c.1 as u32) << self.gs | (c.2 as u32) << self.bs
    }
    #[inline]
    fn unpack(&self, w: u32) -> Rgb {
        (
            ((w >> self.rs) & 0xff) as u8,
            ((w >> self.gs) & 0xff) as u8,
            ((w >> self.bs) & 0xff) as u8,
        )
    }

    #[inline]
    pub fn put(&mut self, x: usize, y: usize, c: Rgb) {
        if x < self.w && y < self.h {
            self.buf[y * self.w + x] = self.pack(c);
        }
    }

    #[inline]
    pub fn blend(&mut self, x: usize, y: usize, c: Rgb, a: u8) {
        if x >= self.w || y >= self.h {
            return;
        }
        if a == 255 {
            self.put(x, y, c);
            return;
        }
        let i = y * self.w + x;
        let d = self.unpack(self.buf[i]);
        let mix = |s: u8, d: u8| (((s as u16 * a as u16) + (d as u16 * (255 - a as u16))) / 255) as u8;
        self.buf[i] = self.pack((mix(c.0, d.0), mix(c.1, d.1), mix(c.2, d.2)));
    }

    /// Vertical gradient filling the whole canvas.
    pub fn gradient_v(&mut self, top: Rgb, bottom: Rgb) {
        for y in 0..self.h {
            let t = (y as u32 * 255) / self.h.max(1) as u32;
            let c = self.pack((lerp(top.0, bottom.0, t), lerp(top.1, bottom.1, t), lerp(top.2, bottom.2, t)));
            let row = y * self.w;
            for x in 0..self.w {
                self.buf[row + x] = c;
            }
        }
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, c: Rgb) {
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        for yy in y..y1 {
            for xx in x..x1 {
                self.buf[yy * self.w + xx] = self.pack(c);
            }
        }
    }

    pub fn fill_rect_blend(&mut self, x: usize, y: usize, w: usize, h: usize, c: Rgb, a: u8) {
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        for yy in y..y1 {
            for xx in x..x1 {
                self.blend(xx, yy, c, a);
            }
        }
    }

    /// Rounded rectangle, alpha-blended (a translucent panel / card).
    pub fn rounded_rect_blend(&mut self, x: usize, y: usize, w: usize, h: usize, r: usize, c: Rgb, a: u8) {
        let r = r.min(w / 2).min(h / 2) as i32;
        for row in 0..h {
            let dy = if (row as i32) < r {
                r - row as i32
            } else if (row as i32) >= h as i32 - r {
                row as i32 - (h as i32 - r - 1)
            } else {
                0
            };
            let inset = if dy > 0 { r - isqrt(r * r - (r - dy) * (r - dy)) } else { 0 };
            let x0 = x + inset.max(0) as usize;
            let x1 = (x + w).saturating_sub(inset.max(0) as usize);
            for xx in x0..x1.min(self.w) {
                self.blend(xx, y + row, c, a);
            }
        }
    }

    /// Blit an RGBA8 image, alpha-compositing over the current backbuffer.
    pub fn blit_rgba(&mut self, x: usize, y: usize, w: usize, h: usize, rgba: &[u8]) {
        for row in 0..h {
            for col in 0..w {
                let i = (row * w + col) * 4;
                if i + 3 >= rgba.len() {
                    continue;
                }
                let a = rgba[i + 3];
                if a == 0 {
                    continue;
                }
                self.blend(x + col, y + row, (rgba[i], rgba[i + 1], rgba[i + 2]), a);
            }
        }
    }

    /// Draw text; returns the x pen position after the string.
    pub fn text(&mut self, s: &str, x: usize, y: usize, c: Rgb, size: RasterHeight, weight: FontWeight) -> usize {
        let adv = get_raster_width(weight, size);
        let mut pen = x;
        for ch in s.chars() {
            if let Some(g) = get_raster(ch, weight, size) {
                let gw = g.width();
                for (i, &inten) in g.pixels().iter().enumerate() {
                    if inten > 0 {
                        self.blend(pen + i % gw, y + i / gw, c, inten);
                    }
                }
            }
            pen += adv;
        }
        pen
    }

    pub fn text_width(&self, s: &str, size: RasterHeight, weight: FontWeight) -> usize {
        s.chars().count() * get_raster_width(weight, size)
    }

    /// Copy the backbuffer to the framebuffer.
    pub fn present(&self) {
        let src = self.buf.as_ptr();
        let dst = self.fb_addr as *mut u32;
        for y in 0..self.h {
            unsafe {
                core::ptr::copy_nonoverlapping(src.add(y * self.w), dst.add(y * self.fb_stride), self.w);
            }
        }
        unsafe { core::arch::asm!("sfence", options(nostack, preserves_flags)) };
    }
}
