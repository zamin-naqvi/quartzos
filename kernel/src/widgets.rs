//! Desktop widgets: live, glanceable cards on the wallpaper.
//!
//! Kinds: Clock (analog / big digital), Calendar (today, month, next
//! events from the Calendar app's `home/.config/calendar.txt`, repeats
//! included), System (CPU and memory gauges), Notes (a note from
//! `home/Documents`), Storage (`home/` usage and whether it is on a disk).
//! Each comes small (170 x 170) or wide (356 x 170).
//!
//! Edit mode (right-click the desktop > Edit Widgets): drag widgets (they
//! snap to an 8 px grid and stay in the work area), remove them with the
//! badge, resize from their context menu, add more from the gallery. The
//! layout is saved in `home/.config/widgets.conf`. Outside edit mode a click
//! opens the matching app.
//!
//! All data is real and read when a widget redraws; nothing here keeps a
//! thread of its own.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};

use crate::gfx::{Canvas, Rgb};
use crate::icon::{self, Icon};
use crate::{font, memfs, rtc};

pub const SMALL: (i32, i32) = (170, 170);
pub const WIDE: (i32, i32) = (356, 170);
const RADIUS: i32 = 22;
const GRID: i32 = 8;
const CONF: &str = "home/.config/widgets.conf";

const INK: Rgb = (28, 28, 32);
const SUB: Rgb = (88, 90, 98);
const DIM: Rgb = (132, 134, 142);
const TRACK: Rgb = (214, 216, 222);
const WHITE: Rgb = (255, 255, 255);
const RED: Rgb = (255, 69, 58);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Clock,
    Calendar,
    System,
    Notes,
    Storage,
    Shortcuts,
}

pub const KINDS: [(Kind, &str, &str); 6] = [
    (Kind::Clock, "clock", "Clock"),
    (Kind::Calendar, "calendar", "Calendar"),
    (Kind::System, "system", "System"),
    (Kind::Notes, "notes", "Notes"),
    (Kind::Storage, "storage", "Storage"),
    (Kind::Shortcuts, "shortcuts", "Shortcuts"),
];

/// Apps on the Shortcuts widget: the first four when small, all eight wide.
const SHORTCUTS: [usize; 8] = [0, 1, 7, 3, 11, 12, 5, 2];

