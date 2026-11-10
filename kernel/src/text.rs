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

/// Width in pixels of a string rendered at [`HEIGHT`] (the font is monospace).
pub fn measure(s: &str) -> usize {
    s.chars().count() * get_raster_width(WEIGHT, HEIGHT)
}

/// Draw `s` with its top-left at (`x`, `y`), compositing anti-aliased glyphs of
/// color `color` over the white background.
pub fn draw(display: &mut Display, s: &str, x: usize, y: usize, color: (u8, u8, u8)) {
    let advance = get_raster_width(WEIGHT, HEIGHT);
    let mut pen_x = x;
    for ch in s.chars() {
        if let Some(glyph) = get_raster(ch, WEIGHT, HEIGHT) {
            let w = glyph.width();
            let pixels = glyph.pixels();
            for (i, &intensity) in pixels.iter().enumerate() {
                if intensity == 0 {
                    continue;
                }
                let gx = i % w;
                let gy = i / w;
                display.put_blended_over_white(pen_x + gx, y + gy, color, intensity);
            }
        }
        pen_x += advance;
    }
}
