//! Camera: live viewfinder, photos, filters, zoom, timer (a user-space GUI
//! app).
//!
//! Streams from the USB video class camera (`libquartz::camera`), decodes
//! each MJPEG or YUY2 frame and shows it letterboxed. Controls:
//! * shutter (button, Space or Enter); a white flash, a shutter sound, and
//!   the shot flies into the thumbnail (shared-element transition)
//! * self-timer off / 3 s / 10 s (T), with a countdown
//! * live filters: Original, Vivid, Warm, Cool, Mono, Noir (F cycles)
//! * digital zoom 1x-4x (mouse wheel or the zoom pill)
//! * mirror (M), rule-of-thirds grid (G), 480p / 720p (R)
//! Photos go to `home/Pictures/Camera`: the camera's own JPEG when nothing
//! was changed, otherwise a BMP with the edits applied. The thumbnail opens
//! Photos.

#![no_std]
#![no_main]

extern crate alloc;

#[path = "../imgcodec.rs"]
mod imgcodec;

use imgcodec::{Filter, Image, FILTERS};
use libquartz::abi::win;
use libquartz::gui::{self, rgb, Event, Icon, Rect, Rgb, Tween, Ui, Window};
use libquartz::prelude::*;
use libquartz::{audio, camera, fs};

libquartz::entry!(main);

const INIT_W: i32 = 960;
const INIT_H: i32 = 640;
const TOP: i32 = 48;
const BOTTOM: i32 = 132;
const DIR: &str = "home/Pictures/Camera";