impl Kind {
    fn key(self) -> &'static str {
        KINDS.iter().find(|k| k.0 == self).map_or("clock", |k| k.1)
    }
    pub fn name(self) -> &'static str {
        KINDS.iter().find(|k| k.0 == self).map_or("Widget", |k| k.2)
    }
    fn icon(self) -> Icon {
        match self {
            Kind::Clock => Icon::Clock,
            Kind::Calendar => Icon::Calendar,
            Kind::System => Icon::Monitor,
            Kind::Notes => Icon::Notes,
            Kind::Storage => Icon::Files,
            Kind::Shortcuts => Icon::Grid,
        }
    }
    /// Launcher app opened by a click.
    pub fn app(self) -> usize {
        match self {
            Kind::Clock => 6,
            Kind::Calendar => 8,
            Kind::System => 2,
            Kind::Notes => 7,
            Kind::Storage => 1,
            Kind::Shortcuts => 3,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Widget {
    pub kind: Kind,
    pub wide: bool,
    pub x: i32,
    pub y: i32,
    /// Notes: which note (index into the sorted list).
    pub pick: u32,
}

impl Widget {
    pub fn size(&self) -> (i32, i32) {
        if self.wide {
            WIDE
        } else {
            SMALL
        }
    }
    pub fn rect(&self) -> (i32, i32, i32, i32) {
        let (w, h) = self.size();
        (self.x, self.y, w, h)
    }
}

pub struct Widgets {
    pub list: Vec<Widget>,
    pub editing: bool,
    /// (index, grab offset x, y)
    pub drag: Option<(usize, i32, i32)>,
    saved: String,
    cpu: CpuSample,
}

#[derive(Default)]
struct CpuSample {
    total: u64,
    idle: u64,
    at_ms: u64,
    pct: u32,
}

fn inside(px: i32, py: i32, (x, y, w, h): (i32, i32, i32, i32)) -> bool {
    px >= x && py >= y && px < x + w && py < y + h
}

// ------------------------------------------------------------- geometry

const SIN60: [i32; 16] = [0, 1045, 2079, 3090, 4067, 5000, 5878, 6691, 7431, 8090, 8660, 9135, 9511, 9781, 9945, 10000];

/// Direction of step `i` of 60 around a dial, clockwise from 12 o'clock,
/// scaled by 10000 (screen coordinates).
fn dial(i: i32) -> (i32, i32) {
    let s = |k: i32| -> i32 {
        let k = k.rem_euclid(60);
        match k {
            0..=15 => SIN60[k as usize],
            16..=30 => SIN60[(30 - k) as usize],
            31..=45 => -SIN60[(k - 30) as usize],
            _ => -SIN60[(60 - k) as usize],
        }
    };
    (s(i), -s(i + 15))
}

fn dial_fine(pos: i32, div: i32) -> (i32, i32) {
    let i = pos.div_euclid(div);
    let f = pos.rem_euclid(div);
    let (ax, ay) = dial(i);
    let (bx, by) = dial(i + 1);
    (ax + (bx - ax) * f / div, ay + (by - ay) * f / div)
}

/// Anti-aliased line, `r` px half-width, round caps.
fn thick(cv: &mut Canvas, x0: i32, y0: i32, x1: i32, y1: i32, r: i32, c: Rgb) {
    cv.aa_line16(x0 * 16 + 8, y0 * 16 + 8, x1 * 16 + 8, y1 * 16 + 8, (r * 2).max(1) * 13, c, 255);
}

// ----------------------------------------------------------------- dates

pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = (if z >= 0 { z } else { z - 146096 }) / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub(crate) fn days_in(y: i64, m: i64) -> i64 {
    days_from_civil(if m == 12 { y + 1 } else { y }, if m == 12 { 1 } else { m + 1 }, 1) - days_from_civil(y, m, 1)
}

pub(crate) const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const WDAY: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

pub(crate) struct Upcoming {
    pub day: i64,
    pub minute: Option<u32>,
    pub title: String,
}

/// Next events from the Calendar app's file, today first.
pub(crate) fn upcoming(today: i64, max: usize) -> Vec<Upcoming> {
    let Some(raw) = memfs::read("home/.config/calendar.txt") else { return Vec::new() };
    let text = String::from_utf8_lossy(&raw).into_owned();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut it = line.split(' ').filter(|s| !s.is_empty()).peekable();
        let Some(date) = it.next() else { continue };
        let mut dp = date.split('-');
        let (Some(y), Some(m), Some(d)) = (dp.next(), dp.next(), dp.next()) else { continue };
        let (Ok(y), Ok(m), Ok(d)) = (y.parse::<i64>(), m.parse::<i64>(), d.parse::<i64>()) else { continue };
        if !(1..=12).contains(&m) || d < 1 || d > 31 {
            continue;
        }
        let Some(time) = it.next() else { continue };
        let minute = time.split('-').next().and_then(|t| {
            let (h, mm) = t.split_once(':')?;
            Some(h.parse::<u32>().ok()? * 60 + mm.parse::<u32>().ok()?)
        });
        let mut repeat = ' ';
        let mut title = String::new();
        for tok in it {
            if title.is_empty() && tok.len() == 2 && tok.starts_with('+') {
                repeat = tok.chars().nth(1).unwrap_or(' ');
            } else if title.is_empty() && tok.starts_with('#') {
                // colour tag
            } else {
                if !title.is_empty() {
                    title.push(' ');
                }
                title.push_str(tok);
            }
        }
        let start = days_from_civil(y, m, d);
        // the next occurrence on or after today
        let next = match repeat {
            'd' => Some(today.max(start)),
            'w' => Some(if start >= today { start } else { today + (start - today).rem_euclid(7) }),
            'm' | 'y' => {
                let (ty, tm, _) = civil_from_days(today);
                let mut found = None;
                for k in 0..=24 {
                    let (yy, mm) = if repeat == 'm' { (ty + (tm - 1 + k) / 12, (tm - 1 + k) % 12 + 1) } else { (ty + k, m) };
                    if repeat == 'y' && k > 2 {
                        break;
                    }
                    if d <= days_in(yy, mm) {
                        let day = days_from_civil(yy, mm, d);
                        if day >= today && day >= start {
                            found = Some(day);
                            break;
                        }
                    }
                }
                found
            }
            _ => (start >= today).then_some(start),
        };
        if let Some(day) = next {
            out.push(Upcoming { day, minute, title });
        }
    }
    out.sort_by_key(|u| (u.day, u.minute.unwrap_or(0)));
    out.truncate(max);
    out
}

// ---------------------------------------------------------------- state

impl Widgets {
    pub fn new() -> Self {
        Widgets { list: Vec::new(), editing: false, drag: None, saved: String::new(), cpu: CpuSample::default() }
    }

    fn defaults(&mut self) {
        self.list = vec![
            Widget { kind: Kind::Clock, wide: true, x: 24, y: 64, pick: 0 },
            Widget { kind: Kind::Calendar, wide: false, x: 24, y: 250, pick: 0 },
            Widget { kind: Kind::Shortcuts, wide: false, x: 210, y: 250, pick: 0 },
        ];
    }

    pub fn load(&mut self) {
        self.list.clear();
        match memfs::read(CONF) {
            Some(raw) => {
                let text = String::from_utf8_lossy(&raw).into_owned();
                for line in text.lines() {
                    let f: Vec<&str> = line.split_whitespace().collect();
                    if f.len() < 4 || f[0].starts_with('#') {
                        continue;
                    }
                    let Some(k) = KINDS.iter().find(|k| k.1 == f[0]) else { continue };
                    let (Ok(x), Ok(y)) = (f[2].parse::<i32>(), f[3].parse::<i32>()) else { continue };
                    let pick = f.get(4).and_then(|p| p.parse().ok()).unwrap_or(0);
                    self.list.push(Widget { kind: k.0, wide: f[1] == "wide", x, y, pick });
                }
            }
            None => self.defaults(),
        }
        self.saved = self.to_text();
    }

    fn to_text(&self) -> String {
        let mut s = String::from("# QuartzOS desktop widgets: kind size x y [option]\n");
        for w in &self.list {
            s.push_str(&format!("{} {} {} {} {}\n", w.kind.key(), if w.wide { "wide" } else { "small" }, w.x, w.y, w.pick));
        }
        s
    }

    /// Write the layout if it changed.
    pub fn save(&mut self) {
        let t = self.to_text();
        if t != self.saved {
            let _ = memfs::mkdir("home/.config");
            if memfs::write(CONF, t.as_bytes(), false).is_ok() {
                self.saved = t;
            }
        }
    }

    pub fn hit(&self, mx: i32, my: i32) -> Option<usize> {
        (0..self.list.len()).rev().find(|&i| inside(mx, my, self.list[i].rect()))
    }

    /// The remove badge of a widget in edit mode.
    pub fn badge_hit(&self, mx: i32, my: i32) -> Option<usize> {
        if !self.editing {
            return None;
        }
        (0..self.list.len()).rev().find(|&i| {
            let (x, y, _, _) = self.list[i].rect();
            (mx - (x + 6)).abs() <= 12 && (my - (y + 6)).abs() <= 12
        })
    }

    /// Move a widget, snapped to the grid and kept inside `area`.
    pub fn place(&mut self, i: usize, x: i32, y: i32, area: (i32, i32, i32, i32)) {
        let (w, h) = self.list[i].size();
        let snap = |v: i32| (v + GRID / 2).div_euclid(GRID) * GRID;
        self.list[i].x = snap(x).clamp(area.0, area.0 + area.2 - w);
        self.list[i].y = snap(y).clamp(area.1, area.1 + area.3 - h);
    }

    /// First free spot for a new widget (scan the work area on the grid).
    pub fn add(&mut self, kind: Kind, wide: bool, area: (i32, i32, i32, i32)) {
        let (w, h) = if wide { WIDE } else { SMALL };
        let free = |x: i32, y: i32, list: &[Widget]| {
            list.iter().all(|o| {
                let (ox, oy, ow, oh) = o.rect();
                x + w + 8 <= ox || ox + ow + 8 <= x || y + h + 8 <= oy || oy + oh + 8 <= y
            })
        };
        let mut spot = (area.0 + 16, area.1 + 10);
        'scan: for x in (area.0 + 16..area.0 + area.2 - w).step_by(16) {
            for y in (area.1 + 10..area.1 + area.3 - h).step_by(16) {
                if free(x, y, &self.list) {
                    spot = (x, y);
                    break 'scan;
                }
            }
        }
        self.list.push(Widget { kind, wide, x: spot.0, y: spot.1, pick: 0 });
        let i = self.list.len() - 1;
        self.place(i, spot.0, spot.1, area);
    }

    /// Does anything shown depend on time-varying data (redraw cadence)?
    pub fn needs_tick(&self) -> bool {
        self.list.iter().any(|w| w.kind == Kind::System)
    }

    fn sample_cpu(&mut self, now: u64) -> u32 {
        if now.saturating_sub(self.cpu.at_ms) >= 1500 {
            let (total, idle) = crate::sched::tick_totals();
            let dt = total.saturating_sub(self.cpu.total).max(1);
            let di = idle.saturating_sub(self.cpu.idle).min(dt);
            if self.cpu.at_ms != 0 {
                self.cpu.pct = (100 - di * 100 / dt) as u32;
            }
            self.cpu.total = total;
            self.cpu.idle = idle;
            self.cpu.at_ms = now;
        }
        self.cpu.pct
    }

    // ---------------------------------------------------------- drawing

    /// Refresh sampled data; true if a redraw is needed.
    pub fn tick(&mut self, now: u64) -> bool {
        if !self.needs_tick() {
            return false;
        }
        let before = self.cpu.pct;
        let at = self.cpu.at_ms;
        self.sample_cpu(now);
        self.cpu.at_ms != at && self.cpu.pct != before
    }

    pub fn draw(&self, cv: &mut Canvas, blur: &[u32], accent: Rgb, now: u64, mx: i32, my: i32) {
        let cpu = self.cpu.pct;
        let t = rtc::now();
        for i in 0..self.list.len() {
            let w = self.list[i];
            let (x, y, ww, hh) = w.rect();
            let lifted = self.drag.is_some_and(|d| d.0 == i);
            // a clear edge and shadow, so cards stand out on bright photos too
            let shadow = if lifted { 34 } else { 24 };
            for k in 1..=5 {
                let a = (shadow - k * 4).max(3) as u8;
                cv.fill_round(x - k, y - k + 5, ww + 2 * k, hh + 2 * k, RADIUS + k, (0, 0, 0), a);
            }
            cv.mica(x, y, ww, hh, RADIUS, blur, (250, 250, 252), 220);
            cv.stroke_round(x, y, ww, hh, RADIUS, (0, 0, 0), 34, 1.0);
            cv.stroke_round(x + 1, y + 1, ww - 2, hh - 2, RADIUS - 1, WHITE, 140, 1.0);
            match w.kind {
                Kind::Clock => draw_clock(cv, &w, &t, accent),
                Kind::Calendar => draw_calendar(cv, &w, &t, accent),
                Kind::System => draw_system(cv, &w, cpu, accent, now),
                Kind::Notes => draw_notes(cv, &w, accent),
                Kind::Storage => draw_storage(cv, &w, accent),
                Kind::Shortcuts => draw_shortcuts(cv, &w, mx, my),
            }
            if self.editing {
                let hot = (mx - (x + 6)).abs() <= 12 && (my - (y + 6)).abs() <= 12;
                cv.fill_circle(x + 6, y + 6, 12, if hot { RED } else { (110, 112, 120) });
                cv.fill_round(x, y + 5, 12, 3, 1, WHITE, 255);
            }
        }
    }

    /// The edit-mode gallery: (rect of each "add" tile with its kind and
    /// size, rect of the Done button).
    pub fn gallery_layout(&self, sw: i32, bottom: i32) -> (Vec<((i32, i32, i32, i32), Kind, bool)>, (i32, i32, i32, i32), (i32, i32, i32, i32)) {
        let tile = (112, 76);
        let gap = 10;
        let n = KINDS.len() as i32;
        let pw = n * tile.0 + (n - 1) * gap + 32 + 110;
        let ph = tile.1 * 2 + gap + 56;
        let px = (sw - pw) / 2;
        let py = bottom - ph - 12;
        let mut tiles = Vec::new();
        for (k, (kind, _, _)) in KINDS.iter().enumerate() {
            for (row, wide) in [(0, false), (1, true)] {
                let r = (px + 16 + k as i32 * (tile.0 + gap), py + 44 + row * (tile.1 + gap), tile.0, tile.1);
                tiles.push((r, *kind, wide));
            }
        }
        let done = (px + pw - 104, py + 10, 88, 28);
        ((tiles), done, (px, py, pw, ph))
    }

    pub fn draw_gallery(&self, cv: &mut Canvas, blur: &[u32], accent: Rgb, sw: i32, bottom: i32, mx: i32, my: i32) {
        let (tiles, done, (px, py, pw, ph)) = self.gallery_layout(sw, bottom);
        for k in 1..=4 {
            cv.fill_round(px - k, py - k + 4, pw + 2 * k, ph + 2 * k, 20 + k, (0, 0, 0), (16 - k * 3).max(3) as u8);
        }
        cv.mica(px, py, pw, ph, 20, blur, (250, 250, 252), 226);
        cv.stroke_round(px, py, pw, ph, 20, WHITE, 120, 1.0);
        font::draw(cv, "Add widgets", px + 18, py + 14, INK, 16, true);
        font::draw(cv, "Drag widgets to move them. Right-click one to resize it.", px + 140, py + 16, DIM, 13, false);
        let hot = inside(mx, my, done);
        cv.fill_round(done.0, done.1, done.2, done.3, 14, accent, if hot { 230 } else { 255 });
        font::draw_centered(cv, "Done", done.0, done.1 + 6, done.2, WHITE, 14, true);
        for (r, kind, wide) in tiles {
            let hov = inside(mx, my, r);
            cv.fill_round(r.0, r.1, r.2, r.3, 12, if hov { (255, 255, 255) } else { (242, 243, 246) }, 255);
            cv.stroke_round(r.0, r.1, r.2, r.3, 12, (222, 224, 230), 255, 1.0);
            icon::draw(cv, kind.icon(), r.0 + 10, r.1 + 10, 22, accent);
            font::draw(cv, kind.name(), r.0 + 40, r.1 + 13, INK, 13, true);
            font::draw(cv, if wide { "Wide" } else { "Small" }, r.0 + 10, r.1 + 46, DIM, 12, false);
            // size hint
            let (bw, bh) = if wide { (34, 16) } else { (16, 16) };
            cv.fill_round(r.0 + r.2 - bw - 10, r.1 + r.3 - bh - 10, bw, bh, 4, if hov { accent } else { (200, 202, 210) }, 255);
        }
    }
}

