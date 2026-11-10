//! QuartzOS desktop shell — light, frosted, macOS-inspired.
//!
//! A real photographic wallpaper, anti-aliased proportional UI text, a frosted
//! menu bar with a live clock and status glyphs, a frosted dock, a lock screen,
//! and a small window manager hosting real apps (Terminal, Files, Monitor,
//! Settings, About).

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};
use core::sync::atomic::{AtomicU64, Ordering};

use boot_protocol::Framebuffer;

use crate::gfx::Canvas;
use crate::terminal::{Sys, Terminal};
use crate::{apic, assets, font, kbd, mouse, pmm, rtc, sched};

type Rgb = (u8, u8, u8);

const INK: Rgb = (29, 29, 31);
const DIM: Rgb = (122, 122, 128);
const WIN_BODY: Rgb = (252, 252, 253);
const SIDEBAR: Rgb = (240, 241, 244);
const WIN_TITLE: Rgb = (236, 237, 240);
const BORDER: Rgb = (205, 207, 213);
const FROST: Rgb = (252, 252, 254);
const WHITE: Rgb = (255, 255, 255);
const TL_RED: Rgb = (255, 95, 86);
const TL_YEL: Rgb = (255, 189, 46);
const TL_GRN: Rgb = (39, 201, 63);

const SWATCHES: [Rgb; 6] = [
    (10, 132, 255),
    (52, 199, 89),
    (255, 149, 10),
    (255, 55, 95),
    (175, 82, 222),
    (90, 96, 102),
];

// font sizes (snap to nearest baked size in font.rs)
const F_SMALL: i32 = 13;
const F_MENU: i32 = 14;
const F_BODY: i32 = 16;
const F_HEAD: i32 = 18;
const F_BIG: i32 = 22;
const F_CLOCK: i32 = 64;

const BAR_H: i32 = 28;
const TITLE_H: i32 = 36;
const NOTIF_W: i32 = 344;

const APP_NAMES: [&str; 5] = ["Terminal", "Files", "Monitor", "Settings", "About"];
const MENU_WORDS: [&str; 5] = ["File", "Edit", "View", "Window", "Help"];
const SETTINGS_CATS: [&str; 4] = ["Appearance", "Display", "System", "About"];
const FAVORITES: [&str; 5] = ["Recents", "Applications", "Desktop", "Documents", "Downloads"];

static MON_LAST: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

#[derive(Clone, Copy)]
struct Win {
    open: bool,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

struct Notif {
    title: String,
    body: String,
}

struct Shell {
    w: i32,
    h: i32,
    sys: Sys,
    wins: [Win; 5],
    z: Vec<usize>,
    drag: Option<(usize, i32, i32)>,
    term: Terminal,
    notifs: Vec<Notif>,
    notif_open: bool,
    notif_pos: f32,
    notif_vel: f32,
    launcher_open: bool,
    accent: Rgb,
    set_cat: usize,
    animations: bool,
    last_toast_at: u64,
    locked: bool,
    clock: String,
    date: String,
    last_rtc_s: u64,
    mx: i32,
    my: i32,
}

pub fn run(fb: &Framebuffer, cores: usize, total_mib: u64) -> ! {
    let mut cv = Canvas::new(fb);
    let (w, h) = (cv.width() as i32, cv.height() as i32);
    mouse::set_bounds(w, h);

    let mut shell = Shell::new(w, h, Sys { cores, total_mib });
    shell.notify("Welcome to QuartzOS", "your desktop is ready");
    shell.notify("System", &format!("{cores} cores - {total_mib} MiB"));

    loop {
        let now = apic::now_ms();
        shell.update(now);
        shell.draw(&mut cv, now);
        cv.present();
        apic::delay_ms(16);
    }
}

impl Shell {
    fn new(w: i32, h: i32, sys: Sys) -> Self {
        let cx = w / 2;
        let wins = [
            Win { open: true, x: cx - 360, y: 96, w: 680, h: 440 },
            Win { open: false, x: cx - 300, y: 120, w: 600, h: 400 },
            Win { open: false, x: cx - 270, y: 110, w: 540, h: 400 },
            Win { open: false, x: cx - 290, y: 100, w: 580, h: 420 },
            Win { open: false, x: cx - 250, y: 120, w: 500, h: 380 },
        ];
        Shell {
            w,
            h,
            sys,
            wins,
            z: vec![0],
            drag: None,
            term: Terminal::new(),
            notifs: Vec::new(),
            notif_open: false,
            notif_pos: 0.0,
            notif_vel: 0.0,
            launcher_open: false,
            accent: SWATCHES[0],
            set_cat: 0,
            animations: true,
            last_toast_at: 0,
            locked: true,
            clock: "--:--".to_string(),
            date: String::new(),
            last_rtc_s: u64::MAX,
            mx: w / 2,
            my: h / 2,
        }
    }

