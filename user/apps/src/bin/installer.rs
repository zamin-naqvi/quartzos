//! Install QuartzOS: pick a disk, pick the space (free space next to
//! another system, or the whole disk), review, install, restart.
//!
//! The kernel does the work and the safety checks (`DISK_REPORT`,
//! `INSTALL`, `INSTALL_STATUS`); this app is the guide around it.

#![no_std]
#![no_main]

extern crate alloc;

use libquartz::abi::win;
use libquartz::gui::{self, rgb, theme, Canvas, Event, Icon, Rect, Rgb, Tween, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const W: i32 = 860;
const H: i32 = 580;
const RAIL: i32 = 220;
const BG: Rgb = rgb(247, 247, 249);
const SEP: Rgb = rgb(232, 234, 238);
const RED: Rgb = rgb(226, 64, 56);
const GB: f64 = 1024.0 * 1024.0 * 1024.0;

struct Part {
    first: u64,
    last: u64,
    ty: String,
    name: String,
}

struct Disk {
    id: u32,
    kind: String,
    name: String,
    sectors: u64,
    state: String,
    parts: Vec<Part>,
    free: Vec<(u64, u64)>,
}

impl Disk {
    fn bytes(&self) -> u64 {
        self.sectors * 512
    }
    fn usable(&self) -> bool {
        matches!(self.state.as_str(), "gpt" | "nogpt")
    }
    fn has_windows(&self) -> bool {
        self.parts.iter().any(|p| p.ty.starts_with("Windows"))
    }
    fn has_quartz(&self) -> bool {
        self.parts.iter().any(|p| p.ty.starts_with("QuartzOS"))
    }
    fn why_not(&self) -> &'static str {
        match self.state.as_str() {
            "boot" => "QuartzOS is running from this disk",
            "small" => "Too small (QuartzOS needs 1 GB)",
            "badblock" => "Uses 4 KB sectors (not supported yet)",
            s if s.starts_with("error") => "Its partition table could not be read",
            _ => "",
        }
    }
}

struct Report {
    live: bool,
    vars: bool,
    min: u64,
    disks: Vec<Disk>,
}

fn parse(text: &str) -> Report {
    let mut r = Report { live: false, vars: false, min: 2 * 1024 * 1024, disks: Vec::new() };
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let f: Vec<&str> = v.split('|').collect();
        let n = |i: usize| f.get(i).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
        match k {
            "live" => r.live = v == "1",
            "firmware_vars" => r.vars = v == "1",
            "min" => r.min = v.parse().unwrap_or(r.min),
            "disk" if f.len() >= 6 => r.disks.push(Disk {
                id: n(0) as u32,
                kind: String::from(f[1]),
                name: String::from(f[2]),
                sectors: n(3),
                state: String::from(f[5]),
                parts: Vec::new(),
                free: Vec::new(),
            }),
            "part" if f.len() >= 6 => {
                if let Some(d) = r.disks.iter_mut().find(|d| d.id == n(0) as u32) {
                    d.parts.push(Part { first: n(2), last: n(3), ty: String::from(f[4]), name: String::from(f[5]) });
                }
            }
            "free" if f.len() >= 3 => {
                if let Some(d) = r.disks.iter_mut().find(|d| d.id == n(0) as u32) {
                    d.free.push((n(1), n(2)));
                }
            }
            _ => {}
        }
    }
    r
}

fn size_str(bytes: u64) -> String {
    let g = bytes as f64 / GB;
    if g >= 100.0 {
        format!("{} GB", g as u64)
    } else if g >= 1.0 {
        let t = (g * 10.0) as u64;
        format!("{}.{} GB", t / 10, t % 10)
    } else {
        format!("{} MB", bytes / (1024 * 1024))
    }
}

