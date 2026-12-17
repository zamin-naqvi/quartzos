//! Multi-touch: Windows Precision Touchpad reports, touch screens and pens,
//! turned into pointer motion, clicks and scrolling.
//!
//! Touchpad gestures:
//! * one finger moves the pointer (with acceleration);
//! * tap = left click, two-finger tap = right click;
//! * two fingers moving = scroll (content follows the fingers);
//! * pressing the pad = left click; with two fingers down, or in the
//!   bottom-right corner, = right click; press and move = drag.
//!
//! Touch screen: the first finger puts the pointer under it and holds the
//! left button while touching (tap = click, drag = drag). Pen: hover moves
//! the pointer, the tip clicks, the barrel button right-clicks.

use alloc::vec::Vec;

use crate::hidparse::{self, Desc, Field};
use crate::mouse;

const U_TIP: u32 = 0x000d_0042;
const U_CONF: u32 = 0x000d_0047;
const U_CID: u32 = 0x000d_0051;
const U_COUNT: u32 = 0x000d_0054;
const U_SCAN: u32 = 0x000d_0056;
const U_INRANGE: u32 = 0x000d_0032;
const U_BARREL: u32 = 0x000d_0044;
const U_X: u32 = 0x0001_0030;
const U_Y: u32 = 0x0001_0031;
const U_BUTTON1: u32 = 0x0009_0001;
pub const APP_PEN: u32 = 0x000d_0002;
pub const APP_SCREEN: u32 = 0x000d_0004;
pub const APP_PAD: u32 = 0x000d_0005;
pub const U_INPUT_MODE: u32 = 0x000d_0052;
pub const U_SURFACE: u32 = 0x000d_0057;
pub const U_BUTTON_SWITCH: u32 = 0x000d_0058;

#[derive(Clone, Copy, Default)]
struct Slot {
    tip: Option<Field>,
    conf: Option<Field>,
    cid: Option<Field>,
    x: Option<Field>,
    y: Option<Field>,
    inrange: Option<Field>,
    barrel: Option<Field>,
}

#[derive(Clone, Copy)]
struct Contact {
    id: i32,
    x: i32,
    y: i32,
}

/// One digitizer collection (touchpad, touch screen or pen).
pub struct Digitizer {
    pub app: u32,
    ids: Vec<u8>,
    slots: Vec<(u8, Slot)>,
    count: Option<Field>,
    scan: Option<Field>,
    button: Option<Field>,
    xmax: i32,
    ymax: i32,
    // frame assembly (hybrid reporting spreads a frame over reports)
    frame: Vec<Contact>,
    expect: usize,
    frame_button: bool,
    last_scan: i32,
    // gesture state
    last: Vec<Contact>,
    touch_at: u64,
    max_fingers: usize,
    travel: i32,
    clicked: bool,
    held: u8,
    rem: (f32, f32),
    scroll: f32,
    release_at: Option<u64>,
    tap_button: u8,
    touching: bool,
    pub frames: u64,
}

/// Settings > Keyboard & Trackpad: a tap clicks; scrolling moves the content
/// with the fingers (off: the other way round).
pub static TAP_CLICK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
pub static NATURAL_SCROLL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

impl Digitizer {
    /// The digitizers in a report descriptor.
    pub fn find(d: &Desc) -> Vec<Digitizer> {
        let mut out: Vec<Digitizer> = Vec::new();
        for app in [APP_PAD, APP_SCREEN, APP_PEN] {
            let fs: Vec<&Field> = d.fields.iter().filter(|f| f.kind == 0 && f.app == app).collect();
            if !fs.iter().any(|f| f.usage == U_X) {
                continue;
            }
            let mut slots: Vec<(u16, u8, Slot)> = Vec::new();
            let mut dg = Digitizer {
                app,
                ids: Vec::new(),
                slots: Vec::new(),
                count: None,
                scan: None,
                button: None,
                xmax: 1,
                ymax: 1,
                frame: Vec::new(),
                expect: 0,
                frame_button: false,
                last_scan: -1,
                last: Vec::new(),
                touch_at: 0,
                max_fingers: 0,
                travel: 0,
                clicked: false,
                held: 0,
                rem: (0.0, 0.0),
                scroll: 0.0,
                release_at: None,
                tap_button: 0,
                touching: false,
                frames: 0,
            };
            for f in fs {
                if !dg.ids.contains(&f.id) {
                    dg.ids.push(f.id);
                }
                let slot = |slots: &mut Vec<(u16, u8, Slot)>| -> usize {
                    match slots.iter().position(|s| s.0 == f.coll) {
                        Some(p) => p,
                        None => {
                            slots.push((f.coll, f.id, Slot::default()));
                            slots.len() - 1
                        }
                    }
                };
                match f.usage {
                    U_COUNT => dg.count = Some(*f),
                    U_SCAN => dg.scan = Some(*f),
                    U_BUTTON1 if app == APP_PAD => dg.button = Some(*f),
                    U_TIP => {
                        let i = slot(&mut slots);
                        slots[i].2.tip = Some(*f);
                    }
                    U_CONF => {
                        let i = slot(&mut slots);
                        slots[i].2.conf = Some(*f);
                    }
                    U_CID => {
                        let i = slot(&mut slots);
                        slots[i].2.cid = Some(*f);
                    }
                    U_INRANGE => {
                        let i = slot(&mut slots);
                        slots[i].2.inrange = Some(*f);
                    }
                    U_BARREL => {
                        let i = slot(&mut slots);
                        slots[i].2.barrel = Some(*f);
                    }
                    U_X => {
                        let i = slot(&mut slots);
                        slots[i].2.x = Some(*f);
                        dg.xmax = dg.xmax.max(f.lmax);
                    }
                    U_Y => {
                        let i = slot(&mut slots);
                        slots[i].2.y = Some(*f);
                        dg.ymax = dg.ymax.max(f.lmax);
                    }
                    _ => {}
                }
            }
            dg.slots = slots.into_iter().filter(|s| s.2.x.is_some() && s.2.y.is_some()).map(|s| (s.1, s.2)).collect();
            if !dg.slots.is_empty() {
                out.push(dg);
            }
        }
        out
    }

