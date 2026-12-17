//! Calendar: a month view with events (a user-space GUI app).
//!
//! Today is taken from the real-time clock. Click a day (or move with the
//! arrow keys) to see its events; type in the field and press Enter to add
//! one ("9:30 Dentist" sets a time, plain text is an all-day event). Events
//! are kept in `home/.config/calendar.txt`, one per line
//! (`YYYY-MM-DD HH:MM title`, `--:--` for all-day), so they persist with the
//! rest of `home/`. The month slides when you change it (shared transitions
//! setting), and days with events get a dot.

#![no_std]
#![no_main]

use libquartz::abi::win;
use libquartz::fs;
use libquartz::gui::{self, theme, Event, Icon, Rect, Tween, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const W: i32 = 780;
const H: i32 = 520;
const GRID_W: i32 = 500;
const CELL_W: i32 = (GRID_W - 40) / 7;
const CELL_H: i32 = 64;
const GRID_Y: i32 = 108;
const FILE: &str = "home/.config/calendar.txt";
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];
const WD: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const WD_LONG: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Date {
    y: i32,
    m: u32, // 1..=12
    d: u32,
}

fn leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in(y: i32, m: u32) -> u32 {
    match m {
        2 => 28 + leap(y) as u32,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// 0 = Monday .. 6 = Sunday (Sakamoto's method).
fn weekday(y: i32, m: u32, d: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    let sun0 = (y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d as i32).rem_euclid(7);
    ((sun0 + 6) % 7) as u32
}

impl Date {
    fn add_days(self, n: i32) -> Date {
        let mut d = self;
        let mut n = n;
        while n > 0 {
            if d.d < days_in(d.y, d.m) {
                d.d += 1;
            } else {
                d.d = 1;
                d = d.next_month_start();
            }
            n -= 1;
        }
        while n < 0 {
            if d.d > 1 {
                d.d -= 1;
            } else {
                let (y, m) = if d.m == 1 { (d.y - 1, 12) } else { (d.y, d.m - 1) };
                d = Date { y, m, d: days_in(y, m) };
            }
            n += 1;
        }
        d
    }
    fn next_month_start(self) -> Date {
        if self.m == 12 { Date { y: self.y + 1, m: 1, d: 1 } } else { Date { y: self.y, m: self.m + 1, d: 1 } }
    }
    fn key(self) -> String {
        format!("{:04}-{:02}-{:02}", self.y, self.m, self.d)
    }
    fn parse(s: &str) -> Option<Date> {
        let mut it = s.split('-');
        let y = it.next()?.parse().ok()?;
        let m: u32 = it.next()?.parse().ok()?;
        let d: u32 = it.next()?.parse().ok()?;
        ((1..=12).contains(&m) && d >= 1 && d <= days_in(y, m)).then_some(Date { y, m, d })
    }
}

#[derive(Clone)]
struct Ev {
    date: Date,
    /// minutes after midnight, None = all day
    time: Option<u32>,
    title: String,
}

struct App {
    win: Window,
    ui: Ui,
    today: Date,
    /// first day of the month shown
    month: Date,
    sel: Date,
    events: Vec<Ev>,
    input: String,
    focused: bool,
    slide: Tween,
    slide_dir: i32,
    status: String,
}

fn main(_args: Args) -> i32 {
    let win = match Window::open("Calendar", W as u32, H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("calendar: no window service: {}\n", e.name()));
            return 1;
        }
    };
    let t = process::time_now();
    let today = Date { y: t.year as i32, m: (t.month as u32).clamp(1, 12), d: (t.day as u32).max(1) };
    let mut app = App {
        win,
        ui: Ui::default(),
        today,
        month: Date { d: 1, ..today },
        sel: today,
        events: Vec::new(),
        input: String::new(),
        focused: true,
        slide: Tween::new(1000),
        slide_dir: 1,
        status: String::new(),
    };
    app.load();
    app.run()
}

fn fmt_time(m: u32) -> String {
    format!("{}:{:02}", m / 60, m % 60)
}

/// "9:30 Dentist" / "14:00 Call" / "Dentist".
fn parse_input(s: &str) -> (Option<u32>, String) {
    let s = s.trim();
    if let Some((first, rest)) = s.split_once(' ') {
        if let Some((h, m)) = first.split_once(':') {
            if let (Ok(h), Ok(m)) = (h.parse::<u32>(), m.parse::<u32>()) {
                if h < 24 && m < 60 && !rest.trim().is_empty() {
                    return (Some(h * 60 + m), String::from(rest.trim()));
                }
            }
        }
    }
    (None, String::from(s))
}