fn type_colour(ty: &str, accent: Rgb) -> Rgb {
    match ty {
        "Windows or data" => rgb(0, 120, 212),
        "EFI system" => rgb(140, 146, 158),
        "Microsoft reserved" => rgb(184, 190, 200),
        "Windows recovery" => rgb(86, 98, 118),
        "Linux" => rgb(232, 128, 44),
        "QuartzOS home" | "QuartzOS boot" => gui::blend(accent, 0, 200),
        _ => rgb(150, 112, 214),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Welcome,
    Disk,
    Space,
    Review,
    Progress,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Free(usize),
    Erase,
}

struct App {
    win: Window,
    st: St,
}

struct St {
    ui: Ui,
    step: Step,
    rep: Report,
    disk: Option<usize>,
    mode: Option<Mode>,
    /// Chosen size as 0..=100 between the minimum and the space available.
    size: u32,
    erase_ok: bool,
    make_default: bool,
    files: bool,
    sw: [Tween; 3],
    page_in: Tween,
    pct: Tween,
    st_step: String,
    st_msg: String,
    failed: bool,
    polled: u64,
}

fn main(_args: Args) -> i32 {
    let win = match Window::open("Install QuartzOS", W as u32, H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("installer: no window service: {}\n", e.name()));
            return 1;
        }
    };
    let rep = parse(&process::disk_report());
    let mut app = App {
        win,
        st: St {
        ui: Ui::default(),
        step: Step::Welcome,
        rep,
        disk: None,
        mode: None,
        size: 100,
        erase_ok: false,
        make_default: true,
        files: true,
        sw: [Tween::new(1000), Tween::new(1000), Tween::new(0)],
        page_in: Tween::new(1000),
        pct: Tween::new(0),
        st_step: String::new(),
        st_msg: String::new(),
        failed: false,
        polled: 0,
        },
    };
    app.run()
}

impl App {
    fn run(&mut self) -> i32 {
        loop {
            let busy = self.st.step == Step::Progress || self.st.page_in.moving() || self.st.pct.moving() || self.st.sw.iter().any(|t| t.moving());
            let ev = match self.win.wait(Some(if busy { 16 } else { 1000 })) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    if self.st.step != Step::Progress {
                        self.win.close();
                        return 0;
                    }
                }
                Event::Tick | Event::Settings(_) | Event::Resized { .. } | Event::Arrow(_) | Event::Wheel(_) | Event::Key(_) => {}
                e => self.st.ui.event(&e),
            }
            for t in [&mut self.st.page_in, &mut self.st.pct].into_iter().chain(self.st.sw.iter_mut()) {
                t.step();
            }
            if self.st.step == Step::Progress {
                self.st.poll();
            }
            self.frame();
        }
    }

}

impl St {
    fn go(&mut self, s: Step) {
        self.step = s;
        self.page_in.jump(0);
        self.page_in.to(1000);
    }

    fn poll(&mut self) {
        let now = process::clock_ms();
        if now.saturating_sub(self.polled) < 150 {
            return;
        }
        self.polled = now;
        let text = process::install_status();
        let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("").to_string();
        self.st_step = get("step=");
        self.st_msg = get("msg=");
        self.pct.to(get("pct=").parse::<i32>().unwrap_or(0) * 10);
        match get("state=").as_str() {
            "done" => {
                self.pct.to(1000);
                self.go(Step::Done);
            }
            "failed" => {
                self.failed = true;
                self.go(Step::Done);
            }
            _ => {}
        }
    }

    fn cur_disk(&self) -> Option<&Disk> {
        self.disk.and_then(|i| self.rep.disks.get(i))
    }

    /// The space to install into: (first sector, sectors), or None for
    /// erase (the kernel lays it out).
    fn plan(&self) -> Option<(u64, u64)> {
        let d = self.cur_disk()?;
        match self.mode? {
            Mode::Free(k) => {
                let (a, n) = *d.free.get(k)?;
                let min = self.rep.min.min(n);
                Some((a, min + (n - min) * self.size as u64 / 100))
            }
            Mode::Erase => {
                let n = d.sectors.saturating_sub(4096);
                let min = self.rep.min.min(n);
                Some((2048, min + (n - min) * self.size as u64 / 100))
            }
        }
    }

    fn start(&mut self) {
        let Some(d) = self.cur_disk() else { return };
        let id = d.id;
        let Some((first, sectors)) = self.plan() else { return };
        let mut flags = 0;
        if self.mode == Some(Mode::Erase) {
            flags |= 1;
        }
        if self.make_default {
            flags |= 2;
        }
        if self.files {
            flags |= 4;
        }
        self.failed = false;
        self.st_msg.clear();
        self.pct.jump(0);
        match process::install(id, first, sectors, flags) {
            Ok(()) => self.go(Step::Progress),
            Err(_) => {
                self.failed = true;
                self.st_msg = String::from("The installer could not start (another install may be running).");
                self.go(Step::Done);
            }
        }
    }

    // ------------------------------------------------------------ drawing

}

