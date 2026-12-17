//! Mouse pointer sprites: arrow, hand and text shapes in three themes.
//!
//! Each sprite is rendered once (when the theme or accent changes) into a
//! straight-alpha RGBA image: an anti-aliased shape mask, a 1 px outline grown
//! from it, and a soft drop shadow. The desktop then just blits the sprite.

use alloc::vec;
use alloc::vec::Vec;

use crate::gfx::Rgb;
use crate::icon::{self, Icon};

/// Sprite side at 100 %.
const BASE: usize = 30;

static SCALE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(100);

/// Pointer size in percent (100..300); rebuild the sprites afterwards.
pub fn set_scale(pct: u32) {
    SCALE.store(pct.clamp(100, 300) as usize, core::sync::atomic::Ordering::Relaxed);
}

/// Current sprite side in pixels.
pub fn size() -> usize {
    BASE * SCALE.load(core::sync::atomic::Ordering::Relaxed) / 100
}

fn k() -> f32 {
    SCALE.load(core::sync::atomic::Ordering::Relaxed) as f32 / 100.0
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Arrow,
    Hand,
    Text,
    /// Window edge resize: left-right, up-down, and the two diagonals.
    ResizeH,
    ResizeV,
    ResizeNwse,
    ResizeNesw,
    /// A paint brush for drawing apps.
    Brush,
}

pub const SHAPES: [Shape; 8] = [Shape::Arrow, Shape::Hand, Shape::Text, Shape::ResizeH, Shape::ResizeV, Shape::ResizeNwse, Shape::ResizeNesw, Shape::Brush];

impl Shape {
    pub fn index(self) -> usize {
        SHAPES.iter().position(|&s| s == self).unwrap_or(0)
    }
}

/// A double-headed arrow through the sprite centre, rotated by (cos, sin).
fn double_arrow(c: f32, s: f32) -> Vec<(f32, f32)> {
    let base: [(f32, f32); 10] = [
        (-9.5, 0.0),
        (-4.5, -5.0),
        (-4.5, -1.8),
        (4.5, -1.8),
        (4.5, -5.0),
        (9.5, 0.0),
        (4.5, 5.0),
        (4.5, 1.8),
        (-4.5, 1.8),
        (-4.5, 5.0),
    ];
    let m = size() as f32 / 2.0;
    let f = k();
    base.iter().map(|&(x, y)| (m + (x * c - y * s) * f, m + (x * s + y * c) * f)).collect()
}

pub const THEME_NAMES: [&str; 3] = ["Midnight", "Snow", "Accent"];

pub struct Sprite {
    pub rgba: Vec<u8>,
    /// Pixel inside the sprite that sits exactly under the pointer position.
    pub hot: (i32, i32),
}

/// Point-in-polygon (even-odd) for the arrow outline.
fn inside_poly(px: f32, py: f32, pts: &[(f32, f32)]) -> bool {
    let mut c = false;
    let n = pts.len();
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = pts[i];
        let (xj, yj) = pts[j];
        if (yi > py) != (yj > py) && px < (xj - xi) * (py - yi) / (yj - yi) + xi {
            c = !c;
        }
        j = i;
    }
    c
}

/// 4x4-supersampled coverage of a polygon given in sprite pixels.
fn poly_mask(pts: &[(f32, f32)]) -> Vec<u8> {
    let mut m = vec![0u8; size() * size()];
    for y in 0..size() {
        for x in 0..size() {
            let mut hits = 0u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    let fx = x as f32 + (sx as f32 + 0.5) / 4.0;
                    let fy = y as f32 + (sy as f32 + 0.5) / 4.0;
                    if inside_poly(fx, fy, pts) {
                        hits += 1;
                    }
                }
            }
            m[y * size() + x] = (hits * 255 / 16) as u8;
        }
    }
    m
}

fn dilate(m: &[u8]) -> Vec<u8> {
    let mut o = vec![0u8; size() * size()];
    for y in 0..size() as i32 {
        for x in 0..size() as i32 {
            let mut v = 0u8;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (xx, yy) = (x + dx, y + dy);
                    if xx >= 0 && yy >= 0 && xx < size() as i32 && yy < size() as i32 {
                        // diagonal neighbours count a little less: rounder outline
                        let s = m[(yy * size() as i32 + xx) as usize];
                        let s = if dx != 0 && dy != 0 { (s as u32 * 3 / 4) as u8 } else { s };
                        v = v.max(s);
                    }
                }
            }
            o[(y * size() as i32 + x) as usize] = v;
        }
    }
    o
}

fn blur(m: &[u8], r: i32) -> Vec<u8> {
    let n = size() as i32;
    let pass = |src: &[u8], horiz: bool| -> Vec<u8> {
        let mut o = vec![0u8; size() * size()];
        for y in 0..n {
            for x in 0..n {
                let mut sum = 0u32;
                for k in -r..=r {
                    let (xx, yy) = if horiz { (x + k, y) } else { (x, y + k) };
                    if xx >= 0 && yy >= 0 && xx < n && yy < n {
                        sum += src[(yy * n + xx) as usize] as u32;
                    }
                }
                o[(y * n + x) as usize] = (sum / (2 * r as u32 + 1)) as u8;
            }
        }
        o
    };
    pass(&pass(m, true), false)
}