impl App {
    fn load(&mut self) {
        let Ok(raw) = fs::read(FILE) else { return };
        let text = String::from_utf8_lossy(&raw);
        for line in text.lines() {
            let mut parts = line.splitn(3, ' ');
            let (Some(d), Some(t), Some(title)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let Some(date) = Date::parse(d) else { continue };
            let time = t.split_once(':').and_then(|(h, m)| Some(h.parse::<u32>().ok()? * 60 + m.parse::<u32>().ok()?));
            self.events.push(Ev { date, time, title: String::from(title) });
        }
        self.sort();
    }

    fn sort(&mut self) {
        self.events.sort_by(|a, b| a.date.cmp(&b.date).then(a.time.unwrap_or(0).cmp(&b.time.unwrap_or(0))));
    }

    fn save(&mut self) {
        let mut s = String::new();
        for e in &self.events {
            let t = e.time.map_or(String::from("--:--"), |m| format!("{:02}:{:02}", m / 60, m % 60));
            s.push_str(&format!("{} {} {}\n", e.date.key(), t, e.title));
        }
        let _ = fs::mkdir("home/.config");
        if let Err(e) = fs::write(FILE, s.as_bytes()) {
            self.status = format!("could not save: {}", e.name());
        }
    }

    fn set_month(&mut self, m: Date) {
        if m == self.month {
            return;
        }
        self.slide_dir = if m > self.month { 1 } else { -1 };
        self.month = m;
        if self.win.transitions() {
            self.slide.jump(0);
            self.slide.to(1000);
        }
    }

    fn select(&mut self, d: Date) {
        self.sel = d;
        self.set_month(Date { d: 1, ..d });
    }

    fn add_event(&mut self) {
        let (time, title) = parse_input(&self.input);
        if title.is_empty() {
            return;
        }
        let title: String = title.chars().filter(|c| !c.is_control()).take(80).collect();
        self.events.push(Ev { date: self.sel, time, title });
        self.sort();
        self.input.clear();
        self.save();
    }

    fn run(&mut self) -> i32 {
        loop {
            self.slide.step();
            self.frame(None);
            let t = if self.slide.moving() { 16 } else { 500 };
            let ev = match self.win.wait(Some(t)) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Key(0x1b) => self.focused = false,
                Event::Key(k) => {
                    self.focused = true;
                    self.frame(Some(k));
                }
                Event::Arrow(a) if !self.focused || self.input.is_empty() => {
                    let n = match a {
                        b'A' => -7,
                        b'B' => 7,
                        b'C' => 1,
                        _ => -1,
                    };
                    let d = self.sel.add_days(n);
                    self.select(d);
                }
                Event::Wheel(d) => {
                    let m = if d > 0 { self.month.next_month_start() } else { Date { d: 1, ..self.month.add_days(-1) } };
                    self.set_month(m);
                }
                Event::Tick | Event::Settings(_) | Event::Arrow(_) => {}
                e => self.ui.event(&e),
            }
            // the date changes at midnight
            let t = process::time_now();
            let now = Date { y: t.year as i32, m: (t.month as u32).clamp(1, 12), d: (t.day as u32).max(1) };
            if now != self.today {
                self.today = now;
            }
        }
    }