impl App {
    fn frame(&mut self) {
        let accent = self.win.accent();
        let mut next: Option<Step> = None;
        let mut start = false;
        let mut restart = false;
        let mut quit = false;
        {
            let mut c = self.win.canvas();
            c.clear(BG);
            self.st.rail(&mut c, accent);
            let ox = (1000 - self.st.page_in.cur) * 30 / 1000;
            let area = Rect::new(RAIL + 40 + ox, 34, W - RAIL - 80, H - 34 - 84);
            match self.st.step {
                Step::Welcome => self.st.page_welcome(&mut c, area, accent),
                Step::Disk => self.st.page_disk(&mut c, area, accent),
                Step::Space => self.st.page_space(&mut c, area, accent),
                Step::Review => self.st.page_review(&mut c, area, accent),
                Step::Progress => self.st.page_progress(&mut c, area, accent),
                Step::Done => self.st.page_done(&mut c, area, accent),
            }
            // footer: Back / Continue
            c.fill(Rect::new(RAIL, H - 72, W - RAIL, 1), SEP);
            let back = Rect::new(RAIL + 40, H - 54, 100, 36);
            let cont = Rect::new(W - 40 - 160, H - 54, 160, 36);
            let (prev, label, ok, danger) = match self.st.step {
                Step::Welcome => (None, "Get started", true, false),
                Step::Disk => (Some(Step::Welcome), "Continue", self.st.cur_disk().is_some_and(|d| d.usable()), false),
                Step::Space => (Some(Step::Disk), "Continue", self.st.mode.is_some() && (self.st.mode != Some(Mode::Erase) || self.st.erase_ok), false),
                Step::Review => (Some(Step::Space), if self.st.mode == Some(Mode::Erase) { "Erase and install" } else { "Install" }, true, self.st.mode == Some(Mode::Erase)),
                Step::Progress => (None, "Installing...", false, false),
                Step::Done => (if self.st.failed { Some(Step::Review) } else { None }, if self.st.failed { "Close" } else { "Restart now" }, true, false),
            };
            if let Some(p) = prev {
                if self.st.ui.button(&mut c, back, "Back", false, accent) {
                    next = Some(p);
                }
            }
            let col = if danger { RED } else { accent };
            if ok {
                if self.st.ui.button(&mut c, cont, label, true, col) {
                    match self.st.step {
                        Step::Welcome => next = Some(Step::Disk),
                        Step::Disk => next = Some(Step::Space),
                        Step::Space => next = Some(Step::Review),
                        Step::Review => start = true,
                        Step::Done if self.st.failed => quit = true,
                        Step::Done => restart = true,
                        _ => {}
                    }
                }
            } else {
                c.round(cont, 10, rgb(214, 216, 222));
                c.text_centered(label, cont, 14, true, theme::WHITE);
            }
        }
        let hand = self.st.ui.hover_hand;
        self.st.ui.end_frame();
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.present();
        if let Some(s) = next {
            if s == Step::Disk {
                self.st.rep = parse(&process::disk_report());
            }
            self.st.go(s);
        }
        if start {
            self.st.start();
        }
        if restart {
            let _ = process::restart();
        }
        if quit {
            self.win.close();
            process::exit(0);
        }
    }

}

