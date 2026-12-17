//! Task Manager: processes, live performance and the hardware inventory.
//!
//! * Processes: every program with its threads, CPU use (over the last
//!   second, of all cores), memory and state; sort by any column; End task.
//! * Performance: CPU (total and per core, 60 s graphs, model, speed, cores),
//!   memory (used, available, modules with type and speed from SMBIOS,
//!   kernel heap, home/ storage), each disk, and the display adapter.
//! * Hardware: computer model, BIOS, every PCI device and what QuartzOS
//!   drives (audio, camera, touch input).
//!
//! Data comes from `PROC_LIST`, `SYS_INFO` and `HW_INFO`, refreshed once a
//! second.

#![no_std]
#![no_main]

extern crate alloc;

use libquartz::abi::{pstate, win, ProcInfo};
use libquartz::gui::{self, rgb, theme, Canvas, Event, Icon, Rect, Rgb, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const INIT_W: i32 = 960;
const INIT_H: i32 = 620;
const SIDE: i32 = 200;
const HIST: usize = 60;
const GREEN: Rgb = rgb(48, 199, 136);
const PURPLE: Rgb = rgb(175, 82, 222);
const ORANGE: Rgb = rgb(255, 149, 10);
const CONTENT_BG: Rgb = rgb(247, 247, 249);
const SEP: Rgb = rgb(234, 235, 239);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Processes,
    Cpu,
    Memory,
    Disk(usize),
    Gpu,
    Hardware,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Name,
    Cpu,
    Mem,
    Pid,
}

struct Proc {
    info: ProcInfo,
    /// CPU in tenths of a percent of the whole machine.
    cpu: u32,
}

#[derive(Default)]
struct Hw {
    lines: Vec<(String, String)>,
}

impl Hw {
    fn get(&self, k: &str) -> &str {
        self.lines.iter().find(|(a, _)| a == k).map_or("", |(_, b)| b.as_str())
    }
    fn all(&self, k: &str) -> Vec<&str> {
        self.lines.iter().filter(|(a, _)| a == k).map(|(_, b)| b.as_str()).collect()
    }
}

struct App {
    win: Window,
    s: St,
}

struct St {
    ui: Ui,
    tab: Tab,
    sort: Sort,
    sel: Option<u64>,
    scroll: i32,
    procs: Vec<Proc>,
    prev_ticks: Vec<(u64, u64)>,
    prev_total: u64,
    hw: Hw,
    cpu_hist: Vec<u32>,
    core_hist: Vec<Vec<u32>>,
    mem_hist: Vec<u32>,
    last: u64,
    msg: Option<String>,
}

