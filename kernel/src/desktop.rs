//! QuartzOS desktop: a small window manager with real apps.
//!
//! Flat, warm (Gruvbox) theme — no gradients. Draggable windows with title bars
//! and close buttons, z-order/focus, a dock with pictogram icons, and apps:
//! a working Terminal (keyboard driven), Files, System Monitor, Settings, About.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use boot_protocol::Framebuffer;

use crate::gfx::{Canvas, Size, Weight};
use crate::terminal::{Sys, Terminal};
use crate::{apic, assets, kbd, mouse, pmm, sched};

type Rgb = (u8, u8, u8);

const BG: Rgb = (29, 32, 33);
const BAR: Rgb = (40, 37, 34);
const BODY: Rgb = (40, 40, 40);
const TITLE: Rgb = (60, 56, 54);
const TITLE_FOCUS: Rgb = (80, 73, 69);
const BORDER: Rgb = (102, 92, 84);
const TEXT: Rgb = (235, 219, 178);
const DIM: Rgb = (168, 153, 132);
const AMBER: Rgb = (250, 189, 47);
const GREEN: Rgb = (184, 187, 38);
const RED: Rgb = (251, 73, 52);
const AQUA: Rgb = (142, 192, 124);
const PURPLE: Rgb = (211, 134, 155);

const BAR_H: i32 = 28;
const TITLE_H: i32 = 32;

const APP_NAMES: [&str; 5] = ["Terminal", "Files", "Monitor", "Settings", "About"];

static MON_LAST: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