fn compose(mask: &[u8], fill: Rgb, outline: Rgb) -> Vec<u8> {
    let ring = dilate(mask);
    let shadow = blur(&ring, 2);
    let mut out = vec![0u8; size() * size() * 4];
    let n = size() as i32;
    for y in 0..n {
        for x in 0..n {
            let i = (y * n + x) as usize;
            // shadow offset by (1, 2)
            let sx = x - 1;
            let sy = y - 2;
            let sh = if sx >= 0 && sy >= 0 { shadow[(sy * n + sx) as usize] as u32 * 90 / 255 } else { 0 };
            let mut px = [0u32, 0, 0, sh];
            // layer: outline over shadow, fill over outline (straight alpha "over")
            for (c, a) in [(outline, ring[i] as u32), (fill, mask[i] as u32)] {
                if a == 0 {
                    continue;
                }
                let da = px[3];
                let oa = a + da * (255 - a) / 255;
                for (k, ch) in [c.0, c.1, c.2].iter().enumerate() {
                    px[k] = if oa == 0 { 0 } else { (*ch as u32 * a + px[k] * da * (255 - a) / 255) / oa };
                }
                px[3] = oa;
            }
            for k in 0..4 {
                out[i * 4 + k] = px[k].min(255) as u8;
            }
        }
    }
    out
}

fn colors(theme: u32, accent: Rgb) -> (Rgb, Rgb) {
    match theme {
        1 => ((252, 252, 252), (24, 24, 28)), // Snow: white fill, dark outline
        2 => (accent, (255, 255, 255)),       // Accent
        _ => ((18, 18, 22), (255, 255, 255)), // Midnight: black fill, white outline
    }
}

pub fn build(shape: Shape, theme: u32, accent: Rgb) -> Sprite {
    let (fill, outline) = colors(theme, accent);
    let off = 3.0f32 * k();
    let f = k();
    match shape {
        Shape::Arrow => {
            let pts: Vec<(f32, f32)> = [
                (0.0, 0.0),
                (0.0, 17.0),
                (4.1, 13.1),
                (6.9, 19.4),
                (9.6, 18.2),
                (6.9, 12.2),
                (12.4, 12.2),
            ]
            .iter()
            .map(|&(x, y)| (x * f + off, y * f + off))
            .collect();
            Sprite { rgba: compose(&poly_mask(&pts), fill, outline), hot: (off as i32, off as i32) }
        }
        Shape::Hand => {
            let mut tmp = vec![0u8; size() * size() * 4];
            let o = (3.0 * f) as i32;
            icon::stamp_rgba(&mut tmp, size(), size(), Icon::Hand, o, o, (22.0 * f) as i32, (255, 255, 255));
            let mask: Vec<u8> = (0..size() * size()).map(|i| tmp[i * 4 + 3]).collect();
            // hotspot: the highest point of the pointing finger
            let mut hot = (size() as i32 / 2, (3.0 * f) as i32);
            'find: for y in 0..size() {
                for x in 0..size() {
                    if mask[y * size() + x] > 128 {
                        hot = (x as i32 + 1, y as i32);
                        break 'find;
                    }
                }
            }
            Sprite { rgba: compose(&mask, fill, outline), hot }
        }
        Shape::Brush => {
            let mut tmp = vec![0u8; size() * size() * 4];
            let o = (2.0 * f) as i32;
            icon::stamp_rgba(&mut tmp, size(), size(), Icon::PaintBrush, o, o, (24.0 * f) as i32, (255, 255, 255));
            let mask: Vec<u8> = (0..size() * size()).map(|i| tmp[i * 4 + 3]).collect();
            // hot spot: the bristle tip, the most bottom-left solid pixel
            let mut hot = (o, size() as i32 - o);
            let mut best = i32::MIN;
            for y in 0..size() {
                for x in 0..size() {
                    if mask[y * size() + x] > 140 {
                        let score = y as i32 - x as i32;
                        if score > best {
                            best = score;
                            hot = (x as i32, y as i32);
                        }
                    }
                }
            }
            Sprite { rgba: compose(&mask, fill, outline), hot }
        }
        Shape::ResizeH | Shape::ResizeV | Shape::ResizeNwse | Shape::ResizeNesw => {
            const D: f32 = 0.70710677;
            let (c, s) = match shape {
                Shape::ResizeH => (1.0, 0.0),
                Shape::ResizeV => (0.0, 1.0),
                Shape::ResizeNwse => (D, D),
                _ => (D, -D),
            };
            let m = size() as i32 / 2;
            Sprite { rgba: compose(&poly_mask(&double_arrow(c, s)), fill, outline), hot: (m, m) }
        }
        Shape::Text => {
            let n = size();
            let mut mask = vec![0u8; n * n];
            let cx = n / 2;
            let s = |v: f32| (v * f) as usize;
            let t = (f as usize).max(1);
            let mut set = |x: usize, y: usize| {
                if x < n && y < n {
                    mask[y * n + x] = 255;
                }
            };
            for y in s(6.0)..s(24.0) {
                for d in 0..t {
                    set(cx + d, y);
                }
            }
            for x in cx - s(3.0)..=cx + s(3.0) + t - 1 {
                for d in 0..t {
                    set(x, s(5.0) + d);
                    set(x, s(24.0) + d);
                }
            }
            Sprite { rgba: compose(&mask, fill, outline), hot: (cx as i32, s(15.0) as i32) }
        }
    }
}