    fn notify(&mut self, title: &str, body: &str) {
        self.notifs.push(Notif { title: title.to_string(), body: body.to_string() });
        if self.notifs.len() > 50 {
            self.notifs.remove(0);
        }
        self.last_toast_at = apic::now_ms();
    }

    fn refresh_clock(&mut self, now: u64) {
        let s = now / 1000;
        if s == self.last_rtc_s {
            return;
        }
        self.last_rtc_s = s;
        let dt = rtc::now();
        self.clock = format!("{:02}:{:02}", dt.hour, dt.min);
        self.date = format!(
            "{} {} {}",
            rtc::WDAY[dt.wday as usize % 7],
            rtc::MONTH[(dt.month as usize).saturating_sub(1).min(11)],
            dt.day
        );
    }

    fn update(&mut self, now: u64) {
        self.refresh_clock(now);
        let (mx, my) = mouse::position();
        self.mx = mx;
        self.my = my;
        let click = mouse::take_click();

        if self.locked {
            let key = kbd::pop_char().is_some();
            while kbd::pop_char().is_some() {}
            if key || click {
                self.locked = false;
                self.notify("Unlocked", "welcome back");
            }
            return;
        }

        let down = mouse::left_down();

        let term_focused = self.z.last() == Some(&0) && !self.launcher_open;
        while let Some(c) = kbd::pop_char() {
            if term_focused {
                self.term.feed(c, self.sys);
            }
        }

        if let Some((app, ox, oy)) = self.drag {
            if down {
                self.wins[app].x = (mx - ox).clamp(-self.wins[app].w + 120, self.w - 120);
                self.wins[app].y = (my - oy).clamp(BAR_H, self.h - 80);
            } else {
                self.drag = None;
            }
        }

        let target = if self.notif_open { 1.0 } else { 0.0 };
        if self.animations {
            self.notif_vel += (target - self.notif_pos) * 0.26;
            self.notif_vel *= 0.68;
            self.notif_pos = (self.notif_pos + self.notif_vel).clamp(0.0, 1.0);
        } else {
            self.notif_pos = target;
        }

        if click {
            self.handle_click();
        }
    }

    fn handle_click(&mut self) {
        let (mx, my) = (self.mx, self.my);
        // apple/logo region toggles the launcher
        if inside(mx, my, 6, 0, 120, BAR_H) {
            self.launcher_open = !self.launcher_open;
            self.notif_open = false;
            return;
        }
        if self.launcher_open {
            if let Some(i) = self.launcher_item_at(mx, my) {
                self.open_app(i);
            }
            self.launcher_open = false;
            return;
        }
        // clock / control-center cluster on the right toggles notifications
        if inside(mx, my, self.w - 150, 0, 150, BAR_H) {
            self.notif_open = !self.notif_open;
            return;
        }
        if self.notif_open {
            let nx = (self.w as f32 - self.notif_pos * NOTIF_W as f32) as i32;
            if mx >= nx {
                if inside(mx, my, self.w - 92, BAR_H + 18, 76, 28) {
                    self.notifs.clear();
                }
                return;
            }
            self.notif_open = false;
            return;
        }

        let order: Vec<usize> = self.z.iter().rev().copied().collect();
        for app in order {
            let win = self.wins[app];
            if !win.open {
                continue;
            }
            if inside(mx, my, win.x, win.y, win.w, win.h) {
                raise(&mut self.z, app);
                if inside(mx, my, win.x + 8, win.y + 8, 20, 20) {
                    self.wins[app].open = false;
                    self.z.retain(|&a| a != app);
                } else if my < win.y + TITLE_H {
                    self.drag = Some((app, mx - win.x, my - win.y));
                } else if app == 3 {
                    self.settings_click(win, mx, my);
                }
                return;
            }
        }

        if let Some(app) = dock_hit(mx, my, self.w, self.h) {
            self.open_app(app);
        }
    }

    fn open_app(&mut self, app: usize) {
        let was = self.wins[app].open;
        self.wins[app].open = true;
        raise(&mut self.z, app);
        if !was {
            self.notify("Opened", APP_NAMES[app]);
        }
    }

    fn launcher_item_at(&self, mx: i32, my: i32) -> Option<usize> {
        for i in 0..5 {
            if inside(mx, my, 12, BAR_H + 14 + i as i32 * 46, 232, 44) {
                return Some(i);
            }
        }
        None
    }