    fn frame(&mut self, key: Option<u8>) {
        let accent = self.win.accent();
        let now_ms = process::clock_ms();
        let mut act: Option<u32> = None;
        let mut pick: Option<Date> = None;
        let mut delete: Option<usize> = None;
        let enter;
        let hand;
        {
            let ui = &mut self.ui;
            let mut c = self.win.canvas();
            c.clear(theme::BG);

            // header
            let title = format!("{} {}", MONTHS[(self.month.m - 1) as usize], self.month.y);
            c.text(&title, 24, 22, 22, true, theme::INK);
            if ui.icon_button(&mut c, Rect::new(GRID_W - 116, 18, 32, 32), Icon::CaretLeft, true) {
                act = Some(1);
            }
            if ui.button(&mut c, Rect::new(GRID_W - 80, 19, 56, 30), "Today", false, accent) {
                act = Some(2);
            }
            if ui.icon_button(&mut c, Rect::new(GRID_W - 20, 18, 32, 32), Icon::CaretRight, true) {
                act = Some(3);
            }
            for (i, d) in WD.iter().enumerate() {
                let r = Rect::new(20 + i as i32 * CELL_W, 76, CELL_W, 20);
                c.text_centered(d, r, 12, true, if i >= 5 { theme::DIM } else { theme::SUBINK });
            }

            // month grid (slides horizontally when the month changes)
            let off = (1000 - self.slide.cur) * 40 / 1000 * self.slide_dir;
            let grid = Rect::new(20, GRID_Y, CELL_W * 7, CELL_H * 6);
            c.clip = grid;
            let first = weekday(self.month.y, self.month.m, 1) as i32;
            let start = self.month.add_days(-first);
            for k in 0..42 {
                let d = start.add_days(k);
                let (col, row) = (k % 7, k / 7);
                let r = Rect::new(20 + col * CELL_W + off, GRID_Y + row * CELL_H, CELL_W, CELL_H);
                let inside = d.m == self.month.m;
                let is_today = d == self.today;
                let is_sel = d == self.sel;
                if ui.clicked(r) {
                    pick = Some(d);
                }
                let cell = r.inset(3);
                if is_sel {
                    c.round(cell, 10, gui::blend(theme::BG, accent, 150));
                } else if ui.hovered(r) {
                    c.round(cell, 10, theme::HOVER);
                }
                let num = format!("{}", d.d);
                let nr = Rect::new(cell.x + 6, cell.y + 6, 28, 28);
                if is_today {
                    c.circle(nr.x + 14, nr.y + 14, 14, accent);
                }
                let fg = if is_today { theme::WHITE } else if !inside { gui::rgb(196, 198, 204) } else if col >= 5 { theme::SUBINK } else { theme::INK };
                c.text_centered(&num, nr, 14, is_today || is_sel, fg);
                let n = self.events.iter().filter(|e| e.date == d).count();
                for i in 0..n.min(3) as i32 {
                    c.circle(cell.x + 14 + i * 9, cell.y + cell.h - 10, 3, if inside { accent } else { theme::TRACK });
                }
            }
            c.clip = Rect::new(0, 0, W, H);

            // side panel: the selected day
            let px = GRID_W + 24;
            c.fill(Rect::new(GRID_W + 4, 0, W - GRID_W - 4, H), theme::SIDEBAR);
            c.fill(Rect::new(GRID_W + 4, 0, 1, H), theme::BORDER);
            let wd = weekday(self.sel.y, self.sel.m, self.sel.d) as usize;
            c.text(WD_LONG[wd], px, 22, 13, true, if self.sel == self.today { accent } else { theme::SUBINK });
            c.text(&format!("{} {}", self.sel.d, MONTHS[(self.sel.m - 1) as usize]), px, 40, 22, true, theme::INK);

            let field = Rect::new(px, 82, W - px - 20, 34);
            enter = ui.text_field(&mut c, field, &mut self.input, &mut self.focused, key, accent, now_ms);
            if self.input.is_empty() && !self.focused {
                c.text("Add an event", field.x + 10, field.y + 9, 14, false, theme::DIM);
            }
            c.text("e.g. 9:30 Dentist - Enter to add", px, 122, 12, false, theme::DIM);

            let mut y = 150;
            let day: Vec<(usize, Ev)> = self.events.iter().cloned().enumerate().filter(|(_, e)| e.date == self.sel).collect();
            if day.is_empty() {
                c.text("No events", px, y + 6, 14, false, theme::DIM);
            }
            for (idx, e) in day.iter().take(7) {
                let r = Rect::new(px - 6, y, W - px - 14, 40);
                let hov = ui.hovered(r);
                c.round(r, 9, if hov { theme::HOVER } else { theme::CARD });
                c.fill(Rect::new(r.x + 8, r.y + 9, 3, 22), accent);
                let t = e.time.map_or(String::from("All day"), fmt_time);
                c.text(&t, r.x + 20, r.y + 12, 12, true, theme::SUBINK);
                c.text(&gui::ellipsize(&e.title, 14, false, r.w - 120), r.x + 82, r.y + 11, 14, false, theme::INK);
                if hov && ui.icon_button(&mut c, Rect::new(r.x + r.w - 34, r.y + 4, 32, 32), Icon::Trash, true) {
                    delete = Some(*idx);
                }
                y += 46;
            }

            // upcoming (next 30 days, outside the selected day)
            let limit = self.today.add_days(30);
            let up: Vec<&Ev> = self.events.iter().filter(|e| e.date >= self.today && e.date <= limit && e.date != self.sel).take(3).collect();
            if !up.is_empty() {
                let mut y = H - 24 - 30 * up.len() as i32;
                c.text("Upcoming", px, y - 22, 12, true, theme::DIM);
                for e in up {
                    let wd = WD[weekday(e.date.y, e.date.m, e.date.d) as usize];
                    let label = format!("{wd} {} {}", e.date.d, &MONTHS[(e.date.m - 1) as usize][..3]);
                    c.text(&label, px, y, 12, false, theme::SUBINK);
                    c.text(&gui::ellipsize(&e.title, 13, false, W - px - 110), px + 84, y, 13, false, theme::INK);
                    y += 30;
                }
            }
            if !self.status.is_empty() {
                c.text(&self.status, 24, H - 26, 12, false, theme::RED);
            }
            hand = ui.hover_hand;
            ui.end_frame();
        }
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.present();

        if enter {
            self.add_event();
        }
        if let Some(i) = delete {
            self.events.remove(i);
            self.save();
        }
        match act {
            Some(1) => {
                let m = Date { d: 1, ..self.month.add_days(-1) };
                self.set_month(m);
            }
            Some(2) => {
                let t = self.today;
                self.select(t);
            }
            Some(3) => {
                let m = self.month.next_month_start();
                self.set_month(m);
            }
            _ => {}
        }
        if let Some(d) = pick {
            self.select(d);
        }
        if enter || delete.is_some() || act.is_some() || pick.is_some() {
            self.frame(None);
        }
    }
}
