//! Clock: an analog and digital clock, a stopwatch with laps, and a
//! countdown timer that posts a notification when it ends (a user-space GUI
//! app).
//!
//! The time comes from the real-time clock (`TIME_NOW`) as the firmware keeps
//! it; there are no time zones yet. The stopwatch and timer use the
//! monotonic millisecond clock and keep running while the window is
//! minimised or showing another tab.

#![no_std]
#![no_main]

use libquartz::abi::{win, DateTime};
use libquartz::gui::{self, rgb, theme, Canvas, Event, Icon, Rect, Rgb, Tween, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const W: i32 = 440;
const H: i32 = 520;
const TABS: [&str; 3] = ["Clock", "Stopwatch", "Timer"];
const SEG: Rect = Rect::new((W - 300) / 2, 16, 300, 34);
const PRESETS: [u64; 6] = [1, 3, 5, 10, 15, 30];
const RED: Rgb = rgb(230, 72, 64);
const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

#[derive(Default)]
struct Stopwatch {
    /// Time accumulated before the current run.
    base: u64,
    /// Start of the current run, if running.
    since: Option<u64>,
    /// Lap end times (cumulative).
    laps: Vec<u64>,
    scroll: usize,
}

impl Stopwatch {
    fn elapsed(&self, now: u64) -> u64 {
        self.base + self.since.map_or(0, |s| now - s)
    }
}

struct Timer {
    /// Chosen length in minutes.
    minutes: u64,
    /// Running: deadline. Paused: remaining ms in `paused`.
    deadline: Option<u64>,
    paused: Option<u64>,
    total: u64,
    done_at: Option<u64>,
}

impl Timer {
    fn active(&self) -> bool {
        self.deadline.is_some() || self.paused.is_some()
    }
    fn remaining(&self, now: u64) -> u64 {
        match (self.deadline, self.paused) {
            (Some(d), _) => d.saturating_sub(now),
            (None, Some(p)) => p,
            _ => self.minutes * 60_000,
        }
    }
}

struct App {
    win: Window,
    ui: Ui,
    tab: usize,
    seg: Tween,
    sw: Stopwatch,
    timer: Timer,
    /// What the last frame showed, to skip identical redraws.
    shown: (usize, u64, i32),
}

fn main(_args: Args) -> i32 {
    let win = match Window::open("Clock", W as u32, H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("clock: no window service: {}\n", e.name()));
            return 1;
        }
    };
    let mut app = App {
        win,
        ui: Ui::default(),
        tab: 0,
        seg: Tween::new(0),
        sw: Stopwatch::default(),
        timer: Timer { minutes: 5, deadline: None, paused: None, total: 0, done_at: None },
        shown: (usize::MAX, 0, 0),
    };
    app.run()
}

fn two(n: u64) -> String {
    format!("{:02}", n)
}

/// mm:ss.cc, or h:mm:ss.cc past an hour.
fn fmt_sw(ms: u64) -> String {
    let cs = ms / 10 % 100;
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{}:{}.{}", s / 3600, two(s / 60 % 60), two(s % 60), two(cs))
    } else {
        format!("{}:{}.{}", two(s / 60), two(s % 60), two(cs))
    }
}

/// mm:ss, or h:mm:ss; rounds up so a timer shows 0:00 only when done.
fn fmt_timer(ms: u64) -> String {
    let s = ms.div_ceil(1000);
    if s >= 3600 {
        format!("{}:{}:{}", s / 3600, two(s / 60 % 60), two(s % 60))
    } else {
        format!("{}:{}", two(s / 60), two(s % 60))
    }
}