fn main(_args: Args) -> i32 {
    let win = match Window::open("Task Manager", INIT_W as u32, INIT_H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("monitor: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(720, 460);
    let mut app = App {
        win,
        s: St {
        ui: Ui::default(),
        tab: Tab::Processes,
        sort: Sort::Cpu,
        sel: None,
        scroll: 0,
        procs: Vec::new(),
        prev_ticks: Vec::new(),
        prev_total: 0,
        hw: Hw::default(),
        cpu_hist: Vec::new(),
        core_hist: Vec::new(),
        mem_hist: Vec::new(),
        last: 0,
        msg: None,
        },
    };
    app.s.sample();
    app.run()
}

fn parse_hw(s: &str) -> Hw {
    Hw { lines: s.lines().filter_map(|l| l.split_once('=')).map(|(a, b)| (String::from(a), String::from(b))).collect() }
}

fn size_str(b: u64) -> String {
    if b >= 1 << 40 {
        format!("{}.{} TB", b >> 40, ((b & ((1 << 40) - 1)) * 10) >> 40)
    } else if b >= 1 << 30 {
        format!("{}.{} GB", b >> 30, ((b & ((1 << 30) - 1)) * 10) >> 30)
    } else if b >= 1 << 20 {
        format!("{}.{} MB", b >> 20, ((b & 0xfffff) * 10) >> 20)
    } else if b >= 1024 {
        format!("{} KB", b.div_ceil(1024))
    } else {
        format!("{b} B")
    }
}

fn push(h: &mut Vec<u32>, v: u32) {
    h.push(v);
    if h.len() > HIST {
        h.remove(0);
    }
}

impl App {
    fn run(&mut self) -> i32 {
        loop {
            let ev = match self.win.wait(Some(1000)) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Wheel(d) => self.s.scroll = (self.s.scroll + d * 40).max(0),
                Event::Key(0x1b) => self.s.sel = None,
                Event::Arrow(a) => self.s.arrow(a),
                Event::Tick | Event::Settings(_) | Event::Resized { .. } | Event::Key(_) => {}
                e => self.s.ui.event(&e),
            }
            if process::clock_ms().wrapping_sub(self.s.last) >= 950 {
                self.s.sample();
            }
            self.frame();
        }
    }

    fn frame(&mut self) {
        let accent = self.win.settings.accent;
        let mut kill = None;
        {
            let mut c = self.win.canvas();
            let (w, h) = (c.w, c.h);
            c.clear(CONTENT_BG);
            c.fill(Rect::new(0, 0, SIDE, h), theme::SIDEBAR);
            c.fill(Rect::new(SIDE, 0, 1, h), theme::BORDER);
            c.text("Task Manager", 18, 18, 18, true, theme::INK);
            let mut y = 62;
            let cpu_now = self.s.cpu_hist.last().copied().unwrap_or(0);
            let mem_now = self.s.mem_hist.last().copied().unwrap_or(0);
            let disks = self.s.hw.all("disk");
            let tabs = self.s.tabs();
            for t in &tabs {
                let (name, sub, ic, col): (String, String, Icon, Rgb) = match t {
                    Tab::Processes => ("Processes".into(), format!("{} running", self.s.procs.len()), Icon::Grid, accent),
                    Tab::Cpu => ("CPU".into(), format!("{}%", cpu_now / 10), Icon::Cpu, accent),
                    Tab::Memory => ("Memory".into(), format!("{}%", mem_now / 10), Icon::Memory, PURPLE),
                    Tab::Disk(i) => {
                        let f: Vec<&str> = disks.get(*i).map_or(Vec::new(), |d| d.split('|').collect());
                        (format!("Disk {i}"), f.get(3).map_or(String::new(), |s| String::from(*s)), Icon::Drives, GREEN)
                    }
                    Tab::Gpu => ("Display".into(), String::from(self.s.hw.get("display")), Icon::Monitor, ORANGE),
                    Tab::Hardware => ("Hardware".into(), "Devices and drivers".into(), Icon::Info, rgb(108, 116, 130)),
                };
                let r = Rect::new(10, y, SIDE - 20, 50);
                let sel = *t == self.s.tab;
                if sel {
                    c.round(r, 10, gui::blend(theme::SIDEBAR, accent, 150));
                } else if self.s.ui.hovered(r) {
                    c.round_a(r, 10, 0, 12);
                }
                if self.s.ui.clicked(r) {
                    self.s.tab = *t;
                    self.s.scroll = 0;
                }
                c.icon(ic, r.x + 10, r.y + 14, 22, col);
                c.text(&name, r.x + 42, r.y + 8, 14, true, theme::INK);
                let sub = gui::ellipsize(&sub, 12, false, r.w - 50);
                c.text(&sub, r.x + 42, r.y + 28, 12, false, theme::DIM);
                y += 54;
            }
            let area = Rect::new(SIDE + 24, 20, w - SIDE - 48, h - 40);
            match self.s.tab {
                Tab::Processes => kill = self.s.processes(&mut c, area, accent),
                Tab::Cpu => self.s.cpu(&mut c, area, accent),
                Tab::Memory => self.s.memory(&mut c, area),
                Tab::Disk(i) => self.s.disk(&mut c, area, i),
                Tab::Gpu => self.s.gpu(&mut c, area),
                Tab::Hardware => self.s.hardware(&mut c, area),
            }
            if let Some(m) = &self.s.msg {
                let mw = gui::text_width(m, 13, false) + 32;
                let r = Rect::new(SIDE + (w - SIDE - mw) / 2, h - 52, mw, 34);
                c.shadow(r, 10);
                c.round(r, 10, theme::INK);
                c.text_centered(m, r, 13, false, theme::WHITE);
            }
        }
        let hand = self.s.ui.hover_hand;
        self.s.ui.end_frame();
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.present();
        if let Some(pid) = kill {
            self.s.msg = Some(match process::kill(pid) {
                Ok(()) => format!("Ended process {pid}"),
                Err(e) => format!("Could not end {pid}: {}", e.name()),
            });
            self.s.sel = None;
            self.s.sample();
        }
    }

}

impl St {
    fn arrow(&mut self, a: u8) {
        let tabs = self.tabs();
        let i = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
        match a {
            b'A' if i > 0 => self.tab = tabs[i - 1],
            b'B' if i + 1 < tabs.len() => self.tab = tabs[i + 1],
            _ => {}
        }
    }

    fn tabs(&self) -> Vec<Tab> {
        let mut v = vec![Tab::Processes, Tab::Cpu, Tab::Memory];
        for i in 0..self.hw.all("disk").len() {
            v.push(Tab::Disk(i));
        }
        v.push(Tab::Gpu);
        v.push(Tab::Hardware);
        v
    }

    fn sample(&mut self) {
        self.last = process::clock_ms();
        self.hw = parse_hw(&process::hw_info());
        // per-core load from (ticks, idle) deltas
        let cores: Vec<(u64, u64)> = self
            .hw
            .all("core")
            .iter()
            .filter_map(|c| {
                let mut it = c.split('|').skip(1);
                Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
            })
            .collect();
        if self.core_hist.len() != cores.len() {
            self.core_hist = vec![Vec::new(); cores.len()];
        }
        let mut tot = (0u64, 0u64);
        for (i, &(t, idle)) in cores.iter().enumerate() {
            let (pt, pi) = self.prev_ticks.get(i).copied().unwrap_or((t, idle));
            let (dt, di) = (t.saturating_sub(pt), idle.saturating_sub(pi));
            tot.0 += dt;
            tot.1 += di;
            let busy = if dt == 0 { 0 } else { ((dt - di.min(dt)) * 1000 / dt) as u32 };
            push(&mut self.core_hist[i], busy);
        }
        let busy_all = if tot.0 == 0 { 0 } else { ((tot.0 - tot.1.min(tot.0)) * 1000 / tot.0) as u32 };
        push(&mut self.cpu_hist, busy_all);
        // processes: CPU share of all cores' ticks in this interval
        let all: u64 = cores.iter().map(|c| c.0).sum();
        let span = all.saturating_sub(self.prev_total).max(1);
        let old: Vec<(u64, u64)> = self.procs.iter().map(|p| (p.info.pid, p.info.cpu_ticks)).collect();
        self.procs = process::proc_list()
            .into_iter()
            .filter(|p| p.state != pstate::EXITED)
            .map(|info| {
                let prev = old.iter().find(|(pid, _)| *pid == info.pid).map_or(info.cpu_ticks, |o| o.1);
                let cpu = (info.cpu_ticks.saturating_sub(prev) * 1000 / span).min(1000) as u32;
                Proc { info, cpu }
            })
            .collect();
        self.prev_ticks = cores;
        self.prev_total = all;
        let total: u64 = self.hw.get("mem_total").parse().unwrap_or(1);
        let free: u64 = self.hw.get("mem_free").parse().unwrap_or(0);
        push(&mut self.mem_hist, ((total - free.min(total)) * 1000 / total.max(1)) as u32);
    }

    fn header(&self, c: &mut Canvas, a: Rect, title: &str, sub: &str) {
        c.text(title, a.x, a.y, 22, true, theme::INK);
        let tw = gui::text_width(title, 22, true);
        let sub = gui::ellipsize(sub, 14, false, a.w - tw - 20);
        let sw = gui::text_width(&sub, 14, false);
        c.text(&sub, a.x + a.w - sw, a.y + 6, 14, false, theme::SUBINK);
    }

    fn processes(&mut self, c: &mut Canvas, a: Rect, accent: Rgb) -> Option<u64> {
        self.header(c, a, "Processes", &format!("{} processes, {} threads", self.procs.len(), self.procs.iter().map(|p| p.info.threads as u64).sum::<u64>()));
        let cols = [("Name", Sort::Name, 0), ("PID", Sort::Pid, a.w * 42 / 100), ("Threads", Sort::Pid, a.w * 52 / 100), ("State", Sort::Pid, a.w * 63 / 100), ("CPU", Sort::Cpu, a.w * 76 / 100), ("Memory", Sort::Mem, a.w * 88 / 100)];
        let head = Rect::new(a.x, a.y + 44, a.w, 30);
        c.round(head, 8, theme::CARD);
        for (i, (name, s, x)) in cols.iter().enumerate() {
            let hr = Rect::new(a.x + x, head.y, 80, 30);
            let active = self.sort == *s && (i == 0 || i == 1 || i == 4 || i == 5);
            if (i == 0 || i == 1 || i == 4 || i == 5) && self.ui.clicked(hr) {
                self.sort = *s;
            }
            c.text(name, hr.x + 12, hr.y + 8, 12, true, if active { accent } else { theme::DIM });
        }
        let mut list: Vec<&Proc> = self.procs.iter().collect();
        match self.sort {
            Sort::Name => list.sort_by(|x, y| x.info.name_str().cmp(y.info.name_str())),
            Sort::Cpu => list.sort_by(|x, y| y.cpu.cmp(&x.cpu).then(y.info.cpu_ticks.cmp(&x.info.cpu_ticks))),
            Sort::Mem => list.sort_by(|x, y| y.info.mem_pages.cmp(&x.info.mem_pages)),
            Sort::Pid => list.sort_by(|x, y| x.info.pid.cmp(&y.info.pid)),
        }
        let body = Rect::new(a.x, head.y + 36, a.w, a.h - 36 - 44 - 56);
        let row_h = 38;
        let max_scroll = (list.len() as i32 * row_h - body.h).max(0);
        self.scroll = self.scroll.min(max_scroll);
        c.round(body, 10, theme::CARD);
        c.stroke(body, 10, theme::BORDER);
        let clip = c.clip;
        c.clip = body;
        self.ui.region = Some(body);
        for (k, p) in list.iter().enumerate() {
            let r = Rect::new(body.x, body.y + k as i32 * row_h - self.scroll, body.w, row_h);
            if r.y + r.h < body.y || r.y > body.y + body.h {
                continue;
            }
            let sel = self.sel == Some(p.info.pid);
            if sel {
                c.fill(r, gui::blend(theme::CARD, accent, 70));
            } else if self.ui.hovered(r) {
                c.fill(r, theme::HOVER);
            }
            if k > 0 {
                c.fill(Rect::new(r.x + 12, r.y, r.w - 24, 1), SEP);
            }
            if self.ui.clicked(r) {
                self.sel = Some(p.info.pid);
            }
            let ty = r.y + (r.h - gui::line_height(14)) / 2;
            c.icon(Icon::App, r.x + 12, r.y + 9, 20, accent);
            c.text(p.info.name_str(), r.x + 40, ty, 14, true, theme::INK);
            c.text(&format!("{}", p.info.pid), r.x + cols[1].2 + 12, ty, 14, false, theme::SUBINK);
            c.text(&format!("{}", p.info.threads.max(1)), r.x + cols[2].2 + 12, ty, 14, false, theme::SUBINK);
            let st = match p.info.state {
                pstate::RUNNING => "Running",
                pstate::READY => "Ready",
                pstate::BLOCKED => "Waiting",
                pstate::SLEEPING => "Sleeping",
                _ => "Exited",
            };
            c.text(st, r.x + cols[3].2 + 12, ty, 14, false, theme::SUBINK);
            // CPU with a heat tint
            let cx = r.x + cols[4].2 + 4;
            if p.cpu > 0 {
                c.round_a(Rect::new(cx, r.y + 8, 64, r.h - 16), 6, ORANGE, (p.cpu * 200 / 1000 + 30).min(220));
            }
            c.text(&format!("{}.{}%", p.cpu / 10, p.cpu % 10), cx + 8, ty, 14, false, theme::INK);
            c.text(&size_str(p.info.mem_pages * 4096), r.x + cols[5].2 + 12, ty, 14, false, theme::INK);
        }
        self.ui.region = None;
        c.clip = clip;
        // footer: End task
        let fy = a.y + a.h - 44;
        let selp = self.sel.and_then(|pid| self.procs.iter().find(|p| p.info.pid == pid));
        let label = match selp {
            Some(p) => format!("Selected: {} (pid {})", p.info.name_str(), p.info.pid),
            None => String::from("Select a process to end it"),
        };
        c.text(&label, a.x, fy + 12, 13, false, theme::DIM);
        let br = Rect::new(a.x + a.w - 130, fy, 130, 36);
        let can = selp.is_some();
        c.round(br, 9, if can { if self.ui.hovered(br) { rgb(240, 80, 70) } else { theme::RED } } else { theme::TRACK });
        c.text_centered("End task", br, 14, true, if can { theme::WHITE } else { theme::DIM });
        if can && self.ui.clicked(br) {
            return self.sel;
        }
        None
    }

    fn cpu(&mut self, c: &mut Canvas, a: Rect, accent: Rgb) {
        let brand = self.hw.get("cpu_brand");
        let brand = if brand.is_empty() { self.hw.get("cpu") } else { brand };
        self.header(c, a, "CPU", brand);
        let g = Rect::new(a.x, a.y + 44, a.w, (a.h - 44) * 45 / 100);
        let now = self.cpu_hist.last().copied().unwrap_or(0);
        graph(c, g, &self.cpu_hist, accent, &format!("Utilization {}%", now / 10));
        // per core
        let n = self.core_hist.len().max(1) as i32;
        let cols = n.min(8);
        let rows = (n + cols - 1) / cols;
        let cw = (a.w - (cols - 1) * 8) / cols;
        let ch = 64;
        let top = g.y + g.h + 14;
        for (i, hist) in self.core_hist.iter().enumerate() {
            let r = Rect::new(a.x + (i as i32 % cols) * (cw + 8), top + (i as i32 / cols) * (ch + 8), cw, ch);
            graph(c, r, hist, accent, &format!("CPU {i}  {}%", hist.last().copied().unwrap_or(0) / 10));
        }
        let ky = top + rows * (ch + 8) + 8;
        let tsc: u64 = self.hw.get("cpu_tsc_khz").parse().unwrap_or(0);
        let max = self.hw.get("cpu_max_mhz");
        let up: u64 = self.hw.get("uptime_ms").parse().unwrap_or(0) / 1000;
        let threads: u64 = self.procs.iter().map(|p| p.info.threads as u64).sum();
        let facts = [
            ("Base speed", format!("{}.{:02} GHz", tsc / 1_000_000, (tsc / 10_000) % 100)),
            ("Max speed", if max.is_empty() || max == "0" { String::from("-") } else { format!("{max} MHz") }),
            ("Cores", String::from(if self.hw.get("cpu_cores").is_empty() { "-" } else { self.hw.get("cpu_cores") })),
            ("Logical processors", format!("{}", self.core_hist.len())),
            ("Processes", format!("{}", self.procs.len())),
            ("Threads", format!("{threads}")),
            ("Up time", format!("{}:{:02}:{:02}:{:02}", up / 86400, (up / 3600) % 24, (up / 60) % 60, up % 60)),
            ("Vendor", String::from(self.hw.get("cpu_vendor"))),
        ];
        facts_grid(c, Rect::new(a.x, ky, a.w, a.y + a.h - ky), &facts);
    }

    fn memory(&mut self, c: &mut Canvas, a: Rect) {
        let total: u64 = self.hw.get("mem_total").parse().unwrap_or(0);
        let free: u64 = self.hw.get("mem_free").parse().unwrap_or(0);
        let dimms = self.hw.all("dimm");
        let installed: u64 = dimms.iter().filter_map(|d| d.split('|').next()?.parse::<u64>().ok()).sum::<u64>() << 20;
        let head = if installed > 0 { format!("{} installed", size_str(installed)) } else { size_str(total) };
        self.header(c, a, "Memory", &head);
        let g = Rect::new(a.x, a.y + 44, a.w, (a.h - 44) * 40 / 100);
        graph(c, g, &self.mem_hist, PURPLE, &format!("In use {}", size_str(total - free.min(total))));
        // composition bar
        let by = g.y + g.h + 14;
        let bar = Rect::new(a.x, by, a.w, 22);
        c.round(bar, 6, theme::TRACK);
        let used_w = ((total - free.min(total)) * bar.w as u64 / total.max(1)) as i32;
        c.round(Rect::new(bar.x, bar.y, used_w.max(6), bar.h), 6, PURPLE);
        let f0: Vec<&str> = dimms.first().map_or(Vec::new(), |d| d.split('|').collect());
        let speed = f0.get(2).filter(|s| **s != "0").map_or(String::from("-"), |s| format!("{s} MT/s"));
        let (heap_u, heap_t) = self.hw.get("kernel_heap").split_once('|').map_or((0, 0), |(u, t)| (u.parse().unwrap_or(0), t.parse().unwrap_or(0)));
        let home: Vec<u64> = self.hw.get("home").split('|').filter_map(|v| v.parse().ok()).collect();
        let mut facts = vec![
            ("In use", size_str(total - free.min(total))),
            ("Available", size_str(free)),
            ("Usable by QuartzOS", size_str(total)),
            ("Type", String::from(f0.get(1).copied().unwrap_or("-"))),
            ("Speed", speed),
            ("Slots used", if dimms.is_empty() { String::from("-") } else { format!("{}", dimms.len()) }),
            ("Form factor", String::from(f0.get(5).filter(|s| !s.is_empty()).copied().unwrap_or("-"))),
            ("Kernel heap", format!("{} of {}", size_str(heap_u), size_str(heap_t))),
        ];
        if home.len() >= 3 {
            facts.push(("home/ files", format!("{} in {} files (max {})", size_str(home[0]), home[1], size_str(home[2]))));
        }
        let fy = by + 36;
        let used = facts_grid(c, Rect::new(a.x, fy, a.w, a.y + a.h - fy), &facts);
        // modules
        let mut y = fy + used + 8;
        for d in &dimms {
            let f: Vec<&str> = d.split('|').collect();
            if y + 26 > a.y + a.h {
                break;
            }
            let t = format!(
                "{}  {}  {} MT/s  {}  {}",
                f.get(3).copied().unwrap_or("Slot"),
                size_str(f.first().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0) << 20),
                f.get(2).copied().unwrap_or("?"),
                f.get(1).copied().unwrap_or(""),
                f.get(4).copied().unwrap_or("")
            );
            c.text(&gui::ellipsize(&t, 13, false, a.w), a.x, y, 13, false, theme::SUBINK);
            y += 24;
        }
    }

    fn disk(&mut self, c: &mut Canvas, a: Rect, i: usize) {
        let disks = self.hw.all("disk");
        let f: Vec<&str> = disks.get(i).map_or(Vec::new(), |d| d.split('|').collect());
        let model = f.get(1).copied().unwrap_or("");
        self.header(c, a, &format!("Disk {i}"), model);
        let bytes: u64 = f.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
        let facts = [
            ("Name", String::from(f.first().copied().unwrap_or("-"))),
            ("Model", String::from(model)),
            ("Capacity", if bytes > 0 { size_str(bytes) } else { String::from("-") }),
            ("Type", String::from(f.get(3).copied().unwrap_or("-"))),
        ];
        facts_grid(c, Rect::new(a.x, a.y + 50, a.w, a.h - 50), &facts);
    }

    fn gpu(&mut self, c: &mut Canvas, a: Rect) {
        let gpus = self.hw.all("gpu");
        let g: Vec<&str> = gpus.first().map_or(Vec::new(), |d| d.split('|').collect());
        let name = if g.is_empty() { String::from("Display adapter") } else { format!("{} display adapter", g[0]) };
        self.header(c, a, "Display", &name);
        let facts = [
            ("Resolution", String::from(self.hw.get("display"))),
            ("Adapter", g.get(3).map_or(String::from("-"), |s| String::from(*s))),
            ("PCI", g.get(1).map_or(String::from("-"), |s| format!("{s}  ({})", g.get(2).copied().unwrap_or("")))),
            ("Device ID", g.get(2).map_or(String::from("-"), |s| String::from(*s))),
            ("Rendering", String::from("Software (CPU); no GPU driver yet")),
            ("Output", String::from("UEFI framebuffer, 32-bit colour")),
        ];
        facts_grid(c, Rect::new(a.x, a.y + 50, a.w, a.h - 50), &facts);
    }

    fn hardware(&mut self, c: &mut Canvas, a: Rect) {
        let model = format!("{} {}", self.hw.get("vendor"), self.hw.get("product"));
        self.header(c, a, "Hardware", model.trim());
        let facts = [
            ("BIOS", String::from(self.hw.get("bios"))),
            ("Audio", String::from(self.hw.get("audio"))),
            ("Camera", String::from(self.hw.get("camera"))),
            ("Touch input", String::from(self.hw.get("touch"))),
        ];
        let used = facts_grid(c, Rect::new(a.x, a.y + 44, a.w, 200), &facts);
        let pci = self.hw.all("pci");
        let body = Rect::new(a.x, a.y + 44 + used + 10, a.w, a.h - 54 - used);
        c.round(body, 10, theme::CARD);
        c.stroke(body, 10, theme::BORDER);
        let row_h = 30;
        let max_scroll = (pci.len() as i32 * row_h - body.h + 8).max(0);
        self.scroll = self.scroll.min(max_scroll);
        let clip = c.clip;
        c.clip = body;
        for (k, d) in pci.iter().enumerate() {
            let f: Vec<&str> = d.split('|').collect();
            let y = body.y + 6 + k as i32 * row_h - self.scroll;
            if y + row_h < body.y || y > body.y + body.h {
                continue;
            }
            c.text(f.first().copied().unwrap_or(""), body.x + 14, y + 6, 13, false, theme::DIM);
            c.text(f.get(1).copied().unwrap_or(""), body.x + 100, y + 6, 13, false, theme::SUBINK);
            c.text(&gui::ellipsize(f.get(3).copied().unwrap_or(""), 13, true, body.w - 220), body.x + 200, y + 6, 13, true, theme::INK);
        }
        c.clip = clip;
    }
}

