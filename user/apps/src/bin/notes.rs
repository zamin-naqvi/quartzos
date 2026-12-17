//! Notes: a text editor for files in `home/` (a user-space GUI app).
//!
//!   notes [path]    open a file (default: a new untitled note)
//!
//! Multi-line editing with a caret you can move with the arrow keys or the
//! mouse, Ctrl-S to save (also the Save button), Ctrl-N for a new note, and a
//! sidebar of your notes in home/Documents. Unsaved changes are marked with a
//! dot in the title and you're asked before closing.

#![no_std]
#![no_main]

use libquartz::abi::win;
use libquartz::fs;
use libquartz::gui::{self, theme, Event, Icon, Rect, Tween, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const INIT_W: i32 = 760;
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
const SIDE: i32 = 200;
const TOOL: i32 = 52;
const FS: i32 = 14; // editor font size
const LH: i32 = 21; // editor line height
const DOCS: &str = "home/Documents";

struct App {
    win: Window,
    ui: Ui,
    path: Option<String>,
    lines: Vec<String>,
    row: usize,
    col: usize,
    scroll: usize,
    dirty: bool,
    status: String,
    status_at: u64,
    confirm_close: u64,
    notes: Vec<fs::DirEntry>,
    slide: Tween,
    naming: Option<String>,
}

fn main(args: Args) -> i32 {
    let win = match Window::open("Notes", INIT_W as u32, INIT_H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("notes: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(520, 320);
    let mut app = App {
        win,
        ui: Ui::default(),
        path: None,
        lines: vec![String::new()],
        row: 0,
        col: 0,
        scroll: 0,
        dirty: false,
        status: String::new(),
        status_at: 0,
        confirm_close: 0,
        notes: Vec::new(),
        slide: Tween::new(1000),
        naming: None,
    };
    if let Some(p) = args.get(1) {
        app.load(p);
    }
    app.refresh_list();
    app.update_title();
    app.run()
}

impl App {
    fn text(&self) -> String {
        self.lines.join("\n")
    }

    fn refresh_list(&mut self) {
        self.notes = fs::read_dir(DOCS).into_iter().filter(|e| !e.is_dir).collect();
    }

    fn update_title(&self) {
        let name = self.path.as_deref().and_then(|p| p.rsplit('/').next()).unwrap_or("Untitled");
        let mark = if self.dirty { " (edited)" } else { "" };
        self.win.set_title(&format!("Notes - {name}{mark}"));
    }

    fn set_status(&mut self, s: String) {
        self.status = s;
        self.status_at = process::clock_ms();
    }

    fn load(&mut self, path: &str) {
        match fs::read(path) {
            Ok(d) => {
                let s = String::from_utf8_lossy(&d).into_owned();
                self.lines = s.split('\n').map(String::from).collect();
                if self.lines.is_empty() {
                    self.lines.push(String::new());
                }
                self.path = Some(String::from(path));
                self.row = 0;
                self.col = 0;
                self.scroll = 0;
                self.dirty = false;
                if self.win.transitions() {
                    self.slide.jump(0);
                    self.slide.to(1000);
                }
            }
            Err(e) => self.set_status(format!("cannot open {path}: {}", e.name())),
        }
        self.update_title();
    }

    fn save(&mut self) {
        let Some(p) = self.path.clone() else {
            self.naming = Some(String::from("Untitled note.txt"));
            return;
        };
        if !fs::writable(&p) {
            self.set_status(String::from("this file is read-only; choose a new name"));
            self.naming = Some(String::from(p.rsplit('/').next().unwrap_or("note.txt")));
            return;
        }
        match fs::write(&p, self.text().as_bytes()) {
            Ok(()) => {
                self.dirty = false;
                self.set_status(format!("saved {}", p.rsplit('/').next().unwrap_or("")));
            }
            Err(e) => self.set_status(format!("save failed: {}", e.name())),
        }
        self.refresh_list();
        self.update_title();
    }

    fn new_note(&mut self) {
        self.lines = vec![String::new()];
        self.path = None;
        self.row = 0;
        self.col = 0;
        self.scroll = 0;
        self.dirty = false;
        self.update_title();
    }

    fn key(&mut self, k: u8) {
        if let Some(name) = &mut self.naming {
            match k {
                b'\n' => {
                    let n = name.trim().to_string();
                    self.naming = None;
                    if n.is_empty() || n.contains('/') {
                        self.set_status(String::from("invalid name"));
                    } else {
                        self.path = Some(format!("{DOCS}/{n}"));
                        self.save();
                    }
                }
                0x1b => self.naming = None,
                0x08 => {
                    name.pop();
                }
                b if (0x20..0x7f).contains(&b) && name.len() < 60 => name.push(b as char),
                _ => {}
            }
            return;
        }
        match k {
            0x13 => self.save(),     // Ctrl-S
            0x0e => self.new_note(), // Ctrl-N
            b'\n' => {
                let rest = self.lines[self.row].split_off(self.col);
                self.lines.insert(self.row + 1, rest);
                self.row += 1;
                self.col = 0;
                self.dirty = true;
            }
            0x08 => {
                if self.col > 0 {
                    self.col -= 1;
                    self.lines[self.row].remove(self.col);
                    self.dirty = true;
                } else if self.row > 0 {
                    let line = self.lines.remove(self.row);
                    self.row -= 1;
                    self.col = self.lines[self.row].len();
                    self.lines[self.row].push_str(&line);
                    self.dirty = true;
                }
            }
            b'\t' => {
                for _ in 0..4 {
                    self.lines[self.row].insert(self.col, ' ');
                    self.col += 1;
                }
                self.dirty = true;
            }
            b if (0x20..0x7f).contains(&b) => {
                self.lines[self.row].insert(self.col, b as char);
                self.col += 1;
                self.dirty = true;
            }
            _ => {}
        }
        self.update_title();
    }

    fn arrow(&mut self, d: u8) {
        match d {
            b'A' if self.row > 0 => self.row -= 1,
            b'B' if self.row + 1 < self.lines.len() => self.row += 1,
            b'C' => {
                if self.col < self.lines[self.row].len() {
                    self.col += 1;
                } else if self.row + 1 < self.lines.len() {
                    self.row += 1;
                    self.col = 0;
                }
            }
            b'D' => {
                if self.col > 0 {
                    self.col -= 1;
                } else if self.row > 0 {
                    self.row -= 1;
                    self.col = self.lines[self.row].len();
                }
            }
            _ => {}
        }
        self.col = self.col.min(self.lines[self.row].len());
    }

    fn visible_rows() -> usize {
        ((win_h() - TOOL - 48) / LH) as usize
    }

    fn run(&mut self) -> i32 {
        let mut was_title = self.dirty;
        loop {
            let ev = match self.win.wait(Some(if self.slide.moving() { 16 } else { 500 })) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    let now = process::clock_ms();
                    if !self.dirty || now < self.confirm_close {
                        self.win.close();
                        return 0;
                    }
                    self.confirm_close = now + 4000;
                    self.set_status(String::from("unsaved changes - click close again to discard"));
                }
                Event::Key(k) => self.key(k),
                Event::Arrow(d) => self.arrow(d),
                Event::Wheel(d) => {
                    // move the caret with the view so it stays visible
                    let max = self.lines.len().saturating_sub(1) as i32;
                    self.row = (self.row as i32 + d * 3).clamp(0, max) as usize;
                    self.col = self.col.min(self.lines[self.row].len());
                }
                Event::Tick | Event::Settings(_) => {}
                e => self.ui.event(&e),
            }
            // keep the caret visible
            let vis = Self::visible_rows();
            if self.row < self.scroll {
                self.scroll = self.row;
            } else if self.row >= self.scroll + vis {
                self.scroll = self.row + 1 - vis;
            }
            self.slide.step();
            self.frame();
            if was_title != self.dirty {
                was_title = self.dirty;
                self.update_title();
            }
        }
    }

    fn frame(&mut self) {
        set_size(&self.win);
        let accent = self.win.accent();
        let now = process::clock_ms();
        let mut act: Option<u8> = None; // 1 save, 2 new, 3 open idx via notes_click
        let mut open_idx: Option<usize> = None;
        let mut click_text: Option<(i32, i32)> = None;
        let hand;
        {
            let ui = &mut self.ui;
            let mut c = self.win.canvas();
            c.clear(theme::BG);
            // sidebar: notes in home/Documents
            c.fill(Rect::new(0, 0, SIDE, win_h()), theme::SIDEBAR);
            c.fill(Rect::new(SIDE, 0, 1, win_h()), theme::BORDER);
            c.text("Documents", 18, 18, 12, true, theme::DIM);
            if ui.icon_button(&mut c, Rect::new(SIDE - 42, 10, 32, 32), Icon::Plus, true) {
                act = Some(2);
            }
            for (i, e) in self.notes.iter().enumerate().take(11) {
                let r = Rect::new(8, 48 + i as i32 * 36, SIDE - 16, 32);
                let sel = self.path.as_deref() == Some(e.path.as_str());
                if ui.row(&mut c, r, Some(Icon::FileText), &e.name, sel, accent, true) {
                    open_idx = Some(i);
                }
            }
            if self.notes.is_empty() {
                c.text("No notes yet", 18, 52, 13, false, theme::DIM);
            }
            // toolbar
            let name = self.path.as_deref().and_then(|p| p.rsplit('/').next()).unwrap_or("Untitled");
            c.icon(Icon::Note, SIDE + 18, 14, 24, accent);
            c.text(&gui::ellipsize(name, 16, true, 300), SIDE + 50, 17, 16, true, theme::INK);
            if self.dirty {
                let x = SIDE + 54 + gui::text_width(&gui::ellipsize(name, 16, true, 300), 16, true);
                c.circle(x + 4, 27, 4, accent);
            }
            if ui.button(&mut c, Rect::new(win_w() - 96, 11, 84, 30), "Save", true, accent) {
                act = Some(1);
            }
            c.fill(Rect::new(SIDE + 1, TOOL, win_w() - SIDE - 1, 1), theme::BORDER);

            // editor (slides in when a note is opened)
            let slide = (1000 - self.slide.cur) * 24 / 1000;
            let ed = Rect::new(SIDE + 1, TOOL + 1, win_w() - SIDE - 1, win_h() - TOOL - 29);
            if ui.clicked(ed) {
                click_text = Some((ui.mx, ui.my));
            }
            if ui.hovered(ed) {
                // text cursor over the editing area
            }
            c.clip = ed;
            let x0 = SIDE + 24 + slide;
            let vis = Self::visible_rows();
            for (vi, li) in (self.scroll..self.lines.len()).take(vis).enumerate() {
                let y = TOOL + 16 + vi as i32 * LH;
                let s = &self.lines[li];
                c.text(s, x0, y, FS, false, theme::INK);
                if li == self.row && (now / 500) % 2 == 0 && self.naming.is_none() {
                    let cx = x0 + gui::text_width(&s[..self.col.min(s.len())], FS, false);
                    c.fill(Rect::new(cx, y + 1, 2, LH - 3), accent);
                }
            }
            c.clip = Rect::new(0, 0, win_w(), win_h());

            // status bar
            c.fill(Rect::new(SIDE + 1, win_h() - 28, win_w() - SIDE - 1, 1), theme::BORDER);
            let info = if now - self.status_at < 4000 && !self.status.is_empty() {
                self.status.clone()
            } else {
                let chars: usize = self.lines.iter().map(|l| l.len()).sum::<usize>() + self.lines.len() - 1;
                format!("Line {}, column {}  -  {} lines, {} characters  -  Ctrl-S save", self.row + 1, self.col + 1, self.lines.len(), chars)
            };
            c.text(&info, SIDE + 16, win_h() - 22, 12, false, if now < self.confirm_close { theme::RED } else { theme::DIM });

            // save-as sheet
            if let Some(n) = &mut self.naming {
                let sheet = Rect::new(SIDE + 60, TOOL + 40, win_w() - SIDE - 120, 110);
                c.shadow(sheet, 14);
                c.round(sheet, 14, theme::CARD);
                c.text("Save as (in Documents)", sheet.x + 18, sheet.y + 16, 14, true, theme::INK);
                let mut f = true;
                ui.text_field(&mut c, Rect::new(sheet.x + 18, sheet.y + 46, sheet.w - 36, 32), n, &mut f, None, accent, now);
                c.text("Enter to save, Esc to cancel", sheet.x + 18, sheet.y + 86, 12, false, theme::DIM);
            }
            hand = ui.hover_hand;
            let over_text = ui.hovered(ed);
            ui.end_frame();
            drop(c);
            self.win.set_cursor(if hand { win::CURSOR_HAND } else if over_text { win::CURSOR_TEXT } else { win::CURSOR_ARROW });
        }
        self.win.present();
        match act {
            Some(1) => self.save(),
            Some(2) => self.new_note(),
            _ => {}
        }
        if let Some(i) = open_idx {
            if let Some(p) = self.notes.get(i).map(|e| e.path.clone()) {
                if self.dirty {
                    self.set_status(String::from("save or discard changes first (Ctrl-S)"));
                } else {
                    self.load(&p);
                }
            }
        }
        if let Some((mx, my)) = click_text {
            let li = self.scroll + ((my - TOOL - 16).max(0) / LH) as usize;
            if li < self.lines.len() {
                self.row = li;
                let s = self.lines[li].clone();
                let x0 = SIDE + 24;
                let mut col = 0;
                for i in 0..=s.len() {
                    if gui::text_width(&s[..i], FS, false) + x0 > mx {
                        break;
                    }
                    col = i;
                }
                self.col = col;
            }
        }
    }
}