impl App {
    fn run(&mut self) -> i32 {
        loop {
            let now = process::clock_ms();
            self.check_timer(now);
            self.frame(now);
            let timeout = self.timeout(process::clock_ms());
            let ev = match self.win.wait(timeout) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Key(k) => self.key(k),
                Event::Wheel(d) if self.tab == 1 => {
                    let max = self.sw.laps.len().saturating_sub(5);
                    self.sw.scroll = (self.sw.scroll as i32 + d).clamp(0, max as i32) as usize;
                    self.shown.0 = usize::MAX;
                }
                Event::Settings(_) => self.shown.0 = usize::MAX,
                Event::Tick | Event::Wheel(_) | Event::Arrow(_) => {}
                e => {
                    self.ui.event(&e);
                    self.shown.0 = usize::MAX;
                }
            }
        }
    }

    /// How long to sleep before the display next changes.
    fn timeout(&self, now: u64) -> Option<u64> {
        if self.seg.moving() {
            return Some(16);
        }
        let mut t: Option<u64> = None;
        let mut take = |v: u64| t = Some(t.map_or(v, |x| x.min(v)));
        match self.tab {
            0 => take(250),
            1 if self.sw.since.is_some() => take(33),
            _ => {}
        }
        if let Some(d) = self.timer.deadline {
            // wake for the deadline even on other tabs; tick each second here
            let left = d.saturating_sub(now);
            take(if self.tab == 2 { (left % 1000).max(1).min(250) } else { left.max(1) });
        }
        if self.timer.done_at.is_some() && self.tab == 2 {
            take(100);
        }
        t
    }

    fn check_timer(&mut self, now: u64) {
        if let Some(d) = self.timer.deadline {
            if now >= d {
                self.timer.deadline = None;
                self.timer.done_at = Some(now);
                let m = self.timer.total / 60_000;
                let what = if m == 1 { String::from("1 minute") } else if m > 0 { format!("{m} minutes") } else { String::from("Timer") };
                self.win.notify("Timer done", &format!("Your {what} timer has finished."));
                self.shown.0 = usize::MAX;
            }
        }
    }

    fn key(&mut self, k: u8) {
        match k {
            b'1' => self.set_tab(0),
            b'2' => self.set_tab(1),
            b'3' => self.set_tab(2),
            b' ' => match self.tab {
                1 => self.sw_toggle(),
                2 => self.timer_toggle(),
                _ => {}
            },
            b'l' | b'L' if self.tab == 1 => self.sw_lap_or_reset(),
            _ => {}
        }
        self.shown.0 = usize::MAX;
    }

    fn set_tab(&mut self, t: usize) {
        self.tab = t;
        self.seg.to(t as i32 * 1000);
        if !self.win.transitions() {
            self.seg.jump(t as i32 * 1000);
        }
    }

    fn sw_toggle(&mut self) {
        let now = process::clock_ms();
        match self.sw.since.take() {
            Some(s) => self.sw.base += now - s,
            None => self.sw.since = Some(now),
        }
    }

    fn sw_lap_or_reset(&mut self) {
        let now = process::clock_ms();
        if self.sw.since.is_some() {
            self.sw.laps.push(self.sw.elapsed(now));
            self.sw.scroll = 0;
        } else {
            self.sw = Stopwatch::default();
        }
    }

    fn timer_toggle(&mut self) {
        let now = process::clock_ms();
        let t = &mut self.timer;
        if t.done_at.take().is_some() {
            return;
        }
        match (t.deadline, t.paused) {
            (Some(d), _) => {
                t.paused = Some(d.saturating_sub(now));
                t.deadline = None;
            }
            (None, Some(p)) => {
                t.deadline = Some(now + p);
                t.paused = None;
            }
            _ => {
                t.total = t.minutes * 60_000;
                t.deadline = Some(now + t.total);
            }
        }
    }

    fn frame(&mut self, now: u64) {
        self.seg.step();
        let dt = process::time_now();
        // Skip the redraw when nothing visible changed.
        let key = match self.tab {
            0 => dt.sec as u64 + dt.min as u64 * 60 + dt.hour as u64 * 3600,
            1 => self.sw.elapsed(now) / 10,
            _ => self.timer.remaining(now).div_ceil(1000) * 16 + self.timer.done_at.map_or(0, |d| (now - d) / 500 % 2),
        };
        let state = (self.tab, key, self.seg.cur);
        if state == self.shown {
            return;
        }
        self.shown = state;

        let accent = self.win.accent();
        let mut act: Option<u32> = None;
        let hand;
        {
            let ui = &mut self.ui;
            let mut c = self.win.canvas();
            c.clear(theme::BG);

            // segmented control with a sliding selection
            c.round(SEG, 9, theme::TRACK);
            let sw = SEG.w / 3;
            let sx = SEG.x + 2 + (sw * self.seg.cur / 1000);
            let sel = Rect::new(sx, SEG.y + 2, sw - 4, SEG.h - 4);
            c.shadow(sel, 7);
            c.round(sel, 7, theme::CARD);
            for (i, name) in TABS.iter().enumerate() {
                let r = Rect::new(SEG.x + i as i32 * sw, SEG.y, sw, SEG.h);
                if ui.clicked(r) {
                    act = Some(100 + i as u32);
                }
                c.text_centered(name, r, 13, i == self.tab, if i == self.tab { theme::INK } else { theme::SUBINK });
            }

            match self.tab {
                0 => draw_clock(&mut c, &dt, accent),
                1 => {
                    if let Some(a) = draw_stopwatch(&mut c, ui, &self.sw, now, accent) {
                        act = Some(a);
                    }
                }
                _ => {
                    if let Some(a) = draw_timer(&mut c, ui, &self.timer, now, accent) {
                        act = Some(a);
                    }
                }
            }
            hand = ui.hover_hand;
            ui.end_frame();
        }
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.present();

        if let Some(a) = act {
            match a {
                100..=102 => self.set_tab((a - 100) as usize),
                1 => self.sw_toggle(),
                2 => self.sw_lap_or_reset(),
                10 => self.timer_toggle(),
                11 => {
                    self.timer.deadline = None;
                    self.timer.paused = None;
                    self.timer.done_at = None;
                }
                12 => self.timer.minutes = self.timer.minutes.saturating_sub(1).max(1),
                13 => self.timer.minutes = (self.timer.minutes + 1).min(180),
                20..=29 => self.timer.minutes = PRESETS[(a - 20) as usize],
                _ => {}
            }
            self.shown.0 = usize::MAX;
            self.frame(process::clock_ms());
        }
    }
}

