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

    /// Fill the whole canvas with a solid color.
    pub fn fill(&mut self, c: Rgb) {
        let p = self.pack(c);
        for v in self.buf.iter_mut() {
            *v = p;
        }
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

    /// Cover-fit an opaque RGB8 image over the whole canvas: scale to fill,
    /// center-crop the overflow (like CSS `background-size: cover`). Used for
    /// the desktop wallpaper so it fills any framebuffer without distortion.
    pub fn blit_cover_rgb(&mut self, rgb: &[u8], sw: usize, sh: usize) {
        if sw == 0 || sh == 0 {
            return;
        }
        let scale = (self.w as f32 / sw as f32).max(self.h as f32 / sh as f32);
        let ox = (sw as f32 * scale - self.w as f32) * 0.5;
        let oy = (sh as f32 * scale - self.h as f32) * 0.5;
        for y in 0..self.h {
            let sy = (((y as f32 + oy) / scale) as usize).min(sh - 1);
            let srow = sy * sw;
            let drow = y * self.w;
            for x in 0..self.w {
                let sx = (((x as f32 + ox) / scale) as usize).min(sw - 1);
                let i = (srow + sx) * 3;
                self.buf[drow + x] = self.pack((rgb[i], rgb[i + 1], rgb[i + 2]));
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

    /// Filled circle (used for icon details and window buttons).
    pub fn fill_circle(&mut self, cx: i32, cy: i32, r: i32, c: Rgb) {
        if r <= 0 {
            return;
        }
        let r2 = r * r;
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r2 {
                    let (x, y) = (cx + dx, cy + dy);
                    if x >= 0 && y >= 0 {
                        self.put(x as usize, y as usize, c);
                    }
                }
            }
        }
    }

    /// 2px-thick line (Bresenham). Handy for icon strokes.
    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Rgb) {
        let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
        let (sx, sy) = (if x0 < x1 { 1 } else { -1 }, if y0 < y1 { 1 } else { -1 });
        let (mut x, mut y, mut err) = (x0, y0, dx + dy);
        loop {
            for oy in 0..2 {
                for ox in 0..2 {
                    if x + ox >= 0 && y + oy >= 0 {
                        self.put((x + ox) as usize, (y + oy) as usize, c);
                    }
                }
            }
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    /// Nearest-neighbour scaled RGBA blit (for shrinking the logo to an icon).
    pub fn blit_rgba_scaled(&mut self, dx: usize, dy: usize, dw: usize, dh: usize, src: &[u8], sw: usize, sh: usize) {
        for y in 0..dh {
            for x in 0..dw {
                let sx = x * sw / dw;
                let sy = y * sh / dh;
                let i = (sy * sw + sx) * 4;
                if i + 3 < src.len() {
                    let a = src[i + 3];
                    if a > 0 {
                        self.blend(dx + x, dy + y, (src[i], src[i + 1], src[i + 2]), a);
                    }
                }
            }
        }
    }

    /// Separable box blur of a region, in place. Used for frosted-glass panels:
    /// blur the backdrop, then overlay a translucent white on top.
    pub fn box_blur(&mut self, rx: usize, ry: usize, rw: usize, rh: usize, radius: i32, passes: usize) {
        let rw = rw.min(self.w.saturating_sub(rx));
        let rh = rh.min(self.h.saturating_sub(ry));
        if rw == 0 || rh == 0 || radius <= 0 {
            return;
        }
        let mut tmp = alloc::vec![(0u8, 0u8, 0u8); rw * rh];
        for _ in 0..passes {
            // horizontal
            for j in 0..rh {
                for i in 0..rw {
                    tmp[j * rw + i] = self.unpack(self.buf[(ry + j) * self.w + rx + i]);
                }
            }
            for j in 0..rh {
                for i in 0..rw {
                    let (mut sr, mut sg, mut sb, mut n) = (0u32, 0u32, 0u32, 0u32);
                    let lo = i as i32 - radius;
                    let hi = i as i32 + radius;
                    for k in lo..=hi {
                        if k >= 0 && (k as usize) < rw {
                            let p = tmp[j * rw + k as usize];
                            sr += p.0 as u32;
                            sg += p.1 as u32;
                            sb += p.2 as u32;
                            n += 1;
                        }
                    }
                    self.buf[(ry + j) * self.w + rx + i] = self.pack(((sr / n) as u8, (sg / n) as u8, (sb / n) as u8));
                }
            }
            // vertical
            for j in 0..rh {
                for i in 0..rw {
                    tmp[j * rw + i] = self.unpack(self.buf[(ry + j) * self.w + rx + i]);
                }
            }
            for i in 0..rw {
                for j in 0..rh {
                    let (mut sr, mut sg, mut sb, mut n) = (0u32, 0u32, 0u32, 0u32);
                    let lo = j as i32 - radius;
                    let hi = j as i32 + radius;
                    for k in lo..=hi {
                        if k >= 0 && (k as usize) < rh {
                            let p = tmp[k as usize * rw + i];
                            sr += p.0 as u32;
                            sg += p.1 as u32;
                            sb += p.2 as u32;
                            n += 1;
                        }
                    }
                    self.buf[(ry + j) * self.w + rx + i] = self.pack(((sr / n) as u8, (sg / n) as u8, (sb / n) as u8));
                }
            }
        }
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
