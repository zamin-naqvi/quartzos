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
    shadow: Vec<u32>, // last pixels written to the framebuffer
    w: usize,
    h: usize,
    rs: u32,
    gs: u32,
    bs: u32,
    fb_addr: u64,
    fb_stride: usize, // u32 per scanline
    /// Screen size; `w`/`h` are the (smaller) logical size when scaled.
    pw: usize,
    ph: usize,
    /// Per screen column/row: (first logical pixel, weight of the next).
    /// Empty when not scaled.
    xs: Vec<(u32, u32)>,
    ys: Vec<(u32, u32)>,
    /// The pointer: drawn straight to the framebuffer over `shadow` (what
    /// the screen shows), so it can move while a frame is still being drawn.
    cur_rgba: Vec<u8>,
    cur_size: usize,
    cur_hot: (i32, i32),
    /// Top-left of the pointer on screen, if drawn.
    cur_at: Option<(i32, i32)>,
    cur_force: bool,
}

#[inline]
fn lerp(a: u8, b: u8, t: u32) -> u8 {
    ((a as u32 * (255 - t) + b as u32 * t) / 255) as u8
}

/// Fast f32 square root (bit-hack seed + two Newton steps). Good enough for
/// anti-aliasing coverage; avoids pulling in libm for `f32::sqrt`.
#[inline]
pub fn fsqrt(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let i = x.to_bits();
    let i = 0x1fbd_1df5u32.wrapping_add(i >> 1);
    let mut y = f32::from_bits(i);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y
}

/// Anti-aliased coverage (0..1) of a rounded rect for a pixel center at
/// (`px`,`py`) within a `w`x`h` rect of corner radius `r`. Signed-distance based.
#[inline]
fn round_cov(px: f32, py: f32, w: f32, h: f32, r: f32) -> f32 {
    let hx = w * 0.5;
    let hy = h * 0.5;
    let r = r.min(hx).min(hy).max(0.0);
    let qx = (px - hx).abs() - (hx - r);
    let qy = (py - hy).abs() - (hy - r);
    let ax = qx.max(0.0);
    let ay = qy.max(0.0);
    let outside = fsqrt(ax * ax + ay * ay);
    let inside = qx.max(qy).min(0.0);
    let d = outside + inside - r; // < 0 inside
    (0.5 - d).clamp(0.0, 1.0)
}

/// Integer anti-aliased rounded-rect coverage (0..=255) for pixel (`i`,`j`)
/// inside a `w`x`h` rect with corner radius `r`. Straight regions and the
/// solid/empty parts of the corners are decided with integer math; only the
/// one-pixel ring the arc actually crosses pays for a (soft-float) sqrt. The
/// kernel target has no FPU, so this matters a lot.
#[inline]
fn corner_cov(i: i32, j: i32, w: i32, h: i32, r: i32) -> u32 {
    if i < 0 || j < 0 || i >= w || j >= h {
        return 0;
    }
    let r = r.min(w / 2).min(h / 2);
    if r <= 0 {
        return 255;
    }
    let cx = if i < r {
        r
    } else if i >= w - r {
        w - r
    } else {
        return 255;
    };
    let cy = if j < r {
        r
    } else if j >= h - r {
        h - r
    } else {
        return 255;
    };
    // distances in half-pixel units, measured from pixel centers
    let dx = 2 * i + 1 - 2 * cx;
    let dy = 2 * j + 1 - 2 * cy;
    let d2 = dx * dx + dy * dy;
    let inner = 2 * r - 1;
    let outer = 2 * r + 1;
    if d2 <= inner * inner {
        return 255;
    }
    if d2 >= outer * outer {
        return 0;
    }
    let dist = fsqrt(d2 as f32) * 0.5;
    let cov = (r as f32 + 0.5 - dist).clamp(0.0, 1.0);
    (cov * 255.0) as u32
}