fn draw_clock(c: &mut Canvas, dt: &DateTime, accent: Rgb) {
    let (cx, cy, r) = (W / 2, 232, 150);
    c.shadow(Rect::new(cx - r, cy - r, 2 * r, 2 * r), r);
    c.circle(cx, cy, r, theme::CARD);
    c.ring(cx, cy, r, theme::BORDER);
    // minute and hour marks
    for i in 0..60 {
        let (dx, dy) = gui::dial(i);
        let (outer, inner, width, col) = if i % 5 == 0 { (r - 10, r - 24, 40, theme::INK) } else { (r - 10, r - 16, 16, theme::DIM) };
        c.line16(
            cx * 16 + 8 + dx * outer * 16 / 10000,
            cy * 16 + 8 + dy * outer * 16 / 10000,
            cx * 16 + 8 + dx * inner * 16 / 10000,
            cy * 16 + 8 + dy * inner * 16 / 10000,
            width,
            col,
        );
    }
    for h in 1..=12 {
        let (dx, dy) = gui::dial(h * 5);
        let rr = r - 42;
        let s = format!("{h}");
        let tw = gui::text_width(&s, 16, false);
        let lh = gui::line_height(16);
        c.text(&s, cx + dx * rr / 10000 - tw / 2, cy + dy * rr / 10000 - lh / 2, 16, false, theme::SUBINK);
    }
    // hands: positions in 1/60 of a turn, with sub-steps for smooth motion
    let sec = dt.sec as i32;
    let min_pos = dt.min as i32 * 60 + sec; // 1/60 of a minute step
    let hour_pos = (dt.hour as i32 % 12) * 5 * 720 + (dt.min as i32 * 60 + sec) * 5 * 720 / 3600;
    let hand = |c: &mut Canvas, (dx, dy): (i32, i32), len: i32, tail: i32, width: i32, col: Rgb| {
        c.line16(
            cx * 16 + 8 - dx * tail * 16 / 10000,
            cy * 16 + 8 - dy * tail * 16 / 10000,
            cx * 16 + 8 + dx * len * 16 / 10000,
            cy * 16 + 8 + dy * len * 16 / 10000,
            width,
            col,
        );
    };
    hand(c, gui::dial_fine(hour_pos, 720), r * 50 / 100, 0, 96, theme::INK);
    hand(c, gui::dial_fine(min_pos, 60), r * 76 / 100, 0, 64, theme::INK);
    hand(c, gui::dial(sec), r * 86 / 100, r * 16 / 100, 24, accent);
    c.circle(cx, cy, 6, accent);
    c.circle(cx, cy, 2, theme::CARD);

    let t = format!("{}:{}:{}", two(dt.hour as u64), two(dt.min as u64), two(dt.sec as u64));
    c.text_centered(&t, Rect::new(0, 400, W, 56), 40, false, theme::INK);
    let wd = WEEKDAYS.get(dt.weekday as usize).copied().unwrap_or("");
    let mo = MONTHS.get((dt.month as usize).wrapping_sub(1)).copied().unwrap_or("");
    let date = format!("{wd}, {} {mo} {}", dt.day, dt.year);
    c.text_centered(&date, Rect::new(0, 460, W, 24), 14, false, theme::DIM);
}

