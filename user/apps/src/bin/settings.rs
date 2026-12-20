//! Settings: every system preference in one place (a user-space GUI app).
//!
//! Changes go to the desktop over the window protocol (`SET_SETTING`); the
//! desktop applies them, saves them in `home/.config/desktop.conf` and
//! broadcasts them to every app, so the whole system updates live.
//!
//! Pages: Appearance (accent, wallpaper from your pictures, transparency),
//! Text & Fonts (text size, bold text), Display (brightness, night light),
//! Sound (volume, mute, test sound, microphone level), Notifications (Do Not
//! Disturb, banners), Desktop & Dock (dock size, animations, clock format,
//! widgets), Mouse & Pointer (speed, pointer style), Lock Screen (auto-lock),
//! Storage (what uses space in home/), Apps (running programs) and About.
//! The sidebar search filters pages by name and keywords.

#![no_std]
#![no_main]

extern crate alloc;

#[path = "../imgcodec.rs"]
#[allow(dead_code)]
mod imgcodec;

use libquartz::abi::{pstate, win};
use libquartz::gui::{self, rgb, theme, Canvas, Event, Icon, Rect, Rgb, Tween, Ui, Window};
use libquartz::prelude::*;
use libquartz::{audio, fs};

use imgcodec::Image;

libquartz::entry!(main);

type Settings = win::Settings;

const INIT_W: i32 = 900;
const INIT_H: i32 = 680;
const SIDE: i32 = 236;
const HEAD: i32 = 86;
const CONTENT_BG: Rgb = rgb(247, 247, 249);
const SEP: Rgb = rgb(234, 235, 239);
const SEG_BG: Rgb = rgb(236, 237, 241);
const WALL_PATH: &str = "home/.config/wallpaper.path";
/// A copy of the built-in wallpaper, for its thumbnail.
const DEFAULT_WALL: &str = "wallpapers/Misericordia.jpg";

/// "wallpapers/Salt-Creek-Falls.jpg" -> "Salt Creek Falls".
fn picture_name(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |(a, _)| a);
    stem.replace(['-', '_'], " ")
}

/// Draw a decoded picture cover-cropped into `tr` with rounded corners.
fn draw_thumb(c: &mut Canvas, tr: Rect, img: &Image, radius: i32, bg: Rgb) {
    let (tw, th) = (tr.w, tr.h);
    let scale = ((tw * 1000) / img.w.max(1)).max((th * 1000) / img.h.max(1));
    let (dw, dh) = (img.w * scale / 1000, img.h * scale / 1000);
    let clip = c.clip;
    let x0 = tr.x.max(clip.x);
    let y0 = tr.y.max(clip.y);
    let x1 = (tr.x + tr.w).min(clip.x + clip.w);
    let y1 = (tr.y + tr.h).min(clip.y + clip.h);
    if x1 > x0 && y1 > y0 {
        let stride = c.w;
        imgcodec::blit_scaled(c.px, stride, (x0, y0, x1 - x0, y1 - y0), img, (0, 0, img.w, img.h), tr.x + (tw - dw) / 2, tr.y + (th - dh) / 2, dw, dh, false);
    }
    c.round_corners(tr, radius, bg);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Appearance,
    Text,
    Display,
    Sound,
    Notifications,
    Desktop,
    Pointer,
    Keyboard,
    DateTime,
    Network,
    Access,
    Lock,
    Storage,
    Apps,
    About,
}

struct PageInfo {
    page: Page,
    name: &'static str,
    icon: Icon,
    tile: Rgb,
    blurb: &'static str,
    keywords: &'static str,
}

const PAGES: [PageInfo; 15] = [
    PageInfo { page: Page::Appearance, name: "Appearance", icon: Icon::Palette, tile: rgb(88, 104, 240), blurb: "Accent colour, wallpaper and glass", keywords: "accent colour color wallpaper background picture photo transparency glass theme" },
    PageInfo { page: Page::Text, name: "Text & Fonts", icon: Icon::TextAa, tile: rgb(96, 104, 118), blurb: "How big and how heavy text is", keywords: "font fonts text size bold typeface inter larger smaller" },
    PageInfo { page: Page::Display, name: "Display", icon: Icon::Monitor, tile: rgb(38, 146, 210), blurb: "Brightness, night light and screen", keywords: "brightness night light warm screen resolution display" },
    PageInfo { page: Page::Sound, name: "Sound", icon: Icon::Speaker, tile: rgb(232, 78, 96), blurb: "Volume, output and microphone", keywords: "sound volume mute output speaker microphone mic input audio test" },
    PageInfo { page: Page::Notifications, name: "Notifications", icon: Icon::Bell, tile: rgb(236, 96, 62), blurb: "Banners and Do Not Disturb", keywords: "notifications do not disturb dnd banners alerts quiet" },
    PageInfo { page: Page::Network, name: "Network", icon: Icon::Wifi, tile: rgb(10, 132, 255), blurb: "Wi-Fi, Bluetooth and wired", keywords: "network wifi wi-fi bluetooth internet ethernet tethering wireless" },
    PageInfo { page: Page::Desktop, name: "Desktop & Dock", icon: Icon::Desktop, tile: rgb(46, 166, 124), blurb: "Dock, top bar, motion and widgets", keywords: "desktop dock size magnification hover effect animations transitions motion top bar widgets" },
    PageInfo { page: Page::DateTime, name: "Date & Time", icon: Icon::Clock, tile: rgb(255, 149, 10), blurb: "Clock format and what the top bar shows", keywords: "date time clock 24-hour 12-hour seconds calendar" },
    PageInfo { page: Page::Pointer, name: "Mouse & Pointer", icon: Icon::Mouse, tile: rgb(122, 106, 226), blurb: "Pointer speed and style", keywords: "mouse pointer cursor speed touchpad style" },
    PageInfo { page: Page::Keyboard, name: "Keyboard & Trackpad", icon: Icon::Keyboard, tile: rgb(96, 104, 118), blurb: "Key repeat, tapping and scrolling", keywords: "keyboard key repeat trackpad touchpad tap click scrolling natural direction" },
    PageInfo { page: Page::Access, name: "Accessibility", icon: Icon::Eye, tile: rgb(24, 128, 220), blurb: "Motion, transparency, text and pointer", keywords: "accessibility reduce motion transparency contrast bold larger text pointer size" },
    PageInfo { page: Page::Lock, name: "Lock Screen", icon: Icon::Lock, tile: rgb(84, 92, 108), blurb: "Lock automatically when idle", keywords: "lock screen auto idle security notifications" },
    PageInfo { page: Page::Storage, name: "Storage", icon: Icon::Drives, tile: rgb(126, 136, 150), blurb: "What is using space in home/", keywords: "storage disk space files home usage" },
    PageInfo { page: Page::Apps, name: "Apps", icon: Icon::Grid, tile: rgb(24, 156, 186), blurb: "Programs running right now", keywords: "apps programs processes running memory cpu" },
    PageInfo { page: Page::About, name: "About", icon: Icon::Info, tile: rgb(108, 116, 130), blurb: "This computer and QuartzOS", keywords: "about version system processor cpu memory computer" },
];

/// Sidebar groups (indices into PAGES).
const GROUPS: [&[usize]; 5] = [&[0, 1, 2], &[3, 4, 5], &[6, 7, 8, 9], &[10, 11], &[12, 13, 14]];

/// Not a desktop setting: the Reduce motion switch (sends Animations, inverted).
const K_REDUCE_MOTION: u32 = 200;
const NSW: usize = 48;

const ACCENTS: [(u32, &str); 8] = [
    (0x0A84FF, "Blue"),
    (0x5E5CE6, "Indigo"),
    (0xAF52DE, "Purple"),
    (0xFF375F, "Pink"),
    (0xFF453A, "Red"),
    (0xFF950A, "Orange"),
    (0x30C788, "Green"),
    (0x5A6068, "Graphite"),
];

const CURSORS: [&str; 3] = ["Midnight", "Snow", "Accent"];
const AUTO_LOCK: [(u32, &str); 5] = [(0, "Never"), (1, "1 min"), (5, "5 min"), (15, "15 min"), (30, "30 min")];

enum Thumb {
    Pending,
    Ready(Image),
    Failed,
}

/// Something to do after the frame is drawn (needs the window).
enum Act {
    Set(u32, u32),
    Wallpaper(usize),
    BuiltinWallpaper,
    TestSound,
    TestNotification,
}

struct St {
    ui: Ui,
    /// Wi-Fi: the network waiting for its password, the password typed so far.
    wifi_sel: Option<String>,
    wifi_pass: String,
    wifi_show: bool,
    page: usize,
    hl: Tween,
    page_in: Tween,
    switches: [Tween; NSW],
    scroll: i32,
    content_h: i32,
    query: String,
    search_focus: bool,
    key: Option<u8>,
    /// Slider values while dragging: brightness, volume, warmth, speed.
    sl: [u32; 7],
    // wallpaper
    pics: Vec<String>,
    thumbs: Vec<Thumb>,
    scanned: bool,
    wall_path: String,
    wall_msg: Option<String>,
    /// Thumbnail of the built-in wallpaper (from its copy in wallpapers/).
    default_thumb: Thumb,
    // sound
    mic_on: bool,
    mic_buf: Vec<i16>,
    level: u32,
    // storage
    usage: Vec<(String, usize, Rgb)>,
    largest: Vec<(String, usize)>,
    used: usize,
    files: usize,
    // date & time being edited
    set_time: Option<libquartz::abi::DateTime>,
    time_msg: Option<String>,
    // apps
    procs_at: u64,
    procs: Vec<libquartz::abi::ProcInfo>,
}

/// Decode `path`, cover-fit it to the screen and write the desktop's
/// wallpaper file.
fn make_wallpaper(path: &str) -> Result<(), String> {
    let img = fs::read(path).map_err(|e| String::from(e.name())).and_then(|d| imgcodec::decode(&d).map_err(String::from))?;
    let disp = process::sys_info().display;
    let (dw, dh) = if disp != 0 { ((disp >> 16) as i32, (disp & 0xffff) as i32) } else { (1280, 800) };
    let rgb = cover_rgb(&img, dw, dh);
    let mut file = Vec::with_capacity(12 + rgb.len());
    file.extend_from_slice(b"QWP1");
    file.extend_from_slice(&(dw as u32).to_le_bytes());
    file.extend_from_slice(&(dh as u32).to_le_bytes());
    file.extend_from_slice(&rgb);
    let _ = fs::mkdir("home/.config");
    fs::write(win::WALLPAPER_FILE, &file).map_err(|e| String::from(e.name()))
}

