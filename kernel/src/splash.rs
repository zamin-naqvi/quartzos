//! QuartzOS boot splash — a timer-paced animation.
//!
//! Now that the APIC gives us a monotonic millisecond clock, the splash runs on
//! a real timeline (not a busy-wait), so it lasts a fixed wall-clock duration
//! regardless of host speed. The composition:
//!   * the logo fades in and drifts up (ease-out cubic),
//!   * the "QuartzOS" wordmark reveals letter by letter,
//!   * a pill loading bar fills (ease-in-out) with a sweeping sheen,
//!   * a final settle.
//!
//! Only the animating regions are redrawn each frame, so it stays cheap.

use crate::apic;
use crate::assets;
use crate::framebuffer::Display;
use crate::text;
use alloc::vec;
use alloc::vec::Vec;

const BG: (u8, u8, u8) = (255, 255, 255);
const INK: (u8, u8, u8) = (17, 19, 27);
const TRACK: (u8, u8, u8) = (228, 229, 236);
const ACCENT: (u8, u8, u8) = (28, 30, 38);
const SHEEN: (u8, u8, u8) = (150, 186, 255);

const BAR_WIDTH: usize = 360;
const BAR_HEIGHT: usize = 8;
const LOGO_DRIFT: usize = 14;
const TOTAL_MS: u64 = 2600;
const FRAME_MS: u64 = 16; // ~60 fps cap

/// Normalize `t` within `[a, b]` to fixed-point 0..=1000.
fn seg(t: u64, a: u64, b: u64) -> u64 {
    if t <= a {
        0
    } else if t >= b {
        1000
    } else {
        (t - a) * 1000 / (b - a)
    }
}

/// Ease-out cubic on 0..=1000.
fn ease_out(p: u64) -> u64 {
    let q = 1000 - p;
    1000 - q * q * q / 1_000_000
}

/// Ease-in-out cubic on 0..=1000.
fn ease_in_out(p: u64) -> u64 {
    if p < 500 {
        4 * p * p * p / 1_000_000
    } else {
        let q = 1000 - p;
        1000 - 4 * q * q * q / 1_000_000
    }
}

/// Paint the splash and run the animation to completion.
pub fn show(d: &mut Display) {
    let (w, h) = (d.width(), d.height());
    d.clear(BG.0, BG.1, BG.2);

    let (lw, lh) = (assets::LOGO_W, assets::LOGO_H);
    let logo_x = w / 2 - lw / 2;
    let logo_base_y = h / 2 - lh / 2 - 70;

    let word = "QuartzOS";
    let cw = text::char_width();
    let word_w = word.chars().count() * cw;
    let word_x = w / 2 - word_w / 2;
    let word_y = logo_base_y + lh + 18;

    let bar_x = w / 2 - BAR_WIDTH / 2;
    let bar_y = word_y + text::HEIGHT.val() + 46;

    // Everything that moves lives in one block; it is drawn in RAM and copied
    // to the screen in one pass per frame (drawing straight to the screen
    // erased the logo before repainting it, which flickered on real hardware).
    let bx = bar_x.min(logo_x).min(word_x);
    let by = logo_base_y;
    let bw = (BAR_WIDTH.max(lw).max(word_w) + 2).min(w - bx);
    let bh = (bar_y + BAR_HEIGHT + 2 - by).min(h - by);
    let mut img: Vec<(u8, u8, u8)> = vec![BG; bw * bh];
    let mut packed: Vec<u32> = vec![0; bw * bh];
    let pill = |img: &mut Vec<(u8, u8, u8)>, x: usize, wpx: usize, col: (u8, u8, u8)| {
        let r = BAR_HEIGHT as i32 / 2;
        for yy in 0..BAR_HEIGHT {
            for xx in 0..wpx {
                // rounded ends (anti-aliased by coverage of 4 sub-samples)
                let mut cov = 0;
                for (sx, sy) in [(0.25f32, 0.25f32), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                    let fx = xx as f32 + sx;
                    let fy = yy as f32 + sy;
                    let cx = fx.clamp(r as f32, (wpx as i32 - r).max(r) as f32);
                    let (dx, dy) = (fx - cx, fy - r as f32);
                    if dx * dx + dy * dy <= (r * r) as f32 {
                        cov += 1;
                    }
                }
                if cov == 0 {
                    continue;
                }
                let i = (bar_y - by + yy) * bw + (x - bx + xx);
                if i < img.len() {
                    let a = cov * 64;
                    let d = img[i];
                    let mix = |b: u8, c: u8| ((b as u32 * (256 - a) + c as u32 * a) / 256) as u8;
                    img[i] = (mix(d.0, col.0), mix(d.1, col.1), mix(d.2, col.2));
                }
            }
        }
    };
    let start = apic::now_ms();
    loop {
        let fstart = apic::now_ms();
        let t = fstart - start;
        img.fill(BG);
        // Logo: fade in + drift up over 0..600 ms.
        {
            let e = ease_out(seg(t, 0, 600));
            let alpha = e * 255 / 1000;
            let y = (1000 - e) as usize * LOGO_DRIFT / 1000;
            for row in 0..lh {
                for col in 0..lw {
                    let i = (row * lw + col) * 4;
                    let px = &assets::LOGO_RGBA[i..i + 4];
                    let a = px[3] as u32 * alpha as u32 / 255;
                    if a == 0 {
                        continue;
                    }
                    let k = (row + y) * bw + (logo_x - bx + col);
                    if k < img.len() {
                        let d = img[k];
                        let mix = |b: u8, c: u8| ((b as u32 * (255 - a) + c as u32 * a) / 255) as u8;
                        img[k] = (mix(d.0, px[0]), mix(d.1, px[1]), mix(d.2, px[2]));
                    }
                }
            }
        }
        // Wordmark: staggered letter reveal, each rising slightly into place.
        for (i, ch) in word.chars().enumerate() {
            let delay = 350 + i as u64 * 55;
            let e = ease_out(seg(t, delay, delay + 320));
            let alpha = (e * 255 / 1000) as u8;
            let rise = (1000 - e) as usize * 6 / 1000;
            text::draw_char_rgb(&mut img, bw, word_x - bx + i * cw, word_y - by + rise, ch, INK, alpha);
        }
        // Loading bar: ease-in-out fill over 800..2400 with a sweeping sheen.
        pill(&mut img, bar_x, BAR_WIDTH, TRACK);
        let fill = BAR_WIDTH * ease_in_out(seg(t, 800, 2400)) as usize / 1000;
        if fill >= BAR_HEIGHT {
            pill(&mut img, bar_x, fill, ACCENT);
        }
        for (k, c) in img.iter().enumerate() {
            packed[k] = d.pack(c.0, c.1, c.2);
        }
        d.blit_packed(bx, by, bw, bh, &packed);
        flush_wc();
        if t >= TOTAL_MS {
            break;
        }
        while apic::now_ms() < fstart + FRAME_MS {
            core::hint::spin_loop();
        }
    }
}

/// Order/flush write-combining stores so painted pixels reach VRAM promptly.
fn flush_wc() {
    unsafe {
        core::arch::asm!("sfence", options(nostack, preserves_flags));
    }
}