/// A 60-second load graph (values in 0..=1000) with a caption.
fn graph(c: &mut Canvas, r: Rect, hist: &[u32], col: Rgb, caption: &str) {
    c.round(r, 10, theme::CARD);
    c.stroke(r, 10, theme::BORDER);
    let inner = Rect::new(r.x + 10, r.y + 26, r.w - 20, r.h - 36);
    for k in 1..4 {
        c.fill(Rect::new(inner.x, inner.y + inner.h * k / 4, inner.w, 1), SEP);
    }
    let n = HIST as i32;
    let step = inner.w as f32 / (n - 1) as f32;
    let base = hist.len() as i32 - n;
    let pt = |i: i32| -> (i32, i32) {
        let v = if i + base >= 0 { hist[(i + base) as usize] as i32 } else { 0 };
        (inner.x + (i as f32 * step) as i32, inner.y + inner.h - v * inner.h / 1000)
    };
    // filled area, then the line
    for i in 0..n - 1 {
        let (x0, y0) = pt(i);
        let (x1, y1) = pt(i + 1);
        for x in x0..x1.max(x0 + 1) {
            let yy = y0 + (y1 - y0) * (x - x0) / (x1 - x0).max(1);
            c.fill_a(Rect::new(x, yy, 1, inner.y + inner.h - yy), col, 40);
        }
    }
    for i in 0..n - 1 {
        let (x0, y0) = pt(i);
        let (x1, y1) = pt(i + 1);
        c.line(x0, y0, x1, y1, 2, col);
    }
    c.text(&gui::ellipsize(caption, 12, true, r.w - 20), r.x + 10, r.y + 7, 12, true, theme::SUBINK);
}

/// Label/value pairs in two columns. Returns the height used.
fn facts_grid(c: &mut Canvas, r: Rect, facts: &[(&str, String)]) -> i32 {
    let colw = r.w / 2;
    let rh = 44;
    for (i, (k, v)) in facts.iter().enumerate() {
        let x = r.x + (i as i32 % 2) * colw;
        let y = r.y + (i as i32 / 2) * rh;
        if y + rh > r.y + r.h + rh {
            break;
        }
        c.text(k, x, y, 12, false, theme::DIM);
        let v = if v.is_empty() { "-" } else { v.as_str() };
        c.text(&gui::ellipsize(v, 15, true, colw - 16), x, y + 16, 15, true, theme::INK);
    }
    ((facts.len() as i32 + 1) / 2) * rh
}