    fn settings_click(&mut self, win: Win, mx: i32, my: i32) {
        let bx = win.x + 18;
        let by = win.y + TITLE_H + 18;
        for i in 0..4 {
            if inside(mx, my, bx, by + i as i32 * 46, 160, 42) {
                self.set_cat = i;
                return;
            }
        }
        let cx = bx + 188;
        if self.set_cat == 0 {
            for i in 0..6 {
                if inside(mx, my, cx + i as i32 * 48, by + 44, 36, 36) {
                    self.accent = SWATCHES[i];
                    self.notify("Appearance", "accent color updated");
                    return;
                }
            }
            if inside(mx, my, cx, by + 140, 56, 32) {
                self.animations = !self.animations;
            }
        }
    }

    // ================= drawing =================
    fn draw(&self, cv: &mut Canvas, now: u64) {
        cv.blit_cover_rgb(assets::WALL_RGB, assets::WALL_W, assets::WALL_H);

        if self.locked {
            self.draw_lock(cv, now);
            draw_cursor(cv, self.mx.max(0) as usize, self.my.max(0) as usize);
            return;
        }

        for &app in &self.z {
            self.draw_window(cv, app, self.z.last() == Some(&app), now);
        }
        self.draw_dock(cv);
        self.draw_bar(cv);
        if self.launcher_open {
            self.draw_launcher(cv);
        }
        if self.notif_pos > 0.01 {
            self.draw_notifs(cv);
        }
        self.draw_toast(cv, now);
        draw_cursor(cv, self.mx.max(0) as usize, self.my.max(0) as usize);
    }

    fn draw_lock(&self, cv: &mut Canvas, now: u64) {
        // darken the wallpaper for contrast
        cv.fill_rect_blend(0, 0, self.w as usize, self.h as usize, (12, 14, 20), 150);
        let cxw = self.w;
        // big clock
        let cw = font::measure(&self.clock, F_CLOCK, true);
        font::draw(cv, &self.clock, (cxw - cw) / 2, self.h / 5, WHITE, F_CLOCK, true);
        let dw = font::measure(&self.date, F_BIG, false);
        font::draw(cv, &self.date, (cxw - dw) / 2, self.h / 5 + 78, (228, 230, 236), F_BIG, false);

        // logo + name mid
        let ls = 72;
        cv.blit_rgba_scaled(((cxw - ls) / 2) as usize, (self.h / 2 + 30) as usize, ls as usize, ls as usize, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H);
        let nw = font::measure("QuartzOS", F_HEAD, true);
        font::draw(cv, "QuartzOS", (cxw - nw) / 2, self.h / 2 + 30 + ls + 10, WHITE, F_HEAD, true);

        // pulsing hint
        let blink = ((now / 600) % 2) == 0;
        let hint = "Click or press any key to unlock";
        let hw = font::measure(hint, F_BODY, false);
        let a = if blink { (215, 217, 223) } else { (170, 173, 180) };
        font::draw(cv, hint, (cxw - hw) / 2, self.h - 70, a, F_BODY, false);
    }

    fn frost(&self, cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, blur: i32, radius: i32) {
        cv.box_blur(x.max(0) as usize, y.max(0) as usize, w as usize, h as usize, blur, 2);
        if radius > 0 {
            cv.rounded_rect_blend(x as usize, y as usize, w as usize, h as usize, radius as usize, FROST, 170);
            cv.rounded_rect_blend(x as usize, y as usize, w as usize, 1, radius as usize, WHITE, 150);
        } else {
            cv.fill_rect_blend(x as usize, y as usize, w as usize, h as usize, FROST, 170);
        }
    }

    fn draw_bar(&self, cv: &mut Canvas) {
        self.frost(cv, 0, 0, self.w, BAR_H, 3, 0);
        cv.fill_rect(0, BAR_H as usize, self.w as usize, 1, (0, 0, 0));
        cv.fill_rect_blend(0, BAR_H as usize, self.w as usize, 1, (0, 0, 0), 22);

        cv.blit_rgba_scaled(10, 6, 16, 16, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H);
        let app_name = self.z.last().map(|&t| APP_NAMES[t]).unwrap_or("Finder");
        let mut pen = font::draw(cv, app_name, 34, 6, INK, F_MENU, true) + 22;
        for word in MENU_WORDS {
            pen = font::draw(cv, word, pen, 6, (60, 60, 66), F_MENU, false) + 20;
        }

        // right status cluster
        let mut rx = self.w - 14;
        let cw = font::measure(&self.clock, F_MENU, true);
        rx -= cw;
        font::draw(cv, &self.clock, rx, 6, INK, F_MENU, true);
        rx -= 10;
        if !self.date.is_empty() {
            let dw = font::measure(&self.date, F_MENU, false);
            rx -= dw;
            font::draw(cv, &self.date, rx, 6, (60, 60, 66), F_MENU, false);
            rx -= 16;
        }
        rx -= 22;
        self.glyph_control_center(cv, rx, 8);
        rx -= 26;
        self.glyph_battery(cv, rx, 9);
        rx -= 24;
        self.glyph_wifi(cv, rx, 8);
        rx -= 24;
        self.glyph_bell(cv, rx, 7);
    }

