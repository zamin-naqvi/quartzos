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

const BG: (u8, u8, u8) = (255, 255, 255);
const INK: (u8, u8, u8) = (17, 19, 27);
const TRACK: (u8, u8, u8) = (228, 229, 236);
const ACCENT: (u8, u8, u8) = (46, 107, 230);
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

    let start = apic::now_ms();
    loop {
        let fstart = apic::now_ms();
        let t = fstart - start;

        // Logo: fade in + drift up over 0..600 ms.
        {
            let e = ease_out(seg(t, 0, 600));
            let alpha = (e * 255 / 1000) as u8;
            let y = logo_base_y + ((1000 - e) as usize * LOGO_DRIFT / 1000);
            d.fill_rect(logo_x, logo_base_y, lw, lh + LOGO_DRIFT, BG.0, BG.1, BG.2);
            d.blit_rgba_over_white_alpha(logo_x, y, lw, lh, assets::LOGO_RGBA, alpha);
        }

        // Wordmark: staggered letter reveal, each rising slightly into place.
        {
            d.fill_rect(word_x, word_y, word_w, text::HEIGHT.val() + 6, BG.0, BG.1, BG.2);
            for (i, ch) in word.chars().enumerate() {
                let delay = 350 + i as u64 * 55;
                let e = ease_out(seg(t, delay, delay + 320));
                let alpha = (e * 255 / 1000) as u8;
                let rise = (1000 - e) as usize * 6 / 1000;
                text::draw_char(d, ch, word_x + i * cw, word_y + rise, INK, alpha);
            }
        }

        // Loading bar: ease-in-out fill over 800..2400 with a sweeping sheen.
        {
            d.fill_pill(bar_x, bar_y, BAR_WIDTH, BAR_HEIGHT, TRACK);
            let fill = BAR_WIDTH * ease_in_out(seg(t, 800, 2400)) as usize / 1000;
            if fill >= BAR_HEIGHT {
                d.fill_pill(bar_x, bar_y, fill, BAR_HEIGHT, ACCENT);
                // Sheen: a short bright segment sweeping across the filled part.
                let sweep = (t % 1000) as usize * BAR_WIDTH / 1000;
                if sweep + 24 < fill {
                    d.fill_pill(bar_x + sweep, bar_y, 24, BAR_HEIGHT, SHEEN);
                }
            }
        }

        flush_wc();
        if t >= TOTAL_MS {
            break;
        }
        while apic::now_ms() < fstart + FRAME_MS {
            core::hint::spin_loop();
        }
    }

    // Settle on a full, solid bar.
    d.fill_pill(bar_x, bar_y, BAR_WIDTH, BAR_HEIGHT, ACCENT);
    flush_wc();
}

/// Order/flush write-combining stores so painted pixels reach VRAM promptly.
fn flush_wc() {
    unsafe {
        core::arch::asm!("sfence", options(nostack, preserves_flags));
    }
}
