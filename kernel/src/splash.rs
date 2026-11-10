//! QuartzOS boot splash: logo on white, the wordmark, and a loading bar.
//!
//! We have no timer yet (that arrives with the APIC in Phase 2), so the bar is
//! paced with a calibrated busy-wait. Only the bar region is redrawn per frame,
//! so the animation stays cheap even over QEMU's software framebuffer.

use crate::assets;
use crate::framebuffer::Display;
use crate::text;

const BG: (u8, u8, u8) = (255, 255, 255); // white
const WORDMARK: (u8, u8, u8) = (17, 19, 27); // near-black ink
const TRACK: (u8, u8, u8) = (231, 232, 238); // light gray rail
const ACCENT: (u8, u8, u8) = (46, 107, 230); // QuartzOS blue

const BAR_WIDTH: usize = 360;
const BAR_HEIGHT: usize = 8;
const FRAMES: usize = 90;

/// Paint the splash and run the loading-bar animation to completion.
pub fn show(d: &mut Display) {
    d.clear(BG.0, BG.1, BG.2);

    let (w, h) = (d.width(), d.height());

    // Logo, centered horizontally and a little above the vertical center.
    let (lw, lh) = (assets::LOGO_W, assets::LOGO_H);
    let lx = w / 2 - lw / 2;
    let ly = h / 2 - lh / 2 - 70;
    d.blit_rgba_over_white(lx, ly, lw, lh, assets::LOGO_RGBA);

    // Wordmark, centered under the logo.
    let tw = text::measure("QuartzOS");
    let tx = w / 2 - tw / 2;
    let ty = ly + lh + 18;
    text::draw(d, "QuartzOS", tx, ty, WORDMARK);

    // Loading bar, centered below the wordmark.
    let bx = w / 2 - BAR_WIDTH / 2;
    let by = ty + text::HEIGHT.val() + 46;
    d.fill_pill(bx, by, BAR_WIDTH, BAR_HEIGHT, TRACK);

    for frame in 0..=FRAMES {
        let fill = BAR_WIDTH * frame / FRAMES;
        if fill >= BAR_HEIGHT {
            d.fill_pill(bx, by, fill, BAR_HEIGHT, ACCENT);
        }
        flush_wc();
        frame_delay();
    }
    flush_wc();
}

/// Order/flush write-combining stores so painted pixels reach VRAM promptly.
fn flush_wc() {
    unsafe {
        core::arch::asm!("sfence", options(nostack, preserves_flags));
    }
}

/// Rough per-frame pause. Tuned so the ~90-frame fill reads as ~1.5 s under
/// QEMU TCG; precision does not matter for a splash.
fn frame_delay() {
    for _ in 0..400_000u64 {
        core::hint::spin_loop();
    }
}