const BG: Rgb = rgb(14, 14, 16);
const BAR: Rgb = rgb(24, 24, 27);
const CHIP: Rgb = rgb(44, 44, 48);
const TXT: Rgb = rgb(236, 236, 240);
const SUB: Rgb = rgb(152, 152, 160);
const YELLOW: Rgb = rgb(255, 204, 0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Timer {
    Off,
    S3,
    S10,
}

struct Shot {
    path: String,
}

struct App {
    win: Window,
    ui: Ui,
    buf: Vec<u8>,
    seq: u64,
    frame: Option<Image>,
    raw_jpeg: bool,
    fmt: u32,
    // measured frame rate
    fps_t0: u64,
    fps_n: u32,
    fps: u32,
    // settings
    filter: Filter,
    zoom: i32, // 100 = 1x
    mirror: bool,
    grid: bool,
    timer: Timer,
    hd: bool,
    // capture state
    countdown: Option<u64>, // shot time
    flash: Tween,
    fly: Tween,
    last: Option<Shot>,
    thumb: Option<Image>,
    status: String,
    status_at: u64,
    started: bool,
    start_at: u64,
    chip_hl: Tween,
}

fn main(_args: Args) -> i32 {
    let win = match Window::open("Camera", INIT_W as u32, INIT_H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("camera: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(640, 460);
    let mut app = App {
        win,
        ui: Ui::default(),
        buf: Vec::new(),
        seq: 0,
        frame: None,
        raw_jpeg: false,
        fmt: 0,
        fps_t0: process::clock_ms(),
        fps_n: 0,
        fps: 0,
        filter: Filter::Original,
        zoom: 100,
        mirror: true,
        grid: false,
        timer: Timer::Off,
        hd: false,
        countdown: None,
        flash: Tween::new(0),
        fly: Tween::new(1000),
        last: None,
        thumb: None,
        status: String::new(),
        status_at: 0,
        started: false,
        start_at: 0,
        chip_hl: Tween::new(0),
    };
    app.load_last();
    app.run()
}

/// A short mechanical shutter sound: two filtered noise clicks.
fn shutter_sound() -> Vec<i16> {
    let rate = audio::RATE as usize;
    let n = rate * 90 / 1000;
    let mut out = vec![0i16; n * 2];
    let mut seed: u32 = 0x1234_5678;
    let mut lp = 0i32;
    for i in 0..n {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = ((seed >> 16) as i32 & 0xffff) - 0x8000;
        lp += (noise - lp) / 3;
        // two clicks: at 0 ms and at 45 ms, each decaying over ~20 ms
        let t = i * 1000 / rate;
        let env = |start: usize| if t >= start && t < start + 22 { (22 - (t - start)) as i32 * 1000 / 22 } else { 0 };
        let e = env(0) + env(45) * 7 / 10;
        let v = (lp * e / 1000 / 3).clamp(-32767, 32767) as i16;
        out[i * 2] = v;
        out[i * 2 + 1] = v;
    }
    out
}

impl App {
    fn note(&mut self, s: String) {
        self.status = s;
        self.status_at = process::clock_ms();
    }

    fn want_size(&self) -> (u32, u32) {
        if self.hd {
            (1280, 720)
        } else {
            (640, 480)
        }
    }

    fn start(&mut self) {
        let (w, h) = self.want_size();
        match camera::start(w, h) {
            Ok(()) => {
                self.started = true;
                self.start_at = process::clock_ms();
            }
            Err(_) => self.started = false,
        }
    }

    fn load_last(&mut self) {
        let mut shots: Vec<String> = fs::list().into_iter().filter(|p| p.starts_with(DIR) && imgcodec::is_image_name(p)).collect();
        shots.sort();
        if let Some(p) = shots.pop() {
            if let Ok(img) = fs::read(&p).map_err(|_| "").and_then(|d| imgcodec::decode(&d)) {
                self.thumb = Some(imgcodec::thumbnail(&img, 120));
                self.last = Some(Shot { path: p });
            }
        }
    }

    fn poll_frame(&mut self) -> bool {
        if !self.started {
            return false;
        }
        let Ok(Some(fi)) = camera::frame(&mut self.buf, self.seq) else { return false };
        self.seq = fi.seq;
        let data = &self.buf[..fi.len as usize];
        let img = match fi.format {
            camera::CAM_FMT_MJPEG => imgcodec::decode_jpeg(data).ok(),
            camera::CAM_FMT_YUY2 => Some(imgcodec::decode_yuy2(data, fi.width as i32, fi.height as i32)),
            _ => None,
        };
        let Some(img) = img else { return false };
        self.raw_jpeg = fi.format == camera::CAM_FMT_MJPEG;
        self.fmt = fi.format;
        self.frame = Some(img);
        self.fps_n += 1;
        let now = process::clock_ms();
        if now - self.fps_t0 >= 1000 {
            self.fps = self.fps_n * 1000 / (now - self.fps_t0) as u32;
            self.fps_n = 0;
            self.fps_t0 = now;
        }
        true
    }

    /// The visible part of the frame for the current zoom: (x, y, w, h).
    fn crop(&self, img: &Image) -> (i32, i32, i32, i32) {
        let w = img.w * 100 / self.zoom;
        let h = img.h * 100 / self.zoom;
        ((img.w - w) / 2, (img.h - h) / 2, w, h)
    }

    fn shutter(&mut self) {
        match self.timer {
            Timer::Off => self.capture(),
            t => {
                let s = if t == Timer::S3 { 3000 } else { 10_000 };
                self.countdown = Some(process::clock_ms() + s);
            }
        }
    }

    fn capture(&mut self) {
        self.countdown = None;
        let Some(frame) = &self.frame else {
            self.note(String::from("no picture from the camera yet"));
            return;
        };
        let t = process::time_now();
        let stamp = format!("{:04}{:02}{:02}_{:02}{:02}{:02}", t.year, t.month, t.day, t.hour, t.min, t.sec);
        let _ = fs::mkdir("home/Pictures");
        let _ = fs::mkdir(DIR);
        let untouched = self.raw_jpeg && self.filter == Filter::Original && self.zoom == 100 && !self.mirror;
        // what the user saw: zoomed, mirrored, filtered
        let (cx, cy, cw, ch) = self.crop(frame);
        let mut img = Image { w: cw, h: ch, px: vec![0u32; (cw * ch) as usize] };
        imgcodec::blit_scaled(&mut img.px, cw, (0, 0, cw, ch), frame, (cx, cy, cw, ch), 0, 0, cw, ch, self.mirror);
        imgcodec::apply_all(self.filter, &mut img);
        let (path, data) = if untouched {
            (format!("{DIR}/IMG_{stamp}.jpg"), self.buf[..].to_vec())
        } else {
            (format!("{DIR}/IMG_{stamp}.bmp"), imgcodec::encode_bmp(&img))
        };
        // the raw buffer may be larger than the frame: trim JPEG at EOI
        let data = if untouched {
            let end = data.windows(2).rposition(|w| w == [0xff, 0xd9]).map_or(data.len(), |i| i + 2);
            data[..end].to_vec()
        } else {
            data
        };
        let path = unique(&path);
        match fs::write(&path, &data) {
            Ok(()) => self.note(format!("saved {} ({} KB)", path.rsplit('/').next().unwrap_or(""), data.len() / 1024)),
            Err(e) => {
                self.note(format!("could not save: {}", e.name()));
                return;
            }
        }
        let _ = audio::write(&shutter_sound());
        self.flash.jump(1000);
        self.flash.to(0);
        if self.win.transitions() {
            self.fly.jump(0);
            self.fly.to(1000);
        }
        self.thumb = Some(imgcodec::thumbnail(&img, 120));
        self.last = Some(Shot { path });
    }

    fn open_photos(&mut self) {
        let arg = self.last.as_ref().map(|s| s.path.clone());
        let args: Vec<&str> = arg.iter().map(|s| s.as_str()).collect();
        if let Err(e) = process::spawn("bin/photos", &args, None) {
            self.note(format!("cannot open Photos: {}", e.name()));
        }
    }

    fn key(&mut self, k: u8) {
        match k {
            b' ' | b'\n' => self.shutter(),
            b't' | b'T' => self.cycle_timer(),
            b'f' | b'F' => {
                let i = FILTERS.iter().position(|f| f.0 == self.filter).unwrap_or(0);
                self.set_filter((i + 1) % FILTERS.len());
            }
            b'm' | b'M' => self.mirror = !self.mirror,
            b'g' | b'G' => self.grid = !self.grid,
            b'r' | b'R' => self.toggle_hd(),
            b'+' | b'=' => self.zoom = (self.zoom + 25).min(400),
            b'-' => self.zoom = (self.zoom - 25).max(100),
            0x1b => self.countdown = None,
            _ => {}
        }
    }

    fn cycle_timer(&mut self) {
        self.timer = match self.timer {
            Timer::Off => Timer::S3,
            Timer::S3 => Timer::S10,
            Timer::S10 => Timer::Off,
        };
    }

    fn toggle_hd(&mut self) {
        self.hd = !self.hd;
        camera::stop();
        self.frame = None;
        self.seq = 0;
        process::sleep_ms(50);
        self.start();
    }

    fn set_filter(&mut self, i: usize) {
        self.filter = FILTERS[i].0;
        self.chip_hl.to(i as i32 * 1000);
        if !self.win.transitions() {
            self.chip_hl.jump(i as i32 * 1000);
        }
    }

    fn run(&mut self) -> i32 {
        self.start();
        let mut dirty = true;
        let mut shown_status = false;
        let mut shown_count = 0u64;
        loop {
            let now = process::clock_ms();
            if let Some(at) = self.countdown {
                if now >= at {
                    self.capture();
                }
            }
            // keep asking for frames; re-try starting when a camera appears
            if !self.started && now.saturating_sub(self.start_at) > 1500 {
                self.start_at = now;
                if camera::present() {
                    self.start();
                }
            }
            if self.poll_frame() {
                dirty = true;
            }
            for t in [&mut self.flash, &mut self.fly, &mut self.chip_hl] {
                if t.moving() {
                    t.step();
                    dirty = true;
                }
            }
            // countdown digits and the status toast change over time
            let count = self.countdown.map_or(0, |at| at.saturating_sub(now).div_ceil(1000) + 1);
            let status = now.saturating_sub(self.status_at) < 3000 && !self.status.is_empty();
            if count != shown_count || status != shown_status {
                shown_count = count;
                shown_status = status;
                dirty = true;
            }
            // Only redraw when something changed: an idle camera costs
            // nothing, and the desktop isn't recompositing for nothing.
            if dirty {
                self.frame_ui();
                dirty = false;
            }
            let ev = match self.win.wait(Some(15)) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    camera::stop();
                    self.win.close();
                    return 0;
                }
                Event::Key(k) => self.key(k),
                Event::Wheel(d) => self.zoom = (self.zoom - d * 15).clamp(100, 400),
                Event::Tick => continue,
                Event::Settings(_) | Event::Arrow(_) | Event::Resized { .. } => {}
                e => self.ui.event(&e),
            }
            dirty = true;
        }
    }

    fn frame_ui(&mut self) {
        let accent = self.win.accent();
        let now = process::clock_ms();
        let (w, h) = (self.win.w, self.win.h);
        let mut act: Option<u32> = None;
        let hand;
        {
            let ui = &mut self.ui;
            let mut c = self.win.canvas();
            c.clear(BG);

            // ---- viewfinder
            let view = Rect::new(0, TOP, w, h - TOP - BOTTOM);
            let mut shown = view;
            if let Some(img) = &self.frame {
                let (cx, cy, cw, ch) = {
                    let zw = img.w * 100 / self.zoom;
                    let zh = img.h * 100 / self.zoom;
                    ((img.w - zw) / 2, (img.h - zh) / 2, zw, zh)
                };
                // letterbox to the view, keeping the aspect ratio
                let (dw, dh) = if view.w * ch > view.h * cw { (view.h * cw / ch.max(1), view.h) } else { (view.w, view.w * ch / cw.max(1)) };
                let (dx, dy) = (view.x + (view.w - dw) / 2, view.y + (view.h - dh) / 2);
                shown = Rect::new(dx, dy, dw, dh);
                let stride = c.w;
                imgcodec::blit_scaled(c.px, stride, (view.x, view.y, view.w, view.h), img, (cx, cy, cw, ch), dx, dy, dw, dh, self.mirror);
                if self.filter != Filter::Original {
                    for yy in dy.max(0)..(dy + dh).min(c.h) {
                        let row = (yy * stride) as usize;
                        for xx in dx.max(0)..(dx + dw).min(stride) {
                            let i = row + xx as usize;
                            c.px[i] = imgcodec::apply(self.filter, c.px[i]);
                        }
                    }
                }
                if self.grid {
                    for k in 1..3 {
                        c.fill_a(Rect::new(dx + dw * k / 3, dy, 1, dh), 0xffffff, 110);
                        c.fill_a(Rect::new(dx, dy + dh * k / 3, dw, 1), 0xffffff, 110);
                    }
                }
            } else {
                // no picture yet: say why
                let (title, sub) = if !camera::present() {
                    ("No camera connected", String::from("In VirtualBox: Devices > Webcams, then pick your camera."))
                } else if let Some(e) = camera::error() {
                    ("The camera didn't start", e)
                } else {
                    ("Starting the camera...", camera::name())
                };
                c.icon(Icon::Camera, w / 2 - 24, view.y + view.h / 2 - 70, 48, SUB);
                c.text_centered(title, Rect::new(0, view.y + view.h / 2 - 10, w, 24), 18, true, TXT);
                c.text_centered(&sub, Rect::new(0, view.y + view.h / 2 + 20, w, 20), 13, false, SUB);
            }

            // countdown
            if let Some(at) = self.countdown {
                let left = at.saturating_sub(now).div_ceil(1000);
                let s = format!("{left}");
                c.text_centered(&s, Rect::new(0, view.y + view.h / 2 - 40, w, 80), 56, false, 0xffffff);
            }
            // flash
            if self.flash.cur > 0 {
                c.fill_a(shown, 0xffffff, (self.flash.cur * 230 / 1000) as u32);
            }

            // ---- top bar
            c.fill(Rect::new(0, 0, w, TOP), BAR);
            let name = camera::name();
            let mut info = if name.is_empty() { String::from("Camera") } else { name };
            if let Some(img) = &self.frame {
                let f = if self.fmt == camera::CAM_FMT_MJPEG { "MJPEG" } else { "YUY2" };
                info = format!("{info}  -  {}x{} {f}  -  {} fps", img.w, img.h, self.fps);
            }
            c.icon(Icon::Camera, 14, 14, 20, SUB);
            c.text(&gui::ellipsize(&info, 13, false, w - 420), 42, 16, 13, false, SUB);
            // toggles: timer, grid, mirror, resolution
            let tl = match self.timer {
                Timer::Off => "Timer off",
                Timer::S3 => "Timer 3s",
                Timer::S10 => "Timer 10s",
            };
            let toggles: [(&str, bool, u32); 4] =
                [(tl, self.timer != Timer::Off, 1), ("Grid", self.grid, 2), ("Mirror", self.mirror, 3), (if self.hd { "720p" } else { "480p" }, self.hd, 4)];
            let mut x = w - 12;
            for (label, on, id) in toggles.iter().rev() {
                let tw = gui::text_width(label, 13, true) + 24;
                x -= tw;
                let r = Rect::new(x, 10, tw, 28);
                let hov = ui.hovered(r);
                c.round(r, 14, if *on { YELLOW } else if hov { rgb(58, 58, 62) } else { CHIP });
                c.text_centered(label, r, 13, true, if *on { rgb(20, 20, 20) } else { TXT });
                if ui.clicked(r) {
                    act = Some(*id);
                }
                x -= 8;
            }

            // ---- bottom bar: filters, zoom, thumbnail, shutter
            let by = h - BOTTOM;
            c.fill(Rect::new(0, by, w, BOTTOM), BAR);
            // filter chips with a sliding highlight
            let chip_w = 78;
            let fx0 = (w - chip_w * FILTERS.len() as i32) / 2;
            let hlx = fx0 + self.chip_hl.cur * chip_w / 1000;
            c.round(Rect::new(hlx + 4, by + 10, chip_w - 8, 26), 13, rgb(60, 60, 64));
            for (i, (f, name)) in FILTERS.iter().enumerate() {
                let r = Rect::new(fx0 + i as i32 * chip_w, by + 10, chip_w, 26);
                if ui.clicked(r) {
                    act = Some(100 + i as u32);
                }
                let on = *f == self.filter;
                c.text_centered(name, r, 12, on, if on { YELLOW } else { SUB });
            }
            // shutter
            let (sx, sy) = (w / 2, by + 50 + 38);
            let sr = Rect::new(sx - 34, sy - 34, 68, 68);
            let hov = ui.hovered(sr);
            let pressed = hov && ui.down;
            c.circle(sx, sy, 34, 0xffffff);
            c.circle(sx, sy, 30, BAR);
            c.circle(sx, sy, if pressed { 24 } else { 27 }, if self.countdown.is_some() { rgb(255, 69, 58) } else { 0xffffff });
            if ui.clicked(sr) {
                act = Some(10);
            }
            // zoom pill
            let zr = Rect::new(sx + 70, sy - 16, 64, 32);
            c.round(zr, 16, CHIP);
            let zl = format!("{}.{}x", self.zoom / 100, self.zoom % 100 / 10);
            c.text_centered(&zl, zr, 13, true, if self.zoom > 100 { YELLOW } else { TXT });
            if ui.clicked(zr) {
                act = Some(20);
            }
            // thumbnail of the last photo; the new shot flies into it
            let tr = Rect::new(24, sy - 28, 56, 56);
            if let Some(t) = &self.thumb {
                let (cw, ch) = (t.w.min(t.h), t.w.min(t.h));
                let src = ((t.w - cw) / 2, (t.h - ch) / 2, cw, ch);
                if self.fly.cur >= 1000 || self.fly.cur == 0 {
                    let stride = c.w;
                    imgcodec::blit_scaled(c.px, stride, (tr.x, tr.y, tr.w, tr.h), t, src, tr.x, tr.y, tr.w, tr.h, false);
                }
                c.stroke(tr, 8, rgb(80, 80, 86));
                if ui.clicked(tr) {
                    act = Some(30);
                }
            } else {
                c.round(tr, 8, CHIP);
                c.icon(Icon::Image, tr.x + 16, tr.y + 16, 24, SUB);
            }
            if self.fly.cur < 1000 && self.fly.cur > 0 {
                if let Some(t) = &self.thumb {
                    let r = Rect::lerp(shown, tr, self.fly.cur);
                    let stride = c.w;
                    imgcodec::blit_scaled(c.px, stride, (0, 0, w, h), t, (0, 0, t.w, t.h), r.x, r.y, r.w, r.h, false);
                }
            }
            // status
            if now - self.status_at < 3000 && !self.status.is_empty() {
                let tw = gui::text_width(&self.status, 13, false) + 28;
                let r = Rect::new((w - tw) / 2, TOP + 12, tw, 30);
                c.round_a(r, 15, 0, 170);
                c.text_centered(&self.status, r, 13, false, 0xffffff);
            }
            let _ = accent;
            hand = ui.hover_hand;
            ui.end_frame();
        }
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.present();
        match act {
            Some(1) => self.cycle_timer(),
            Some(2) => self.grid = !self.grid,
            Some(3) => self.mirror = !self.mirror,
            Some(4) => self.toggle_hd(),
            Some(10) => self.shutter(),
            Some(20) => self.zoom = if self.zoom >= 400 { 100 } else if self.zoom >= 200 { 400 } else { 200 },
            Some(30) => self.open_photos(),
            Some(a @ 100..=105) => self.set_filter((a - 100) as usize),
            _ => {}
        }
    }
}

fn unique(path: &str) -> String {
    if fs::size(path).is_err() {
        return String::from(path);
    }
    let (base, ext) = path.rsplit_once('.').unwrap_or((path, ""));
    for n in 2.. {
        let p = format!("{base}_{n}.{ext}");
        if fs::size(&p).is_err() {
            return p;
        }
    }
    String::from(path)
}