impl St {
    fn rail(&mut self, c: &mut Canvas, accent: Rgb) {
        c.fill(Rect::new(0, 0, RAIL, H), theme::SIDEBAR);
        c.fill(Rect::new(RAIL, 0, 1, H), theme::BORDER);
        // the crystal, drawn with lines
        let (cx, cy) = (40, 46);
        let pts = [(cx, cy - 18), (cx + 13, cy - 8), (cx + 13, cy + 10), (cx, cy + 20), (cx - 13, cy + 10), (cx - 13, cy - 8)];
        for k in 0..6 {
            let (a, b) = (pts[k], pts[(k + 1) % 6]);
            c.line(a.0, a.1, b.0, b.1, 2, accent);
        }
        c.line(cx - 13, cy - 8, cx, cy - 1, 2, accent);
        c.line(cx + 13, cy - 8, cx, cy - 1, 2, accent);
        c.line(cx, cy - 1, cx, cy + 20, 2, accent);
        c.text("QuartzOS", 64, 30, 18, true, theme::INK);
        c.text("Installer", 64, 52, 13, false, theme::DIM);
        let steps = [("Welcome", Step::Welcome), ("Choose a disk", Step::Disk), ("Choose space", Step::Space), ("Review", Step::Review), ("Install", Step::Progress)];
        let order = |s: Step| match s {
            Step::Welcome => 0,
            Step::Disk => 1,
            Step::Space => 2,
            Step::Review => 3,
            _ => 4,
        };
        let cur = order(self.step);
        for (i, (name, s)) in steps.iter().enumerate() {
            let y = 108 + i as i32 * 44;
            let k = order(*s);
            let done = k < cur || self.step == Step::Done && !self.failed;
            let on = k == cur;
            if on {
                c.round(Rect::new(12, y - 6, RAIL - 24, 36), 9, gui::blend(theme::SIDEBAR, accent, 60));
            }
            let dot = Rect::new(24, y, 24, 24);
            if done {
                c.circle(36, y + 12, 12, accent);
                c.icon(Icon::Check, 28, y + 4, 16, theme::WHITE);
            } else {
                c.circle(36, y + 12, 12, if on { accent } else { rgb(214, 216, 222) });
                c.text_centered(&format!("{}", i + 1), dot, 12, true, theme::WHITE);
            }
            c.text(name, 60, y + 4, 14, on, if on || done { theme::INK } else { theme::DIM });
        }
        if self.rep.live {
            c.text("Running from the USB stick", 20, H - 40, 12, false, theme::DIM);
        }
    }

    fn title(c: &mut Canvas, a: Rect, t: &str, sub: &str) -> i32 {
        c.text(t, a.x, a.y, 28, true, theme::INK);
        let mut y = a.y + 44;
        for line in sub.split('\n') {
            c.text(line, a.x, y, 14, false, theme::SUBINK);
            y += 22;
        }
        y + 16
    }

    fn page_welcome(&mut self, c: &mut Canvas, a: Rect, accent: Rgb) {
        let y = Self::title(c, a, "Install QuartzOS", "QuartzOS will be copied to a disk inside this computer, so it\nstarts without the USB stick and keeps your files there.");
        let items = [
            (Icon::Drives, "Choose where it goes", "Free space next to Windows, or a whole disk."),
            (Icon::Sparkle, "Nothing else is touched", "Existing partitions stay exactly as they are unless you erase the disk."),
            (Icon::FolderOpen, "Bring your files", "What is in home/ on this stick can come along."),
            (Icon::Timer, "About a minute", "Then restart and remove the stick."),
        ];
        for (k, (ic, t, s)) in items.iter().enumerate() {
            let yy = y + k as i32 * 62;
            c.round(Rect::new(a.x, yy, 42, 42), 12, gui::blend(BG, accent, 40));
            c.icon(*ic, a.x + 10, yy + 10, 22, accent);
            c.text(t, a.x + 58, yy + 3, 15, true, theme::INK);
            c.text(s, a.x + 58, yy + 24, 13, false, theme::DIM);
        }
        if !self.rep.live {
            c.text("You are running an installed QuartzOS; installing again makes another copy.", a.x, a.y + a.h - 18, 12, false, theme::DIM);
        }
    }

    /// The disk as a bar of its partitions; `plan` overlays the new
    /// QuartzOS space (with `erase`, everything else goes away).
    fn bar(c: &mut Canvas, r: Rect, d: &Disk, plan: Option<(u64, u64)>, erase: bool, accent: Rgb) {
        c.round(r, 8, rgb(236, 238, 242));
        let x_of = |lba: u64| r.x + ((lba as u128 * r.w as u128) / d.sectors.max(1) as u128) as i32;
        let saved = c.clip;
        c.clip = r;
        // free space stripes
        for k in (0..r.w + r.h).step_by(10) {
            c.line(r.x + k - r.h, r.y + r.h, r.x + k, r.y, 1, rgb(222, 225, 231));
        }
        if !erase {
            for p in &d.parts {
                let (x0, x1) = (x_of(p.first), x_of(p.last + 1).max(x_of(p.first) + 3));
                c.fill(Rect::new(x0, r.y, x1 - x0, r.h), type_colour(&p.ty, accent));
                c.fill(Rect::new(x1 - 1, r.y, 1, r.h), theme::WHITE);
            }
        }
        if let Some((a, n)) = plan {
            let (x0, x1) = (x_of(a), x_of(a + n).max(x_of(a) + 4));
            c.fill(Rect::new(x0, r.y, x1 - x0, r.h), accent);
            if x1 - x0 > 80 {
                c.text_centered("QuartzOS", Rect::new(x0, r.y, x1 - x0, r.h), 13, true, theme::WHITE);
            }
        }
        c.clip = saved;
        c.round_corners(r, 8, theme::CARD);
    }

