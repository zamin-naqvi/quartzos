//! `libquartz::gui`: windows and drawing for QuartzOS apps.
//!
//! * [`Window`] connects to the desktop's window service (`quartz.window`),
//!   shares a pixel buffer with it, and delivers input as [`Event`]s.
//! * [`Canvas`] draws into that buffer: rectangles with anti-aliased rounded
//!   corners, text (Inter), Phosphor icons. All integer math — user programs
//!   are built soft-float, so floating point is slow.
//! * [`Ui`] is a small immediate-mode widget layer (buttons, toggles,
//!   sliders, list rows, text fields) on top of the canvas.
//! * [`Tween`] animates values; it honours the desktop's "animations" and
//!   "shared-element transitions" settings.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use quartz_abi::win::{self, Settings};
use quartz_abi::{Error, WAIT_FOREVER};

use crate::ipc::{self, Channel, Shm};
use crate::sys::Result;

pub type Rgb = u32; // 0x00RRGGBB

pub const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    (r as u32) << 16 | (g as u32) << 8 | b as u32
}

/// The QuartzOS light palette (matches the desktop).
pub mod theme {
    use super::{rgb, Rgb};
    pub const BG: Rgb = rgb(250, 250, 252);
    pub const SIDEBAR: Rgb = rgb(243, 244, 247);
    pub const CARD: Rgb = rgb(255, 255, 255);
    pub const INK: Rgb = rgb(28, 28, 32);
    pub const SUBINK: Rgb = rgb(92, 94, 102);
    pub const DIM: Rgb = rgb(140, 142, 150);
    pub const BORDER: Rgb = rgb(222, 224, 230);
    pub const HOVER: Rgb = rgb(234, 236, 241);
    pub const PRESS: Rgb = rgb(224, 227, 233);
    pub const TRACK: Rgb = rgb(222, 224, 230);
    pub const GREEN: Rgb = rgb(48, 199, 136);
    pub const RED: Rgb = rgb(255, 69, 58);
    pub const WHITE: Rgb = rgb(255, 255, 255);
}

// ------------------------------------------------------------------ assets

pub(crate) struct FaceData {
    px: i32,
    line_height: i32,
    meta: &'static [u8],
    atlas: &'static [u8],
}

pub(crate) struct IconGlyph {
    px: i32,
    w: u16,
    h: u16,
    cov: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/gui_assets.rs"));

/// Sizes from 36 px up use the display faces (40, 56; Regular), which only
/// contain digits, `. , : - + = % ( ) e`, `× ÷ −` and space.
fn face(size: i32, bold: bool) -> &'static FaceData {
    use core::sync::atomic::Ordering::Relaxed;
    if size >= 36 {
        let mut best = &DISPLAY[0];
        for f in DISPLAY {
            if (f.px - size).abs() < (best.px - size).abs() {
                best = f;
            }
        }
        return best;
    }
    let set = if bold || BOLD_TEXT.load(Relaxed) { BOLD } else { REGULAR };
    let mut best = 0;
    for (i, f) in set.iter().enumerate() {
        if (f.px - size).abs() < (set[best].px - size).abs() {
            best = i;
        }
    }
    // The text-size setting moves every UI size by whole baked steps.
    let step = TEXT_STEP.load(Relaxed);
    let i = (best as i32 + step).clamp(0, set.len() as i32 - 1) as usize;
    &set[i]
}

/// Text size offset in baked-size steps (-1 small .. +2 larger) and the
/// "bold text" preference, from the desktop settings.
static TEXT_STEP: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
static BOLD_TEXT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn apply_text_prefs(s: &Settings) {
    use core::sync::atomic::Ordering::Relaxed;
    TEXT_STEP.store(s.text_size.min(3) as i32 - 1, Relaxed);
    BOLD_TEXT.store(s.bold_text, Relaxed);
}

struct Glyph {
    off: usize,
    w: i32,
    h: i32,
    adv: i32,
    xmin: i32,
    top: i32,
}

fn glyph(f: &FaceData, ch: char) -> Option<Glyph> {
    let c = ch as u32;
    let idx = if (0x20..=0x7e).contains(&c) {
        (c - 0x20) as usize
    } else if c == 0 {
        return None;
    } else if let Some(k) = EXTRA_CHARS.chars().position(|e| e == ch) {
        95 + k
    } else {
        (b'?' - 0x20) as usize
    };
    let i = idx * 14;
    let b = f.meta;
    let r16 = |o: usize| i16::from_le_bytes([b[o], b[o + 1]]) as i32;
    Some(Glyph {
        off: u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize,
        w: u16::from_le_bytes([b[i + 4], b[i + 5]]) as i32,
        h: u16::from_le_bytes([b[i + 6], b[i + 7]]) as i32,
        adv: r16(i + 8),
        xmin: r16(i + 10),
        top: r16(i + 12),
    })
}

/// Width of `s` in pixels.
pub fn text_width(s: &str, size: i32, bold: bool) -> i32 {
    let f = face(size, bold);
    s.chars().filter_map(|c| glyph(f, c)).map(|g| g.adv).sum()
}

pub fn line_height(size: i32) -> i32 {
    face(size, false).line_height
}

/// Shorten `s` with "..." so it fits in `max` pixels.
pub fn ellipsize(s: &str, size: i32, bold: bool, max: i32) -> String {
    if text_width(s, size, bold) <= max {
        return String::from(s);
    }
    let mut out = String::new();
    let dots = text_width("...", size, bold);
    for c in s.chars() {
        let mut t = out.clone();
        t.push(c);
        if text_width(&t, size, bold) + dots > max {
            break;
        }
        out = t;
    }
    out.push_str("...");
    out
}

