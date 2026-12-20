//! Anti-aliased text rendering using a bundled Noto Sans Mono bitmap font.
//!
//! Glyph coverage and sizes are selected by Cargo features on
//! `noto-sans-mono-bitmap` (see kernel/Cargo.toml). We use the Regular weight at
//! a 32px raster for the boot wordmark.

use noto_sans_mono_bitmap::{get_raster, get_raster_width, FontWeight, RasterHeight};

use crate::framebuffer::Display;

const WEIGHT: FontWeight = FontWeight::Regular;
/// Raster height used for the wordmark. Must be enabled as a Cargo feature.
pub const HEIGHT: RasterHeight = RasterHeight::Size32;

/// Advance width of one glyph (the font is monospace).
/// Blend glyph `ch` into a RAM image `buf` (`bw` wide, RGB triples).
pub fn draw_char_rgb(buf: &mut [(u8, u8, u8)], bw: usize, x: usize, y: usize, ch: char, color: (u8, u8, u8), alpha: u8) {
    if let Some(glyph) = get_raster(ch, WEIGHT, HEIGHT) {
        let w = glyph.width();
        for (i, &intensity) in glyph.pixels().iter().enumerate() {
            let a = intensity as u32 * alpha as u32 / 255;
            if a == 0 {
                continue;
            }
            let (px, py) = (x + i % w, y + i / w);
            if px >= bw || py * bw + px >= buf.len() {
                continue;
            }
            let d = &mut buf[py * bw + px];
            let mix = |b: u8, c: u8| ((b as u32 * (255 - a) + c as u32 * a) / 255) as u8;
            *d = (mix(d.0, color.0), mix(d.1, color.1), mix(d.2, color.2));
        }
    }
}

pub fn char_width() -> usize {
    get_raster_width(WEIGHT, HEIGHT)
}

/// Width in pixels of a string rendered at [`HEIGHT`].
pub fn measure(s: &str) -> usize {
    s.chars().count() * char_width()
}

/// Draw one glyph at (`x`, `y`) with a global `alpha` (0..=255), compositing
/// anti-aliased pixels of `color` over the white background.
pub fn draw_char(display: &mut Display, ch: char, x: usize, y: usize, color: (u8, u8, u8), alpha: u8) {
    if let Some(glyph) = get_raster(ch, WEIGHT, HEIGHT) {
        let w = glyph.width();
        for (i, &intensity) in glyph.pixels().iter().enumerate() {
            let a = (intensity as u16 * alpha as u16 / 255) as u8;
            if a == 0 {
                continue;
            }
            display.put_blended_over_white(x + i % w, y + i / w, color, a);
        }
    }
}

/// Draw `s` with its top-left at (`x`, `y`) in `color`, fully opaque.
pub fn draw(display: &mut Display, s: &str, x: usize, y: usize, color: (u8, u8, u8)) {
    let advance = char_width();
    let mut pen_x = x;
    for ch in s.chars() {
        draw_char(display, ch, pen_x, y, color, 255);
        pen_x += advance;
    }
}