    fn glyph_bell(&self, cv: &mut Canvas, x: i32, y: i32) {
        cv.fill_circle(x + 7, y + 7, 5, DIM);
        cv.fill_rect(x as usize + 1, y as usize + 7, 13, 4, DIM);
        cv.fill_circle(x + 7, y + 13, 2, DIM);
        if !self.notifs.is_empty() {
            cv.fill_circle(x + 13, y + 1, 3, self.accent);
        }
    }

    fn glyph_wifi(&self, cv: &mut Canvas, x: i32, y: i32) {
        // nested arcs approximated with ring segments
        for (r, a) in [(9i32, 110u8), (6, 150), (3, 220)] {
            for t in 0..=18 {
                let ang = t as f32 / 18.0 * core::f32::consts::PI; // 0..pi (upper)
                let px = x + 8 + (cos(ang) * r as f32) as i32;
                let py = y + 10 - (sin(ang) * r as f32) as i32;
                cv.blend(px.max(0) as usize, py.max(0) as usize, DIM, a);
            }
        }
        cv.fill_circle(x + 8, y + 10, 2, DIM);
    }

    fn glyph_battery(&self, cv: &mut Canvas, x: i32, y: i32) {
        cv.rounded_rect_blend(x as usize, y as usize, 22, 11, 3, DIM, 255);
        cv.rounded_rect_blend((x + 1) as usize, (y + 1) as usize, 20, 9, 2, FROST, 255);
        cv.rounded_rect_blend((x + 2) as usize, (y + 2) as usize, 15, 7, 2, TL_GRN, 255);
        cv.fill_rect((x + 23) as usize, (y + 3) as usize, 2, 5, DIM);
    }

    fn glyph_control_center(&self, cv: &mut Canvas, x: i32, y: i32) {
        for row in 0..2i32 {
            cv.rounded_rect_blend(x as usize, (y + row * 7) as usize, 18, 5, 2, DIM, 200);
            let kx = if row == 0 { x + 12 } else { x + 1 };
            cv.fill_circle(kx + 2, y + row * 7 + 2, 2, FROST);
        }
    }

    fn draw_launcher(&self, cv: &mut Canvas) {
        let (x, y, w, h) = (10i32, BAR_H + 8, 248i32, 5 * 46 + 20);
        soft_shadow(cv, x, y, w, h, 18);
        self.frost(cv, x, y, w, h, 4, 18);
        outline_round(cv, x, y, w, h, BORDER);
        for i in 0..5usize {
            let iy = y + 10 + i as i32 * 46;
            if inside(self.mx, self.my, x + 6, iy, 236, 44) {
                cv.rounded_rect_blend((x + 6) as usize, iy as usize, 236, 44, 11, self.accent, 45);
            }
            draw_icon(cv, i, x + 12, iy + 4, 36, self.accent);
            font::draw(cv, APP_NAMES[i], x + 60, iy + 11, INK, F_HEAD, false);
        }
    }

    fn draw_notifs(&self, cv: &mut Canvas) {
        let nx = (self.w as f32 - self.notif_pos * NOTIF_W as f32) as i32;
        let h = self.h - BAR_H;
        self.frost(cv, nx, BAR_H, NOTIF_W, h, 5, 0);
        cv.fill_rect(nx as usize, BAR_H as usize, 1, h as usize, BORDER);
        font::draw(cv, "Notifications", nx + 18, BAR_H + 16, INK, F_BIG, true);
        cv.rounded_rect_blend((self.w - 92) as usize, (BAR_H + 18) as usize, 76, 28, 14, self.accent, 240);
        font::draw_centered(cv, "Clear", self.w - 92, BAR_H + 23, 76, WHITE, F_SMALL, true);

        let mut cy = BAR_H + 58;
        let card_h: i32 = 62;
        for n in self.notifs.iter().rev().take(10) {
            soft_shadow(cv, nx + 14, cy, NOTIF_W - 28, card_h, 13);
            cv.rounded_rect_blend((nx + 14) as usize, cy as usize, (NOTIF_W - 28) as usize, card_h as usize, 13, WHITE, 255);
            cv.fill_circle(nx + 30, cy + 18, 4, self.accent);
            font::draw(cv, &n.title, nx + 44, cy + 10, INK, F_BODY, true);
            font::draw(cv, &n.body, nx + 44, cy + 32, DIM, F_SMALL, false);
            cy += card_h + 12;
            if cy > self.h - 20 {
                break;
            }
        }
        if self.notifs.is_empty() {
            font::draw(cv, "No notifications", nx + 18, BAR_H + 62, DIM, F_BODY, false);
        }
    }