fn main(args: Args) -> i32 {
    // started by the desktop at boot: rebuild the wallpaper file, no window
    if args.get(1) == Some("--apply-wallpaper") {
        let path = fs::read(WALL_PATH).map(|b| String::from_utf8_lossy(&b).trim().to_string()).unwrap_or_default();
        return match make_wallpaper(&path) {
            Ok(()) => 0,
            Err(e) => {
                process::debug_log(&format!("settings: wallpaper {path}: {e}\n"));
                1
            }
        };
    }
    let win = match Window::open("Settings", INIT_W as u32, INIT_H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("settings: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(700, 460);
    let s = win.settings;
    let wall_path = fs::read(WALL_PATH).map(|b| String::from_utf8_lossy(&b).trim().to_string()).unwrap_or_default();
    let mut st = St {
        ui: Ui::default(),
        page: 0,
        hl: Tween::new(0),
        page_in: Tween::new(1000),
        switches: [Tween::new(0); NSW],
        scroll: 0,
        content_h: 0,
        query: String::new(),
        search_focus: false,
        key: None,
        wifi_sel: None,
        wifi_pass: String::new(),
        wifi_show: false,
        sl: [0; 7],
        pics: Vec::new(),
        thumbs: Vec::new(),
        scanned: false,
        wall_path,
        wall_msg: None,
        default_thumb: Thumb::Pending,
        mic_on: false,
        mic_buf: vec![0i16; 4800],
        level: 0,
        usage: Vec::new(),
        largest: Vec::new(),
        used: 0,
        files: 0,
        set_time: None,
        time_msg: None,
        procs_at: 0,
        procs: Vec::new(),
    };
    sync_sliders(&mut st, &s);
    // `settings <page>` opens at that page (the desktop's menu uses it)
    if let Some(want) = args.get(1) {
        let want = want.to_lowercase();
        if let Some(i) = PAGES.iter().position(|p| p.name.to_lowercase().starts_with(&want)) {
            st.page = i;
        }
    }
    // switches start where the settings are (no animation on open)
    for k in (0..NSW as u32).chain([K_REDUCE_MOTION]) {
        st.switches[k as usize % NSW].jump(if switch_value(&s, k) { 1000 } else { 0 });
    }
    if let Some((_, r)) = sidebar(&st.query, 0).iter().find(|(i, _)| *i == st.page) {
        st.hl.jump(r.y);
    }
    let mut app = App { win, st };
    app.run()
}

struct App {
    win: Window,
    st: St,
}

fn sync_sliders(st: &mut St, s: &Settings) {
    st.sl = [
        (s.brightness.saturating_sub(30)) * 100 / 70,
        s.volume,
        s.night_warmth,
        (s.pointer_speed.clamp(40, 250) - 40) * 100 / 210,
        s.window_glass.min(100),
        s.blur.min(40) * 100 / 40,
        (s.cursor_size.clamp(100, 300) - 100) / 2,
    ];
}

/// Settings shown as switches, by `win::S_*` key.
fn switch_value(s: &Settings, key: u32) -> bool {
    match key {
        win::S_ANIMATIONS => s.animations,
        win::S_TRANSITIONS => s.transitions,
        win::S_BOLD_TEXT => s.bold_text,
        win::S_DND => s.dnd,
        win::S_BANNERS => s.banners,
        win::S_NIGHT => s.night,
        win::S_CLOCK_24H => s.clock_24h,
        win::S_REDUCE_TRANSPARENCY => s.reduce_transparency,
        win::S_MUTE => s.mute,
        win::S_BAR_HOVER => s.bar_hover == 1,
        win::S_NATURAL_SCROLL => s.natural_scroll != 0,
        win::S_TAP_CLICK => s.tap_click != 0,
        win::S_SHOW_SECONDS => s.show_seconds != 0,
        win::S_LOCK_NOTIFS => s.lock_notifs != 0,
        win::S_BAR_DATE => s.bar_date != 0,
        K_REDUCE_MOTION => !s.animations,
        _ => false,
    }
}

impl App {
    fn run(&mut self) -> i32 {
        loop {
            let st = &self.st;
            let moving = st.hl.moving() || st.page_in.moving() || st.switches.iter().any(|t| t.moving());
            let page = PAGES[st.page].page;
            let thumbs_due = page == Page::Appearance && st.thumbs.iter().any(|t| matches!(t, Thumb::Pending));
            let timeout = if moving || thumbs_due {
                16
            } else if page == Page::Sound && st.mic_on {
                60
            } else if page == Page::Apps || st.search_focus || st.wifi_sel.is_some() {
                500
            } else if page == Page::Network {
                1000
            } else {
                60_000
            };
            let ev = match self.win.wait(Some(timeout)) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Settings(s) => {
                    if !self.st.ui.down {
                        sync_sliders(&mut self.st, &s);
                    }
                }
                Event::Key(0x1b) if self.st.wifi_sel.is_some() => {
                    self.st.wifi_sel = None;
                    self.st.wifi_pass.clear();
                }
                Event::Key(k) if self.st.wifi_sel.is_some() && PAGES[self.st.page].page == Page::Network => {
                    match k {
                        0x08 | 0x7f => {
                            self.st.wifi_pass.pop();
                        }
                        b'\n' | b'\r' => {
                            if let Some(ssid) = self.st.wifi_sel.take() {
                                libquartz::net::wifi_connect(&ssid, &self.st.wifi_pass);
                            }
                            self.st.wifi_pass.clear();
                        }
                        0x20..=0x7e if self.st.wifi_pass.len() < 63 => self.st.wifi_pass.push(k as char),
                        _ => {}
                    }
                }
                Event::Key(0x1b) => {
                    if self.st.search_focus || !self.st.query.is_empty() {
                        self.st.query.clear();
                        self.st.search_focus = false;
                    }
                }
                Event::Key(k) => {
                    if self.st.search_focus {
                        self.st.key = Some(k);
                    } else if (0x20..0x7f).contains(&k) {
                        // typing anywhere starts a search
                        self.st.search_focus = true;
                        self.st.key = Some(k);
                    }
                }
                Event::Arrow(a) if !self.st.search_focus => {
                    let rows = sidebar(&self.st.query, 0);
                    if let Some(pos) = rows.iter().position(|(i, _)| *i == self.st.page) {
                        let n = match a {
                            b'A' if pos > 0 => Some(pos - 1),
                            b'B' if pos + 1 < rows.len() => Some(pos + 1),
                            _ => None,
                        };
                        if let Some(n) = n {
                            let p = rows[n].0;
                            self.go(p);
                        }
                    }
                }
                Event::Wheel(d) => {
                    self.st.scroll = (self.st.scroll + d * 48).max(0);
                }
                Event::Arrow(_) | Event::Tick | Event::Resized { .. } => {}
                e => self.st.ui.event(&e),
            }
            let anim = self.win.settings.animations;
            let st = &mut self.st;
            for t in [&mut st.hl, &mut st.page_in].into_iter().chain(st.switches.iter_mut()) {
                if anim {
                    t.step();
                } else {
                    t.jump(t.target);
                }
            }
            self.frame();
        }
    }

    fn go(&mut self, page: usize) {
        if page == self.st.page {
            return;
        }
        self.st.page = page;
        self.st.scroll = 0;
        if self.win.transitions() {
            self.st.page_in.jump(0);
            self.st.page_in.to(1000);
        }
        if PAGES[page].page == Page::Storage {
            scan_storage(&mut self.st);
        }
        if PAGES[page].page != Page::Sound {
            self.st.mic_on = false;
        }
    }

    fn frame(&mut self) {
        let s = self.win.settings;
        let mut acts: Vec<Act> = Vec::new();
        let mut goto = None;
        {
            let st = &mut self.st;
            let mut c = self.win.canvas();
            draw(st, &mut c, &s, &mut acts, &mut goto);
        }
        let hand = self.st.ui.hover_hand;
        self.st.ui.end_frame();
        self.st.key = None;
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.present();
        for a in acts {
            match a {
                Act::Set(k, v) => self.win.set_setting(k, v),
                Act::Wallpaper(i) => self.set_wallpaper(i),
                Act::BuiltinWallpaper => {
                    let _ = fs::delete(WALL_PATH);
                    self.st.wall_path.clear();
                    self.win.set_setting(win::S_WALLPAPER, 0);
                }
                Act::TestSound => play_test_sound(),
                Act::TestNotification => self.win.notify("Settings", "This is how notifications look."),
            }
        }
        if let Some(p) = goto {
            self.go(p);
        }
    }

    /// Decode picture `i`, fit it to the screen and hand it to the desktop.
    fn set_wallpaper(&mut self, i: usize) {
        let Some(path) = self.st.pics.get(i).cloned() else { return };
        self.st.wall_msg = Some(String::from("Setting wallpaper..."));
        self.frame_quiet();
        match make_wallpaper(&path) {
            Ok(()) => {
                let _ = fs::write(WALL_PATH, path.as_bytes());
                self.st.wall_path = path;
                self.st.wall_msg = None;
                self.win.set_setting(win::S_WALLPAPER, 1);
            }
            Err(e) => self.st.wall_msg = Some(format!("Could not use that picture: {e}")),
        }
    }

    /// Redraw now (to show a status message before slow work).
    fn frame_quiet(&mut self) {
        let s = self.win.settings;
        let (mut acts, mut goto) = (Vec::new(), None);
        {
            let st = &mut self.st;
            let mut c = self.win.canvas();
            draw(st, &mut c, &s, &mut acts, &mut goto);
        }
        self.win.present();
    }
}

// ------------------------------------------------------------------ drawing

/// Sidebar rows on screen: (page index, rect). `query` filters them.
fn sidebar(query: &str, _h: i32) -> Vec<(usize, Rect)> {
    let q = query.trim().to_lowercase();
    let mut out = Vec::new();
    let mut y = 100;
    for g in GROUPS {
        let mut any = false;
        for &i in g {
            let p = &PAGES[i];
            if !q.is_empty() && !p.name.to_lowercase().contains(&q) && !p.keywords.contains(q.as_str()) {
                continue;
            }
            out.push((i, Rect::new(12, y, SIDE - 24, 32)));
            y += 33;
            any = true;
        }
        if any && q.is_empty() {
            y += 10;
        }
    }
    out
}

fn draw(st: &mut St, c: &mut Canvas, s: &Settings, acts: &mut Vec<Act>, goto: &mut Option<usize>) {
    let (w, h) = (c.w, c.h);
    let accent = s.accent;
    c.clear(CONTENT_BG);

    // ---- sidebar
    c.fill(Rect::new(0, 0, SIDE, h), theme::SIDEBAR);
    c.fill(Rect::new(SIDE, 0, 1, h), theme::BORDER);
    c.text("Settings", 22, 20, 22, true, theme::INK);
    let sr = Rect::new(12, 56, SIDE - 24, 32);
    let ui = &mut st.ui;
    ui.region = None;
    if ui.clicked(sr) {
        st.search_focus = true;
    } else if ui.release_outside(sr) {
        st.search_focus = false;
    }
    c.round(sr, 9, if st.search_focus { theme::WHITE } else { SEG_BG });
    if st.search_focus {
        c.stroke(sr, 9, accent);
    }
    c.icon(Icon::Search, sr.x + 9, sr.y + 8, 16, theme::DIM);
    if st.search_focus {
        match st.key {
            Some(0x08) => {
                st.query.pop();
            }
            Some(b'\n') => {
                if let Some((i, _)) = sidebar(&st.query, h).first() {
                    *goto = Some(*i);
                }
                st.search_focus = false;
            }
            Some(k) if (0x20..0x7f).contains(&k) && st.query.len() < 40 => st.query.push(k as char),
            _ => {}
        }
    }
    let ty = sr.y + (sr.h - gui::line_height(14)) / 2;
    if st.query.is_empty() && !st.search_focus {
        c.text("Search", sr.x + 32, ty, 14, false, theme::DIM);
    } else {
        let end = c.text(&st.query, sr.x + 32, ty, 14, false, theme::INK);
        if st.search_focus && (process::clock_ms() / 500) % 2 == 0 {
            c.fill(Rect::new(end + 1, sr.y + 8, 2, sr.h - 16), accent);
        }
        if !st.query.is_empty() {
            let xr = Rect::new(sr.x + sr.w - 28, sr.y + 4, 24, 24);
            if ui.clicked(xr) {
                st.query.clear();
            }
            c.icon(Icon::XCircle, xr.x + 4, xr.y + 4, 16, theme::DIM);
        }
    }

    let rows = sidebar(&st.query, h);
    if let Some((_, r)) = rows.iter().find(|(i, _)| *i == st.page) {
        st.hl.to(r.y);
        c.round(Rect::new(r.x, st.hl.cur, r.w, r.h), 9, gui::blend(theme::SIDEBAR, accent, 170));
    }
    for (i, r) in &rows {
        let p = &PAGES[*i];
        let sel = *i == st.page;
        if !sel && ui.hovered(*r) {
            c.round_a(*r, 9, 0, 12);
        }
        if ui.clicked(*r) {
            *goto = Some(*i);
        }
        let tile = Rect::new(r.x + 8, r.y + 5, 24, 24);
        c.round(tile, 7, p.tile);
        c.icon(p.icon, tile.x + 4, tile.y + 4, 16, theme::WHITE);
        c.text(p.name, r.x + 42, r.y + (r.h - gui::line_height(14)) / 2, 14, sel, theme::INK);
    }
    if rows.is_empty() {
        c.text("No matching settings", 24, 108, 13, false, theme::DIM);
    }

    // ---- page
    let info = &PAGES[st.page];
    let avail = w - SIDE - 56;
    let cw = avail.min(680);
    let t = st.page_in.cur;
    let cx = SIDE + 28 + (avail - cw) / 2 + (1000 - t) * 24 / 1000;
    let view = Rect::new(SIDE + 1, HEAD, w - SIDE - 1, h - HEAD);
    let max_scroll = (st.content_h - view.h + 24).max(0);
    st.scroll = st.scroll.clamp(0, max_scroll);
    c.clip = view;
    ui.region = Some(view);
    let mut lay = Lay { x: cx, w: cw, y: HEAD + 4 - st.scroll };
    let top = lay.y;
    match info.page {
        Page::Appearance => page_appearance(st, c, &mut lay, s, acts),
        Page::Text => page_text(st, c, &mut lay, s, acts),
        Page::Display => page_display(st, c, &mut lay, s, acts),
        Page::Sound => page_sound(st, c, &mut lay, s, acts),
        Page::Notifications => page_notifications(st, c, &mut lay, s, acts),
        Page::Desktop => page_desktop(st, c, &mut lay, s, acts),
        Page::Pointer => page_pointer(st, c, &mut lay, s, acts),
        Page::Keyboard => page_keyboard(st, c, &mut lay, s, acts),
        Page::DateTime => page_datetime(st, c, &mut lay, s, acts),
        Page::Network => page_network(st, c, &mut lay, s),
        Page::Access => page_access(st, c, &mut lay, s, acts),
        Page::Lock => page_lock(st, c, &mut lay, s, acts),
        Page::Storage => page_storage(st, c, &mut lay, s, acts),
        Page::Apps => page_apps(st, c, &mut lay, s),
        Page::About => page_about(st, c, &mut lay, s),
    }
    st.content_h = lay.y - top;
    st.ui.region = None;
    c.clip = Rect::new(0, 0, w, h);

    // fixed page header
    c.fill(Rect::new(SIDE + 1, 0, w - SIDE - 1, HEAD), CONTENT_BG);
    if st.scroll > 0 {
        c.fill(Rect::new(SIDE + 1, HEAD - 1, w - SIDE - 1, 1), theme::BORDER);
    }
    let tile = Rect::new(cx, 26, 36, 36);
    c.round(tile, 10, info.tile);
    c.icon(info.icon, tile.x + 6, tile.y + 6, 24, theme::WHITE);
    c.text(info.name, cx + 50, 22, 22, true, theme::INK);
    c.text(info.blurb, cx + 50, 50, 13, false, theme::DIM);
    // scroll bar
    if max_scroll > 0 {
        let track = view.h - 16;
        let bar = (track * view.h / (st.content_h + 24)).max(30);
        let by = view.y + 8 + (track - bar) * st.scroll / max_scroll;
        c.round_a(Rect::new(w - 8, by, 4, bar), 2, 0, 60);
    }
}

/// Vertical layout cursor for a page.
struct Lay {
    x: i32,
    w: i32,
    y: i32,
}

impl Lay {
    fn heading(&mut self, c: &mut Canvas, t: &str) {
        self.y += 4;
        c.text(t, self.x + 4, self.y, 13, true, theme::SUBINK);
        self.y += 24;
    }

    fn note(&mut self, c: &mut Canvas, t: &str) {
        self.y -= 8;
        c.text(t, self.x + 4, self.y, 12, false, theme::DIM);
        self.y += 26;
    }

    /// A white card holding rows of the given heights, separated by
    /// hairlines. Returns the row rects.
    fn group(&mut self, c: &mut Canvas, rows: &[i32]) -> Vec<Rect> {
        let h: i32 = rows.iter().sum();
        let r = Rect::new(self.x, self.y, self.w, h);
        c.round(r, 12, theme::CARD);
        c.stroke(r, 12, theme::BORDER);
        let mut out = Vec::new();
        let mut y = self.y;
        for (i, rh) in rows.iter().enumerate() {
            if i > 0 {
                c.fill(Rect::new(self.x + 16, y, self.w - 16, 1), SEP);
            }
            out.push(Rect::new(self.x, y, self.w, *rh));
            y += rh;
        }
        self.y += h + 22;
        out
    }
}

/// Title (and optional line below it) at the left of a row.
fn label(c: &mut Canvas, r: Rect, title: &str, sub: Option<&str>) {
    let room = (r.w - 16 - 96).max(60);
    match sub {
        Some(sub) => {
            c.text(&gui::ellipsize(title, 14, false, room), r.x + 16, r.y + r.h / 2 - 18, 14, false, theme::INK);
            c.text(&gui::ellipsize(sub, 12, false, room), r.x + 16, r.y + r.h / 2 + 2, 12, false, theme::DIM);
        }
        None => {
            c.text(&gui::ellipsize(title, 14, false, room), r.x + 16, r.y + (r.h - gui::line_height(14)) / 2, 14, false, theme::INK);
        }
    }
}

/// Value text at the right of a row.
fn value(c: &mut Canvas, r: Rect, v: &str) {
    let w = gui::text_width(v, 14, false);
    c.text(v, r.x + r.w - 16 - w, r.y + (r.h - gui::line_height(14)) / 2, 14, false, theme::SUBINK);
}

/// A switch drawn at (x, y); `t` is its animated position 0..=1000.
fn switch(c: &mut Canvas, x: i32, y: i32, t: i32, accent: Rgb, enabled: bool) {
    let r = Rect::new(x, y, 46, 28);
    let col = gui::blend(theme::TRACK, accent, t);
    c.round(r, 14, if enabled { col } else { gui::blend(col, theme::CARD, 500) });
    let kx = x + 3 + 18 * t / 1000;
    c.shadow(Rect::new(kx, y + 3, 22, 22), 11);
    c.circle(kx + 11, y + 14, 11, theme::WHITE);
}

/// A row with a switch for setting `key`; the whole row is clickable.
fn switch_row(st: &mut St, c: &mut Canvas, r: Rect, title: &str, sub: Option<&str>, s: &Settings, key: u32, enabled: bool, acts: &mut Vec<Act>) {
    let on = switch_value(s, key);
    let tw = &mut st.switches[key as usize % NSW];
    tw.to(if on { 1000 } else { 0 });
    if enabled && st.ui.clicked(r) {
        if key == K_REDUCE_MOTION {
            acts.push(Act::Set(win::S_ANIMATIONS, on as u32));
        } else {
            acts.push(Act::Set(key, !on as u32));
        }
        tw.to(if on { 0 } else { 1000 });
    }
    label(c, r, title, sub);
    if !enabled {
        c.fill_a(Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2), theme::CARD, 120);
    }
    switch(c, r.x + r.w - 62, r.y + (r.h - 28) / 2, tw.cur, s.accent, enabled);
}

