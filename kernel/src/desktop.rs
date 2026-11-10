//! QuartzOS desktop / home screen.
//!
//! A double-buffered compositor-lite: wallpaper, a top bar with a live clock and
//! system stats, a main application window whose content switches when you click
//! the dock, a dock of app icons with hover highlighting, and a mouse cursor you
//! can move. Everything redraws every frame from the worker-thread counters, the
//! clock, and the mouse state.

use alloc::format;
use core::sync::atomic::Ordering;

use boot_protocol::Framebuffer;

use crate::gfx::{Canvas, Size, Weight};
use crate::{apic, assets, mouse, pmm, sched};

type Rgb = (u8, u8, u8);

const BAR_H: usize = 36;
const ACCENT: Rgb = (72, 132, 246);
const INK: Rgb = (236, 239, 246);
const DIM: Rgb = (150, 160, 182);

struct App {
    name: &'static str,
    color: Rgb,
}

const APPS: [App; 5] = [
    App { name: "Home", color: (72, 132, 246) },
    App { name: "Monitor", color: (16, 185, 129) },
    App { name: "About", color: (245, 158, 11) },
    App { name: "Files", color: (139, 92, 246) },
    App { name: "Settings", color: (100, 116, 139) },
];

// Classic arrow cursor. '#' = outline, '.' = fill, ' ' = transparent.
const CURSOR: [&str; 16] = [
    "#",
    "##",
    "#.#",
    "#..#",
    "#...#",
    "#....#",
    "#.....#",
    "#......#",
    "#.......#",
    "#....####",
    "#..#..#",
    "#.# #..#",
    "##  #..#",
    "#    #..#",
    "     #..#",
    "     #..#",
];

/// Run the desktop forever.
pub fn run(fb: &Framebuffer, cores: usize, total_mib: u64) -> ! {
    let mut cv = Canvas::new(fb);
    let (w, h) = (cv.width(), cv.height());
    mouse::set_bounds(w as i32, h as i32);

    let mut selected = 0usize;
    let mut last_counts = [0u64; 3];

    loop {
        let t = apic::now_ms();
        let (mx, my) = mouse::position();
        let (mxu, myu) = (mx.max(0) as usize, my.max(0) as usize);

        // --- wallpaper ---
        cv.gradient_v((34, 38, 72), (12, 14, 28));

        // --- top bar ---
        cv.fill_rect_blend(0, 0, w, BAR_H, (0, 0, 0), 120);
        cv.text("QuartzOS", 16, 7, INK, Size::Size24, Weight::Bold);
        let secs = t / 1000;
        let clock = format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60);
        let cw = cv.text_width(&clock, Size::Size20, Weight::Bold);
        cv.text(&clock, w - cw - 18, 8, INK, Size::Size20, Weight::Bold);
        let (free, _used, total) = pmm::stats();
        let used_mib = ((total - free) as u64) * 4096 / (1024 * 1024);
        let stats = format!("{cores} cores   {used_mib}/{total_mib} MiB");
        let sw = cv.text_width(&stats, Size::Size16, Weight::Regular);
        cv.text(&stats, w - cw - 18 - sw - 28, 11, DIM, Size::Size16, Weight::Regular);

        // --- main window ---
        let win_x = 90;
        let win_y = 86;
        let win_w = w.saturating_sub(180).min(760);
        let win_h = h.saturating_sub(86 + 150);
        window(&mut cv, win_x, win_y, win_w, win_h, &APPS[selected], selected, cores, total_mib, t, &mut last_counts);

        // --- dock ---
        let hovered = dock(&mut cv, w, h, selected, mxu, myu);

        // --- cursor ---
        cursor(&mut cv, mxu, myu);

        cv.present();

        // --- input ---
        if mouse::take_click() {
            if let Some(i) = hovered {
                selected = i;
            }
        }

        apic::delay_ms(16);
    }
}

fn panel(cv: &mut Canvas, x: usize, y: usize, w: usize, h: usize) {
    cv.rounded_rect_blend(x, y, w, h, 16, (255, 255, 255), 16);
    // title bar strip
    cv.rounded_rect_blend(x, y, w, 46, 16, (255, 255, 255), 10);
    // macOS-style traffic lights
    cv.fill_rect(x + 18, y + 18, 11, 11, (255, 95, 86));
    cv.fill_rect(x + 36, y + 18, 11, 11, (255, 189, 46));
    cv.fill_rect(x + 54, y + 18, 11, 11, (39, 201, 63));
}