// --------------------------------------------------------------- kinds

fn header(cv: &mut Canvas, x: i32, y: i32, ic: Icon, label: &str, accent: Rgb) {
    icon::draw(cv, ic, x + 16, y + 14, 16, accent);
    font::draw(cv, label, x + 38, y + 14, SUB, 12, true);
}

fn draw_clock(cv: &mut Canvas, w: &Widget, t: &rtc::DateTime, accent: Rgb) {
    let (x, y, ww, hh) = w.rect();
    let face = |cv: &mut Canvas, cx: i32, cy: i32, r: i32| {
        cv.fill_circle(cx, cy, r, (252, 252, 253));
        cv.stroke_round(cx - r, cy - r, 2 * r, 2 * r, r, (220, 222, 228), 255, 1.0);
        for i in (0..60).step_by(5) {
            let (dx, dy) = dial(i);
            let len = if i % 15 == 0 { 9 } else { 5 };
            let (ox, oy) = (cx + dx * (r - 6) / 10000, cy + dy * (r - 6) / 10000);
            let (ix, iy) = (cx + dx * (r - 6 - len) / 10000, cy + dy * (r - 6 - len) / 10000);
            thick(cv, ox, oy, ix, iy, if i % 15 == 0 { 2 } else { 1 }, if i % 15 == 0 { INK } else { DIM });
        }
        let min_pos = t.min as i32 * 60 + t.sec as i32;
        let hour_pos = (t.hour as i32 % 12) * 5 * 720 + (t.min as i32 * 60 + t.sec as i32) * 5 * 720 / 3600;
        let (hx, hy) = dial_fine(hour_pos, 720);
        let (mx, my) = dial_fine(min_pos, 60);
        thick(cv, cx, cy, cx + hx * r * 50 / 100 / 10000, cy + hy * r * 50 / 100 / 10000, 3, INK);
        thick(cv, cx, cy, cx + mx * r * 74 / 100 / 10000, cy + my * r * 74 / 100 / 10000, 2, INK);
        cv.fill_circle(cx, cy, 4, accent);
    };
    if w.wide {
        face(cv, x + 92, y + hh / 2, 64);
        let tx = x + 180;
        let time = format!("{:02}:{:02}", t.hour, t.min);
        let top = font::clock_digit_top(72, false);
        font::draw_clock(cv, &time, tx, y + 40 - top, INK, 72, false);
        let wd = WDAY.get(t.wday as usize % 7).copied().unwrap_or("");
        font::draw(cv, wd, tx + 2, y + 108, accent, 16, true);
        let mo = MONTHS.get((t.month as usize).saturating_sub(1).min(11)).copied().unwrap_or("");
        font::draw(cv, &format!("{} {mo} {}", t.day, t.year), tx + 2, y + 130, SUB, 14, false);
    } else {
        face(cv, x + ww / 2, y + hh / 2, 68);
    }
}