/// A segmented control; returns the option clicked (if it changed).
fn segmented(ui: &mut Ui, c: &mut Canvas, r: Rect, opts: &[&str], sel: usize) -> Option<usize> {
    c.round(r, 9, SEG_BG);
    let n = opts.len() as i32;
    let sw = (r.w - 4) / n;
    let mut out = None;
    for (i, o) in opts.iter().enumerate() {
        let cell = Rect::new(r.x + 2 + i as i32 * sw, r.y + 2, sw, r.h - 4);
        if i == sel {
            c.shadow(cell, 7);
            c.round(cell, 7, theme::WHITE);
        } else if ui.hovered(cell) {
            c.round_a(cell, 7, 0, 14);
        }
        c.text_centered(o, cell, 13, i == sel, if i == sel { theme::INK } else { theme::SUBINK });
        if ui.clicked(cell) && i != sel {
            out = Some(i);
        }
    }
    out
}

/// A slider row: icons at both ends, track in the middle.
fn slider_row(ui: &mut Ui, c: &mut Canvas, r: Rect, id: u32, v: &mut u32, lo: Icon, hi: Icon, accent: Rgb) -> bool {
    c.icon(lo, r.x + 16, r.y + (r.h - 18) / 2, 18, theme::DIM);
    c.icon(hi, r.x + r.w - 38, r.y + (r.h - 22) / 2, 22, theme::DIM);
    ui.slider(c, id, Rect::new(r.x + 50, r.y + r.h / 2 - 10, r.w - 104, 20), v, accent)
}

fn small_button(ui: &mut Ui, c: &mut Canvas, x: i32, y: i32, label: &str) -> bool {
    let w = gui::text_width(label, 13, true) + 28;
    let r = Rect::new(x - w, y, w, 30);
    let hov = ui.hovered(r);
    c.round(r, 8, if hov && ui.down { theme::PRESS } else if hov { theme::HOVER } else { SEG_BG });
    c.text_centered(label, r, 13, true, theme::INK);
    ui.clicked(r)
}

// ------------------------------------------------------------------- pages