    fn page_disk(&mut self, c: &mut Canvas, a: Rect, accent: Rgb) {
        let y = Self::title(c, a, "Choose a disk", "Pick the disk QuartzOS goes on. You choose the exact space next.");
        if self.rep.disks.is_empty() {
            c.icon(Icon::Warning, a.x, y, 24, RED);
            c.text("No disks found. QuartzOS can install on SATA, NVMe and USB disks.", a.x + 34, y + 3, 14, false, theme::INK);
            return;
        }
        let mut pick = None;
        for (i, d) in self.rep.disks.iter().enumerate() {
            let r = Rect::new(a.x, y + i as i32 * 98, a.w, 86);
            let sel = self.disk == Some(i);
            let ok = d.usable();
            c.round(r, 14, theme::CARD);
            c.stroke(r, 14, if sel { accent } else { theme::BORDER });
            if sel {
                c.stroke(r.inset(1), 13, accent);
            }
            c.icon(Icon::Drives, r.x + 16, r.y + 16, 24, if ok { accent } else { theme::DIM });
            let title = gui::ellipsize(&format!("{}  -  {}", d.name, size_str(d.bytes())), 15, true, r.w - 200);
            c.text(&title, r.x + 52, r.y + 14, 15, true, if ok { theme::INK } else { theme::DIM });
            let kind = if d.has_quartz() { format!("{} disk, has QuartzOS", d.kind) } else if d.has_windows() { format!("{} disk with Windows", d.kind) } else { format!("{} disk", d.kind) };
            let sub = if ok { kind } else { String::from(d.why_not()) };
            let w = gui::text_width(&sub, 12, false);
            c.text(&sub, r.x + r.w - 16 - w, r.y + 17, 12, false, theme::DIM);
            Self::bar(c, Rect::new(r.x + 52, r.y + 46, r.w - 68, 22), d, None, false, accent);
            if ok && self.ui.clicked(r) {
                pick = Some(i);
            }
        }
        if let Some(i) = pick {
            if self.disk != Some(i) {
                self.disk = Some(i);
                self.mode = None;
                self.erase_ok = false;
                self.size = 100;
            }
        }
    }

