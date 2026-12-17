//! Photos: browse, view and edit pictures (a user-space GUI app).
//!
//!   photos [file]   open straight into a picture
//!
//! The library is every JPEG and BMP under `home/Pictures` (Camera shots,
//! Paint pictures, downloads), newest first, as a thumbnail grid. Opening a
//! picture zooms it out of its tile (shared-element transition). In the
//! viewer: arrows or the side buttons for previous/next, wheel or +/- to
//! zoom, drag to pan, 0 to fit, Space for a slideshow, Delete to remove
//! (asks once), E to edit. The editor has rotate, flip, filters,
//! brightness and contrast, and saves a copy (never overwrites).

#![no_std]
#![no_main]

extern crate alloc;

#[path = "../imgcodec.rs"]
mod imgcodec;

use imgcodec::{Filter, Image, FILTERS};
use libquartz::abi::win;
use libquartz::fs;
use libquartz::gui::{self, rgb, theme, ContextMenu, Event, Icon, Rect, Rgb, Tween, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const INIT_W: i32 = 900;
const INIT_H: i32 = 600;
const ROOT: &str = "home/Pictures";
const TOOL: i32 = 52;
const CELL: i32 = 150;
const DARK: Rgb = rgb(18, 18, 20);

struct Item {
    path: String,
    name: String,
    size: usize,
    thumb: Option<Image>,
    failed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Grid,
    Photo,
    Edit,
}

struct Edit {
    rot: u8, // quarter turns
    flip: bool,
    filter: Filter,
    bright: i32, // -100..100
    contrast: i32,
}

struct App {
    win: Window,
    ui: Ui,
    menu: ContextMenu,
    items: Vec<Item>,
    view: View,
    cur: usize,
    img: Option<Image>,
    err: Option<String>,
    zoom: i32, // percent of "fit"
    pan: (i32, i32),
    drag: Option<(i32, i32, i32, i32)>,
    scroll: i32,
    open_anim: Tween,
    open_from: Rect,
    slideshow: Option<u64>,
    confirm_delete: u64,
    edit: Edit,
    edited: Option<Image>,
    status: String,
    status_at: u64,
    hover_seen: (i32, i32),
}

fn main(args: Args) -> i32 {
    let win = match Window::open("Photos", INIT_W as u32, INIT_H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("photos: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(560, 400);
    let mut app = App {
        win,
        ui: Ui::default(),
        menu: ContextMenu::default(),
        items: Vec::new(),
        view: View::Grid,
        cur: 0,
        img: None,
        err: None,
        zoom: 100,
        pan: (0, 0),
        drag: None,
        scroll: 0,
        open_anim: Tween::new(1000),
        open_from: Rect::new(0, 0, 0, 0),
        slideshow: None,
        confirm_delete: 0,
        edit: Edit { rot: 0, flip: false, filter: Filter::Original, bright: 0, contrast: 0 },
        edited: None,
        status: String::new(),
        status_at: 0,
        hover_seen: (0, 0),
    };
    app.reload();
    if let Some(p) = args.get(1) {
        if let Some(i) = app.items.iter().position(|it| it.path == p) {
            app.open(i, None);
        }
    }
    app.run()
}

fn grid_cols(w: i32) -> i32 {
    ((w - 24) / CELL).max(1)
}

fn tile_at(w: i32, scroll: i32, i: usize) -> Rect {
    let cols = grid_cols(w);
    let x0 = (w - cols * CELL) / 2;
    Rect::new(x0 + (i as i32 % cols) * CELL + 6, TOOL + 12 + (i as i32 / cols) * CELL - scroll + 6, CELL - 12, CELL - 12)
}

fn human(n: usize) -> String {
    if n >= 1024 * 1024 {
        format!("{}.{} MB", n / (1024 * 1024), n % (1024 * 1024) * 10 / (1024 * 1024))
    } else {
        format!("{} KB", n.div_ceil(1024))
    }
}

/// Rotate by quarter turns and flip.
fn transform(img: &Image, rot: u8, flip: bool) -> Image {
    let (w, h) = (img.w, img.h);
    let (nw, nh) = if rot % 2 == 1 { (h, w) } else { (w, h) };
    let mut px = vec![0u32; (nw * nh) as usize];
    for y in 0..h {
        for x in 0..w {
            let sx = if flip { w - 1 - x } else { x };
            let (dx, dy) = match rot % 4 {
                0 => (x, y),
                1 => (h - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            px[(dy * nw + dx) as usize] = img.px[(y * w + sx) as usize];
        }
    }
    Image { w: nw, h: nh, px }
}

fn adjust(p: u32, bright: i32, contrast: i32) -> u32 {
    let k = 256 + contrast * 256 / 100; // 0..512
    let ch = |s: u32| {
        let v = ((p >> s) & 255) as i32;
        let v = ((v - 128) * k >> 8) + 128 + bright * 255 / 200;
        v.clamp(0, 255) as u32
    };
    ch(16) << 16 | ch(8) << 8 | ch(0)
}

impl App {
    fn note(&mut self, s: String) {
        self.status = s;
        self.status_at = process::clock_ms();
    }

    fn reload(&mut self) {
        let _ = fs::mkdir(ROOT);
        let mut files: Vec<String> = fs::list().into_iter().filter(|p| p.starts_with(ROOT) && imgcodec::is_image_name(p)).collect();
        // newest first: camera names sort by time; otherwise by name
        files.sort();
        files.reverse();
        let old = core::mem::take(&mut self.items);
        for p in files {
            let name = String::from(p.rsplit('/').next().unwrap_or(&p));
            let size = fs::size(&p).unwrap_or(0);
            let prev = old.iter().position(|o| o.path == p && o.size == size);
            let (thumb, failed) = match prev {
                Some(i) => (old[i].thumb.as_ref().map(|t| Image { w: t.w, h: t.h, px: t.px.clone() }), old[i].failed),
                None => (None, false),
            };
            self.items.push(Item { path: p, name, size, thumb, failed });
        }
        self.cur = self.cur.min(self.items.len().saturating_sub(1));
    }

    /// Decode one missing thumbnail per call (keeps the UI responsive).
    fn load_one_thumb(&mut self) -> bool {
        let Some(i) = self.items.iter().position(|it| it.thumb.is_none() && !it.failed) else { return false };
        match fs::read(&self.items[i].path).map_err(|_| "unreadable").and_then(|d| imgcodec::decode(&d)) {
            Ok(img) => self.items[i].thumb = Some(imgcodec::thumbnail(&img, CELL - 20)),
            Err(_) => self.items[i].failed = true,
        }
        true
    }

    fn grid_cols(&self) -> i32 {
        grid_cols(self.win.w)
    }

    fn tile(&self, i: usize) -> Rect {
        tile_at(self.win.w, self.scroll, i)
    }

    fn open(&mut self, i: usize, from: Option<Rect>) {
        if i >= self.items.len() {
            return;
        }
        self.cur = i;
        self.view = View::Photo;
        self.zoom = 100;
        self.pan = (0, 0);
        self.err = None;
        self.img = match fs::read(&self.items[i].path).map_err(|_| "cannot read the file").and_then(|d| imgcodec::decode(&d)) {
            Ok(img) => Some(img),
            Err(e) => {
                self.err = Some(String::from(e));
                None
            }
        };
        match from {
            Some(r) if self.win.transitions() => {
                self.open_from = r;
                self.open_anim.jump(0);
                self.open_anim.to(1000);
            }
            _ => self.open_anim.jump(1000),
        }
        let name = self.items[i].name.clone();
        self.win.set_title(&format!("Photos - {name}"));
    }

    fn close_photo(&mut self) {
        self.view = View::Grid;
        self.slideshow = None;
        self.img = None;
        self.edited = None;
        self.win.set_title("Photos");
    }

    fn step(&mut self, d: i32) {
        if self.items.is_empty() {
            return;
        }
        let n = self.items.len() as i32;
        let i = (self.cur as i32 + d).rem_euclid(n) as usize;
        self.open(i, None);
    }

    fn delete(&mut self) {
        let now = process::clock_ms();
        if now > self.confirm_delete {
            self.confirm_delete = now + 3000;
            self.note(String::from("press Delete again to delete this picture"));
            return;
        }
        self.confirm_delete = 0;
        let Some(it) = self.items.get(self.cur) else { return };
        let (path, name) = (it.path.clone(), it.name.clone());
        match fs::delete(&path) {
            Ok(()) => {
                self.note(format!("deleted {name}"));
                self.items.remove(self.cur);
                if self.items.is_empty() {
                    self.close_photo();
                } else {
                    let i = self.cur.min(self.items.len() - 1);
                    self.open(i, None);
                }
            }
            Err(e) => self.note(format!("cannot delete: {}", e.name())),
        }
    }

    fn start_edit(&mut self) {
        if self.img.is_some() {
            self.edit = Edit { rot: 0, flip: false, filter: Filter::Original, bright: 0, contrast: 0 };
            self.view = View::Edit;
            self.rebuild_edit();
        }
    }

    fn rebuild_edit(&mut self) {
        let Some(src) = &self.img else { return };
        // edit a screen-sized preview; the full image is processed on save
        let prev = if src.w > 1200 || src.h > 1200 { imgcodec::thumbnail(src, 1200) } else { Image { w: src.w, h: src.h, px: src.px.clone() } };
        self.edited = Some(self.render_edit(&prev));
    }

    fn render_edit(&self, src: &Image) -> Image {
        let e = &self.edit;
        let mut img = transform(src, e.rot, e.flip);
        imgcodec::apply_all(e.filter, &mut img);
        if e.bright != 0 || e.contrast != 0 {
            for p in img.px.iter_mut() {
                *p = adjust(*p, e.bright, e.contrast);
            }
        }
        img
    }

    fn save_edit(&mut self) {
        let Some(src) = &self.img else { return };
        let out = self.render_edit(src);
        let it = &self.items[self.cur];
        let base = it.path.rsplit_once('.').map_or(it.path.as_str(), |(b, _)| b);
        let mut path = format!("{base}_edited.bmp");
        let mut n = 2;
        while fs::size(&path).is_ok() {
            path = format!("{base}_edited_{n}.bmp");
            n += 1;
        }
        match fs::write(&path, &imgcodec::encode_bmp(&out)) {
            Ok(()) => {
                self.note(format!("saved {}", path.rsplit('/').next().unwrap_or("")));
                self.reload();
                let i = self.items.iter().position(|it| it.path == path).unwrap_or(0);
                self.open(i, None);
            }
            Err(e) => self.note(format!("cannot save: {}", e.name())),
        }
    }

    fn key(&mut self, k: u8) {
        match (self.view, k) {
            (View::Grid, b'\n') if !self.items.is_empty() => {
                let r = self.tile(self.cur);
                self.open(self.cur, Some(r));
            }
            (View::Photo, 0x1b) | (View::Photo, 0x08) => self.close_photo(),
            (View::Photo, b'+') | (View::Photo, b'=') => self.zoom = (self.zoom * 5 / 4).min(800),
            (View::Photo, b'-') => self.zoom = (self.zoom * 4 / 5).max(100),
            (View::Photo, b'0') => {
                self.zoom = 100;
                self.pan = (0, 0);
            }
            (View::Photo, b' ') => self.slideshow = if self.slideshow.is_some() { None } else { Some(process::clock_ms() + 3000) },
            (View::Photo, b'e') | (View::Photo, b'E') => self.start_edit(),
            (View::Photo, 0x7f) | (View::Photo, b'd') => self.delete(),
            (View::Edit, 0x1b) => {
                self.view = View::Photo;
                self.edited = None;
            }
            (View::Edit, b'\n') => self.save_edit(),
            _ => {}
        }
    }

    fn arrow(&mut self, a: u8) {
        match self.view {
            View::Photo => match a {
                b'C' => self.step(1),
                b'D' => self.step(-1),
                _ => {}
            },
            View::Grid => {
                let cols = self.grid_cols();
                let d = match a {
                    b'C' => 1,
                    b'D' => -1,
                    b'B' => cols,
                    _ => -cols,
                };
                let n = self.items.len() as i32;
                if n > 0 {
                    self.cur = (self.cur as i32 + d).clamp(0, n - 1) as usize;
                }
            }
            View::Edit => {}
        }
    }

    fn run(&mut self) -> i32 {
        loop {
            let busy = self.load_one_thumb();
            if let Some(at) = self.slideshow {
                if process::clock_ms() >= at {
                    self.step(1);
                    self.slideshow = Some(process::clock_ms() + 3000);
                }
            }
            self.open_anim.step();
            self.draw();
            let wait = if busy || self.open_anim.moving() || self.drag.is_some() { Some(16) } else if self.slideshow.is_some() { Some(200) } else { Some(1000) };
            let ev = match self.win.wait(wait) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Key(0x1b) if self.menu.is_open() => self.menu.close(),
                Event::Key(k) => self.key(k),
                Event::Arrow(a) => self.arrow(a),
                Event::Wheel(d) => match self.view {
                    View::Photo => self.zoom = (self.zoom - d * 15).clamp(100, 800),
                    View::Grid => self.scroll = (self.scroll + d * 60).max(0),
                    View::Edit => {}
                },
                Event::RightClick { x, y } => self.right_click(x, y),
                Event::MouseDown { x, y } if self.view == View::Photo && y > TOOL && self.zoom > 100 && !self.menu.is_open() => {
                    self.drag = Some((x, y, self.pan.0, self.pan.1));
                    self.ui.event(&Event::MouseDown { x, y });
                }
                Event::MouseMove { x, y, down } => {
                    if let (Some((sx, sy, px, py)), true) = (self.drag, down) {
                        self.pan = (px + x - sx, py + y - sy);
                    }
                    self.ui.event(&ev);
                }
                Event::MouseUp { .. } => {
                    self.drag = None;
                    self.ui.event(&ev);
                }
                Event::Tick | Event::Settings(_) | Event::Resized { .. } => {}
                e => self.ui.event(&e),
            }
            self.hover_seen = (self.ui.mx, self.ui.my);
        }
    }

    fn right_click(&mut self, x: i32, y: i32) {
        match self.view {
            View::Grid => {
                if let Some(i) = (0..self.items.len()).find(|&i| self.tile(i).contains(x, y)) {
                    self.cur = i;
                    self.menu.show(x, y, &[("Open", 1, true), ("Edit", 2, true), (" ", 0, false), ("Delete", 3, true)]);
                } else {
                    self.menu.show(x, y, &[("Refresh", 4, true)]);
                }
            }
            View::Photo => self.menu.show(
                x,
                y,
                &[("Edit", 2, true), ("Slideshow", 5, true), ("Fit to window", 6, true), (" ", 0, false), ("Delete", 3, true), ("Back to library", 7, true)],
            ),
            View::Edit => {}
        }
    }

    fn draw(&mut self) {
        let accent = self.win.accent();
        let now = process::clock_ms();
        let (w, h) = (self.win.w, self.win.h);
        let mut act: Option<u32> = None;
        let mut open_i: Option<usize> = None;
        let menu_pick;
        let hand;
        {
            let ui = &mut self.ui;
            self.menu.begin(ui);
            let mut c = self.win.canvas();
            match self.view {
                View::Grid => {
                    c.clear(theme::BG);
                    c.fill(Rect::new(0, 0, w, TOOL), theme::SIDEBAR);
                    c.fill(Rect::new(0, TOOL - 1, w, 1), theme::BORDER);
                    c.icon(Icon::Image, 16, 14, 24, accent);
                    c.text("Library", 48, 16, 16, true, theme::INK);
                    let n = self.items.len();
                    let total: usize = self.items.iter().map(|i| i.size).sum();
                    let info = if n == 1 { format!("1 picture, {}", human(total)) } else { format!("{n} pictures, {}", human(total)) };
                    let iw = gui::text_width(&info, 13, false);
                    c.text(&info, w - iw - 56, 18, 13, false, theme::DIM);
                    if ui.icon_button(&mut c, Rect::new(w - 44, 10, 32, 32), Icon::Refresh, true) {
                        act = Some(4);
                    }
                    c.clip = Rect::new(0, TOOL, w, h - TOOL);
                    if n == 0 {
                        c.icon(Icon::Image, w / 2 - 24, h / 2 - 60, 48, theme::DIM);
                        c.text_centered("No pictures yet", Rect::new(0, h / 2 - 4, w, 24), 16, true, theme::INK);
                        c.text_centered("Photos from Camera and pictures from Paint show up here.", Rect::new(0, h / 2 + 24, w, 20), 13, false, theme::DIM);
                    }
                    // keep the scroll in range
                    let rows = (n as i32 + grid_cols(w) - 1) / grid_cols(w);
                    let max = (rows * CELL + 24 - (h - TOOL)).max(0);
                    self.scroll = self.scroll.clamp(0, max);
                    for i in 0..n {
                        let r = tile_at(w, self.scroll, i);
                        if r.y + r.h < TOOL || r.y > h {
                            continue;
                        }
                        let hov = ui.hovered(r);
                        let sel = i == self.cur;
                        c.round(r, 10, if hov { theme::HOVER } else { theme::CARD });
                        if sel {
                            c.stroke(r, 10, accent);
                        }
                        let inner = r.inset(8);
                        match &self.items[i].thumb {
                            Some(t) => {
                                let (dw, dh) = if t.w * (inner.h - 18) > t.h * inner.w { (inner.w, inner.w * t.h / t.w.max(1)) } else { ((inner.h - 18) * t.w / t.h.max(1), inner.h - 18) };
                                let (dx, dy) = (inner.x + (inner.w - dw) / 2, inner.y + (inner.h - 18 - dh) / 2);
                                let stride = c.w;
                                let clip = (c.clip.x, c.clip.y, c.clip.w, c.clip.h);
                                imgcodec::blit_scaled(c.px, stride, clip, t, (0, 0, t.w, t.h), dx, dy, dw, dh, false);
                            }
                            None => {
                                let ic = if self.items[i].failed { Icon::X } else { Icon::Image };
                                c.icon(ic, inner.x + inner.w / 2 - 16, inner.y + (inner.h - 18) / 2 - 16, 32, theme::DIM);
                            }
                        }
                        let name = gui::ellipsize(&self.items[i].name, 12, false, inner.w);
                        c.text_centered(&name, Rect::new(inner.x, inner.y + inner.h - 16, inner.w, 16), 12, false, theme::SUBINK);
                        if ui.clicked(r) {
                            if ui.double || sel {
                                open_i = Some(i);
                            } else {
                                act = Some(200 + i as u32);
                            }
                        }
                    }
                    c.clip = Rect::new(0, 0, w, h);
                }
                View::Photo | View::Edit => {
                    c.clear(DARK);
                    let editing = self.view == View::Edit;
                    let panel = if editing { 250 } else { 0 };
                    let area = Rect::new(0, TOOL, w - panel, h - TOOL);
                    let shown = if editing { self.edited.as_ref() } else { self.img.as_ref() };
                    if let Some(img) = shown {
                        // fit, then zoom around the centre plus pan
                        let (fw, fh) = if area.w * img.h > area.h * img.w { (area.h * img.w / img.h.max(1), area.h) } else { (area.w, area.w * img.h / img.w.max(1)) };
                        let z = if editing { 100 } else { self.zoom };
                        let (dw, dh) = (fw * z / 100, fh * z / 100);
                        let (px, py) = if editing { (0, 0) } else { self.pan };
                        let mut dst = Rect::new(area.x + (area.w - dw) / 2 + px, area.y + (area.h - dh) / 2 + py, dw, dh);
                        if self.open_anim.moving() && !editing {
                            dst = Rect::lerp(self.open_from, dst, self.open_anim.cur);
                        }
                        let stride = c.w;
                        imgcodec::blit_scaled(c.px, stride, (area.x, area.y, area.w, area.h), img, (0, 0, img.w, img.h), dst.x, dst.y, dst.w, dst.h, false);
                    } else if let Some(e) = &self.err {
                        c.text_centered(e, Rect::new(area.x, area.y + area.h / 2 - 10, area.w, 20), 14, false, rgb(200, 200, 205));
                    }
                    // top bar
                    c.fill(Rect::new(0, 0, w, TOOL), rgb(28, 28, 31));
                    let light = rgb(235, 235, 240);
                    let back = Rect::new(10, 10, 96, 32);
                    c.round(back, 8, if ui.hovered(back) { rgb(50, 50, 54) } else { rgb(40, 40, 44) });
                    c.icon(Icon::CaretLeft, back.x + 8, back.y + 6, 20, light);
                    c.text(if editing { "Cancel" } else { "Library" }, back.x + 32, back.y + 8, 13, true, light);
                    if ui.clicked(back) {
                        act = Some(if editing { 11 } else { 7 });
                    }
                    if let Some(it) = self.items.get(self.cur) {
                        let mut t = format!("{}  -  {}", it.name, human(it.size));
                        if let Some(img) = &self.img {
                            t = format!("{t}  -  {} x {}", img.w, img.h);
                        }
                        let t = gui::ellipsize(&t, 13, false, w - 460);
                        c.text_centered(&t, Rect::new(120, 10, w - 460, 32), 13, false, rgb(190, 190, 196));
                    }
                    let mut bx = w - 12;
                    let buttons: Vec<(&str, u32, bool)> = if editing {
                        vec![("Save copy", 10, true)]
                    } else {
                        vec![("Delete", 3, now < self.confirm_delete), ("Edit", 2, false), (if self.slideshow.is_some() { "Stop" } else { "Slideshow" }, 5, self.slideshow.is_some())]
                    };
                    for (label, id, hot) in buttons {
                        let bw = gui::text_width(label, 13, true) + 26;
                        bx -= bw;
                        let r = Rect::new(bx, 10, bw, 32);
                        let primary = id == 10;
                        let bg = if primary { accent } else if hot { rgb(255, 69, 58) } else if ui.hovered(r) { rgb(50, 50, 54) } else { rgb(40, 40, 44) };
                        c.round(r, 8, bg);
                        c.text_centered(label, r, 13, true, theme::WHITE);
                        if ui.clicked(r) {
                            act = Some(id);
                        }
                        bx -= 8;
                    }
                    if !editing && self.items.len() > 1 {
                        for (d, ic, x) in [(-1i32, Icon::CaretLeft, 12), (1, Icon::CaretRight, area.w - 52)] {
                            let r = Rect::new(x, area.y + area.h / 2 - 20, 40, 40);
                            if ui.hovered(r) || ui.hovered(Rect::new(x - 12, area.y, 80, area.h)) {
                                c.round_a(r, 20, 0, 120);
                                c.icon(ic, r.x + 8, r.y + 8, 24, theme::WHITE);
                            }
                            if ui.clicked(r) {
                                act = Some(if d < 0 { 20 } else { 21 });
                            }
                        }
                    }
                    if !editing && self.zoom > 100 {
                        let zl = format!("{}%", self.zoom);
                        let r = Rect::new(w / 2 - 34, h - 42, 68, 28);
                        c.round_a(r, 14, 0, 150);
                        c.text_centered(&zl, r, 12, true, theme::WHITE);
                    }
                    if editing {
                        // ---- edit panel
                        let px = w - panel;
                        c.fill(Rect::new(px, TOOL, panel, h - TOOL), rgb(28, 28, 31));
                        let mut y = TOOL + 18;
                        c.text("Adjust", px + 18, y, 12, true, rgb(150, 150, 158));
                        y += 24;
                        for (label, id) in [("Rotate left", 30u32), ("Rotate right", 31), ("Flip", 32)] {
                            let r = Rect::new(px + 14, y, panel - 28, 30);
                            c.round(r, 8, if ui.hovered(r) { rgb(52, 52, 56) } else { rgb(40, 40, 44) });
                            c.text(label, r.x + 12, r.y + 8, 13, false, light);
                            if ui.clicked(r) {
                                act = Some(id);
                            }
                            y += 36;
                        }
                        y += 8;
                        for (label, val, id) in [("Brightness", self.edit.bright, 40u32), ("Contrast", self.edit.contrast, 41)] {
                            c.text(label, px + 18, y, 12, true, rgb(150, 150, 158));
                            let vt = format!("{val}");
                            let vw = gui::text_width(&vt, 12, false);
                            c.text(&vt, px + panel - 18 - vw, y, 12, false, light);
                            let mut v = ((val + 100) / 2) as u32;
                            if ui.slider(&mut c, id, Rect::new(px + 18, y + 18, panel - 36, 20), &mut v, accent) {
                                act = Some(id * 1000 + v);
                            }
                            y += 52;
                        }
                        c.text("Filter", px + 18, y, 12, true, rgb(150, 150, 158));
                        y += 22;
                        for (i, (f, name)) in FILTERS.iter().enumerate() {
                            let r = Rect::new(px + 14 + (i as i32 % 2) * ((panel - 28) / 2), y + (i as i32 / 2) * 36, (panel - 28) / 2 - 6, 30);
                            let on = *f == self.edit.filter;
                            c.round(r, 8, if on { accent } else if ui.hovered(r) { rgb(52, 52, 56) } else { rgb(40, 40, 44) });
                            c.text_centered(name, r, 13, on, light);
                            if ui.clicked(r) {
                                act = Some(50 + i as u32);
                            }
                        }
                    }
                }
            }
            if now - self.status_at < 3000 && !self.status.is_empty() {
                let tw = gui::text_width(&self.status, 13, false) + 28;
                let r = Rect::new((w - tw) / 2, h - 46, tw, 30);
                c.round_a(r, 15, 0, 190);
                c.text_centered(&self.status, r, 13, false, theme::WHITE);
            }
            menu_pick = self.menu.draw(&mut c, ui, accent);
            hand = ui.hover_hand;
            ui.end_frame();
        }
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.present();
        if let Some(id) = menu_pick {
            act = Some(match id {
                1 => {
                    open_i = Some(self.cur);
                    0
                }
                6 => 60,
                x => x,
            });
        }
        if let Some(i) = open_i {
            let r = self.tile(i);
            self.open(i, Some(r));
        }
        match act {
            Some(2) => {
                if self.view == View::Grid {
                    let r = self.tile(self.cur);
                    self.open(self.cur, Some(r));
                }
                self.start_edit();
            }
            Some(3) => {
                if self.view == View::Grid {
                    let r = self.tile(self.cur);
                    self.open(self.cur, Some(r));
                    self.confirm_delete = process::clock_ms() + 3000;
                }
                self.delete();
            }
            Some(4) => self.reload(),
            Some(5) => self.slideshow = if self.slideshow.is_some() { None } else { Some(process::clock_ms() + 3000) },
            Some(7) => self.close_photo(),
            Some(10) => self.save_edit(),
            Some(11) => {
                self.view = View::Photo;
                self.edited = None;
            }
            Some(20) => self.step(-1),
            Some(21) => self.step(1),
            Some(30) => {
                self.edit.rot = (self.edit.rot + 3) % 4;
                self.rebuild_edit();
            }
            Some(31) => {
                self.edit.rot = (self.edit.rot + 1) % 4;
                self.rebuild_edit();
            }
            Some(32) => {
                self.edit.flip = !self.edit.flip;
                self.rebuild_edit();
            }
            Some(a @ 50..=55) => {
                self.edit.filter = FILTERS[(a - 50) as usize].0;
                self.rebuild_edit();
            }
            Some(60) => {
                self.zoom = 100;
                self.pan = (0, 0);
            }
            Some(a @ 200..=9999) if a < 1000 => self.cur = (a - 200) as usize,
            Some(a) if a >= 40_000 => {
                let (id, v) = (a / 1000, (a % 1000) as i32);
                if id == 40 {
                    self.edit.bright = v * 2 - 100;
                } else {
                    self.edit.contrast = v * 2 - 100;
                }
                self.rebuild_edit();
            }
            _ => {}
        }
    }
}
