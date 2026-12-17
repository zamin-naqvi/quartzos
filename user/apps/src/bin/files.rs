//! Files: the QuartzOS file manager (a user-space GUI app).
//!
//! Browses the read-only boot image and the writable `home/` folder. In
//! `home/` you can create folders and text files, rename files, and delete.
//! Double-click opens: folders navigate, text files open a preview (with
//! "Open in Notes"), programs in `bin/` launch.
//!
//! Shared-element transitions: the tile you open grows into the preview, and
//! the folder you enter flies into the header. They follow the desktop
//! setting and can be switched off with the sparkle button in the toolbar.

#![no_std]
#![no_main]

use libquartz::abi::win;
use libquartz::fs::{self, DirEntry};
use libquartz::gui::{self, theme, ContextMenu, Canvas, Event, Icon, Rect, Tween, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const INIT_W: i32 = 780;
const INIT_H: i32 = 500;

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
const SIDE: i32 = 190;
const TOOL: i32 = 52;
const TILE_W: i32 = 112;
const TILE_H: i32 = 104;

const PLACES: [(&str, &str, Icon); 7] = [
    ("Home", "home", Icon::House),
    ("Documents", "home/Documents", Icon::FileText),
    ("Downloads", "home/Downloads", Icon::Download),
    ("Pictures", "home/Pictures", Icon::Image),
    ("Desktop", "home/Desktop", Icon::Desktop),
    ("Programs", "bin", Icon::App),
    ("Boot image", "", Icon::Drives),
];

enum Mode {
    Browse,
    Preview { path: String, text: String, from: Rect },
    Rename { path: String, name: String },
}

struct App {
    win: Window,
    ui: Ui,
    menu: ContextMenu,
    dir: String,
    back: Vec<String>,
    entries: Vec<DirEntry>,
    sel: Option<usize>,
    mode: Mode,
    scroll: i32,
    status: String,
    status_at: u64,
    confirm_delete: u64,
    /// Shared-element animation progress (0..1000) and its endpoints.
    morph: Tween,
    morph_from: Rect,
    morph_to: Rect,
    morph_icon: Icon,
    fade: Tween,
    field_focus: bool,
    key: Option<u8>,
}

fn main(args: Args) -> i32 {
    let win = match Window::open("Files", INIT_W as u32, INIT_H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("files: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(560, 360);
    let start = args.get(1).unwrap_or("home").to_string();
    let mut app = App {
        win,
        ui: Ui::default(),
        menu: ContextMenu::default(),
        dir: String::new(),
        back: Vec::new(),
        entries: Vec::new(),
        sel: None,
        mode: Mode::Browse,
        scroll: 0,
        status: String::new(),
        status_at: 0,
        confirm_delete: 0,
        morph: Tween::new(1000),
        morph_from: Rect::default(),
        morph_to: Rect::default(),
        morph_icon: Icon::Folder,
        fade: Tween::new(1000),
        field_focus: false,
        key: None,
    };
    app.navigate(&start, false, None);
    app.run()
}

fn icon_for(e: &DirEntry) -> Icon {
    if e.is_dir {
        Icon::Folder
    } else if e.path.starts_with("bin/") {
        Icon::App
    } else if e.name.ends_with(".txt") || e.name.ends_with(".md") {
        Icon::FileText
    } else {
        Icon::File
    }
}

fn human(n: usize) -> String {
    if n >= 1 << 20 {
        format!("{}.{} MB", n >> 20, ((n * 10) >> 20) % 10)
    } else if n >= 1024 {
        format!("{} KB", n / 1024)
    } else {
        format!("{n} B")
    }
}

impl App {
    fn anim(&self) -> bool {
        self.win.transitions()
    }

    fn set_status(&mut self, s: String) {
        self.status = s;
        self.status_at = process::clock_ms();
    }

    fn reload(&mut self) {
        // Names starting with "." are configuration (e.g. home/.config): hidden.
        self.entries = fs::read_dir(&self.dir).into_iter().filter(|e| !e.name.starts_with('.')).collect();
        if self.sel.is_some_and(|s| s >= self.entries.len()) {
            self.sel = None;
        }
    }

    fn navigate(&mut self, dir: &str, push: bool, from: Option<Rect>) {
        if push {
            let cur = self.dir.clone();
            self.back.push(cur);
        }
        self.dir = String::from(dir.trim_matches('/'));
        self.sel = None;
        self.scroll = 0;
        self.mode = Mode::Browse;
        self.reload();
        let title = if self.dir.is_empty() { String::from("Boot image") } else { self.dir.rsplit('/').next().unwrap_or("").to_string() };
        self.win.set_title(&format!("Files - {title}"));
        if let (Some(f), true) = (from, self.anim()) {
            // the opened folder's icon flies into the header
            self.morph_from = f;
            self.morph_to = Rect::new(SIDE + 20, 14, 24, 24);
            self.morph_icon = Icon::Folder;
            self.morph.jump(0);
            self.morph.to(1000);
            self.fade.jump(0);
            self.fade.to(1000);
        } else {
            self.morph.jump(1000);
            self.fade.jump(1000);
        }
    }

    fn content_rect() -> Rect {
        Rect::new(SIDE + 1, TOOL + 1, win_w() - SIDE - 1, win_h() - TOOL - 29)
    }

    fn tile_rect(&self, i: usize) -> Rect {
        tile_rect_at(i, self.scroll)
    }
}

fn tile_rect_at(i: usize, scroll: i32) -> Rect {
    {
        let c = App::content_rect();
        let cols = ((c.w - 24) / TILE_W).max(1);
        let col = i as i32 % cols;
        let row = i as i32 / cols;
        Rect::new(c.x + 16 + col * TILE_W, c.y + 14 + row * TILE_H - scroll, TILE_W - 8, TILE_H - 8)
    }
}

impl App {

    fn open(&mut self, i: usize) {
        let Some(e) = self.entries.get(i).cloned() else { return };
        let r = self.tile_rect(i);
        if e.is_dir {
            self.navigate(&e.path, true, Some(r));
        } else if e.path.starts_with("bin/") {
            match process::spawn(&e.path, &[], None) {
                Ok(pid) => self.set_status(format!("started {} (pid {pid})", e.name)),
                Err(err) => self.set_status(format!("could not start {}: {}", e.name, err.name())),
            }
        } else {
            let data = fs::read(&e.path).unwrap_or_default();
            let text = if data.contains(&0) {
                format!("{} - binary file, {}", e.name, human(data.len()))
            } else {
                String::from_utf8_lossy(&data).into_owned()
            };
            self.mode = Mode::Preview { path: e.path.clone(), text, from: r };
            if self.anim() {
                self.morph.jump(0);
                self.morph.to(1000);
            } else {
                self.morph.jump(1000);
            }
        }
    }

    fn unique(&self, base: &str, ext: &str) -> String {
        let mut n = 0;
        loop {
            let name = if n == 0 { format!("{base}{ext}") } else { format!("{base} {n}{ext}") };
            let p = format!("{}/{}", self.dir, name);
            if !self.entries.iter().any(|e| e.path == p) {
                return p;
            }
            n += 1;
        }
    }

    fn run(&mut self) -> i32 {
        let mut needs_frame = true;
        loop {
            let animating = self.morph.moving() || self.fade.moving();
            let blink = self.field_focus;
            let ev = if animating || needs_frame {
                self.win.wait(Some(if animating { 16 } else { 0 }))
            } else {
                self.win.wait(if blink { Some(500) } else { None })
            };
            let ev = match ev {
                Ok(e) => e,
                Err(_) => return 0,
            };
            needs_frame = false;
            self.key = None;
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Key(k) => self.key = Some(k),
                Event::RightClick { x, y } => self.right_click(x, y),
                Event::Key(0x1b) if self.menu.is_open() => self.menu.close(),
                Event::Wheel(d) => self.scroll_by(d * 48),
                Event::Arrow(b'B') => self.scroll_by(48),
                Event::Arrow(b'A') => self.scroll_by(-48),
                Event::Arrow(_) | Event::Tick | Event::Settings(_) => {}
                e => self.ui.event(&e),
            }
            if let Some(k) = self.key {
                self.handle_key(k);
            }
            self.morph.step();
            self.fade.step();
            self.frame();
            needs_frame = self.ui.down;
        }
    }

    fn right_click(&mut self, x: i32, y: i32) {
        if !matches!(self.mode, Mode::Browse) {
            return;
        }
        let writable = fs::writable(&format!("{}/x", self.dir));
        let hit = if Self::content_rect().contains(x, y) {
            (0..self.entries.len()).find(|&i| self.tile_rect(i).contains(x, y))
        } else {
            None
        };
        match hit {
            Some(i) => {
                self.sel = Some(i);
                let e = &self.entries[i];
                let text = !e.is_dir && fs::writable(&e.path);
                let own = fs::writable(&e.path);
                self.menu.show(
                    x,
                    y,
                    &[
                        ("Open", M_OPEN, true),
                        ("Open in Notes", M_NOTES, text),
                        (" ", 0, false),
                        ("Rename", M_RENAME, own && !e.is_dir),
                        ("Duplicate", M_DUP, own && !e.is_dir),
                        ("Delete", M_DELETE, own),
                    ],
                );
            }
            None => self.menu.show(
                x,
                y,
                &[
                    ("New Folder", M_NEWDIR, writable),
                    ("New Text File", M_NEWFILE, writable),
                    (" ", 0, false),
                    ("Refresh", M_REFRESH, true),
                    ("Go Up", M_UP, !self.dir.is_empty()),
                ],
            ),
        }
    }

    fn scroll_by(&mut self, d: i32) {
        let area = Self::content_rect();
        let cols = ((area.w - 24) / TILE_W).max(1) as usize;
        let rows = self.entries.len().div_ceil(cols) as i32;
        let max = (rows * TILE_H + 28 - area.h).max(0);
        self.scroll = (self.scroll + d).clamp(0, max);
    }

    fn handle_key(&mut self, k: u8) {
        if !matches!(self.mode, Mode::Browse) {
            if k == 0x1b || (k == 0x08 && matches!(self.mode, Mode::Preview { .. })) {
                self.mode = Mode::Browse;
            }
            return;
        }
        match k {
            b'\n' => {
                if let Some(s) = self.sel {
                    self.open(s);
                }
            }
            0x08 => {
                if let Some(prev) = self.back.pop() {
                    self.navigate(&prev, false, None);
                }
            }
            _ => {}
        }
    }

    fn frame(&mut self) {
        set_size(&self.win);
        let accent = self.win.accent();
        let now = process::clock_ms();
        let key = self.key;
        let mut actions: Vec<Action> = Vec::new();
        {
            let ui = &mut self.ui;
            self.menu.begin(ui);
            let mut c = self.win.canvas();
            c.clear(theme::BG);

            // ---- sidebar
            c.fill(Rect::new(0, 0, SIDE, win_h()), theme::SIDEBAR);
            c.fill(Rect::new(SIDE, 0, 1, win_h()), theme::BORDER);
            c.text("Places", 18, 16, 12, true, theme::DIM);
            for (i, (name, path, ic)) in PLACES.iter().enumerate() {
                let r = Rect::new(8, 38 + i as i32 * 36, SIDE - 16, 32);
                let sel = self.dir == *path;
                if i == 5 {
                    c.text("System", 18, r.y - 4 + 8, 12, true, theme::DIM);
                }
                let r = if i >= 5 { Rect::new(r.x, r.y + 22, r.w, r.h) } else { r };
                if ui.row(&mut c, r, Some(*ic), name, sel, accent, true) {
                    actions.push(Action::Go(String::from(*path)));
                }
            }

            // ---- toolbar
            let can_back = !self.back.is_empty();
            if ui.icon_button(&mut c, Rect::new(SIDE + 10, 10, 32, 32), Icon::ArrowLeft, can_back) {
                actions.push(Action::Back);
            }
            let up_ok = !self.dir.is_empty();
            if ui.icon_button(&mut c, Rect::new(SIDE + 46, 10, 32, 32), Icon::ArrowUp, up_ok) {
                actions.push(Action::Up);
            }
            let title = if self.dir.is_empty() { "Boot image" } else { self.dir.rsplit('/').next().unwrap_or("") };
            // header icon (target of the folder morph)
            let t = self.morph.cur;
            let show_header_icon = t >= 1000 || !matches!(self.mode, Mode::Browse);
            if show_header_icon {
                c.icon(Icon::Folder, SIDE + 86, 14, 24, accent);
            }
            c.text(&gui::ellipsize(title, 18, true, 220), SIDE + 118, 16, 18, true, theme::INK);
            let writable_here = self.dir == "home" || fs::writable(&format!("{}/x", self.dir));
            let mut tx = win_w() - 12;
            let mut tool = |c: &mut Canvas, ui: &mut Ui, ic: Icon, en: bool| -> bool {
                tx -= 36;
                ui.icon_button(c, Rect::new(tx, 10, 32, 32), ic, en)
            };
            if tool(&mut c, ui, Icon::Sparkle, true) {
                actions.push(Action::ToggleTransitions);
            }
            let sel_entry = self.sel.and_then(|s| self.entries.get(s)).cloned();
            let sel_writable = sel_entry.as_ref().is_some_and(|e| fs::writable(&e.path));
            if tool(&mut c, ui, Icon::Trash, sel_writable) {
                actions.push(Action::Delete);
            }
            if tool(&mut c, ui, Icon::Pencil, sel_writable && sel_entry.as_ref().is_some_and(|e| !e.is_dir)) {
                actions.push(Action::StartRename);
            }
            if tool(&mut c, ui, Icon::FilePlus, writable_here) {
                actions.push(Action::NewFile);
            }
            if tool(&mut c, ui, Icon::FolderPlus, writable_here) {
                actions.push(Action::NewFolder);
            }
            c.fill(Rect::new(SIDE + 1, TOOL, win_w() - SIDE - 1, 1), theme::BORDER);

            // ---- grid
            let area = Self::content_rect();
            c.clip = area;
            let fade = self.fade.cur;
            if self.entries.is_empty() {
                c.text_centered("This folder is empty", area, 14, false, theme::DIM);
            }
            for (i, e) in self.entries.iter().enumerate() {
                let r = tile_rect_at(i, self.scroll);
                if r.y > area.y + area.h || r.y + r.h < area.y {
                    continue;
                }
                // staggered slide-in after navigation
                let off = if fade < 1000 { (1000 - fade) * (12 + (i as i32 % 6) * 4) / 1000 } else { 0 };
                let r = Rect::new(r.x, r.y + off, r.w, r.h);
                let selected = self.sel == Some(i);
                if selected {
                    c.round(r, 10, gui::blend(theme::BG, accent, 160));
                } else if ui.hovered(r) {
                    c.round(r, 10, theme::HOVER);
                }
                if ui.clicked(r) {
                    actions.push(Action::Select(i, ui.double));
                }
                let ic = icon_for(e);
                let col = match ic {
                    Icon::Folder => accent,
                    Icon::App => gui::rgb(44, 46, 52),
                    _ => theme::SUBINK,
                };
                c.icon(ic, r.x + (r.w - 48) / 2, r.y + 10, 48, col);
                let name = gui::ellipsize(&e.name, 13, false, r.w - 6);
                let nw = gui::text_width(&name, 13, false);
                c.text(&name, r.x + (r.w - nw) / 2, r.y + 64, 13, false, if selected { theme::INK } else { theme::INK });
                if !e.is_dir {
                    let s = human(e.size);
                    let sw = gui::text_width(&s, 12, false);
                    c.text(&s, r.x + (r.w - sw) / 2, r.y + 80, 12, false, theme::DIM);
                }
            }
            c.clip = Rect::new(0, 0, win_w(), win_h());

            // folder morph overlay (shared element)
            if t < 1000 && matches!(self.mode, Mode::Browse) {
                let r = Rect::lerp(
                    Rect::new(self.morph_from.x + (self.morph_from.w - 48) / 2, self.morph_from.y + 10, 48, 48),
                    self.morph_to,
                    t,
                );
                c.icon(self.morph_icon, r.x, r.y, r.w.max(16), accent);
            }

            // ---- status bar
            c.fill(Rect::new(SIDE + 1, win_h() - 28, win_w() - SIDE - 1, 1), theme::BORDER);
            let info = if now - self.status_at < 4000 && !self.status.is_empty() {
                self.status.clone()
            } else {
                let loc = if writable_here { "your files (kept until reboot)" } else { "read-only boot image" };
                format!("{} items  -  {loc}", self.entries.len())
            };
            c.text(&info, SIDE + 16, win_h() - 22, 12, false, theme::DIM);
            if now < self.confirm_delete {
                c.text("Click delete again to confirm", win_w() - 220, win_h() - 22, 12, true, theme::RED);
            }

            // ---- preview overlay (tile grows into the panel)
            if let Mode::Preview { path, text, from } = &self.mode {
                let full = Rect::new(SIDE + 24, TOOL + 16, win_w() - SIDE - 48, win_h() - TOOL - 60);
                let r = Rect::lerp(*from, full, self.morph.cur);
                c.fill_a(Rect::new(SIDE + 1, TOOL + 1, win_w() - SIDE - 1, win_h() - TOOL - 1), theme::BG, (self.morph.cur * 180 / 1000) as u32);
                c.shadow(r, 14);
                c.round(r, 14, theme::CARD);
                c.stroke(r, 14, theme::BORDER);
                if self.morph.cur > 600 {
                    let name = path.rsplit('/').next().unwrap_or(path);
                    c.icon(Icon::FileText, r.x + 18, r.y + 16, 24, accent);
                    c.text(name, r.x + 50, r.y + 18, 16, true, theme::INK);
                    if ui.icon_button(&mut c, Rect::new(r.x + r.w - 44, r.y + 12, 32, 32), Icon::X, true) {
                        actions.push(Action::ClosePreview);
                    }
                    if fs::writable(path) && ui.button(&mut c, Rect::new(r.x + r.w - 180, r.y + 13, 128, 30), "Open in Notes", true, accent) {
                        actions.push(Action::OpenInNotes(path.clone()));
                    }
                    c.fill(Rect::new(r.x + 1, r.y + 56, r.w - 2, 1), theme::BORDER);
                    let mut y = r.y + 70;
                    let lh = gui::line_height(14) + 2;
                    c.clip = Rect::new(r.x + 18, r.y + 60, r.w - 36, r.h - 72);
                    for line in text.lines() {
                        if y > r.y + r.h - 16 {
                            break;
                        }
                        c.text(line, r.x + 18, y, 14, false, theme::INK);
                        y += lh;
                    }
                    c.clip = Rect::new(0, 0, win_w(), win_h());
                }
            }

            // ---- rename bar
            if let Mode::Rename { name, .. } = &mut self.mode {
                let bar = Rect::new(SIDE + 24, win_h() - 78, win_w() - SIDE - 48, 44);
                c.shadow(bar, 10);
                c.round(bar, 10, theme::CARD);
                c.text("Rename to", bar.x + 14, bar.y + 14, 13, true, theme::SUBINK);
                let mut focus = true;
                let enter = ui.text_field(&mut c, Rect::new(bar.x + 90, bar.y + 7, bar.w - 200, 30), name, &mut focus, key, accent, now);
                let ok = ui.button(&mut c, Rect::new(bar.x + bar.w - 100, bar.y + 7, 88, 30), "Rename", true, accent);
                if enter || ok {
                    actions.push(Action::Rename);
                }
            }
            if let Some(id) = self.menu.draw(&mut c, ui, accent) {
                let sel = self.sel;
                match id {
                    M_OPEN => actions.extend(sel.map(Action::Open)),
                    M_NOTES => actions.extend(sel.and_then(|i| self.entries.get(i)).map(|e| Action::OpenInNotes(e.path.clone()))),
                    M_RENAME => actions.push(Action::StartRename),
                    M_DUP => actions.push(Action::Duplicate),
                    M_DELETE => actions.push(Action::DeleteNow),
                    M_NEWDIR => actions.push(Action::NewFolder),
                    M_NEWFILE => actions.push(Action::NewFile),
                    M_REFRESH => actions.push(Action::Refresh),
                    M_UP => actions.push(Action::Up),
                    _ => {}
                }
            }
            let hand = ui.hover_hand;
            ui.end_frame();
            drop(c);
            self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        }
        self.win.present();
        for a in actions {
            self.apply(a);
        }
    }

    fn apply(&mut self, a: Action) {
        match a {
            Action::Go(p) => {
                if p != self.dir {
                    self.navigate(&p, true, None);
                }
            }
            Action::Back => {
                if let Some(p) = self.back.pop() {
                    self.navigate(&p, false, None);
                }
            }
            Action::Up => {
                let up = self.dir.rsplit_once('/').map_or(String::new(), |(a, _)| String::from(a));
                self.navigate(&up, true, None);
            }
            Action::Select(i, double) => {
                if double && self.sel == Some(i) {
                    self.open(i);
                } else {
                    self.sel = Some(i);
                }
            }
            Action::NewFolder => {
                let p = self.unique("New Folder", "");
                match fs::mkdir(&p) {
                    Ok(()) => self.set_status(format!("created {}", p.rsplit('/').next().unwrap_or(""))),
                    Err(e) => self.set_status(format!("cannot create folder: {}", e.name())),
                }
                self.reload();
            }
            Action::NewFile => {
                let p = self.unique("Untitled", ".txt");
                match fs::write(&p, b"") {
                    Ok(()) => self.set_status(format!("created {}", p.rsplit('/').next().unwrap_or(""))),
                    Err(e) => self.set_status(format!("cannot create file: {}", e.name())),
                }
                self.reload();
                self.sel = self.entries.iter().position(|e| e.path == p);
            }
            Action::Delete => {
                let now = process::clock_ms();
                if now < self.confirm_delete {
                    self.confirm_delete = 0;
                    if let Some(e) = self.sel.and_then(|s| self.entries.get(s)).cloned() {
                        match fs::delete(&e.path) {
                            Ok(()) => self.set_status(format!("deleted {}", e.name)),
                            Err(err) => self.set_status(format!("cannot delete: {}", err.name())),
                        }
                        self.sel = None;
                        self.reload();
                    }
                } else {
                    self.confirm_delete = now + 3000;
                }
            }
            Action::StartRename => {
                if let Some(e) = self.sel.and_then(|s| self.entries.get(s)).cloned() {
                    self.mode = Mode::Rename { path: e.path.clone(), name: e.name.clone() };
                }
            }
            Action::Rename => {
                if let Mode::Rename { path, name } = core::mem::replace(&mut self.mode, Mode::Browse) {
                    let name = name.trim();
                    if name.is_empty() || name.contains('/') {
                        self.set_status(String::from("invalid name"));
                        return;
                    }
                    let to = format!("{}/{}", self.dir, name);
                    let r = fs::read(&path).and_then(|d| fs::write(&to, &d)).and_then(|_| fs::delete(&path));
                    match r {
                        Ok(()) => self.set_status(format!("renamed to {name}")),
                        Err(e) => self.set_status(format!("cannot rename: {}", e.name())),
                    }
                    self.reload();
                    self.sel = self.entries.iter().position(|e| e.path == to);
                }
            }
            Action::Open(i) => self.open(i),
            Action::Refresh => {
                self.reload();
                self.set_status(String::from("refreshed"));
            }
            Action::DeleteNow => {
                if let Some(e) = self.sel.and_then(|s| self.entries.get(s)).cloned() {
                    match fs::delete(&e.path) {
                        Ok(()) => self.set_status(format!("deleted {}", e.name)),
                        Err(err) => self.set_status(format!("cannot delete: {}", err.name())),
                    }
                    self.sel = None;
                    self.reload();
                }
            }
            Action::Duplicate => {
                if let Some(e) = self.sel.and_then(|s| self.entries.get(s)).cloned() {
                    let (base, ext) = match e.name.rfind('.') {
                        Some(i) if i > 0 => (format!("{} copy", &e.name[..i]), String::from(&e.name[i..])),
                        _ => (format!("{} copy", e.name), String::new()),
                    };
                    let to = self.unique(&base, &ext);
                    match fs::read(&e.path).and_then(|d| fs::write(&to, &d)) {
                        Ok(()) => self.set_status(format!("duplicated {}", e.name)),
                        Err(err) => self.set_status(format!("cannot duplicate: {}", err.name())),
                    }
                    self.reload();
                    self.sel = self.entries.iter().position(|x| x.path == to);
                }
            }
            Action::ClosePreview => self.mode = Mode::Browse,
            Action::OpenInNotes(p) => match process::spawn("bin/notes", &[p.as_str()], None) {
                Ok(_) => self.mode = Mode::Browse,
                Err(e) => self.set_status(format!("cannot start Notes: {}", e.name())),
            },
            Action::ToggleTransitions => {
                let on = !self.win.settings.transitions;
                self.win.set_setting(win::S_TRANSITIONS, on as u32);
                self.set_status(format!("shared-element transitions {}", if on { "on" } else { "off" }));
            }
        }
    }
}

const M_OPEN: u32 = 1;
const M_NOTES: u32 = 2;
const M_RENAME: u32 = 3;
const M_DUP: u32 = 4;
const M_DELETE: u32 = 5;
const M_NEWDIR: u32 = 10;
const M_NEWFILE: u32 = 11;
const M_REFRESH: u32 = 12;
const M_UP: u32 = 13;

enum Action {
    Open(usize),
    Refresh,
    DeleteNow,
    Duplicate,
    Go(String),
    Back,
    Up,
    Select(usize, bool),
    NewFolder,
    NewFile,
    Delete,
    StartRename,
    Rename,
    ClosePreview,
    OpenInNotes(String),
    ToggleTransitions,
}