    fn draw_toast(&self, cv: &mut Canvas, now: u64) {
        if self.notif_open || self.notifs.is_empty() || now.wrapping_sub(self.last_toast_at) > 3200 {
            return;
        }
        let n = self.notifs.last().unwrap();
        let (tw, tx, ty) = (310i32, self.w - 326, BAR_H + 14);
        soft_shadow(cv, tx, ty, tw, 62, 16);
        self.frost(cv, tx, ty, tw, 62, 5, 15);
        outline_round(cv, tx, ty, tw, 62, BORDER);
        cv.fill_circle(tx + 22, ty + 31, 4, self.accent);
        font::draw(cv, &n.title, tx + 36, ty + 12, INK, F_BODY, true);
        font::draw(cv, &n.body, tx + 36, ty + 34, DIM, F_SMALL, false);
    }

    fn draw_window(&self, cv: &mut Canvas, app: usize, focused: bool, now: u64) {
        let win = self.wins[app];
        if !win.open {
            return;
        }
        let (x, y, ww, hh) = (win.x, win.y, win.w, win.h);
        soft_shadow(cv, x, y, ww, hh, 15);
        cv.rounded_rect_blend(x as usize, y as usize, ww as usize, hh as usize, 15, WIN_BODY, 255);
        cv.rounded_rect_blend(x as usize, y as usize, ww as usize, TITLE_H as usize, 15, WIN_TITLE, 255);
        outline_round(cv, x, y, ww, hh, BORDER);
        cv.fill_rect((x + 1) as usize, (y + TITLE_H) as usize, (ww - 2) as usize, 1, BORDER);

        // traffic lights (top-left); red closes
        let lit = focused;
        cv.fill_circle(x + 18, y + TITLE_H / 2, 6, if lit { TL_RED } else { (210, 210, 214) });
        cv.fill_circle(x + 38, y + TITLE_H / 2, 6, if lit { TL_YEL } else { (210, 210, 214) });
        cv.fill_circle(x + 58, y + TITLE_H / 2, 6, if lit { TL_GRN } else { (210, 210, 214) });

        let title = APP_NAMES[app];
        font::draw_centered(cv, title, x, y + 9, ww, if focused { INK } else { DIM }, F_BODY, true);

        self.render_app(cv, app, x, y + TITLE_H, ww, hh - TITLE_H, now);
    }

    fn render_app(&self, cv: &mut Canvas, app: usize, x: i32, y: i32, w: i32, h: i32, now: u64) {
        match app {
            0 => {
                let px = (x + 18) as usize;
                let py = (y + 14) as usize;
                self.term.render(cv, px, py, (w - 36) as usize, (h - 28) as usize, now, self.accent);
            }
            1 => self.render_finder(cv, x, y, w, h),
            2 => self.render_monitor(cv, x + 22, y + 18, w - 44),
            3 => self.render_settings(cv, x + 18, y + 18, now),
            _ => self.render_about(cv, x + 24, y + 22, now),
        }
    }