    pub fn wants(&self, id: u8) -> bool {
        self.ids.contains(&id)
    }

    pub fn describe(&self) -> alloc::string::String {
        let kind = match self.app {
            APP_PAD => "touchpad",
            APP_SCREEN => "touch screen",
            _ => "pen",
        };
        alloc::format!("{kind}: {} contact slot(s), {}x{}, button {}", self.slots.len(), self.xmax, self.ymax, self.button.is_some())
    }

    /// Handle one input report (`data` without the id byte).
    pub fn report(&mut self, id: u8, data: &[u8], now: u64) {
        if self.app == APP_PEN {
            return self.pen(id, data);
        }
        let count = self.count.filter(|f| f.id == id).map(|f| hidparse::get(data, &f).max(0) as usize);
        if let Some(c) = count {
            if c > 0 || self.expect == 0 {
                // a new frame starts
                self.frame.clear();
                self.expect = c;
                self.frame_button = false;
            }
        }
        if let Some(s) = self.scan.filter(|f| f.id == id) {
            let v = hidparse::get(data, &s);
            if count.is_some_and(|c| c > 0) && v == self.last_scan {
                return; // the same frame read again
            }
            self.last_scan = v;
        }
        if let Some(b) = self.button.filter(|f| f.id == id) {
            self.frame_button |= hidparse::get(data, &b) & 1 != 0;
        }
        for (sid, s) in &self.slots {
            if *sid != id || (self.expect > 0 && self.frame.len() >= self.expect) {
                continue;
            }
            let tip = s.tip.map_or(true, |f| hidparse::get(data, &f) != 0);
            let conf = s.conf.map_or(true, |f| hidparse::get(data, &f) != 0);
            let (x, y) = (hidparse::get(data, &s.x.unwrap()), hidparse::get(data, &s.y.unwrap()));
            let cid = s.cid.map_or(0, |f| hidparse::get(data, &f));
            if self.expect > 0 || tip {
                // in a counted frame every slot up to the count is a contact
                if tip && conf {
                    self.frame.push(Contact { id: cid, x, y });
                } else if self.expect > 0 {
                    self.expect = self.expect.saturating_sub(1);
                }
            }
        }
        if self.expect == 0 || self.frame.len() >= self.expect {
            let contacts = core::mem::take(&mut self.frame);
            self.expect = 0;
            self.frames += 1;
            let button = self.frame_button;
            self.frame_button = false;
            if self.app == APP_PAD {
                self.pad(&contacts, button, now);
            } else {
                self.screen(&contacts);
            }
        }
    }

    /// Release a tap click once its time is up (call often).
    pub fn tick(&mut self, now: u64) {
        if let Some(t) = self.release_at {
            if now >= t {
                self.release_at = None;
                self.tap_button = 0;
                mouse::move_by(0, 0, self.held, 0);
            }
        }
    }