fn page_appearance(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    lay.heading(c, "Accent colour");
    let r = lay.group(c, &[96])[0];
    let n = ACCENTS.len() as i32;
    let step = ((r.w - 40) / n).min(64);
    for (i, (col, name)) in ACCENTS.iter().enumerate() {
        let cx = r.x + 20 + step / 2 + i as i32 * step;
        let cy = r.y + 36;
        let hit = Rect::new(cx - 20, cy - 20, 40, 40);
        if *col == s.accent {
            c.circle(cx, cy, 19, *col);
            c.circle(cx, cy, 16, theme::WHITE);
        }
        c.circle(cx, cy, 14, *col);
        if st.ui.clicked(hit) && *col != s.accent {
            acts.push(Act::Set(win::S_ACCENT, *col));
        }
        let sel = *col == s.accent;
        if sel || st.ui.hovered(hit) {
            let tw = gui::text_width(name, 12, sel);
            c.text(name, cx - tw / 2, r.y + 66, 12, sel, if sel { theme::INK } else { theme::DIM });
        }
    }

    lay.heading(c, "Wallpaper");
    if !st.scanned {
        scan_pictures(st);
    }
    // decode one pending thumbnail per frame (the built-in one first)
    if matches!(st.default_thumb, Thumb::Pending) {
        st.default_thumb = match fs::read(DEFAULT_WALL).ok().and_then(|d| imgcodec::decode(&d).ok()) {
            Some(img) => Thumb::Ready(imgcodec::thumbnail(&img, 200)),
            None => Thumb::Failed,
        };
    } else if let Some(i) = st.thumbs.iter().position(|t| matches!(t, Thumb::Pending)) {
        st.thumbs[i] = match fs::read(&st.pics[i]).ok().and_then(|d| imgcodec::decode(&d).ok()) {
            Some(img) => Thumb::Ready(imgcodec::thumbnail(&img, 200)),
            None => Thumb::Failed,
        };
    }
    let (tw, th, gap) = (150, 94, 14);
    let cols = ((lay.w - 32 + gap) / (tw + gap)).max(1);
    let count = st.pics.len() as i32 + 1;
    let rows = (count + cols - 1) / cols;
    let gh = 16 + rows * (th + 30) + 4;
    let g = lay.group(c, &[gh])[0];
    let custom = s.wallpaper == 1;
    for k in 0..count {
        let (col, row) = (k % cols, k / cols);
        let tr = Rect::new(g.x + 16 + col * (tw + gap), g.y + 16 + row * (th + 30), tw, th);
        let sel = if k == 0 { !custom } else { custom && st.pics[(k - 1) as usize] == st.wall_path };
        if sel {
            c.round(Rect::new(tr.x - 3, tr.y - 3, tr.w + 6, tr.h + 6), 12, s.accent);
            c.round(Rect::new(tr.x - 1, tr.y - 1, tr.w + 2, tr.h + 2), 10, theme::WHITE);
        }
        let name;
        let thumb = if k == 0 { &st.default_thumb } else { &st.thumbs[(k - 1) as usize] };
        c.round(tr, 10, rgb(226, 228, 233));
        match thumb {
            Thumb::Ready(img) => draw_thumb(c, tr, img, 10, if sel { theme::WHITE } else { theme::CARD }),
            Thumb::Pending => c.icon(Icon::Hourglass, tr.x + (tw - 24) / 2, tr.y + (th - 24) / 2, 24, theme::DIM),
            Thumb::Failed => c.icon(Icon::Image, tr.x + (tw - 32) / 2, tr.y + (th - 32) / 2, 32, theme::DIM),
        }
        if st.ui.hovered(tr) && !sel {
            c.stroke(tr, 10, rgb(200, 204, 212));
        }
        if k == 0 {
            name = String::from("Misericordia (default)");
        } else {
            name = picture_name(&st.pics[(k - 1) as usize]);
        }
        let nm = gui::ellipsize(&name, 12, sel, tw);
        c.text(&nm, tr.x, tr.y + th + 8, 12, sel, if sel { theme::INK } else { theme::SUBINK });
        if st.ui.clicked(tr) && !sel {
            if k == 0 {
                acts.push(Act::BuiltinWallpaper);
            } else if matches!(st.thumbs[(k - 1) as usize], Thumb::Ready(_)) {
                acts.push(Act::Wallpaper((k - 1) as usize));
            }
        }
    }
    if let Some(m) = &st.wall_msg {
        let m = m.clone();
        lay.note(c, &m);
    } else if st.pics.is_empty() {
        lay.note(c, "Photos you take with Camera, or JPEG/BMP files in home/Pictures, show up here.");
    } else {
        lay.note(c, "Built-in photos from Unsplash. Your own pictures in home/ appear after them.");
    }

    lay.heading(c, "Glass");
    let rows = lay.group(c, &[56, 56, 56]);
    switch_row(st, c, rows[0], "Reduce transparency", Some("Solid panels and windows instead of frosted glass"), s, win::S_REDUCE_TRANSPARENCY, true, acts);
    let on = !s.reduce_transparency;
    let col = if on { s.accent } else { rgb(180, 182, 190) };
    for (k, (name, idx, key)) in [("Window glass", 4usize, win::S_WINDOW_GLASS), ("Blur strength", 5, win::S_BLUR)].iter().enumerate() {
        let r = rows[k + 1];
        c.text(name, r.x + 16, r.y + (r.h - gui::line_height(14)) / 2, 14, false, if on { theme::INK } else { theme::DIM });
        let mut v = st.sl[*idx];
        if st.ui.slider(c, 10 + k as u32, Rect::new(r.x + 150, r.y + r.h / 2 - 10, r.w - 210, 20), &mut v, col) && on {
            st.sl[*idx] = v;
            let val = if *key == win::S_BLUR { v * 40 / 100 } else { v };
            acts.push(Act::Set(*key, val));
        }
        let shown = if *key == win::S_BLUR { format!("{} px", v * 40 / 100) } else { format!("{v}%") };
        value(c, r, &shown);
    }
    lay.note(c, "Window glass lets the wallpaper show through app backgrounds.");
}

fn page_text(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    lay.heading(c, "Preview");
    let r = lay.group(c, &[150])[0];
    c.text("Aa", r.x + 20, r.y + 18, 28, true, s.accent);
    c.text("The quick brown fox jumps over the lazy dog.", r.x + 90, r.y + 22, 16, false, theme::INK);
    c.text("Body text in apps looks like this, and labels like this.", r.x + 90, r.y + 50, 14, false, theme::SUBINK);
    c.text("Small print and captions", r.x + 90, r.y + 74, 12, false, theme::DIM);
    c.fill(Rect::new(r.x + 16, r.y + 104, r.w - 32, 1), SEP);
    c.text("Headings", r.x + 20, r.y + 116, 18, true, theme::INK);
    let hw = gui::text_width("Headings", 18, true);
    c.text("0123456789", r.x + 36 + hw, r.y + 118, 16, false, theme::SUBINK);

    lay.heading(c, "Text");
    let rows = lay.group(c, &[60, 56]);
    label(c, rows[0], "Text size", Some("Every app follows this"));
    let seg = Rect::new(rows[0].x + rows[0].w - 336, rows[0].y + 14, 320, 32);
    if let Some(i) = segmented(&mut st.ui, c, seg, &["Small", "Default", "Large", "Larger"], s.text_size.min(3) as usize) {
        acts.push(Act::Set(win::S_TEXT_SIZE, i as u32));
    }
    switch_row(st, c, rows[1], "Bold text", Some("Heavier letters everywhere"), s, win::S_BOLD_TEXT, true, acts);

    lay.heading(c, "Typeface");
    let r = lay.group(c, &[56])[0];
    label(c, r, "System font", Some("Used for all interface text"));
    value(c, r, "Inter");
}

fn page_display(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    lay.heading(c, "Brightness");
    let r = lay.group(c, &[56])[0];
    let mut v = st.sl[0];
    if slider_row(&mut st.ui, c, r, 1, &mut v, Icon::SunDim, Icon::Sun, s.accent) {
        st.sl[0] = v;
        acts.push(Act::Set(win::S_BRIGHTNESS, 30 + v * 70 / 100));
    }
    lay.note(c, "Dims the picture in software; it does not change the backlight.");

    lay.heading(c, "Night Light");
    let rows = lay.group(c, &[56, 56]);
    switch_row(st, c, rows[0], "Night Light", Some("Warmer colours that are easier on the eyes"), s, win::S_NIGHT, true, acts);
    let mut v = st.sl[2];
    let r = rows[1];
    c.text("Warmth", r.x + 16, r.y + (r.h - gui::line_height(14)) / 2, 14, false, if s.night { theme::INK } else { theme::DIM });
    if st.ui.slider(c, 3, Rect::new(r.x + 110, r.y + r.h / 2 - 10, r.w - 140, 20), &mut v, if s.night { s.accent } else { rgb(180, 182, 190) }) {
        st.sl[2] = v;
        acts.push(Act::Set(win::S_NIGHT_WARMTH, v));
    }

    lay.heading(c, "Screen");
    let i = process::sys_info();
    let rows = lay.group(c, &[48, 48]);
    label(c, rows[0], "Resolution", None);
    let res = if i.display != 0 { format!("{} x {}", i.display >> 16, i.display & 0xffff) } else { String::from("Unknown") };
    value(c, rows[0], &res);
    label(c, rows[1], "Graphics", None);
    value(c, rows[1], "UEFI framebuffer, 32-bit colour");
    lay.note(c, "The resolution is chosen by the firmware at boot.");
}

