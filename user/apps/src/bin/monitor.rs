//! Monitor: live CPU, memory and process information (a user-space GUI
//! app).
//!
//! Samples once a second: CPU use from the scheduler's tick counters
//! (`CPU_TIMES`), a 60-second history graph, memory from `SYS_INFO`, and the
//! process table from `PROC_LIST` with each process's share of the CPU over
//! the last second. Click a column title to sort by it.

#![no_std]
#![no_main]

use libquartz::abi::{pstate, CpuTimes, ProcInfo, SysInfo};
use libquartz::gui::{self, theme, Canvas, Event, Icon, Rect, Rgb, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const INIT_W: i32 = 700;
const INIT_H: i32 = 520;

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
const PAD: i32 = 20;
const HIST: usize = 60;
const TABLE_Y: i32 = 176;
const ROW_H: i32 = 30;
const COLS: [(&str, i32, bool); 6] = [
    // title, x offset, right-aligned
    ("Name", 12, false),
    ("PID", 250, true),
    ("Threads", 340, true),
    ("State", 372, false),
    ("CPU", 548, true),
    ("Memory", 648, true),
];

struct Row {
    pid: u64,
    name: String,
    threads: u32,
    state: &'static str,
    /// CPU share over the last sample, in tenths of a percent.
    cpu: u64,
    mem_kib: u64,
}

struct App {
    win: Window,
    ui: Ui,
    info: SysInfo,
    prev_cpu: CpuTimes,
    prev_ticks: Vec<(u64, u64)>,
    busy_hist: Vec<u32>,
    rows: Vec<Row>,
    sort: usize,
    desc: bool,
    selected: Option<u64>,
    scroll: usize,
    next_sample: u64,
}

fn main(_args: Args) -> i32 {
    let win = match Window::open("Monitor", INIT_W as u32, INIT_H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("monitor: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(560, 400);
    let mut app = App {
        win,
        ui: Ui::default(),
        info: process::sys_info(),
        prev_cpu: process::cpu_times(),
        prev_ticks: Vec::new(),
        busy_hist: Vec::new(),
        rows: Vec::new(),
        sort: 4,
        desc: true,
        selected: None,
        scroll: 0,
        next_sample: 0,
    };
    app.prev_ticks = process::proc_list().iter().map(|p| (p.pid, p.cpu_ticks)).collect();
    app.run()
}

fn state_name(p: &ProcInfo) -> &'static str {
    match p.state {
        pstate::RUNNING => "Running",
        pstate::READY => "Ready",
        pstate::BLOCKED => "Waiting",
        pstate::SLEEPING => "Sleeping",
        _ => "Exited",
    }
}

fn fmt_mem(kib: u64) -> String {
    if kib >= 10 * 1024 {
        format!("{} MiB", kib / 1024)
    } else if kib >= 1024 {
        format!("{}.{} MiB", kib / 1024, kib % 1024 * 10 / 1024)
    } else {
        format!("{kib} KiB")
    }
}

fn fmt_pct(tenths: u64) -> String {
    format!("{}.{}%", tenths / 10, tenths % 10)
}

fn fmt_uptime(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl App {
    fn sample(&mut self) {
        self.info = process::sys_info();
        let cpu = process::cpu_times();
        let dt = cpu.total.saturating_sub(self.prev_cpu.total).max(1);
        let idle = cpu.idle.saturating_sub(self.prev_cpu.idle).min(dt);
        let busy = ((dt - idle) * 1000 / dt) as u32;
        let kernel = cpu.kernel.saturating_sub(self.prev_cpu.kernel) * 1000 / dt;
        self.prev_cpu = cpu;
        self.busy_hist.push(busy);
        if self.busy_hist.len() > HIST {
            self.busy_hist.remove(0);
        }

        let list = process::proc_list();
        let mut rows = Vec::with_capacity(list.len() + 1);
        rows.push(Row { pid: 0, name: String::from("QuartzOS kernel"), threads: 0, state: "Running", cpu: kernel.min(1000), mem_kib: 0 });
        for p in list.iter().filter(|p| p.state != pstate::EXITED) {
            let prev = self.prev_ticks.iter().find(|(pid, _)| *pid == p.pid).map_or(p.cpu_ticks, |&(_, t)| t);
            rows.push(Row {
                pid: p.pid,
                name: String::from(p.name_str()),
                threads: p.threads.max(1),
                state: state_name(p),
                cpu: (p.cpu_ticks.saturating_sub(prev) * 1000 / dt).min(1000),
                mem_kib: p.mem_pages * 4,
            });
        }
        self.prev_ticks = list.iter().map(|p| (p.pid, p.cpu_ticks)).collect();
        self.rows = rows;
        self.sort_rows();
    }

    fn sort_rows(&mut self) {
        let k = self.sort;
        self.rows.sort_by(|a, b| {
            let o = match k {
                0 => a.name.cmp(&b.name),
                1 => a.pid.cmp(&b.pid),
                2 => a.threads.cmp(&b.threads),
                3 => a.state.cmp(b.state),
                4 => a.cpu.cmp(&b.cpu),
                _ => a.mem_kib.cmp(&b.mem_kib),
            };
            let o = if self.desc { o.reverse() } else { o };
            o.then(a.pid.cmp(&b.pid))
        });
    }

    fn run(&mut self) -> i32 {
        loop {
            let now = process::clock_ms();
            if now >= self.next_sample {
                self.sample();
                self.next_sample = now + 1000;
            }
            self.frame();
            let wait = self.next_sample.saturating_sub(process::clock_ms()).max(1);
            let ev = match self.win.wait(Some(wait)) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Wheel(d) => {
                    let max = self.rows.len().saturating_sub(Self::visible()) as i32;
                    self.scroll = (self.scroll as i32 + d).clamp(0, max.max(0)) as usize;
                }
                Event::Arrow(a) => self.move_sel(if a == b'A' { -1 } else if a == b'B' { 1 } else { 0 }),
                Event::Tick | Event::Settings(_) | Event::Key(_) => {}
                e => self.ui.event(&e),
            }
        }
    }

    fn visible() -> usize {
        ((win_h() - TABLE_Y - 34 - 12) / ROW_H) as usize
    }

    fn move_sel(&mut self, d: i32) {
        if d == 0 || self.rows.is_empty() {
            return;
        }
        let i = self.selected.and_then(|s| self.rows.iter().position(|r| r.pid == s)).map_or(0, |i| (i as i32 + d).clamp(0, self.rows.len() as i32 - 1) as usize);
        self.selected = Some(self.rows[i].pid);
        let vis = Self::visible();
        if i < self.scroll {
            self.scroll = i;
        } else if i >= self.scroll + vis {
            self.scroll = i + 1 - vis;
        }
    }

    fn frame(&mut self) {
        set_size(&self.win);
        let accent = self.win.accent();
        let mut sort_click: Option<usize> = None;
        let mut row_click: Option<u64> = None;
        {
            let ui = &mut self.ui;
            let mut c = self.win.canvas();
            c.clear(theme::BG);
            let cw = (win_w() - 2 * PAD - 2 * 14) / 3;
            let card = |i: i32| Rect::new(PAD + i * (cw + 14), PAD, cw, 132);

            // CPU card with a 60-second graph
            let r = card(0);
            c.shadow(r, 12);
            c.round(r, 12, theme::CARD);
            c.icon(Icon::Cpu, r.x + 14, r.y + 14, 20, accent);
            c.text("CPU", r.x + 42, r.y + 15, 13, true, theme::SUBINK);
            let busy = self.busy_hist.last().copied().unwrap_or(0) as u64;
            c.text(&fmt_pct(busy), r.x + 14, r.y + 40, 28, true, theme::INK);
            let cores = self.info.cores.max(1);
            let sub = if cores > 1 { format!("{cores} cores, programs run on 1") } else { String::from("1 core") };
            c.text(&gui::ellipsize(&sub, 12, false, r.w - 28), r.x + 14, r.y + 76, 12, false, theme::DIM);
            graph(&mut c, Rect::new(r.x + 14, r.y + 96, r.w - 28, 26), &self.busy_hist, accent);

            // memory card
            let r = card(1);
            c.shadow(r, 12);
            c.round(r, 12, theme::CARD);
            c.icon(Icon::Memory, r.x + 14, r.y + 14, 20, accent);
            c.text("Memory", r.x + 42, r.y + 15, 13, true, theme::SUBINK);
            let total = self.info.mem_total.max(1);
            let used = total.saturating_sub(self.info.mem_free);
            c.text(&format!("{} MiB", used >> 20), r.x + 14, r.y + 40, 28, true, theme::INK);
            c.text(&format!("used of {} MiB", total >> 20), r.x + 14, r.y + 76, 12, false, theme::DIM);
            let bar = Rect::new(r.x + 14, r.y + 104, r.w - 28, 8);
            c.round(bar, 4, theme::TRACK);
            let fw = ((bar.w as u64 * used / total) as i32).max(8);
            c.round(Rect::new(bar.x, bar.y, fw, bar.h), 4, accent);

            // processes card
            let r = card(2);
            c.shadow(r, 12);
            c.round(r, 12, theme::CARD);
            c.icon(Icon::Pulse, r.x + 14, r.y + 14, 20, accent);
            c.text("Processes", r.x + 42, r.y + 15, 13, true, theme::SUBINK);
            let procs = self.rows.len().saturating_sub(1);
            let threads: u32 = self.rows.iter().skip(1).map(|r| r.threads).sum();
            c.text(&format!("{procs}"), r.x + 14, r.y + 40, 28, true, theme::INK);
            c.text(&format!("{threads} threads"), r.x + 14, r.y + 76, 12, false, theme::DIM);
            c.text(&format!("Up {}", fmt_uptime(self.info.uptime_ms)), r.x + 14, r.y + 100, 12, false, theme::DIM);

            // process table
            let t = Rect::new(PAD, TABLE_Y, win_w() - 2 * PAD, win_h() - TABLE_Y - PAD);
            c.shadow(t, 12);
            c.round(t, 12, theme::CARD);
            for (i, &(title, x, right)) in COLS.iter().enumerate() {
                let tw = gui::text_width(title, 12, true);
                let tx = if right { t.x + x - tw } else { t.x + x };
                let hit = Rect::new(tx - 6, t.y + 6, tw + 26, 24);
                if ui.clicked(hit) {
                    sort_click = Some(i);
                }
                let active = self.sort == i;
                c.text(title, tx, t.y + 12, 12, true, if active { theme::INK } else { theme::DIM });
                if active {
                    let ic = if self.desc { Icon::CaretDown } else { Icon::CaretUp };
                    let ix = if right { tx - 18 } else { tx + tw + 2 };
                    c.icon(ic, ix, t.y + 11, 16, theme::SUBINK);
                }
            }
            c.fill(Rect::new(t.x, t.y + 34, t.w, 1), theme::BORDER);
            let body = Rect::new(t.x, t.y + 35, t.w, t.h - 47);
            c.clip = body;
            for (k, row) in self.rows.iter().skip(self.scroll).take(Self::visible()).enumerate() {
                let rr = Rect::new(t.x + 6, body.y + 4 + k as i32 * ROW_H, t.w - 12, ROW_H - 2);
                let sel = self.selected == Some(row.pid);
                if ui.clicked(rr) {
                    row_click = Some(row.pid);
                }
                if sel {
                    c.round(rr, 7, accent);
                } else if ui.hovered(rr) {
                    c.round(rr, 7, theme::HOVER);
                }
                let ink = if sel { theme::WHITE } else { theme::INK };
                let sub = if sel { theme::WHITE } else { theme::SUBINK };
                let ty = rr.y + (rr.h - gui::line_height(13)) / 2;
                let cell = |c: &mut Canvas, i: usize, s: &str, col: Rgb| {
                    let (_, x, right) = COLS[i];
                    let w = gui::text_width(s, 13, false);
                    c.text(s, if right { t.x + x - w } else { t.x + x }, ty, 13, false, col);
                };
                cell(&mut c, 0, &gui::ellipsize(&row.name, 13, false, 200), ink);
                cell(&mut c, 1, &format!("{}", row.pid), sub);
                cell(&mut c, 2, &if row.pid == 0 { String::from("-") } else { format!("{}", row.threads) }, sub);
                cell(&mut c, 3, row.state, sub);
                cell(&mut c, 4, &fmt_pct(row.cpu), ink);
                cell(&mut c, 5, &if row.pid == 0 { String::from("-") } else { fmt_mem(row.mem_kib) }, sub);
            }
            ui.end_frame();
        }
        self.win.present();
        if let Some(i) = sort_click {
            if self.sort == i {
                self.desc = !self.desc;
            } else {
                self.sort = i;
                self.desc = matches!(i, 2 | 4 | 5); // numbers: biggest first
            }
            self.sort_rows();
            self.frame();
        } else if let Some(pid) = row_click {
            self.selected = Some(pid);
            self.frame();
        }
    }
}

/// Filled area graph of values 0..=1000, newest on the right.
fn graph(c: &mut Canvas, r: Rect, hist: &[u32], accent: Rgb) {
    c.fill(Rect::new(r.x, r.y + r.h, r.w, 1), theme::BORDER);
    if hist.len() < 2 {
        return;
    }
    let step16 = r.w * 16 / (HIST as i32 - 1);
    let x0 = r.x * 16 + r.w * 16 - step16 * (hist.len() as i32 - 1);
    let y_of = |v: u32| r.y * 16 + r.h * 16 - (v.min(1000) as i32 * r.h * 16 / 1000);
    // area: one column per pixel, interpolated between samples
    for px in (x0 >> 4)..(r.x + r.w) {
        let f = (px * 16 - x0).max(0);
        let i = (f / step16) as usize;
        let rem = f % step16;
        let a = hist[i.min(hist.len() - 1)] as i32;
        let b = hist[(i + 1).min(hist.len() - 1)] as i32;
        let v = (a + (b - a) * rem / step16.max(1)) as u32;
        let top = y_of(v) >> 4;
        c.fill_a(Rect::new(px, top, 1, r.y + r.h - top), accent, 40);
    }
    for i in 0..hist.len() - 1 {
        let xa = x0 + step16 * i as i32;
        c.line16(xa, y_of(hist[i]), xa + step16, y_of(hist[i + 1]), 24, accent);
    }
}