// ------------------------------------------------------------------ canvas

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    pub fn inset(&self, d: i32) -> Rect {
        Rect::new(self.x + d, self.y + d, self.w - 2 * d, self.h - 2 * d)
    }
    /// Linear interpolation, `t` in 0..=1000.
    pub fn lerp(a: Rect, b: Rect, t: i32) -> Rect {
        let l = |p: i32, q: i32| p + (q - p) * t / 1000;
        Rect::new(l(a.x, b.x), l(a.y, b.y), l(a.w, b.w), l(a.h, b.h))
    }
}

fn isqrt(n: u32) -> u32 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

fn isqrt64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

/// sin(i * 6 degrees) * 10000 for i in 0..=15 (a quarter turn in 60ths).
const SIN60: [i32; 16] = [0, 1045, 2079, 3090, 4067, 5000, 5878, 6691, 7431, 8090, 8660, 9135, 9511, 9781, 9945, 10000];

/// Direction of position `i` of 60 around a dial, clockwise from 12
/// o'clock, as (x, y) * 10000 in screen coordinates (y grows downwards).
pub fn dial(i: i32) -> (i32, i32) {
    let i = i.rem_euclid(60);
    let s = |k: i32| -> i32 {
        let k = k.rem_euclid(60);
        match k {
            0..=15 => SIN60[k as usize],
            16..=30 => SIN60[(30 - k) as usize],
            31..=45 => -SIN60[(k - 30) as usize],
            _ => -SIN60[(60 - k) as usize],
        }
    };
    (s(i), -s(i + 15))
}

/// Like [`dial`] with sub-steps: `pos` in 1/`div` of a 60th.
pub fn dial_fine(pos: i32, div: i32) -> (i32, i32) {
    let div = div.max(1);
    let i = pos.div_euclid(div);
    let f = pos.rem_euclid(div);
    let (ax, ay) = dial(i);
    let (bx, by) = dial(i + 1);
    // Linear interpolation between neighbouring 6-degree steps is within
    // 0.2 % of the true direction: invisible at clock-hand lengths.
    (ax + (bx - ax) * f / div, ay + (by - ay) * f / div)
}

/// Window background colours the desktop may turn into frosted glass (its
/// `gfx::GLASS_KEYS`): BG, SIDEBAR, and two page greys.
#[inline]
pub fn is_glass_bg(c: Rgb) -> bool {
    matches!(c & 0x00ff_ffff, 0xFAFAFC | 0xF3F4F7 | 0xF7F7F9 | 0xECEDF1)
}

/// A colour as stored in the window buffer: the top byte says how much of
/// the pixel is window background (255 for the glass colours, 0 for
/// everything else). Blending keeps it in proportion, so the desktop can
/// swap exactly the background share of an anti-aliased text pixel for
/// glass, without halos.
#[inline]
fn tagged(c: Rgb) -> u32 {
    let c = c & 0x00ff_ffff;
    if is_glass_bg(c) {
        c | 0xff00_0000
    } else {
        c
    }
}

#[inline]
fn mix(dst: u32, src: u32, a: u32) -> u32 {
    let src = tagged(src);
    if a >= 255 {
        return src;
    }
    let ch = |s: u32| -> u32 {
        let d = (dst >> s) & 0xff;
        let c = (src >> s) & 0xff;
        (c * a + d * (255 - a)) / 255
    };
    ch(24) << 24 | ch(16) << 16 | ch(8) << 8 | ch(0)
}

/// Rounded-rect coverage (0..=255) for pixel (i, j) in a w x h box, radius r.
fn corner_cov(i: i32, j: i32, w: i32, h: i32, r: i32) -> u32 {
    let r = r.min(w / 2).min(h / 2);
    if r <= 0 {
        return 255;
    }
    let cx = if i < r { r } else if i >= w - r { w - r } else { return 255 };
    let cy = if j < r { r } else if j >= h - r { h - r } else { return 255 };
    // distances in 1/16 px from the corner centre to the pixel centre
    let dx = (2 * i + 1 - 2 * cx) * 8;
    let dy = (2 * j + 1 - 2 * cy) * 8;
    let d = isqrt((dx * dx + dy * dy) as u32) as i32; // 1/16 px
    let edge = r * 16;
    let cov = (edge + 8 - d).clamp(0, 16);
    (cov * 255 / 16) as u32
}

pub struct Canvas<'a> {
    pub px: &'a mut [u32],
    pub w: i32,
    pub h: i32,
    /// Drawing is clipped to this rect.
    pub clip: Rect,
}

impl<'a> Canvas<'a> {
    pub fn new(px: &'a mut [u32], w: i32, h: i32) -> Self {
        Canvas { px, w, h, clip: Rect::new(0, 0, w, h) }
    }

    #[inline]
    fn put(&mut self, x: i32, y: i32, c: Rgb, a: u32) {
        let cl = self.clip;
        if x < cl.x || y < cl.y || x >= cl.x + cl.w || y >= cl.y + cl.h || x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let i = (y * self.w + x) as usize;
        self.px[i] = mix(self.px[i], c, a);
    }

    pub fn clear(&mut self, c: Rgb) {
        let c = tagged(c);
        self.px.iter_mut().for_each(|p| *p = c);
    }

    pub fn fill(&mut self, r: Rect, c: Rgb) {
        self.fill_a(r, c, 255);
    }

    pub fn fill_a(&mut self, r: Rect, c: Rgb, a: u32) {
        let cl = self.clip;
        let x0 = r.x.max(cl.x).max(0);
        let y0 = r.y.max(cl.y).max(0);
        let x1 = (r.x + r.w).min(cl.x + cl.w).min(self.w);
        let y1 = (r.y + r.h).min(cl.y + cl.h).min(self.h);
        for y in y0..y1 {
            let row = (y * self.w) as usize;
            for x in x0..x1 {
                let i = row + x as usize;
                self.px[i] = mix(self.px[i], c, a);
            }
        }
    }