    fn render_finder(&self, cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32) {
        let sb = 172; // sidebar width
        cv.fill_rect(x as usize, y as usize, sb as usize, h as usize, SIDEBAR);
        cv.fill_rect((x + sb) as usize, y as usize, 1, h as usize, BORDER);

        font::draw(cv, "Favorites", x + 16, y + 14, DIM, F_SMALL, true);
        for (i, name) in FAVORITES.iter().enumerate() {
            let iy = y + 36 + i as i32 * 32;
            let sel = i == 0;
            if sel {
                cv.rounded_rect_blend((x + 8) as usize, iy as usize, (sb - 16) as usize, 28, 7, self.accent, 255);
            }
            // little folder chip
            let chip = if sel { WHITE } else { self.accent };
            cv.rounded_rect_blend((x + 16) as usize, (iy + 7) as usize, 16, 13, 3, chip, 255);
            cv.rounded_rect_blend((x + 16) as usize, (iy + 5) as usize, 8, 4, 2, chip, 255);
            font::draw(cv, name, x + 42, iy + 6, if sel { WHITE } else { INK }, F_BODY, false);
        }

        // main pane: file grid
        let gx = x + sb + 24;
        font::draw(cv, "Recents", gx, y + 14, INK, F_HEAD, true);
        let files = ["readme.txt", "about.txt", "hello.txt", "quartz.cfg", "notes.md", "logo.png"];
        let cols = ((w - sb - 48) / 108).max(1);
        for (i, name) in files.iter().enumerate() {
            let cxp = gx + (i as i32 % cols) * 108;
            let cyp = y + 48 + (i as i32 / cols) * 108;
            // document icon
            cv.rounded_rect_blend(cxp as usize, cyp as usize, 58, 72, 8, WHITE, 255);
            outline_round(cv, cxp, cyp, 58, 72, BORDER);
            // folded corner
            cv.fill_rect((cxp + 42) as usize, cyp as usize, 16, 16, SIDEBAR);
            cv.line(cxp + 42, cyp, cxp + 58, cyp + 16, BORDER);
            for r in 0..4 {
                cv.fill_rect((cxp + 10) as usize, (cyp + 26 + r * 9) as usize, 38, 3, (214, 216, 222));
            }
            font::draw_centered(cv, name, cxp - 24, cyp + 80, 106, INK, F_SMALL, false);
        }
    }

    fn render_monitor(&self, cv: &mut Canvas, x: i32, y: i32, w: i32) {
        font::draw(cv, "CPU threads", x, y, INK, F_HEAD, true);
        let mut yy = y + 40;
        let bar_w = (w - 60).max(40) as usize;
        for i in 0..3 {
            let c = sched::WORKER_COUNTERS[i].load(Ordering::Relaxed);
            let delta = c.wrapping_sub(MON_LAST[i].load(Ordering::Relaxed));
            MON_LAST[i].store(c, Ordering::Relaxed);
            let fill = (delta.min(3_000_000) as usize * bar_w) / 3_000_000;
            font::draw(cv, &format!("t{}", i + 1), x, yy, DIM, F_BODY, false);
            cv.rounded_rect_blend((x + 40) as usize, (yy + 2) as usize, bar_w, 14, 7, (226, 228, 234), 255);
            cv.rounded_rect_blend((x + 40) as usize, (yy + 2) as usize, fill.max(10), 14, 7, SWATCHES[1], 255);
            yy += 34;
        }
        yy += 16;
        font::draw(cv, "Memory", x, yy, INK, F_HEAD, true);
        yy += 38;
        let (free, _u, total) = pmm::stats();
        let used = total - free;
        let bw2 = (w - 8).max(40) as usize;
        let fill = if total > 0 { used * bw2 / total } else { 0 };
        cv.rounded_rect_blend(x as usize, yy as usize, bw2, 16, 8, (226, 228, 234), 255);
        cv.rounded_rect_blend(x as usize, yy as usize, fill.max(10), 16, 8, self.accent, 255);
        yy += 28;
        let used_mib = used as u64 * 4096 / (1024 * 1024);
        font::draw(cv, &format!("{} / {} MiB used  -  {} cores", used_mib, self.sys.total_mib, self.sys.cores), x, yy, DIM, F_BODY, false);
    }