fn draw_calendar(cv: &mut Canvas, w: &Widget, t: &rtc::DateTime, accent: Rgb) {
    let (x, y, _, _) = w.rect();
    let today = days_from_civil(t.year as i64, t.month as i64, t.day as i64);
    let wd = WDAY.get(t.wday as usize % 7).copied().unwrap_or("");
    let mo = MONTHS.get((t.month as usize).saturating_sub(1).min(11)).copied().unwrap_or("");
    let left = |cv: &mut Canvas| {
        font::draw(cv, &wd.to_ascii_uppercase(), x + 18, y + 16, RED, 12, true);
        font::draw(cv, &format!("{}", t.day), x + 16, y + 30, INK, 40, true);
        font::draw(cv, mo, x + 18, y + 78, SUB, 13, true);
    };
    let events = upcoming(today, if w.wide { 3 } else { 2 });
    if !w.wide {
        left(cv);
        let mut yy = y + 104;
        if events.is_empty() {
            font::draw(cv, "No events", x + 18, yy, DIM, 13, false);
        }
        for e in events.iter().take(2) {
            cv.fill_round(x + 16, yy, 3, 22, 1, accent, 255);
            let when = if e.day == today { e.minute.map_or(String::from("All day"), |m| format!("{}:{:02}", m / 60, m % 60)) } else { String::from(short_day(e.day, today)) };
            font::draw(cv, &when, x + 26, yy - 1, DIM, 12, false);
            font::draw(cv, &clip(&e.title, 13, 130), x + 26, yy + 12, INK, 13, true);
            yy += 30;
        }
        return;
    }
    // wide: month grid on the left, events on the right
    let (gx, gy) = (x + 16, y + 16);
    font::draw(cv, &format!("{mo} {}", t.year), gx, gy, RED, 12, true);
    let first = days_from_civil(t.year as i64, t.month as i64, 1);
    let start_wd = ((first + 4).rem_euclid(7) + 6) % 7; // Monday first
    let n = days_in(t.year as i64, t.month as i64);
    for (i, l) in ["M", "T", "W", "T", "F", "S", "S"].iter().enumerate() {
        font::draw_centered(cv, l, gx + i as i32 * 22, gy + 20, 22, DIM, 12, true);
    }
    for d in 1..=n {
        let cell = start_wd + d - 1;
        let (cx, cy) = (gx + (cell % 7) as i32 * 22, gy + 38 + (cell / 7) as i32 * 19);
        let is_today = d == t.day as i64;
        if is_today {
            cv.fill_circle(cx + 11, cy + 8, 9, RED);
        }
        font::draw_centered(cv, &format!("{d}"), cx, cy, 22, if is_today { WHITE } else { INK }, 12, is_today);
    }
    let ex = x + 186;
    font::draw(cv, "Up next", ex, gy, SUB, 12, true);
    let mut yy = gy + 24;
    if events.is_empty() {
        font::draw(cv, "Nothing planned", ex, yy, DIM, 13, false);
        font::draw(cv, "Add events in Calendar", ex, yy + 18, DIM, 12, false);
    }
    for e in &events {
        cv.fill_round(ex, yy, 3, 32, 1, accent, 255);
        let day = short_day(e.day, today);
        let when = match e.minute {
            Some(m) => format!("{day}, {}:{:02}", m / 60, m % 60),
            None => format!("{day}, all day"),
        };
        font::draw(cv, &when, ex + 10, yy, DIM, 12, false);
        font::draw(cv, &clip(&e.title, 13, 150), ex + 10, yy + 15, INK, 13, true);
        yy += 42;
    }
}