    /// Filled rounded rectangle with anti-aliased corners.
    pub fn round(&mut self, r: Rect, radius: i32, c: Rgb) {
        self.round_a(r, radius, c, 255);
    }

    pub fn round_a(&mut self, r: Rect, radius: i32, c: Rgb, a: u32) {
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let rad = radius.min(r.w / 2).min(r.h / 2);
        // straight middle band
        self.fill_a(Rect::new(r.x, r.y + rad, r.w, r.h - 2 * rad), c, a);
        for j in (0..rad).chain(r.h - rad..r.h) {
            for i in 0..r.w {
                let cov = corner_cov(i, j, r.w, r.h, rad);
                if cov > 0 {
                    self.put(r.x + i, r.y + j, c, cov * a / 255);
                }
            }
        }
    }

    /// Round off the corners of whatever is drawn in `r` (a picture, say) by
    /// painting `bg` outside a rounded rect of `radius`, anti-aliased.
    pub fn round_corners(&mut self, r: Rect, radius: i32, bg: Rgb) {
        let rad = radius.min(r.w / 2).min(r.h / 2);
        if rad <= 0 {
            return;
        }
        for j in (0..rad).chain(r.h - rad..r.h) {
            for i in (0..rad).chain(r.w - rad..r.w) {
                let cov = corner_cov(i, j, r.w, r.h, rad);
                if cov < 255 {
                    self.put(r.x + i, r.y + j, bg, 255 - cov);
                }
            }
        }
    }

    /// 1 px anti-aliased rounded outline.
    pub fn stroke(&mut self, r: Rect, radius: i32, c: Rgb) {
        if r.w <= 2 || r.h <= 2 {
            return;
        }
        let rad = radius.min(r.w / 2).min(r.h / 2);
        for j in 0..r.h {
            let edge_row = j < rad.max(1) || j >= r.h - rad.max(1);
            let mut i = 0;
            while i < r.w {
                if !edge_row && i == 1 {
                    i = r.w - 1;
                }
                let o = corner_cov(i, j, r.w, r.h, rad);
                let inn = corner_cov(i - 1, j - 1, r.w - 2, r.h - 2, (rad - 1).max(0));
                let inn = if i >= 1 && j >= 1 && i < r.w - 1 && j < r.h - 1 { inn } else { 0 };
                let cov = o.saturating_sub(inn);
                if cov > 0 {
                    self.put(r.x + i, r.y + j, c, cov);
                }
                i += 1;
            }
        }
    }

    /// Anti-aliased line with round caps, `width` in 1/16 px (16 = 1 px).
    /// Endpoints are in 1/16 px too, so hands and graphs can sit between
    /// pixels.
    pub fn line16(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, width: i32, c: Rgb) {
        let hw = (width / 2).max(4) as i64;
        let (ax, ay, bx, by) = (x0 as i64, y0 as i64, x1 as i64, y1 as i64);
        let (dx, dy) = (bx - ax, by - ay);
        let l2 = dx * dx + dy * dy;
        let len = isqrt64(l2 as u64) as i64;
        let pad = hw + 16;
        let px0 = ((ax.min(bx) - pad) >> 4) as i32;
        let py0 = ((ay.min(by) - pad) >> 4) as i32;
        let px1 = ((ax.max(bx) + pad) >> 4) as i32;
        let py1 = ((ay.max(by) + pad) >> 4) as i32;
        let cl = self.clip;
        for py in py0.max(cl.y).max(0)..=py1.min(cl.y + cl.h - 1).min(self.h - 1) {
            for px in px0.max(cl.x).max(0)..=px1.min(cl.x + cl.w - 1).min(self.w - 1) {
                let (qx, qy) = (px as i64 * 16 + 8, py as i64 * 16 + 8);
                let (ex, ey) = (qx - ax, qy - ay);
                let t = ex * dx + ey * dy;
                let d = if l2 == 0 || t <= 0 {
                    isqrt64((ex * ex + ey * ey) as u64) as i64
                } else if t >= l2 {
                    let (fx, fy) = (qx - bx, qy - by);
                    isqrt64((fx * fx + fy * fy) as u64) as i64
                } else {
                    (ex * dy - ey * dx).abs() / len.max(1)
                };
                let cov = (hw + 8 - d).clamp(0, 16);
                if cov > 0 {
                    self.put(px, py, c, (cov * 255 / 16) as u32);
                }
            }
        }
    }