/// Separable box blur over a heap RGB buffer (used by frosted panels).
/// Running sums with clamped edges: the cost does not grow with the
/// radius, and there is no divide per pixel (a fixed-point reciprocal).
fn blur_vec(buf: &mut [Rgb], w: usize, h: usize, radius: i32, passes: usize) {
    if radius <= 0 || w == 0 || h == 0 {
        return;
    }
    let r = radius as usize;
    let inv = (1u32 << 16) / (2 * r as u32 + 1);
    let n = w.max(h);
    let mut line: Vec<Rgb> = vec![(0, 0, 0); n];
    let mut out: Vec<Rgb> = vec![(0, 0, 0); n];
    let run = |line: &[Rgb], out: &mut [Rgb], len: usize| {
        let at = |i: isize| line[i.clamp(0, len as isize - 1) as usize];
        let (mut sr, mut sg, mut sb) = (0u32, 0u32, 0u32);
        for k in -(r as isize)..=(r as isize) {
            let p = at(k);
            sr += p.0 as u32;
            sg += p.1 as u32;
            sb += p.2 as u32;
        }
        for i in 0..len {
            out[i] = (((sr * inv) >> 16) as u8, ((sg * inv) >> 16) as u8, ((sb * inv) >> 16) as u8);
            let (add, sub) = (at(i as isize + r as isize + 1), at(i as isize - r as isize));
            sr = sr + add.0 as u32 - sub.0 as u32;
            sg = sg + add.1 as u32 - sub.1 as u32;
            sb = sb + add.2 as u32 - sub.2 as u32;
        }
    };
    for _ in 0..passes {
        for j in 0..h {
            line[..w].copy_from_slice(&buf[j * w..j * w + w]);
            run(&line, &mut out, w);
            buf[j * w..j * w + w].copy_from_slice(&out[..w]);
        }
        for i in 0..w {
            for j in 0..h {
                line[j] = buf[j * w + i];
            }
            run(&line, &mut out, h);
            for j in 0..h {
                buf[j * w + i] = out[j];
            }
        }
    }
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

/// App background colours (`libquartz::gui::theme` BG, SIDEBAR, and the
/// Settings page grey) that turn into window glass, as 0x00RRGGBB.
/// Blur radius for the frosted layer (Settings > Appearance > Blur).
pub static BLUR_RADIUS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(20);

pub const GLASS_KEYS: [u32; 4] = [0xFAFAFC, 0xF3F4F7, 0xF7F7F9, 0xECEDF1];

/// Blend two packed pixels: `w` = 0..=256 parts of `b` (per byte lane, so
/// the channel order doesn't matter).
#[inline]
fn lerp_px(a: u32, b: u32, w: u32) -> u32 {
    let iw = 256 - w;
    let rb = (((a & 0x00ff_00ff) * iw + (b & 0x00ff_00ff) * w) >> 8) & 0x00ff_00ff;
    let g = (((a >> 8) & 0x00ff_00ff) * iw + ((b >> 8) & 0x00ff_00ff) * w) & 0xff00_ff00;
    rb | g
}

/// Distance between two 0xRRGGBB colours (largest channel difference).
#[inline]
fn chan_dist(a: u32, b: u32) -> u32 {
    let d = |s: u32| (((a >> s) & 0xff) as i32 - ((b >> s) & 0xff) as i32).unsigned_abs();
    d(0).max(d(8)).max(d(16))
}

/// Window glass for one pixel. `p` is the app pixel (packed, `v` the same
/// as 0xRRGGBB), `t` how much of it is app background (0..=255, from the top
/// byte libquartz keeps), `b` the blurred wallpaper there and `ga` the
/// opacity of the background colour (0..=256). Plain background blends
/// straight to glass; mixed pixels (text edges, soft shadows) swap only their
/// background share for glass, so anti-aliased text gets no light halo.
#[inline]
fn glass_px(p: u32, v: u32, t: u32, b: u32, ga: u32, keys: &[u32; 4]) -> u32 {
    if t >= 255 && GLASS_KEYS.contains(&v) {
        return lerp_px(b, p, ga);
    }
    let mut best = 0;
    let mut bd = u32::MAX;
    for (i, &k) in GLASS_KEYS.iter().enumerate() {
        let d = chan_dist(k, v);
        if d < bd {
            bd = d;
            best = i;
        }
    }
    let k = keys[best];
    let wgt = ((t.min(255) * (256 - ga.min(256))) >> 8) as i32;
    let lane = |sh: u32| -> u32 {
        let pc = ((p >> sh) & 0xff) as i32;
        let d = ((b >> sh) & 0xff) as i32 - ((k >> sh) & 0xff) as i32;
        (pc + ((d * wgt) >> 8)).clamp(0, 255) as u32
    };
    lane(0) | lane(8) << 8 | lane(16) << 16
}

/// UI scale (in 1/1000) for a screen: about 800 logical rows, so a
/// 1920x1200 laptop shows the same layout as a 1280x800 one, just sharper.
fn ui_scale(pw: usize, ph: usize) -> u32 {
    // Upscaling blurs, so screens up to ~1600 rows draw at native resolution
    // (the desktop uses bigger text, dock and windows there instead). Only
    // 4K-class screens get an exact 2x.
    if ph >= 1800 && pw >= 2880 {
        2000
    } else {
        1000
    }
}

impl Canvas {
    pub fn new(fb: &Framebuffer) -> Self {
        let (pw, ph) = (fb.width as usize, fb.height as usize);
        let s = ui_scale(pw, ph) as usize;
        let (w, h) = (pw * 1000 / s, ph * 1000 / s);
        // where each screen pixel samples the logical image (bilinear)
        let map = |n: usize, l: usize| -> Vec<(u32, u32)> {
            (0..n)
                .map(|p| {
                    let pos = ((2 * p + 1) * l * 256 / (2 * n)) as i64 - 128;
                    let pos = pos.max(0) as u32;
                    ((pos >> 8).min(l as u32 - 1), pos & 255)
                })
                .collect()
        };
        Self {
            buf: vec![0u32; w * h],
            shadow: vec![0xFFFF_FFFFu32; w * h], // force a full first paint
            w,
            h,
            rs: fb.red_shift as u32,
            gs: fb.green_shift as u32,
            bs: fb.blue_shift as u32,
            fb_addr: fb.addr,
            fb_stride: (fb.pitch / 4) as usize,
            pw,
            ph,
            xs: if s != 1000 { map(pw, w) } else { Vec::new() },
            ys: if s != 1000 { map(ph, h) } else { Vec::new() },
            cur_rgba: Vec::new(),
            cur_size: 0,
            cur_hot: (0, 0),
            cur_at: None,
            cur_force: false,
        }
    }

    /// Is the UI drawn smaller and scaled up to the screen?
    fn scaled(&self) -> bool {
        !self.xs.is_empty()
    }

    /// Write the screen pixels showing logical rect [lx0, lx1) x [ly0, ly1),
    /// sampling the logical image through `px(x, y)`.
    #[inline(always)]
    fn emit<F: Fn(usize, usize) -> u32>(&self, lx0: usize, lx1: usize, ly0: usize, ly1: usize, px: F) {
        let dst = self.fb_addr as *mut u32;
        let p0 = |l: usize, n: usize, ln: usize| (l * n / ln).saturating_sub(1);
        let p1 = |l: usize, n: usize, ln: usize| ((l * n).div_ceil(ln) + 1).min(n);
        let (px0, px1) = (p0(lx0, self.pw, self.w), p1(lx1, self.pw, self.w));
        let (py0, py1) = (p0(ly0, self.ph, self.h), p1(ly1, self.ph, self.h));
        for py in py0..py1 {
            let (y0, wy) = self.ys[py];
            let y1 = (y0 as usize + 1).min(self.h - 1);
            let y0 = y0 as usize;
            let row = py * self.fb_stride;
            for p in px0..px1 {
                let (x0, wx) = self.xs[p];
                let x1 = (x0 as usize + 1).min(self.w - 1);
                let x0 = x0 as usize;
                let top = lerp_px(px(x0, y0), px(x1, y0), wx);
                let bot = lerp_px(px(x0, y1), px(x1, y1), wx);
                unsafe { *dst.add(row + p) = lerp_px(top, bot, wy) };
            }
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
    /// Draw a straight-alpha RGBA image scaled to `dw` x `dh`: averaged over
    /// the source pixels each target pixel covers when shrinking, bilinear
    /// when growing, so icons stay smooth at any size.
    pub fn blit_rgba_scaled(&mut self, dx: usize, dy: usize, dw: usize, dh: usize, src: &[u8], sw: usize, sh: usize) {
        if dw == 0 || dh == 0 || sw == 0 || sh == 0 || src.len() < sw * sh * 4 {
            return;
        }
        let px = |x: usize, y: usize| -> (u32, u32, u32, u32) {
            let i = (y.min(sh - 1) * sw + x.min(sw - 1)) * 4;
            (src[i] as u32, src[i + 1] as u32, src[i + 2] as u32, src[i + 3] as u32)
        };
        let shrink = dw < sw || dh < sh;
        for y in 0..dh {
            let ty = dy + y;
            if ty >= self.h {
                break;
            }
            for x in 0..dw {
                let tx = dx + x;
                if tx >= self.w {
                    break;
                }
                let (r, g, b, a) = if shrink {
                    let (x0, x1) = (x * sw / dw, ((x + 1) * sw).div_ceil(dw).max(x * sw / dw + 1));
                    let (y0, y1) = (y * sh / dh, ((y + 1) * sh).div_ceil(dh).max(y * sh / dh + 1));
                    let (mut r, mut g, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
                    for yy in y0..y1.min(sh) {
                        for xx in x0..x1.min(sw) {
                            let (pr, pg, pb, pa) = px(xx, yy);
                            r += pr * pa;
                            g += pg * pa;
                            b += pb * pa;
                            a += pa;
                            n += 1;
                        }
                    }
                    if a == 0 || n == 0 {
                        continue;
                    }
                    (r / a, g / a, b / a, a / n)
                } else {
                    // bilinear, sample centres aligned
                    let fx = (((2 * x + 1) * sw * 128 / dw) as i64 - 128).max(0) as usize;
                    let fy = (((2 * y + 1) * sh * 128 / dh) as i64 - 128).max(0) as usize;
                    let (x0, wx) = (fx >> 8, (fx & 255) as u32);
                    let (y0, wy) = (fy >> 8, (fy & 255) as u32);
                    let q = [px(x0, y0), px(x0 + 1, y0), px(x0, y0 + 1), px(x0 + 1, y0 + 1)];
                    let wts = [(256 - wx) * (256 - wy), wx * (256 - wy), (256 - wx) * wy, wx * wy];
                    let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
                    for k in 0..4 {
                        let wa = wts[k] * q[k].3 >> 8;
                        r += q[k].0 * wa;
                        g += q[k].1 * wa;
                        b += q[k].2 * wa;
                        a += wa;
                    }
                    if a == 0 {
                        continue;
                    }
                    (r / a, g / a, b / a, a >> 8)
                };
                if a > 0 {
                    self.blend(tx, ty, (r.min(255) as u8, g.min(255) as u8, b.min(255) as u8), a.min(255) as u8);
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

    /// Anti-aliased filled rounded rectangle, alpha-blended over the backbuffer.
    /// Only the four corner boxes pay the per-pixel distance cost; straight rows
    /// blend at full alpha, which keeps large panels cheap.
    pub fn fill_round(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: Rgb, a: u8) {
        if w <= 0 || h <= 0 {
            return;
        }
        if r <= 0 {
            self.fill_rect_blend(x.max(0) as usize, y.max(0) as usize, w as usize, h as usize, c, a);
            return;
        }
        for j in 0..h {
            let py = y + j;
            if py < 0 || py >= self.h as i32 {
                continue;
            }
            let corner_row = j < r || j >= h - r;
            for i in 0..w {
                let px = x + i;
                if px < 0 || px >= self.w as i32 {
                    continue;
                }
                let aa = if corner_row && (i < r || i >= w - r) {
                    (a as u32 * corner_cov(i, j, w, h, r) / 255) as u8
                } else {
                    a
                };
                if aa == 0 {
                    continue;
                }
                self.blend(px as usize, py as usize, c, aa);
            }
        }
    }

    /// Anti-aliased rounded-rect border of thickness `t` px (rounded to whole
    /// pixels). Visits only the border band, never the interior, and uses the
    /// integer coverage helper, so outlines cost almost nothing.
    pub fn stroke_round(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: Rgb, a: u8, t: f32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let ti = ((t + 0.5) as i32).max(1);
        let band = r.max(ti).min(w / 2 + 1).min(h / 2 + 1);
        for j in 0..h {
            let py = y + j;
            if py < 0 || py >= self.h as i32 {
                continue;
            }
            let full_row = j < band || j >= h - band;
            let mut i = 0;
            while i < w {
                // Skip the interior span. Only when there is one: for shapes
                // narrower than two bands the jump would not advance.
                if !full_row && i == band && w - band > band {
                    i = w - band;
                    continue;
                }
                let px = x + i;
                if px >= 0 && px < self.w as i32 {
                    let outer = corner_cov(i, j, w, h, r);
                    let inner = corner_cov(i - ti, j - ti, w - 2 * ti, h - 2 * ti, (r - ti).max(0));
                    let cov = outer.saturating_sub(inner);
                    let aa = (a as u32 * cov / 255) as u8;
                    if aa > 0 {
                        self.blend(px as usize, py as usize, c, aa);
                    }
                }
                i += 1;
            }
        }
    }

    /// Frosted-glass rounded panel: blur the backdrop *within the rounded mask*
    /// and composite a translucent `tint` on top, leaving the pixels outside the
    /// rounded corners untouched (no square halo). Anti-aliased edges.
    pub fn frosted(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, tint: Rgb, a: u8, blur: i32, passes: usize) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w as i32);
        let y1 = (y + h).min(self.h as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let rw = (x1 - x0) as usize;
        let rh = (y1 - y0) as usize;
        let offx = (x0 - x) as f32;
        let offy = (y0 - y) as f32;

        let mut orig = vec![(0u8, 0u8, 0u8); rw * rh];
        for j in 0..rh {
            for i in 0..rw {
                orig[j * rw + i] = self.unpack(self.buf[(y0 as usize + j) * self.w + x0 as usize + i]);
            }
        }
        let mut blurred = orig.clone();
        blur_vec(&mut blurred, rw, rh, blur, passes);

        let (wf, hf, rf) = (w as f32, h as f32, r as f32);
        let mix = |s: u8, d: u8| (((s as u16 * a as u16) + (d as u16 * (255 - a as u16))) / 255) as u8;
        for j in 0..rh {
            for i in 0..rw {
                let cov = round_cov(offx + i as f32 + 0.5, offy + j as f32 + 0.5, wf, hf, rf);
                if cov <= 0.0 {
                    continue;
                }
                let bl = blurred[j * rw + i];
                let mixed = (mix(tint.0, bl.0), mix(tint.1, bl.1), mix(tint.2, bl.2));
                let out = if cov >= 1.0 {
                    mixed
                } else {
                    let o = orig[j * rw + i];
                    let lp = |s: u8, d: u8| (s as f32 * (1.0 - cov) + d as f32 * cov) as u8;
                    (lp(o.0, mixed.0), lp(o.1, mixed.1), lp(o.2, mixed.2))
                };
                self.buf[(y0 as usize + j) * self.w + x0 as usize + i] = self.pack(out);
            }
        }
    }

    /// Precompute two full-screen packed layers from the wallpaper (done once):
    /// the cover-fit background, and a blurred copy used as the "Mica" material.
    /// Per frame we then just memcpy the background and sample the blur — no live
    /// blur, which keeps the compositor fast.
    pub fn wallpaper_layers(&self, rgb: &[u8], sw: usize, sh: usize) -> (Vec<u32>, Vec<u32>) {
        let (w, h) = (self.w, self.h);
        let mut cover = vec![(0u8, 0u8, 0u8); w * h];
        if sw > 0 && sh > 0 {
            // cover-fit with integer maps (soft-float per pixel was slow)
            let scale = (w as f32 / sw as f32).max(h as f32 / sh as f32);
            let ox = (sw as f32 * scale - w as f32) * 0.5;
            let oy = (sh as f32 * scale - h as f32) * 0.5;
            let xs: Vec<usize> = (0..w).map(|x| (((x as f32 + ox) / scale) as usize).min(sw - 1) * 3).collect();
            for y in 0..h {
                let sy = (((y as f32 + oy) / scale) as usize).min(sh - 1);
                let src = &rgb[sy * sw * 3..];
                let dst = &mut cover[y * w..y * w + w];
                for (d, &sx) in dst.iter_mut().zip(xs.iter()) {
                    *d = (src[sx], src[sx + 1], src[sx + 2]);
                }
            }
        }
        let bg: Vec<u32> = cover.iter().map(|&c| self.pack(c)).collect();
        let mut blurred = cover;
        let radius = BLUR_RADIUS.load(core::sync::atomic::Ordering::Relaxed) as i32;
        if radius > 0 {
            blur_vec(&mut blurred, w, h, radius, 3);
        }
        let blur: Vec<u32> = blurred.iter().map(|&c| self.pack(c)).collect();
        (bg, blur)
    }

    /// Anti-aliased line segment with round caps, `width` px thick, in
    /// 1/16-pixel fixed point coordinates. Integer-only (the kernel is
    /// soft-float); meant for small glyphs such as window controls.
    pub fn aa_line16(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, width16: i32, c: Rgb, a: u8) {
        let hw = width16 / 2;
        let minx = (x0.min(x1) - hw - 16) >> 4;
        let maxx = (x0.max(x1) + hw + 16) >> 4;
        let miny = (y0.min(y1) - hw - 16) >> 4;
        let maxy = (y0.max(y1) + hw + 16) >> 4;
        let (dx, dy) = ((x1 - x0) as i64, (y1 - y0) as i64);
        let len2 = (dx * dx + dy * dy).max(1);
        for py in miny..=maxy {
            if py < 0 || py >= self.h as i32 {
                continue;
            }
            for px in minx..=maxx {
                if px < 0 || px >= self.w as i32 {
                    continue;
                }
                // pixel centre, 1/16 px
                let (cx, cy) = ((px << 4) + 8, (py << 4) + 8);
                let t = (((cx - x0) as i64 * dx + (cy - y0) as i64 * dy) * 1024 / len2).clamp(0, 1024);
                let qx = x0 as i64 + dx * t / 1024;
                let qy = y0 as i64 + dy * t / 1024;
                let (ex, ey) = (cx as i64 - qx, cy as i64 - qy);
                let d = isqrt((ex * ex + ey * ey).min(i32::MAX as i64) as i32);
                // coverage falls off over one pixel (16 units) at the edge
                let cov = (hw + 8 - d).clamp(0, 16);
                if cov > 0 {
                    self.blend(px as usize, py as usize, c, (a as i32 * cov / 16) as u8);
                }
            }
        }
    }

    /// Night light: warm the whole frame by cutting blue (and a little
    /// green). `warmth` is 0..=255.
    pub fn warm(&mut self, warmth: u32) {
        if warmth == 0 {
            return;
        }
        let g_keep = 255 - warmth * 22 / 100;
        let b_keep = 255 - warmth * 58 / 100;
        let (rs, gs, bs) = (self.rs, self.gs, self.bs);
        for p in self.buf.iter_mut() {
            let v = *p;
            let g = ((v >> gs) & 0xff) * g_keep / 255;
            let b = ((v >> bs) & 0xff) * b_keep / 255;
            *p = (v & (0xff << rs)) | g << gs | b << bs;
        }
    }

    /// Copy a full-screen packed layer moved down by `dy` rows (negative =
    /// up); rows it doesn't cover are left as they are.
    pub fn blit_cached_shifted(&mut self, buf: &[u32], dy: i32) {
        let (w, h) = (self.w, self.h as i32);
        if buf.len() < w * self.h {
            return;
        }
        for y in dy.max(0)..(h + dy).min(h) {
            let (d, s) = (y as usize * w, (y - dy) as usize * w);
            self.buf[d..d + w].copy_from_slice(&buf[s..s + w]);
        }
    }

    /// A copy of the backbuffer (to cache a composed layer).
    pub fn snapshot(&self) -> Vec<u32> {
        self.buf.clone()
    }

    /// Copy a precomputed full-screen packed layer into the backbuffer.
    pub fn blit_cached(&mut self, buf: &[u32]) {
        let n = (self.w * self.h).min(buf.len());
        self.buf[..n].copy_from_slice(&buf[..n]);
    }

    /// Mica-style rounded panel: sample the precomputed blurred wallpaper within
    /// the rounded mask and composite a translucent `tint` on top. Cheap (no live
    /// blur); anti-aliased edges; pixels outside the corners are left as-is.
    pub fn mica(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, blur: &[u32], tint: Rgb, a: u8) {
        if w <= 0 || h <= 0 {
            return;
        }
        let tp = self.pack(tint);
        let aw = a as u32 + (a as u32 >> 7); // 0..=256
        let x0 = x.max(0);
        let x1 = (x + w).min(self.w as i32);
        for j in 0..h {
            let py = y + j;
            if py < 0 || py >= self.h as i32 {
                continue;
            }
            let corner_row = r > 0 && (j < r || j >= h - r);
            let row = py as usize * self.w;
            for px in x0..x1 {
                let i = px - x;
                let cov: u32 = if corner_row && (i < r || i >= w - r) { corner_cov(i, j, w, h, r) } else { 255 };
                if cov == 0 {
                    continue;
                }
                let idx = row + px as usize;
                let mixed = lerp_px(blur[idx], tp, aw);
                self.buf[idx] = if cov >= 255 { mixed } else { lerp_px(self.buf[idx], mixed, cov + (cov >> 7)) };
            }
        }
    }

    /// Like `fill_round`, but skips every pixel inside `hole` (x, y, w, h).
    /// Used for drop shadows: the window covers the hole anyway, so blending
    /// there is wasted work.
    pub fn fill_round_ring(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: Rgb, a: u8, hole: (i32, i32, i32, i32)) {
        if w <= 0 || h <= 0 {
            return;
        }
        let (hx0, hy0, hx1, hy1) = (hole.0, hole.1, hole.0 + hole.2, hole.1 + hole.3);
        for j in 0..h {
            let py = y + j;
            if py < 0 || py >= self.h as i32 {
                continue;
            }
            let in_hole_rows = py >= hy0 && py < hy1;
            let corner_row = r > 0 && (j < r || j >= h - r);
            let mut i = 0;
            while i < w {
                let px = x + i;
                if in_hole_rows && px >= hx0 && px < hx1 {
                    i += hx1 - px; // jump over the hole span
                    continue;
                }
                if px >= 0 && px < self.w as i32 {
                    let aa = if corner_row && (i < r || i >= w - r) {
                        (a as u32 * corner_cov(i, j, w, h, r) / 255) as u8
                    } else {
                        a
                    };
                    if aa > 0 {
                        self.blend(px as usize, py as usize, c, aa);
                    }
                }
                i += 1;
            }
        }
    }

    /// Composite a program's window buffer (shared memory: `bw`x`bh` pixels of
    /// 0x00RRGGBB, row-major, spread over 4 KiB `frames`) into the rect
    /// (x, y, w, h), scaling nearest-neighbour if the sizes differ (window
    /// animations). The bottom `radius` rows are clipped to rounded corners.
    /// With `glass` = (blurred wallpaper, opacity 0..=256), pixels in the
    /// app's background colours ([`GLASS_KEYS`]) show the blur through them.
    pub fn blit_shm(&mut self, x: i32, y: i32, w: i32, h: i32, frames: &[u64], bw: u32, bh: u32, radius: i32, glass: Option<(&[u32], u32)>, fade: u32) {
        if w <= 0 || h <= 0 || bw == 0 || bh == 0 {
            return;
        }
        let native = self.rs == 16 && self.gs == 8 && self.bs == 0;
        let scaled = w as u32 != bw || h as u32 != bh;
        let xmap: Vec<u32> = if scaled { (0..w).map(|i| (i as u64 * bw as u64 / w as u64) as u32).collect() } else { Vec::new() };
        let keys = GLASS_KEYS.map(|k| if native { k } else { self.pack(((k >> 16) as u8, (k >> 8) as u8, k as u8)) });
        let nframes = frames.len();
        let cx0 = (-x).max(0);
        let cx1 = (self.w as i32 - x).min(w);
        for j in 0..h {
            if j & 63 == 0 {
                self.pump_cursor();
            }
            let py = y + j;
            if py < 0 || py >= self.h as i32 {
                continue;
            }
            let sy = if scaled { (j as u64 * bh as u64 / h as u64) as usize } else { j as usize };
            // rounded bottom corners: horizontal inset for this row
            let from_bottom = h - 1 - j;
            let inset = if from_bottom < radius {
                let dy = radius - from_bottom;
                let r2 = radius * radius;
                let mut k = 0;
                while k < radius && (radius - k) * (radius - k) + dy * dy > r2 {
                    k += 1;
                }
                k
            } else {
                0
            };
            let row = py as usize * self.w;
            let srow = sy * bw as usize;
            for i in cx0.max(inset)..cx1.min(w - inset) {
                let sx = if scaled { xmap[i as usize] as usize } else { i as usize };
                let idx = srow + sx;
                let fi = idx >> 10;
                if fi >= nframes {
                    break;
                }
                let raw = unsafe { (crate::vmm::phys_to_virt(frames[fi]) as *const u32).add(idx & 1023).read() };
                let v = raw & 0x00ff_ffff;
                let p = if native { v } else { self.pack(((v >> 16) as u8, (v >> 8) as u8, v as u8)) };
                let o = row + (x + i) as usize;
                let out = match glass {
                    Some((blur, ga)) if raw >> 24 != 0 => glass_px(p, v, raw >> 24, blur[o], ga, &keys),
                    _ => p,
                };
                let d = &mut self.buf[o];
                *d = if fade >= 256 { out } else { lerp_px(*d, out, fade) };
            }
        }
    }

    /// Genie effect: draw a window (title strip + its shared-memory content)
    /// warped from `from` toward the dock icon `to`; `t` 0 = window, 1 = icon.
    /// Rows nearest the icon narrow first, the rest pour in behind them.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_shm_genie(&mut self, frames: &[u64], bw: u32, bh: u32, title_h: i32, title_col: Rgb, from: (i32, i32, i32, i32), to: (i32, i32, i32, i32), t: f32) {
        let (fx, fy, fw, fh) = from;
        let (tx, ty, tw, th) = to;
        if fw <= 0 || fh <= 0 || bw == 0 || bh == 0 {
            return;
        }
        let native = self.rs == 16 && self.gs == 8 && self.bs == 0;
        let read = |idx: usize| -> u32 {
            let f = frames[idx / 1024];
            unsafe { (crate::vmm::phys_to_virt(f) as *const u32).add(idx % 1024).read() }
        };
        let sm = |v: f32| v * v * (3.0 - 2.0 * v);
        let down = ty >= fy;
        let tc = self.pack(title_col);
        let mut prev: Option<i32> = None;
        for j in 0..fh {
            let v = j as f32 / fh as f32;
            let lead = if down { v } else { 1.0 - v };
            let k = sm((t * 1.7 - (1.0 - lead) * 0.7).clamp(0.0, 1.0));
            let ym = sm((t * 1.25 - (1.0 - lead) * 0.25).clamp(0.0, 1.0));
            let left = fx as f32 + (tx - fx) as f32 * k;
            let right = (fx + fw) as f32 + ((tx + tw) - (fx + fw)) as f32 * k;
            let src_y = fy as f32 + j as f32;
            let y = (src_y + (ty as f32 + v * th as f32 - src_y) * ym) as i32;
            let (mut l, mut r) = (left as i32, right as i32);
            if r <= l {
                continue;
            }
            // rounded corners that shrink with the window
            let rad = (11 * (r - l) / fw.max(1)).clamp(2, 11);
            let edge = j.min(fh - 1 - j);
            if edge < rad {
                let dy = (rad - edge) as f32 - 0.5;
                let q = ((rad * rad) as f32 - dy * dy).max(0.0);
                let mut root = q.max(1.0);
                for _ in 0..6 {
                    root = 0.5 * (root + q / root);
                }
                let inset = rad as f32 - if q == 0.0 { 0.0 } else { root };
                l += inset as i32;
                r -= inset as i32;
                if r <= l {
                    continue;
                }
            }
            let (y0, y1) = match prev {
                Some(p) if p < y => (p + 1, y),
                Some(p) if p > y => (y, p - 1),
                _ => (y, y),
            };
            prev = Some(y);
            let sy = if j < title_h { 0 } else { (((j - title_h) as i64 * bh as i64) / (fh - title_h).max(1) as i64).min(bh as i64 - 1) as usize };
            for yy in y0..=y1 {
                if yy < 0 || yy >= self.h as i32 {
                    continue;
                }
                // a soft shadow at both sides
                for s in 1..=10i32 {
                    let a = (34 - s * 3).max(0) as u8;
                    for x in [l - s, r - 1 + s] {
                        if x >= 0 && x < self.w as i32 {
                            self.blend(x as usize, yy as usize, (0, 0, 0), a);
                        }
                    }
                }
                let row = yy as usize * self.w;
                for x in l.max(0)..r.min(self.w as i32) {
                    let p = if j < title_h {
                        tc
                    } else {
                        let sx = (((x - l) as i64 * bw as i64) / (r - l) as i64).min(bw as i64 - 1) as usize;
                        let v = read(sy * bw as usize + sx) & 0x00ff_ffff;
                        if native {
                            v
                        } else {
                            self.pack(((v >> 16) as u8, (v >> 8) as u8, v as u8))
                        }
                    };
                    self.buf[row + x as usize] = p;
                }
            }
        }
    }

    /// Copy the top-left `w` x `h` pixels of a `bw`-wide shared-memory
    /// buffer at 1:1 (no scaling), e.g. while a window is being resized.
    pub fn blit_shm_crop(&mut self, x: i32, y: i32, w: i32, h: i32, frames: &[u64], bw: u32, bh: u32) {
        let native = self.rs == 16 && self.gs == 8 && self.bs == 0;
        let (w, h) = (w.min(bw as i32), h.min(bh as i32));
        for j in 0..h.max(0) {
            let py = y + j;
            if py < 0 || py >= self.h as i32 {
                continue;
            }
            let row = py as usize * self.w;
            for i in 0..w.max(0) {
                let px = x + i;
                if px < 0 || px >= self.w as i32 {
                    continue;
                }
                let idx = j as usize * bw as usize + i as usize;
                let f = frames[idx / 1024];
                let v = unsafe { (crate::vmm::phys_to_virt(f) as *const u32).add(idx % 1024).read() } & 0x00ff_ffff;
                self.buf[row + px as usize] = if native { v } else { self.pack(((v >> 16) as u8, (v >> 8) as u8, v as u8)) };
            }
        }
    }

    /// Copy only a sub-rectangle of the backbuffer to the framebuffer.
    /// Used to restore clean UI under the moving cursor (damage repaint).
    pub fn present_region(&self, x: i32, y: i32, w: i32, h: i32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w as i32);
        let y1 = (y + h).min(self.h as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        if self.scaled() {
            let w = self.w;
            self.emit(x0 as usize, x1 as usize, y0 as usize, y1 as usize, |x, y| self.shadow[y * w + x]);
            unsafe { core::arch::asm!("sfence", options(nostack, preserves_flags)) };
            return;
        }
        let dst = self.fb_addr as *mut u32;
        let cols = (x1 - x0) as usize;
        for yy in y0..y1 {
            let src_off = yy as usize * self.w + x0 as usize;
            let dst_off = yy as usize * self.fb_stride + x0 as usize;
            unsafe {
                core::ptr::copy_nonoverlapping(self.shadow.as_ptr().add(src_off), dst.add(dst_off), cols);
            }
        }
        unsafe { core::arch::asm!("sfence", options(nostack, preserves_flags)) };
    }

    /// Composite a straight-alpha RGBA `sprite` over the backbuffer and write the
    /// result straight to the framebuffer (only the sprite's box). The backbuffer
    /// itself is left untouched, so it stays a clean UI layer for the next repaint.
    pub fn present_overlay(&self, x: i32, y: i32, sprite: &[u8], sw: usize, sh: usize) {
        if self.scaled() {
            let x0 = x.max(0) as usize;
            let y0 = y.max(0) as usize;
            let x1 = ((x + sw as i32).max(0) as usize).min(self.w);
            let y1 = ((y + sh as i32).max(0) as usize).min(self.h);
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            let w = self.w;
            let px = |lx: usize, ly: usize| -> u32 {
                let base = self.shadow[ly * w + lx];
                let (sx, sy) = (lx as i32 - x, ly as i32 - y);
                if sx < 0 || sy < 0 || sx >= sw as i32 || sy >= sh as i32 {
                    return base;
                }
                let si = (sy as usize * sw + sx as usize) * 4;
                let a = sprite[si + 3] as u32;
                if a == 0 {
                    return base;
                }
                let s = self.pack((sprite[si], sprite[si + 1], sprite[si + 2]));
                lerp_px(base, s, a + (a >> 7))
            };
            self.emit(x0, x1, y0, y1, px);
            unsafe { core::arch::asm!("sfence", options(nostack, preserves_flags)) };
            return;
        }
        let dst = self.fb_addr as *mut u32;
        for row in 0..sh as i32 {
            let py = y + row;
            if py < 0 || py >= self.h as i32 {
                continue;
            }
            for col in 0..sw as i32 {
                let px = x + col;
                if px < 0 || px >= self.w as i32 {
                    continue;
                }
                let si = (row as usize * sw + col as usize) * 4;
                let a = sprite[si + 3];
                if a == 0 {
                    continue;
                }
                let out = if a == 255 {
                    (sprite[si], sprite[si + 1], sprite[si + 2])
                } else {
                    let base = self.unpack(self.shadow[py as usize * self.w + px as usize]);
                    let m = |s: u8, d: u8| (((s as u16 * a as u16) + (d as u16 * (255 - a as u16))) / 255) as u8;
                    (m(sprite[si], base.0), m(sprite[si + 1], base.1), m(sprite[si + 2], base.2))
                };
                unsafe { *dst.add(py as usize * self.fb_stride + px as usize) = self.pack(out) };
            }
        }
        unsafe { core::arch::asm!("sfence", options(nostack, preserves_flags)) };
    }

    /// Copy the backbuffer to the framebuffer.
    pub fn present(&mut self) {
        if self.scaled() {
            self.shadow.copy_from_slice(&self.buf);
            self.present_region(0, 0, self.w as i32, self.h as i32);
            return;
        }
        self.shadow.copy_from_slice(&self.buf);
        let src = self.buf.as_ptr();
        let dst = self.fb_addr as *mut u32;
        for y in 0..self.h {
            unsafe {
                core::ptr::copy_nonoverlapping(src.add(y * self.w), dst.add(y * self.fb_stride), self.w);
            }
        }
        unsafe { core::arch::asm!("sfence", options(nostack, preserves_flags)) };
    }

    /// Use this sprite (straight-alpha RGBA, `size` x `size`) for the pointer.
    pub fn set_cursor_sprite(&mut self, rgba: &[u8], size: usize, hot: (i32, i32)) {
        self.cur_rgba.clear();
        self.cur_rgba.extend_from_slice(rgba);
        self.cur_size = size;
        self.cur_hot = hot;
        self.cur_force = true;
    }

    /// Move the pointer to where the mouse is now: restore the screen under
    /// its old spot and draw it at the new one. Cheap when it hasn't moved,
    /// so drawing code calls it often; the pointer then keeps up with the
    /// hand even while a heavy frame is being composed.
    pub fn pump_cursor(&mut self) {
        if self.cur_rgba.is_empty() {
            return;
        }
        let (mx, my) = crate::mouse::position();
        let at = (mx - self.cur_hot.0, my - self.cur_hot.1);
        if self.cur_at == Some(at) && !self.cur_force {
            return;
        }
        let s = self.cur_size as i32;
        if let Some((ox, oy)) = self.cur_at {
            self.present_region(ox, oy, s, s);
        }
        self.cur_force = false;
        let spr = core::mem::take(&mut self.cur_rgba);
        self.present_overlay(at.0, at.1, &spr, self.cur_size, self.cur_size);
        self.cur_rgba = spr;
        self.cur_at = Some(at);
    }

    /// After a present: the pointer may have been painted over; draw it again.
    pub fn cursor_after_present(&mut self) {
        self.cur_force = true;
        self.pump_cursor();
    }

    /// Present only the pixels that changed since the last present. Diffs the
    /// backbuffer against a shadow of what's on screen and writes just the
    /// changed span of each row. This keeps framebuffer traffic (the slow path
    /// in a VM) proportional to what actually moved, not the whole screen.
    pub fn present_diff(&mut self) {
        if self.scaled() {
            self.present_diff_scaled();
            return;
        }
        let dst = self.fb_addr as *mut u32;
        for y in 0..self.h {
            let row = y * self.w;
            let mut lo = usize::MAX;
            let mut hi = 0usize;
            for x in 0..self.w {
                if self.buf[row + x] != self.shadow[row + x] {
                    if lo == usize::MAX {
                        lo = x;
                    }
                    hi = x;
                }
            }
            if lo != usize::MAX {
                let n = hi - lo + 1;
                let drow = y * self.fb_stride + lo;
                unsafe {
                    core::ptr::copy_nonoverlapping(self.buf.as_ptr().add(row + lo), dst.add(drow), n);
                }
                self.shadow[row + lo..=row + hi].copy_from_slice(&self.buf[row + lo..=row + hi]);
            }
        }
        unsafe { core::arch::asm!("sfence", options(nostack, preserves_flags)) };
    }

    /// `present_diff` for a scaled UI: find each logical row's changed span,
    /// then redraw the screen pixels those spans touch.
    fn present_diff_scaled(&mut self) {
        let w = self.w;
        let mut spans: Vec<(usize, usize)> = vec![(usize::MAX, 0); self.h];
        let mut any = false;
        for (y, span) in spans.iter_mut().enumerate() {
            let row = y * w;
            let (b, s) = (&self.buf[row..row + w], &mut self.shadow[row..row + w]);
            if b == &s[..] {
                continue;
            }
            let lo = (0..w).find(|&x| b[x] != s[x]).unwrap_or(0);
            let hi = (lo..w).rev().find(|&x| b[x] != s[x]).unwrap_or(lo);
            s[lo..=hi].copy_from_slice(&b[lo..=hi]);
            *span = (lo, hi);
            any = true;
        }
        if !any {
            return;
        }
        // merge runs of changed rows that share a column range
        let mut y = 0;
        while y < self.h {
            if spans[y].0 == usize::MAX {
                y += 1;
                continue;
            }
            let (mut lo, mut hi) = spans[y];
            let start = y;
            while y + 1 < self.h && spans[y + 1].0 != usize::MAX {
                y += 1;
                lo = lo.min(spans[y].0);
                hi = hi.max(spans[y].1);
            }
            let buf = &self.buf;
            self.emit(lo, hi + 1, start, y + 1, |x, yy| buf[yy * w + x]);
            y += 1;
        }
        unsafe { core::arch::asm!("sfence", options(nostack, preserves_flags)) };
    }
}