pub(crate) fn short_day(day: i64, today: i64) -> &'static str {
    match day - today {
        0 => "Today",
        1 => "Tomorrow",
        _ => ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][((day + 4).rem_euclid(7)) as usize],
    }
}

fn clip(s: &str, size: i32, max: i32) -> String {
    if font::measure(s, size, true) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    for ch in s.chars() {
        let mut t = out.clone();
        t.push(ch);
        if font::measure(&t, size, true) + font::measure("...", size, true) > max {
            break;
        }
        out = t;
    }
    out.push_str("...");
    out
}

/// A solid anti-aliased ring with the first `pct` percent in `col`
/// (clockwise from 12 o'clock, round ends).
fn gauge(cv: &mut Canvas, cx: i32, cy: i32, r: i32, pct: u32, col: Rgb, label: &str, value: &str) {
    ring(cv, cx, cy, r, 7, 100, TRACK);
    if pct > 0 {
        ring(cv, cx, cy, r, 7, pct.min(100), col);
    }
    font::draw_centered(cv, value, cx - r, cy - 12, 2 * r, INK, 18, true);
    font::draw_centered(cv, label, cx - r, cy + 9, 2 * r, DIM, 12, false);
}

/// Arc of `pct` percent of a circle, `width` px thick, built from short
/// anti-aliased segments (1.5 degrees each) so it reads as one smooth ring.
pub fn ring(cv: &mut Canvas, cx: i32, cy: i32, r: i32, width: i32, pct: u32, col: Rgb) {
    let steps = (240 * pct.min(100) / 100) as i32;
    let pt = |i: i32| {
        let (dx, dy) = dial_fine(i, 4);
        (cx * 16 + 8 + dx * r * 16 / 10000, cy * 16 + 8 + dy * r * 16 / 10000)
    };
    let mut prev = pt(0);
    for i in 1..=steps.max(1) {
        let p = pt(i);
        cv.aa_line16(prev.0, prev.1, p.0, p.1, width * 16, col, 255);
        prev = p;
    }
}