    fn render_settings(&self, cv: &mut Canvas, x: i32, y: i32, now: u64) {
        for (i, name) in SETTINGS_CATS.iter().enumerate() {
            let iy = y + i as i32 * 46;
            if i == self.set_cat {
                cv.rounded_rect_blend(x as usize, iy as usize, 160, 42, 10, self.accent, 255);
            }
            font::draw(cv, name, x + 14, iy + 11, if i == self.set_cat { WHITE } else { INK }, F_BODY, false);
        }
        let cx = x + 188;
        match self.set_cat {
            0 => {
                font::draw(cv, "Accent color", cx, y, INK, F_HEAD, true);
                for (i, sw) in SWATCHES.iter().enumerate() {
                    let sx = cx + i as i32 * 48;
                    cv.fill_circle(sx + 18, y + 44 + 18, 18, *sw);
                    if *sw == self.accent {
                        cv.fill_circle(sx + 18, y + 44 + 18, 21, WHITE);
                        cv.fill_circle(sx + 18, y + 44 + 18, 18, *sw);
                    }
                }
                font::draw(cv, "Animations", cx, y + 112, INK, F_BODY, false);
                let on = self.animations;
                cv.rounded_rect_blend(cx as usize, (y + 138) as usize, 56, 32, 16, if on { SWATCHES[1] } else { (200, 202, 208) }, 255);
                let knob = if on { cx + 27 } else { cx + 3 };
                cv.fill_circle(knob + 13, y + 138 + 16, 13, WHITE);
            }
            1 => {
                let mut yy = y;
                for (k, v) in [("Resolution", format!("{} x {}", self.w, self.h)), ("Color depth", "32-bit".to_string()), ("Backend", "GOP framebuffer".to_string())] {
                    font::draw(cv, k, cx, yy, DIM, F_BODY, false);
                    font::draw(cv, &v, cx + 190, yy, INK, F_BODY, true);
                    yy += 44;
                }
            }
            2 => {
                let (free, _u, total) = pmm::stats();
                let used_mib = (total - free) as u64 * 4096 / (1024 * 1024);
                let secs = now / 1000;
                let mut yy = y;
                for (k, v) in [
                    ("Cores", format!("{}", self.sys.cores)),
                    ("Memory", format!("{} / {} MiB", used_mib, self.sys.total_mib)),
                    ("Uptime", fmt_time(secs)),
                    ("Scheduler", "preemptive round-robin".to_string()),
                ] {
                    font::draw(cv, k, cx, yy, DIM, F_BODY, false);
                    font::draw(cv, &v, cx + 190, yy, INK, F_BODY, true);
                    yy += 44;
                }
            }
            _ => {
                cv.blit_rgba_scaled(cx as usize, y as usize, 92, 92, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H);
                font::draw(cv, "QuartzOS 0.1", cx + 112, y + 12, INK, F_BIG, true);
                font::draw(cv, "Built from scratch in Rust.", cx + 112, y + 50, DIM, F_BODY, false);
            }
        }
    }

    fn render_about(&self, cv: &mut Canvas, x: i32, y: i32, now: u64) {
        cv.blit_rgba_scaled(x as usize, y as usize, 118, 118, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H);
        let tx = x + 138;
        font::draw(cv, "QuartzOS", tx, y + 10, INK, F_CLOCK / 2, true);
        font::draw(cv, "Version 0.1  -  x86-64", tx, y + 56, DIM, F_BODY, false);
        let secs = now / 1000;
        let mut yy = y + 120;
        for (k, v) in [
            ("Chip", format!("{} logical cores", self.sys.cores)),
            ("Memory", format!("{} MiB", self.sys.total_mib)),
            ("Uptime", fmt_time(secs)),
            ("Graphics", format!("{} x {} GOP", self.w, self.h)),
        ] {
            font::draw(cv, k, x, yy, DIM, F_BODY, false);
            font::draw(cv, &v, x + 120, yy, INK, F_BODY, true);
            yy += 36;
        }
    }