    /// [`line16`](Self::line16) in whole pixels.
    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, width: i32, c: Rgb) {
        self.line16(x0 * 16 + 8, y0 * 16 + 8, x1 * 16 + 8, y1 * 16 + 8, width * 16, c);
    }

    /// 1 px circle outline.
    pub fn ring(&mut self, cx: i32, cy: i32, rad: i32, c: Rgb) {
        self.stroke(Rect::new(cx - rad, cy - rad, rad * 2, rad * 2), rad, c);
    }

    pub fn circle(&mut self, cx: i32, cy: i32, rad: i32, c: Rgb) {
        self.round(Rect::new(cx - rad, cy - rad, rad * 2, rad * 2), rad, c);
    }

    /// Soft drop shadow under a rounded rect.
    pub fn shadow(&mut self, r: Rect, radius: i32) {
        for i in 1..=4 {
            self.round_a(Rect::new(r.x - i, r.y - i + 3, r.w + 2 * i, r.h + 2 * i), radius + i, 0, (14 - i * 3).max(2) as u32);
        }
    }

    /// Draw text with its top-left at (x, y). Returns the end x.
    pub fn text(&mut self, s: &str, x: i32, y: i32, size: i32, bold: bool, c: Rgb) -> i32 {
        let f = face(size, bold);
        let mut pen = x;
        for ch in s.chars() {
            let Some(g) = glyph(f, ch) else { continue };
            for row in 0..g.h {
                for col in 0..g.w {
                    let cov = f.atlas[g.off + (row * g.w + col) as usize] as u32;
                    if cov > 0 {
                        self.put(pen + g.xmin + col, y + g.top + row, c, cov);
                    }
                }
            }
            pen += g.adv;
        }
        pen
    }

    pub fn text_centered(&mut self, s: &str, r: Rect, size: i32, bold: bool, c: Rgb) {
        let tw = text_width(s, size, bold);
        let th = line_height(size);
        self.text(s, r.x + (r.w - tw) / 2, r.y + (r.h - th) / 2, size, bold, c);
    }

    pub fn icon(&mut self, icon: Icon, x: i32, y: i32, size: i32, c: Rgb) {
        let set = ICONS[icon as usize];
        let mut g = &set[0];
        for cand in set {
            if (cand.px - size).abs() < (g.px - size).abs() {
                g = cand;
            }
        }
        let (gw, gh) = (g.w as i32, g.h as i32);
        let ox = x + (size - gw) / 2;
        let oy = y + (size - gh) / 2;
        for row in 0..gh {
            for col in 0..gw {
                let cov = g.cov[(row * gw + col) as usize] as u32;
                if cov > 0 {
                    self.put(ox + col, oy + row, c, cov);
                }
            }
        }
    }
}

// ------------------------------------------------------------------ window

/// Input and system events delivered to a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    MouseMove { x: i32, y: i32, down: bool },
    MouseDown { x: i32, y: i32 },
    MouseUp { x: i32, y: i32 },
    MouseLeave,
    /// Right button pressed at (x, y): show a context menu.
    RightClick { x: i32, y: i32 },
    /// The window's content area changed size (resize or maximize).
    /// [`Window::w`] and [`Window::h`] already hold the new size; redraw.
    Resized { w: i32, h: i32 },
    /// Wheel notches over the window (positive = scroll down / towards you).
    Wheel(i32),
    /// A console-protocol byte: ASCII, 0x08 Backspace, `\n` Enter, Ctrl+key
    /// as 0x01..0x1A; arrow keys arrive as [`Event::Arrow`].
    Key(u8),
    Arrow(u8), // b'A' up, b'B' down, b'C' right, b'D' left
    CloseRequested,
    Settings(Settings),
    /// The timeout passed to [`Window::wait`] elapsed (drive animations).
    Tick,
}

/// A window on the desktop.
///
/// Drawing goes to a private back buffer; [`present`](Window::present)
/// copies the finished frame into the shared buffer the desktop reads, so the
/// desktop never shows a half-drawn frame (no flicker on hover).
pub struct Window {
    ch: Channel,
    pub id: u32,
    pub w: i32,
    pub h: i32,
    back: Vec<u32>,
    /// The shared buffer the desktop composites from.
    front: &'static mut [u32],
    shm: Shm,
    /// A new, larger/smaller shared buffer to hand over on the next present.
    next: Option<(Shm, &'static mut [u32])>,
    pub settings: Settings,
    esc: u8,
    queued: Vec<Event>,
}

fn map_buffer(w: i32, h: i32) -> Result<(Shm, &'static mut [u32])> {
    let shm = Shm::create((w * h * 4) as usize)?;
    let mem = shm.map()?;
    let px = unsafe { core::slice::from_raw_parts_mut(mem.as_mut_ptr() as *mut u32, (w * h) as usize) };
    Ok((shm, px))
}

unsafe fn unmap_buffer(px: &mut [u32]) {
    let bytes = (px.len() * 4).div_ceil(4096) * 4096;
    let _ = crate::mem::unmap(px.as_mut_ptr() as *mut u8, bytes);
}

impl Window {
    /// Open a `w` x `h` window titled `title`.
    pub fn open(title: &str, w: u32, h: u32) -> Result<Window> {
        let ch = ipc::connect(win::PORT)?;
        let (shm, front) = map_buffer(w as i32, h as i32)?;
        front.iter_mut().for_each(|p| *p = theme::BG);
        let mut msg = Vec::new();
        for v in [win::CREATE, w, h, 0] {
            msg.extend_from_slice(&v.to_le_bytes());
        }
        msg.extend_from_slice(title.as_bytes());
        ch.send_with(&msg, shm.0.dup()?)?;
        let mut me = Window {
            ch,
            id: 0,
            w: w as i32,
            h: h as i32,
            back: vec![theme::BG; (w * h) as usize],
            front,
            shm,
            next: None,
            settings: Settings::default(),
            esc: 0,
            queued: Vec::new(),
        };
        // Wait for CREATED (settings may arrive first).
        let mut b = [0u8; 256];
        loop {
            let r = me.ch.recv(&mut b)?;
            match win::word(&b[..r.len], 0) {
                Some(win::CREATED) => {
                    me.id = win::word(&b[..r.len], 1).unwrap_or(0);
                    break;
                }
                Some(win::SETTINGS) => {
                    if let Some(s) = Settings::decode(&b[..r.len]) {
                        me.settings = s;
                        apply_text_prefs(&s);
                    }
                }
                _ => {}
            }
        }
        me.send(&[win::GET_SETTINGS]);
        Ok(me)
    }

    fn send(&self, words: &[u32]) {
        let mut m = Vec::with_capacity(words.len() * 4);
        for w in words {
            m.extend_from_slice(&w.to_le_bytes());
        }
        let _ = self.ch.send_all(&m);
    }

    pub fn canvas(&mut self) -> Canvas<'_> {
        Canvas::new(&mut self.back, self.w, self.h)
    }

