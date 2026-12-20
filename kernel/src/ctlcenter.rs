//! The Control Centre: a 4-column grid of controls you can rearrange.
//!
//! Every control has a size (1x1 round button, 2x1 pill, 4x1 row, 2x2
//! tile) from the sizes it allows. In edit mode ("Edit Controls" at the
//! bottom) each control shows a remove badge and, if it has more than one
//! size, a resize handle in its corner; dragging a control moves it, and
//! controls that are not in the grid wait below to be added. Positions
//! ease into place. The layout is kept in `home/.config/controls.conf`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::gfx::{Canvas, Rgb};
use crate::icon::{self, Icon};
use crate::{font, memfs};

pub const COLS: i32 = 4;
pub const CELL: i32 = 74;
pub const GAP: i32 = 10;
pub const PAD: i32 = 14;
pub const W: i32 = PAD * 2 + COLS * CELL + (COLS - 1) * GAP;
const FOOT: i32 = 46;
const CONF: &str = "home/.config/controls.conf";

const INK: Rgb = (28, 28, 32);
const SUB: Rgb = (96, 98, 106);
const DIM: Rgb = (136, 138, 146);
const WHITE: Rgb = (255, 255, 255);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum K {
    Wifi,
    Bluetooth,
    Airplane,
    Dnd,
    Night,
    Mute,
    Display,
    Sound,
    Clock,
    Lock,
    Settings,
    Restart,
    Power,
    Calculator,
    Camera,
    Files,
    Terminal,
    Music,
    Notes,
    Monitor,
}

/// Allowed sizes, as bits: 1 = 1x1, 2 = 2x1, 4 = 4x1, 8 = 2x2.
const S11: u8 = 1;
const S21: u8 = 2;
const S41: u8 = 4;
const S22: u8 = 8;

/// (kind, config key, label, allowed sizes, launcher app or usize::MAX)
const ALL: [(K, &str, &str, u8, usize); 20] = [
    (K::Wifi, "wifi", "Wi-Fi", S11 | S21, usize::MAX),
    (K::Bluetooth, "bluetooth", "Bluetooth", S11 | S21, usize::MAX),
    (K::Airplane, "airplane", "Airplane Mode", S11 | S21, usize::MAX),
    (K::Dnd, "dnd", "Do Not Disturb", S11 | S21, usize::MAX),
    (K::Night, "night", "Night Light", S11 | S21, usize::MAX),
    (K::Mute, "mute", "Mute", S11 | S21, usize::MAX),
    (K::Display, "display", "Display", S21 | S41, usize::MAX),
    (K::Sound, "sound", "Sound", S21 | S41, usize::MAX),
    (K::Clock, "clock", "Clock", S11 | S21 | S22, 6),
    (K::Lock, "lock", "Lock Screen", S11 | S21, usize::MAX),
    (K::Settings, "settings", "Settings", S11 | S21, 3),
    (K::Restart, "restart", "Restart", S11 | S21, usize::MAX),
    (K::Power, "power", "Shut Down", S11 | S21, usize::MAX),
    (K::Calculator, "calculator", "Calculator", S11 | S21, 5),
    (K::Camera, "camera", "Camera", S11 | S21, 10),
    (K::Files, "files", "Files", S11 | S21, 1),
    (K::Terminal, "terminal", "Terminal", S11 | S21, 0),
    (K::Music, "music", "Music", S11 | S21, 12),
    (K::Notes, "notes", "Notes", S11 | S21, 7),
    (K::Monitor, "monitor", "Task Manager", S11 | S21, 2),
];

fn meta(k: K) -> (&'static str, &'static str, u8, usize) {
    let e = ALL.iter().find(|e| e.0 == k).unwrap();
    (e.1, e.2, e.3, e.4)
}

#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub kind: K,
    pub w: i32,
    pub h: i32,
}

/// What the desktop should do after a click.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Wifi,
    Bluetooth,
    Airplane,
    Dnd,
    Night,
    Mute,
    Bright(f32),
    Vol(f32),
    Lock,
    Restart,
    Power,
    Launch(usize),
}

/// The state the controls show.
pub struct Ctx<'a> {
    pub accent: Rgb,
    pub wifi: bool,
    pub bt: bool,
    pub airplane: bool,
    pub dnd: bool,
    pub night: bool,
    pub mute: bool,
    /// 0..=1
    pub bright: f32,
    pub vol: f32,
    pub armed: Option<u8>,
    pub clock: &'a str,
    pub date: &'a str,
    pub now: u64,
}