/// Where each app sits on a Shortcuts widget: (app, rect).
pub fn shortcut_tiles(w: &Widget) -> Vec<(usize, (i32, i32, i32, i32))> {
    let (x, y, ww, _) = w.rect();
    let n = if w.wide { 8 } else { 4 };
    let cols = if w.wide { 4 } else { 2 };
    let (s, gap) = (56, 14);
    let gw = cols * s + (cols - 1) * gap;
    let x0 = x + (ww - gw) / 2;
    let y0 = y + 22;
    (0..n).map(|k| (SHORTCUTS[k], (x0 + (k as i32 % cols) * (s + gap), y0 + (k as i32 / cols) * (s + 18), s, s))).collect()
}

fn draw_shortcuts(cv: &mut Canvas, w: &Widget, mx: i32, my: i32) {
    for (app, (x, y, s, _)) in shortcut_tiles(w) {
        let hot = inside(mx, my, (x - 4, y - 4, s + 8, s + 16));
        let g = if hot { 3 } else { 0 };
        if let Some((iw, ih, rgba)) = crate::desktop::app_icon_rgba(app) {
            cv.blit_rgba_scaled((x + 4 - g) as usize, (y - g) as usize, (s - 8 + 2 * g) as usize, (s - 8 + 2 * g) as usize, rgba, iw, ih);
        }
        let name = crate::desktop::app_name(app);
        font::draw_centered(cv, &clip(name, 11, s + 14), x - 9, y + s - 2, s + 18, if hot { INK } else { SUB }, 11, false);
    }
}