    /// Show what was drawn.
    pub fn present(&mut self) {
        if let Some((shm, px)) = self.next.take() {
            // first frame at a new size: fill the new buffer, hand it over,
            // then let go of the old one
            px.copy_from_slice(&self.back);
            let mut m = Vec::new();
            for v in [win::BUFFER, self.id, self.w as u32, self.h as u32] {
                m.extend_from_slice(&v.to_le_bytes());
            }
            if let Ok(dup) = shm.0.dup() {
                let _ = self.ch.send_with(&m, dup);
            }
            let old = core::mem::replace(&mut self.front, px);
            unsafe { unmap_buffer(old) };
            self.shm = shm;
            return;
        }
        self.front.copy_from_slice(&self.back);
        self.send(&[win::PRESENT, self.id]);
    }

    /// Let the user resize and maximize the window, down to `min_w` x
    /// `min_h`. The app must then lay out from [`Window::w`]/[`Window::h`]
    /// and redraw on [`Event::Resized`].
    pub fn set_resizable(&self, min_w: u32, min_h: u32) {
        self.send(&[win::LIMITS, self.id, min_w, min_h]);
    }

    /// Switch to a new content size (called for `RESIZED`).
    fn resize_to(&mut self, w: i32, h: i32) -> bool {
        let (w, h) = (w.clamp(1, win::MAX_DIM as i32), h.clamp(1, win::MAX_DIM as i32));
        if (w, h) == (self.w, self.h) {
            return false;
        }
        let Ok((shm, px)) = map_buffer(w, h) else { return false };
        if let Some((_, old)) = self.next.take() {
            unsafe { unmap_buffer(old) };
        }
        self.next = Some((shm, px));
        self.w = w;
        self.h = h;
        self.back = vec![theme::BG; (w * h) as usize];
        true
    }

    pub fn set_title(&self, title: &str) {
        let mut m = Vec::new();
        m.extend_from_slice(&win::TITLE.to_le_bytes());
        m.extend_from_slice(&self.id.to_le_bytes());
        m.extend_from_slice(title.as_bytes());
        let _ = self.ch.send_all(&m);
    }

    pub fn set_cursor(&self, shape: u32) {
        self.send(&[win::CURSOR, self.id, shape]);
    }

    pub fn close(&self) {
        self.send(&[win::CLOSE, self.id]);
    }

    /// Post a notification banner (also kept in the notification centre).
    pub fn notify(&self, title: &str, body: &str) {
        let mut m = Vec::new();
        m.extend_from_slice(&win::NOTIFY.to_le_bytes());
        m.extend_from_slice(title.as_bytes());
        m.push(0);
        m.extend_from_slice(body.as_bytes());
        let _ = self.ch.send_all(&m);
    }

    /// Change a desktop-wide setting (`win::S_*`).
    pub fn set_setting(&self, key: u32, value: u32) {
        self.send(&[win::SET_SETTING, key, value]);
    }

    fn decode(&mut self, m: &[u8]) {
        let w = |i| win::word(m, i).unwrap_or(0);
        match w(0) {
            win::MOUSE => {
                let (x, y) = (w(3) as i32, w(4) as i32);
                let e = match w(2) {
                    win::MOUSE_DOWN => Event::MouseDown { x, y },
                    win::MOUSE_UP => Event::MouseUp { x, y },
                    win::MOUSE_LEAVE => Event::MouseLeave,
                    win::MOUSE_WHEEL => Event::Wheel(w(5) as i32),
                    win::MOUSE_RDOWN => Event::RightClick { x, y },
                    _ => Event::MouseMove { x, y, down: w(5) != 0 },
                };
                // Collapse runs of motion: only the latest position matters.
                if let (Event::MouseMove { .. }, Some(Event::MouseMove { .. })) = (e, self.queued.last()) {
                    self.queued.pop();
                }
                self.queued.push(e);
            }
            win::KEY => {
                let b = w(2) as u8;
                match (self.esc, b) {
                    (0, 0x1b) => self.esc = 1,
                    (1, b'[') => self.esc = 2,
                    (2, d) => {
                        self.esc = 0;
                        self.queued.push(Event::Arrow(d));
                    }
                    (1, b) => {
                        // a lone Esc followed by another key
                        self.esc = if b == 0x1b { 1 } else { 0 };
                        self.queued.push(Event::Key(0x1b));
                        if b != 0x1b {
                            self.queued.push(Event::Key(b));
                        }
                    }
                    (_, b) => {
                        self.esc = 0;
                        self.queued.push(Event::Key(b));
                    }
                }
            }
            win::CLOSE_REQUESTED => self.queued.push(Event::CloseRequested),
            win::RESIZED => {
                // only the latest size matters
                self.queued.retain(|e| !matches!(e, Event::Resized { .. }));
                self.queued.push(Event::Resized { w: w(2) as i32, h: w(3) as i32 });
            }
            win::SETTINGS => {
                if let Some(s) = Settings::decode(m) {
                    self.settings = s;
                    apply_text_prefs(&s);
                    self.queued.push(Event::Settings(s));
                }
            }
            _ => {}
        }
    }

    /// Next event; blocks up to `timeout_ms` (`None` = forever), then
    /// returns [`Event::Tick`]. Returns `Err(PeerClosed)` if the desktop went
    /// away.
    pub fn wait(&mut self, timeout_ms: Option<u64>) -> Result<Event> {
        let e = self.wait_raw(timeout_ms)?;
        if let Event::Resized { w, h } = e {
            self.resize_to(w, h);
            return Ok(Event::Resized { w: self.w, h: self.h });
        }
        Ok(e)
    }