    fn pad(&mut self, now_c: &[Contact], button: bool, now: u64) {
        use core::sync::atomic::Ordering::Relaxed;
        let n = now_c.len();
        let (sw, _sh) = mouse::bounds();
        if n > 0 && self.last.is_empty() {
            self.touch_at = now;
            self.max_fingers = 0;
            self.travel = 0;
            self.clicked = false;
            self.scroll = 0.0;
        }
        self.max_fingers = self.max_fingers.max(n);

        // physical click: right with two fingers or in the bottom-right corner
        if button && self.held == 0 {
            let corner = n == 1 && now_c[0].x > self.xmax * 6 / 10 && now_c[0].y > self.ymax * 8 / 10;
            self.held = if n >= 2 || corner { 2 } else { 1 };
            self.clicked = true;
        } else if !button {
            self.held = 0;
        }

        // movement of contacts seen last frame too
        let mut best = (0i32, 0i32);
        let (mut sx, mut sy, mut m) = (0i32, 0i32, 0i32);
        for c in now_c {
            if let Some(p) = self.last.iter().find(|p| p.id == c.id) {
                let d = (c.x - p.x, c.y - p.y);
                if d.0.abs() + d.1.abs() > best.0.abs() + best.1.abs() {
                    best = d;
                }
                sx += d.0;
                sy += d.1;
                m += 1;
            }
        }
        self.travel += best.0.abs() + best.1.abs();

        // logical units -> pixels: the pad's width spans ~0.9 screens at
        // slow speed, more when moving fast
        let base = sw as f32 * 0.9 / self.xmax.max(1) as f32;
        let (mut dx, mut dy, mut wheel) = (0i32, 0i32, 0i32);
        if n >= 2 && self.held == 0 && m > 0 {
            // scroll: content follows the fingers
            let avg = sy as f32 / m as f32 * base;
            self.scroll += avg;
            let step = 22.0;
            while self.scroll >= step {
                self.scroll -= step;
                wheel -= 1;
            }
            while self.scroll <= -step {
                self.scroll += step;
                wheel += 1;
            }
            let _ = sx;
        } else if n >= 1 {
            let px = (best.0 as f32 * base, best.1 as f32 * base);
            let speed = libm_hypot(px.0, px.1);
            let gain = 1.0 + ((speed - 2.0).max(0.0) * 0.12).min(1.6);
            let fx = px.0 * gain + self.rem.0;
            let fy = px.1 * gain + self.rem.1;
            dx = fx as i32;
            dy = fy as i32;
            self.rem = (fx - dx as f32, fy - dy as f32);
        }

        // tap on lift
        if n == 0 && !self.last.is_empty() {
            let short = now.saturating_sub(self.touch_at) < 220;
            let still = self.travel < self.xmax / 30;
            if short && still && !self.clicked && self.release_at.is_none() && TAP_CLICK.load(Relaxed) {
                self.tap_button = if self.max_fingers >= 2 { 2 } else { 1 };
                self.release_at = Some(now + 45);
            }
            self.rem = (0.0, 0.0);
        }
        self.last = now_c.to_vec();
        let buttons = self.held | self.tap_button;
        let wheel = if NATURAL_SCROLL.load(Relaxed) { wheel } else { -wheel };
        mouse::move_by(dx, dy, buttons, wheel);
    }

    fn screen(&mut self, c: &[Contact]) {
        match c.first() {
            Some(p) => {
                self.touching = true;
                mouse::move_to_abs(p.x.max(0) as u32, p.y.max(0) as u32, self.xmax as u32, self.ymax as u32, 1, 0);
                self.last = c.to_vec();
            }
            None if self.touching => {
                self.touching = false;
                if let Some(p) = self.last.first() {
                    mouse::move_to_abs(p.x.max(0) as u32, p.y.max(0) as u32, self.xmax as u32, self.ymax as u32, 0, 0);
                }
            }
            None => {}
        }
    }

    fn pen(&mut self, id: u8, data: &[u8]) {
        let Some((_, s)) = self.slots.iter().find(|s| s.0 == id) else { return };
        let inrange = s.inrange.map_or(true, |f| hidparse::get(data, &f) != 0);
        if !inrange {
            return;
        }
        let tip = s.tip.is_some_and(|f| hidparse::get(data, &f) != 0);
        let barrel = s.barrel.is_some_and(|f| hidparse::get(data, &f) != 0);
        let (x, y) = (hidparse::get(data, &s.x.unwrap()), hidparse::get(data, &s.y.unwrap()));
        let b = if barrel && tip { 2 } else if tip { 1 } else { 0 };
        mouse::move_to_abs(x.max(0) as u32, y.max(0) as u32, self.xmax as u32, self.ymax as u32, b, 0);
        self.frames += 1;
    }
}

/// sqrt(x*x + y*y) without libm (Newton steps).
fn libm_hypot(x: f32, y: f32) -> f32 {
    let s = x * x + y * y;
    if s <= 0.0 {
        return 0.0;
    }
    let mut r = if s > 1.0 { s / 2.0 } else { 1.0 };
    for _ in 0..12 {
        r = 0.5 * (r + s / r);
    }
    r
}