    fn draw_dock(&self, cv: &mut Canvas) {
        let (dx, dy, icon, gap, pad) = dock_geom(self.w, self.h);
        let dw = 5 * icon + 4 * gap + pad * 2;
        let dh = icon + pad * 2;
        soft_shadow(cv, dx, dy, dw, dh, 24);
        self.frost(cv, dx, dy, dw, dh, 5, 24);
        outline_round(cv, dx, dy, dw, dh, BORDER);
        for i in 0..5usize {
            let ix = dx + pad + i as i32 * (icon + gap);
            let iy = dy + pad;
            let grow = if inside(self.mx, self.my, ix, iy - 6, icon, icon + 6) { 5 } else { 0 };
            draw_icon(cv, i, ix - grow, iy - grow, icon + grow * 2, self.accent);
            if self.wins[i].open {
                cv.fill_circle(ix + icon / 2, dy + dh - 3, 2, (60, 60, 66));
            }
        }
    }
}

// ---------- helpers ----------

fn fmt_time(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

fn inside(px: i32, py: i32, x: i32, y: i32, w: i32, h: i32) -> bool {
    px >= x && px < x + w && py >= y && py < y + h
}

fn raise(z: &mut Vec<usize>, app: usize) {
    z.retain(|&a| a != app);
    z.push(app);
}

fn outline_round(cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
    let (xa, ya) = (x.max(0) as usize, y.max(0) as usize);
    let (w, h) = (w as usize, h as usize);
    cv.fill_rect(xa + 6, ya, w.saturating_sub(12), 1, c);
    cv.fill_rect(xa + 6, ya + h - 1, w.saturating_sub(12), 1, c);
    cv.fill_rect(xa, ya + 6, 1, h.saturating_sub(12), c);
    cv.fill_rect(xa + w - 1, ya + 6, 1, h.saturating_sub(12), c);
}

/// Layered soft shadow under a rounded rect.
fn soft_shadow(cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, radius: usize) {
    for i in 1..=8i32 {
        let a = (24 - i * 3).max(3) as u8;
        cv.rounded_rect_blend((x - i) as usize, (y - i + 5) as usize, (w + 2 * i) as usize, (h + 2 * i) as usize, radius + i as usize, (0, 0, 0), a);
    }
}

fn dock_geom(w: i32, h: i32) -> (i32, i32, i32, i32, i32) {
    let (icon, gap, pad) = (56i32, 20i32, 12i32);
    let dw = 5 * icon + 4 * gap + pad * 2;
    (w / 2 - dw / 2, h - icon - pad * 2 - 14, icon, gap, pad)
}

fn dock_hit(mx: i32, my: i32, w: i32, h: i32) -> Option<usize> {
    let (dx, dy, icon, gap, pad) = dock_geom(w, h);
    for i in 0..5i32 {
        if inside(mx, my, dx + pad + i * (icon + gap), dy + pad, icon, icon) {
            return Some(i as usize);
        }
    }
    None
}

/// Colorful rounded app icons (iOS-style) with white glyphs.
fn draw_icon(cv: &mut Canvas, app: usize, x: i32, y: i32, s: i32, accent: Rgb) {
    let tile: Rgb = match app {
        0 => (38, 38, 42),
        1 => accent,
        2 => (52, 199, 89),
        3 => (118, 120, 128),
        _ => WHITE,
    };
    if app != 4 {
        cv.rounded_rect_blend(x as usize, y as usize, s as usize, s as usize, (s / 4) as usize, tile, 255);
        cv.rounded_rect_blend(x as usize, y as usize, s as usize, (s / 2) as usize, (s / 4) as usize, WHITE, 16);
    }
    let (cx, cy) = (x + s / 2, y + s / 2);
    match app {
        0 => {
            cv.line(x + s / 4, y + s / 3, x + s / 4 + 9, cy, (120, 255, 170));
            cv.line(x + s / 4 + 9, cy, x + s / 4, y + 2 * s / 3, (120, 255, 170));
            cv.fill_rect((x + s / 2) as usize, (y + 2 * s / 3 - 2) as usize, 13, 3, (120, 255, 170));
        }
        1 => {
            cv.rounded_rect_blend((x + 14) as usize, (y + 20) as usize, (s - 28) as usize, (s - 32) as usize, 4, WHITE, 255);
            cv.rounded_rect_blend((x + 14) as usize, (y + 15) as usize, 20, 8, 3, WHITE, 255);
        }
        2 => {
            let base = y + s - 17;
            for (k, hgt) in [(0, 10), (1, 22), (2, 16)] {
                cv.rounded_rect_blend((x + 16 + k * 11) as usize, (base - hgt) as usize, 8, hgt as usize, 2, WHITE, 255);
            }
        }
        3 => {
            cv.fill_circle(cx, cy, 13, WHITE);
            for (sx, sy) in TEETH {
                cv.fill_rect((cx + sx - 2) as usize, (cy + sy - 2) as usize, 4, 4, WHITE);
            }
            cv.fill_circle(cx, cy, 5, tile);
        }
        _ => cv.blit_rgba_scaled(x as usize, y as usize, s as usize, s as usize, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H),
    }
}

const TEETH: [(i32, i32); 8] = [(0, -16), (11, -11), (16, 0), (11, 11), (0, 16), (-11, 11), (-16, 0), (-11, -11)];

fn draw_cursor(cv: &mut Canvas, mx: usize, my: usize) {
    for (ry, row) in CURSOR.iter().enumerate() {
        for (rx, ch) in row.chars().enumerate() {
            match ch {
                '#' => cv.put(mx + rx, my + ry, (30, 30, 34)),
                '.' => cv.put(mx + rx, my + ry, WHITE),
                _ => {}
            }
        }
    }
}

const CURSOR: [&str; 16] = [
    "#", "##", "#.#", "#..#", "#...#", "#....#", "#.....#", "#......#", "#.......#", "#....####", "#..#..#", "#.# #..#", "##  #..#", "#    #..#", "     #..#", "     #..#",
];

// tiny trig for the wifi glyph (no libm)
fn cos(x: f32) -> f32 {
    sin(x + core::f32::consts::FRAC_PI_2)
}
fn sin(x: f32) -> f32 {
    // wrap to [-pi, pi]
    let tau = core::f32::consts::PI * 2.0;
    let mut x = x % tau;
    if x > core::f32::consts::PI {
        x -= tau;
    } else if x < -core::f32::consts::PI {
        x += tau;
    }
    // Bhaskara-ish approximation is rough near edges; use Taylor (good for our range)
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 + x2 * x2 / 120.0 - x2 * x2 * x2 / 5040.0)
}