    fn wait_raw(&mut self, timeout_ms: Option<u64>) -> Result<Event> {
        if !self.queued.is_empty() {
            return Ok(self.queued.remove(0));
        }
        let mut b = [0u8; 256];
        let t = timeout_ms.unwrap_or(WAIT_FOREVER);
        match ipc::wait(&[self.ch.0.raw()], t) {
            Ok(_) => {}
            Err(Error::WouldBlock) => return Ok(Event::Tick),
            Err(e) => return Err(e),
        }
        loop {
            match self.ch.try_recv(&mut b) {
                Ok(r) => {
                    let m: Vec<u8> = b[..r.len].to_vec();
                    self.decode(&m);
                }
                Err(Error::WouldBlock) => break,
                Err(e) => return Err(e),
            }
        }
        // An arrow key arrives as ESC [ X in one burst; an ESC with nothing
        // after it is the Esc key itself.
        if self.esc == 1 {
            self.esc = 0;
            self.queued.push(Event::Key(0x1b));
        }
        if self.queued.is_empty() {
            return Ok(Event::Tick);
        }
        Ok(self.queued.remove(0))
    }

    /// Accent colour from the desktop settings.
    pub fn accent(&self) -> Rgb {
        self.settings.accent
    }

    /// Should transitions between views animate (shared-element transitions)?
    pub fn transitions(&self) -> bool {
        self.settings.transitions && self.settings.animations
    }
}

// --------------------------------------------------------------- animation

/// An eased value in fixed point (1000 = 1.0). Call [`Tween::step`] once per
/// frame (~16 ms); [`Tween::moving`] says whether more frames are needed.
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    pub cur: i32,
    pub target: i32,
}

impl Tween {
    pub const fn new(v: i32) -> Self {
        Tween { cur: v, target: v }
    }
    pub fn to(&mut self, t: i32) {
        self.target = t;
    }
    pub fn jump(&mut self, t: i32) {
        self.cur = t;
        self.target = t;
    }
    /// Ease-out step; snaps when close. No overshoot.
    pub fn step(&mut self) {
        let d = self.target - self.cur;
        if d.abs() <= 2 {
            self.cur = self.target;
        } else {
            self.cur += d * 30 / 100 + d.signum();
        }
    }
    pub fn moving(&self) -> bool {
        self.cur != self.target
    }
}

// ---------------------------------------------------------------- widgets

/// Immediate-mode input state. Feed every event to [`Ui::event`], then build
/// the frame with the widget functions; they report clicks and changes.
#[derive(Default)]
pub struct Ui {
    pub mx: i32,
    pub my: i32,
    pub down: bool,
    press: Option<(i32, i32)>,
    release: Option<(i32, i32)>,
    /// Id of the widget being dragged (sliders).
    drag: Option<u32>,
    pub hover_hand: bool,
    pub last_click_ms: u64,
    last_click_pos: (i32, i32),
    pub double: bool,
    /// While set, widgets only react to the pointer inside this rect (e.g.
    /// a scrolled area, so rows hidden under a fixed header can't be hit).
    pub region: Option<Rect>,
}

impl Ui {
    pub fn event(&mut self, e: &Event) {
        match *e {
            Event::MouseMove { x, y, down } => {
                self.mx = x;
                self.my = y;
                self.down = down;
            }
            Event::MouseDown { x, y } => {
                self.mx = x;
                self.my = y;
                self.down = true;
                self.press = Some((x, y));
            }
            Event::MouseUp { x, y } => {
                self.mx = x;
                self.my = y;
                self.down = false;
                self.release = Some((x, y));
                self.drag = None;
                // decide "double click" now, so the frame that handles this
                // release sees it (it used to arrive a frame too late)
                let now = crate::process::clock_ms();
                self.double = now.wrapping_sub(self.last_click_ms) < 450 && (x - self.last_click_pos.0).abs() < 8 && (y - self.last_click_pos.1).abs() < 8;
                self.last_click_ms = if self.double { 0 } else { now };
                self.last_click_pos = (x, y);
            }
            Event::MouseLeave => {
                self.mx = -1;
                self.my = -1;
            }
            _ => {}
        }
    }

    /// Call after drawing a frame: consumes the click.
    pub fn end_frame(&mut self) {
        if self.release.take().is_some() {
            self.press = None;
        }
        self.double = false;
        self.hover_hand = false;
    }

    /// Is (x, y) inside `r` and inside the active [`Ui::region`]?
    fn at(&self, r: Rect, x: i32, y: i32) -> bool {
        r.contains(x, y) && self.region.is_none_or(|g| g.contains(x, y))
    }

    pub fn hovered(&self, r: Rect) -> bool {
        self.at(r, self.mx, self.my)
    }

    /// Pressed and released inside `r` this frame.
    pub fn clicked(&mut self, r: Rect) -> bool {
        let hit = matches!((self.press, self.release), (Some(p), Some(q)) if self.at(r, p.0, p.1) && self.at(r, q.0, q.1));
        if self.hovered(r) {
            self.hover_hand = true;
        }
        hit
    }

    /// The button was released outside `r` this frame (click elsewhere).
    pub fn release_outside(&self, r: Rect) -> bool {
        matches!(self.release, Some(p) if !r.contains(p.0, p.1))
    }

    /// Mouse went down inside `r` this frame (for immediate actions).
    pub fn pressed(&self, r: Rect) -> bool {
        matches!(self.press, Some(p) if self.at(r, p.0, p.1)) && self.release.is_none()
    }