#[derive(Clone, Copy)]
struct Win {
    open: bool,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn default_wins() -> [Win; 5] {
    [
        Win { open: true, x: 90, y: 70, w: 700, h: 470 },   // Terminal
        Win { open: false, x: 150, y: 110, w: 470, h: 360 }, // Files
        Win { open: false, x: 190, y: 90, w: 540, h: 400 },  // Monitor
        Win { open: false, x: 230, y: 130, w: 460, h: 320 }, // Settings
        Win { open: false, x: 170, y: 80, w: 560, h: 420 },  // About
    ]
}

/// Run the desktop forever.
pub fn run(fb: &Framebuffer, cores: usize, total_mib: u64) -> ! {
    let mut cv = Canvas::new(fb);
    let (w, h) = (cv.width() as i32, cv.height() as i32);
    mouse::set_bounds(w, h);

    let sys = Sys { cores, total_mib };
    let mut wins = default_wins();
    let mut z: Vec<usize> = alloc::vec![0]; // Terminal focused at start
    let mut term = Terminal::new();
    let mut drag: Option<(usize, i32, i32)> = None;

    loop {
        let now = apic::now_ms();
        let (mx, my) = mouse::position();
        let down = mouse::left_down();
        let click = mouse::take_click();

        // Route typed keys to the Terminal when it is focused.
        let term_focused = z.last() == Some(&0);
        while let Some(c) = kbd::pop_char() {
            if term_focused {
                term.feed(c, sys);
            }
        }

        // Continue / end a window drag.
        if let Some((app, ox, oy)) = drag {
            if down {
                wins[app].x = (mx - ox).clamp(0, w - 60);
                wins[app].y = (my - oy).clamp(BAR_H, h - 60);
            } else {
                drag = None;
            }
        }

        // Handle a fresh click.
        if click {
            let mut handled = false;
            let order: Vec<usize> = z.iter().rev().copied().collect();
            for app in order {
                let win = wins[app];
                if inside(mx, my, win.x, win.y, win.w, win.h) {
                    raise(&mut z, app);
                    if inside(mx, my, win.x + win.w - 26, win.y + 6, 20, 20) {
                        close(&mut wins, &mut z, app);
                    } else if my < win.y + TITLE_H {
                        drag = Some((app, mx - win.x, my - win.y));
                    }
                    handled = true;
                    break;
                }
            }
            if !handled {
                if let Some(app) = dock_hit(mx, my, w, h) {
                    open_or_focus(&mut wins, &mut z, app);
                }
            }
        }

        // ---------- render ----------
        cv.fill(BG);
        // top bar
        cv.fill_rect(0, 0, w as usize, BAR_H as usize, BAR);
        cv.fill_rect(0, BAR_H as usize, w as usize, 1, BORDER); // hairline
        cv.text("QuartzOS", 14, 4, TEXT, Size::Size20, Weight::Bold);
        if let Some(&top) = z.last() {
            cv.text(APP_NAMES[top], 150, 6, DIM, Size::Size16, Weight::Regular);
        }
        let secs = now / 1000;
        let clock = fmt_time(secs);
        let cw = cv.text_width(&clock, Size::Size16, Weight::Bold);
        cv.text(&clock, w as usize - cw - 14, 6, TEXT, Size::Size16, Weight::Bold);

        // windows, bottom to top
        let order: Vec<usize> = z.clone();
        for &app in &order {
            let focused = z.last() == Some(&app);
            draw_window(&mut cv, app, wins[app], focused, &term, sys, now);
        }

        draw_dock(&mut cv, w, h, &wins, mx, my);
        draw_cursor(&mut cv, mx.max(0) as usize, my.max(0) as usize);
        cv.present();

        apic::delay_ms(16);
    }
}

fn fmt_time(secs: u64) -> alloc::string::String {
    alloc::format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

fn inside(px: i32, py: i32, x: i32, y: i32, w: i32, h: i32) -> bool {
    px >= x && px < x + w && py >= y && py < y + h
}

fn raise(z: &mut Vec<usize>, app: usize) {
    z.retain(|&a| a != app);
    z.push(app);
}

fn close(wins: &mut [Win; 5], z: &mut Vec<usize>, app: usize) {
    wins[app].open = false;
    z.retain(|&a| a != app);
}

fn open_or_focus(wins: &mut [Win; 5], z: &mut Vec<usize>, app: usize) {
    if !wins[app].open {
        wins[app].open = true;
    }
    raise(z, app);
}

fn outline(cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
    let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
    cv.fill_rect(x, y, w, 1, c);
    cv.fill_rect(x, y + h - 1, w, 1, c);
    cv.fill_rect(x, y, 1, h, c);
    cv.fill_rect(x + w - 1, y, 1, h, c);
}

#[allow(clippy::too_many_arguments)]
fn draw_window(cv: &mut Canvas, app: usize, win: Win, focused: bool, term: &Terminal, sys: Sys, now: u64) {
    if !win.open {
        return;
    }
    let (x, y, ww, hh) = (win.x, win.y, win.w, win.h);
    // soft shadow
    cv.fill_rect_blend((x + 6) as usize, (y + 10) as usize, ww as usize, hh as usize, (0, 0, 0), 70);
    // body + title
    cv.fill_rect(x as usize, y as usize, ww as usize, hh as usize, BODY);
    cv.fill_rect(x as usize, y as usize, ww as usize, TITLE_H as usize, if focused { TITLE_FOCUS } else { TITLE });
    outline(cv, x, y, ww, hh, BORDER);
    // close button
    let cbx = x + ww - 16;
    let cby = y + TITLE_H / 2;
    cv.fill_circle(cbx, cby, 7, if focused { RED } else { DIM });
    // title
    cv.text(APP_NAMES[app], (x + 14) as usize, (y + 6) as usize, if focused { TEXT } else { DIM }, Size::Size16, Weight::Bold);

    let bx = (x + 16) as usize;
    let by = (y + TITLE_H + 12) as usize;
    let bw = (ww - 32) as usize;
    let bh = (hh - TITLE_H - 24) as usize;
    render_app(cv, app, bx, by, bw, bh, term, sys, now);
}

#[allow(clippy::too_many_arguments)]
fn render_app(cv: &mut Canvas, app: usize, x: usize, y: usize, w: usize, h: usize, term: &Terminal, sys: Sys, now: u64) {
    match app {
        0 => term.render(cv, x, y, w, h, now),
        1 => {
            cv.text("ramfs  /", x, y, DIM, Size::Size16, Weight::Regular);
            let mut yy = y + 36;
            for name in ["readme.txt", "about.txt", "hello.txt"] {
                cv.fill_rect(x, yy + 3, 22, 16, AMBER);
                cv.fill_rect(x, yy, 11, 4, AMBER); // folder tab
                cv.text(name, x + 36, yy, TEXT, Size::Size20, Weight::Regular);
                yy += 38;
            }
        }
        2 => {
            cv.text("CPU threads", x, y, TEXT, Size::Size20, Weight::Bold);
            let mut yy = y + 40;
            let bar_w = w.saturating_sub(60);
            for i in 0..3 {
                let c = sched::WORKER_COUNTERS[i].load(Ordering::Relaxed);
                let delta = c.wrapping_sub(MON_LAST[i].load(Ordering::Relaxed));
                MON_LAST[i].store(c, Ordering::Relaxed);
                let fill = (delta.min(3_000_000) as usize * bar_w) / 3_000_000;
                cv.text(&alloc::format!("t{}", i + 1), x, yy, DIM, Size::Size16, Weight::Regular);
                cv.fill_rect(x + 40, yy + 2, bar_w, 14, TITLE);
                cv.fill_rect(x + 40, yy + 2, fill.max(6), 14, AQUA);
                yy += 30;
            }
            yy += 18;
            cv.text("Memory", x, yy, TEXT, Size::Size20, Weight::Bold);
            yy += 36;
            let (free, _u, total) = pmm::stats();
            let used = total - free;
            let bw2 = w.saturating_sub(8);
            let fill = if total > 0 { used * bw2 / total } else { 0 };
            cv.fill_rect(x, yy, bw2, 16, TITLE);
            cv.fill_rect(x, yy, fill.max(6), 16, AMBER);
            yy += 28;
            let used_mib = used as u64 * 4096 / (1024 * 1024);
            cv.text(&alloc::format!("{} / {} MiB   {} cores", used_mib, sys.total_mib, sys.cores), x, yy, DIM, Size::Size16, Weight::Regular);
        }
        3 => {
            let rows = [("Theme", "Gruvbox Dark", AMBER), ("Animations", "On", GREEN), ("Scheduler", "Round-robin", AQUA), ("Mouse", "PS/2", PURPLE)];
            let mut yy = y;
            for (k, v, col) in rows {
                cv.text(k, x, yy, TEXT, Size::Size20, Weight::Regular);
                cv.text(v, x + 240, yy, col, Size::Size20, Weight::Bold);
                yy += 46;
            }
        }
        _ => {
            cv.blit_rgba_scaled(x, y, 110, 110, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H);
            let tx = x + 130;
            cv.text("QuartzOS 0.1", tx, y + 8, TEXT, Size::Size24, Weight::Bold);
            cv.text("from-scratch x86-64 OS in Rust", tx, y + 44, DIM, Size::Size16, Weight::Regular);
            let secs = now / 1000;
            let mut yy = y + 130;
            for line in [
                alloc::format!("cores    {}", sys.cores),
                alloc::format!("memory   {} MiB", sys.total_mib),
                alloc::format!("uptime   {}", fmt_time(secs)),
            ] {
                cv.text(&line, x, yy, TEXT, Size::Size20, Weight::Regular);
                yy += 36;
            }
        }
    }
}

// ---------- dock ----------

fn dock_geom(w: i32, h: i32) -> (i32, i32, i32, i32, i32) {
    let n = 5i32;
    let icon = 56i32;
    let gap = 16i32;
    let pad = 14i32;
    let dw = n * icon + (n - 1) * gap + pad * 2;
    let dx = w / 2 - dw / 2;
    let dy = h - icon - pad * 2 - 14;
    (dx, dy, icon, gap, pad)
}

fn dock_hit(mx: i32, my: i32, w: i32, h: i32) -> Option<usize> {
    let (dx, dy, icon, gap, pad) = dock_geom(w, h);
    for i in 0..5i32 {
        let ix = dx + pad + i * (icon + gap);
        let iy = dy + pad;
        if inside(mx, my, ix, iy, icon, icon) {
            return Some(i as usize);
        }
    }
    None
}

fn draw_dock(cv: &mut Canvas, w: i32, h: i32, wins: &[Win; 5], mx: i32, my: i32) {
    let (dx, dy, icon, gap, pad) = dock_geom(w, h);
    let dw = 5 * icon + 4 * gap + pad * 2;
    let dh = icon + pad * 2;
    cv.fill_rect_blend((dx) as usize, dy as usize, dw as usize, dh as usize, (0, 0, 0), 90);
    cv.rounded_rect_blend(dx as usize, dy as usize, dw as usize, dh as usize, 16, (245, 240, 220), 10);
    outline(cv, dx, dy, dw, dh, BORDER);

    for i in 0..5usize {
        let ix = dx + pad + i as i32 * (icon + gap);
        let iy = dy + pad;
        let over = inside(mx, my, ix, iy, icon, icon);
        if over {
            cv.rounded_rect_blend(ix as usize, iy as usize, icon as usize, icon as usize, 12, (255, 255, 255), 22);
        }
        draw_icon(cv, i, ix, iy, icon);
        if wins[i].open {
            cv.fill_circle(ix + icon / 2, dy + dh - 4, 2, AMBER);
        }
    }
}

fn draw_icon(cv: &mut Canvas, app: usize, x: i32, y: i32, s: i32) {
    // rounded tile
    cv.rounded_rect_blend(x as usize, y as usize, s as usize, s as usize, 12, (35, 33, 32), 235);
    outline(cv, x, y, s, s, BORDER);
    let cx = x + s / 2;
    let cy = y + s / 2;
    match app {
        0 => {
            // Terminal: ">" + "_"
            cv.line(x + 16, y + 20, x + 24, cy, GREEN);
            cv.line(x + 24, cy, x + 16, y + s - 20, GREEN);
            cv.fill_rect((x + 28) as usize, (y + s - 22) as usize, 14, 3, GREEN);
        }
        1 => {
            // Files: folder
            cv.fill_rect((x + 14) as usize, (y + 22) as usize, s as usize - 28, s as usize - 36, AMBER);
            cv.fill_rect((x + 14) as usize, (y + 18) as usize, 18, 6, AMBER);
        }
        2 => {
            // Monitor: three bars
            let bx = x + 16;
            let base = y + s - 16;
            for (k, hgt) in [(0, 10), (1, 22), (2, 16)] {
                cv.fill_rect((bx + k * 10) as usize, (base - hgt) as usize, 7, hgt as usize, AQUA);
            }
        }
        3 => {
            // Settings: gear (circle + teeth + hole)
            cv.fill_circle(cx, cy, 14, DIM);
            for a in 0..8 {
                let (sx, sy) = TEETH[a];
                cv.fill_rect((cx + sx - 2) as usize, (cy + sy - 2) as usize, 4, 4, DIM);
            }
            cv.fill_circle(cx, cy, 5, (35, 33, 32));
        }
        _ => {
            // About: the gem logo
            cv.blit_rgba_scaled((x + 8) as usize, (y + 8) as usize, (s - 16) as usize, (s - 16) as usize, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H);
        }
    }
}

// Eight points around a circle for the gear teeth.
const TEETH: [(i32, i32); 8] = [(0, -18), (13, -13), (18, 0), (13, 13), (0, 18), (-13, 13), (-18, 0), (-13, -13)];

fn draw_cursor(cv: &mut Canvas, mx: usize, my: usize) {
    for (ry, row) in CURSOR.iter().enumerate() {
        for (rx, ch) in row.chars().enumerate() {
            match ch {
                '#' => cv.put(mx + rx, my + ry, (20, 20, 20)),
                '.' => cv.put(mx + rx, my + ry, (245, 245, 245)),
                _ => {}
            }
        }
    }
}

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