/// Returns 1 (start/stop) or 2 (lap/reset) when a button is clicked.
fn draw_stopwatch(c: &mut Canvas, ui: &mut Ui, sw: &Stopwatch, now: u64, accent: Rgb) -> Option<u32> {
    let mut act = None;
    let t = fmt_sw(sw.elapsed(now));
    c.text_centered(&t, Rect::new(0, 92, W, 72), 56, false, theme::INK);
    let running = sw.since.is_some();
    let left = Rect::new(W / 2 - 128, 192, 116, 42);
    let right = Rect::new(W / 2 + 12, 192, 116, 42);
    let lap_label = if running { "Lap" } else { "Reset" };
    let lap_enabled = running || sw.elapsed(now) > 0;
    if lap_enabled {
        if ui.button(c, left, lap_label, false, accent) {
            act = Some(2);
        }
    } else {
        c.round(left, 8, theme::CARD);
        c.stroke(left, 8, theme::BORDER);
        c.text_centered(lap_label, left, 14, true, theme::DIM);
    }
    let (label, col) = if running { ("Stop", RED) } else { ("Start", theme::GREEN) };
    if ui.button(c, right, label, true, col) {
        act = Some(1);
    }

    // laps, newest first; best and worst marked once there are three
    let list = Rect::new(32, 260, W - 64, H - 280);
    c.fill(Rect::new(list.x, list.y - 1, list.w, 1), theme::BORDER);
    let n = sw.laps.len();
    let durs: Vec<u64> = (0..n).map(|i| sw.laps[i] - if i == 0 { 0 } else { sw.laps[i - 1] }).collect();
    let (best, worst) = if n >= 3 {
        let b = (0..n).min_by_key(|&i| durs[i]).unwrap_or(0);
        let w = (0..n).max_by_key(|&i| durs[i]).unwrap_or(0);
        (Some(b), Some(w))
    } else {
        (None, None)
    };
    let mut rows: Vec<(String, u64, Rgb)> = Vec::new();
    if running {
        let cur = sw.elapsed(now) - sw.laps.last().copied().unwrap_or(0);
        rows.push((format!("Lap {}", n + 1), cur, theme::INK));
    }
    for i in (0..n).rev() {
        let col = if Some(i) == best { theme::GREEN } else if Some(i) == worst { RED } else { theme::INK };
        rows.push((format!("Lap {}", i + 1), durs[i], col));
    }
    for (k, (name, d, col)) in rows.iter().skip(sw.scroll).take(6).enumerate() {
        let y = list.y + k as i32 * 38;
        c.text(name, list.x + 4, y + 10, 14, false, *col);
        let t = fmt_sw(*d);
        let tw = gui::text_width(&t, 14, false);
        c.text(&t, list.x + list.w - 4 - tw, y + 10, 14, false, *col);
        c.fill(Rect::new(list.x, y + 37, list.w, 1), theme::BORDER);
    }
    if rows.is_empty() {
        c.text_centered("Laps appear here", Rect::new(list.x, list.y + 10, list.w, 24), 13, false, theme::DIM);
    }
    act
}