    pub fn button(&mut self, c: &mut Canvas, r: Rect, label: &str, primary: bool, accent: Rgb) -> bool {
        let hit = self.clicked(r);
        let hov = self.hovered(r);
        let (bg, fg) = if primary {
            (if hov { lighten(accent, 18) } else { accent }, theme::WHITE)
        } else {
            (if hov && self.down { theme::PRESS } else if hov { theme::HOVER } else { theme::CARD }, theme::INK)
        };
        c.round(r, 8, bg);
        if !primary {
            c.stroke(r, 8, theme::BORDER);
        }
        c.text_centered(label, r, 14, true, fg);
        hit
    }

    pub fn icon_button(&mut self, c: &mut Canvas, r: Rect, icon: Icon, enabled: bool) -> bool {
        let hov = enabled && self.hovered(r);
        if hov {
            c.round(r, 7, if self.down { theme::PRESS } else { theme::HOVER });
        }
        let col = if enabled { theme::SUBINK } else { rgb(196, 198, 204) };
        c.icon(icon, r.x + (r.w - 20) / 2, r.y + (r.h - 20) / 2, 20, col);
        enabled && self.clicked(r)
    }

    /// iOS-style switch. `pos` is its animated knob position (0..=1000).
    pub fn toggle(&mut self, c: &mut Canvas, x: i32, y: i32, on: &mut bool, pos: &mut Tween, anim: bool) -> bool {
        let r = Rect::new(x, y, 46, 28);
        let changed = self.clicked(r);
        if changed {
            *on = !*on;
        }
        pos.to(if *on { 1000 } else { 0 });
        if !anim {
            pos.jump(pos.target);
        }
        let t = pos.cur;
        let off = theme::TRACK;
        let col = blend(off, theme::GREEN, t);
        c.round(r, 14, col);
        let kx = x + 3 + (18 * t / 1000);
        c.shadow(Rect::new(kx, y + 3, 22, 22), 11);
        c.circle(kx + 11, y + 14, 11, theme::WHITE);
        changed
    }

    /// Horizontal slider, value 0..=100. Returns true while it changes.
    pub fn slider(&mut self, c: &mut Canvas, id: u32, r: Rect, value: &mut u32, accent: Rgb) -> bool {
        let hit = Rect::new(r.x - 8, r.y - 10, r.w + 16, r.h + 20);
        if self.pressed(hit) {
            self.drag = Some(id);
        }
        if self.hovered(hit) {
            self.hover_hand = true;
        }
        let mut changed = false;
        if self.drag == Some(id) && self.down {
            let v = ((self.mx - r.x).clamp(0, r.w) * 100 / r.w.max(1)) as u32;
            if v != *value {
                *value = v;
                changed = true;
            }
        }
        let cy = r.y + r.h / 2;
        c.round(Rect::new(r.x, cy - 3, r.w, 6), 3, theme::TRACK);
        let fx = r.x + r.w * (*value as i32) / 100;
        c.round(Rect::new(r.x, cy - 3, (fx - r.x).max(6), 6), 3, accent);
        c.shadow(Rect::new(fx - 10, cy - 10, 20, 20), 10);
        c.circle(fx, cy, 10, theme::WHITE);
        c.stroke(Rect::new(fx - 10, cy - 10, 20, 20), 10, theme::BORDER);
        changed
    }

    /// A sidebar / list row. Returns true when clicked.
    pub fn row(&mut self, c: &mut Canvas, r: Rect, icon: Option<Icon>, label: &str, selected: bool, accent: Rgb, draw_bg: bool) -> bool {
        let hit = self.clicked(r);
        if draw_bg {
            if selected {
                c.round(r, 8, accent);
            } else if self.hovered(r) {
                c.round(r, 8, theme::HOVER);
            }
        }
        let fg = if selected && draw_bg { theme::WHITE } else { theme::INK };
        let mut tx = r.x + 12;
        if let Some(ic) = icon {
            c.icon(ic, r.x + 10, r.y + (r.h - 20) / 2, 20, if selected && draw_bg { theme::WHITE } else { accent });
            tx = r.x + 40;
        }
        let label = ellipsize(label, 14, false, r.x + r.w - tx - 8);
        c.text(&label, tx, r.y + (r.h - line_height(14)) / 2, 14, false, fg);
        hit
    }

    /// Single-line text field. `focused` toggles when clicked. Handles keys
    /// passed in `key`. Returns true when Enter is pressed.
    pub fn text_field(&mut self, c: &mut Canvas, r: Rect, text: &mut String, focused: &mut bool, key: Option<u8>, accent: Rgb, now_ms: u64) -> bool {
        if self.clicked(r) {
            *focused = true;
        } else if self.release.is_some() && !self.hovered(r) {
            *focused = false;
        }
        let mut enter = false;
        if *focused {
            match key {
                Some(b'\n') => enter = true,
                Some(0x08) => {
                    text.pop();
                }
                Some(b) if (0x20..0x7f).contains(&b) && text.len() < 200 => text.push(b as char),
                _ => {}
            }
        }
        c.round(r, 8, theme::CARD);
        c.stroke(r, 8, if *focused { accent } else { theme::BORDER });
        let ty = r.y + (r.h - line_height(14)) / 2;
        let end = c.text(text, r.x + 10, ty, 14, false, theme::INK);
        if *focused && (now_ms / 500) % 2 == 0 {
            c.fill(Rect::new(end + 1, ty + 1, 2, line_height(14) - 2), accent);
        }
        enter
    }
}

// ----------------------------------------------------------- context menu

/// A right-click menu drawn inside the app's window.
///
/// Open it from [`Event::RightClick`] with [`show`](ContextMenu::show). Each
/// frame, call [`begin`](ContextMenu::begin) before any other widget (while
/// it is open it takes the clicks, so nothing underneath reacts) and
/// [`draw`](ContextMenu::draw) last; `draw` returns the chosen item's id.
#[derive(Default)]
pub struct ContextMenu {
    at: Option<(i32, i32)>,
    /// (label, id, enabled); id 0 is a separator
    items: Vec<(String, u32, bool)>,
    mouse: (i32, i32),
    release: Option<(i32, i32)>,
    opened_ms: u64,
}