fn page_sound(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    let ai = audio::info();
    let can_play = ai.flags & 1 != 0;
    let can_rec = ai.flags & 2 != 0;

    lay.heading(c, "Output");
    let rows = lay.group(c, &[56, 56, 56]);
    let mut v = st.sl[1];
    if slider_row(&mut st.ui, c, rows[0], 2, &mut v, Icon::SpeakerLow, Icon::Speaker, if s.mute { rgb(180, 182, 190) } else { s.accent }) {
        st.sl[1] = v;
        acts.push(Act::Set(win::S_VOLUME, v));
        if s.mute && v > 0 {
            acts.push(Act::Set(win::S_MUTE, 0));
        }
    }
    switch_row(st, c, rows[1], "Mute", None, s, win::S_MUTE, true, acts);
    let hw = process::hw_info();
    let dev_name = hw.lines().find_map(|l| l.strip_prefix("audio=")).filter(|n| *n != "none").map(String::from);
    let out_name = match (&dev_name, can_play) {
        (Some(n), true) => n.clone(),
        _ => String::from("No sound card was found"),
    };
    label(c, rows[2], "Output device", Some(out_name.as_str()));
    if can_play && small_button(&mut st.ui, c, rows[2].x + rows[2].w - 16, rows[2].y + 13, "Play test sound") {
        acts.push(Act::TestSound);
    }

    lay.heading(c, "Input");
    let rows = lay.group(c, &[56, 56]);
    label(c, rows[0], "Microphone", Some(if can_rec { "Headset jack (built-in mics need the DSP driver)" } else { "No microphone was found" }));
    if can_rec {
        let lbl = if st.mic_on { "Stop" } else { "Test microphone" };
        if small_button(&mut st.ui, c, rows[0].x + rows[0].w - 16, rows[0].y + 13, lbl) {
            st.mic_on = !st.mic_on;
            st.level = 0;
        }
    }
    if st.mic_on {
        // drain what was recorded and read the level
        let _ = audio::record(&mut st.mic_buf);
        st.level = (st.level * 2 + audio::level()) / 3;
    }
    let r = rows[1];
    c.text("Input level", r.x + 16, r.y + (r.h - gui::line_height(14)) / 2, 14, false, if st.mic_on { theme::INK } else { theme::DIM });
    let segs = 24;
    let (bx, bw) = (r.x + 130, r.w - 150);
    let sw = bw / segs;
    let lit = if st.mic_on { (st.level as i32 * segs / 700).min(segs) } else { 0 };
    for k in 0..segs {
        let col = if k < lit {
            if k >= segs - 4 { rgb(240, 90, 70) } else { s.accent }
        } else {
            theme::TRACK
        };
        c.round(Rect::new(bx + k * sw, r.y + 22, sw - 3, 12), 3, col);
    }

    // what the driver found: this is what to photograph if sound is silent
    let diag: Vec<String> = hw.lines().filter_map(|l| l.strip_prefix("audio_diag=")).map(String::from).collect();
    if !diag.is_empty() {
        lay.heading(c, "Details");
        let heights: Vec<i32> = diag.iter().map(|_| 30).collect();
        let rows = lay.group(c, &heights);
        for (k, l) in diag.iter().enumerate() {
            let r = rows[k];
            c.text(&gui::ellipsize(l, 12, false, r.w - 32), r.x + 16, r.y + 8, 12, false, theme::SUBINK);
        }
        lay.note(c, "The laptop's built-in microphones are digital and sit behind the Smart Sound DSP.");
    }
}

fn page_notifications(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    lay.heading(c, "Alerts");
    let rows = lay.group(c, &[56, 56]);
    switch_row(st, c, rows[0], "Do Not Disturb", Some("No banners or sounds; notifications still collect"), s, win::S_DND, true, acts);
    switch_row(st, c, rows[1], "Show banners", Some("A banner appears at the top right for a few seconds"), s, win::S_BANNERS, !s.dnd, acts);
    lay.heading(c, "Try it");
    let r = lay.group(c, &[56])[0];
    label(c, r, "Test notification", Some("Posts one from Settings"));
    if small_button(&mut st.ui, c, r.x + r.w - 16, r.y + 13, "Send") {
        acts.push(Act::TestNotification);
    }
}

fn page_desktop(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    lay.heading(c, "Launcher");
    let styles: [(&str, &str); 6] = [
        ("Dock", "Floating, bottom"),
        ("Edge Rail", "Left edge"),
        ("Edge Rail", "Right edge"),
        ("Dock", "Floating, top"),
        ("Workbench", "Bottom strip"),
        ("App Shelf", "One button"),
    ];
    let cols = if lay.w > 600 { 3 } else { 2 };
    let rows_n = (styles.len() as i32 + cols - 1) / cols;
    let g = lay.group(c, &[rows_n * 96 + 16])[0];
    let cw = (g.w - 32 - (cols - 1) * 12) / cols;
    for (i, (name, sub)) in styles.iter().enumerate() {
        let (col, row) = (i as i32 % cols, i as i32 / cols);
        let b = Rect::new(g.x + 16 + col * (cw + 12), g.y + 16 + row * 96, cw, 84);
        let sel = s.launcher == i as u32;
        c.round(b, 12, if sel { gui::blend(theme::CARD, s.accent, 110) } else if st.ui.hovered(b) { theme::HOVER } else { CONTENT_BG });
        c.stroke(b, 12, if sel { s.accent } else { theme::BORDER });
        // a tiny screen with the launcher drawn where it goes
        let m = Rect::new(b.x + 12, b.y + 14, 72, 48);
        c.round(m, 6, rgb(206, 214, 226));
        let bar = match i {
            1 => Rect::new(m.x, m.y + 8, 8, m.h - 16),
            2 => Rect::new(m.x + m.w - 8, m.y + 8, 8, m.h - 16),
            3 => Rect::new(m.x + 14, m.y + 4, m.w - 28, 7),
            4 => Rect::new(m.x, m.y + m.h - 8, m.w, 8),
            5 => Rect::new(m.x + 4, m.y + m.h - 12, 8, 8),
            _ => Rect::new(m.x + 14, m.y + m.h - 11, m.w - 28, 7),
        };
        c.round(bar, 3, if sel { s.accent } else { rgb(90, 96, 110) });
        c.text(name, b.x + 96, b.y + 22, 14, sel, theme::INK);
        c.text(sub, b.x + 96, b.y + 44, 12, false, theme::DIM);
        if st.ui.clicked(b) && !sel {
            acts.push(Act::Set(win::S_LAUNCHER, i as u32));
        }
    }

    lay.heading(c, "Opening windows");
    let r = lay.group(c, &[60])[0];
    label(c, r, "Animation", None);
    let seg = Rect::new(r.x + r.w - 396, r.y + 14, 380, 32);
    if let Some(i) = segmented(&mut st.ui, c, seg, &["Shape Morph", "Spatial Expansion", "Fluid Unfold"], s.open_anim.min(2) as usize) {
        acts.push(Act::Set(win::S_OPEN_ANIM, i as u32));
    }
    lay.note(c, "The window's frame animates first; its content fades in at the end.");

    lay.heading(c, "Minimizing");
    let r = lay.group(c, &[60])[0];
    label(c, r, "Effect", None);
    let seg = Rect::new(r.x + r.w - 236, r.y + 14, 220, 32);
    if let Some(i) = segmented(&mut st.ui, c, seg, &["Genie", "Scale"], s.min_effect.min(1) as usize) {
        acts.push(Act::Set(win::S_MIN_EFFECT, i as u32));
    }

    lay.heading(c, "Dock hover effect");
    let r = lay.group(c, &[60])[0];
    let seg = Rect::new(r.x + 16, r.y + 14, r.w - 32, 32);
    if let Some(i) = segmented(&mut st.ui, c, seg, &["Magnify", "Lift", "Wave", "Spotlight", "None"], s.dock_hover.min(4) as usize) {
        acts.push(Act::Set(win::S_DOCK_HOVER, i as u32));
    }
    lay.note(c, match s.dock_hover {
        0 => "Icons grow smoothly near the pointer and make room for each other.",
        1 => "The icon under the pointer rises out of the dock with a soft light.",
        2 => "A gentle wave follows the pointer; nothing moves sideways.",
        3 => "The icon under the pointer comes forward, the others step back.",
        _ => "Icons stay still.",
    });

    lay.heading(c, "Top bar");
    let rows = lay.group(c, &[60, 56]);
    let r = rows[0];
    label(c, r, "Style", None);
    let seg = Rect::new(r.x + r.w - 276, r.y + 14, 260, 32);
    if let Some(i) = segmented(&mut st.ui, c, seg, &["Full width", "Floating"], s.topbar.min(1) as usize) {
        acts.push(Act::Set(win::S_TOPBAR, i as u32));
    }
    switch_row(st, c, rows[1], "Hover animation", Some("Highlights grow under the pointer, the mark magnifies"), s, win::S_BAR_HOVER, s.animations, acts);

    lay.heading(c, "Dock size");
    let r = lay.group(c, &[60])[0];
    label(c, r, "Icon size", None);
    let seg = Rect::new(r.x + r.w - 276, r.y + 14, 260, 32);
    if let Some(i) = segmented(&mut st.ui, c, seg, &["Small", "Medium", "Large"], s.dock_size.min(2) as usize) {
        acts.push(Act::Set(win::S_DOCK_SIZE, i as u32));
    }

    lay.heading(c, "Motion");
    let rows = lay.group(c, &[56, 56]);
    switch_row(st, c, rows[0], "Animations", Some("Windows, panels and controls move smoothly"), s, win::S_ANIMATIONS, true, acts);
    switch_row(st, c, rows[1], "Shared-element transitions", Some("Icons grow into windows and fly between views"), s, win::S_TRANSITIONS, s.animations, acts);

    lay.heading(c, "Widgets");
    let r = lay.group(c, &[56])[0];
    label(c, r, "Desktop widgets", Some("Add, move and remove widgets on the desktop"));
    if small_button(&mut st.ui, c, r.x + r.w - 16, r.y + 13, "Edit widgets") {
        acts.push(Act::Set(win::S_EDIT_WIDGETS, 1));
    }

    lay.heading(c, "Keyboard shortcuts");
    let keys = [
        ("Windows key", "Open or close the app launcher"),
        ("Win + L", "Lock the screen"),
        ("Win + D", "Show the desktop (minimize everything)"),
        ("Win + E", "Files"),
        ("Win + I", "Settings"),
        ("Win + T", "Terminal"),
        ("Win + M", "Task Manager"),
        ("Win + A / Win + N", "Control Centre / notifications"),
        ("Esc", "Close menus, panels and the launcher"),
    ];
    let heights: Vec<i32> = keys.iter().map(|_| 40).collect();
    let rows = lay.group(c, &heights);
    for (k, (a, b)) in keys.iter().enumerate() {
        let r = rows[k];
        let kw = gui::text_width(a, 13, true) + 18;
        let kr = Rect::new(r.x + 16, r.y + 8, kw, 24);
        c.round(kr, 6, SEG_BG);
        c.text_centered(a, kr, 13, true, theme::INK);
        c.text(b, r.x + 32 + kw.max(150), r.y + (r.h - gui::line_height(14)) / 2, 14, false, theme::SUBINK);
    }
}