#[derive(Clone, Copy)]
enum Drag {
    /// moving item `i`, grabbed at this offset, pointer now at `at`
    Move { i: usize, grab: (i32, i32), at: (i32, i32) },
    /// resizing item `i` from (w, h), pointer started at `from`
    Resize { i: usize, from: (i32, i32), w0: i32, h0: i32 },
    /// a slider: item `i`
    Slider { i: usize },
}

pub struct Cc {
    pub items: Vec<Item>,
    pub editing: bool,
    drag: Option<Drag>,
    /// Animated rect per item (relative to the panel), eased to the layout.
    anim: Vec<(f32, f32, f32, f32)>,
    saved: String,
}

type R = (i32, i32, i32, i32);

fn inside(px: i32, py: i32, r: R) -> bool {
    px >= r.0 && py >= r.1 && px < r.0 + r.2 && py < r.1 + r.3
}

fn cell_rect(col: i32, row: i32, w: i32, h: i32) -> R {
    (PAD + col * (CELL + GAP), PAD + row * (CELL + GAP), w * CELL + (w - 1) * GAP, h * CELL + (h - 1) * GAP)
}

impl Cc {
    pub fn new() -> Self {
        let mut c = Cc { items: Vec::new(), editing: false, drag: None, anim: Vec::new(), saved: String::new() };
        c.defaults();
        c
    }

    fn defaults(&mut self) {
        let it = |kind, w, h| Item { kind, w, h };
        self.items = alloc::vec![
            it(K::Wifi, 2, 1),
            it(K::Clock, 2, 2),
            it(K::Bluetooth, 1, 1),
            it(K::Airplane, 1, 1),
            it(K::Dnd, 2, 1),
            it(K::Night, 1, 1),
            it(K::Mute, 1, 1),
            it(K::Display, 4, 1),
            it(K::Sound, 4, 1),
            it(K::Lock, 1, 1),
            it(K::Settings, 1, 1),
            it(K::Restart, 1, 1),
            it(K::Power, 1, 1),
        ];
    }

    pub fn load(&mut self) {
        if let Some(raw) = memfs::read(CONF) {
            let text = String::from_utf8_lossy(&raw).into_owned();
            let mut v = Vec::new();
            for line in text.lines() {
                let f: Vec<&str> = line.split_whitespace().collect();
                if f.len() < 3 || f[0].starts_with('#') {
                    continue;
                }
                let Some(e) = ALL.iter().find(|e| e.1 == f[0]) else { continue };
                let (Ok(w), Ok(h)) = (f[1].parse::<i32>(), f[2].parse::<i32>()) else { continue };
                if allowed(e.3, w, h) && !v.iter().any(|i: &Item| i.kind == e.0) {
                    v.push(Item { kind: e.0, w, h });
                }
            }
            self.items = v;
        }
        self.saved = self.text();
        self.anim.clear();
    }

    fn text(&self) -> String {
        let mut s = String::from("# QuartzOS Control Centre: control width height\n");
        for i in &self.items {
            s.push_str(&format!("{} {} {}\n", meta(i.kind).0, i.w, i.h));
        }
        s
    }

    fn save(&mut self) {
        let t = self.text();
        if t != self.saved {
            let _ = memfs::mkdir("home/.config");
            if memfs::write(CONF, t.as_bytes(), false).is_ok() {
                self.saved = t;
            }
        }
    }

