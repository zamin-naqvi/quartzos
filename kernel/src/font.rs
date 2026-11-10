//! Proportional, anti-aliased UI text using build-time rasterized atlases.
//!
//! `build.rs` rasterizes the Ubuntu UI font (Regular + Bold) at a set of pixel
//! sizes into coverage atlases (`font_gen.rs`). At runtime we pick the nearest
//! baked size and alpha-composite each glyph's coverage onto the canvas. No font
//! rasterizer runs in the kernel.

use crate::gfx::{Canvas, Rgb};

/// One rasterized face: a weight at a specific pixel size.
pub struct FaceData {
    pub px: i32,
    pub ascent: i32,
    pub line_height: i32,
    /// 95 records x 14 bytes: off:u32, w:u16, h:u16, adv:i16, xmin:i16, top:i16.
    pub meta: &'static [u8],
    /// Grayscale coverage, glyph bitmaps concatenated.
    pub atlas: &'static [u8],
}

const REC: usize = 14;
const FIRST: u32 = 0x20;
const LAST: u32 = 0x7E;

include!(concat!(env!("OUT_DIR"), "/font_gen.rs"));

#[derive(Clone, Copy)]
struct Glyph {
    off: usize,
    w: usize,
    h: usize,
    adv: i32,
    xmin: i32,
    top: i32,
}

impl FaceData {
    #[inline]
    fn glyph(&self, ch: char) -> Option<Glyph> {
        let c = ch as u32;
        if c < FIRST || c > LAST {
            return None;
        }
        let i = (c - FIRST) as usize * REC;
        let b = self.meta;
        let rd16 = |o: usize| i16::from_le_bytes([b[o], b[o + 1]]) as i32;
        let off = u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        Some(Glyph {
            off,
            w: u16::from_le_bytes([b[i + 4], b[i + 5]]) as usize,
            h: u16::from_le_bytes([b[i + 6], b[i + 7]]) as usize,
            adv: rd16(i + 8),
            xmin: rd16(i + 10),
            top: rd16(i + 12),
        })
    }
}

/// Pick the baked face whose px is closest to `size`.
fn face(size: i32, bold: bool) -> &'static FaceData {
    let faces: &[FaceData] = if bold { BOLD } else { REGULAR };
    let mut best = &faces[0];
    let mut bd = (best.px - size).abs();
    for f in &faces[1..] {
        let d = (f.px - size).abs();
        if d < bd {
            bd = d;
            best = f;
        }
    }
    best
}

/// Draw `s` with its top-left at (`x`, `y`). Returns the pen x after the string.
pub fn draw(cv: &mut Canvas, s: &str, x: i32, y: i32, color: Rgb, size: i32, bold: bool) -> i32 {
    let f = face(size, bold);
    let mut pen = x;
    for ch in s.chars() {
        if let Some(g) = f.glyph(ch) {
            if g.w > 0 && g.h > 0 {
                let gx = pen + g.xmin;
                let gy = y + g.top;
                for row in 0..g.h {
                    let src = g.off + row * g.w;
                    if src + g.w > f.atlas.len() {
                        break;
                    }
                    let py = gy + row as i32;
                    if py < 0 {
                        continue;
                    }
                    for col in 0..g.w {
                        let cov = f.atlas[src + col];
                        if cov == 0 {
                            continue;
                        }
                        let px = gx + col as i32;
                        if px < 0 {
                            continue;
                        }
                        cv.blend(px as usize, py as usize, color, cov);
                    }
                }
            }
            pen += g.adv;
        }
    }
    pen
}

/// Draw centered in a box starting at `x` with width `w`.
pub fn draw_centered(cv: &mut Canvas, s: &str, x: i32, y: i32, w: i32, color: Rgb, size: i32, bold: bool) -> i32 {
    let tw = measure(s, size, bold);
    draw(cv, s, x + (w - tw) / 2, y, color, size, bold)
}

/// Width in pixels of `s` at `size`.
pub fn measure(s: &str, size: i32, bold: bool) -> i32 {
    let f = face(size, bold);
    let mut pen = 0;
    for ch in s.chars() {
        if let Some(g) = f.glyph(ch) {
            pen += g.adv;
        }
    }
    pen
}

/// Recommended line height at `size`.
pub fn line_height(size: i32, bold: bool) -> i32 {
    face(size, bold).line_height
}