fn draw_system(cv: &mut Canvas, w: &Widget, cpu: u32, accent: Rgb, now: u64) {
    let (x, y, ww, _) = w.rect();
    let (free, _used, total) = crate::pmm::stats();
    let mem = if total > 0 { ((total - free) * 100 / total) as u32 } else { 0 };
    if w.wide {
        header(cv, x, y, Icon::Monitor, "System", accent);
        gauge(cv, x + 76, y + 98, 46, cpu, accent, "CPU", &format!("{cpu}%"));
        gauge(cv, x + 196, y + 98, 46, mem, (48, 199, 136), "Memory", &format!("{mem}%"));
        let procs = crate::process::list().iter().filter(|p| p.state != quartz_abi::pstate::EXITED).count();
        let up = now / 1000;
        let lines = [
            (String::from("Processes"), format!("{procs}")),
            (String::from("Memory"), format!("{} MiB", (total - free) as u64 * 4096 / (1 << 20))),
            (String::from("Up"), format!("{}:{:02}", up / 3600, up / 60 % 60)),
        ];
        let mut yy = y + 52;
        for (k, v) in lines {
            font::draw(cv, &k, x + 262, yy, DIM, 12, false);
            font::draw(cv, &v, x + 262, yy + 14, INK, 14, true);
            yy += 36;
        }
    } else {
        header(cv, x, y, Icon::Monitor, "System", accent);
        gauge(cv, x + ww / 2, y + 100, 52, cpu, accent, "CPU", &format!("{cpu}%"));
        font::draw_centered(cv, &format!("Memory {mem}%"), x, y + 148, ww, SUB, 12, false);
    }
}