    /// Grid positions (relative to the panel) for `items`, packed row by row.
    fn layout_of(items: &[Item]) -> (Vec<R>, i32) {
        let mut occ: Vec<[bool; COLS as usize]> = Vec::new();
        let mut out = Vec::new();
        for it in items {
            let (w, h) = (it.w.min(COLS), it.h);
            let mut placed = None;
            'find: for row in 0..64 {
                while occ.len() < (row + h) as usize {
                    occ.push([false; COLS as usize]);
                }
                for col in 0..=(COLS - w) {
                    let free = (row..row + h).all(|r| (col..col + w).all(|c| !occ[r as usize][c as usize]));
                    if free {
                        placed = Some((col, row));
                        break 'find;
                    }
                }
            }
            let (col, row) = placed.unwrap_or((0, 0));
            for r in row..row + h {
                for c in col..col + w {
                    occ[r as usize][c as usize] = true;
                }
            }
            out.push(cell_rect(col, row, w, h));
        }
        while occ.last().is_some_and(|r| r.iter().all(|&b| !b)) {
            occ.pop();
        }
        (out, occ.len() as i32)
    }

    fn layout(&self) -> (Vec<R>, i32) {
        Self::layout_of(&self.items)
    }

    /// Controls not in the grid (shown below it while editing).
    fn hidden(&self) -> Vec<K> {
        ALL.iter().map(|e| e.0).filter(|k| !self.items.iter().any(|i| i.kind == *k)).collect()
    }

    fn gallery(&self, rows: i32) -> Vec<(K, R)> {
        let y0 = PAD + rows * (CELL + GAP) + 22;
        let s = 44;
        let per = 6;
        let gap = (W - 2 * PAD - per * s) / (per - 1);
        self.hidden().into_iter().enumerate().map(|(k, kind)| (kind, (PAD + (k as i32 % per) * (s + gap), y0 + (k as i32 / per) * (s + 26), s, s))).collect()
    }

    /// Panel size.
    pub fn size(&self) -> (i32, i32) {
        let (_, rows) = self.layout();
        let mut h = PAD + rows.max(1) * (CELL + GAP) - GAP + PAD + FOOT;
        if self.editing {
            // empty slots row, and the gallery of hidden controls
            let n = self.hidden().len() as i32;
            if n > 0 {
                h += 22 + ((n + 5) / 6) * (44 + 22);
            }
        }
        (W, h)
    }

    fn foot(&self) -> R {
        let (w, h) = self.size();
        (PAD, h - FOOT + 4, w - 2 * PAD, 34)
    }

    /// Ease the drawn rects toward the layout. True while moving.
    pub fn tick(&mut self, k: f32, anim: bool) -> bool {
        let (rects, _) = self.layout();
        if self.anim.len() != rects.len() {
            self.anim = rects.iter().map(|r| (r.0 as f32, r.1 as f32, r.2 as f32, r.3 as f32)).collect();
            return true;
        }
        let mut moving = false;
        for (a, r) in self.anim.iter_mut().zip(rects.iter()) {
            let t = (r.0 as f32, r.1 as f32, r.2 as f32, r.3 as f32);
            let e = |c: &mut f32, t: f32| {
                *c = if anim { *c + (t - *c) * k } else { t };
                if (*c - t).abs() < 0.5 {
                    *c = t;
                }
            };
            e(&mut a.0, t.0);
            e(&mut a.1, t.1);
            e(&mut a.2, t.2);
            e(&mut a.3, t.3);
            moving |= *a != t;
        }
        moving || matches!(self.drag, Some(Drag::Move { .. }))
    }

    fn drawn(&self, i: usize) -> R {
        match self.anim.get(i) {
            Some(a) => (a.0 as i32, a.1 as i32, a.2 as i32, a.3 as i32),
            None => self.layout().0.get(i).copied().unwrap_or((0, 0, 0, 0)),
        }
    }

    fn badge(r: R) -> R {
        (r.0 - 7, r.1 - 7, 20, 20)
    }

    fn handle(r: R) -> R {
        (r.0 + r.2 - 18, r.1 + r.3 - 18, 22, 22)
    }

    /// Something under the pointer changes when it hovers (for repaints).
    pub fn hover_key(&self, mx: i32, my: i32) -> u64 {
        let (rects, rows) = self.layout();
        let mut k = rects.iter().position(|&r| inside(mx, my, r)).map_or(99, |i| i as u64);
        if inside(mx, my, self.foot()) {
            k = 98;
        }
        if self.editing {
            if let Some(g) = self.gallery(rows).iter().position(|(_, r)| inside(mx, my, *r)) {
                k = 200 + g as u64;
            }
        }
        k
    }

    // ------------------------------------------------------------ input

    /// Mouse down at (mx, my), relative to the panel.
    pub fn press(&mut self, mx: i32, my: i32, ctx: &Ctx) -> Option<Act> {
        if inside(mx, my, self.foot()) {
            self.editing = !self.editing;
            if !self.editing {
                self.save();
            }
            return None;
        }
        let (rects, rows) = self.layout();
        if self.editing {
            for (i, &r) in rects.iter().enumerate() {
                if inside(mx, my, Self::badge(r)) {
                    self.items.remove(i);
                    self.anim.clear();
                    self.save();
                    return None;
                }
            }
            for (i, &r) in rects.iter().enumerate() {
                if meta(self.items[i].kind).2.count_ones() > 1 && inside(mx, my, Self::handle(r)) {
                    self.drag = Some(Drag::Resize { i, from: (mx, my), w0: self.items[i].w, h0: self.items[i].h });
                    return None;
                }
            }
            if let Some(i) = rects.iter().position(|&r| inside(mx, my, r)) {
                let r = rects[i];
                self.drag = Some(Drag::Move { i, grab: (mx - r.0, my - r.1), at: (mx, my) });
                return None;
            }
            if let Some((kind, _)) = self.gallery(rows).into_iter().find(|(_, r)| inside(mx, my, *r)) {
                let sizes = meta(kind).2;
                let (w, h) = smallest(sizes);
                self.items.push(Item { kind, w, h });
                self.anim.clear();
                self.save();
            }
            return None;
        }
        let i = rects.iter().position(|&r| inside(mx, my, r))?;
        let it = self.items[i];
        let r = rects[i];
        let (_, _, _, app) = meta(it.kind);
        Some(match it.kind {
            K::Display | K::Sound => {
                self.drag = Some(Drag::Slider { i });
                return self.slider_value(i, r, mx, ctx);
            }
            K::Wifi => Act::Wifi,
            K::Bluetooth => Act::Bluetooth,
            K::Airplane => Act::Airplane,
            K::Dnd => Act::Dnd,
            K::Night => Act::Night,
            K::Mute => Act::Mute,
            K::Lock => Act::Lock,
            K::Restart => Act::Restart,
            K::Power => Act::Power,
            _ => Act::Launch(app),
        })
    }

    fn slider_track(it: &Item, r: R) -> R {
        if it.w >= 4 {
            (r.0 + 48, r.1 + r.3 / 2 + 2, r.2 - 66, 8)
        } else {
            (r.0 + 14, r.1 + r.3 - 24, r.2 - 28, 8)
        }
    }

    fn slider_value(&self, i: usize, r: R, mx: i32, _ctx: &Ctx) -> Option<Act> {
        let it = self.items[i];
        let t = Self::slider_track(&it, r);
        let f = ((mx - t.0) as f32 / t.2.max(1) as f32).clamp(0.0, 1.0);
        Some(if it.kind == K::Display { Act::Bright(f) } else { Act::Vol(f) })
    }

    /// Pointer moved with the button held.
    pub fn drag_to(&mut self, mx: i32, my: i32, ctx: &Ctx) -> Option<Act> {
        match self.drag? {
            Drag::Slider { i } => {
                let r = self.layout().0.get(i).copied()?;
                self.slider_value(i, r, mx, ctx)
            }
            Drag::Move { i, grab, .. } => {
                self.drag = Some(Drag::Move { i, grab, at: (mx, my) });
                // move the item to where its centre is now
                let item = self.items[i];
                let (cx, cy) = (mx - grab.0 + (item.w * CELL) / 2, my - grab.1 + (item.h * CELL) / 2);
                let (rects, _) = self.layout();
                let target = rects.iter().enumerate().filter(|(j, _)| *j != i).find(|(_, r)| inside(cx, cy, **r)).map(|(j, _)| j);
                if let Some(j) = target {
                    let it = self.items.remove(i);
                    self.items.insert(j, it);
                    let a = self.anim.remove(i);
                    self.anim.insert(j, a);
                    self.drag = Some(Drag::Move { i: j, grab, at: (mx, my) });
                }
                None
            }
            Drag::Resize { i, from, w0, h0 } => {
                let sizes = meta(self.items[i].kind).2;
                let want_w = w0 as f32 + (mx - from.0) as f32 / (CELL + GAP) as f32;
                let want_h = h0 as f32 + (my - from.1) as f32 / (CELL + GAP) as f32;
                let mut best = (self.items[i].w, self.items[i].h);
                let mut bd = f32::MAX;
                for (w, h) in [(1, 1), (2, 1), (4, 1), (2, 2)] {
                    if !allowed(sizes, w, h) {
                        continue;
                    }
                    let d = (w as f32 - want_w).abs() + (h as f32 - want_h).abs() * 1.2;
                    if d < bd {
                        bd = d;
                        best = (w, h);
                    }
                }
                self.items[i].w = best.0;
                self.items[i].h = best.1;
                None
            }
        }
    }

    pub fn release(&mut self) {
        if matches!(self.drag, Some(Drag::Move { .. } | Drag::Resize { .. })) {
            self.save();
        }
        self.drag = None;
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    // ------------------------------------------------------------ drawing

    pub fn draw(&self, cv: &mut Canvas, x: i32, y: i32, ctx: &Ctx, mx: i32, my: i32) {
        let (lm, lmy) = (mx - x, my - y);
        let (rects, rows) = self.layout();
        // empty slots while editing: the grid cells nothing covers
        if self.editing {
            for row in 0..rows {
                for col in 0..COLS {
                    let c = cell_rect(col, row, 1, 1);
                    let (cx, cy) = (c.0 + c.2 / 2, c.1 + c.3 / 2);
                    if !rects.iter().any(|&r| inside(cx, cy, r)) {
                        cv.fill_round(x + c.0 + 9, y + c.1 + 9, 56, 56, 28, WHITE, 60);
                    }
                }
            }
        }
        let moving = match self.drag {
            Some(Drag::Move { i, .. }) => Some(i),
            _ => None,
        };
        for (i, it) in self.items.iter().enumerate() {
            if Some(i) == moving {
                continue;
            }
            let r = self.drawn(i);
            let hov = inside(lm, lmy, rects[i]) && !self.editing;
            self.draw_item(cv, it, (x + r.0, y + r.1, r.2, r.3), ctx, hov);
        }
        // the dragged control follows the pointer, a little raised
        if let (Some(i), Some(Drag::Move { grab, at, .. })) = (moving, self.drag) {
            let it = &self.items[i];
            let r = self.drawn(i);
            let rr = (x + at.0 - grab.0, y + at.1 - grab.1, r.2, r.3);
            for k in 1..=4 {
                cv.fill_round(rr.0 - k, rr.1 - k + 6, rr.2 + 2 * k, rr.3 + 2 * k, 20 + k, (0, 0, 0), (22 - k * 4) as u8);
            }
            self.draw_item(cv, it, rr, ctx, false);
        }
        if self.editing {
            for (i, it) in self.items.iter().enumerate() {
                if Some(i) == moving {
                    continue;
                }
                let r = self.drawn(i);
                let r = (x + r.0, y + r.1, r.2, r.3);
                // remove badge
                let b = Self::badge(r);
                let hot = inside(mx, my, b);
                cv.fill_round(b.0, b.1, b.2, b.3, 10, if hot { (226, 64, 56) } else { (120, 122, 130) }, 245);
                cv.fill_round(b.0 + 5, b.1 + 9, 10, 2, 1, WHITE, 255);
                // resize handle
                if meta(it.kind).2.count_ones() > 1 {
                    let hd = Self::handle(r);
                    let c = if inside(mx, my, hd) { ctx.accent } else { (90, 92, 100) };
                    let (hx, hy) = ((hd.0 + 15) * 16, (hd.1 + 15) * 16);
                    cv.aa_line16(hx - 120, hy, hx, hy, 32, c, 255);
                    cv.aa_line16(hx, hy - 120, hx, hy, 32, c, 255);
                }
            }
            // controls that can be added
            let gal = self.gallery(rows);
            if !gal.is_empty() {
                let gy = y + PAD + rows * (CELL + GAP) + 2;
                font::draw(cv, "Add controls", x + PAD + 2, gy, SUB, 12, true);
            }
            for (kind, r) in gal {
                let r = (x + r.0, y + r.1, r.2, r.3);
                let hot = inside(mx, my, r);
                cv.fill_round(r.0, r.1, r.2, r.3, r.2 / 2, WHITE, if hot { 230 } else { 170 });
                self.glyph(cv, kind, r, false, ctx);
                let name = meta(kind).1;
                let nw = font::measure(name, 11, false);
                let label = if nw > r.2 + 16 { name.split(' ').next().unwrap_or(name) } else { name };
                font::draw_centered(cv, label, r.0 - 10, r.1 + r.3 + 4, r.2 + 20, SUB, 11, false);
                let b = (r.0 - 4, r.1 - 4, 20, 20);
                cv.fill_round(b.0, b.1, b.2, b.3, 10, (48, 176, 90), 255);
                cv.fill_round(b.0 + 5, b.1 + 9, 10, 2, 1, WHITE, 255);
                cv.fill_round(b.0 + 9, b.1 + 5, 2, 10, 1, WHITE, 255);
            }
        }
        // footer button
        let f = self.foot();
        let f = (x + f.0, y + f.1, f.2, f.3);
        let hot = inside(mx, my, f);
        let label = if self.editing { "Done" } else { "Edit Controls" };
        if self.editing {
            cv.fill_round(f.0, f.1, f.2, f.3, 17, ctx.accent, 255);
            font::draw_centered(cv, label, f.0, f.1 + 9, f.2, WHITE, 13, true);
        } else {
            cv.fill_round(f.0, f.1, f.2, f.3, 17, WHITE, if hot { 200 } else { 110 });
            icon::draw(cv, Icon::Sliders, f.0 + f.2 / 2 - 60, f.1 + 8, 18, SUB);
            font::draw(cv, label, f.0 + f.2 / 2 - 36, f.1 + 9, INK, 13, true);
        }
    }

    fn state(&self, k: K, ctx: &Ctx) -> Option<bool> {
        Some(match k {
            K::Wifi => ctx.wifi,
            K::Bluetooth => ctx.bt,
            K::Airplane => ctx.airplane,
            K::Dnd => ctx.dnd,
            K::Night => ctx.night,
            K::Mute => ctx.mute,
            _ => return None,
        })
    }

    fn icon_of(k: K, on: bool) -> Option<Icon> {
        Some(match k {
            K::Wifi => {
                if on {
                    Icon::Wifi
                } else {
                    Icon::WifiSlash
                }
            }
            K::Bluetooth => {
                if on {
                    Icon::Bluetooth
                } else {
                    Icon::BluetoothSlash
                }
            }
            K::Airplane => Icon::Airplane,
            K::Dnd => {
                if on {
                    Icon::BellSlash
                } else {
                    Icon::Bell
                }
            }
            K::Night => Icon::MoonStars,
            K::Mute => {
                if on {
                    Icon::SpeakerSlash
                } else {
                    Icon::Speaker
                }
            }
            K::Display => Icon::Sun,
            K::Sound => Icon::Speaker,
            K::Lock => Icon::LockLine,
            K::Restart => Icon::Restart,
            K::Power => Icon::Power,
            K::Settings => Icon::Gear,
            _ => return None,
        })
    }

    /// The control's symbol centred in `r` (an app icon for app controls).
    fn glyph(&self, cv: &mut Canvas, k: K, r: R, on: bool, _ctx: &Ctx) {
        let s = (r.2.min(r.3) * 44 / 100).clamp(18, 30);
        match Self::icon_of(k, on) {
            Some(ic) => icon::draw(cv, ic, r.0 + (r.2 - s) / 2, r.1 + (r.3 - s) / 2, s, if on { WHITE } else { INK }),
            None => {
                let app = meta(k).3;
                if let Some((w, h, rgba)) = crate::desktop::app_icon_rgba(app) {
                    let s = s + 10;
                    cv.blit_rgba_scaled((r.0 + (r.2 - s) / 2) as usize, (r.1 + (r.3 - s) / 2) as usize, s as usize, s as usize, rgba, w, h);
                }
            }
        }
    }

    fn draw_item(&self, cv: &mut Canvas, it: &Item, r: R, ctx: &Ctx, hov: bool) {
        let (label_full, _) = (meta(it.kind).1, 0);
        let on = self.state(it.kind, ctx).unwrap_or(false);
        let armed = match it.kind {
            K::Restart => ctx.armed == Some(2),
            K::Power => ctx.armed == Some(1),
            _ => false,
        };
        let a = if hov { 215 } else { 150 };
        match (it.kind, it.w, it.h) {
            // sliders
            (K::Display | K::Sound, w, _) => {
                cv.fill_round(r.0, r.1, r.2, r.3, 20, WHITE, a);
                let f = if it.kind == K::Display { ctx.bright } else if ctx.mute { 0.0 } else { ctx.vol };
                let t = Self::slider_track(it, r);
                if w >= 4 {
                    font::draw(cv, label_full, r.0 + 16, r.1 + 12, INK, 13, true);
                    let pct = format!("{}%", (f * 100.0 + 0.5) as i32);
                    let pw = font::measure(&pct, 12, false);
                    font::draw(cv, &pct, r.0 + r.2 - 16 - pw, r.1 + 13, DIM, 12, false);
                    let ic = if it.kind == K::Display { Icon::Sun } else if ctx.mute { Icon::SpeakerSlash } else { Icon::Speaker };
                    icon::draw(cv, ic, r.0 + 14, t.1 - 7, 22, SUB);
                } else {
                    let ic = if it.kind == K::Display { Icon::Sun } else { Icon::Speaker };
                    icon::draw(cv, ic, r.0 + 14, r.1 + 10, 20, SUB);
                    font::draw(cv, label_full, r.0 + 42, r.1 + 12, INK, 12, true);
                }
                // a thick rounded track with a white knob, like the image
                cv.fill_round(t.0, t.1 - 6, t.2, 20, 10, (0, 0, 0), 26);
                let fw = ((t.2 - 20) as f32 * f) as i32 + 20;
                cv.fill_round(t.0, t.1 - 6, fw, 20, 10, WHITE, 255);
                cv.stroke_round(t.0, t.1 - 6, t.2, 20, 10, (0, 0, 0), 28, 1.0);
            }
            // the clock tile
            (K::Clock, 2, 2) => {
                cv.fill_round(r.0, r.1, r.2, r.3, 22, WHITE, a);
                let size = 48;
                let cw = font::measure_clock(ctx.clock, size, false);
                let top = font::clock_digit_top(size, false);
                font::draw_clock(cv, ctx.clock, r.0 + (r.2 - cw) / 2, r.1 + 34 - top, INK, size, false);
                font::draw_centered(cv, ctx.date, r.0, r.1 + 104, r.2, SUB, 13, false);
            }
            // pills
            (_, 2, 1) => {
                let fill_on = on || armed;
                cv.fill_round(r.0, r.1, r.2, r.3, r.3 / 2, WHITE, a);
                let d = r.3 - 18;
                let disc = (r.0 + 9, r.1 + 9, d, d);
                let col = if armed { (226, 64, 56) } else { ctx.accent };
                if fill_on {
                    cv.fill_round(disc.0, disc.1, d, d, d / 2, col, 255);
                } else {
                    cv.fill_round(disc.0, disc.1, d, d, d / 2, (0, 0, 0), 18);
                }
                self.glyph(cv, it.kind, disc, fill_on, ctx);
                let tx = disc.0 + d + 10;
                let room = r.0 + r.2 - tx - 8;
                let lbl = if armed { "Click again" } else { label_full };
                font::draw(cv, &clip(lbl, 13, room), tx, r.1 + 18, INK, 13, true);
                let sub = match (self.state(it.kind, ctx), it.kind) {
                    (Some(_), K::Wifi | K::Bluetooth) => "No driver yet",
                    (Some(true), _) => "On",
                    (Some(false), _) => "Off",
                    (None, K::Restart | K::Power) if armed => "to confirm",
                    (None, K::Lock | K::Restart | K::Power) => "",
                    _ => "Open",
                };
                font::draw(cv, &clip(sub, 12, room), tx, r.1 + 38, DIM, 12, false);
            }
            // round buttons (and the small clock)
            _ => {
                let d = r.2.min(r.3) - 14;
                let c = (r.0 + (r.2 - d) / 2, r.1 + (r.3 - d) / 2, d, d);
                let fill_on = on || armed;
                if fill_on {
                    let col = if armed { (226, 64, 56) } else { ctx.accent };
                    cv.fill_round(c.0, c.1, d, d, d / 2, col, 255);
                } else {
                    cv.fill_round(c.0, c.1, d, d, d / 2, WHITE, a);
                }
                if it.kind == K::Clock {
                    let size = 48;
                    let t = ctx.clock.split(' ').next().unwrap_or(ctx.clock);
                    let s = 14;
                    font::draw_centered(cv, t, c.0, c.1 + (d - s) / 2 - 2, d, INK, s, true);
                    let _ = size;
                } else {
                    self.glyph(cv, it.kind, c, fill_on, ctx);
                }
            }
        }
    }
}

fn allowed(sizes: u8, w: i32, h: i32) -> bool {
    match (w, h) {
        (1, 1) => sizes & S11 != 0,
        (2, 1) => sizes & S21 != 0,
        (4, 1) => sizes & S41 != 0,
        (2, 2) => sizes & S22 != 0,
        _ => false,
    }
}

fn smallest(sizes: u8) -> (i32, i32) {
    for (w, h) in [(1, 1), (2, 1), (4, 1), (2, 2)] {
        if allowed(sizes, w, h) {
            return (w, h);
        }
    }
    (1, 1)
}

fn clip(s: &str, size: i32, max: i32) -> String {
    if font::measure(s, size, true) <= max {
        return String::from(s);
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