fn page_pointer(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    lay.heading(c, "Speed");
    let r = lay.group(c, &[56])[0];
    let mut v = st.sl[3];
    c.text("Slow", r.x + 16, r.y + (r.h - gui::line_height(12)) / 2, 12, false, theme::DIM);
    c.text("Fast", r.x + r.w - 46, r.y + (r.h - gui::line_height(12)) / 2, 12, false, theme::DIM);
    if st.ui.slider(c, 4, Rect::new(r.x + 60, r.y + r.h / 2 - 10, r.w - 124, 20), &mut v, s.accent) {
        st.sl[3] = v;
        acts.push(Act::Set(win::S_POINTER_SPEED, 40 + v * 210 / 100));
    }
    lay.note(c, "For mice and touchpads. Tablets and touch screens follow your finger exactly.");

    lay.heading(c, "Pointer size");
    let r = lay.group(c, &[56])[0];
    let mut v = st.sl[6];
    c.icon(Icon::Cursor, r.x + 16, r.y + 20, 16, theme::DIM);
    c.icon(Icon::Cursor, r.x + r.w - 44, r.y + 12, 32, theme::DIM);
    if st.ui.slider(c, 12, Rect::new(r.x + 50, r.y + r.h / 2 - 10, r.w - 110, 20), &mut v, s.accent) {
        st.sl[6] = v;
        acts.push(Act::Set(win::S_CURSOR_SIZE, 100 + v * 2));
    }

    lay.heading(c, "Pointer style");
    let r = lay.group(c, &[150])[0];
    let bw = ((r.w - 32 - 24) / 3).min(150);
    for (i, name) in CURSORS.iter().enumerate() {
        let b = Rect::new(r.x + 16 + i as i32 * (bw + 12), r.y + 16, bw, 118);
        let sel = s.cursor_theme == i as u32;
        c.round(b, 12, if sel { gui::blend(theme::CARD, s.accent, 110) } else if st.ui.hovered(b) { theme::HOVER } else { CONTENT_BG });
        c.stroke(b, 12, if sel { s.accent } else { theme::BORDER });
        let (fill, edge) = match i {
            1 => (theme::WHITE, rgb(24, 24, 28)),
            2 => (s.accent, theme::WHITE),
            _ => (rgb(18, 18, 22), theme::WHITE),
        };
        for (ox, oy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
            c.icon(Icon::Cursor, b.x + (bw - 40) / 2 + ox, b.y + 20 + oy, 40, edge);
        }
        c.icon(Icon::Cursor, b.x + (bw - 40) / 2, b.y + 20, 40, fill);
        let tw = gui::text_width(name, 13, sel);
        c.text(name, b.x + (b.w - tw) / 2, b.y + 84, 13, sel, theme::INK);
        if st.ui.clicked(b) && !sel {
            acts.push(Act::Set(win::S_CURSOR_THEME, i as u32));
        }
    }
}

fn page_keyboard(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    lay.heading(c, "Keyboard");
    let r = lay.group(c, &[60])[0];
    label(c, r, "Key repeat", Some("How fast a held key repeats"));
    let seg = Rect::new(r.x + r.w - 296, r.y + 14, 280, 32);
    if let Some(i) = segmented(&mut st.ui, c, seg, &["Slow", "Normal", "Fast"], s.key_repeat.min(2) as usize) {
        acts.push(Act::Set(win::S_KEY_REPEAT, i as u32));
    }
    lay.note(c, "Applies to the built-in keyboard and to USB keyboards.");

    lay.heading(c, "Trackpad");
    let rows = lay.group(c, &[56, 56]);
    switch_row(st, c, rows[0], "Tap to click", Some("A light tap clicks; two fingers right-click"), s, win::S_TAP_CLICK, true, acts);
    switch_row(st, c, rows[1], "Natural scrolling", Some("Content follows your fingers"), s, win::S_NATURAL_SCROLL, true, acts);
    lay.note(c, "Pointer speed is under Mouse & Pointer.");
}

fn page_datetime(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    lay.heading(c, "Now");
    let r = lay.group(c, &[92])[0];
    let t = process::time_now();
    let (h, m, sec) = (t.hour, t.min, t.sec);
    let clock = if s.clock_24h {
        format!("{:02}:{:02}:{:02}", h, m, sec)
    } else {
        format!("{}:{:02}:{:02} {}", if h % 12 == 0 { 12 } else { h % 12 }, m, sec, if h < 12 { "AM" } else { "PM" })
    };
    c.text(&clock, r.x + 18, r.y + 16, 28, true, theme::INK);
    c.text(&format!("{:04}-{:02}-{:02}", t.year, t.month, t.day), r.x + 18, r.y + 56, 13, false, theme::DIM);

    lay.heading(c, "Format");
    let rows = lay.group(c, &[56, 56, 56]);
    switch_row(st, c, rows[0], "24-hour time", Some("Off shows 1:30 PM instead of 13:30"), s, win::S_CLOCK_24H, true, acts);
    switch_row(st, c, rows[1], "Show seconds", Some("In the top bar clock"), s, win::S_SHOW_SECONDS, true, acts);
    switch_row(st, c, rows[2], "Show the date", Some("Weekday and date next to the time in the top bar"), s, win::S_BAR_DATE, s.topbar == 0, acts);
    lay.heading(c, "Set date and time");
    let r = lay.group(c, &[110])[0];
    if st.set_time.is_none() {
        st.set_time = Some(process::time_now());
    }
    let mut t = st.set_time.unwrap();
    let fields: [(&str, i32, i32, i32); 5] = [("Day", t.day as i32, 1, 31), ("Month", t.month as i32, 1, 12), ("Year", t.year as i32, 2000, 2099), ("Hour", t.hour as i32, 0, 23), ("Minute", t.min as i32, 0, 59)];
    let fw = (r.w - 32 - 4 * 10) / 5;
    for (k, (name, v, lo, hi)) in fields.iter().enumerate() {
        let x = r.x + 16 + k as i32 * (fw + 10);
        c.text(name, x, r.y + 12, 12, false, theme::DIM);
        let box_r = Rect::new(x, r.y + 32, fw, 36);
        c.round(box_r, 9, SEG_BG);
        let minus = Rect::new(box_r.x, box_r.y, 28, 36);
        let plus = Rect::new(box_r.x + box_r.w - 28, box_r.y, 28, 36);
        c.icon(Icon::Minus, minus.x + 6, minus.y + 10, 16, theme::SUBINK);
        c.icon(Icon::Plus, plus.x + 6, plus.y + 10, 16, theme::SUBINK);
        c.text_centered(&format!("{v:02}"), box_r, 15, true, theme::INK);
        let mut nv = *v;
        if st.ui.clicked(minus) {
            nv = if *v <= *lo { *hi } else { v - 1 };
        }
        if st.ui.clicked(plus) {
            nv = if *v >= *hi { *lo } else { v + 1 };
        }
        if nv != *v {
            match k {
                0 => t.day = nv as u8,
                1 => t.month = nv as u8,
                2 => t.year = nv as u16,
                3 => t.hour = nv as u8,
                _ => t.min = nv as u8,
            }
            t.sec = 0;
        }
    }
    st.set_time = Some(t);
    if small_button(&mut st.ui, c, r.x + r.w - 16, r.y + 76, "Set clock") {
        st.time_msg = Some(match process::set_time(&t) {
            Ok(()) => String::from("The clock is set."),
            Err(_) => String::from("That date is not valid."),
        });
        st.set_time = None;
    }
    if small_button(&mut st.ui, c, r.x + r.w - 130, r.y + 76, "Now") {
        st.set_time = None;
    }
    let m = st.time_msg.clone().unwrap_or_else(|| String::from("Only the clock's own registers are written, never the BIOS settings next to them."));
    lay.note(c, &m);
}

fn page_network(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings) {
    // connections the network stack has (USB tethering, Ethernet)
    let info = libquartz::net::info();
    let ifs: Vec<Vec<String>> = info.lines().filter_map(|l| l.strip_prefix("if=")).map(|v| v.split('|').map(String::from).collect::<Vec<String>>()).filter(|f| f.len() >= 9).collect();
    lay.heading(c, "Connections");
    if ifs.is_empty() {
        let r = lay.group(c, &[76])[0];
        c.icon(Icon::Globe, r.x + 16, r.y + 26, 24, theme::DIM);
        c.text("Not connected", r.x + 52, r.y + 16, 14, true, theme::INK);
        c.text("Plug in your phone and turn on USB tethering, or use an Ethernet cable", r.x + 52, r.y + 40, 12, false, theme::DIM);
    } else {
        for f in &ifs {
            let online = f[6] == "connected";
            let rows = lay.group(c, &[64, 40, 40, 40]);
            let r = rows[0];
            let kind = if f[0].starts_with("usb") { "USB tethering (phone)" } else { "Ethernet" };
            c.circle(r.x + 28, r.y + 32, 16, if online { s.accent } else { theme::TRACK });
            c.icon(Icon::Globe, r.x + 18, r.y + 22, 20, theme::WHITE);
            c.text(kind, r.x + 56, r.y + 14, 14, true, theme::INK);
            c.text(if online { "Connected to the internet" } else { "Getting an address..." }, r.x + 56, r.y + 36, 12, false, if online { rgb(48, 160, 90) } else { theme::DIM });
            for (k, (name, v)) in [("IP address", &f[2]), ("Router", &f[4]), ("DNS", &f[5])].iter().enumerate() {
                label(c, rows[k + 1], name, None);
                value(c, rows[k + 1], v);
            }
        }
    }
    page_wifi(st, c, lay, s);
    lay.note(c, "In the Terminal: wifi, net, ping, host and get (downloads to home/Downloads).");
}

