//! Settings: system settings (a user-space GUI app).
//!
//! Every change goes to the desktop over the window protocol
//! (`SET_SETTING`) and is broadcast back to all apps, so the whole system
//! updates live. Pages: Appearance (accent, animations, shared-element
//! transitions), Cursor (theme), Display (brightness), Sound (volume), Apps
//! (running processes), About (system information).
//!
//! Switching pages uses a shared-element transition: the selected sidebar
//! highlight slides to the new row and the page header icon flies from the
//! sidebar into the page. Turn transitions off on the Appearance page.

#![no_std]
#![no_main]

use libquartz::abi::{pstate, win};
use libquartz::gui::{self, theme, Canvas, Event, Icon, Rect, Tween, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const INIT_W: i32 = 720;
const INIT_H: i32 = 480;

// Live window size (the window can be resized and maximized).
static WIN_W: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(INIT_W);
static WIN_H: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(INIT_H);
fn win_w() -> i32 {
    WIN_W.load(core::sync::atomic::Ordering::Relaxed)
}
fn win_h() -> i32 {
    WIN_H.load(core::sync::atomic::Ordering::Relaxed)
}
fn set_size(win: &Window) {
    WIN_W.store(win.w, core::sync::atomic::Ordering::Relaxed);
    WIN_H.store(win.h, core::sync::atomic::Ordering::Relaxed);
}
const SIDE: i32 = 210;

const PAGES: [(&str, Icon); 6] = [
    ("Appearance", Icon::Palette),
    ("Cursor", Icon::Cursor),
    ("Display", Icon::Sun),
    ("Sound", Icon::Speaker),
    ("Apps", Icon::Grid),
    ("About", Icon::Info),
];

const ACCENTS: [(u32, &str); 7] = [
    (0x0A84FF, "Blue"),
    (0x30C788, "Green"),
    (0xFF950A, "Orange"),
    (0xFF375F, "Pink"),
    (0xAF52DE, "Purple"),
    (0x5E5CE6, "Indigo"),
    (0x5A6068, "Graphite"),
];

const CURSORS: [&str; 3] = ["Midnight", "Snow", "Accent"];

struct App {
    win: Window,
    ui: Ui,
    page: usize,
    hl: Tween,       // sidebar highlight y (px)
    page_in: Tween,  // page transition 0..1000
    tg_anim: Tween,
    tg_trans: Tween,
    brightness: u32,
    volume: u32,
    procs_at: u64,
    procs: Vec<libquartz::abi::ProcInfo>,
}

fn main(_args: Args) -> i32 {
    let win = match Window::open("Settings", INIT_W as u32, INIT_H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("settings: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(600, 400);
    let s = win.settings;
    let mut app = App {
        win,
        ui: Ui::default(),
        page: 0,
        hl: Tween::new(row_y(0)),
        page_in: Tween::new(1000),
        tg_anim: Tween::new(if s.animations { 1000 } else { 0 }),
        tg_trans: Tween::new(if s.transitions { 1000 } else { 0 }),
        brightness: s.brightness,
        volume: s.volume,
        procs_at: 0,
        procs: Vec::new(),
    };
    app.run()
}

fn row_y(i: usize) -> i32 {
    52 + i as i32 * 40
}

impl App {
    fn run(&mut self) -> i32 {
        loop {
            let moving = self.hl.moving() || self.page_in.moving() || self.tg_anim.moving() || self.tg_trans.moving();
            let timeout = if moving { 16 } else if self.page == 4 { 1000 } else { 60_000 };
            let ev = match self.win.wait(Some(timeout)) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Settings(s) => {
                    // keep sliders in sync with changes made elsewhere
                    if !self.ui.down {
                        self.brightness = s.brightness;
                        self.volume = s.volume;
                    }
                }
                Event::Arrow(b'A') if self.page > 0 => self.go(self.page - 1),
                Event::Arrow(b'B') if self.page + 1 < PAGES.len() => self.go(self.page + 1),
                Event::Key(_) | Event::Arrow(_) | Event::Tick => {}
                e => self.ui.event(&e),
            }
            let anim = self.win.settings.animations;
            for t in [&mut self.hl, &mut self.page_in, &mut self.tg_anim, &mut self.tg_trans] {
                if anim {
                    t.step();
                } else {
                    t.jump(t.target);
                }
            }
            self.frame();
        }
    }

    fn go(&mut self, page: usize) {
        if page == self.page {
            return;
        }
        self.page = page;
        self.hl.to(row_y(page));
        if self.win.transitions() {
            self.page_in.jump(0);
            self.page_in.to(1000);
        } else {
            self.hl.jump(row_y(page));
        }
    }

    fn frame(&mut self) {
        set_size(&self.win);
        let s = self.win.settings;
        let accent = s.accent;
        let now = process::clock_ms();
        if self.page == 4 && now - self.procs_at > 1000 {
            self.procs = process::proc_list();
            self.procs_at = now;
        }
        let mut changes: Vec<(u32, u32)> = Vec::new();
        let mut goto = None;
        {
            let ui = &mut self.ui;
            let mut c = self.win.canvas();
            c.clear(theme::BG);
            c.fill(Rect::new(0, 0, SIDE, win_h()), theme::SIDEBAR);
            c.fill(Rect::new(SIDE, 0, 1, win_h()), theme::BORDER);
            c.text("Settings", 20, 16, 18, true, theme::INK);
            // animated selection highlight (shared element between rows)
            c.round(Rect::new(10, self.hl.cur, SIDE - 20, 34), 9, accent);
            for (i, (name, ic)) in PAGES.iter().enumerate() {
                let r = Rect::new(10, row_y(i), SIDE - 20, 34);
                let on_hl = (self.hl.cur - r.y).abs() < 17;
                if ui.row(&mut c, r, None, "", false, accent, !on_hl && i != self.page) {
                    goto = Some(i);
                }
                let fg = if on_hl { theme::WHITE } else { theme::INK };
                c.icon(*ic, r.x + 10, r.y + 7, 20, if on_hl { theme::WHITE } else { accent });
                c.text(name, r.x + 40, r.y + 9, 14, false, fg);
            }

            // page content slides/fades in
            let t = self.page_in.cur;
            let dx = (1000 - t) * 30 / 1000;
            let px = SIDE + 32 + dx;
            let (title, ic) = PAGES[self.page];
            // header icon flies from the sidebar row into the page header
            let from = Rect::new(20, row_y(self.page) + 7, 20, 20);
            let to = Rect::new(px, 26, 28, 28);
            let r = Rect::lerp(from, to, t);
            c.icon(ic, r.x, r.y, r.w.max(20), accent);
            if t > 300 {
                c.text(title, px + 40, 28, 22, true, theme::INK);
            }
            let mut y = 84;
            let card = |c: &mut Canvas, y: i32, h: i32| {
                let r = Rect::new(px - 8, y, win_w() - px - 24, h);
                c.round(r, 12, theme::CARD);
                c.stroke(r, 12, theme::BORDER);
                r
            };
            match self.page {
                0 => {
                    let r = card(&mut c, y, 112);
                    c.text("Accent color", r.x + 16, r.y + 14, 14, true, theme::INK);
                    for (i, (col, name)) in ACCENTS.iter().enumerate() {
                        let cx = r.x + 32 + i as i32 * 52;
                        let cy = r.y + 62;
                        let hit = Rect::new(cx - 20, cy - 20, 40, 40);
                        if *col == accent {
                            c.circle(cx, cy, 20, *col);
                            c.circle(cx, cy, 17, theme::WHITE);
                        }
                        c.circle(cx, cy, 15, *col);
                        if ui.clicked(hit) {
                            changes.push((win::S_ACCENT, *col));
                        }
                        if ui.hovered(hit) {
                            let w = gui::text_width(name, 12, false);
                            c.text(name, cx - w / 2, r.y + 88, 12, false, theme::DIM);
                        }
                    }
                    y += 128;
                    let r = card(&mut c, y, 124);
                    c.text("Animations", r.x + 16, r.y + 16, 14, true, theme::INK);
                    c.text("Window, panel and app animations", r.x + 16, r.y + 36, 12, false, theme::DIM);
                    let mut on = s.animations;
                    if ui.toggle(&mut c, r.x + r.w - 62, r.y + 18, &mut on, &mut self.tg_anim, s.animations) {
                        changes.push((win::S_ANIMATIONS, on as u32));
                    }
                    c.fill(Rect::new(r.x + 16, r.y + 62, r.w - 32, 1), theme::BORDER);
                    c.text("Shared-element transitions", r.x + 16, r.y + 76, 14, true, theme::INK);
                    c.text("Icons grow into windows; elements fly between views", r.x + 16, r.y + 96, 12, false, theme::DIM);
                    let mut on = s.transitions;
                    if ui.toggle(&mut c, r.x + r.w - 62, r.y + 78, &mut on, &mut self.tg_trans, s.animations) {
                        changes.push((win::S_TRANSITIONS, on as u32));
                    }
                }
                1 => {
                    let r = card(&mut c, y, 170);
                    c.text("Pointer style", r.x + 16, r.y + 14, 14, true, theme::INK);
                    for (i, name) in CURSORS.iter().enumerate() {
                        let b = Rect::new(r.x + 16 + i as i32 * 140, r.y + 44, 128, 108);
                        let sel = s.cursor_theme == i as u32;
                        c.round(b, 12, if sel { gui::blend(theme::CARD, accent, 120) } else if ui.hovered(b) { theme::HOVER } else { theme::BG });
                        c.stroke(b, 12, if sel { accent } else { theme::BORDER });
                        let (fill, edge) = match i {
                            1 => (theme::WHITE, gui::rgb(24, 24, 28)),
                            2 => (accent, theme::WHITE),
                            _ => (gui::rgb(18, 18, 22), theme::WHITE),
                        };
                        // preview: outline then fill
                        for (ox, oy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                            c.icon(Icon::Cursor, b.x + 44 + ox, b.y + 18 + oy, 40, edge);
                        }
                        c.icon(Icon::Cursor, b.x + 44, b.y + 18, 40, fill);
                        let w = gui::text_width(name, 13, sel);
                        c.text(name, b.x + (b.w - w) / 2, b.y + 80, 13, sel, theme::INK);
                        if ui.clicked(b) {
                            changes.push((win::S_CURSOR_THEME, i as u32));
                        }
                    }
                }
                2 => {
                    let r = card(&mut c, y, 96);
                    c.text("Brightness", r.x + 16, r.y + 16, 14, true, theme::INK);
                    c.icon(Icon::Sun, r.x + 16, r.y + 52, 20, theme::SUBINK);
                    let mut v = (self.brightness.saturating_sub(30)) * 100 / 70;
                    if ui.slider(&mut c, 1, Rect::new(r.x + 52, r.y + 52, r.w - 84, 20), &mut v, accent) {
                        self.brightness = 30 + v * 70 / 100;
                        changes.push((win::S_BRIGHTNESS, self.brightness));
                    }
                    y += 112;
                    let r = card(&mut c, y, 70);
                    c.text("Resolution", r.x + 16, r.y + 16, 14, true, theme::INK);
                    c.text("1280 x 800, 32-bit (UEFI GOP framebuffer)", r.x + 16, r.y + 38, 13, false, theme::DIM);
                }
                3 => {
                    let r = card(&mut c, y, 96);
                    c.text("Output volume", r.x + 16, r.y + 16, 14, true, theme::INK);
                    c.icon(Icon::Speaker, r.x + 16, r.y + 52, 20, theme::SUBINK);
                    let mut v = self.volume;
                    if ui.slider(&mut c, 2, Rect::new(r.x + 52, r.y + 52, r.w - 84, 20), &mut v, accent) {
                        self.volume = v;
                        changes.push((win::S_VOLUME, v));
                    }
                    y += 112;
                    let r = card(&mut c, y, 70);
                    c.text("Audio device", r.x + 16, r.y + 16, 14, true, theme::INK);
                    c.text("No audio driver yet - the level is saved for when there is one", r.x + 16, r.y + 38, 13, false, theme::DIM);
                }
                4 => {
                    let r = card(&mut c, y, win_h() - y - 24);
                    let hz = process::sys_info().tick_hz.max(1) as u64;
                    let cols = [16, 70, 240, 330, 420];
                    for (i, h) in ["PID", "Name", "State", "CPU", "Memory"].iter().enumerate() {
                        c.text(h, r.x + cols[i], r.y + 14, 12, true, theme::DIM);
                    }
                    let mut yy = r.y + 40;
                    for p in self.procs.iter().take(9) {
                        let st = match p.state {
                            pstate::RUNNING => "running",
                            pstate::READY => "ready",
                            pstate::BLOCKED => "waiting",
                            pstate::SLEEPING => "sleeping",
                            _ => "exited",
                        };
                        c.text(&format!("{}", p.pid), r.x + cols[0], yy, 13, false, theme::SUBINK);
                        c.text(p.name_str(), r.x + cols[1], yy, 13, true, theme::INK);
                        c.text(st, r.x + cols[2], yy, 13, false, theme::SUBINK);
                        c.text(&format!("{} ms", p.cpu_ticks * 1000 / hz), r.x + cols[3], yy, 13, false, theme::SUBINK);
                        c.text(&format!("{} KB", p.mem_pages * 4), r.x + cols[4], yy, 13, false, theme::SUBINK);
                        yy += 30;
                    }
                }
                _ => {
                    let i = process::sys_info();
                    let r = card(&mut c, y, 230);
                    let vendor = core::str::from_utf8(&i.cpu_vendor).unwrap_or("?");
                    let rows = [
                        ("Version", format!("QuartzOS 0.3 (ABI v{})", i.abi_version)),
                        ("Processor", format!("{vendor}, {} cores", i.cores)),
                        ("Memory", format!("{} MB total, {} MB free", i.mem_total >> 20, i.mem_free >> 20)),
                        ("Kernel heap", format!("{} / {} KB", i.kernel_heap_used / 1024, i.kernel_heap_total / 1024)),
                        ("Uptime", format!("{} min {} s", i.uptime_ms / 60000, (i.uptime_ms / 1000) % 60)),
                        ("Processes", format!("{}", i.process_count)),
                    ];
                    for (k, (a, b)) in rows.iter().enumerate() {
                        let yy = r.y + 18 + k as i32 * 34;
                        c.text(a, r.x + 16, yy, 14, false, theme::SUBINK);
                        c.text(b, r.x + 150, yy, 14, true, theme::INK);
                    }
                }
            }
            let hand = ui.hover_hand;
            ui.end_frame();
            drop(c);
            self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        }
        self.win.present();
        for (k, v) in changes {
            self.win.set_setting(k, v);
        }
        if let Some(p) = goto {
            self.go(p);
        }
    }
}