const CM_ROW: i32 = 32;

/// The icon for a menu item, from its label, so every app's menus get
/// icons without extra work.
fn menu_icon(label: &str) -> Option<Icon> {
    let l = label.trim().to_ascii_lowercase();
    let starts = |p: &str| l.starts_with(p);
    Some(if starts("open in viewer") || starts("view") || starts("preview") {
        Icon::Eye
    } else if starts("open in new tab") || starts("open") || starts("show") {
        Icon::ArrowSquareOut
    } else if starts("cut") {
        Icon::Scissors
    } else if starts("copy") || starts("duplicate") {
        Icon::Copy
    } else if starts("paste") {
        Icon::Clipboard
    } else if starts("rename") || starts("edit") {
        Icon::Pencil
    } else if starts("delete") || starts("remove") || starts("move to trash") {
        Icon::Trash
    } else if starts("new folder") {
        Icon::FolderPlus
    } else if starts("new") {
        Icon::FilePlus
    } else if starts("refresh") || starts("reload") {
        Icon::Refresh
    } else if starts("properties") || starts("info") || starts("get info") {
        Icon::Info
    } else if starts("play") {
        Icon::Play
    } else if starts("pause") {
        Icon::Pause
    } else if starts("set as wallpaper") || starts("wallpaper") {
        Icon::Image
    } else if starts("select") {
        Icon::CheckSquare
    } else if starts("download") || starts("save") {
        Icon::Download
    } else if starts("pin") {
        Icon::PushPin
    } else if starts("share") || starts("export") {
        Icon::ArrowSquareOut
    } else if starts("sort") {
        Icon::List
    } else if starts("close") {
        Icon::X
    } else {
        return None;
    })
}
const CM_SEP: i32 = 9;

impl ContextMenu {
    /// Open at (x, y) with `(label, id, enabled)` items; `id` 0 = separator.
    pub fn show(&mut self, x: i32, y: i32, items: &[(&str, u32, bool)]) {
        self.items = items.iter().map(|&(l, i, e)| (String::from(l), i, e)).collect();
        self.at = Some((x, y));
        self.release = None;
        self.opened_ms = crate::process::clock_ms();
    }

    pub fn is_open(&self) -> bool {
        self.at.is_some()
    }

    pub fn close(&mut self) {
        self.at = None;
    }

    pub fn begin(&mut self, ui: &mut Ui) {
        if self.at.is_none() {
            return;
        }
        self.mouse = (ui.mx, ui.my);
        if let Some(r) = ui.release.take() {
            self.release = Some(r);
        }
        ui.press = None;
        // nothing underneath shows hover while the menu is open
        ui.mx = -10_000;
        ui.my = -10_000;
    }

    fn size(&self) -> (i32, i32) {
        let w = self.items.iter().map(|(l, _, _)| text_width(l, 14, false)).max().unwrap_or(60) + 72;
        let h = self.items.iter().map(|(_, id, _)| if *id == 0 { CM_SEP } else { CM_ROW }).sum::<i32>() + 12;
        (w.max(190), h)
    }

    /// Draw (on top of everything) and return the id of a clicked item.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, accent: Rgb) -> Option<u32> {
        let (ax, ay) = self.at?;
        ui.mx = self.mouse.0;
        ui.my = self.mouse.1;
        let (w, h) = self.size();
        let x = ax.min(c.w - w - 4).max(4);
        let y = if ay + h > c.h - 4 { (ay - h).max(4) } else { ay };
        let r = Rect::new(x, y, w, h);
        c.shadow(r, 10);
        c.round(r, 10, theme::CARD);
        c.stroke(r, 10, theme::BORDER);
        let mut picked = None;
        let mut yy = y + 6;
        for (label, id, enabled) in &self.items {
            if *id == 0 {
                c.fill(Rect::new(x + 12, yy + CM_SEP / 2, w - 24, 1), theme::BORDER);
                yy += CM_SEP;
                continue;
            }
            let row = Rect::new(x + 6, yy, w - 12, CM_ROW);
            let hot = *enabled && row.contains(self.mouse.0, self.mouse.1);
            if hot {
                c.round(row, 6, accent);
                ui.hover_hand = true;
            }
            let col = if hot { theme::WHITE } else if *enabled { theme::INK } else { theme::DIM };
            if let Some(ic) = menu_icon(label) {
                c.icon(ic, x + 16, yy + (CM_ROW - 18) / 2, 18, if hot { theme::WHITE } else if *enabled { theme::SUBINK } else { theme::DIM });
            }
            c.text(label, x + 44, yy + (CM_ROW - line_height(14)) / 2, 14, false, col);
            if let Some((rx, ry)) = self.release {
                if *enabled && row.contains(rx, ry) {
                    picked = Some(*id);
                }
            }
            yy += CM_ROW;
        }
        if let Some((rx, ry)) = self.release.take() {
            // a release right after opening (the right-click itself) is ignored
            let fresh = crate::process::clock_ms().saturating_sub(self.opened_ms) < 150;
            if picked.is_some() || (!r.contains(rx, ry) && !fresh) {
                self.at = None;
            }
        }
        picked
    }
}

pub fn lighten(c: Rgb, d: u32) -> Rgb {
    let ch = |s: u32| (((c >> s) & 0xff) + d).min(255);
    ch(16) << 16 | ch(8) << 8 | ch(0)
}

/// Blend two colours, `t` in 0..=1000.
pub fn blend(a: Rgb, b: Rgb, t: i32) -> Rgb {
    mix(a, b, (t.clamp(0, 1000) * 255 / 1000) as u32)
}