#[allow(clippy::too_many_arguments)]
fn window(
    cv: &mut Canvas,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    app: &App,
    idx: usize,
    cores: usize,
    total_mib: u64,
    t: u64,
    last_counts: &mut [u64; 3],
) {
    panel(cv, x, y, w, h);
    cv.text(app.name, x + 84, y + 12, INK, Size::Size24, Weight::Bold);

    let cx = x + 28;
    let mut cy = y + 70;
    match idx {
        0 => {
            // Home
            let lw = assets::LOGO_W.min(160);
            cv.blit_rgba(x + w - lw - 36, y + 70, assets::LOGO_W, assets::LOGO_H, assets::LOGO_RGBA);
            cv.text("Welcome to QuartzOS", cx, cy, INK, Size::Size24, Weight::Bold);
            cy += 46;
            for line in [
                "A 64-bit operating system written from scratch in Rust.",
                "Our own UEFI bootloader, kernel, physical & virtual",
                "memory managers, heap, APIC timer, SMP, and a",
                "preemptive scheduler drive this desktop.",
                "",
                "Move the mouse. Click an icon in the dock below.",
            ] {
                cv.text(line, cx, cy, DIM, Size::Size16, Weight::Regular);
                cy += 30;
            }
        }
        1 => {
            // System Monitor
            cv.text("CPU threads", cx, cy, INK, Size::Size20, Weight::Bold);
            cy += 40;
            let bar_w = w - 56 - 90;
            for i in 0..3 {
                let c = sched::WORKER_COUNTERS[i].load(Ordering::Relaxed);
                let delta = c.wrapping_sub(last_counts[i]);
                last_counts[i] = c;
                // Normalize against a lively reference.
                let ratio = (delta.min(4_000_000) as usize * bar_w) / 4_000_000;
                cv.text(&format!("t{}", i + 1), cx, cy, DIM, Size::Size16, Weight::Regular);
                cv.rounded_rect_blend(cx + 42, cy + 2, bar_w, 16, 8, (255, 255, 255), 14);
                cv.rounded_rect_blend(cx + 42, cy + 2, ratio.max(16), 16, 8, APPS[1].color, 230);
                cy += 34;
            }
            cy += 16;
            cv.text("Memory", cx, cy, INK, Size::Size20, Weight::Bold);
            cy += 40;
            let (free, _u, total) = pmm::stats();
            let used = total - free;
            let bar_w = w - 56;
            let fill = if total > 0 { used * bar_w / total } else { 0 };
            cv.rounded_rect_blend(cx, cy, bar_w, 18, 9, (255, 255, 255), 14);
            cv.rounded_rect_blend(cx, cy, fill.max(9), 18, 9, ACCENT, 230);
            cy += 30;
            let used_mib = (used as u64) * 4096 / (1024 * 1024);
            cv.text(&format!("{used_mib} MiB used of {total_mib} MiB   |   {cores} cores online"), cx, cy, DIM, Size::Size16, Weight::Regular);
        }
        2 => {
            // About
            let secs = t / 1000;
            for (k, v) in [
                ("System", "QuartzOS 0.1"),
                ("Kernel", "Rust (no_std), higher-half x86-64"),
                ("Firmware", "UEFI (our own bootloader)"),
            ] {
                cv.text(k, cx, cy, DIM, Size::Size16, Weight::Regular);
                cv.text(v, cx + 150, cy, INK, Size::Size16, Weight::Bold);
                cy += 34;
            }
            cv.text(&format!("Cores: {cores}"), cx, cy, INK, Size::Size16, Weight::Regular);
            cy += 30;
            cv.text(&format!("Uptime: {:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60), cx, cy, INK, Size::Size16, Weight::Regular);
            cy += 40;
            cv.text("Phases done: boot, CPU/interrupts, memory,", cx, cy, DIM, Size::Size16, Weight::Regular);
            cy += 28;
            cv.text("heap, scheduler, and this desktop.", cx, cy, DIM, Size::Size16, Weight::Regular);
        }
        3 => {
            // Files (placeholder)
            for name in ["/", "bin", "home", "docs", "readme.txt"] {
                cv.fill_rect(cx, cy + 4, 20, 16, APPS[3].color);
                cv.text(name, cx + 34, cy, INK, Size::Size20, Weight::Regular);
                cy += 40;
            }
        }
        _ => {
            // Settings (placeholder)
            for (k, v) in [("Theme", "Dark"), ("Animations", "On"), ("Scheduler", "Round-robin")] {
                cv.text(k, cx, cy, INK, Size::Size20, Weight::Regular);
                cv.text(v, cx + 260, cy, APPS[1].color, Size::Size20, Weight::Bold);
                cy += 44;
            }
        }
    }
}

/// Draw the dock; return the index the mouse is hovering, if any.
fn dock(cv: &mut Canvas, w: usize, h: usize, selected: usize, mx: usize, my: usize) -> Option<usize> {
    let n = APPS.len();
    let icon = 56usize;
    let gap = 18usize;
    let pad = 16usize;
    let dock_w = n * icon + (n - 1) * gap + pad * 2;
    let dock_h = icon + pad * 2;
    let dock_x = w / 2 - dock_w / 2;
    let dock_y = h - dock_h - 18;

    cv.rounded_rect_blend(dock_x, dock_y, dock_w, dock_h, 22, (255, 255, 255), 18);

    let mut hovered = None;
    for (i, app) in APPS.iter().enumerate() {
        let ix = dock_x + pad + i * (icon + gap);
        let iy = dock_y + pad;
        let over = mx >= ix && mx < ix + icon && my >= iy && my < iy + icon;
        if over {
            hovered = Some(i);
        }
        let grow = if over { 4 } else { 0 };
        cv.rounded_rect_blend(ix - grow, iy - grow, icon + grow * 2, icon + grow * 2, 14, app.color, if over { 255 } else { 220 });
        // first letter badge
        let ch = &app.name[..1];
        let gw = cv.text_width(ch, Size::Size32, Weight::Bold);
        cv.text(ch, ix + icon / 2 - gw / 2 + grow, iy + 8, (255, 255, 255), Size::Size32, Weight::Bold);
        if i == selected {
            cv.fill_rect(ix + icon / 2 - 3, dock_y + dock_h - 7, 6, 4, INK);
        }
    }
    hovered
}

fn cursor(cv: &mut Canvas, mx: usize, my: usize) {
    for (ry, row) in CURSOR.iter().enumerate() {
        for (rx, ch) in row.chars().enumerate() {
            match ch {
                '#' => cv.put(mx + rx, my + ry, (20, 22, 28)),
                '.' => cv.put(mx + rx, my + ry, (246, 248, 252)),
                _ => {}
            }
        }
    }
}
