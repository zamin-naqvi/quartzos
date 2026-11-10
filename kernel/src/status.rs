//! Live "system ready" screen.
//!
//! Runs as the boot thread's body after the scheduler starts. It renders the
//! logo, uptime, core count, free memory, and the per-thread activity counters,
//! refreshing a few times a second. Because the worker threads only touch
//! atomics (never the framebuffer), this thread owns the display with no
//! locking. It doubles as proof of life: a spinner and ticking counters show the
//! system is scheduling and running.

use alloc::format;
use core::sync::atomic::Ordering;

use boot_protocol::Framebuffer;

use crate::framebuffer::Display;
use crate::{apic, assets, sched, serial_println, text};

const BG: (u8, u8, u8) = (255, 255, 255);
const INK: (u8, u8, u8) = (17, 19, 27);
const SUB: (u8, u8, u8) = (120, 124, 135);
const ACCENT: (u8, u8, u8) = (46, 107, 230);

/// Render the live status screen forever.
pub fn run(fb: &Framebuffer, cores: usize, free_mib: u64) -> ! {
    let mut d = unsafe { Display::new(fb) };
    let (w, _h) = (d.width(), d.height());
    d.clear(BG.0, BG.1, BG.2);

    // Static header: logo + wordmark near the top.
    let (lw, lh) = (assets::LOGO_W, assets::LOGO_H);
    let lx = w / 2 - lw / 2;
    let ly = 48;
    d.blit_rgba_over_white(lx, ly, lw, lh, assets::LOGO_RGBA);
    let cw = text::char_width();
    let tw = "QuartzOS".chars().count() * cw;
    let word_y = ly + lh + 6;
    text::draw(&mut d, "QuartzOS", w / 2 - tw / 2, word_y, INK);

    let info_x = w / 2 - 280;
    let info_y = word_y + text::HEIGHT.val() + 44;
    let line = 40usize;

    let spinner = ['|', '/', '-', '\\'];
    let mut last_sec = u64::MAX;

    loop {
        let t = apic::now_ms();
        let secs = t / 1000;

        // Redraw the dynamic block.
        d.fill_rect(0, info_y, w, 8 * line, BG.0, BG.1, BG.2);
        let sp = spinner[((t / 120) % 4) as usize];
        text::draw(&mut d, &format!("System ready   {sp}"), info_x, info_y, ACCENT);
        text::draw(
            &mut d,
            &format!("uptime   {:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60),
            info_x,
            info_y + line,
            INK,
        );
        text::draw(&mut d, &format!("cores    {cores}"), info_x, info_y + 2 * line, INK);
        text::draw(
            &mut d,
            &format!("memory   {free_mib} MiB free"),
            info_x,
            info_y + 3 * line,
            INK,
        );

        let c0 = sched::WORKER_COUNTERS[0].load(Ordering::Relaxed);
        let c1 = sched::WORKER_COUNTERS[1].load(Ordering::Relaxed);
        let c2 = sched::WORKER_COUNTERS[2].load(Ordering::Relaxed);
        text::draw(&mut d, &format!("thread 1   {c0:>14}"), info_x, info_y + 5 * line, SUB);
        text::draw(&mut d, &format!("thread 2   {c1:>14}"), info_x, info_y + 6 * line, SUB);
        text::draw(&mut d, &format!("thread 3   {c2:>14}"), info_x, info_y + 7 * line, SUB);

        unsafe { core::arch::asm!("sfence", options(nostack, preserves_flags)) };

        // Also log once per second so the scheduler is verifiable over serial.
        if secs != last_sec {
            last_sec = secs;
            serial_println!("live: uptime {secs}s  threads [{c0}, {c1}, {c2}]");
        }

        apic::delay_ms(50);
    }
}