/// Returns 10 start/pause, 11 cancel, 12 minus, 13 plus, 20+i preset.
fn draw_timer(c: &mut Canvas, ui: &mut Ui, t: &Timer, now: u64, accent: Rgb) -> Option<u32> {
    let mut act = None;
    let (cx, cy, r) = (W / 2, 220, 132);
    let left = t.remaining(now);
    let done = t.done_at.is_some();
    // 60 marks around the time; lit ones show what is left
    let lit = if t.active() && t.total > 0 { (left * 60).div_ceil(t.total) as i32 } else if done { 0 } else { 60 };
    let blink = t.done_at.is_some_and(|d| (now - d) / 500 % 2 == 0);
    for i in 0..60 {
        let (dx, dy) = gui::dial(i);
        let on = i < lit;
        let col = if done && blink { accent } else if on { accent } else { theme::TRACK };
        c.line16(
            cx * 16 + 8 + dx * r * 16 / 10000,
            cy * 16 + 8 + dy * r * 16 / 10000,
            cx * 16 + 8 + dx * (r - 16) * 16 / 10000,
            cy * 16 + 8 + dy * (r - 16) * 16 / 10000,
            40,
            col,
        );
    }
    let s = if done { String::from("00:00") } else { fmt_timer(left) };
    c.text_centered(&s, Rect::new(cx - 110, cy - 40, 220, 64), 56, false, theme::INK);
    let sub = if done {
        String::from("Done")
    } else if t.paused.is_some() {
        String::from("Paused")
    } else if t.active() {
        let m = t.total / 60_000;
        format!("{m} min timer")
    } else {
        String::from("Set a time")
    };
    c.text_centered(&sub, Rect::new(cx - 110, cy + 30, 220, 20), 13, false, theme::DIM);

    if !t.active() && !done {
        // minus / plus around the time
        if ui.icon_button(c, Rect::new(cx - r - 4, cy - 18, 36, 36), Icon::Minus, t.minutes > 1) {
            act = Some(12);
        }
        if ui.icon_button(c, Rect::new(cx + r - 32, cy - 18, 36, 36), Icon::Plus, t.minutes < 180) {
            act = Some(13);
        }
        // presets
        let cw = 54;
        let total = PRESETS.len() as i32 * cw + (PRESETS.len() as i32 - 1) * 8;
        for (i, &m) in PRESETS.iter().enumerate() {
            let r = Rect::new((W - total) / 2 + i as i32 * (cw + 8), 380, cw, 30);
            let sel = t.minutes == m;
            let hov = ui.hovered(r);
            if ui.clicked(r) {
                act = Some(20 + i as u32);
            }
            c.round(r, 8, if sel { accent } else if hov { theme::HOVER } else { theme::CARD });
            if !sel {
                c.stroke(r, 8, theme::BORDER);
            }
            c.text_centered(&format!("{m} min"), r, 13, sel, if sel { theme::WHITE } else { theme::INK });
        }
    }

    let b1 = Rect::new(W / 2 - 128, 440, 116, 42);
    let b2 = Rect::new(W / 2 + 12, 440, 116, 42);
    if done {
        if ui.button(c, Rect::new(W / 2 - 58, 440, 116, 42), "OK", true, accent) {
            act = Some(10);
        }
    } else if t.active() {
        if ui.button(c, b1, "Cancel", false, accent) {
            act = Some(11);
        }
        let (label, col) = if t.paused.is_some() { ("Resume", theme::GREEN) } else { ("Pause", rgb(255, 159, 10)) };
        if ui.button(c, b2, label, true, col) {
            act = Some(10);
        }
    } else if ui.button(c, Rect::new(W / 2 - 58, 440, 116, 42), "Start", true, theme::GREEN) {
        act = Some(10);
    }
    act
}
