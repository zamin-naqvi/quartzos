//! Paint: draw and save pictures (a user-space GUI app).
//!
//!   paint [file.bmp]
//!
//! Tools: brush, eraser, line, rectangle, ellipse and fill, with a colour
//! palette and brush size (also `[` and `]`). Ctrl-Z undoes (8 steps), Ctrl-S
//! saves, Ctrl-O opens, Ctrl-N starts over. Pictures are ordinary 24-bit BMP
//! files in `home/Pictures`, so they persist with `home/` and open in any
//! other system. Lines, rectangles and ellipses preview while you drag and
//! are drawn when you let go.

#![no_std]
#![no_main]

use libquartz::abi::win;
use libquartz::fs;
use libquartz::gui::{self, rgb, theme, Event, Icon, Rect, Rgb, Tween, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const W: i32 = 920;
const H: i32 = 600;
const BAR: i32 = 56;
const IW: i32 = W;
const IH: i32 = H - BAR;
const DIR: &str = "home/Pictures";
const UNDO: usize = 8;

const PALETTE: [Rgb; 12] = [
    rgb(28, 28, 32),
    rgb(255, 255, 255),
    rgb(142, 142, 147),
    rgb(255, 59, 48),
    rgb(255, 149, 0),
    rgb(255, 204, 0),
    rgb(52, 199, 89),
    rgb(48, 176, 199),
    rgb(10, 132, 255),
    rgb(88, 86, 214),
    rgb(175, 82, 222),
    rgb(162, 132, 94),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Brush,
    Eraser,
    Line,
    Rect,
    Ellipse,
    Fill,
}

const TOOLS: [(Tool, Icon, &str); 6] = [
    (Tool::Brush, Icon::Brush, "Brush"),
    (Tool::Eraser, Icon::Eraser, "Eraser"),
    (Tool::Line, Icon::LineSeg, "Line"),
    (Tool::Rect, Icon::Rectangle, "Rectangle"),
    (Tool::Ellipse, Icon::Circle, "Ellipse"),
    (Tool::Fill, Icon::Bucket, "Fill"),
];

enum Sheet {
    None,
    SaveAs(String),
    Open(Vec<fs::DirEntry>),
}

struct App {
    win: Window,
    ui: Ui,
    img: Vec<u32>,
    undo: Vec<Vec<u32>>,
    tool: Tool,
    color: Rgb,
    size: i32,
    /// stroke in progress: start point and last point (image coordinates)
    drag: Option<((i32, i32), (i32, i32))>,
    path: Option<String>,
    dirty: bool,
    sheet: Sheet,
    sheet_in: Tween,
    tool_hl: Tween,
    status: String,
    status_at: u64,
    confirm_close: u64,
}

fn main(args: Args) -> i32 {
    let win = match Window::open("Paint", W as u32, H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("paint: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(640, 420);
    let mut app = App {
        win,
        ui: Ui::default(),
        img: vec![0xffffff; (IW * IH) as usize],
        undo: Vec::new(),
        tool: Tool::Brush,
        color: PALETTE[0],
        size: 6,
        drag: None,
        path: None,
        dirty: false,
        sheet: Sheet::None,
        sheet_in: Tween::new(0),
        tool_hl: Tween::new(tool_x(0)),
        status: String::new(),
        status_at: 0,
        confirm_close: 0,
    };
    if let Some(p) = args.get(1) {
        app.open(p);
    }
    app.title();
    app.run()
}

fn tool_x(i: usize) -> i32 {
    12 + i as i32 * 40
}

fn isqrt(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

fn mix(dst: u32, src: u32, a: u32) -> u32 {
    if a >= 255 {
        return src;
    }
    let ch = |s: u32| (((src >> s) & 0xff) * a + ((dst >> s) & 0xff) * (255 - a)) / 255;
    ch(16) << 16 | ch(8) << 8 | ch(0)
}

// ------------------------------------------------------------- drawing

struct Img<'a> {
    px: &'a mut [u32],
}

impl Img<'_> {
    fn put(&mut self, x: i32, y: i32, c: u32, a: u32) {
        if x >= 0 && y >= 0 && x < IW && y < IH {
            let i = (y * IW + x) as usize;
            self.px[i] = mix(self.px[i], c, a);
        }
    }

    /// Anti-aliased round dab of radius `r` px at (cx, cy).
    fn dab(&mut self, cx: i32, cy: i32, r: i32, c: u32) {
        let r16 = (r.max(1) * 8) as i64; // radius in 1/16 px (size is a diameter)
        let span = r / 2 + 2;
        for y in cy - span..=cy + span {
            for x in cx - span..=cx + span {
                let (dx, dy) = ((x - cx) as i64 * 16, (y - cy) as i64 * 16);
                let d = isqrt((dx * dx + dy * dy) as u64) as i64;
                let cov = (r16 + 8 - d).clamp(0, 16);
                if cov > 0 {
                    self.put(x, y, c, (cov * 255 / 16) as u32);
                }
            }
        }
    }

    /// Dabs from a to b, spaced so the stroke is continuous.
    fn stroke(&mut self, a: (i32, i32), b: (i32, i32), size: i32, c: u32) {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = isqrt((dx * dx + dy * dy) as u64) as i32;
        let step = (size / 4).max(1);
        let n = (len / step).max(1);
        for i in 0..=n {
            self.dab(a.0 + dx * i / n, a.1 + dy * i / n, size, c);
        }
    }

    fn rect(&mut self, a: (i32, i32), b: (i32, i32), size: i32, c: u32) {
        let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
        let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
        let t = size.max(1);
        let mut fill = |x0: i32, y0: i32, x1: i32, y1: i32| {
            for y in y0..y1 {
                for x in x0..x1 {
                    self.put(x, y, c, 255);
                }
            }
        };
        let h = t / 2;
        fill(x0 - h, y0 - h, x1 + t - h, y0 + t - h);
        fill(x0 - h, y1 - h, x1 + t - h, y1 + t - h);
        fill(x0 - h, y0 - h, x0 + t - h, y1 + t - h);
        fill(x1 - h, y0 - h, x1 + t - h, y1 + t - h);
    }

    fn ellipse(&mut self, a: (i32, i32), b: (i32, i32), size: i32, c: u32) {
        let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
        let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
        let (cx, cy) = ((x0 + x1) as i64 * 8, (y0 + y1) as i64 * 8); // 1/16 px
        let (rx, ry) = (((x1 - x0) as i64 * 8).max(8), ((y1 - y0) as i64 * 8).max(8));
        let t = (size.max(1) as i64) * 16;
        // inside(rx, ry): (dx/rx)^2 + (dy/ry)^2 <= 1, scaled to integers
        let inside = |dx: i64, dy: i64, rx: i64, ry: i64| rx > 0 && ry > 0 && dx * dx * ry * ry + dy * dy * rx * rx <= rx * rx * ry * ry;
        let pad = size + 2;
        for y in y0 - pad..=y1 + pad {
            for x in x0 - pad..=x1 + pad {
                // 4 sub-samples per pixel for smooth edges
                let mut hits = 0;
                for (sx, sy) in [(4, 4), (12, 4), (4, 12), (12, 12)] {
                    let dx = x as i64 * 16 + sx - cx;
                    let dy = y as i64 * 16 + sy - cy;
                    let outer = inside(dx, dy, rx + t / 2, ry + t / 2);
                    let inner = inside(dx, dy, rx - t / 2, ry - t / 2);
                    if outer && !inner {
                        hits += 1;
                    }
                }
                if hits > 0 {
                    self.put(x, y, c, hits * 255 / 4);
                }
            }
        }
    }

    /// Flood fill of the area of the colour at (x, y). Pixels within a small
    /// distance of that colour count as the same area, so anti-aliased
    /// edges don't leave gaps.
    fn fill(&mut self, x: i32, y: i32, c: u32) {
        if x < 0 || y < 0 || x >= IW || y >= IH {
            return;
        }
        let target = self.px[(y * IW + x) as usize];
        if target == c {
            return;
        }
        let near = |p: u32| {
            let d = |s: u32| (((p >> s) & 0xff) as i32 - ((target >> s) & 0xff) as i32).abs();
            d(16) + d(8) + d(0) < 48
        };
        let mut seen = vec![false; (IW * IH) as usize];
        let mut stack = vec![(x, y)];
        while let Some((sx, sy)) = stack.pop() {
            let row = (sy * IW) as usize;
            let mut l = sx;
            while l > 0 && !seen[row + (l - 1) as usize] && near(self.px[row + (l - 1) as usize]) {
                l -= 1;
            }
            let mut r = sx;
            while r + 1 < IW && !seen[row + (r + 1) as usize] && near(self.px[row + (r + 1) as usize]) {
                r += 1;
            }
            for xx in l..=r {
                let i = row + xx as usize;
                if seen[i] || !near(self.px[i]) {
                    continue;
                }
                seen[i] = true;
                self.px[i] = c;
                for ny in [sy - 1, sy + 1] {
                    if ny >= 0 && ny < IH {
                        let j = (ny * IW + xx) as usize;
                        if !seen[j] && near(self.px[j]) {
                            stack.push((xx, ny));
                        }
                    }
                }
            }
        }
    }
}

// ----------------------------------------------------------------- BMP

fn encode_bmp(px: &[u32], w: i32, h: i32) -> Vec<u8> {
    let row = ((w * 3 + 3) & !3) as usize;
    let size = 54 + row * h as usize;
    let mut b = Vec::with_capacity(size);
    let u32le = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
    b.extend_from_slice(b"BM");
    u32le(&mut b, size as u32);
    u32le(&mut b, 0);
    u32le(&mut b, 54);
    u32le(&mut b, 40);
    u32le(&mut b, w as u32);
    u32le(&mut b, h as u32); // positive: bottom-up rows
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    for v in [0u32, (row * h as usize) as u32, 2835, 2835, 0, 0] {
        u32le(&mut b, v);
    }
    for y in (0..h).rev() {
        let start = b.len();
        for x in 0..w {
            let p = px[(y * w + x) as usize];
            b.extend_from_slice(&[(p & 0xff) as u8, (p >> 8) as u8, (p >> 16) as u8]);
        }
        b.resize(start + row, 0);
    }
    b
}

/// Decode an uncompressed 24- or 32-bit BMP: (width, height, pixels).
fn decode_bmp(d: &[u8]) -> Result<(i32, i32, Vec<u32>), &'static str> {
    if d.len() < 54 || &d[..2] != b"BM" {
        return Err("not a BMP file");
    }
    let r32 = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
    let off = r32(10) as usize;
    let w = r32(18) as i32;
    let hraw = r32(22) as i32;
    let bpp = u16::from_le_bytes([d[28], d[29]]);
    let comp = r32(30);
    if !(bpp == 24 || bpp == 32) || !(comp == 0 || (comp == 3 && bpp == 32)) {
        return Err("only uncompressed 24/32-bit BMPs are supported");
    }
    let (h, bottom_up) = (hraw.unsigned_abs() as i32, hraw > 0);
    if w <= 0 || h <= 0 || w > 4096 || h > 4096 {
        return Err("picture too large");
    }
    let bypp = (bpp / 8) as usize;
    let row = (w as usize * bypp + 3) & !3;
    if off + row * h as usize > d.len() {
        return Err("file is truncated");
    }
    let mut px = vec![0u32; (w * h) as usize];
    for y in 0..h {
        let sy = if bottom_up { h - 1 - y } else { y } as usize;
        let src = &d[off + sy * row..];
        for x in 0..w as usize {
            let p = &src[x * bypp..];
            px[y as usize * w as usize + x] = (p[2] as u32) << 16 | (p[1] as u32) << 8 | p[0] as u32;
        }
    }
    Ok((w, h, px))
}

// ----------------------------------------------------------------- app

impl App {
    fn title(&self) {
        let name = self.path.as_deref().and_then(|p| p.rsplit('/').next()).unwrap_or("Untitled");
        let mark = if self.dirty { " (edited)" } else { "" };
        self.win.set_title(&format!("Paint - {name}{mark}"));
    }

    fn note(&mut self, s: String) {
        self.status = s;
        self.status_at = process::clock_ms();
    }

    fn snapshot(&mut self) {
        if self.undo.len() == UNDO {
            self.undo.remove(0);
        }
        self.undo.push(self.img.clone());
    }

    fn open(&mut self, path: &str) {
        let r = fs::read(path).map_err(|e| e.name()).and_then(|d| decode_bmp(&d));
        match r {
            Ok((w, h, px)) => {
                self.snapshot();
                self.img.iter_mut().for_each(|p| *p = 0xffffff);
                for y in 0..h.min(IH) {
                    for x in 0..w.min(IW) {
                        self.img[(y * IW + x) as usize] = px[(y * w + x) as usize];
                    }
                }
                self.path = Some(String::from(path));
                self.dirty = false;
                let crop = if w > IW || h > IH { " (cropped to the canvas)" } else { "" };
                self.note(format!("opened {w} x {h}{crop}"));
            }
            Err(e) => self.note(format!("cannot open: {e}")),
        }
        self.title();
    }

    fn save(&mut self) {
        let Some(p) = self.path.clone() else {
            self.show_sheet(Sheet::SaveAs(String::from("Untitled.bmp")));
            return;
        };
        if !fs::writable(&p) {
            let n = String::from(p.rsplit('/').next().unwrap_or("picture.bmp"));
            self.show_sheet(Sheet::SaveAs(n));
            return;
        }
        let data = encode_bmp(&self.img, IW, IH);
        match fs::write(&p, &data) {
            Ok(()) => {
                self.dirty = false;
                self.note(format!("saved {} ({} KB)", p.rsplit('/').next().unwrap_or(""), data.len() / 1024));
            }
            Err(e) => self.note(format!("save failed: {}", e.name())),
        }
        self.title();
    }

    fn show_sheet(&mut self, s: Sheet) {
        self.sheet = s;
        self.sheet_in.jump(if self.win.transitions() { 0 } else { 1000 });
        self.sheet_in.to(1000);
    }

    fn open_sheet(&mut self) {
        let files: Vec<fs::DirEntry> = fs::read_dir(DIR).into_iter().filter(|e| !e.is_dir && e.name.to_lowercase().ends_with(".bmp")).collect();
        self.show_sheet(Sheet::Open(files));
    }

    fn new_picture(&mut self) {
        self.snapshot();
        self.img.iter_mut().for_each(|p| *p = 0xffffff);
        self.path = None;
        self.dirty = false;
        self.title();
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo.pop() {
            self.img = prev;
            self.dirty = true;
            self.title();
        }
    }

    fn set_tool(&mut self, i: usize) {
        self.tool = TOOLS[i].0;
        self.tool_hl.to(tool_x(i));
        if !self.win.transitions() {
            self.tool_hl.jump(tool_x(i));
        }
    }

    fn key(&mut self, k: u8) {
        if let Sheet::SaveAs(name) = &mut self.sheet {
            match k {
                b'\n' => {
                    let mut n = String::from(name.trim());
                    self.sheet = Sheet::None;
                    if n.is_empty() || n.contains('/') || n.starts_with('.') {
                        self.note(String::from("invalid name"));
                        return;
                    }
                    if !n.to_lowercase().ends_with(".bmp") {
                        n.push_str(".bmp");
                    }
                    self.path = Some(format!("{DIR}/{n}"));
                    self.save();
                }
                0x1b => self.sheet = Sheet::None,
                0x08 => {
                    name.pop();
                }
                b if (0x20..0x7f).contains(&b) && name.len() < 60 => name.push(b as char),
                _ => {}
            }
            return;
        }
        if matches!(self.sheet, Sheet::Open(_)) {
            if k == 0x1b {
                self.sheet = Sheet::None;
            }
            return;
        }
        match k {
            0x1a => self.undo(),        // Ctrl-Z
            0x13 => self.save(),        // Ctrl-S
            0x0f => self.open_sheet(),  // Ctrl-O
            0x0e => self.new_picture(), // Ctrl-N
            b'[' => self.size = (self.size - 2).max(1),
            b']' => self.size = (self.size + 2).min(60),
            b'b' => self.set_tool(0),
            b'e' => self.set_tool(1),
            b'l' => self.set_tool(2),
            b'r' => self.set_tool(3),
            b'o' => self.set_tool(4),
            b'f' => self.set_tool(5),
            _ => {}
        }
    }

    fn paint_color(&self) -> u32 {
        if self.tool == Tool::Eraser { 0xffffff } else { self.color }
    }

    fn mouse(&mut self, e: &Event) {
        if !matches!(self.sheet, Sheet::None) {
            return;
        }
        let to_img = |x: i32, y: i32| (x, y - BAR);
        match *e {
            Event::MouseDown { x, y } if y >= BAR && x < IW && y < BAR + IH => {
                let p = to_img(x, y);
                self.snapshot();
                match self.tool {
                    Tool::Fill => {
                        let c = self.color;
                        Img { px: &mut self.img }.fill(p.0, p.1, c);
                        self.dirty = true;
                        self.title();
                    }
                    Tool::Brush | Tool::Eraser => {
                        let c = self.paint_color();
                        Img { px: &mut self.img }.dab(p.0, p.1, self.size, c);
                        self.drag = Some((p, p));
                    }
                    _ => self.drag = Some((p, p)),
                }
            }
            Event::MouseMove { x, y, down: true } => {
                if let Some((start, last)) = self.drag {
                    let p = to_img(x, y);
                    if matches!(self.tool, Tool::Brush | Tool::Eraser) {
                        let c = self.paint_color();
                        Img { px: &mut self.img }.stroke(last, p, self.size, c);
                    }
                    self.drag = Some((start, p));
                }
            }
            Event::MouseUp { x, y } => {
                if let Some((start, _)) = self.drag.take() {
                    let p = to_img(x, y);
                    let (c, s) = (self.color, self.size);
                    let mut img = Img { px: &mut self.img };
                    match self.tool {
                        Tool::Line => img.stroke(start, p, s, c),
                        Tool::Rect => img.rect(start, p, s, c),
                        Tool::Ellipse => img.ellipse(start, p, s, c),
                        _ => {}
                    }
                    if !self.dirty {
                        self.dirty = true;
                        self.title();
                    }
                }
            }
            _ => {}
        }
    }

    fn run(&mut self) -> i32 {
        loop {
            let busy = self.drag.is_some() || self.sheet_in.moving() || self.tool_hl.moving();
            self.sheet_in.step();
            self.tool_hl.step();
            self.frame();
            let ev = match self.win.wait(Some(if busy { 16 } else { 1000 })) {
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
                    self.note(String::from("unsaved picture - click close again to discard"));
                }
                Event::Key(k) => self.key(k),
                Event::Tick | Event::Settings(_) | Event::Arrow(_) | Event::Wheel(_) => {}
                e => {
                    self.mouse(&e);
                    self.ui.event(&e);
                }
            }
        }
    }

    fn frame(&mut self) {
        let accent = self.win.accent();
        let now = process::clock_ms();
        let mut act: Option<u32> = None;
        let mut open_path: Option<String> = None;
        let hand;
        let over_canvas;
        {
            let ui = &mut self.ui;
            let mut c = self.win.canvas();
            let (ww, wh) = (c.w, c.h);
            // the picture (a fixed-size canvas) at the top left of the window
            c.fill(Rect::new(0, BAR, ww, wh - BAR), rgb(214, 217, 224));
            // shape preview while dragging
            let mut preview = None;
            if let Some((a, b)) = self.drag {
                if matches!(self.tool, Tool::Line | Tool::Rect | Tool::Ellipse) {
                    let mut tmp = self.img.clone();
                    let mut img = Img { px: &mut tmp };
                    match self.tool {
                        Tool::Line => img.stroke(a, b, self.size, self.color),
                        Tool::Rect => img.rect(a, b, self.size, self.color),
                        _ => img.ellipse(a, b, self.size, self.color),
                    }
                    preview = Some(tmp);
                }
            }
            let src = preview.as_deref().unwrap_or(&self.img);
            let cols = IW.min(ww).max(0) as usize;
            for y in 0..IH.min(wh - BAR).max(0) {
                let d = ((BAR + y) * ww) as usize;
                let s0 = (y * IW) as usize;
                c.px[d..d + cols].copy_from_slice(&src[s0..s0 + cols]);
            }
            if ww > IW {
                c.fill(Rect::new(IW, BAR, 1, IH.min(wh - BAR)), theme::BORDER);
            }
            if wh - BAR > IH {
                c.fill(Rect::new(0, BAR + IH, IW.min(ww), 1), theme::BORDER);
            }

            // toolbar
            c.fill(Rect::new(0, 0, ww, BAR), theme::SIDEBAR);
            c.fill(Rect::new(0, BAR - 1, ww, 1), theme::BORDER);
            c.round(Rect::new(self.tool_hl.cur, 10, 36, 36), 8, gui::blend(theme::SIDEBAR, accent, 200));
            for (i, (t, ic, _)) in TOOLS.iter().enumerate() {
                let r = Rect::new(tool_x(i), 10, 36, 36);
                let sel = *t == self.tool;
                if ui.clicked(r) {
                    act = Some(100 + i as u32);
                }
                if !sel && ui.hovered(r) {
                    c.round(r, 8, theme::HOVER);
                }
                c.icon(*ic, r.x + 8, r.y + 8, 20, if sel { theme::WHITE } else { theme::SUBINK });
            }
            let mut x = tool_x(TOOLS.len()) + 10;
            c.fill(Rect::new(x - 8, 14, 1, 28), theme::BORDER);
            for (i, col) in PALETTE.iter().enumerate() {
                let r = Rect::new(x + i as i32 * 26, 16, 24, 24);
                if ui.clicked(r) {
                    act = Some(200 + i as u32);
                }
                let (cx, cy) = (r.x + 12, r.y + 12);
                if *col == self.color && self.tool != Tool::Eraser {
                    c.circle(cx, cy, 12, accent);
                    c.circle(cx, cy, 10, theme::SIDEBAR);
                }
                c.circle(cx, cy, 8, *col);
                if *col == 0xffffff {
                    c.ring(cx, cy, 8, theme::BORDER);
                }
            }
            x += PALETTE.len() as i32 * 26 + 14;
            c.fill(Rect::new(x - 8, 14, 1, 28), theme::BORDER);
            if ui.icon_button(&mut c, Rect::new(x, 12, 32, 32), Icon::Minus, self.size > 1) {
                act = Some(1);
            }
            let sz = format!("{} px", self.size);
            c.text_centered(&sz, Rect::new(x + 32, 12, 52, 32), 13, true, theme::INK);
            if ui.icon_button(&mut c, Rect::new(x + 84, 12, 32, 32), Icon::Plus, self.size < 60) {
                act = Some(2);
            }
            let rx = ww - 4 * 40 - 8;
            for (i, (ic, en)) in [(Icon::Undo, !self.undo.is_empty()), (Icon::FilePlus, true), (Icon::FolderOpen, true), (Icon::Disk, true)].iter().enumerate() {
                if ui.icon_button(&mut c, Rect::new(rx + i as i32 * 40, 12, 32, 32), *ic, *en) {
                    act = Some(10 + i as u32);
                }
            }

            // status line over the picture
            let msg = if now - self.status_at < 3500 && !self.status.is_empty() { Some(self.status.clone()) } else { None };
            if let Some(m) = msg {
                let tw = gui::text_width(&m, 13, false) + 28;
                let r = Rect::new((ww - tw) / 2, wh - 46, tw, 32);
                c.shadow(r, 16);
                c.round(r, 16, theme::INK);
                c.text_centered(&m, r, 13, false, theme::WHITE);
            }

            // sheets slide down from the toolbar
            let t = self.sheet_in.cur;
            let sy = BAR + 20 - (1000 - t) * 30 / 1000;
            match &mut self.sheet {
                Sheet::None => {}
                Sheet::SaveAs(name) => {
                    let r = Rect::new((ww - 420) / 2, sy, 420, 120);
                    c.shadow(r, 14);
                    c.round(r, 14, theme::CARD);
                    c.text("Save picture (in Pictures)", r.x + 18, r.y + 16, 14, true, theme::INK);
                    let mut f = true;
                    ui.text_field(&mut c, Rect::new(r.x + 18, r.y + 46, r.w - 36, 32), name, &mut f, None, accent, now);
                    c.text("Enter to save, Esc to cancel", r.x + 18, r.y + 92, 12, false, theme::DIM);
                }
                Sheet::Open(files) => {
                    let rows = files.len().clamp(1, 8) as i32;
                    let r = Rect::new((ww - 420) / 2, sy, 420, 70 + rows * 36 + 10);
                    c.shadow(r, 14);
                    c.round(r, 14, theme::CARD);
                    c.text("Open a picture", r.x + 18, r.y + 16, 14, true, theme::INK);
                    if ui.icon_button(&mut c, Rect::new(r.x + r.w - 44, r.y + 10, 32, 32), Icon::X, true) {
                        act = Some(20);
                    }
                    if files.is_empty() {
                        c.text("No .bmp files in Pictures yet", r.x + 18, r.y + 58, 13, false, theme::DIM);
                    }
                    for (i, e) in files.iter().take(8).enumerate() {
                        let row = Rect::new(r.x + 10, r.y + 52 + i as i32 * 36, r.w - 20, 32);
                        let label = format!("{}  -  {} KB", e.name, e.size / 1024);
                        if ui.row(&mut c, row, Some(Icon::Image), &label, false, accent, true) {
                            open_path = Some(e.path.clone());
                        }
                    }
                }
            }
            hand = ui.hover_hand;
            over_canvas = ui.my >= BAR && ui.my < BAR + IH && ui.mx < IW && matches!(self.sheet, Sheet::None);
            ui.end_frame();
        }
        self.win.set_cursor(if hand { win::CURSOR_HAND } else if over_canvas { win::CURSOR_BRUSH } else { win::CURSOR_ARROW });
        self.win.present();

        if let Some(p) = open_path {
            self.sheet = Sheet::None;
            if self.dirty {
                self.save_first_then(p);
            } else {
                self.open(&p);
            }
        }
        match act {
            Some(1) => self.size = (self.size - 2).max(1),
            Some(2) => self.size = (self.size + 2).min(60),
            Some(10) => self.undo(),
            Some(11) => self.new_picture(),
            Some(12) => self.open_sheet(),
            Some(13) => self.save(),
            Some(20) => self.sheet = Sheet::None,
            Some(a @ 100..=105) => self.set_tool((a - 100) as usize),
            Some(a @ 200..=211) => {
                self.color = PALETTE[(a - 200) as usize];
                if self.tool == Tool::Eraser {
                    self.set_tool(0);
                }
            }
            _ => {}
        }
    }

    /// Opening over unsaved work keeps it in the undo history instead of
    /// losing it.
    fn save_first_then(&mut self, p: String) {
        self.open(&p);
        self.note(String::from("opened; Ctrl-Z brings back the unsaved picture"));
    }
}