fn notes_list() -> Vec<String> {
    let mut v: Vec<String> = memfs::list().into_iter().filter(|p| p.starts_with("home/Documents/") && !p.ends_with('/') && !p.rsplit('/').next().unwrap_or("").starts_with('.')).collect();
    v.sort();
    v
}

/// The note a Notes widget shows (its `pick` cycles through them).
pub fn note_path(w: &Widget) -> Option<String> {
    let v = notes_list();
    if v.is_empty() {
        None
    } else {
        Some(v[w.pick as usize % v.len()].clone())
    }
}

fn draw_notes(cv: &mut Canvas, w: &Widget, accent: Rgb) {
    let (x, y, ww, hh) = w.rect();
    header(cv, x, y, Icon::Notes, "Notes", accent);
    let Some(path) = note_path(w) else {
        font::draw(cv, "No notes yet", x + 16, y + 48, DIM, 13, false);
        return;
    };
    let name = path.rsplit('/').next().unwrap_or("").trim_end_matches(".txt");
    font::draw(cv, &clip(name, 14, ww - 32), x + 16, y + 40, INK, 14, true);
    let text = memfs::read(&path).map(|d| String::from_utf8_lossy(&d).into_owned()).unwrap_or_default();
    let mut yy = y + 64;
    let max_w = ww - 32;
    let mut rows = 0;
    'outer: for para in text.lines().filter(|l| !l.trim().is_empty()) {
        // wrap words
        let mut line = String::new();
        for word in para.split(' ') {
            let cand = if line.is_empty() { String::from(word) } else { format!("{line} {word}") };
            if font::measure(&cand, 13, false) > max_w && !line.is_empty() {
                font::draw(cv, &line, x + 16, yy, SUB, 13, false);
                yy += 18;
                rows += 1;
                line = String::from(word);
                if yy > y + hh - 22 {
                    break 'outer;
                }
            } else {
                line = cand;
            }
        }
        if !line.is_empty() && yy <= y + hh - 22 {
            font::draw(cv, &clip(&line, 13, max_w), x + 16, yy, SUB, 13, false);
            yy += 18;
            rows += 1;
        }
        if yy > y + hh - 22 {
            break;
        }
    }
    let _ = rows;
}

fn draw_storage(cv: &mut Canvas, w: &Widget, accent: Rgb) {
    let (x, y, ww, _) = w.rect();
    header(cv, x, y, Icon::Files, "Storage", accent);
    let (bytes, files) = memfs::usage();
    let total = memfs::MAX_TOTAL;
    let pct = (bytes as u64 * 100 / total as u64) as u32;
    let used = if bytes >= 1 << 20 { format!("{}.{} MB", bytes >> 20, (bytes & 0xfffff) * 10 >> 20) } else { format!("{} KB", bytes.div_ceil(1024)) };
    font::draw(cv, &used, x + 16, y + 44, INK, 28, true);
    font::draw(cv, &format!("of {} MB in home/", total >> 20), x + 16, y + 80, DIM, 12, false);
    let bw = ww - 32;
    cv.fill_round(x + 16, y + 102, bw, 8, 4, TRACK, 255);
    cv.fill_round(x + 16, y + 102, (bw * pct as i32 / 100).max(8), 8, 4, accent, 255);
    let disk = crate::homestore::active();
    let (dot, label) = if disk { ((48, 199, 136), "Saved to the data disk") } else { ((255, 159, 10), "In memory only (no data disk)") };
    cv.fill_circle(x + 20, y + 132, 4, dot);
    font::draw(cv, label, x + 30, y + 125, SUB, 12, false);
    font::draw(cv, &format!("{files} files"), x + 16, y + 144, DIM, 12, false);
}