fn page_wifi(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings) {
    use libquartz::net;
    lay.heading(c, "Wi-Fi");
    let Some((state, card, ssid, detail)) = net::wifi_state() else {
        let r = lay.group(c, &[64])[0];
        c.icon(Icon::Wifi, r.x + 16, r.y + 20, 24, theme::DIM);
        c.text("No Wi-Fi card found", r.x + 52, r.y + 22, 14, false, theme::INK);
        return;
    };
    let r = lay.group(c, &[68])[0];
    let on = state == "connected";
    c.circle(r.x + 30, r.y + 34, 17, if on { s.accent } else { theme::TRACK });
    c.icon(Icon::Wifi, r.x + 19, r.y + 23, 22, theme::WHITE);
    let title = match state.as_str() {
        "connected" => ssid.clone(),
        "connecting" => format!("Joining {ssid}..."),
        "scanning" => String::from("Looking for networks..."),
        "starting" => String::from("Starting Wi-Fi..."),
        "error" => String::from("Wi-Fi problem"),
        "off" => String::from("Wi-Fi is off"),
        _ => String::from("Not connected"),
    };
    let sub = if detail.is_empty() { card.clone() } else { detail.clone() };
    let room = r.w - 64 - 230;
    c.text(&gui::ellipsize(&title, 14, true, room), r.x + 60, r.y + 14, 14, true, theme::INK);
    c.text(&gui::ellipsize(&sub, 12, false, room), r.x + 60, r.y + 38, 12, false, if state == "error" { rgb(214, 64, 52) } else { theme::DIM });
    let by = r.y + 19;
    if on && small_button(&mut st.ui, c, r.x + r.w - 16, by, "Disconnect") {
        net::wifi_disconnect();
    }
    let sx = if on { r.x + r.w - 16 - gui::text_width("Disconnect", 13, true) - 40 } else { r.x + r.w - 16 };
    if state != "scanning" && state != "starting" && small_button(&mut st.ui, c, sx, by, if state == "off" { "Turn on" } else { "Scan" }) {
        net::wifi_scan();
    }

    // password entry for the chosen network
    if let Some(sel) = st.wifi_sel.clone() {
        lay.heading(c, &format!("Password for {sel}"));
        let r = lay.group(c, &[56])[0];
        let field = Rect::new(r.x + 12, r.y + 10, r.w - 24 - 180, 36);
        c.round(field, 9, theme::WHITE);
        c.stroke(field, 9, s.accent);
        let shown: String = if st.wifi_show { st.wifi_pass.clone() } else { "\u{2022}".repeat(st.wifi_pass.chars().count()) };
        let tw = c.text(&shown, field.x + 12, field.y + 9, 14, false, theme::INK);
        if (process::clock_ms() / 500) % 2 == 0 {
            c.fill(Rect::new(field.x + 12 + tw + 1, field.y + 8, 2, 20), s.accent);
        }
        if st.wifi_pass.is_empty() {
            c.text("Type the password, then press Enter", field.x + 16, field.y + 9, 14, false, theme::DIM);
        }
        let bx = r.x + r.w - 12;
        if small_button(&mut st.ui, c, bx, r.y + 13, "Join") {
            net::wifi_connect(&sel, &st.wifi_pass);
            st.wifi_sel = None;
            st.wifi_pass.clear();
        }
        let cx = bx - gui::text_width("Join", 13, true) - 38;
        if small_button(&mut st.ui, c, cx, r.y + 13, if st.wifi_show { "Hide" } else { "Show" }) {
            st.wifi_show = !st.wifi_show;
        }
        lay.note(c, "Esc cancels. The network is remembered and joined again after a restart.");
    }

    let nets = net::wifi_networks();
    lay.heading(c, "Networks");
    if nets.is_empty() {
        let r = lay.group(c, &[52])[0];
        let t = if state == "scanning" || state == "starting" { "Searching..." } else { "No networks found yet. Press Scan." };
        c.text(t, r.x + 16, r.y + 17, 14, false, theme::DIM);
        return;
    }
    let mut seen: Vec<String> = Vec::new();
    let list: Vec<&net::WifiNet> = nets
        .iter()
        .filter(|n| {
            if seen.contains(&n.ssid) {
                false
            } else {
                seen.push(n.ssid.clone());
                true
            }
        })
        .take(20)
        .collect();
    let heights: Vec<i32> = list.iter().map(|_| 48).collect();
    let rows = lay.group(c, &heights);
    for (n, r) in list.iter().zip(rows.iter()) {
        let r = *r;
        let current = on && n.ssid == ssid;
        if st.ui.hovered(r) {
            c.round_a(Rect::new(r.x + 4, r.y + 3, r.w - 8, r.h - 6), 8, 0, 10);
        }
        // signal bars
        let bars = net::wifi_bars(n.signal) as i32;
        for k in 0..4 {
            let h = 5 + k * 4;
            let col = if k < bars { theme::INK } else { theme::TRACK };
            c.round(Rect::new(r.x + 16 + k * 6, r.y + 32 - h, 4, h), 2, col);
        }
        c.text(&gui::ellipsize(&n.ssid, 14, current, r.w - 220), r.x + 52, r.y + 15, 14, current, theme::INK);
        let tag = match n.security.as_str() {
            "open" => String::from("Open"),
            "WPA2" => String::from("Secured"),
            "WPA3" => String::from("WPA3 (not supported yet)"),
            _ => String::from("Not supported yet"),
        };
        let tag = if current { String::from("Connected") } else { tag };
        let tw = gui::text_width(&tag, 12, false);
        c.text(&tag, r.x + r.w - 16 - tw, r.y + 17, 12, false, if current { rgb(48, 160, 90) } else { theme::DIM });
        if !current && st.ui.clicked(r) {
            match n.security.as_str() {
                "open" => net::wifi_connect(&n.ssid, ""),
                "WPA2" => {
                    st.wifi_sel = Some(n.ssid.clone());
                    st.wifi_pass.clear();
                }
                _ => {}
            }
        }
    }
}

fn page_access(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    lay.heading(c, "Vision");
    let rows = lay.group(c, &[56, 56, 60]);
    switch_row(st, c, rows[0], "Reduce transparency", Some("Solid panels and windows instead of glass"), s, win::S_REDUCE_TRANSPARENCY, true, acts);
    switch_row(st, c, rows[1], "Bold text", Some("Heavier text everywhere"), s, win::S_BOLD_TEXT, true, acts);
    let r = rows[2];
    label(c, r, "Text size", None);
    let seg = Rect::new(r.x + r.w - 316, r.y + 14, 300, 32);
    if let Some(i) = segmented(&mut st.ui, c, seg, &["Small", "Default", "Large", "Larger"], s.text_size.min(3) as usize) {
        acts.push(Act::Set(win::S_TEXT_SIZE, i as u32));
    }

    lay.heading(c, "Motion");
    let r = lay.group(c, &[56])[0];
    switch_row(st, c, r, "Reduce motion", Some("No sliding, growing or genie; things just appear"), s, K_REDUCE_MOTION, true, acts);

    lay.heading(c, "Pointer");
    let r = lay.group(c, &[56])[0];
    let mut v = st.sl[6];
    c.icon(Icon::Cursor, r.x + 16, r.y + 20, 16, theme::DIM);
    c.icon(Icon::Cursor, r.x + r.w - 44, r.y + 12, 32, theme::DIM);
    if st.ui.slider(c, 14, Rect::new(r.x + 50, r.y + r.h / 2 - 10, r.w - 110, 20), &mut v, s.accent) {
        st.sl[6] = v;
        acts.push(Act::Set(win::S_CURSOR_SIZE, 100 + v * 2));
    }
}

fn page_lock(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, acts: &mut Vec<Act>) {
    lay.heading(c, "Automatic lock");
    let r = lay.group(c, &[60])[0];
    label(c, r, "Lock after", None);
    let opts: Vec<&str> = AUTO_LOCK.iter().map(|(_, n)| *n).collect();
    let sel = AUTO_LOCK.iter().position(|(m, _)| *m == s.auto_lock).unwrap_or(0);
    let seg = Rect::new(r.x + r.w - 376, r.y + 14, 360, 32);
    if let Some(i) = segmented(&mut st.ui, c, seg, &opts, sel) {
        acts.push(Act::Set(win::S_AUTO_LOCK, AUTO_LOCK[i].0));
    }
    lay.note(c, "Counted from the last time you used the keyboard or mouse.");

    lay.heading(c, "On the lock screen");
    let r = lay.group(c, &[56])[0];
    switch_row(st, c, r, "Show notifications", Some("The newest three appear under the clock"), s, win::S_LOCK_NOTIFS, true, acts);

    lay.heading(c, "Welcome");
    let r = lay.group(c, &[56])[0];
    label(c, r, "First-start welcome", Some("Your name, a colour, and the QuartzOS letters"));
    if small_button(&mut st.ui, c, r.x + r.w - 16, r.y + 13, "Show again") {
        acts.push(Act::Set(win::S_ONBOARD, 1));
    }

    lay.heading(c, "Now");
    let r = lay.group(c, &[56])[0];
    label(c, r, "Lock the screen", Some("Your apps keep running"));
    if small_button(&mut st.ui, c, r.x + r.w - 16, r.y + 13, "Lock now") {
        acts.push(Act::Set(win::S_LOCK_NOW, 1));
    }
}

fn page_storage(st: &mut St, c: &mut Canvas, lay: &mut Lay, s: &Settings, _acts: &mut Vec<Act>) {
    let cap = libquartz::abi::HOME_CAPACITY;
    lay.heading(c, "home/");
    let r = lay.group(c, &[118])[0];
    c.text(&size_str(st.used), r.x + 18, r.y + 16, 22, true, theme::INK);
    let uw = gui::text_width(&size_str(st.used), 22, true);
    c.text(&format!("used of {}  -  {} files", size_str(cap), st.files), r.x + 26 + uw, r.y + 22, 13, false, theme::DIM);
    let bar = Rect::new(r.x + 18, r.y + 56, r.w - 36, 14);
    c.round(bar, 7, theme::TRACK);
    let mut x = bar.x;
    for (_, bytes, col) in &st.usage {
        let w = ((*bytes as u64 * bar.w as u64) / cap as u64) as i32;
        if w > 0 {
            c.fill(Rect::new(x, bar.y, w.max(2), bar.h), *col);
            x += w.max(2);
        }
    }
    // keep the bar's rounded ends
    c.stroke(bar, 7, theme::CARD);
    let mut lx = r.x + 18;
    for (name, bytes, col) in &st.usage {
        c.circle(lx + 5, r.y + 94, 5, *col);
        let t = format!("{name}  {}", size_str(*bytes));
        let e = c.text(&t, lx + 16, r.y + 86, 12, false, theme::SUBINK);
        lx = e + 18;
    }
    if st.usage.is_empty() {
        c.text("Nothing stored yet", r.x + 18, r.y + 86, 12, false, theme::DIM);
    }
    if small_button(&mut st.ui, c, r.x + r.w - 16, r.y + 12, "Refresh") {
        scan_storage(st);
    }
    let _ = s;

    if !st.largest.is_empty() {
        lay.heading(c, "Largest files");
        let heights: Vec<i32> = st.largest.iter().map(|_| 44).collect();
        let rows = lay.group(c, &heights);
        for (k, (p, bytes)) in st.largest.iter().enumerate() {
            let r = rows[k];
            let shown = p.strip_prefix("home/").unwrap_or(p);
            let t = gui::ellipsize(shown, 14, false, r.w - 140);
            c.text(&t, r.x + 16, r.y + (r.h - gui::line_height(14)) / 2, 14, false, theme::INK);
            value(c, r, &size_str(*bytes));
        }
    }
    lay.note(c, "Files in home/ are saved to the data disk when the computer has one.");
}

fn page_apps(st: &mut St, c: &mut Canvas, lay: &mut Lay, _s: &Settings) {
    let now = process::clock_ms();
    if now.wrapping_sub(st.procs_at) > 1000 || st.procs.is_empty() {
        st.procs = process::proc_list();
        st.procs_at = now;
    }
    let live: Vec<&libquartz::abi::ProcInfo> = st.procs.iter().filter(|p| p.state != pstate::EXITED).collect();
    lay.heading(c, &format!("{} running", live.len()));
    let mut heights = vec![36];
    heights.extend(live.iter().map(|_| 44));
    let rows = lay.group(c, &heights);
    let hz = process::sys_info().tick_hz.max(1) as u64;
    let r0 = rows[0];
    let cols = [16, r0.w * 46 / 100, r0.w * 64 / 100, r0.w * 82 / 100];
    for (i, h) in ["Name", "State", "CPU time", "Memory"].iter().enumerate() {
        c.text(h, r0.x + cols[i], r0.y + 11, 12, true, theme::DIM);
    }
    for (k, p) in live.iter().enumerate() {
        let r = rows[k + 1];
        let st_name = match p.state {
            pstate::RUNNING => "Running",
            pstate::READY => "Ready",
            pstate::BLOCKED => "Waiting",
            pstate::SLEEPING => "Sleeping",
            _ => "Exited",
        };
        let ty = r.y + (r.h - gui::line_height(14)) / 2;
        c.text(p.name_str(), r.x + cols[0], ty, 14, true, theme::INK);
        c.text(&format!("pid {}", p.pid), r.x + cols[0] + gui::text_width(p.name_str(), 14, true) + 10, ty + 1, 12, false, theme::DIM);
        c.text(st_name, r.x + cols[1], ty, 14, false, theme::SUBINK);
        let ms = p.cpu_ticks * 1000 / hz;
        let cpu = if ms >= 1000 { format!("{}.{} s", ms / 1000, (ms % 1000) / 100) } else { format!("{ms} ms") };
        c.text(&cpu, r.x + cols[2], ty, 14, false, theme::SUBINK);
        c.text(&size_str(p.mem_pages as usize * 4096), r.x + cols[3], ty, 14, false, theme::SUBINK);
    }
}

