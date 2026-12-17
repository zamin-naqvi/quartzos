//! QuartzOS desktop shell.
//!
//! Its own look: a photographic wallpaper, Inter UI text, real Phosphor icons,
//! floating frosted "pills" instead of a menu bar, a frosted dock, an animated
//! App Library, a Control Center for Wi-Fi/Bluetooth/brightness, spring window
//! animations (open/close/minimize/maximize) and click ripples. Hosts real apps:
//! Terminal, Files, Monitor, Settings, About, Calculator, Clock.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};


use boot_protocol::Framebuffer;

use alloc::sync::Arc;
use quartz_abi::win;

use crate::cursor;
use crate::gfx::Canvas;
use crate::icon::{self, Icon};
use crate::ipc::{Endpoint, Object, Port, RecvError, Shm};
use crate::terminal::{Sys, Terminal};
use crate::{apic, assets, font, kbd, mouse, pmm, rtc, sched};

type Rgb = (u8, u8, u8);

const INK: Rgb = (28, 28, 32);
const SUBINK: Rgb = (92, 94, 102);
const DIM: Rgb = (132, 134, 142);
const WIN_BODY: Rgb = (250, 250, 252);
const SIDEBAR: Rgb = (243, 244, 247);
const HEADER: Rgb = (236, 237, 241);
const BORDER: Rgb = (208, 210, 217);
const FROST: Rgb = (250, 250, 253);
const WHITE: Rgb = (255, 255, 255);
const TERM_BG: Rgb = (24, 25, 30);

const SWATCHES: [Rgb; 6] = [
    (10, 132, 255),
    (48, 199, 136),
    (255, 149, 10),
    (255, 55, 95),
    (175, 82, 222),
    (90, 96, 104),
];

// baked font sizes
const F_SMALL: i32 = 13;
const F_MENU: i32 = 14;
const F_BODY: i32 = 16;
const F_HEAD: i32 = 18;
const F_BIG: i32 = 22;
const F_CLOCK: i32 = 64;

const NAPPS: usize = 13;
const TITLE_H: i32 = 38;
const NOTIF_W: i32 = 348;
const CC_W: i32 = 320;
const CC_H: i32 = 356;
/// Desktop preferences file (kept on the data disk with the rest of home/).
const PREFS: &str = "home/.config/desktop.conf";

const APP_NAMES: [&str; NAPPS] = ["Terminal", "Files", "Monitor", "Settings", "About", "Calculator", "Clock", "Notes", "Calendar", "Paint", "Camera", "Photos", "Music"];

/// Apps that are separate user-space programs. Launching one spawns the
/// program, which opens its own window over the window protocol. The built-in
/// window with the same id (if any) is only a fallback if the program can't
/// start.
const PROGRAMS: [(usize, &str); 11] = [
    (1, "bin/files"),
    (2, "bin/monitor"),
    (3, "bin/settings"),
    (5, "bin/calculator"),
    (6, "bin/clock"),
    (7, "bin/notes"),
    (8, "bin/calendar"),
    (9, "bin/paint"),
    (10, "bin/camera"),
    (11, "bin/photos"),
    (12, "bin/music"),
];

fn program_of(app: usize) -> Option<&'static str> {
    PROGRAMS.iter().find(|(a, _)| *a == app).map(|(_, p)| *p)
}

/// Map an app to its Papirus `APP_ICONS` index (About uses the logo → None).
fn app_icon(app: usize) -> Option<usize> {
    match app {
        0 => Some(0),
        1 => Some(1),
        2 => Some(2),
        3 => Some(3),
        5 => Some(4),
        6 => Some(5),
        7 => Some(6),
        8 => Some(7),
        9 => Some(8),
        10 => Some(9),
        11 => Some(10),
        12 => Some(11),
        _ => None,
    }
}

// which apps sit in the dock, left-to-right
const DOCK: [usize; 12] = [0, 1, 11, 10, 12, 7, 8, 9, 5, 6, 2, 3];

/// A window owned by a user-space program (window protocol client).
struct ExtWin {
    client: u64,
    id: u32,
    shm: Arc<Shm>,
    bw: u32,
    bh: u32,
    title: String,
    cursor: u32,
    /// The launcher app this window belongs to (for the dock and transitions).
    app: Option<usize>,
    /// Sent `LIMITS`: may be resized/maximized down to this content size.
    resizable: bool,
    min_w: u32,
    min_h: u32,
    /// Content size last asked for with `RESIZED`, and when.
    want: (u32, u32),
    asked_at: u64,
}