    fn page_space(&mut self, c: &mut Canvas, a: Rect, accent: Rgb) {
        let Some(di) = self.disk else { return };
        let min = self.rep.min;
        let (name, frees, nogpt, total) = {
            let d = &self.rep.disks[di];
            (d.name.clone(), d.free.clone(), d.state == "nogpt", d.bytes())
        };
        let y = Self::title(c, a, "Choose space", &format!("Where on {name} ({}) should QuartzOS go?", size_str(total)));
        let plan = self.plan();
        Self::bar(c, Rect::new(a.x, y, a.w, 30), &self.rep.disks[di], plan, self.mode == Some(Mode::Erase), accent);
        // legend
        let mut lx = a.x;
        let ly = y + 40;
        let mut shown: Vec<String> = Vec::new();
        for p in &self.rep.disks[di].parts {
            if self.mode == Some(Mode::Erase) || shown.contains(&p.ty) {
                continue;
            }
            shown.push(p.ty.clone());
            let sz: u64 = self.rep.disks[di].parts.iter().filter(|q| q.ty == p.ty).map(|q| (q.last - q.first + 1) * 512).sum();
            let label = format!("{} {}", p.ty, size_str(sz));
            c.circle(lx + 5, ly + 8, 5, type_colour(&p.ty, accent));
            lx = c.text(&label, lx + 16, ly, 12, false, theme::SUBINK) + 16;
            let _ = &p.name;
        }
        if plan.is_some() {
            c.circle(lx + 5, ly + 8, 5, accent);
            c.text(&format!("QuartzOS {}", size_str(plan.unwrap().1 * 512)), lx + 16, ly, 12, true, theme::INK);
        }
        let mut yy = ly + 34;
        let mut choose = None;
        // free spaces big enough
        let mut any_free = false;
        for (k, &(fa, n)) in frees.iter().enumerate() {
            if n < min {
                continue;
            }
            any_free = true;
            let r = Rect::new(a.x, yy, a.w, 58);
            let sel = self.mode == Some(Mode::Free(k));
            c.round(r, 12, theme::CARD);
            c.stroke(r, 12, if sel { accent } else { theme::BORDER });
            c.circle(r.x + 24, r.y + 29, 9, if sel { accent } else { theme::BORDER });
            c.circle(r.x + 24, r.y + 29, if sel { 4 } else { 7 }, theme::WHITE);
            let at = if fa < 4096 { "at the start" } else if fa + n + 4096 >= self.rep.disks[di].sectors { "at the end" } else { "in the middle" };
            c.text(&format!("Use free space ({})", size_str(n * 512)), r.x + 44, r.y + 10, 14, true, theme::INK);
            c.text(&format!("Unallocated space {at} of the disk. Everything else stays."), r.x + 44, r.y + 31, 12, false, theme::DIM);
            if self.ui.clicked(r) {
                choose = Some(Mode::Free(k));
            }
            yy += 68;
        }
        if !any_free && !nogpt {
            c.round(Rect::new(a.x, yy, a.w, 58), 12, rgb(255, 248, 230));
            c.icon(Icon::Info, a.x + 14, yy + 17, 22, rgb(200, 140, 20));
            c.text("No free space on this disk.", a.x + 46, yy + 10, 14, true, theme::INK);
            c.text("In Windows, shrink a volume in Disk Management, then run the installer again.", a.x + 46, yy + 31, 12, false, theme::SUBINK);
            yy += 68;
        }
        // erase
        let r = Rect::new(a.x, yy, a.w, 58);
        let sel = self.mode == Some(Mode::Erase);
        c.round(r, 12, theme::CARD);
        c.stroke(r, 12, if sel { RED } else { theme::BORDER });
        c.circle(r.x + 24, r.y + 29, 9, if sel { RED } else { theme::BORDER });
        c.circle(r.x + 24, r.y + 29, if sel { 4 } else { 7 }, theme::WHITE);
        c.text("Erase the whole disk", r.x + 44, r.y + 10, 14, true, if sel { RED } else { theme::INK });
        c.text("Deletes every partition on it, including other systems and files.", r.x + 44, r.y + 31, 12, false, theme::DIM);
        if self.ui.clicked(r) {
            choose = Some(Mode::Erase);
        }
        yy += 68;
        if let Some(m) = choose {
            if self.mode != Some(m) {
                self.mode = Some(m);
                self.size = 100;
                self.erase_ok = false;
            }
        }
        // size and the erase confirmation
        if self.mode.is_some() {
            let r = Rect::new(a.x, yy, a.w, 44);
            c.text("Size for QuartzOS", r.x, r.y + 12, 13, true, theme::INK);
            let mut v = self.size;
            if self.ui.slider(c, 1, Rect::new(r.x + 150, r.y + 12, r.w - 260, 20), &mut v, if sel { RED } else { accent }) {
                self.size = v;
            }
            if let Some((_, n)) = self.plan() {
                let s = size_str(n * 512);
                let w = gui::text_width(&s, 14, true);
                c.text(&s, r.x + r.w - w, r.y + 12, 14, true, theme::INK);
            }
            yy += 44;
        }
        if sel {
            let r = Rect::new(a.x, yy, a.w, 30);
            let bx = Rect::new(r.x, r.y + 4, 20, 20);
            c.round(bx, 5, if self.erase_ok { RED } else { theme::CARD });
            c.stroke(bx, 5, if self.erase_ok { RED } else { theme::BORDER });
            if self.erase_ok {
                c.icon(Icon::Check, bx.x + 2, bx.y + 2, 16, theme::WHITE);
            }
            c.text(&format!("I understand that everything on {name} will be deleted"), r.x + 30, r.y + 6, 13, false, theme::INK);
            if self.ui.clicked(r) {
                self.erase_ok = !self.erase_ok;
            }
        }
    }