fn page_about(_st: &mut St, c: &mut Canvas, lay: &mut Lay, _s: &Settings) {
    let i = process::sys_info();
    let hw: Vec<(String, String)> = process::hw_info().lines().filter_map(|l| l.split_once('=')).map(|(a, b)| (String::from(a), String::from(b))).collect();
    let get = |k: &str| hw.iter().find(|(a, _)| a == k).map_or(String::new(), |(_, b)| b.clone());
    let all = |k: &str| -> Vec<String> { hw.iter().filter(|(a, _)| a == k).map(|(_, b)| b.clone()).collect() };
    let up = i.uptime_ms / 1000;

    // this computer
    let model = format!("{} {}", get("vendor"), get("product"));
    let model = model.trim().to_string();
    let r = lay.group(c, &[96])[0];
    c.round(Rect::new(r.x + 18, r.y + 18, 60, 60), 16, rgb(88, 104, 240));
    c.icon(Icon::Desktop, r.x + 32, r.y + 32, 32, theme::WHITE);
    c.text(if model.is_empty() { "This computer" } else { &model }, r.x + 96, r.y + 24, 18, true, theme::INK);
    c.text(&format!("QuartzOS 0.5  -  ABI v{}  -  x86-64 UEFI", i.abi_version), r.x + 96, r.y + 52, 13, false, theme::DIM);

    lay.heading(c, "Hardware");
    let brand = get("cpu_brand");
    let cpu = if brand.is_empty() { get("cpu") } else { brand };
    let dimms = all("dimm");
    let installed: u64 = dimms.iter().filter_map(|d| d.split('|').next()?.parse::<u64>().ok()).sum::<u64>() << 20;
    let first: Vec<String> = dimms.first().map_or(Vec::new(), |d| d.split('|').map(String::from).collect());
    let mem = if installed > 0 {
        let ty = first.get(1).cloned().unwrap_or_default();
        let sp = first.get(2).filter(|s| s.as_str() != "0").map_or(String::new(), |s| format!(" {s} MT/s"));
        format!("{} {ty}{sp} ({} usable)", size_str(installed as usize), size_str(i.mem_total as usize))
    } else {
        format!("{} usable", size_str(i.mem_total as usize))
    };
    let gpu = all("gpu").first().map_or(String::from("-"), |g| {
        let f: Vec<&str> = g.split('|').collect();
        format!("{} ({})", f.first().copied().unwrap_or(""), f.get(2).copied().unwrap_or(""))
    });
    let disks: Vec<String> = all("disk")
        .iter()
        .map(|d| {
            let f: Vec<&str> = d.split('|').collect();
            let b: usize = f.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
            if b > 0 { format!("{} {}", f.get(1).copied().unwrap_or(""), size_str(b)) } else { String::from(f.get(1).copied().unwrap_or("")) }
        })
        .collect();
    let rows_v = [
        ("Processor", format!("{cpu}  ({} logical)", i.cores)),
        ("Memory", mem),
        ("Graphics", gpu),
        ("Display", get("display")),
        ("Storage", if disks.is_empty() { String::from("-") } else { disks.join(", ") }),
        ("Sound", get("audio")),
        ("Camera", get("camera")),
        ("Touch input", get("touch")),
        ("Firmware", get("bios")),
    ];
    let heights: Vec<i32> = rows_v.iter().map(|_| 46).collect();
    let rows = lay.group(c, &heights);
    for (k, (a, b)) in rows_v.iter().enumerate() {
        label(c, rows[k], a, None);
        let v = gui::ellipsize(if b.is_empty() { "-" } else { b }, 14, false, rows[k].w - 180);
        value(c, rows[k], &v);
    }

    lay.heading(c, "Software");
    let soft = [
        ("Version", format!("QuartzOS 0.5 (ABI v{})", i.abi_version)),
        ("Kernel", String::from("QuartzOS kernel, Rust, preemptive SMP")),
        ("Bootloader", String::from("QuartzOS UEFI loader")),
        ("Uptime", format!("{}h {:02}m {:02}s", up / 3600, (up / 60) % 60, up % 60)),
        ("Processes", format!("{}", i.process_count)),
        ("Kernel heap", format!("{} of {}", size_str(i.kernel_heap_used as usize), size_str(i.kernel_heap_total as usize))),
        ("Licence", String::from("Own code; fonts OFL, photos Unsplash")),
    ];
    let heights: Vec<i32> = soft.iter().map(|_| 46).collect();
    let rows = lay.group(c, &heights);
    for (k, (a, b)) in soft.iter().enumerate() {
        label(c, rows[k], a, None);
        value(c, rows[k], b);
    }
    lay.note(c, "Built from scratch in Rust: its own bootloader, kernel, drivers and apps.");
}

// ------------------------------------------------------------------ helpers

fn size_str(b: usize) -> String {
    if b >= 1 << 30 {
        format!("{}.{} GB", b >> 30, ((b & ((1 << 30) - 1)) * 10) >> 30)
    } else if b >= 1 << 20 {
        format!("{}.{} MB", b >> 20, ((b & 0xfffff) * 10) >> 20)
    } else if b >= 1024 {
        format!("{} KB", b.div_ceil(1024))
    } else {
        format!("{b} B")
    }
}

/// Every picture under home/ (newest camera shots first, then by name).
fn scan_pictures(st: &mut St) {
    st.scanned = true;
    let all = fs::list();
    let mut pics: Vec<String> = all.iter().filter(|p| p.starts_with("wallpapers/") && *p != DEFAULT_WALL && imgcodec::is_image_name(p)).cloned().collect();
    pics.sort();
    let mut mine: Vec<String> = all
        .into_iter()
        .filter(|p| p.starts_with("home/") && !p.ends_with('/') && !p.starts_with("home/.config") && imgcodec::is_image_name(p))
        .collect();
    mine.sort_by(|a, b| b.cmp(a));
    mine.truncate(24);
    pics.extend(mine);
    st.thumbs = pics.iter().map(|_| Thumb::Pending).collect();
    st.pics = pics;
}

/// Space used under home/, by top-level folder.
fn scan_storage(st: &mut St) {
    let palette = [rgb(88, 104, 240), rgb(46, 166, 124), rgb(236, 96, 62), rgb(175, 82, 222), rgb(38, 146, 210), rgb(140, 146, 158)];
    let mut groups: Vec<(String, usize)> = Vec::new();
    let mut files: Vec<(String, usize)> = Vec::new();
    let mut used = 0;
    for p in fs::list() {
        let Some(rest) = p.strip_prefix("home/") else { continue };
        if p.ends_with('/') || rest.is_empty() {
            continue;
        }
        let size = fs::size(&p).unwrap_or(0);
        used += size;
        let top = match rest.split_once('/') {
            Some((".config", _)) => "Settings",
            Some((d, _)) => d,
            None => "Other",
        };
        match groups.iter_mut().find(|(n, _)| n == top) {
            Some(g) => g.1 += size,
            None => groups.push((String::from(top), size)),
        }
        files.push((p.clone(), size));
    }
    groups.sort_by(|a, b| b.1.cmp(&a.1));
    // at most five named groups; the rest is "Other"
    if groups.len() > 5 {
        let rest: usize = groups[5..].iter().map(|g| g.1).sum();
        groups.truncate(5);
        match groups.iter_mut().find(|(n, _)| n == "Other") {
            Some(g) => g.1 += rest,
            None => groups.push((String::from("Other"), rest)),
        }
    }
    st.usage = groups.into_iter().enumerate().map(|(i, (n, b))| (n, b, palette[i % palette.len()])).collect();
    files.sort_by(|a, b| b.1.cmp(&a.1));
    st.files = files.len();
    files.truncate(5);
    st.largest = files;
    st.used = used;
}

/// Scale `img` to cover `dw` x `dh` (centre crop), bilinear, as RGB bytes.
fn cover_rgb(img: &Image, dw: i32, dh: i32) -> Vec<u8> {
    let mut out = vec![0u8; (dw * dh * 3) as usize];
    if img.w <= 0 || img.h <= 0 {
        return out;
    }
    // scale in 1/1024: source px per destination px
    let s = ((img.w as i64 * 1024) / dw as i64).min((img.h as i64 * 1024) / dh as i64).max(1);
    let ox = (img.w as i64 * 1024 - s * dw as i64) / 2;
    let oy = (img.h as i64 * 1024 - s * dh as i64) / 2;
    let px = |x: i32, y: i32| img.px[(y.clamp(0, img.h - 1) * img.w + x.clamp(0, img.w - 1)) as usize];
    for y in 0..dh {
        let sy = oy + y as i64 * s + s / 2 - 512;
        let (y0, fy) = ((sy >> 10) as i32, (sy & 1023) as u32);
        for x in 0..dw {
            let sx = ox + x as i64 * s + s / 2 - 512;
            let (x0, fx) = ((sx >> 10) as i32, (sx & 1023) as u32);
            let (a, b, c, d) = (px(x0, y0), px(x0 + 1, y0), px(x0, y0 + 1), px(x0 + 1, y0 + 1));
            let o = ((y * dw + x) * 3) as usize;
            for (k, sh) in [16u32, 8, 0].iter().enumerate() {
                let ch = |p: u32| (p >> sh) & 255;
                let top = ch(a) * (1024 - fx) + ch(b) * fx;
                let bot = ch(c) * (1024 - fx) + ch(d) * fx;
                out[o + k] = ((top as u64 * (1024 - fy) as u64 + bot as u64 * fy as u64) >> 20) as u8;
            }
        }
    }
    out
}

/// sin(2*pi*phase/65536) * 32767, integer only (Bhaskara I approximation).
fn isin(phase: u32) -> i32 {
    let p = phase & 0xffff;
    let (u, sign) = if p < 0x8000 { (p as i64, 1) } else { ((p - 0x8000) as i64, -1) };
    let q = u * (32768 - u) >> 15; // u(1-u), 0..8192
    let v = 16 * q * 32767 / (5 * 32768 - 4 * q);
    (v as i32) * sign
}

/// Two soft rising notes (~0.45 s).
fn play_test_sound() {
    let rate = audio::RATE as usize;
    let mut out: Vec<i16> = Vec::new();
    for (freq, ms) in [(659u32, 170usize), (988, 260)] {
        let n = rate * ms / 1000;
        let step = (freq as u64 * 65536 / rate as u64) as u32;
        let mut ph = 0u32;
        for i in 0..n {
            // quick attack, smooth decay
            let env = if i < 240 { i as i32 * 1000 / 240 } else { ((n - i) as i32 * 1000 / (n - 240) as i32).max(0) };
            let v = (isin(ph) * env / 1000 / 2) as i16;
            out.push(v);
            out.push(v);
            ph = ph.wrapping_add(step);
        }
    }
    let _ = audio::play(&out);
}