/// An edge drag in progress: window, edges (1 left, 2 right, 4 top,
/// 8 bottom), pointer and window rect at the start.
#[derive(Clone, Copy)]
struct Resize {
    app: usize,
    edges: u8,
    mx: i32,
    my: i32,
    rect: (i32, i32, i32, i32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuAct {
    Launch(usize),
    Minimize(usize),
    Maximize(usize),
    Close(usize),
    QuitApp(usize),
    Lock,
    EditWidgets,
    WidgetSize(usize),
    WidgetNext(usize),
    WidgetRemove(usize),
}

/// A right-click menu.
struct Menu {
    x: i32,
    y: i32,
    w: i32,
    items: Vec<(String, Option<MenuAct>)>, // None = separator
}

const MENU_ROW: i32 = 30;
const MENU_SEP: i32 = 9;
const EDGE: i32 = 6;
const CORNER: i32 = 16;

struct Client {
    cid: u64,
    ep: Arc<Endpoint>,
    pid: u64,
}

fn wmsg(words: &[u32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(words.len() * 4);
    for w in words {
        v.extend_from_slice(&w.to_le_bytes());
    }
    v
}

const SETTINGS_CATS: [&str; 6] = ["Appearance", "Display", "Sound", "Network", "System", "About"];
const FILE_VIEWS: [&str; 3] = ["All files", "Programs", "Documents"];
const CALC_KEYS: [&str; 20] = [
    "C", "+/-", "%", "/", "7", "8", "9", "x", "4", "5", "6", "-", "1", "2", "3", "+", "0", ".", "=", "",
];



#[derive(Clone, Copy)]
struct Win {
    open: bool,
    min: bool,
    maxed: bool,
    closing: bool,
    nx: i32,
    ny: i32,
    nw: i32,
    nh: i32,
    ax: f32,
    ay: f32,
    aw: f32,
    ah: f32,
}

impl Win {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Win {
            open: false,
            min: false,
            maxed: false,
            closing: false,
            nx: x,
            ny: y,
            nw: w,
            nh: h,
            ax: (x + w / 2) as f32,
            ay: (y + h / 2) as f32,
            aw: 0.0,
            ah: 0.0,
        }
    }
    fn rect(&self) -> (i32, i32, i32, i32) {
        (self.ax as i32, self.ay as i32, self.aw as i32, self.ah as i32)
    }
}

struct Notif {
    title: String,
    body: String,
}

struct Shell {
    w: i32,
    h: i32,
    sys: Sys,
    /// `wins[0..NAPPS]` are the built-in apps; later slots hold windows of
    /// user-space programs, with their details in `ext`.
    wins: Vec<Win>,
    ext: Vec<Option<ExtWin>>,
    port: Option<Arc<Port>>,
    clients: Vec<Client>,
    next_cid: u64,
    /// Programs the desktop started: (pid, app).
    launches: Vec<(u64, usize)>,
    /// Shared-element transition source for the next window of `app`:
    /// (app, x, y, w, h, time).
    pending_src: Option<(usize, f32, f32, f32, f32, u64)>,
    transitions: bool,
    cursor_theme: u32,
    cursor_shape: cursor::Shape,
    cursors: Vec<cursor::Sprite>,
    prev_down: bool,
    capture: Option<usize>,
    hover_ext: Option<usize>,
    last_mouse: (i32, i32),
    settings_sent: Option<win::Settings>,
    last_reap: u64,
    z: Vec<usize>,
    drag: Option<(usize, i32, i32)>,
    resize: Option<Resize>,
    menu: Option<Menu>,
    /// Last title-bar click (window, time) for double-click.
    title_click: (usize, u64),
    widgets: crate::widgets::Widgets,
    /// memfs change counter the widgets last drew
    widget_data: u64,
    term: Terminal,
    notifs: Vec<Notif>,
    notif_open: bool,
    notif_pos: f32,
    cc_open: bool,
    /// Do Not Disturb: notifications go to the centre without a banner.
    dnd: bool,
    /// Power button pressed once (1 shut down, 2 restart) and when; a second
    /// press within 4 s confirms.
    power_arm: Option<(u8, u64)>,
    /// Confirmed power action and when (the farewell frame is drawn first).
    power_go: Option<(u8, u64)>,
    /// Preferences as last written to `home/.config/desktop.conf`.
    prefs_saved: Option<(win::Settings, bool)>,
    cc_pos: f32,
    lib_open: bool,
    lib_pos: f32,
    accent: Rgb,
    set_cat: usize,
    files_view: usize,
    mon_refresh: u64,
    animations: bool,
    wifi: bool,
    bt: bool,
    airplane: bool,
    brightness: f32,
    volume: f32,
    calc_display: String,
    calc_acc: f64,
    calc_op: Option<char>,
    calc_fresh: bool,
    ripples: Vec<(i32, i32, u64)>,
    last_toast_at: u64,
    locked: bool,
    clock: String,
    date: String,
    last_rtc_s: u64,
    mute: bool,
    bg: Vec<u32>,
    blur: Vec<u32>,
    dirty: bool,
    last_tick: u64,
    blink: bool,
    hover_sig: u64,
    cursor_prev: Option<(i32, i32)>,
    /// Shape changed: redraw the pointer even if it didn't move.
    cursor_force: bool,
    mx: i32,
    my: i32,
}

pub fn run(fb: &Framebuffer, cores: usize, total_mib: u64) -> ! {
    let mut cv = Canvas::new(fb);
    let (w, h) = (cv.width() as i32, cv.height() as i32);
    mouse::set_bounds(w, h);

    let mut shell = Shell::new(w, h, Sys { cores, total_mib });
    let (bg, blur) = cv.wallpaper_layers(assets::WALL_RGB, assets::WALL_W, assets::WALL_H);
    shell.bg = bg;
    shell.blur = blur;
    shell.load_prefs();
    shell.widgets.load();
    shell.build_cursor();
    shell.notify("Welcome to QuartzOS", "your desktop is ready");
    shell.notify("System", &format!("{cores} cores - {total_mib} MiB"));

    // Damage-driven loop: only recomposite the UI when something actually
    // changed; always do the cheap cursor repaint. This keeps the pointer smooth
    // and the desktop idle-quiet without any GPU.
    let (mut perf_t0, mut perf_frames, mut perf_ms, mut perf_loops) = (apic::now_ms(), 0u64, 0u64, 0u64);
    loop {
        let now = apic::now_ms();
        perf_loops += 1;
        if now.wrapping_sub(perf_t0) >= 3000 {
            crate::serial_println!(
                "[perf] {} loops/3s, {} redraws, avg redraw {} ms",
                perf_loops,
                perf_frames,
                if perf_frames > 0 { perf_ms / perf_frames } else { 0 }
            );
            perf_t0 = now;
            perf_frames = 0;
            perf_ms = 0;
            perf_loops = 0;
        }
        shell.update(now);
        if shell.dirty {
            let t = apic::now_ms();
            shell.draw(&mut cv, now);
            cv.present_diff();
            perf_ms += apic::now_ms() - t;
            perf_frames += 1;
            // the diff may have painted over the cursor's old spot; clean it,
            // then force a fresh cursor draw
            if let Some((ox, oy)) = shell.cursor_prev {
                cv.present_region(ox, oy, cursor::SIZE as i32, cursor::SIZE as i32);
            }
            shell.dirty = false;
            shell.cursor_prev = None;
        }
        shell.present_cursor(&mut cv);
        if let Some((action, at)) = shell.power_go {
            if now.wrapping_sub(at) >= 300 && !shell.dirty {
                if action == 2 {
                    crate::power::restart();
                }
                crate::power::shutdown();
                // still here: no working power-off method
                shell.power_go = None;
                shell.notify("Shut Down", "this machine could not be powered off; it is safe to turn it off now");
                shell.dirty = true;
            }
        }
        // Sleep until the next timer tick (4 ms). The CPU goes to user
        // processes in the meantime, or halts in the idle thread.
        sched::sleep_ms(4);
    }
}

impl Shell {
    fn new(w: i32, h: i32, sys: Sys) -> Self {
        let cx = w / 2;
        let mut wins = vec![
            Win::new(cx - 360, 96, 700, 440),
            Win::new(cx - 320, 120, 640, 420),
            Win::new(cx - 270, 110, 540, 400),
            Win::new(cx - 300, 100, 600, 430),
            Win::new(cx - 230, 120, 460, 360),
            Win::new(cx - 170, 130, 340, 470),
            Win::new(cx - 210, 120, 420, 420),
            Win::new(cx - 210, 120, 420, 420), // Notes: program only
            Win::new(cx - 210, 120, 420, 420), // Calendar: program only
            Win::new(cx - 210, 120, 420, 420), // Paint: program only
            Win::new(cx - 210, 120, 420, 420), // Camera: program only
            Win::new(cx - 210, 120, 420, 420), // Photos: program only
            Win::new(cx - 210, 120, 420, 420), // Music: program only
        ];
        let port = match Port::create(win::PORT) {
            Ok(p) => Some(p),
            Err(e) => {
                crate::serial_println!("desktop: cannot register {}: {:?}", win::PORT, e);
                None
            }
        };
        // terminal opens on boot
        wins[0].open = true;
        wins[0].aw = wins[0].nw as f32;
        wins[0].ah = wins[0].nh as f32;
        wins[0].ax = wins[0].nx as f32;
        wins[0].ay = wins[0].ny as f32;

        Shell {
            w,
            h,
            sys,
            ext: (0..NAPPS).map(|_| None).collect(),
            wins,
            port,
            clients: Vec::new(),
            next_cid: 1,
            launches: Vec::new(),
            pending_src: None,
            transitions: true,
            cursor_theme: 0,
            cursor_shape: cursor::Shape::Arrow,
            cursors: Vec::new(),
            prev_down: false,
            capture: None,
            hover_ext: None,
            last_mouse: (0, 0),
            settings_sent: None,
            last_reap: 0,
            z: vec![0],
            drag: None,
            resize: None,
            menu: None,
            title_click: (usize::MAX, 0),
            widgets: crate::widgets::Widgets::new(),
            widget_data: 0,
            term: Terminal::new(),
            notifs: Vec::new(),
            notif_open: false,
            notif_pos: 0.0,
            cc_open: false,
            dnd: false,
            power_arm: None,
            power_go: None,
            prefs_saved: None,
            cc_pos: 0.0,
            lib_open: false,
            lib_pos: 0.0,
            accent: SWATCHES[0],
            set_cat: 0,
            files_view: 0,
            mon_refresh: 0,
            animations: true,
            wifi: true,
            bt: true,
            airplane: false,
            brightness: 1.0,
            volume: 0.7,
            calc_display: "0".to_string(),
            calc_acc: 0.0,
            calc_op: None,
            calc_fresh: true,
            ripples: Vec::new(),
            last_toast_at: 0,
            locked: true,
            clock: "--:--".to_string(),
            date: String::new(),
            last_rtc_s: u64::MAX,
            mute: false,
            bg: Vec::new(),
            blur: Vec::new(),
            dirty: true,
            last_tick: 0,
            blink: false,
            hover_sig: 0,
            cursor_prev: None,
            cursor_force: false,
            mx: w / 2,
            my: h / 2,
        }
    }

    /// Render the pointer sprites (arrow, hand, text) for the current theme.
    /// Moving the mouse then only blits a sprite — no full-screen repaint.
    fn build_cursor(&mut self) {
        let a = self.accent;
        self.cursors = cursor::SHAPES
            .iter()
            .map(|&s| cursor::build(s, self.cursor_theme, a))
            .collect();
        self.cursor_prev = None;
    }

    fn sprite(&self) -> &cursor::Sprite {
        let i = self.cursor_shape.index();
        &self.cursors[i]
    }

    /// Repaint only the cursor: restore clean UI where it was, then blit it at the
    /// new position. Runs every loop; costs ~a few hundred pixels.
    fn present_cursor(&mut self, cv: &mut Canvas) {
        let s = cursor::SIZE as i32;
        let hot = self.sprite().hot;
        let nx = self.mx - hot.0;
        let ny = self.my - hot.1;
        if let Some((ox, oy)) = self.cursor_prev {
            if ox == nx && oy == ny && !self.cursor_force {
                return;
            }
            cv.present_region(ox, oy, s, s);
        }
        self.cursor_force = false;
        let spr = &self.cursors[self.cursor_shape.index()];
        cv.present_overlay(nx, ny, &spr.rgba, cursor::SIZE, cursor::SIZE);
        self.cursor_prev = Some((nx, ny));
    }

    /// Choose the pointer shape for what is under it.
    fn pick_cursor(&self) -> cursor::Shape {
        use cursor::Shape::*;
        let (mx, my) = (self.mx, self.my);
        if self.locked {
            return Arrow;
        }
        if self.lib_open {
            return if self.lib_hit(mx, my).is_some() { Hand } else { Arrow };
        }
        if dock_hit(mx, my, self.w, self.h).is_some() {
            return Hand;
        }
        let edges = match self.resize {
            Some(r) => r.edges,
            None => self.top_at(mx, my).map_or(0, |i| self.edge_at(i, mx, my)),
        };
        if edges != 0 && self.menu.is_none() {
            return match edges {
                1 | 2 => ResizeH,
                4 | 8 => ResizeV,
                5 | 10 => ResizeNwse,
                _ => ResizeNesw,
            };
        }
        if self.menu.is_some() {
            return if self.menu_hit(mx, my).is_some() { Hand } else { Arrow };
        }
        if let Some(i) = self.top_at(mx, my) {
            let (x, y, ww, _) = self.wins[i].rect();
            if my < y + TITLE_H {
                return if mx >= x + ww - 82 { Hand } else { Arrow };
            }
            if let Some(e) = &self.ext[i] {
                return match e.cursor {
                    win::CURSOR_HAND => Hand,
                    win::CURSOR_TEXT => Text,
                    _ => Arrow,
                };
            }
            if i == 0 {
                return Text;
            }
            return Arrow;
        }
        let (lx, lw) = self.left_pill();
        let (rx, rw) = self.right_pill();
        if inside(mx, my, lx, 10, lw, 34) || inside(mx, my, rx, 10, rw, 34) {
            return Hand;
        }
        Arrow
    }

    /// Topmost visible window under (x, y).
    fn top_at(&self, x: i32, y: i32) -> Option<usize> {
        for &i in self.z.iter().rev() {
            let w = &self.wins[i];
            if !w.open || w.min || w.closing {
                continue;
            }
            let (wx, wy, ww, wh) = w.rect();
            if inside(x, y, wx, wy, ww, wh) {
                return Some(i);
            }
        }
        None
    }

    fn title(&self, i: usize) -> &str {
        match self.ext.get(i).and_then(|e| e.as_ref()) {
            Some(e) => &e.title,
            None => APP_NAMES.get(i).copied().unwrap_or("Window"),
        }
    }

    fn load_prefs(&mut self) {
        let Some(raw) = crate::memfs::read(PREFS) else { return };
        let text = String::from_utf8_lossy(&raw);
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            let num = v.parse::<u32>().ok();
            match k {
                "accent" => {
                    if let Ok(c) = u32::from_str_radix(v, 16) {
                        self.accent = (((c >> 16) & 0xff) as u8, ((c >> 8) & 0xff) as u8, (c & 0xff) as u8);
                    }
                }
                "animations" => self.animations = v == "1",
                "transitions" => self.transitions = v == "1",
                "do_not_disturb" => self.dnd = v == "1",
                "cursor_theme" => {
                    if let Some(n) = num {
                        self.cursor_theme = n.min(cursor::THEME_NAMES.len() as u32 - 1);
                    }
                }
                "brightness" => {
                    if let Some(n) = num {
                        self.brightness = (n.clamp(30, 100) as f32) / 100.0;
                    }
                }
                "volume" => {
                    if let Some(n) = num {
                        self.volume = (n.min(100) as f32) / 100.0;
                    }
                }
                _ => {}
            }
        }
        self.prefs_saved = Some((self.settings_now(), self.dnd));
        crate::serial_println!("desktop: preferences loaded from {PREFS}");
    }

    fn save_prefs(&self) {
        let s = self.settings_now();
        let text = format!(
            "# QuartzOS desktop preferences (written by the desktop)\naccent={:06x}\nanimations={}\ntransitions={}\ndo_not_disturb={}\ncursor_theme={}\nbrightness={}\nvolume={}\n",
            s.accent, s.animations as u8, s.transitions as u8, self.dnd as u8, s.cursor_theme, s.brightness, s.volume
        );
        let _ = crate::memfs::mkdir("home/.config");
        if let Err(e) = crate::memfs::write(PREFS, text.as_bytes(), false) {
            crate::serial_println!("desktop: could not save preferences: {e:?}");
        }
    }

    fn settings_now(&self) -> win::Settings {
        let (r, g, b) = self.accent;
        win::Settings {
            accent: (r as u32) << 16 | (g as u32) << 8 | b as u32,
            animations: self.animations,
            transitions: self.transitions,
            cursor_theme: self.cursor_theme,
            brightness: (self.brightness * 100.0) as u32,
            volume: (self.volume * 100.0) as u32,
            wallpaper: 0,
        }
    }

    fn send_to(&self, cid: u64, data: Vec<u8>) {
        if let Some(c) = self.clients.iter().find(|c| c.cid == cid) {
            let _ = c.ep.send(data, None);
        }
    }

    /// Is any window of launcher app `app` open (its built-in window, or a
    /// window of its program)?
    fn app_running(&self, app: usize) -> bool {
        self.wins[app].open || !self.app_windows(app).is_empty()
    }

    /// Windows of a program app, top of z-order last.
    fn app_windows(&self, app: usize) -> Vec<usize> {
        self.z
            .iter()
            .copied()
            .filter(|&i| self.ext[i].as_ref().is_some_and(|e| e.app == Some(app)) && self.wins[i].open)
            .collect()
    }

    /// Launch or focus a launcher app. `src` is the on-screen rect of the
    /// icon that was clicked (for the shared-element transition).
    fn launch(&mut self, app: usize, src: Option<(i32, i32, i32, i32)>) {
        let Some(prog) = program_of(app) else {
            self.open_app(app, src);
            return;
        };
        let wins = self.app_windows(app);
        if let Some(&top) = wins.last() {
            if self.wins[top].min {
                self.wins[top].min = false;
                raise(&mut self.z, top);
            } else if self.z.last() == Some(&top) {
                self.wins[top].min = true;
            } else {
                raise(&mut self.z, top);
            }
            return;
        }
        // Still starting? Don't launch twice.
        if self.launches.iter().any(|&(pid, a)| a == app && crate::process::kernel_child_running(pid)) {
            return;
        }
        match crate::process::spawn(prog, &[], None, 0) {
            Ok(pid) => {
                self.launches.push((pid, app));
                if let Some((x, y, w, h)) = src {
                    self.pending_src = Some((app, x as f32, y as f32, w as f32, h as f32, apic::now_ms()));
                }
            }
            Err(e) => {
                self.notify(APP_NAMES[app], &format!("could not start {prog}: {}", e.name()));
                if app < 7 {
                    self.open_app(app, src); // built-in fallback
                }
            }
        }
    }

    // ------------------------------------------------ window protocol server

    fn service_windows(&mut self, now: u64) {
        // New connections.
        if let Some(port) = self.port.clone() {
            while let Ok(ep) = port.accept(false) {
                let cid = self.next_cid;
                self.next_cid += 1;
                let pid = ep.peer_pid();
                // Every client starts with the current settings.
                let _ = ep.send(self.settings_now().encode().to_vec(), None);
                self.clients.push(Client { cid, ep, pid });
            }
        }
        // Messages.
        let mut i = 0;
        while i < self.clients.len() {
            let ep = self.clients[i].ep.clone();
            let cid = self.clients[i].cid;
            let mut gone = false;
            for _ in 0..64 {
                match ep.recv(quartz_abi::MAX_MESSAGE, false) {
                    Ok(m) => self.handle_wmsg(cid, m),
                    Err(RecvError::PeerClosed) => {
                        gone = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
            if gone {
                self.clients.remove(i);
                for w in 0..self.ext.len() {
                    if self.ext[w].as_ref().is_some_and(|e| e.client == cid) {
                        self.close_app(w);
                        if !self.animations {
                            self.wins[w].open = false;
                        }
                    }
                }
                self.dirty = true;
            } else {
                i += 1;
            }
        }
        // Broadcast settings changes (from Settings app, Control Center, ...).
        let s = self.settings_now();
        if self.settings_sent != Some(s) {
            self.settings_sent = Some(s);
            for c in &self.clients {
                let _ = c.ep.send(s.encode().to_vec(), None);
            }
        }
        // Collect exited programs the desktop started.
        if now.wrapping_sub(self.last_reap) >= 500 {
            self.last_reap = now;
            let mut k = 0;
            while k < self.launches.len() {
                let (pid, app) = self.launches[k];
                if let Some(st) = crate::process::kernel_child_exited(pid) {
                    if st.kind == quartz_abi::exit_kind::FAULT {
                        self.notify(APP_NAMES[app], &format!("crashed (exception {})", st.code));
                    }
                    self.launches.remove(k);
                } else {
                    k += 1;
                }
            }
        }
    }

    fn handle_wmsg(&mut self, cid: u64, m: crate::ipc::Message) {
        let d = &m.data;
        let Some(op) = win::word(d, 0) else { return };
        let ext_of = |s: &Shell, id: u32| -> Option<usize> {
            s.ext.iter().position(|e| e.as_ref().is_some_and(|e| e.client == cid && e.id == id))
        };
        match op {
            win::CREATE => {
                let (Some(bw), Some(bh)) = (win::word(d, 1), win::word(d, 2)) else { return };
                let Some(Object::Shm(shm)) = m.handle else { return };
                if bw == 0 || bh == 0 || bw > win::MAX_DIM || bh > win::MAX_DIM || shm.size() < bw as u64 * bh as u64 * 4 {
                    return;
                }
                let title = String::from_utf8_lossy(d.get(16..).unwrap_or(&[])).into_owned();
                let pid = self.clients.iter().find(|c| c.cid == cid).map_or(0, |c| c.pid);
                let app = self.launches.iter().find(|(p, _)| *p == pid).map(|(_, a)| *a);
                // Slot: reuse a free program slot, else append.
                let slot = (NAPPS..self.wins.len()).find(|&i| self.ext[i].is_none() && !self.wins[i].open);
                let slot = slot.unwrap_or_else(|| {
                    self.wins.push(Win::new(0, 0, 0, 0));
                    self.ext.push(None);
                    self.wins.len() - 1
                });
                let id = slot as u32;
                let nw = bw as i32;
                let nh = bh as i32 + TITLE_H;
                let count = self.ext.iter().filter(|e| e.is_some()).count() as i32;
                let nx = (self.w - nw) / 2 + (count % 5) * 26;
                let ny = ((self.h - nh) / 2 - 20 + (count % 5) * 26).max(54);
                let mut w = Win::new(nx, ny, nw, nh);
                w.open = true;
                let src = self.pending_src.take().filter(|s| Some(s.0) == app && apic::now_ms() - s.5 < 5000);
                match src {
                    Some((_, sx, sy, sw, sh, _)) if self.transitions && self.animations => {
                        w.ax = sx;
                        w.ay = sy;
                        w.aw = sw;
                        w.ah = sh;
                    }
                    _ => {
                        w.aw = nw as f32 * 0.86;
                        w.ah = nh as f32 * 0.86;
                        w.ax = (nx + nw / 2) as f32 - w.aw / 2.0;
                        w.ay = (ny + nh / 2) as f32 - w.ah / 2.0;
                    }
                }
                self.wins[slot] = w;
                self.ext[slot] = Some(ExtWin {
                    client: cid,
                    id,
                    shm,
                    bw,
                    bh,
                    title,
                    cursor: 0,
                    app,
                    resizable: false,
                    min_w: bw,
                    min_h: bh,
                    want: (bw, bh),
                    asked_at: 0,
                });
                raise(&mut self.z, slot);
                self.send_to(cid, wmsg(&[win::CREATED, id]));
                self.dirty = true;
            }
            win::PRESENT => self.dirty = true,
            win::BUFFER => {
                let (Some(id), Some(bw), Some(bh)) = (win::word(d, 1), win::word(d, 2), win::word(d, 3)) else { return };
                let Some(Object::Shm(shm)) = m.handle else { return };
                if bw == 0 || bh == 0 || bw > win::MAX_DIM || bh > win::MAX_DIM || shm.size() < bw as u64 * bh as u64 * 4 {
                    return;
                }
                if let Some(s) = ext_of(self, id) {
                    if let Some(e) = self.ext[s].as_mut() {
                        e.shm = shm;
                        e.bw = bw;
                        e.bh = bh;
                    }
                    self.dirty = true;
                }
            }
            win::LIMITS => {
                let (Some(id), Some(mw), Some(mh)) = (win::word(d, 1), win::word(d, 2), win::word(d, 3)) else { return };
                if let Some(s) = ext_of(self, id) {
                    if let Some(e) = self.ext[s].as_mut() {
                        e.resizable = true;
                        e.min_w = mw.clamp(120, win::MAX_DIM);
                        e.min_h = mh.clamp(80, win::MAX_DIM);
                    }
                    self.dirty = true;
                }
            }
            win::TITLE => {
                if let Some(s) = win::word(d, 1).and_then(|id| ext_of(self, id)) {
                    if let Some(e) = self.ext[s].as_mut() {
                        e.title = String::from_utf8_lossy(d.get(8..).unwrap_or(&[])).into_owned();
                    }
                    self.dirty = true;
                }
            }
            win::CURSOR => {
                if let (Some(s), Some(shape)) = (win::word(d, 1).and_then(|id| ext_of(self, id)), win::word(d, 2)) {
                    if let Some(e) = self.ext[s].as_mut() {
                        e.cursor = shape;
                    }
                }
            }
            win::CLOSE => {
                if let Some(s) = win::word(d, 1).and_then(|id| ext_of(self, id)) {
                    self.close_app(s);
                    if !self.animations {
                        self.wins[s].open = false;
                    }
                    if self.capture == Some(s) {
                        self.capture = None;
                    }
                    self.dirty = true;
                }
            }
            win::GET_SETTINGS => {
                let s = self.settings_now();
                self.send_to(cid, s.encode().to_vec());
            }
            win::SET_SETTING => {
                let (Some(key), Some(v)) = (win::word(d, 1), win::word(d, 2)) else { return };
                match key {
                    win::S_ACCENT => {
                        self.accent = (((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8);
                        if self.cursor_theme == 2 {
                            self.build_cursor();
                        }
                    }
                    win::S_ANIMATIONS => self.animations = v != 0,
                    win::S_TRANSITIONS => self.transitions = v != 0,
                    win::S_CURSOR_THEME => {
                        self.cursor_theme = v.min(cursor::THEME_NAMES.len() as u32 - 1);
                        self.build_cursor();
                    }
                    win::S_BRIGHTNESS => self.brightness = (v.clamp(30, 100) as f32) / 100.0,
                    win::S_VOLUME => self.volume = (v.min(100) as f32) / 100.0,
                    _ => {}
                }
                self.dirty = true;
            }
            win::NOTIFY => {
                if !self.dnd {
                    crate::hda::chime();
                }
                let text = String::from_utf8_lossy(d.get(4..).unwrap_or(&[])).into_owned();
                let (title, body) = text.split_once('\0').unwrap_or((text.as_str(), ""));
                let title: String = title.chars().take(40).collect();
                let body: String = body.chars().take(120).collect();
                if !title.is_empty() {
                    self.notify(&title, &body);
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    /// Forward pointer and keyboard input to program windows.
    fn forward_input(&mut self, down: bool) {
        let (mx, my) = (self.mx, self.my);
        let content = |s: &Shell, i: usize| -> Option<(u32, u64, i32, i32)> {
            let e = s.ext[i].as_ref()?;
            let (x, y, _, _) = s.wins[i].rect();
            Some((e.id, e.client, mx - x, my - y - TITLE_H))
        };
        let over = self.top_at(mx, my).filter(|&i| {
            let (_, y, _, _) = self.wins[i].rect();
            self.ext[i].is_some() && my >= y + TITLE_H
        });
        // press / release
        if down && !self.prev_down {
            if let Some(i) = over {
                if let Some((id, cid, x, y)) = content(self, i) {
                    self.capture = Some(i);
                    self.send_to(cid, wmsg(&[win::MOUSE, id, win::MOUSE_DOWN, x as u32, y as u32, 1]));
                }
            }
        } else if !down && self.prev_down {
            if let Some(i) = self.capture.take() {
                if let Some((id, cid, x, y)) = content(self, i) {
                    self.send_to(cid, wmsg(&[win::MOUSE, id, win::MOUSE_UP, x as u32, y as u32, 0]));
                }
            }
        }
        self.prev_down = down;
        // motion
        if (mx, my) != self.last_mouse {
            self.last_mouse = (mx, my);
            let target = self.capture.or(over);
            if self.hover_ext != target {
                if let Some(old) = self.hover_ext {
                    if let Some((id, cid, x, y)) = content(self, old) {
                        self.send_to(cid, wmsg(&[win::MOUSE, id, win::MOUSE_LEAVE, x as u32, y as u32, 0]));
                    }
                }
                self.hover_ext = target;
            }
            if let Some(i) = target {
                if let Some((id, cid, x, y)) = content(self, i) {
                    self.send_to(cid, wmsg(&[win::MOUSE, id, win::MOUSE_MOVE, x as u32, y as u32, down as u32]));
                }
            }
        }
    }

    fn notify(&mut self, title: &str, body: &str) {
        self.notifs.push(Notif { title: title.to_string(), body: body.to_string() });
        if self.notifs.len() > 50 {
            self.notifs.remove(0);
        }
        if !self.dnd {
            self.last_toast_at = apic::now_ms();
        }
    }

    fn refresh_clock(&mut self, now: u64) {
        let s = now / 1000;
        if s == self.last_rtc_s {
            return;
        }
        self.last_rtc_s = s;
        let dt = rtc::now();
        self.clock = format!("{:02}:{:02}", dt.hour, dt.min);
        self.date = format!(
            "{} {} {}",
            rtc::WDAY[dt.wday as usize % 7],
            rtc::MONTH[(dt.month as usize).saturating_sub(1).min(11)],
            dt.day
        );
    }

    fn dock_top(&self) -> i32 {
        let (_, dy, _, _, _) = dock_geom(self.w, self.h);
        dy
    }

    /// Can this window be resized and maximized?
    fn resizable(&self, i: usize) -> bool {
        match &self.ext[i] {
            Some(e) => e.resizable,
            None => i < NAPPS,
        }
    }

    /// Smallest outer size of a window.
    fn min_size(&self, i: usize) -> (i32, i32) {
        match &self.ext[i] {
            Some(e) => (e.min_w as i32, e.min_h as i32 + TITLE_H),
            None => (360, 260),
        }
    }

    /// Which resize edges of window `i` are under (mx, my)?
    fn edge_at(&self, i: usize, mx: i32, my: i32) -> u8 {
        let w = &self.wins[i];
        if w.maxed || w.min || w.closing || !self.resizable(i) {
            return 0;
        }
        let (x, y, ww, hh) = w.rect();
        if !inside(mx, my, x, y, ww, hh) {
            return 0;
        }
        let mut e = 0u8;
        let (l, r, t, b) = (mx - x, x + ww - 1 - mx, my - y, y + hh - 1 - my);
        let near = |d: i32, other1: i32, other2: i32| d < EDGE || (d < CORNER && (other1 < CORNER || other2 < CORNER));
        if near(l, t, b) {
            e |= 1;
        } else if near(r, t, b) {
            e |= 2;
        }
        if t < 4 || (t < CORNER && (l < CORNER || r < CORNER)) {
            e |= 4;
        } else if near(b, l, r) {
            e |= 8;
        }
        // corners need both directions; a lone corner band is just an edge
        if e & 3 != 0 && e & 12 == 0 && (l.min(r) >= EDGE) {
            e &= !3;
        }
        if e & 12 != 0 && e & 3 == 0 && (t.min(b) >= EDGE) && t >= 4 {
            e &= !12;
        }
        e
    }

    /// Ask a program window to redraw at the size its window frame now has.
    fn sync_size(&mut self, i: usize, now: u64, force: bool) {
        let (tx, ty, tw, th) = self.target_rect(i);
        let _ = (tx, ty);
        let (cw, ch) = ((tw as i32).max(1) as u32, ((th as i32) - TITLE_H).max(1) as u32);
        let Some(e) = self.ext[i].as_mut() else { return };
        if !e.resizable || e.want == (cw, ch) {
            return;
        }
        if !force && now.wrapping_sub(e.asked_at) < 60 {
            return;
        }
        let (cw, ch) = (cw.min(win::MAX_DIM), ch.min(win::MAX_DIM));
        e.want = (cw, ch);
        e.asked_at = now;
        let (cid, id) = (e.client, e.id);
        self.send_to(cid, wmsg(&[win::RESIZED, id, cw, ch]));
    }

    fn toggle_max(&mut self, i: usize) {
        if !self.resizable(i) {
            return;
        }
        self.wins[i].maxed = !self.wins[i].maxed;
        self.sync_size(i, apic::now_ms(), true);
        self.dirty = true;
    }

    fn quit_app(&mut self, app: usize) {
        for i in self.app_windows(app) {
            if let Some(e) = &self.ext[i] {
                let (cid, id) = (e.client, e.id);
                self.send_to(cid, wmsg(&[win::CLOSE_REQUESTED, id]));
            } else {
                self.close_app(i);
            }
        }
    }

    fn open_menu(&mut self, x: i32, y: i32, items: Vec<(String, Option<MenuAct>)>) {
        let w = items.iter().map(|(t, _)| font::measure(t, F_BODY, false)).max().unwrap_or(80) + 40;
        let w = w.max(170);
        let h: i32 = items.iter().map(|(_, a)| if a.is_some() { MENU_ROW } else { MENU_SEP }).sum::<i32>() + 12;
        let x = x.min(self.w - w - 6).max(6);
        let y = if y + h > self.h - 6 { (y - h).max(6) } else { y };
        self.menu = Some(Menu { x, y, w, items });
        self.dirty = true;
    }

    fn menu_height(m: &Menu) -> i32 {
        m.items.iter().map(|(_, a)| if a.is_some() { MENU_ROW } else { MENU_SEP }).sum::<i32>() + 12
    }

    /// Index of the menu item under (mx, my).
    fn menu_hit(&self, mx: i32, my: i32) -> Option<usize> {
        let m = self.menu.as_ref()?;
        if !inside(mx, my, m.x, m.y, m.w, Self::menu_height(m)) {
            return None;
        }
        let mut y = m.y + 6;
        for (k, (_, a)) in m.items.iter().enumerate() {
            let h = if a.is_some() { MENU_ROW } else { MENU_SEP };
            if a.is_some() && my >= y && my < y + h {
                return Some(k);
            }
            y += h;
        }
        None
    }

    fn run_menu(&mut self, act: MenuAct) {
        match act {
            MenuAct::Launch(app) => {
                if program_of(app).is_some() {
                    let (ix, iy, s) = self.dock_icon_rect(app);
                    self.launch(app, Some((ix, iy, s, s)));
                } else {
                    self.open_app(app, None);
                }
            }
            MenuAct::Minimize(i) => self.wins[i].min = true,
            MenuAct::Maximize(i) => self.toggle_max(i),
            MenuAct::Close(i) => {
                if let Some(e) = &self.ext[i] {
                    let (cid, id) = (e.client, e.id);
                    self.send_to(cid, wmsg(&[win::CLOSE_REQUESTED, id]));
                } else {
                    self.close_app(i);
                }
            }
            MenuAct::QuitApp(app) => self.quit_app(app),
            MenuAct::Lock => self.locked = true,
            MenuAct::EditWidgets => self.widgets.editing = true,
            MenuAct::WidgetSize(i) => {
                if let Some(w) = self.widgets.list.get_mut(i) {
                    w.wide = !w.wide;
                    let (x, y) = (w.x, w.y);
                    let area = self.work_area();
                    self.widgets.place(i, x, y, area);
                    self.widgets.save();
                }
            }
            MenuAct::WidgetNext(i) => {
                if let Some(w) = self.widgets.list.get_mut(i) {
                    w.pick = w.pick.wrapping_add(1);
                    self.widgets.save();
                }
            }
            MenuAct::WidgetRemove(i) => {
                if i < self.widgets.list.len() {
                    self.widgets.list.remove(i);
                    self.widgets.save();
                }
            }
        }
        self.dirty = true;
    }

    /// Right button pressed somewhere: open the menu for that spot, or let
    /// the program under the pointer show its own.
    fn right_click(&mut self) {
        let (mx, my) = (self.mx, self.my);
        if self.menu.take().is_some() {
            self.dirty = true;
            return;
        }
        if self.locked || self.lib_open {
            return;
        }
        if let Some(i) = self.top_at(mx, my) {
            let (x, y, _, _) = self.wins[i].rect();
            raise(&mut self.z, i);
            self.dirty = true;
            if my >= y + TITLE_H {
                if let Some(e) = &self.ext[i] {
                    let (cid, id) = (e.client, e.id);
                    let (cx, cy) = (mx - x, my - y - TITLE_H);
                    self.send_to(cid, wmsg(&[win::MOUSE, id, win::MOUSE_RDOWN, cx as u32, cy as u32, 0]));
                    return;
                }
            }
            let mut items = vec![(String::from("Minimize"), Some(MenuAct::Minimize(i)))];
            if self.resizable(i) {
                let label = if self.wins[i].maxed { "Restore size" } else { "Maximize" };
                items.push((String::from(label), Some(MenuAct::Maximize(i))));
            }
            items.push((String::new(), None));
            items.push((String::from("Close window"), Some(MenuAct::Close(i))));
            self.open_menu(mx, my, items);
            return;
        }
        if let Some(app) = dock_hit(mx, my, self.w, self.h) {
            let running = self.app_running(app) || (self.wins[app].open && app < NAPPS);
            let mut items = vec![(String::from(if running { "Show" } else { "Open" }), Some(MenuAct::Launch(app)))];
            if running {
                if let Some(&w) = self.app_windows(app).last() {
                    items.push((String::from("Minimize"), Some(MenuAct::Minimize(w))));
                }
                items.push((String::new(), None));
                items.push((format!("Quit {}", APP_NAMES[app]), Some(MenuAct::QuitApp(app))));
            }
            let (ix, iy, _) = self.dock_icon_rect(app);
            self.open_menu(ix, iy - 8 - 40 * items.len() as i32, items);
            return;
        }
        if my < 50 {
            return; // menu-bar pills
        }
        if let Some(i) = self.widgets.hit(mx, my) {
            let w = self.widgets.list[i];
            let mut items = vec![(String::from(if w.wide { "Make small" } else { "Make wide" }), Some(MenuAct::WidgetSize(i)))];
            if w.kind == crate::widgets::Kind::Notes {
                items.push((String::from("Show next note"), Some(MenuAct::WidgetNext(i))));
            }
            items.push((String::from("Edit widgets"), Some(MenuAct::EditWidgets)));
            items.push((String::new(), None));
            items.push((format!("Remove {}", w.kind.name()), Some(MenuAct::WidgetRemove(i))));
            self.open_menu(mx, my, items);
            return;
        }
        let items = vec![
            (String::from("Edit Widgets"), Some(MenuAct::EditWidgets)),
            (String::new(), None),
            (String::from("Open Files"), Some(MenuAct::Launch(1))),
            (String::from("Open Terminal"), Some(MenuAct::Launch(0))),
            (String::from("New Note"), Some(MenuAct::Launch(7))),
            (String::new(), None),
            (String::from("Settings"), Some(MenuAct::Launch(3))),
            (String::from("Lock Screen"), Some(MenuAct::Lock)),
        ];
        self.open_menu(mx, my, items);
    }

    fn draw_menu(&self, cv: &mut Canvas) {
        let Some(m) = &self.menu else { return };
        let h = Self::menu_height(m);
        soft_shadow(cv, m.x, m.y, m.w, h, 10);
        cv.mica(m.x, m.y, m.w, h, 10, &self.blur, (250, 250, 252), 228);
        cv.stroke_round(m.x, m.y, m.w, h, 10, BORDER, 200, 1.0);
        let hover = self.menu_hit(self.mx, self.my);
        let mut y = m.y + 6;
        for (k, (label, a)) in m.items.iter().enumerate() {
            if a.is_none() {
                cv.fill_rect((m.x + 12) as usize, (y + MENU_SEP / 2) as usize, (m.w - 24) as usize, 1, BORDER);
                y += MENU_SEP;
                continue;
            }
            let hot = hover == Some(k);
            if hot {
                cv.fill_round(m.x + 6, y, m.w - 12, MENU_ROW, 6, self.accent, 255);
            }
            font::draw(cv, label, m.x + 18, y + 7, if hot { WHITE } else { INK }, F_BODY, false);
            y += MENU_ROW;
        }
    }

    fn work_area(&self) -> (i32, i32, i32, i32) {
        (10, 54, self.w - 20, self.dock_top() - 54 - 8)
    }

    /// The launcher app a window belongs to.
    fn win_app(&self, i: usize) -> Option<usize> {
        match &self.ext[i] {
            Some(e) => e.app,
            None if i < NAPPS => Some(i),
            None => None,
        }
    }

    fn target_rect(&self, app: usize) -> (f32, f32, f32, f32) {
        let w = &self.wins[app];
        if w.closing {
            // Shared-element close: fly back into the dock icon.
            if self.transitions {
                if let Some(a) = self.win_app(app).filter(|a| DOCK.contains(a)) {
                    let (ix, iy, s) = self.dock_icon_rect(a);
                    return (ix as f32 + s as f32 / 2.0, iy as f32 + s as f32 / 2.0, 0.0, 0.0);
                }
            }
            return ((w.nx + w.nw / 2) as f32, (w.ny + w.nh / 2) as f32, 0.0, 0.0);
        }
        if w.min {
            let (ix, iy, s) = self.dock_icon_rect(self.win_app(app).unwrap_or(usize::MAX));
            return (ix as f32, iy as f32, s as f32, s as f32);
        }
        if w.maxed {
            let (x, y, ww, hh) = self.work_area();
            return (x as f32, y as f32, ww as f32, hh as f32);
        }
        (w.nx as f32, w.ny as f32, w.nw as f32, w.nh as f32)
    }

    fn dock_icon_rect(&self, app: usize) -> (i32, i32, i32) {
        let (dx, dy, icon, gap, pad) = dock_geom(self.w, self.h);
        if let Some(slot) = DOCK.iter().position(|&a| a == app) {
            (dx + pad + slot as i32 * (icon + gap), dy + pad, icon)
        } else {
            (20, 12, 30) // left pill fallback
        }
    }

    fn update(&mut self, now: u64) {
        crate::hda::set_volume((self.volume * 100.0 + 0.5) as u32);
        // Keep preferences in home/ (and so on the data disk) as they change.
        let cur = (self.settings_now(), self.dnd);
        if self.prefs_saved != Some(cur) {
            self.save_prefs();
            self.prefs_saved = Some(cur);
        }
        // An unconfirmed power button disarms after 4 s.
        if self.power_arm.is_some_and(|(_, t)| now.wrapping_sub(t) >= 4000) {
            self.power_arm = None;
            self.dirty = true;
        }
        // Repaint for the clock only when the visible text changes (once a
        // minute), unless the Clock app is showing seconds.
        let (c0, d0) = (self.clock.clone(), self.date.clone());
        let tick = {
            let before = self.last_rtc_s;
            self.refresh_clock(now);
            before != self.last_rtc_s
        };
        let clock_app_visible = self.wins[6].open && !self.wins[6].min;
        if self.clock != c0 || self.date != d0 || (tick && clock_app_visible) {
            self.dirty = true;
        }
        let (mx, my) = mouse::position();
        self.mx = mx;
        self.my = my;
        let click = mouse::take_click();
        let down = mouse::left_down();

        self.service_windows(now);
        let shape = self.pick_cursor();
        if shape != self.cursor_shape {
            self.cursor_shape = shape;
            self.cursor_force = true;
        }

        if self.locked {
            let key = kbd::pop_char().is_some();
            while kbd::pop_char().is_some() {}
            if key || click {
                self.locked = false;
                self.notify("Unlocked", "welcome back");
                self.dirty = true;
            }
            // blink the hint ~ twice a second
            let b = (now / 500) % 2 == 0;
            if b != self.blink {
                self.blink = b;
                self.dirty = true;
            }
            return;
        }

        // keyboard -> focused window (terminal, or a program window)
        let top = self.z.last().copied().filter(|&t| self.wins[t].open && !self.wins[t].min && !self.lib_open);
        let term_focused = top == Some(0);
        let ext_focus = top.and_then(|t| self.ext[t].as_ref().map(|e| (e.client, e.id)));
        while let Some(c) = kbd::pop_char() {
            if c == 0x1b && (self.menu.is_some() || self.lib_open || self.cc_open || self.notif_open || self.widgets.editing) {
                // Esc closes the desktop's own overlays first
                if self.widgets.editing && self.menu.is_none() {
                    self.widgets.editing = false;
                    self.widgets.save();
                }
                self.menu = None;
                self.lib_open = false;
                self.cc_open = false;
                self.notif_open = false;
                self.dirty = true;
                continue;
            }
            if term_focused {
                self.term.feed(c);
                self.dirty = true;
            } else if let Some((cid, id)) = ext_focus {
                self.send_to(cid, wmsg(&[win::KEY, id, c as u32]));
            }
        }
        self.forward_input(down);
        let wz = mouse::take_wheel();
        if wz != 0 {
            if let Some(i) = self.top_at(mx, my) {
                if let Some(e) = &self.ext[i] {
                    let (x, y, _, _) = self.wins[i].rect();
                    let (cid, id) = (e.client, e.id);
                    let (cx, cy) = (mx - x, my - y - TITLE_H);
                    self.send_to(cid, wmsg(&[win::MOUSE, id, win::MOUSE_WHEEL, cx as u32, cy as u32, wz as u32]));
                }
            }
        }
        // exchange keystrokes/output with the shell process
        if self.term.poll() && self.wins[0].open {
            self.dirty = true;
        }
        // terminal cursor blink
        if term_focused {
            let b = (now / 500) % 2 == 0;
            if b != self.blink {
                self.blink = b;
                self.dirty = true;
            }
        }

        // edge resize
        if let Some(r) = self.resize {
            if down {
                let (minw, minh) = self.min_size(r.app);
                let (dx, dy) = (mx - r.mx, my - r.my);
                let (mut x, mut y, mut w, mut h) = r.rect;
                if r.edges & 1 != 0 {
                    let nw = (w - dx).clamp(minw, x + w - 10);
                    x += w - nw;
                    w = nw;
                }
                if r.edges & 2 != 0 {
                    w = (w + dx).clamp(minw, self.w - x - 10);
                }
                if r.edges & 4 != 0 {
                    let nh = (h - dy).clamp(minh, y + h - 50);
                    y += h - nh;
                    h = nh;
                }
                if r.edges & 8 != 0 {
                    h = (h + dy).clamp(minh, self.h - y - 10);
                }
                let wn = &mut self.wins[r.app];
                if (wn.nx, wn.ny, wn.nw, wn.nh) != (x, y, w, h) {
                    wn.nx = x;
                    wn.ny = y;
                    wn.nw = w;
                    wn.nh = h;
                    wn.ax = x as f32;
                    wn.ay = y as f32;
                    wn.aw = w as f32;
                    wn.ah = h as f32;
                    self.dirty = true;
                }
                self.sync_size(r.app, now, false);
            } else {
                self.resize = None;
                self.sync_size(r.app, now, true);
                self.dirty = true;
            }
        }
        // a window that finished a size animation gets its final size
        for i in NAPPS..self.wins.len() {
            if self.ext[i].as_ref().is_some_and(|e| e.resizable) && self.wins[i].open && !self.wins[i].min {
                self.sync_size(i, now, false);
            }
        }
        if mouse::take_right_click() {
            self.right_click();
        }
        if let Some((i, ox, oy)) = self.widgets.drag {
            if down {
                let area = self.work_area();
                let before = (self.widgets.list[i].x, self.widgets.list[i].y);
                self.widgets.place(i, mx - ox, my - oy, area);
                if before != (self.widgets.list[i].x, self.widgets.list[i].y) {
                    self.dirty = true;
                }
            } else {
                self.widgets.drag = None;
                self.widgets.save();
                self.dirty = true;
            }
        }
        if self.widgets.tick(now) {
            self.dirty = true;
        }
        let data = crate::memfs::changes().0;
        if data != self.widget_data {
            self.widget_data = data;
            self.dirty = true;
        }

        // drag
        if let Some((app, ox, oy)) = self.drag {
            if down {
                let nx = (mx - ox).clamp(-self.wins[app].nw + 120, self.w - 120);
                let ny = (my - oy).clamp(50, self.h - 70);
                if nx != self.wins[app].nx || ny != self.wins[app].ny {
                    self.dirty = true;
                }
                self.wins[app].nx = nx;
                self.wins[app].ny = ny;
                self.wins[app].ax = nx as f32;
                self.wins[app].ay = ny as f32;
            } else {
                self.drag = None;
            }
        }

        // hover changes (dock magnify, button/window-control highlight)
        let sig = self.hover_sig();
        if sig != self.hover_sig {
            self.hover_sig = sig;
            self.dirty = true;
        }

        // advance animation physics on a fixed ~16ms cadence
        if now.wrapping_sub(self.last_tick) >= 15 {
            self.last_tick = now;
            let before = self.springs_moving();
            self.tick_springs();
            let n0 = self.ripples.len();
            self.ripples.retain(|&(_, _, t)| now.wrapping_sub(t) < 460);
            if before || self.springs_moving() || n0 != self.ripples.len() {
                self.dirty = true;
            }
            // the system monitor's numbers change once per second
            if self.wins[2].open && !self.wins[2].min && now.wrapping_sub(self.mon_refresh) >= 1000 {
                self.mon_refresh = now;
                self.dirty = true;
            }
        }

        if click {
            self.ripples.push((mx, my, now));
            if self.ripples.len() > 6 {
                self.ripples.remove(0);
            }
            self.handle_click(now);
            self.dirty = true;
        }
    }

    /// Is any animation still in motion (so we must keep recompositing)?
    fn springs_moving(&self) -> bool {
        let near = |a: f32, b: f32| (a - b).abs() < 0.004;
        let open_t = |o: bool| if o { 1.0 } else { 0.0 };
        if !near(self.notif_pos, open_t(self.notif_open)) || !near(self.cc_pos, open_t(self.cc_open)) || !near(self.lib_pos, open_t(self.lib_open)) {
            return true;
        }
        if !self.ripples.is_empty() {
            return true;
        }
        for app in 0..self.wins.len() {
            let w = &self.wins[app];
            if !w.open {
                continue;
            }
            let (tx, ty, tw, th) = self.target_rect(app);
            if (w.ax - tx).abs() > 0.4 || (w.ay - ty).abs() > 0.4 || (w.aw - tw).abs() > 0.4 || (w.ah - th).abs() > 0.4 {
                return true;
            }
        }
        false
    }

    /// Coarse signature of hover-sensitive UI (so moving over a hover target
    /// triggers one repaint, but plain cursor motion does not).
    fn hover_sig(&self) -> u64 {
        let mut s = 1u64;
        if let Some(app) = dock_hit(self.mx, self.my, self.w, self.h) {
            s = s.wrapping_mul(131) ^ (0x100 + app as u64);
        }
        if let Some(&top) = self.z.last() {
            if self.wins[top].open && !self.wins[top].min {
                let (x, y, ww, _) = self.wins[top].rect();
                if inside(self.mx, self.my, x, y, ww, TITLE_H) {
                    s = s.wrapping_mul(131) ^ 0x7000;
                }
                if top == 5 {
                    // calculator: which button is hovered
                    let (gx, gy, gw) = (x + 20, y + TITLE_H + 96, ww - 40);
                    let bw = gw / 4;
                    let bh = bw.min(60);
                    if bw > 0 {
                        let col = (self.mx - gx) / bw;
                        let row = (self.my - gy) / bh.max(1);
                        s = s.wrapping_mul(131) ^ (0x9000 + (row * 4 + col).max(0) as u64);
                    }
                }
            }
        }
        if self.menu.is_some() {
            s = s.wrapping_mul(131) ^ (0xB000 + self.menu_hit(self.mx, self.my).map_or(99, |k| k as u64));
        }
        if self.widgets.editing {
            let (tiles, done, _) = self.widgets.gallery_layout(self.w, self.dock_top());
            let k = tiles.iter().position(|t| inside(self.mx, self.my, t.0 .0, t.0 .1, t.0 .2, t.0 .3)).map_or(99, |k| k as u64);
            let dn = inside(self.mx, self.my, done.0, done.1, done.2, done.3) as u64;
            let bd = self.widgets.badge_hit(self.mx, self.my).map_or(99, |k| k as u64);
            s = s.wrapping_mul(131) ^ (0xC000 + k * 4 + dn) ^ (bd << 20);
        }
        if self.lib_open {
            if let Some(a) = self.lib_hit(self.mx, self.my) {
                s = s.wrapping_mul(131) ^ (0xA000 + a as u64);
            }
        }
        s
    }

    fn tick_springs(&mut self) {
        let anim = self.animations;
        // Critically-damped ease: approach the target, snap when close. No
        // overshoot, so panels/windows settle cleanly instead of bouncing.
        let ease = |cur: &mut f32, target: f32| {
            if anim {
                *cur += (target - *cur) * 0.34;
                if (target - *cur).abs() < 0.006 {
                    *cur = target;
                }
            } else {
                *cur = target;
            }
        };
        ease(&mut self.notif_pos, if self.notif_open { 1.0 } else { 0.0 });
        ease(&mut self.cc_pos, if self.cc_open { 1.0 } else { 0.0 });
        ease(&mut self.lib_pos, if self.lib_open { 1.0 } else { 0.0 });

        let ev = |c: f32, t: f32| {
            if !anim {
                return t;
            }
            let n = c + (t - c) * 0.34;
            if (t - n).abs() < 0.4 {
                t
            } else {
                n
            }
        };
        for app in 0..self.wins.len() {
            if !self.wins[app].open {
                continue;
            }
            let (tx, ty, tw, th) = self.target_rect(app);
            let mut wn = self.wins[app];
            wn.ax = ev(wn.ax, tx);
            wn.ay = ev(wn.ay, ty);
            wn.aw = ev(wn.aw, tw);
            wn.ah = ev(wn.ah, th);
            if wn.closing && wn.aw < 6.0 && wn.ah < 6.0 {
                wn.open = false;
                wn.closing = false;
                self.z.retain(|&a| a != app);
            }
            self.wins[app] = wn;
        }
        for i in NAPPS..self.wins.len() {
            if !self.wins[i].open && self.ext[i].is_some() {
                self.ext[i] = None;
                self.z.retain(|&a| a != i);
            }
        }
    }

    fn handle_click(&mut self, now: u64) {
        let (mx, my) = (self.mx, self.my);

        // an open menu takes the click
        if self.menu.is_some() {
            let hit = self.menu_hit(mx, my);
            let act = hit.and_then(|k| self.menu.as_ref().and_then(|m| m.items[k].1));
            self.menu = None;
            if let Some(a) = act {
                self.run_menu(a);
            }
            return;
        }

        // App Library overlay swallows clicks
        if self.lib_open {
            if let Some(app) = self.lib_hit(mx, my) {
                self.lib_open = false;
                let src = self.lib_tile_rect(app);
                self.launch(app, Some(src));
            } else {
                self.lib_open = false;
            }
            return;
        }

        // top pills
        let (lx, lw) = self.left_pill();
        if inside(mx, my, lx, 10, lw, 34) {
            self.lib_open = true;
            self.cc_open = false;
            self.notif_open = false;
            return;
        }
        let (rx, rw) = self.right_pill();
        if inside(mx, my, rx, 10, rw, 34) {
            // sub-regions: search | control center | bell | clock
            let search = rx + 10;
            let cc = rx + 44;
            let bell = rx + 78;
            if inside(mx, my, search, 10, 30, 34) {
                self.lib_open = true;
            } else if inside(mx, my, cc, 10, 34, 34) {
                self.cc_open = !self.cc_open;
                self.notif_open = false;
            } else if inside(mx, my, bell, 10, 30, 34) {
                self.notif_open = !self.notif_open;
                self.cc_open = false;
            } else {
                self.notif_open = !self.notif_open;
                self.cc_open = false;
            }
            return;
        }

        if self.cc_open {
            let (cx, cy) = (self.w - CC_W - 14, 50);
            if inside(mx, my, cx, cy, CC_W, CC_H) {
                self.cc_click(cx, cy, mx, my);
                return;
            }
            self.cc_open = false;
            return;
        }

        if self.notif_open {
            let nx = (self.w as f32 - self.notif_pos * NOTIF_W as f32) as i32;
            if mx >= nx {
                if inside(mx, my, self.w - 96, 56, 80, 30) {
                    self.notifs.clear();
                }
                return;
            }
            self.notif_open = false;
            return;
        }

        if self.widgets.editing {
            let (tiles, done, panel) = self.widgets.gallery_layout(self.w, self.dock_top());
            let inr = |r: (i32, i32, i32, i32)| inside(mx, my, r.0, r.1, r.2, r.3);
            if inr(done) {
                self.widgets.editing = false;
                self.widgets.save();
                return;
            }
            if let Some(&(_, kind, wide)) = tiles.iter().find(|t| inr(t.0)) {
                let area = self.work_area();
                self.widgets.add(kind, wide, area);
                self.widgets.save();
                return;
            }
            if inr(panel) {
                return;
            }
            if let Some(i) = self.widgets.badge_hit(mx, my) {
                self.widgets.list.remove(i);
                self.widgets.save();
                return;
            }
            if let Some(i) = self.widgets.hit(mx, my) {
                let w = self.widgets.list[i];
                self.widgets.drag = Some((i, mx - w.x, my - w.y));
                return;
            }
        }

        // windows (top of z-order first)
        let order: Vec<usize> = self.z.iter().rev().copied().collect();
        for app in order {
            if !self.wins[app].open || self.wins[app].min {
                continue;
            }
            let (x, y, ww, hh) = self.wins[app].rect();
            if inside(mx, my, x, y, ww, hh) {
                raise(&mut self.z, app);
                let edges = self.edge_at(app, mx, my);
                if edges != 0 {
                    let w = self.wins[app];
                    self.resize = Some(Resize { app, edges, mx, my, rect: (w.nx, w.ny, w.nw, w.nh) });
                    return;
                }
                // window controls top-right: min, max, close
                if inside(mx, my, x + ww - 30, y + 10, 20, 20) {
                    if let Some(e) = &self.ext[app] {
                        let (cid, id) = (e.client, e.id);
                        self.send_to(cid, wmsg(&[win::CLOSE_REQUESTED, id]));
                    } else {
                        self.close_app(app);
                    }
                } else if inside(mx, my, x + ww - 54, y + 10, 20, 20) {
                    self.toggle_max(app);
                } else if inside(mx, my, x + ww - 78, y + 10, 20, 20) {
                    self.wins[app].min = true;
                } else if my < y + TITLE_H {
                    // double-click the title bar: maximize / restore
                    let dbl = now.wrapping_sub(self.title_click.1) < 400 && self.title_click.0 == app;
                    self.title_click = (app, now);
                    if dbl {
                        self.toggle_max(app);
                        return;
                    }
                    if self.wins[app].maxed {
                        // dragging a maximized window restores it under the pointer
                        let w = &mut self.wins[app];
                        w.maxed = false;
                        let fx = (mx - x) * w.nw / ww.max(1);
                        w.nx = mx - fx;
                        w.ny = y;
                        self.sync_size(app, now, true);
                        let w = self.wins[app];
                        self.drag = Some((app, mx - w.nx, my - w.ny));
                        return;
                    }
                    self.drag = Some((app, mx - x, my - y));
                } else if self.ext[app].is_none() {
                    self.app_click(app, x, y, ww, hh, mx, my);
                }
                return;
            }
        }

        // dock
        if let Some(app) = dock_hit(mx, my, self.w, self.h) {
            if program_of(app).is_some() && !self.wins[app].open {
                let (ix, iy, s) = self.dock_icon_rect(app);
                self.launch(app, Some((ix, iy, s, s)));
            } else if self.wins[app].open && !self.wins[app].min {
                // already open: bring to front (or minimize if frontmost)
                if self.z.last() == Some(&app) {
                    self.wins[app].min = true;
                } else {
                    raise(&mut self.z, app);
                }
            } else {
                let (ix, iy, s) = self.dock_icon_rect(app);
                self.open_app(app, Some((ix, iy, s, s)));
            }
            return;
        }
        // a widget: open its app (in edit mode: pick it up)
        if let Some(i) = self.widgets.hit(mx, my) {
            let w = self.widgets.list[i];
            if self.widgets.editing {
                self.widgets.drag = Some((i, mx - w.x, my - w.y));
            } else if w.kind == crate::widgets::Kind::Notes {
                match crate::widgets::note_path(&w) {
                    Some(p) => {
                        let _ = crate::process::spawn("bin/notes", &[p.as_bytes()], None, 0);
                    }
                    None => self.launch(7, None),
                }
            } else {
                let (x, y, ww, hh) = w.rect();
                self.launch(w.kind.app(), Some((x, y, ww, hh)));
            }
        }
        let _ = now;
    }

    fn open_app(&mut self, app: usize, src: Option<(i32, i32, i32, i32)>) {
        let morph = self.transitions && self.animations;
        let w = &mut self.wins[app];
        let was = w.open && !w.min;
        if w.min {
            w.min = false;
        }
        if !w.open {
            w.open = true;
            w.closing = false;
            match src {
                // Shared-element transition: the window grows out of the icon
                // that was clicked.
                Some((sx, sy, sw, sh)) if morph => {
                    w.ax = sx as f32;
                    w.ay = sy as f32;
                    w.aw = sw as f32;
                    w.ah = sh as f32;
                }
                _ => {
                    w.aw = (w.nw as f32) * 0.86;
                    w.ah = (w.nh as f32) * 0.86;
                    w.ax = (w.nx + w.nw / 2) as f32 - w.aw / 2.0;
                    w.ay = (w.ny + w.nh / 2) as f32 - w.ah / 2.0;
                }
            }
        }
        raise(&mut self.z, app);
        if !was {
            self.notify("Opened", APP_NAMES[app]);
        }
    }

    fn close_app(&mut self, app: usize) {
        self.wins[app].closing = true;
        self.wins[app].maxed = false;
        self.wins[app].min = false;
    }

    fn app_click(&mut self, app: usize, x: i32, y: i32, ww: i32, _hh: i32, mx: i32, my: i32) {
        match app {
            1 => {
                // Files sidebar views
                for i in 0..FILE_VIEWS.len() {
                    if inside(mx, my, x + 8, y + TITLE_H + 36 + i as i32 * 34, 160, 30) {
                        self.files_view = i;
                        return;
                    }
                }
            }
            3 => {
                let bx = x + 18;
                let by = y + TITLE_H + 18;
                for i in 0..6 {
                    if inside(mx, my, bx, by + i as i32 * 44, 160, 38) {
                        self.set_cat = i;
                        return;
                    }
                }
                let cx = bx + 188;
                match self.set_cat {
                    0 => {
                        for i in 0..6 {
                            if inside(mx, my, cx + i as i32 * 46, by + 44, 36, 36) {
                                self.accent = SWATCHES[i];
                                self.notify("Appearance", "accent color updated");
                                return;
                            }
                        }
                        if inside(mx, my, cx + 180, by + 104, 52, 30) {
                            self.animations = !self.animations;
                        }
                    }
                    1 => {
                        if inside(mx, my, cx, by + 30, 240, 26) {
                            self.brightness = ((mx - cx) as f32 / 240.0).clamp(0.0, 1.0) * 0.7 + 0.3;
                        }
                    }
                    2 => {
                        if inside(mx, my, cx, by + 30, 240, 26) {
                            self.volume = ((mx - cx) as f32 / 240.0).clamp(0.0, 1.0);
                        }
                        if inside(mx, my, cx + 180, by + 92, 52, 30) {
                            self.mute = !self.mute;
                        }
                    }
                    3 => {
                        for i in 0..3 {
                            if inside(mx, my, cx + 200, by + i as i32 * 54, 52, 30) {
                                match i {
                                    0 => self.wifi = !self.wifi,
                                    1 => self.bt = !self.bt,
                                    _ => {
                                        self.airplane = !self.airplane;
                                        if self.airplane {
                                            self.wifi = false;
                                            self.bt = false;
                                        }
                                    }
                                }
                                return;
                            }
                        }
                    }
                    _ => {}
                }
            }
            5 => {
                // calculator buttons
                let (gx, gy, gw) = (x + 20, y + TITLE_H + 96, ww - 40);
                let bw = gw / 4;
                let bh = bw.min(60);
                for (i, key) in CALC_KEYS.iter().enumerate() {
                    if key.is_empty() {
                        continue;
                    }
                    let col = (i % 4) as i32;
                    let row = (i / 4) as i32;
                    let span = if *key == "0" { 2 } else { 1 };
                    let bx = gx + col * bw;
                    let by = gy + row * bh;
                    if inside(mx, my, bx + 3, by + 3, bw * span - 6, bh - 6) {
                        self.calc_key(key);
                        return;
                    }
                }
            }
            _ => {}
        }
    }

    fn calc_key(&mut self, key: &str) {
        match key {
            "C" => {
                self.calc_display = "0".to_string();
                self.calc_acc = 0.0;
                self.calc_op = None;
                self.calc_fresh = true;
            }
            "+/-" => {
                if self.calc_display.starts_with('-') {
                    self.calc_display.remove(0);
                } else if self.calc_display != "0" {
                    self.calc_display.insert(0, '-');
                }
            }
            "%" => {
                let v = self.calc_display.parse::<f64>().unwrap_or(0.0) / 100.0;
                self.calc_display = fmt_num(v);
                self.calc_fresh = true;
            }
            "." => {
                if self.calc_fresh {
                    self.calc_display = "0.".to_string();
                    self.calc_fresh = false;
                } else if !self.calc_display.contains('.') {
                    self.calc_display.push('.');
                }
            }
            "+" | "-" | "x" | "/" => {
                self.calc_apply();
                self.calc_op = Some(key.chars().next().unwrap());
                self.calc_fresh = true;
            }
            "=" => {
                self.calc_apply();
                self.calc_op = None;
                self.calc_fresh = true;
            }
            d => {
                if self.calc_fresh || self.calc_display == "0" {
                    self.calc_display = d.to_string();
                    self.calc_fresh = false;
                } else if self.calc_display.len() < 12 {
                    self.calc_display.push_str(d);
                }
            }
        }
    }

    fn calc_apply(&mut self) {
        let cur = self.calc_display.parse::<f64>().unwrap_or(0.0);
        let r = match self.calc_op {
            Some('+') => self.calc_acc + cur,
            Some('-') => self.calc_acc - cur,
            Some('x') => self.calc_acc * cur,
            Some('/') => {
                if cur != 0.0 {
                    self.calc_acc / cur
                } else {
                    0.0
                }
            }
            _ => cur,
        };
        self.calc_acc = r;
        self.calc_display = fmt_num(r);
    }

    fn cc_click(&mut self, cx: i32, cy: i32, mx: i32, my: i32) {
        let pad = 16;
        let tw = (CC_W - pad * 3) / 2;
        let th = 72;
        let bx = cx + pad;
        let by = cy + pad;
        // 2x2 tiles: animations, transitions, do not disturb, lock
        let tiles = [(0, 0), (1, 0), (0, 1), (1, 1)];
        for (idx, (c, r)) in tiles.iter().enumerate() {
            let x = bx + c * (tw + pad);
            let y = by + r * (th + pad);
            if inside(mx, my, x, y, tw, th) {
                match idx {
                    0 => self.animations = !self.animations,
                    1 => self.transitions = !self.transitions,
                    2 => self.dnd = !self.dnd,
                    _ => {
                        self.cc_open = false;
                        self.locked = true;
                    }
                }
                return;
            }
        }
        // sliders
        let sy1 = by + 2 * (th + pad) + 6;
        let sy2 = sy1 + 52;
        let sx = bx + 40;
        let sw = CC_W - pad * 2 - 40;
        if my >= sy1 && my < sy1 + 28 {
            self.brightness = (((mx - sx) as f32 / sw as f32).clamp(0.0, 1.0)) * 0.7 + 0.3;
        } else if my >= sy2 && my < sy2 + 28 {
            self.volume = ((mx - sx) as f32 / sw as f32).clamp(0.0, 1.0);
        }
        // power row: press once to arm, again to confirm
        let (py, pw) = (sy2 + 44, (CC_W - pad * 3) / 2);
        for (i, action) in [(0, 2u8), (1, 1u8)] {
            if inside(mx, my, bx + i * (pw + pad), py, pw, 40) {
                let now = apic::now_ms();
                match self.power_arm {
                    Some((a, t)) if a == action && now.wrapping_sub(t) < 4000 => {
                        self.power_arm = None;
                        self.power_go = Some((action, now));
                        self.cc_open = false;
                    }
                    _ => self.power_arm = Some((action, now)),
                }
                return;
            }
        }
    }

    fn left_pill(&self) -> (i32, i32) {
        let name = self.z.last().map(|&t| self.title(t)).unwrap_or("QuartzOS");
        let tw = font::measure(name, F_MENU, true);
        (14, 44 + tw + 16)
    }

    fn right_pill(&self) -> (i32, i32) {
        let cw = font::measure(&self.clock, F_MENU, true);
        let w = 10 + 30 + 34 + 30 + 10 + cw + 12;
        (self.w - w - 14, w)
    }

    // ================= drawing =================
    fn draw(&self, cv: &mut Canvas, now: u64) {
        cv.blit_cached(&self.bg);

        if let Some((action, _)) = self.power_go {
            cv.fill_rect_blend(0, 0, self.w as usize, self.h as usize, (8, 9, 14), 225);
            let title = if action == 2 { "Restarting" } else { "Shutting down" };
            let tw = font::measure(title, F_BIG, true);
            font::draw(cv, title, (self.w - tw) / 2, self.h / 2 - 30, WHITE, F_BIG, true);
            let sub = if crate::homestore::active() { "Your files are saved" } else { "Files in home/ are not kept (no data disk)" };
            let sw = font::measure(sub, F_BODY, false);
            font::draw(cv, sub, (self.w - sw) / 2, self.h / 2 + 8, (200, 202, 210), F_BODY, false);
            return;
        }
        if self.locked {
            self.draw_lock(cv, now);
            self.dim_brightness(cv);
            return;
        }

        self.widgets.draw(cv, &self.blur, self.accent, now, self.mx, self.my);
        for &app in &self.z {
            self.draw_window(cv, app, self.z.last() == Some(&app), now);
        }
        if self.widgets.editing {
            self.widgets.draw_gallery(cv, &self.blur, self.accent, self.w, self.dock_top(), self.mx, self.my);
        }
        self.draw_dock(cv);
        self.draw_pills(cv);
        if self.cc_pos > 0.01 {
            self.draw_cc(cv);
        }
        if self.notif_pos > 0.01 {
            self.draw_notifs(cv);
        }
        self.draw_toast(cv, now);
        if self.lib_pos > 0.01 {
            self.draw_app_library(cv);
        }
        self.draw_menu(cv);
        self.draw_ripples(cv, now);
        self.dim_brightness(cv);
    }

    fn dim_brightness(&self, cv: &mut Canvas) {
        let a = ((1.0 - self.brightness) * 200.0) as u8;
        if a > 0 {
            cv.fill_rect_blend(0, 0, self.w as usize, self.h as usize, (0, 0, 0), a);
        }
    }

    fn draw_lock(&self, cv: &mut Canvas, now: u64) {
        cv.fill_rect_blend(0, 0, self.w as usize, self.h as usize, (10, 12, 20), 150);
        let cw = font::measure(&self.clock, F_CLOCK, true);
        font::draw(cv, &self.clock, (self.w - cw) / 2, self.h / 5, WHITE, F_CLOCK, true);
        let dw = font::measure(&self.date, F_BIG, false);
        font::draw(cv, &self.date, (self.w - dw) / 2, self.h / 5 + 80, (226, 228, 236), F_BIG, false);
        let ls = 72;
        cv.blit_rgba_scaled(((self.w - ls) / 2) as usize, (self.h / 2 + 30) as usize, ls as usize, ls as usize, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H);
        let nw = font::measure("QuartzOS", F_HEAD, true);
        font::draw(cv, "QuartzOS", (self.w - nw) / 2, self.h / 2 + 30 + ls + 12, WHITE, F_HEAD, true);
        if (now / 600) % 2 == 0 {
            let hint = "Click or press any key to unlock";
            let hw = font::measure(hint, F_BODY, false);
            font::draw(cv, hint, (self.w - hw) / 2, self.h - 70, (210, 212, 220), F_BODY, false);
        }
    }

    fn draw_pills(&self, cv: &mut Canvas) {
        // left pill
        let (lx, lw) = self.left_pill();
        cv.mica(lx, 10, lw, 34, 13, &self.blur, FROST, 165);
        cv.stroke_round(lx, 10, lw, 34, 13, WHITE, 85, 1.0);
        cv.blit_rgba_scaled((lx + 12) as usize, 18, 18, 18, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H);
        let name = self.z.last().map(|&t| self.title(t)).unwrap_or("QuartzOS");
        font::draw(cv, name, lx + 40, 18, INK, F_MENU, true);

        // right pill
        let (rx, rw) = self.right_pill();
        cv.mica(rx, 10, rw, 34, 13, &self.blur, FROST, 165);
        cv.stroke_round(rx, 10, rw, 34, 13, WHITE, 85, 1.0);
        icon::draw(cv, Icon::Search, rx + 10, 17, 20, SUBINK);
        icon::draw(cv, Icon::Sliders, rx + 44, 17, 22, if self.cc_open { self.accent } else { SUBINK });
        icon::draw(cv, Icon::Bell, rx + 78, 17, 20, SUBINK);
        if !self.notifs.is_empty() {
            cv.fill_circle(rx + 78 + 16, 16, 3, self.accent);
        }
        font::draw(cv, &self.clock, rx + 118, 18, INK, F_MENU, true);
    }

    fn draw_cc(&self, cv: &mut Canvas) {
        let full_x = self.w - CC_W - 14;
        let y = (50.0 - (1.0 - self.cc_pos) * 24.0) as i32;
        let x = full_x;
        soft_shadow(cv, x, y, CC_W, CC_H, 18);
        cv.mica(x, y, CC_W, CC_H, 18, &self.blur, FROST, 185);
        cv.stroke_round(x, y, CC_W, CC_H, 18, WHITE, 110, 1.0);

        let pad = 16;
        let tw = (CC_W - pad * 3) / 2;
        let th = 72;
        let bx = x + pad;
        let by = y + pad;
        let tiles: [(&str, Icon, Option<bool>, Rgb); 4] = [
            ("Animations", Icon::Sliders, Some(self.animations), self.accent),
            ("Transitions", Icon::Sparkle, Some(self.transitions && self.animations), self.accent),
            ("Do Not Disturb", Icon::Moon, Some(self.dnd), (94, 92, 230)),
            ("Lock Screen", Icon::Lock, None, self.accent),
        ];
        let pos = [(0, 0), (1, 0), (0, 1), (1, 1)];
        for (i, (label, ic, state, col)) in tiles.iter().enumerate() {
            let (c, r) = pos[i];
            let tx = bx + c * (tw + pad);
            let ty = by + r * (th + pad);
            let on = state.unwrap_or(false);
            let hov = inside(self.mx, self.my, tx, ty, tw, th);
            let bg = if on { *col } else if hov { (238, 239, 243) } else { (228, 229, 234) };
            cv.fill_round(tx, ty, tw, th, 14, bg, 235);
            let fg = if on { WHITE } else { INK };
            cv.fill_circle(tx + 26, ty + th / 2, 16, if on { (255, 255, 255) } else { (210, 212, 218) });
            icon::draw(cv, *ic, tx + 14, ty + th / 2 - 12, 24, if on { *col } else { SUBINK });
            font::draw(cv, label, tx + 50, ty + 16, fg, F_SMALL, true);
            let sub = match state {
                Some(true) => "On",
                Some(false) => "Off",
                None => "Now",
            };
            font::draw(cv, sub, tx + 50, ty + 36, if on { (240, 240, 245) } else { DIM }, F_SMALL, false);
        }

        let sy1 = by + 2 * (th + pad) + 6;
        let sy2 = sy1 + 52;
        self.slider(cv, x + pad, sy1, Icon::Sun, self.brightness_frac());
        self.slider(cv, x + pad, sy2, Icon::Speaker, self.volume);

        // power row
        let (py, pw) = (sy2 + 44, (CC_W - pad * 3) / 2);
        let now = apic::now_ms();
        for (i, action, label, armed_label, ic) in [(0, 2u8, "Restart", "Restart now", Icon::Restart), (1, 1u8, "Shut Down", "Shut down now", Icon::Power)] {
            let px = bx + i * (pw + pad);
            let armed = self.power_arm.is_some_and(|(a, t)| a == action && now.wrapping_sub(t) < 4000);
            let hov = inside(self.mx, self.my, px, py, pw, 40);
            let bg = if armed { (230, 72, 64) } else if hov { (238, 239, 243) } else { (228, 229, 234) };
            cv.fill_round(px, py, pw, 40, 10, bg, 235);
            let fg = if armed { WHITE } else { INK };
            let text = if armed { armed_label } else { label };
            let tw2 = font::measure(text, F_SMALL, true);
            let total = 20 + 8 + tw2;
            let sx = px + (pw - total) / 2;
            icon::draw(cv, ic, sx, py + 10, 20, if armed { WHITE } else { SUBINK });
            font::draw(cv, text, sx + 28, py + 12, fg, F_SMALL, true);
        }
    }

    fn brightness_frac(&self) -> f32 {
        (self.brightness - 0.3) / 0.7
    }

    fn slider(&self, cv: &mut Canvas, x: i32, y: i32, ic: Icon, frac: f32) {
        icon::draw(cv, ic, x, y, 28, SUBINK);
        let sx = x + 40;
        let sw = CC_W - 16 * 2 - 40;
        cv.fill_round(sx, y + 8, sw, 12, 6, (224, 226, 232), 255);
        let fw = (sw as f32 * frac.clamp(0.0, 1.0)) as i32;
        cv.fill_round(sx, y + 8, fw.max(12), 12, 6, WHITE, 255);
        cv.fill_circle(sx + fw.clamp(6, sw - 6), y + 14, 9, WHITE);
        cv.stroke_round(sx + fw.clamp(6, sw - 6) - 9, y + 5, 18, 18, 9, (210, 212, 218), 180, 1.0);
    }

    fn draw_notifs(&self, cv: &mut Canvas) {
        let nx = (self.w as f32 - self.notif_pos * NOTIF_W as f32) as i32;
        let h = self.h - 50;
        cv.mica(nx, 50, NOTIF_W, h, 0, &self.blur, FROST, 175);
        cv.fill_rect(nx as usize, 50, 1, h as usize, BORDER);
        font::draw(cv, "Notifications", nx + 18, 60, INK, F_BIG, true);
        cv.fill_round(self.w - 96, 56, 80, 30, 15, self.accent, 240);
        font::draw_centered(cv, "Clear", self.w - 96, 62, 80, WHITE, F_SMALL, true);

        let mut cy = 100;
        let card_h = 64;
        for n in self.notifs.iter().rev().take(10) {
            soft_shadow(cv, nx + 14, cy, NOTIF_W - 28, card_h, 14);
            cv.fill_round(nx + 14, cy, NOTIF_W - 28, card_h, 14, WHITE, 255);
            cv.fill_circle(nx + 32, cy + 20, 4, self.accent);
            font::draw(cv, &n.title, nx + 46, cy + 11, INK, F_BODY, true);
            font::draw(cv, &n.body, nx + 46, cy + 34, DIM, F_SMALL, false);
            cy += card_h + 12;
            if cy > self.h - 20 {
                break;
            }
        }
        if self.notifs.is_empty() {
            font::draw(cv, "No notifications", nx + 18, 104, DIM, F_BODY, false);
        }
    }

    fn draw_toast(&self, cv: &mut Canvas, now: u64) {
        if self.notif_open || self.notifs.is_empty() || now.wrapping_sub(self.last_toast_at) > 3200 {
            return;
        }
        let n = self.notifs.last().unwrap();
        let (tw, tx, ty) = (312i32, self.w - 326, 50);
        soft_shadow(cv, tx, ty, tw, 64, 12);
        cv.mica(tx, ty, tw, 64, 12, &self.blur, FROST, 185);
        cv.stroke_round(tx, ty, tw, 64, 12, WHITE, 105, 1.0);
        cv.fill_circle(tx + 22, ty + 32, 4, self.accent);
        font::draw(cv, &n.title, tx + 36, ty + 13, INK, F_BODY, true);
        font::draw(cv, &n.body, tx + 36, ty + 35, DIM, F_SMALL, false);
    }

    fn draw_window(&self, cv: &mut Canvas, app: usize, focused: bool, now: u64) {
        let w = self.wins[app];
        if !w.open {
            return;
        }
        let (x, y, ww, hh) = w.rect();
        if ww < 8 || hh < 8 {
            return;
        }
        let (_, _, dsz) = self.dock_icon_rect(app);
        if w.min && ww <= dsz + 8 {
            return; // tucked away into the dock
        }
        soft_shadow(cv, x, y, ww, hh, 11);
        // frosted (Mica) window body + a slightly lighter header
        cv.mica(x, y, ww, hh, 11, &self.blur, (252, 252, 254), 216);
        cv.mica(x, y, ww, TITLE_H, 11, &self.blur, (246, 247, 250), 198);
        cv.fill_rect((x + 1) as usize, (y + TITLE_H) as usize, (ww - 2).max(0) as usize, 1, BORDER);
        cv.stroke_round(x, y, ww, hh, 11, BORDER, 220, 1.0);

        // window controls top-right: minimize, maximize, close
        let hovered = inside(self.mx, self.my, x, y, ww, TITLE_H);
        let ctl = |cv: &mut Canvas, cxp: i32, col: Rgb, ic: Icon, show: bool| {
            cv.fill_circle(cxp + 10, y + 20, 9, col);
            if show {
                icon::draw(cv, ic, cxp + 1, y + 11, 18, (60, 50, 40));
            }
        };
        ctl(cv, x + ww - 78, if focused { (255, 189, 46) } else { (214, 214, 218) }, Icon::Minus, hovered);
        let can_max = self.resizable(app);
        ctl(cv, x + ww - 54, if focused && can_max { (48, 199, 136) } else { (214, 214, 218) }, Icon::Expand, hovered && can_max);
        ctl(cv, x + ww - 30, if focused { (255, 95, 86) } else { (214, 214, 218) }, Icon::Close, hovered);

        font::draw_centered(cv, self.title(app), x, y + 10, ww, if focused { INK } else { DIM }, F_BODY, true);

        // Shared-element morph: while the window is still small (growing out
        // of / shrinking into its icon), show the app icon instead of content.
        let grow = ww as f32 / w.nw.max(1) as f32;
        if grow < 0.72 && self.transitions {
            if let Some(a) = self.win_app(app) {
                let s = (ww.min(hh) as f32 * 0.5) as i32;
                if s > 8 {
                    self.draw_app_tile(cv, a, x + (ww - s) / 2, y + TITLE_H / 2 + (hh - s) / 2, s);
                }
            }
            return;
        }

        if let Some(e) = &self.ext[app] {
            let (cw, ch) = (ww - 2, hh - TITLE_H - 2);
            let (_, _, tw, th) = self.target_rect(app);
            let settled = (w.aw - tw).abs() < 1.0 && (w.ah - th).abs() < 1.0;
            if e.resizable && settled && (e.bw as i32 != ww || e.bh as i32 != hh - TITLE_H) {
                // the app hasn't redrawn at the new size yet: show its last
                // frame at 1:1 (no stretching) on the window background
                let (bw, bh) = ((e.bw as i32).min(cw), (e.bh as i32).min(ch));
                cv.fill_round(x + 1, y + TITLE_H + 1, cw, ch, 10, (250, 250, 252), 255);
                cv.blit_shm_crop(x + 1, y + TITLE_H + 1, bw, bh, e.shm.frames(), e.bw, e.bh);
            } else {
                cv.blit_shm(x + 1, y + TITLE_H + 1, cw, ch, e.shm.frames(), e.bw, e.bh, 10);
            }
        } else if ww >= 160 && hh >= 110 {
            self.render_app(cv, app, x, y + TITLE_H, ww, hh - TITLE_H, now);
        }
    }

    /// On-screen rect of an app's tile in the App Library.
    fn lib_tile_rect(&self, app: usize) -> (i32, i32, i32, i32) {
        let cols = NAPPS.min(5) as i32;
        let (cell, tile) = (140, 86);
        let gx = self.w / 2 - cols * cell / 2;
        let col = app as i32 % cols;
        let row = app as i32 / cols;
        (gx + col * cell + (cell - tile) / 2, 170 + row * (cell + 20), tile, tile)
    }

    fn render_app(&self, cv: &mut Canvas, app: usize, x: i32, y: i32, w: i32, h: i32, now: u64) {
        match app {
            0 => {
                // dark terminal card
                cv.fill_round(x + 12, y + 10, w - 24, h - 22, 12, TERM_BG, 255);
                self.term.render(cv, (x + 26) as usize, (y + 24) as usize, (w - 52) as usize, (h - 48) as usize, now, self.accent);
            }
            1 => self.render_finder(cv, x, y, w, h),
            2 => self.render_monitor(cv, x + 24, y + 20, w - 48),
            3 => self.render_settings(cv, x + 18, y + 18, now),
            4 => self.render_about(cv, x + 26, y + 24, now),
            5 => self.render_calc(cv, x, y, w, h),
            _ => self.render_clock(cv, x, y, w, h, now),
        }
    }

    fn render_finder(&self, cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32) {
        let sb = 176;
        cv.fill_rect(x as usize, y as usize, sb as usize, h as usize, SIDEBAR);
        cv.fill_rect((x + sb) as usize, y as usize, 1, h as usize, BORDER);
        font::draw(cv, "Boot image", x + 18, y + 14, DIM, F_SMALL, true);
        let favicons = [Icon::Files, Icon::Terminal, Icon::Notes];
        for (i, name) in FILE_VIEWS.iter().enumerate() {
            let iy = y + 36 + i as i32 * 34;
            let sel = i == self.files_view;
            if sel {
                cv.fill_round(x + 8, iy, sb - 16, 30, 8, self.accent, 255);
            }
            icon::draw(cv, favicons[i], x + 14, iy + 5, 20, if sel { WHITE } else { self.accent });
            font::draw(cv, name, x + 42, iy + 7, if sel { WHITE } else { INK }, F_BODY, false);
        }
        font::draw(cv, "read-only", x + 18, y + h - 30, DIM, F_SMALL, false);

        let gx = x + sb + 26;
        let entries: Vec<&crate::bootfs::Entry> = crate::bootfs::entries()
            .iter()
            .filter(|e| match self.files_view {
                1 => e.path.starts_with("bin/"),
                2 => !e.path.starts_with("bin/"),
                _ => true,
            })
            .collect();
        font::draw(cv, FILE_VIEWS[self.files_view], gx, y + 16, INK, F_HEAD, true);
        let count = format!("{} items", entries.len());
        let cw = font::measure(&count, F_SMALL, false);
        font::draw(cv, &count, x + w - 24 - cw, y + 19, DIM, F_SMALL, false);
        let cols = ((w - sb - 52) / 104).max(1);
        let max_rows = ((h - 60) / 104).max(1);
        for (i, e) in entries.iter().take((cols * max_rows) as usize).enumerate() {
            let cxp = gx + (i as i32 % cols) * 104;
            let cyp = y + 50 + (i as i32 / cols) * 104;
            let program = e.path.starts_with("bin/");
            if program {
                cv.fill_round(cxp + 4, cyp + 8, 48, 48, 11, (44, 46, 52), 255);
                icon::draw(cv, Icon::Terminal, cxp + 12, cyp + 16, 32, (120, 255, 170));
            } else {
                cv.fill_round(cxp, cyp, 56, 70, 9, WHITE, 255);
                cv.stroke_round(cxp, cyp, 56, 70, 9, BORDER, 220, 1.0);
                cv.fill_round(cxp + 40, cyp, 16, 16, 4, SIDEBAR, 255);
                for r in 0..4 {
                    cv.fill_rect((cxp + 10) as usize, (cyp + 26 + r * 9) as usize, 36, 3, (216, 218, 224));
                }
            }
            let name = e.path.rsplit('/').next().unwrap_or(&e.path);
            font::draw_centered(cv, name, cxp - 24, cyp + 76, 104, INK, F_SMALL, false);
            let size = if e.data.len() >= 1024 { format!("{} KB", e.data.len() / 1024) } else { format!("{} B", e.data.len()) };
            font::draw_centered(cv, &size, cxp - 24, cyp + 92, 104, DIM, F_SMALL, false);
        }
    }

    fn render_monitor(&self, cv: &mut Canvas, x: i32, y: i32, w: i32) {
        let s = monitor_sample();
        font::draw(cv, "CPU", x, y, INK, F_HEAD, true);
        let pct = format!("{}% busy", s.busy_pct);
        let pw = font::measure(&pct, F_BODY, false);
        font::draw(cv, &pct, x + w - pw, y + 2, DIM, F_BODY, false);
        let bar_w = w.max(40);
        cv.fill_round(x, y + 30, bar_w, 12, 6, (228, 230, 236), 255);
        cv.fill_round(x, y + 30, (bar_w * s.busy_pct as i32 / 100).max(10), 12, 6, SWATCHES[1], 255);

        let mut yy = y + 62;
        font::draw(cv, "Processes", x, yy, INK, F_HEAD, true);
        yy += 30;
        let cols = [0, w * 40 / 100, w * 54 / 100, w * 74 / 100, w * 86 / 100];
        for (i, head) in ["Name", "PID", "State", "CPU", "Memory"].iter().enumerate() {
            font::draw(cv, head, x + cols[i], yy, DIM, F_SMALL, true);
        }
        yy += 22;
        cv.fill_rect(x as usize, yy as usize - 4, w as usize, 1, BORDER);
        for row in s.rows.iter().take(9) {
            font::draw(cv, &row.name, x + cols[0], yy, INK, F_BODY, false);
            font::draw(cv, &row.pid, x + cols[1], yy, SUBINK, F_BODY, false);
            font::draw(cv, row.state, x + cols[2], yy, SUBINK, F_BODY, false);
            font::draw(cv, &format!("{}%", row.cpu_pct), x + cols[3], yy, SUBINK, F_BODY, false);
            font::draw(cv, &row.mem, x + cols[4], yy, SUBINK, F_BODY, false);
            yy += 24;
        }

        yy += 10;
        let (free, _u, total) = pmm::stats();
        let used = total - free;
        font::draw(cv, "Memory", x, yy, INK, F_HEAD, true);
        let used_mib = used as u64 * 4096 / (1024 * 1024);
        let m = format!("{} / {} MiB  -  {} cores", used_mib, self.sys.total_mib, self.sys.cores);
        let mw = font::measure(&m, F_BODY, false);
        font::draw(cv, &m, x + w - mw, yy + 2, DIM, F_BODY, false);
        yy += 30;
        let fill = if total > 0 { used as i32 * w / total as i32 } else { 0 };
        cv.fill_round(x, yy, w, 12, 6, (228, 230, 236), 255);
        cv.fill_round(x, yy, fill.max(10), 12, 6, self.accent, 255);
    }

    fn set_slider(&self, cv: &mut Canvas, x: i32, y: i32, frac: f32) {
        let w = 240;
        cv.fill_round(x, y, w, 10, 5, (224, 226, 232), 255);
        let fw = (w as f32 * frac.clamp(0.0, 1.0)) as i32;
        cv.fill_round(x, y, fw.max(10), 10, 5, self.accent, 255);
        let kx = x + fw.clamp(6, w - 6);
        cv.fill_circle(kx, y + 5, 10, WHITE);
        cv.stroke_round(kx - 10, y - 5, 20, 20, 10, (205, 207, 214), 200, 1.0);
    }

    fn set_toggle(&self, cv: &mut Canvas, x: i32, y: i32, on: bool) {
        cv.fill_round(x, y, 52, 30, 15, if on { SWATCHES[1] } else { (202, 204, 210) }, 255);
        let knob = if on { x + 25 } else { x + 3 };
        cv.fill_circle(knob + 12, y + 15, 12, WHITE);
    }

    fn info_rows(&self, cv: &mut Canvas, cx: i32, y: i32, rows: &[(&str, String)]) {
        let mut yy = y;
        for (k, v) in rows {
            font::draw(cv, k, cx, yy, DIM, F_BODY, false);
            font::draw(cv, v, cx + 150, yy, INK, F_BODY, true);
            yy += 40;
        }
    }

    fn render_settings(&self, cv: &mut Canvas, x: i32, y: i32, now: u64) {
        let sideicons = [Icon::Sun, Icon::Monitor, Icon::Speaker, Icon::Wifi, Icon::Gear, Icon::About];
        for (i, name) in SETTINGS_CATS.iter().enumerate() {
            let iy = y + i as i32 * 44;
            let sel = i == self.set_cat;
            if sel {
                cv.fill_round(x, iy, 160, 38, 8, self.accent, 255);
            }
            icon::draw(cv, sideicons[i], x + 10, iy + 7, 22, if sel { WHITE } else { SUBINK });
            font::draw(cv, name, x + 40, iy + 9, if sel { WHITE } else { INK }, F_BODY, false);
        }
        let cx = x + 188;
        match self.set_cat {
            0 => {
                font::draw(cv, "Accent color", cx, y, INK, F_HEAD, true);
                for (i, sw) in SWATCHES.iter().enumerate() {
                    let sx = cx + i as i32 * 46;
                    cv.fill_circle(sx + 18, y + 44 + 18, 17, *sw);
                    if *sw == self.accent {
                        cv.stroke_round(sx, y + 44, 36, 36, 18, *sw, 255, 2.5);
                    }
                }
                font::draw(cv, "Animations", cx, y + 108, INK, F_BODY, false);
                self.set_toggle(cv, cx + 180, y + 104, self.animations);
            }
            1 => {
                font::draw(cv, "Brightness", cx, y, INK, F_HEAD, true);
                self.set_slider(cv, cx, y + 38, self.brightness_frac());
                self.info_rows(cv, cx, y + 86, &[
                    ("Resolution", format!("{} x {}", self.w, self.h)),
                    ("Color depth", "32-bit".to_string()),
                    ("Backend", "GOP framebuffer".to_string()),
                ]);
            }
            2 => {
                font::draw(cv, "Volume", cx, y, INK, F_HEAD, true);
                self.set_slider(cv, cx, y + 38, self.volume);
                font::draw(cv, "Mute", cx, y + 96, INK, F_BODY, false);
                self.set_toggle(cv, cx + 180, y + 92, self.mute);
            }
            3 => {
                for (i, (label, on)) in [("Wi-Fi", self.wifi), ("Bluetooth", self.bt), ("Airplane Mode", self.airplane)].iter().enumerate() {
                    let ry = y + i as i32 * 54;
                    font::draw(cv, label, cx, ry + 6, INK, F_BODY, false);
                    self.set_toggle(cv, cx + 200, ry, *on);
                }
            }
            4 => {
                let (free, _u, total) = pmm::stats();
                let used_mib = (total - free) as u64 * 4096 / (1024 * 1024);
                let secs = now / 1000;
                self.info_rows(cv, cx, y, &[
                    ("Cores", format!("{}", self.sys.cores)),
                    ("Memory", format!("{} / {} MiB", used_mib, self.sys.total_mib)),
                    ("Uptime", fmt_time(secs)),
                    ("Scheduler", "round-robin".to_string()),
                ]);
            }
            _ => {
                cv.blit_rgba_scaled(cx as usize, y as usize, 92, 92, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H);
                font::draw(cv, "QuartzOS 0.1", cx + 112, y + 12, INK, F_BIG, true);
                font::draw(cv, "Built from scratch in Rust.", cx + 112, y + 50, DIM, F_BODY, false);
            }
        }
    }

    fn render_about(&self, cv: &mut Canvas, x: i32, y: i32, now: u64) {
        cv.blit_rgba_scaled(x as usize, y as usize, 120, 120, assets::LOGO_RGBA, assets::LOGO_W, assets::LOGO_H);
        let tx = x + 140;
        font::draw(cv, "QuartzOS", tx, y + 12, INK, 40, true);
        font::draw(cv, "Version 0.1  -  x86-64", tx, y + 60, DIM, F_BODY, false);
        let secs = now / 1000;
        let mut yy = y + 124;
        for (k, v) in [
            ("Chip", format!("{} logical cores", self.sys.cores)),
            ("Memory", format!("{} MiB", self.sys.total_mib)),
            ("Uptime", fmt_time(secs)),
            ("Graphics", format!("{} x {} GOP", self.w, self.h)),
        ] {
            font::draw(cv, k, x, yy, DIM, F_BODY, false);
            font::draw(cv, &v, x + 130, yy, INK, F_BODY, true);
            yy += 36;
        }
    }

    fn render_calc(&self, cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32) {
        // display
        font::draw(cv, "Calculator", x + 20, y + 6, DIM, F_SMALL, true);
        let dw = font::measure(&self.calc_display, 40, true);
        font::draw(cv, &self.calc_display, x + w - 20 - dw, y + 28, INK, 40, true);
        let (gx, gy, gw) = (x + 20, y + 96, w - 40);
        let bw = gw / 4;
        let bh = bw.min(60);
        for (i, key) in CALC_KEYS.iter().enumerate() {
            if key.is_empty() {
                continue;
            }
            let col = (i % 4) as i32;
            let row = (i / 4) as i32;
            let span = if *key == "0" { 2 } else { 1 };
            let bx = gx + col * bw;
            let by = gy + row * bh;
            let is_op = matches!(*key, "/" | "x" | "-" | "+" | "=");
            let is_fn = matches!(*key, "C" | "+/-" | "%");
            let bg = if is_op {
                self.accent
            } else if is_fn {
                (222, 224, 230)
            } else {
                (240, 241, 245)
            };
            let hovered = inside(self.mx, self.my, bx + 3, by + 3, bw * span - 6, bh - 6);
            let bg = if hovered { lighten(bg, 14) } else { bg };
            cv.fill_round(bx + 3, by + 3, bw * span - 6, bh - 6, 12, bg, 255);
            let fg = if is_op { WHITE } else { INK };
            font::draw_centered(cv, key, bx + 3, by + (bh - 22) / 2, bw * span - 6, fg, F_BIG, true);
        }
        let _ = h;
    }

    fn render_clock(&self, cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, now: u64) {
        let dt = rtc::now();
        let r = (w.min(h) / 2 - 40).max(40);
        let (cxp, cyp) = (x + w / 2, y + r + 24);
        cv.fill_circle(cxp, cyp, r + 6, (236, 238, 242));
        cv.fill_circle(cxp, cyp, r, WHITE);
        cv.stroke_round(cxp - r, cyp - r, 2 * r, 2 * r, r, BORDER, 220, 2.0);
        // ticks
        for t in 0..12 {
            let a = t as f32 / 12.0 * TAU;
            let x0 = cxp + (sin(a) * (r - 10) as f32) as i32;
            let y0 = cyp - (cos(a) * (r - 10) as f32) as i32;
            let x1 = cxp + (sin(a) * (r - 2) as f32) as i32;
            let y1 = cyp - (cos(a) * (r - 2) as f32) as i32;
            cv.line(x0, y0, x1, y1, DIM);
        }
        let hf = (dt.hour % 12) as f32 + dt.min as f32 / 60.0;
        let mf = dt.min as f32 + dt.sec as f32 / 60.0;
        let hand = |cv: &mut Canvas, frac: f32, len: i32, col: Rgb| {
            let a = frac * TAU;
            cv.line(cxp, cyp, cxp + (sin(a) * len as f32) as i32, cyp - (cos(a) * len as f32) as i32, col);
        };
        hand(cv, hf / 12.0, r * 1 / 2, INK);
        hand(cv, mf / 60.0, r * 3 / 4, INK);
        hand(cv, dt.sec as f32 / 60.0, r * 3 / 4, self.accent);
        cv.fill_circle(cxp, cyp, 5, self.accent);
        // digital + date
        let tstr = format!("{:02}:{:02}:{:02}", dt.hour, dt.min, dt.sec);
        let tw = font::measure(&tstr, F_BIG, true);
        font::draw(cv, &tstr, cxp - tw / 2, cyp + r + 20, INK, F_BIG, true);
        let dw = font::measure(&self.date, F_BODY, false);
        font::draw(cv, &self.date, cxp - dw / 2, cyp + r + 50, DIM, F_BODY, false);
        let _ = now;
    }

    fn draw_dock(&self, cv: &mut Canvas) {
        let (dx, dy, icon_s, gap, pad) = dock_geom(self.w, self.h);
        let n = DOCK.len() as i32;
        let dw = n * icon_s + (n - 1) * gap + pad * 2;
        let dh = icon_s + pad * 2;
        soft_shadow(cv, dx, dy, dw, dh, 20);
        cv.mica(dx, dy, dw, dh, 20, &self.blur, FROST, 160);
        cv.stroke_round(dx, dy, dw, dh, 20, WHITE, 85, 1.0);
        for (slot, &app) in DOCK.iter().enumerate() {
            let ix = dx + pad + slot as i32 * (icon_s + gap);
            let iy = dy + pad;
            let grow = if inside(self.mx, self.my, ix, iy - 8, icon_s, icon_s + 8) { 6 } else { 0 };
            self.draw_app_tile(cv, app, ix - grow, iy - grow - grow / 2, icon_s + grow * 2);
            if self.app_running(app) {
                cv.fill_circle(ix + icon_s / 2, dy + dh - 3, 2, (70, 70, 78));
            }
        }
    }

    fn draw_app_tile(&self, cv: &mut Canvas, app: usize, x: i32, y: i32, s: i32) {
        let (w, h, rgba) = match app_icon(app) {
            Some(fi) => assets::APP_ICONS[fi],
            None => (assets::LOGO_W, assets::LOGO_H, assets::LOGO_RGBA),
        };
        cv.blit_rgba_scaled(x as usize, y as usize, s as usize, s as usize, rgba, w, h);
    }

    fn draw_app_library(&self, cv: &mut Canvas) {
        let p = self.lib_pos;
        cv.fill_rect_blend(0, 0, self.w as usize, self.h as usize, (14, 15, 22), (p * 200.0) as u8);
        // search field
        let sw = 360;
        let sx = self.w / 2 - sw / 2;
        cv.fill_round(sx, 70, sw, 40, 20, (255, 255, 255), (p * 50.0) as u8);
        cv.stroke_round(sx, 70, sw, 40, 20, WHITE, (p * 120.0) as u8, 1.0);
        icon::draw(cv, Icon::Search, sx + 14, 80, 20, (235, 235, 240));
        font::draw(cv, "Search", sx + 44, 80, (210, 212, 220), F_BODY, false);

        let cols = NAPPS.min(5) as i32;
        let cell = 140;
        let tile = 86;
        let gw = cols * cell;
        let gx = self.w / 2 - gw / 2;
        let gy = 170;
        for app in 0..NAPPS {
            let col = app as i32 % cols;
            let row = app as i32 / cols;
            let cxp = gx + col * cell + (cell - tile) / 2;
            let cyp = gy + row * (cell + 20);
            // scale/fade in
            let scale = 0.6 + 0.4 * p;
            let ts = (tile as f32 * scale) as i32;
            let ox = cxp + (tile - ts) / 2;
            let oy = cyp + (tile - ts) / 2;
            let hovered = inside(self.mx, self.my, cxp, cyp, tile, tile);
            if hovered {
                cv.fill_round(cxp - 10, cyp - 10, tile + 20, tile + 44, 20, WHITE, (p * 30.0) as u8);
            }
            self.draw_app_tile(cv, app, ox, oy, ts);
            if p > 0.6 {
                font::draw_centered(cv, APP_NAMES[app], cxp - 20, cyp + tile + 8, tile + 40, WHITE, F_SMALL, false);
            }
        }
    }

    fn lib_hit(&self, mx: i32, my: i32) -> Option<usize> {
        let cols = NAPPS.min(5) as i32;
        let cell = 140;
        let tile = 86;
        let gw = cols * cell;
        let gx = self.w / 2 - gw / 2;
        let gy = 170;
        for app in 0..NAPPS {
            let col = app as i32 % cols;
            let row = app as i32 / cols;
            let cxp = gx + col * cell + (cell - tile) / 2;
            let cyp = gy + row * (cell + 20);
            if inside(mx, my, cxp, cyp, tile, tile) {
                return Some(app);
            }
        }
        None
    }

    fn draw_ripples(&self, cv: &mut Canvas, now: u64) {
        for &(x, y, t) in &self.ripples {
            let dt = now.wrapping_sub(t) as f32 / 460.0;
            if dt >= 1.0 {
                continue;
            }
            let r = (6.0 + dt * 26.0) as i32;
            let a = ((1.0 - dt) * 120.0) as u8;
            cv.stroke_round(x - r, y - r, 2 * r, 2 * r, r, WHITE, a, 2.0);
        }
    }

}

// ---------- system monitor sampling ----------

struct MonRow {
    name: String,
    pid: String,
    state: &'static str,
    cpu_pct: u64,
    mem: String,
}

struct MonSnapshot {
    busy_pct: u64,
    rows: Vec<MonRow>,
}

struct MonState {
    at_ms: u64,
    total: u64,
    idle: u64,
    kernel: u64,
    per_pid: Vec<(u64, u64)>,
    cached: Option<MonSnapshot>,
}

static MON: crate::sync::IrqMutex<MonState> =
    crate::sync::IrqMutex::new(MonState { at_ms: 0, total: 0, idle: 0, kernel: 0, per_pid: Vec::new(), cached: None });

/// CPU shares measured from scheduler tick counts over ~1 s windows.
fn monitor_sample() -> MonSnapshot {
    let now = apic::now_ms();
    let procs = crate::process::list();
    let (total, idle) = sched::tick_totals();
    let kernel = sched::kernel_ticks();
    let mut m = MON.lock();
    let fresh = m.cached.is_none() || now.wrapping_sub(m.at_ms) >= 1000;
    if fresh {
        let dt = total.saturating_sub(m.total).max(1);
        let pct = |d: u64| (d * 100 / dt).min(100);
        let busy_pct = 100u64.saturating_sub(pct(idle.saturating_sub(m.idle)));
        let mut rows = Vec::new();
        rows.push(MonRow {
            name: "kernel (desktop)".to_string(),
            pid: "0".to_string(),
            state: "running",
            cpu_pct: pct(kernel.saturating_sub(m.kernel)),
            mem: format!("{} MiB", crate::heap::HEAP_SIZE / (1 << 20)),
        });
        for p in &procs {
            let prev = m.per_pid.iter().find(|(pid, _)| *pid == p.pid).map_or(p.cpu_ticks, |&(_, t)| t);
            rows.push(MonRow {
                name: p.name_str().to_string(),
                pid: format!("{}", p.pid),
                state: match p.state {
                    quartz_abi::pstate::RUNNING => "running",
                    quartz_abi::pstate::READY => "ready",
                    quartz_abi::pstate::BLOCKED => "waiting",
                    quartz_abi::pstate::SLEEPING => "sleeping",
                    _ => "exited",
                },
                cpu_pct: pct(p.cpu_ticks.saturating_sub(prev)),
                mem: format!("{} KiB", p.mem_pages * 4),
            });
        }
        m.at_ms = now;
        m.total = total;
        m.idle = idle;
        m.kernel = kernel;
        m.per_pid = procs.iter().map(|p| (p.pid, p.cpu_ticks)).collect();
        m.cached = Some(MonSnapshot { busy_pct, rows });
    }
    let c = m.cached.as_ref().unwrap();
    MonSnapshot {
        busy_pct: c.busy_pct,
        rows: c
            .rows
            .iter()
            .map(|r| MonRow { name: r.name.clone(), pid: r.pid.clone(), state: r.state, cpu_pct: r.cpu_pct, mem: r.mem.clone() })
            .collect(),
    }
}

// ---------- helpers ----------

const TAU: f32 = core::f32::consts::PI * 2.0;

fn fmt_time(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

fn fmt_num(v: f64) -> String {
    let i = v as i64;
    if i as f64 == v {
        return format!("{i}");
    }
    let s = format!("{v}");
    if s.len() > 12 {
        s[..12].to_string()
    } else {
        s
    }
}

fn lighten(c: Rgb, d: u8) -> Rgb {
    (c.0.saturating_add(d), c.1.saturating_add(d), c.2.saturating_add(d))
}

fn inside(px: i32, py: i32, x: i32, y: i32, w: i32, h: i32) -> bool {
    px >= x && px < x + w && py >= y && py < y + h
}

fn raise(z: &mut Vec<usize>, app: usize) {
    z.retain(|&a| a != app);
    z.push(app);
}

fn soft_shadow(cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, radius: i32) {
    // Only the ring outside the panel is visible; skip the covered interior.
    let hole = (x + radius, y + radius, (w - 2 * radius).max(0), (h - 2 * radius).max(0));
    for i in 1..=5i32 {
        let a = (20 - i * 3).max(4) as u8;
        cv.fill_round_ring(x - i, y - i + 5, w + 2 * i, h + 2 * i, radius + i, (0, 0, 0), a, hole);
    }
}

fn dock_geom(w: i32, h: i32) -> (i32, i32, i32, i32, i32) {
    let (icon, gap, pad) = (54i32, 18i32, 12i32);
    let n = DOCK.len() as i32;
    let dw = n * icon + (n - 1) * gap + pad * 2;
    (w / 2 - dw / 2, h - icon - pad * 2 - 14, icon, gap, pad)
}

fn dock_hit(mx: i32, my: i32, w: i32, h: i32) -> Option<usize> {
    let (dx, dy, icon, gap, pad) = dock_geom(w, h);
    for (slot, &app) in DOCK.iter().enumerate() {
        if inside(mx, my, dx + pad + slot as i32 * (icon + gap), dy + pad - 8, icon, icon + 8) {
            return Some(app);
        }
    }
    None
}

// tiny trig (no libm), good for angles we use
fn cos(x: f32) -> f32 {
    sin(x + core::f32::consts::FRAC_PI_2)
}
fn sin(x: f32) -> f32 {
    let mut x = x % TAU;
    if x > core::f32::consts::PI {
        x -= TAU;
    } else if x < -core::f32::consts::PI {
        x += TAU;
    }
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 + x2 * x2 / 120.0 - x2 * x2 * x2 / 5040.0)
}