    fn page_review(&mut self, c: &mut Canvas, a: Rect, accent: Rgb) {
        let Some(di) = self.disk else { return };
        let Some((_, n)) = self.plan() else { return };
        let erase = self.mode == Some(Mode::Erase);
        let (name, windows) = (self.rep.disks[di].name.clone(), self.rep.disks[di].has_windows());
        let y = Self::title(c, a, "Ready to install", &format!("QuartzOS goes on {name}."));
        Self::bar(c, Rect::new(a.x, y, a.w, 26), &self.rep.disks[di], self.plan(), erase, accent);
        let home = n.saturating_sub(256 * 2048) * 512;
        let rows = [
            ("Boot partition", String::from("256 MB, FAT32 (the QuartzOS loader)")),
            ("Home partition", format!("{}, for your files", size_str(home))),
            ("Other partitions", String::from(if erase { "All deleted" } else { "Kept as they are" })),
        ];
        let mut yy = y + 44;
        for (k, v) in rows {
            c.text(k, a.x, yy, 13, false, theme::DIM);
            c.text(&v, a.x + 150, yy, 13, true, if erase && k == "Other partitions" { RED } else { theme::INK });
            yy += 26;
        }
        yy += 10;
        let toggles = [
            ("Start QuartzOS when the computer turns on", "Off: choose it from the boot menu (F12) instead", 0usize),
            ("Bring my files from this session", "Copies home/ from the stick to the new home partition", 1),
        ];
        for (t, s, k) in toggles {
            let r = Rect::new(a.x, yy, a.w, 52);
            c.round(r, 12, theme::CARD);
            c.stroke(r, 12, theme::BORDER);
            c.text(t, r.x + 16, r.y + 8, 14, false, theme::INK);
            c.text(s, r.x + 16, r.y + 29, 12, false, theme::DIM);
            let on = if k == 0 { &mut self.make_default } else { &mut self.files };
            let tw = &mut self.sw[k];
            if self.ui.toggle(c, r.x + r.w - 62, r.y + 12, on, tw, true) {}
            yy += 60;
        }
        let mut notes: Vec<(Rgb, String)> = Vec::new();
        if erase {
            notes.push((RED, format!("Everything on {name} will be erased.")));
        } else if windows {
            notes.push((rgb(200, 140, 20), String::from("Windows stays as it is. If it uses BitLocker, keep the recovery key at hand.")));
        }
        if !self.rep.vars {
            notes.push((theme::SUBINK, String::from("The boot menu can't be changed from here; pick the disk with F12 after restarting.")));
        }
        for (col, t) in notes {
            c.icon(Icon::Warning, a.x, yy + 2, 18, col);
            c.text(&gui::ellipsize(&t, 13, false, a.w - 30), a.x + 28, yy + 3, 13, false, col);
            yy += 26;
        }
    }

    fn page_progress(&mut self, c: &mut Canvas, a: Rect, accent: Rgb) {
        let y = Self::title(c, a, "Installing QuartzOS", "Keep the computer on and the USB stick in.");
        let r = Rect::new(a.x, y + 20, a.w, 12);
        c.round(r, 6, theme::TRACK);
        let w = (r.w * self.pct.cur / 1000).max(12);
        c.round(Rect::new(r.x, r.y, w, r.h), 6, accent);
        // a soft light moving along the filled part
        let t = (process::clock_ms() % 1400) as i32;
        let gx = r.x + (w * t / 1400);
        c.round_a(Rect::new((gx - 30).max(r.x), r.y, 60.min(w), r.h), 6, theme::WHITE, 70);
        c.text(&self.st_step, a.x, y + 46, 14, true, theme::INK);
        let p = format!("{}%", self.pct.cur / 10);
        let pw = gui::text_width(&p, 14, false);
        c.text(&p, a.x + a.w - pw, y + 46, 14, false, theme::SUBINK);
    }

    fn page_done(&mut self, c: &mut Canvas, a: Rect, accent: Rgb) {
        if self.failed {
            c.icon(Icon::XCircle, a.x, a.y, 48, RED);
            let y = Self::title(c, Rect::new(a.x, a.y + 64, a.w, a.h), "The install did not finish", "");
            let msg = if self.st_msg.is_empty() { String::from("Unknown error.") } else { self.st_msg.clone() };
            c.text(&gui::ellipsize(&msg, 14, false, a.w), a.x, y - 20, 14, false, theme::INK);
            c.text("The disk's partition table is written last, so it is unchanged unless that step was reached.", a.x, y + 8, 12, false, theme::DIM);
            return;
        }
        c.circle(a.x + 24, a.y + 24, 24, accent);
        c.icon(Icon::Check, a.x + 10, a.y + 10, 28, theme::WHITE);
        let y = Self::title(c, Rect::new(a.x, a.y + 64, a.w, a.h), "QuartzOS is installed", "Restart, and remove the USB stick when the screen goes dark.");
        c.text(&gui::ellipsize(&self.st_msg, 13, false, a.w), a.x, y - 8, 13, false, theme::SUBINK);
    }
}
