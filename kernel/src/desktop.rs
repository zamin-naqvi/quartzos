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

const NAPPS: usize = 18;
const TITLE_H: i32 = 38;
const NOTIF_W: i32 = 360;
const CAL_W: i32 = 316;
const CAL_H: i32 = 410;

/// A rectangle (x, y, w, h).
type R = (i32, i32, i32, i32);

/// Desktop preferences file (kept on the data disk with the rest of home/).
const PREFS: &str = "home/.config/desktop.conf";

const APP_NAMES: [&str; NAPPS] = ["Terminal", "Files", "Task Manager", "Settings", "About", "Calculator", "Clock", "Notes", "Calendar", "Paint", "Camera", "Photos", "Music", "Install QuartzOS", "App Store", "Videos", "Downloads", "Chrome"];

/// Apps that are separate user-space programs. Launching one spawns the
/// program, which opens its own window over the window protocol. The built-in
/// window with the same id (if any) is only a fallback if the program can't
/// start.
const PROGRAMS: [(usize, &str); 16] = [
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
    (13, "bin/installer"),
    (14, "bin/store"),
    (15, "bin/videos"),
    (16, "bin/downloads"),
    (17, "bin/chrome"),
];

/// Names of the settings in `desktop.conf`.
const PREF_KEYS: [(&str, u32); 35] = [
    ("accent", win::S_ACCENT),
    ("animations", win::S_ANIMATIONS),
    ("transitions", win::S_TRANSITIONS),
    ("cursor_theme", win::S_CURSOR_THEME),
    ("brightness", win::S_BRIGHTNESS),
    ("volume", win::S_VOLUME),
    ("mute", win::S_MUTE),
    ("wallpaper", win::S_WALLPAPER),
    ("text_size", win::S_TEXT_SIZE),
    ("bold_text", win::S_BOLD_TEXT),
    ("do_not_disturb", win::S_DND),
    ("banners", win::S_BANNERS),
    ("night_light", win::S_NIGHT),
    ("night_warmth", win::S_NIGHT_WARMTH),
    ("dock_size", win::S_DOCK_SIZE),
    ("clock_24h", win::S_CLOCK_24H),
    ("auto_lock", win::S_AUTO_LOCK),
    ("reduce_transparency", win::S_REDUCE_TRANSPARENCY),
    ("pointer_speed", win::S_POINTER_SPEED),
    ("window_glass", win::S_WINDOW_GLASS),
    ("blur", win::S_BLUR),
    ("cursor_size", win::S_CURSOR_SIZE),
    ("launcher", win::S_LAUNCHER),
    ("open_animation", win::S_OPEN_ANIM),
    ("top_bar", win::S_TOPBAR),
    ("minimize_effect", win::S_MIN_EFFECT),
    ("apps_removed", win::S_APPS_REMOVED),
    ("dock_hover", win::S_DOCK_HOVER),
    ("bar_hover", win::S_BAR_HOVER),
    ("natural_scroll", win::S_NATURAL_SCROLL),
    ("tap_to_click", win::S_TAP_CLICK),
    ("key_repeat", win::S_KEY_REPEAT),
    ("show_seconds", win::S_SHOW_SECONDS),
    ("lock_notifications", win::S_LOCK_NOTIFS),
    ("bar_date", win::S_BAR_DATE),
];

/// The value of setting `key` in `s` (as sent with `SET_SETTING`).
fn setting_value(s: &win::Settings, key: u32) -> u32 {
    match key {
        win::S_ACCENT => s.accent,
        win::S_ANIMATIONS => s.animations as u32,
        win::S_TRANSITIONS => s.transitions as u32,
        win::S_CURSOR_THEME => s.cursor_theme,
        win::S_BRIGHTNESS => s.brightness,
        win::S_VOLUME => s.volume,
        win::S_MUTE => s.mute as u32,
        win::S_WALLPAPER => s.wallpaper,
        win::S_TEXT_SIZE => s.text_size,
        win::S_BOLD_TEXT => s.bold_text as u32,
        win::S_DND => s.dnd as u32,
        win::S_BANNERS => s.banners as u32,
        win::S_NIGHT => s.night as u32,
        win::S_NIGHT_WARMTH => s.night_warmth,
        win::S_DOCK_SIZE => s.dock_size,
        win::S_CLOCK_24H => s.clock_24h as u32,
        win::S_AUTO_LOCK => s.auto_lock,
        win::S_REDUCE_TRANSPARENCY => s.reduce_transparency as u32,
        win::S_POINTER_SPEED => s.pointer_speed,
        win::S_WINDOW_GLASS => s.window_glass,
        win::S_BLUR => s.blur,
        win::S_CURSOR_SIZE => s.cursor_size,
        win::S_LAUNCHER => s.launcher,
        win::S_OPEN_ANIM => s.open_anim,
        win::S_TOPBAR => s.topbar,
        win::S_MIN_EFFECT => s.min_effect,
        win::S_DOCK_HOVER => s.dock_hover,
        win::S_BAR_HOVER => s.bar_hover,
        win::S_NATURAL_SCROLL => s.natural_scroll,
        win::S_TAP_CLICK => s.tap_click,
        win::S_KEY_REPEAT => s.key_repeat,
        win::S_SHOW_SECONDS => s.show_seconds,
        win::S_LOCK_NOTIFS => s.lock_notifs,
        win::S_BAR_DATE => s.bar_date,
        win::S_APPS_REMOVED => s.apps_removed,
        _ => 0,
    }
}

/// An app's icon as (w, h, RGBA), for widgets.
pub(crate) fn app_icon_rgba(app: usize) -> Option<(usize, usize, &'static [u8])> {
    app_icon(app).map(|i| assets::APP_ICONS[i])
}

pub(crate) fn app_name(app: usize) -> &'static str {
    APP_NAMES.get(app).copied().unwrap_or("App")
}

/// The QuartzOS mark (a faceted crystal) in one colour, `size` px square.
fn draw_mark(cv: &mut Canvas, x: i32, y: i32, size: i32, c: Rgb, a: u8) {
    let Some(&(px, cov)) = assets::MARKS.iter().min_by_key(|(p, _)| (*p as i32 - size).abs()) else { return };
    let off = (size - px as i32) / 2;
    for j in 0..px {
        let yy = y + off + j as i32;
        if yy < 0 {
            continue;
        }
        for i in 0..px {
            let v = cov[j * px + i];
            let xx = x + off + i as i32;
            if v > 0 && xx >= 0 {
                cv.blend(xx as usize, yy as usize, c, (v as u32 * a as u32 / 255) as u8);
            }
        }
    }
}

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
        15 => Some(12),
        16 => Some(13),
        17 => Some(14),
        _ => None,
    }
}

// which apps sit in the dock, left-to-right
const DOCK: [usize; 16] = [0, 1, 17, 11, 15, 12, 16, 10, 7, 8, 9, 5, 6, 2, 14, 3];

/// Apps removed with the App Store (bit per app id).
static REMOVED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Apps that can't be removed: Terminal, Files, Settings, About, the
/// installer and the App Store itself.
pub(crate) const SYSTEM_APPS: u32 = 1 << 0 | 1 << 1 | 1 << 3 | 1 << 4 | 1 << 13 | 1 << 14;

fn removed(app: usize) -> bool {
    REMOVED.load(core::sync::atomic::Ordering::Relaxed) & (1 << app) != 0
}

/// The dock's apps right now (pinned, not removed).
fn dock_apps() -> Vec<usize> {
    DOCK.iter().copied().filter(|&a| !removed(a)).collect()
}

/// The App Library's apps (the installer only on the live stick).
fn library_apps() -> Vec<usize> {
    (0..NAPPS).filter(|&a| !removed(a) && (a != 13 || crate::install::live())).collect()
}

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
    /// Open Settings at a page (Settings' own page names).
    SettingsPage(&'static str),
    ShowDesktop,
    ToggleDnd,
    ToggleNight,
}

/// The icon shown before a menu item.
fn menu_icon(a: MenuAct) -> Icon {
    match a {
        MenuAct::Launch(0) => Icon::TerminalLine,
        MenuAct::Launch(1) => Icon::FolderLine,
        MenuAct::Launch(2) => Icon::Pulse,
        MenuAct::Launch(3) => Icon::Gear,
        MenuAct::Launch(4) => Icon::InfoLine,
        MenuAct::Launch(7) => Icon::NotePen,
        MenuAct::Launch(13) => Icon::Drives,
        MenuAct::Launch(14) => Icon::Grid,
        MenuAct::Launch(_) => Icon::Eye,
        MenuAct::Minimize(_) => Icon::Minus,
        MenuAct::Maximize(_) => Icon::CornersOut,
        MenuAct::Close(_) => Icon::Close,
        MenuAct::QuitApp(_) => Icon::Power,
        MenuAct::Lock => Icon::LockLine,
        MenuAct::EditWidgets => Icon::Grid,
        MenuAct::WidgetSize(_) => Icon::CornersOut,
        MenuAct::WidgetNext(_) => Icon::CaretRight,
        MenuAct::WidgetRemove(_) => Icon::Trash,
        MenuAct::SettingsPage("appearance") => Icon::Image,
        MenuAct::SettingsPage("display") => Icon::Display,
        MenuAct::SettingsPage(_) => Icon::Gear,
        MenuAct::ShowDesktop => Icon::Desktop,
        MenuAct::ToggleDnd => Icon::BellSlash,
        MenuAct::ToggleNight => Icon::MoonStars,
    }
}

/// A right-click menu.
struct Menu {
    x: i32,
    y: i32,
    w: i32,
    items: Vec<(String, Option<MenuAct>)>, // None = separator
}

const MENU_ROW: i32 = 32;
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
    /// Minimizing or restoring right now (drawn with the genie effect).
    genie: bool,
    prev_min: bool,
    /// Genie start time and the rectangle it started from (it runs for a
    /// fixed time, however slow the frames are).
    genie_t0: u64,
    genie_from: (f32, f32, f32, f32),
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
            genie: false,
            prev_min: false,
            genie_t0: 0,
            genie_from: (0.0, 0.0, 0.0, 0.0),
        }
    }
    fn rect(&self) -> (i32, i32, i32, i32) {
        (self.ax as i32, self.ay as i32, self.aw as i32, self.ah as i32)
    }
}

/// Marks that the first-start welcome was finished.
const ONBOARDED: &str = "home/.config/onboarded";
/// The name the user gave (the shell prompt uses it too).
const USER_NAME: &str = "home/.config/user.name";

/// The first-start welcome: 0 the wordmark, 1 your name, 2 a colour,
/// 3 all set.
struct Onboard {
    step: u8,
    /// when this step began
    t0: u64,
    /// when the welcome began
    start: u64,
    name: String,
    last_frame: u64,
}

struct Notif {
    title: String,
    body: String,
    /// The launcher app that posted it (None = the system).
    app: Option<usize>,
    /// When it arrived (ms since boot).
    at: u64,
}

/// Dock icon size in px (Settings > Desktop & Dock).
static DOCK_ICON: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(54);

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
    /// The Control Centre's controls (editable layout).
    cc: crate::ctlcenter::Cc,
    /// A notification banner is on screen (to repaint when it goes).
    toast_shown: bool,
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
    /// Text size step 0..3 (1 = default) and bold text.
    text_size: u32,
    bold_text: bool,
    /// Show banners for new notifications.
    banners: bool,
    night: bool,
    night_warmth: u32,
    dock_size: u32,
    clock_24h: bool,
    /// Lock after this many idle minutes (0 = never).
    auto_lock: u32,
    reduce_transparency: bool,
    pointer_speed: u32,
    window_glass: u32,
    blur_px: u32,
    cursor_size: u32,
    launcher: u32,
    open_anim: u32,
    topbar: u32,
    min_effect: u32,
    dock_hover: u32,
    bar_hover: u32,
    natural_scroll: bool,
    tap_click: bool,
    key_repeat: u32,
    show_seconds: bool,
    lock_notifs: bool,
    bar_date: bool,
    /// Blur strength changed: rebuild the glass layer at this time (a slider
    /// sends many values; only the last one is rendered).
    blur_due: Option<u64>,
    /// A dock icon was pressed: no previews for it until the pointer leaves.
    preview_block: Option<usize>,
    /// Calendar panel under the clock.
    cal_open: bool,
    cal_pos: f32,
    /// Months away from today's month shown in the calendar panel.
    cal_shift: i32,
    /// Animated dock icon scale per slot (hover effects).
    dock_scale: [f32; 16],
    /// Animated hover highlight per top bar item.
    bar_glow: [f32; 8],
    /// The clock in the top bar (with seconds when chosen).
    bar_time: String,
    /// A hover effect (dock, top bar) is still easing.
    fx_moving: bool,
    /// Volume indicator: when it was last shown.
    osd_at: u64,
    /// memfs restore count last seen (home/ came from a USB stick).
    restores_seen: u64,
    /// Rebuilding the custom wallpaper's pixels from its photo (at boot).
    wall_regen: Option<u64>,
    /// Last idle-animation frame of the lock screen.
    lock_frame: u64,
    /// First-start welcome on an installed system.
    onboard: Option<Onboard>,
    /// Dock icon whose windows are being previewed.
    preview_app: Option<usize>,
    /// 0 built-in wallpaper, 1 the custom picture file.
    wallpaper: u32,
    /// Last keyboard/mouse activity (for auto-lock).
    last_input: u64,
    /// The wallpaper choice changed: rebuild the layers next frame.
    wall_reload: bool,
    /// Lock/unlock animation in progress: (locking, start time).
    lock_anim: Option<(bool, u64)>,
    /// Lock screen background (wallpaper with depth), built per wallpaper.
    lock_bg: Vec<u32>,
    /// Swipe-up in progress on the lock screen: (press y, time).
    drag_unlock: Option<(i32, u64)>,
    /// home/input.log: log version last written, and when.
    ilog_saved: u64,
    ilog_at: u64,
    ps2_reported: bool,
    ps2_late: bool,
    ps2_packets: u64,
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
    crate::process::set_display(w as u32, h as u32);

    let mut shell = Shell::new(w, h, Sys { cores, total_mib });
    let (bg, blur) = cv.wallpaper_layers(assets::WALL_RGB, assets::WALL_W, assets::WALL_H);
    shell.bg = bg;
    shell.blur = blur;
    shell.build_lock_layer(&mut cv);
    if h >= 1000 {
        // native resolution on a big screen: default to a larger dock
        // (a saved preference still wins)
        shell.apply_setting(win::S_DOCK_SIZE, 2);
    }
    shell.load_prefs();
    shell.widgets.load();
    shell.cc.load();
    if !crate::install::live() && crate::memfs::read(ONBOARDED).is_none() {
        shell.start_onboarding();
    }
    shell.build_cursor();
    shell.notify("Welcome to QuartzOS", "your desktop is ready");
    if crate::install::live() {
        shell.notify_from(Some(13), "Install QuartzOS", "Put QuartzOS on this computer's disk");
    }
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
        if shell.wall_reload {
            shell.rebuild_wallpaper(&cv);
            shell.build_lock_layer(&mut cv);
        }
        if shell.dirty {
            let t = apic::now_ms();
            shell.draw(&mut cv, now);
            cv.present_diff();
            perf_ms += apic::now_ms() - t;
            perf_frames += 1;
            // the diff may have painted over the pointer: draw it again
            cv.cursor_after_present();
            shell.dirty = false;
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
            Win::new(cx - 250, 96, 500, 480),
            Win::new(cx - 170, 130, 340, 470),
            Win::new(cx - 210, 120, 420, 420),
            Win::new(cx - 210, 120, 420, 420), // Notes: program only
            Win::new(cx - 210, 120, 420, 420), // Calendar: program only
            Win::new(cx - 210, 120, 420, 420), // Paint: program only
            Win::new(cx - 210, 120, 420, 420), // Camera: program only
            Win::new(cx - 210, 120, 420, 420), // Photos: program only
            Win::new(cx - 210, 120, 420, 420), // Music: program only
            Win::new(cx - 210, 120, 420, 420), // Installer: program only
            Win::new(cx - 210, 120, 420, 420), // App Store: program only
            Win::new(cx - 210, 120, 420, 420), // Videos: program only
            Win::new(cx - 210, 120, 420, 420), // Downloads: program only
            Win::new(cx - 210, 120, 420, 420), // Chrome: program only
        ];
        let port = match Port::create(win::PORT) {
            Ok(p) => Some(p),
            Err(e) => {
                crate::serial_println!("desktop: cannot register {}: {:?}", win::PORT, e);
                None
            }
        };
        // big screens (drawn at native resolution): roomier built-in windows
        if h >= 1000 {
            for wn in wins.iter_mut() {
                let (nw, nh) = (wn.nw * 5 / 4, wn.nh * 5 / 4);
                *wn = Win::new((w - nw) / 2, (wn.ny * 5 / 4).min(h - nh - 120).max(60), nw, nh);
            }
        }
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
            cc: crate::ctlcenter::Cc::new(),
            toast_shown: false,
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
            text_size: 1,
            bold_text: false,
            banners: true,
            night: false,
            night_warmth: 50,
            dock_size: 1,
            clock_24h: true,
            auto_lock: 0,
            reduce_transparency: false,
            pointer_speed: 100,
            window_glass: 35,
            blur_px: 20,
            cursor_size: 100,
            launcher: 0,
            open_anim: 0,
            topbar: 0,
            min_effect: 0,
            dock_hover: 0,
            bar_hover: 1,
            natural_scroll: true,
            tap_click: true,
            key_repeat: 1,
            show_seconds: false,
            lock_notifs: true,
            bar_date: true,
            blur_due: None,
            preview_block: None,
            cal_open: false,
            cal_pos: 0.0,
            cal_shift: 0,
            dock_scale: [1.0; 16],
            bar_glow: [0.0; 8],
            bar_time: String::new(),
            fx_moving: false,
            osd_at: 0,
            restores_seen: 0,
            wall_regen: None,
            lock_frame: 0,
            onboard: None,
            preview_app: None,
            wallpaper: 0,
            last_input: 0,
            wall_reload: false,
            lock_anim: None,
            lock_bg: Vec::new(),
            drag_unlock: None,
            ilog_saved: 0,
            ilog_at: 0,
            ps2_reported: false,
            ps2_late: false,
            ps2_packets: 0,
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
        // a new shape (or theme/size): hand the canvas the new sprite
        let key = (self.cursor_shape.index(), cursor::size());
        if self.cursor_force || self.cursor_prev != Some((key.0 as i32, key.1 as i32)) {
            self.cursor_force = false;
            self.cursor_prev = Some((key.0 as i32, key.1 as i32));
            let spr = &self.cursors[key.0];
            cv.set_cursor_sprite(&spr.rgba, cursor::size(), spr.hot);
        }
        cv.pump_cursor();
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
                let c = ctl_capsule(&ctl_rects(x, y, ww));
                return if inside(mx, my, c.0, c.1, c.2, c.3) { Hand } else { Arrow };
            }
            if let Some(e) = &self.ext[i] {
                return match e.cursor {
                    win::CURSOR_HAND => Hand,
                    win::CURSOR_TEXT => Text,
                    win::CURSOR_BRUSH => Brush,
                    _ => Arrow,
                };
            }
            if i == 0 {
                return Text;
            }
            return Arrow;
        }
        if self.bar_items().iter().any(|(r, _)| inside(mx, my, r.0, r.1, r.2, r.3)) {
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
        if let Some(raw) = crate::memfs::read(PREFS) {
            let text = String::from_utf8_lossy(&raw);
            for line in text.lines() {
                let Some((k, v)) = line.split_once('=') else { continue };
                let (k, v) = (k.trim(), v.trim());
                let Some(&(_, key)) = PREF_KEYS.iter().find(|(n, _)| *n == k) else { continue };
                let val = if key == win::S_ACCENT { u32::from_str_radix(v, 16).ok() } else { v.parse::<u32>().ok() };
                if let Some(val) = val {
                    self.apply_setting(key, val);
                }
            }
            crate::serial_println!("desktop: preferences loaded from {PREFS}");
        }
        self.prefs_saved = Some((self.settings_now(), self.dnd));
    }

    fn save_prefs(&self) {
        let s = self.settings_now();
        let mut text = String::from("# QuartzOS desktop preferences (written by the desktop)\n");
        for (name, key) in PREF_KEYS {
            let v = setting_value(&s, key);
            if key == win::S_ACCENT {
                text.push_str(&format!("{name}={v:06x}\n"));
            } else {
                text.push_str(&format!("{name}={v}\n"));
            }
        }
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
            brightness: (self.brightness * 100.0 + 0.5) as u32,
            volume: (self.volume * 100.0 + 0.5) as u32,
            wallpaper: self.wallpaper,
            text_size: self.text_size,
            bold_text: self.bold_text,
            dnd: self.dnd,
            banners: self.banners,
            night: self.night,
            night_warmth: self.night_warmth,
            dock_size: self.dock_size,
            clock_24h: self.clock_24h,
            auto_lock: self.auto_lock,
            reduce_transparency: self.reduce_transparency,
            pointer_speed: self.pointer_speed,
            window_glass: self.window_glass,
            blur: self.blur_px,
            cursor_size: self.cursor_size,
            launcher: self.launcher,
            open_anim: self.open_anim,
            topbar: self.topbar,
            min_effect: self.min_effect,
            mute: self.mute,
            dock_hover: self.dock_hover,
            bar_hover: self.bar_hover,
            natural_scroll: self.natural_scroll as u32,
            tap_click: self.tap_click as u32,
            key_repeat: self.key_repeat,
            show_seconds: self.show_seconds as u32,
            lock_notifs: self.lock_notifs as u32,
            bar_date: self.bar_date as u32,
            apps_removed: REMOVED.load(core::sync::atomic::Ordering::Relaxed),
        }
    }

    /// Change one setting (`win::S_*`), from the Settings app, the Control
    /// Centre or the preferences file.
    fn apply_setting(&mut self, key: u32, v: u32) {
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
            win::S_WALLPAPER => {
                self.wallpaper = v.min(1);
                self.load_wallpaper();
            }
            win::S_TEXT_SIZE => {
                self.text_size = v.min(3);
                font::set_prefs(self.text_size as i32 - 1, self.bold_text);
            }
            win::S_BOLD_TEXT => {
                self.bold_text = v != 0;
                font::set_prefs(self.text_size as i32 - 1, self.bold_text);
            }
            win::S_DND => self.dnd = v != 0,
            win::S_BANNERS => self.banners = v != 0,
            win::S_NIGHT => self.night = v != 0,
            win::S_NIGHT_WARMTH => self.night_warmth = v.min(100),
            win::S_DOCK_SIZE => {
                self.dock_size = v.min(2);
                DOCK_ICON.store([44, 54, 64][self.dock_size as usize], core::sync::atomic::Ordering::Relaxed);
            }
            win::S_CLOCK_24H => {
                self.clock_24h = v != 0;
                self.last_rtc_s = u64::MAX; // re-format the clock now
            }
            win::S_AUTO_LOCK => self.auto_lock = v.min(240),
            win::S_REDUCE_TRANSPARENCY => self.reduce_transparency = v != 0,
            win::S_POINTER_SPEED => {
                self.pointer_speed = v.clamp(40, 250);
                mouse::set_speed(self.pointer_speed);
            }
            win::S_MUTE => self.mute = v != 0,
            win::S_WINDOW_GLASS => self.window_glass = v.min(100),
            win::S_BLUR => {
                self.blur_px = v.min(40);
                crate::gfx::BLUR_RADIUS.store(self.blur_px, core::sync::atomic::Ordering::Relaxed);
                // rebuilt once the slider rests, not for every step
                self.blur_due = Some(apic::now_ms() + 160);
            }
            win::S_CURSOR_SIZE => {
                self.cursor_size = v.clamp(100, 300);
                cursor::set_scale(self.cursor_size);
                self.build_cursor();
            }
            win::S_LAUNCHER => {
                self.launcher = v.min(5);
                LAUNCHER.store(self.launcher, core::sync::atomic::Ordering::Relaxed);
            }
            win::S_OPEN_ANIM => self.open_anim = v.min(2),
            win::S_TOPBAR => {
                self.topbar = v.min(1);
                TOP_INSET.store(if self.topbar == 0 { 40 } else { 54 }, core::sync::atomic::Ordering::Relaxed);
            }
            win::S_MIN_EFFECT => self.min_effect = v.min(1),
            win::S_DOCK_HOVER => self.dock_hover = v.min(4),
            win::S_BAR_HOVER => self.bar_hover = v.min(1),
            win::S_NATURAL_SCROLL => {
                self.natural_scroll = v != 0;
                crate::touch::NATURAL_SCROLL.store(v != 0, core::sync::atomic::Ordering::Relaxed);
            }
            win::S_TAP_CLICK => {
                self.tap_click = v != 0;
                crate::touch::TAP_CLICK.store(v != 0, core::sync::atomic::Ordering::Relaxed);
            }
            win::S_KEY_REPEAT => {
                let v = v.min(2);
                if v != self.key_repeat {
                    self.key_repeat = v;
                    crate::usbhid::REPEAT.store(v, core::sync::atomic::Ordering::Relaxed);
                    kbd::set_repeat(v);
                }
            }
            win::S_SHOW_SECONDS => {
                self.show_seconds = v != 0;
                self.last_rtc_s = u64::MAX;
            }
            win::S_LOCK_NOTIFS => self.lock_notifs = v != 0,
            win::S_BAR_DATE => self.bar_date = v != 0,
            win::S_APPS_REMOVED => {
                REMOVED.store(v & !SYSTEM_APPS, core::sync::atomic::Ordering::Relaxed);
                self.dirty = true;
            }
            win::S_LOCK_NOW => self.lock_screen(),
            win::S_ONBOARD => self.start_onboarding(),
            win::S_EDIT_WIDGETS => {
                self.widgets.editing = true;
                self.cc_open = false;
                self.notif_open = false;
            }
            _ => {}
        }
    }

    /// Rebuild the wallpaper on the next frame (needs the canvas).
    fn load_wallpaper(&mut self) {
        self.wall_reload = true;
    }

    /// (Re)build the wallpaper layers: the custom picture if one is chosen
    /// and readable, else the built-in photo.
    fn rebuild_wallpaper(&mut self, cv: &Canvas) {
        self.wall_reload = false;
        let mut done = false;
        if self.wallpaper == 1 {
            if let Some(raw) = crate::memfs::read(win::WALLPAPER_FILE) {
                let rd = |o: usize| raw.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
                if let (Some(b"QWP1"), Some(w), Some(h)) = (raw.get(0..4), rd(4), rd(8)) {
                    if w > 0 && h > 0 && w <= 4096 && h <= 4096 && raw.len() >= 12 + w * h * 3 {
                        let (bg, blur) = cv.wallpaper_layers(&raw[12..12 + w * h * 3], w, h);
                        self.bg = bg;
                        self.blur = blur;
                        done = true;
                    }
                }
            }
            if !done && self.wall_regen.is_none() {
                // the pixels are not kept on disk: rebuild them from the photo
                crate::serial_println!("desktop: rebuilding the custom wallpaper");
                if crate::process::spawn("bin/settings", &[b"--apply-wallpaper"], None, 0).is_ok() {
                    self.wall_regen = Some(apic::now_ms());
                }
            }
        }
        if !done {
            let (bg, blur) = cv.wallpaper_layers(assets::WALL_RGB, assets::WALL_W, assets::WALL_H);
            self.bg = bg;
            self.blur = blur;
        }
        self.dirty = true;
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

    /// Show an app: bring its newest window forward (never minimize it),
    /// or start it.
    fn launch_or_focus(&mut self, app: usize) {
        if let Some(&top) = self.app_windows(app).last() {
            self.wins[top].min = false;
            raise(&mut self.z, top);
        } else if program_of(app).is_none() && self.wins[app].open {
            self.wins[app].min = false;
            raise(&mut self.z, app);
        } else {
            self.launch(app, None);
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
                    let mut fresh = false;
                    if let Some(e) = self.ext[s].as_mut() {
                        fresh = !e.resizable;
                        e.resizable = true;
                        e.min_w = mw.clamp(120, win::MAX_DIM);
                        e.min_h = mh.clamp(80, win::MAX_DIM);
                    }
                    // On a big screen a new resizable window opens 1.25x
                    // larger (the app redraws at that size, so it stays sharp).
                    if fresh && self.h >= 1000 && !self.wins[s].maxed {
                        let (_, _, aw, ah) = self.work_area();
                        let wn = &mut self.wins[s];
                        let nw = (wn.nw * 5 / 4).min(aw * 9 / 10);
                        let nh = (wn.nh * 5 / 4).min(ah * 9 / 10);
                        let (cx, cy) = (wn.nx + wn.nw / 2, wn.ny + wn.nh / 2);
                        wn.nw = nw;
                        wn.nh = nh;
                        wn.nx = (cx - nw / 2).clamp(10, (self.w - nw - 10).max(10));
                        wn.ny = (cy - nh / 2).clamp(54, (self.h - nh - 90).max(54));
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
                self.apply_setting(key, v);
                self.dirty = true;
            }
            win::NOTIFY => {
                if !self.dnd {
                    crate::hda::chime();
                }
                let text = String::from_utf8_lossy(d.get(4..).unwrap_or(&[])).into_owned();
                let (title, body) = text.split_once('\0').unwrap_or((text.as_str(), ""));
                let title: String = title.chars().take(40).collect();
                let body: String = body.chars().take(160).collect();
                if !title.is_empty() {
                    let pid = self.clients.iter().find(|c| c.cid == cid).map_or(0, |c| c.pid);
                    let app = self.launches.iter().find(|(p, _)| *p == pid).map(|(_, a)| *a);
                    self.notify_from(app, &title, &body);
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
        self.notify_from(None, title, body);
    }

    fn notify_from(&mut self, app: Option<usize>, title: &str, body: &str) {
        let now = apic::now_ms();
        self.notifs.push(Notif { title: title.to_string(), body: body.to_string(), app, at: now });
        if self.notifs.len() > 50 {
            self.notifs.remove(0);
        }
        if !self.dnd && self.banners {
            self.last_toast_at = now;
        }
    }

    fn refresh_clock(&mut self, now: u64) {
        let s = now / 1000;
        if s == self.last_rtc_s {
            return;
        }
        self.last_rtc_s = s;
        let dt = rtc::now();
        let h12 = if dt.hour % 12 == 0 { 12 } else { dt.hour % 12 };
        let ampm = if dt.hour < 12 { "AM" } else { "PM" };
        self.clock = if self.clock_24h { format!("{:02}:{:02}", dt.hour, dt.min) } else { format!("{}:{:02} {}", h12, dt.min, ampm) };
        self.bar_time = match (self.show_seconds, self.clock_24h) {
            (false, _) => self.clock.clone(),
            (true, true) => format!("{:02}:{:02}:{:02}", dt.hour, dt.min, dt.sec),
            (true, false) => format!("{}:{:02}:{:02} {}", h12, dt.min, dt.sec, ampm),
        };
        self.date = format!(
            "{} {} {}",
            rtc::WDAY[dt.wday as usize % 7],
            rtc::MONTH[(dt.month as usize).saturating_sub(1).min(11)],
            dt.day
        );
    }

    /// Top of the launcher when it sits at the bottom (else the screen bottom).
    fn dock_top(&self) -> i32 {
        let (p, _) = launcher_layout(self.w, self.h);
        match launcher() {
            L_DOCK | L_WORKBENCH | L_SHELF => p.1,
            _ => self.h,
        }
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
        let w = items.iter().map(|(t, _)| font::measure(t, F_MENU, false)).max().unwrap_or(80) + 70;
        let w = w.max(200);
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
            MenuAct::Lock => self.lock_screen(),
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
            MenuAct::SettingsPage(page) => {
                if self.app_windows(3).is_empty() {
                    if let Ok(pid) = crate::process::spawn("bin/settings", &[page.as_bytes()], None, 0) {
                        self.launches.push((pid, 3));
                    }
                } else {
                    self.launch_or_focus(3);
                }
            }
            MenuAct::ShowDesktop => {
                for i in 0..self.wins.len() {
                    if self.wins[i].open {
                        self.wins[i].min = true;
                    }
                }
            }
            MenuAct::ToggleDnd => self.dnd = !self.dnd,
            MenuAct::ToggleNight => self.night = !self.night,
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
        let any_open = (0..self.wins.len()).any(|i| self.wins[i].open && !self.wins[i].min);
        let mut items = Vec::new();
        if crate::install::live() {
            items.push((String::from("Install QuartzOS..."), Some(MenuAct::Launch(13))));
            items.push((String::new(), None));
        }
        items.extend([
            (String::from("Change Wallpaper..."), Some(MenuAct::SettingsPage("appearance"))),
            (String::from("Edit Widgets"), Some(MenuAct::EditWidgets)),
            (String::from("Display Settings..."), Some(MenuAct::SettingsPage("display"))),
            (String::new(), None),
            (String::from("New Note"), Some(MenuAct::Launch(7))),
            (String::from("Open Files"), Some(MenuAct::Launch(1))),
            (String::from("Open Terminal"), Some(MenuAct::Launch(0))),
            (String::from("Task Manager"), Some(MenuAct::Launch(2))),
            (String::new(), None),
        ]);
        if any_open {
            items.push((String::from("Show Desktop"), Some(MenuAct::ShowDesktop)));
        }
        items.push((String::from(if self.dnd { "Turn Off Do Not Disturb" } else { "Do Not Disturb" }), Some(MenuAct::ToggleDnd)));
        items.push((String::from(if self.night { "Turn Off Night Light" } else { "Night Light" }), Some(MenuAct::ToggleNight)));
        items.push((String::new(), None));
        items.push((String::from("Settings"), Some(MenuAct::Launch(3))));
        items.push((String::from("About QuartzOS"), Some(MenuAct::Launch(4))));
        items.push((String::from("Lock Screen"), Some(MenuAct::Lock)));
        self.open_menu(mx, my, items);
    }

    fn draw_menu(&self, cv: &mut Canvas) {
        let Some(m) = &self.menu else { return };
        let h = Self::menu_height(m);
        soft_shadow(cv, m.x, m.y, m.w, h, 10);
        self.glass(cv, m.x, m.y, m.w, h, 10, (250, 250, 252), 228);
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
                cv.fill_round(m.x + 6, y + 1, m.w - 12, MENU_ROW - 2, 7, self.accent, 255);
            }
            let fg = if hot { WHITE } else { INK };
            if let Some(act) = a {
                icon::draw(cv, menu_icon(*act), m.x + 16, y + (MENU_ROW - 18) / 2, 18, if hot { WHITE } else { SUBINK });
            }
            font::draw(cv, &ellipsize(label, F_MENU, false, m.w - 60), m.x + 44, y + (MENU_ROW - 16) / 2, fg, F_MENU, false);
            y += MENU_ROW;
        }
    }

    fn work_area(&self) -> (i32, i32, i32, i32) {
        let (p, _) = launcher_layout(self.w, self.h);
        match launcher() {
            L_RAIL_LEFT => (p.2 + 10, top(), self.w - p.2 - 20, self.h - top() - 10),
            L_RAIL_RIGHT => (10, top(), self.w - p.2 - 20, self.h - top() - 10),
            L_DOCK_TOP => (10, p.1 + p.3 + 8, self.w - 20, self.h - p.1 - p.3 - 18),
            L_SHELF => (10, top(), self.w - 20, self.h - top() - 10),
            _ => (10, top(), self.w - 20, self.dock_top() - top() - 8),
        }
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
                if let Some(a) = self.win_app(app).filter(|a| dock_apps().contains(a)) {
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
        let (_, slots) = launcher_layout(self.w, self.h);
        match slots.iter().find(|(a, _)| *a == app) {
            Some((_, r)) => (r.0, r.1, r.2),
            None if launcher() == L_SHELF => {
                let b = shelf_button(self.w, self.h);
                (b.0, b.1, b.2)
            }
            None => (20, 12, 30), // left pill fallback
        }
    }

    fn update(&mut self, now: u64) {
        // the keyboard's volume keys
        let (up, dn, mt) = kbd::take_media();
        if up + dn + mt > 0 {
            let step = 1.0 / 16.0;
            if mt % 2 == 1 {
                self.mute = !self.mute;
            }
            if up > 0 || dn > 0 {
                let v = self.volume + step * up as f32 - step * dn as f32;
                self.volume = ((v * 16.0 + 0.5) as i32).clamp(0, 16) as f32 / 16.0;
                if up > 0 {
                    self.mute = false;
                }
            }
            self.osd_at = now.max(1);
            self.dirty = true;
            if up > 0 || mt > 0 {
                crate::hda::click();
            }
        }
        if self.osd_at != 0 {
            if now.wrapping_sub(self.osd_at) > 1800 {
                self.osd_at = 0;
            }
            self.dirty = true;
        }
        crate::hda::set_volume(if self.mute { 0 } else { (self.volume * 100.0 + 0.5) as u32 });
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
        let (c0, d0, b0) = (self.clock.clone(), self.date.clone(), self.bar_time.clone());
        let tick = {
            let before = self.last_rtc_s;
            self.refresh_clock(now);
            before != self.last_rtc_s
        };
        let clock_app_visible = self.wins[6].open && !self.wins[6].min;
        if self.clock != c0 || self.date != d0 || self.bar_time != b0 || (tick && clock_app_visible) {
            self.dirty = true;
        }
        // home/ was just loaded from a USB stick: take its preferences
        let rs = crate::memfs::restores();
        if rs != self.restores_seen {
            self.restores_seen = rs;
            self.load_prefs();
            self.widgets.load();
            self.cc.load();
            self.dirty = true;
        }
        if let Some(t0) = self.wall_regen {
            if crate::memfs::size(win::WALLPAPER_FILE).is_some() {
                self.wall_regen = Some(u64::MAX);
                self.load_wallpaper();
            } else if t0 != u64::MAX && now.wrapping_sub(t0) > 30_000 {
                self.wall_regen = Some(u64::MAX);
            }
        }
        if self.blur_due.is_some_and(|t| now >= t) {
            self.blur_due = None;
            self.load_wallpaper();
        }
        let (mx, my) = mouse::position();
        self.mx = mx;
        self.my = my;
        let click = mouse::take_click();
        let down = mouse::left_down();
        if (mx, my) != self.last_mouse || click || down || self.last_input == 0 {
            self.last_input = now;
        }
        // Auto-lock after the chosen idle time.
        if !self.locked && self.auto_lock > 0 && now.wrapping_sub(self.last_input) > self.auto_lock as u64 * 60_000 {
            self.lock_screen();
        }
        // PS/2 bytes whose interrupt never arrived (some laptops)
        kbd::drain_i8042();
        // input driver notices and the input log file
        for (t, b) in crate::inputlog::take_notices() {
            self.notify(&t, &b);
            self.dirty = true;
        }
        if self.ps2_packets == 0 && mouse::packets() > 0 {
            self.ps2_packets = mouse::packets();
            crate::ilog!("ps/2: the TrackPoint / PS/2 mouse is sending movement");
        }
        if !self.ps2_late && now > 40_000 {
            self.ps2_late = true;
            crate::ilog!("ps/2 after 40 s: {}", mouse::diag());
        }
        if !self.ps2_reported && now > 12_000 {
            self.ps2_reported = true;
            crate::ilog!("ps/2: {}", mouse::diag());
            crate::ilog!("touch: {}", crate::inputlog::touchpad());
        }
        let v = crate::inputlog::version() ^ crate::serial::klog_version() << 20;
        if v != self.ilog_saved && now.wrapping_sub(self.ilog_at) > 2000 {
            self.ilog_saved = v;
            self.ilog_at = now;
            let _ = crate::memfs::write("home/input.log", crate::inputlog::text().as_bytes(), false);
            let all = crate::serial::klog_text();
            let _ = crate::memfs::write("home/system.log", all.as_bytes(), false);
            // driver lines only, short enough to read with `cat` on screen
            let keys = ["hda", "usb", "xhci", "uvc", "cam", "i2c", "ps/2", "pci : 00", "smp", "apic", "memory map", "heap: ", "home:"];
            let hw: String = all
                .lines()
                .filter(|l| keys.iter().any(|k| l.contains(k)) && !l.contains("selftest"))
                .map(|l| alloc::format!("{l}\n"))
                .collect();
            let _ = crate::memfs::write("home/hardware.log", hw.as_bytes(), false);
        }
        if self.locked && self.animations && self.lock_anim.is_none() && now.wrapping_sub(self.lock_frame) >= 33 {
            self.lock_frame = now;
            self.dirty = true;
        }
        // lock/unlock animation: repaint every frame until it ends
        if let Some((locking, t0)) = self.lock_anim {
            self.dirty = true;
            if now.wrapping_sub(t0) >= lock_ms(locking) {
                self.lock_anim = None;
            }
        }

        self.service_windows(now);
        let shape = self.pick_cursor();
        if shape != self.cursor_shape {
            self.cursor_shape = shape;
            self.cursor_force = true;
        }

        if self.onboard.is_some() {
            self.onboard_update(now, click);
            return;
        }
        if self.locked {
            let key = kbd::pop_char().is_some();
            while kbd::pop_char().is_some() {}
            // swipe up: press, drag the sheet up, let go past a fifth of the
            // screen (a plain click unlocks too)
            if click && self.drag_unlock.is_none() {
                self.drag_unlock = Some((my, now));
            }
            let mut unlock = key;
            if let Some((sy, _)) = self.drag_unlock {
                self.dirty = true;
                if !down {
                    self.drag_unlock = None;
                    let lift = sy - my;
                    if lift > self.h / 5 || lift.abs() < 8 {
                        unlock = true;
                        // continue the lift from where the finger let go
                        let start = (lift.max(0) as f32 / self.h as f32).clamp(0.0, 0.9);
                        let back = ((1.0 - cbrt(1.0 - start)) * lock_ms(false) as f32) as u64;
                        self.lock_anim = self.animations.then_some((false, now.saturating_sub(back)));
                    }
                }
            }
            if unlock {
                self.locked = false;
                self.drag_unlock = None;
                if key {
                    self.lock_anim = self.animations.then_some((false, now));
                }
                self.last_input = now;
                self.last_mouse = (mx, my);
                self.dirty = true;
            }
            return;
        }

        // Windows key: tap = launcher; Win+L lock, Win+D desktop, Win+E
        // Files, Win+I Settings, Win+T Terminal, Win+M Task Manager
        if kbd::take_super_tap() {
            self.lib_open = !self.lib_open;
            self.cc_open = false;
            self.notif_open = false;
            self.dirty = true;
        }
        if let Some(k) = kbd::take_super_key() {
            match k {
                b'l' => self.lock_screen(),
                b'd' => {
                    let any_open = (0..self.wins.len()).any(|i| self.wins[i].open && !self.wins[i].min);
                    for i in 0..self.wins.len() {
                        if self.wins[i].open {
                            self.wins[i].min = any_open;
                        }
                    }
                }
                b'e' => self.launch_or_focus(1),
                b'i' => self.launch_or_focus(3),
                b't' => self.launch_or_focus(0),
                b'm' => self.launch_or_focus(2),
                b'a' => {
                    self.cc_open = !self.cc_open;
                    self.notif_open = false;
                }
                b'n' => {
                    self.notif_open = !self.notif_open;
                    self.cc_open = false;
                }
                _ => {}
            }
            self.dirty = true;
            if self.locked {
                return;
            }
        }

        // keyboard -> focused window (terminal, or a program window)
        let top = self.z.last().copied().filter(|&t| self.wins[t].open && !self.wins[t].min && !self.lib_open);
        let term_focused = top == Some(0);
        let ext_focus = top.and_then(|t| self.ext[t].as_ref().map(|e| (e.client, e.id)));
        while let Some(c) = kbd::pop_char() {
            self.last_input = now;
            if c == 0x1b && (self.menu.is_some() || self.lib_open || self.cc_open || self.notif_open || self.cal_open || self.widgets.editing) {
                // Esc closes the desktop's own overlays first
                if self.widgets.editing && self.menu.is_none() {
                    self.widgets.editing = false;
                    self.widgets.save();
                }
                self.menu = None;
                self.lib_open = false;
                self.cc_open = false;
                self.notif_open = false;
                self.cal_open = false;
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

        // Control Centre: sliders, moving and resizing controls
        if self.cc.dragging() {
            if down && self.cc_open {
                let (cx, cy) = self.cc_origin();
                let (clock, date) = (self.clock.clone(), self.date.clone());
                let ctx = self.cc_ctx(&clock, &date);
                if let Some(a) = self.cc.drag_to(mx - cx, my - cy, &ctx) {
                    self.cc_act(a);
                }
            } else {
                self.cc.release();
            }
            self.dirty = true;
        }
        // notification banner: slide in, then repaint once when it goes
        let tv = self.toast_visible(now);
        if tv != self.toast_shown || (tv && now.wrapping_sub(self.last_toast_at) < 260) {
            self.toast_shown = tv;
            self.dirty = true;
        }

        // dock window previews: open while over the icon or the cards
        let over_icon = dock_hit(mx, my, self.w, self.h).filter(|&a| !self.app_windows(a).is_empty());
        // pressing an icon (to open, focus or minimize) hides its previews
        // until the pointer leaves it
        if down && over_icon.is_some() {
            self.preview_block = over_icon;
        } else if over_icon != self.preview_block {
            self.preview_block = None;
        }
        let over_icon = over_icon.filter(|a| self.preview_block != Some(*a));
        let keep = self.preview_zone().is_some_and(|z| inside(mx, my, z.0, z.1, z.2, z.3)) && self.preview_block.is_none();
        let next = if over_icon.is_some() { over_icon } else if keep { self.preview_app } else { None };
        if next != self.preview_app {
            self.preview_app = next;
            self.dirty = true;
        }
        // hover changes (dock magnify, button/window-control highlight)
        let sig = self.hover_sig();
        if sig != self.hover_sig {
            self.hover_sig = sig;
            self.dirty = true;
        }

        // advance animation physics on a fixed ~16ms cadence
        if now.wrapping_sub(self.last_tick) >= 12 {
            let dt = now.wrapping_sub(self.last_tick).min(80);
            self.last_tick = now;
            let before = self.springs_moving();
            self.tick_springs(dt);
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
        if !near(self.notif_pos, open_t(self.notif_open)) || !near(self.cc_pos, open_t(self.cc_open)) || !near(self.lib_pos, open_t(self.lib_open)) || !near(self.cal_pos, open_t(self.cal_open)) {
            return true;
        }
        if self.fx_moving {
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
                    let k = ctl_rects(x, y, ww).iter().position(|r| inside(self.mx, self.my, r.0, r.1, r.2, r.3)).map_or(9, |k| k as u64);
                    s = s.wrapping_mul(131) ^ (0x7000 + k);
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
        let on = |r: R| inside(self.mx, self.my, r.0, r.1, r.2, r.3);
        if self.cc_open {
            let (cx, cy) = self.cc_origin();
            s = s.wrapping_mul(131) ^ (0xD000 + self.cc.hover_key(self.mx - cx, self.my - cy));
        }
        if self.cal_open {
            let (_, prev, next, open) = self.cal_layout();
            let k = [prev, next, open].iter().position(|&r| on(r)).map_or(9, |k| k as u64);
            // day cells highlight under the pointer
            s = s.wrapping_mul(131) ^ (0x6000 + k) ^ ((self.mx / 20) as u64) << 32 ^ ((self.my / 20) as u64) << 44;
        }
        for w in &self.widgets.list {
            if w.kind == crate::widgets::Kind::Shortcuts {
                if let Some(k) = crate::widgets::shortcut_tiles(w).iter().position(|(_, r)| inside(self.mx, self.my, r.0 - 4, r.1 - 4, r.2 + 8, r.3 + 16)) {
                    s = s.wrapping_mul(131) ^ (0x5000 + k as u64);
                }
            }
        }
        if self.notif_open {
            let (_, clear, cards) = self.notif_layout();
            let k = cards.iter().position(|(_, r)| on(*r)).map_or(99, |k| k as u64);
            let c = cards.iter().any(|(_, r)| on(Self::card_close(*r))) as u64;
            s = s.wrapping_mul(131) ^ (0xE000 + k * 4 + c * 2 + on(clear) as u64);
        }
        if self.preview_app.is_some() {
            let cards = self.dock_previews();
            let k = cards.iter().position(|(_, r)| inside(self.mx, self.my, r.0, r.1, r.2, r.3)).map_or(9, |k| k as u64);
            let b = cards.iter().flat_map(|(_, r)| preview_buttons(*r)).position(|r| inside(self.mx, self.my, r.0, r.1, r.2, r.3)).map_or(31, |k| k as u64);
            s = s.wrapping_mul(131) ^ (0xF000 + k + self.preview_app.unwrap_or(0) as u64 * 16) ^ (b << 24);
        }
        if crate::install::live() {
            let c = self.install_card();
            s = s.wrapping_mul(131) ^ (0x4000 + inside(self.mx, self.my, c.0, c.1, c.2, c.3) as u64);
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

    /// Ease the dock hover effect and the top bar highlights toward where
    /// the pointer is; sets `fx_moving` while anything is still moving.
    fn tick_hover_fx(&mut self, dt: u64) {
        let anim = self.animations;
        let mut moving = false;
        // top bar
        let hovered = self.bar_items().iter().position(|(r, b)| *b != Bar::AppName && inside(self.mx, self.my, r.0, r.1, r.2, r.3));
        let kb = ease_keep(dt, 0.62);
        for k in 0..self.bar_glow.len() {
            let t = if hovered == Some(k) && !self.locked { 1.0 } else { 0.0 };
            let c = &mut self.bar_glow[k];
            *c = if anim { *c + (t - *c) * kb } else { t };
            if (t - *c).abs() < 0.01 {
                *c = t;
            }
            moving |= *c != t;
        }
        // dock
        let (p, slots) = launcher_layout(self.w, self.h);
        let style = launcher();
        let vertical = matches!(style, L_RAIL_LEFT | L_RAIL_RIGHT);
        let near = !self.locked && !self.lib_open && self.menu.is_none() && inside(self.mx, self.my, p.0 - 24, p.1 - 36, p.2 + 48, p.3 + 72);
        let hov = dock_hit(self.mx, self.my, self.w, self.h);
        let kd = ease_keep(dt, 0.58);
        for (k, (app, r)) in slots.iter().enumerate().take(self.dock_scale.len()) {
            let c = if vertical { r.1 + r.3 / 2 } else { r.0 + r.2 / 2 };
            let m = if vertical { self.my } else { self.mx };
            let d = (m - c) as f32 / r.2.max(1) as f32;
            let bell = |reach: f32| {
                let x = d / reach;
                if x.abs() >= 1.0 {
                    0.0
                } else {
                    let q = 1.0 - x * x;
                    q * q
                }
            };
            let t = if !near || matches!(style, L_WORKBENCH | L_SHELF) {
                1.0
            } else {
                match self.dock_hover {
                    0 => 1.0 + 0.5 * bell(2.6),
                    1 => {
                        if hov == Some(*app) {
                            1.1
                        } else {
                            1.0
                        }
                    }
                    2 => 1.0 + 0.3 * bell(1.7),
                    3 => {
                        if hov == Some(*app) {
                            1.22
                        } else if hov.is_some() {
                            0.9
                        } else {
                            1.0
                        }
                    }
                    _ => 1.0,
                }
            };
            let cur = &mut self.dock_scale[k];
            *cur = if anim { *cur + (t - *cur) * kd } else { t };
            if (t - *cur).abs() < 0.003 {
                *cur = t;
            }
            moving |= *cur != t;
        }
        let kc = ease_keep(dt, 0.6);
        if (self.cc_open || self.cc_pos > 0.0) && self.cc.tick(kc, anim) {
            moving = true;
        }
        self.fx_moving = moving;
    }

    fn tick_springs(&mut self, dt: u64) {
        let anim = self.animations;
        // Time-based easing: the same fraction of the distance per 16 ms, so
        // a slow frame moves things further instead of slowing them down.
        let k = ease_k(dt);
        // Critically-damped ease: approach the target, snap when close. No
        // overshoot, so panels/windows settle cleanly instead of bouncing.
        let ease = |cur: &mut f32, target: f32| {
            if anim {
                *cur += (target - *cur) * k;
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
        ease(&mut self.cal_pos, if self.cal_open { 1.0 } else { 0.0 });
        self.tick_hover_fx(dt);

        let ev = |c: f32, t: f32| {
            if !anim {
                return t;
            }
            let n = c + (t - c) * k;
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
            if wn.min != wn.prev_min {
                wn.prev_min = wn.min;
                wn.genie = true;
                wn.genie_t0 = crate::apic::now_ms();
                wn.genie_from = (wn.ax, wn.ay, wn.aw, wn.ah);
            }
            if wn.genie && anim && self.min_effect == 0 {
                const GENIE_MS: f32 = 420.0;
                let p = ((crate::apic::now_ms() - wn.genie_t0) as f32 / GENIE_MS).clamp(0.0, 1.0);
                let e = p * p * (3.0 - 2.0 * p);
                let (fx, fy, fw, fh) = wn.genie_from;
                wn.ax = fx + (tx - fx) * e;
                wn.ay = fy + (ty - fy) * e;
                wn.aw = fw + (tw - fw) * e;
                wn.ah = fh + (th - fh) * e;
                if p >= 1.0 {
                    wn.genie = false;
                }
            } else {
                wn.ax = ev(wn.ax, tx);
                wn.ay = ev(wn.ay, ty);
                wn.aw = ev(wn.aw, tw);
                wn.ah = ev(wn.ah, th);
            }
            if wn.genie && (wn.ax - tx).abs() < 0.5 && (wn.ay - ty).abs() < 0.5 && (wn.aw - tw).abs() < 0.5 && (wn.ah - th).abs() < 0.5 {
                wn.genie = false;
            }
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

        // top bar
        if let Some((_, item)) = self.bar_items().into_iter().find(|(r, _)| inside(mx, my, r.0, r.1, r.2, r.3)) {
            match item {
                Bar::Launcher | Bar::Search => {
                    self.lib_open = !self.lib_open;
                    self.cc_open = false;
                    self.notif_open = false;
                    self.cal_open = false;
                }
                Bar::Status => {
                    self.cc_open = !self.cc_open;
                    self.notif_open = false;
                    self.cal_open = false;
                }
                Bar::Bell => {
                    self.notif_open = !self.notif_open;
                    self.cc_open = false;
                    self.cal_open = false;
                }
                Bar::Clock => {
                    // the date and time open the calendar
                    self.cal_open = !self.cal_open;
                    self.cal_shift = 0;
                    self.cc_open = false;
                    self.notif_open = false;
                }
                Bar::AppName => {}
            }
            return;
        }
        // the empty part of the full bar swallows clicks too
        if self.topbar == 0 && my < 32 {
            return;
        }

        if self.cal_open {
            let (panel, prev, next, open) = self.cal_layout();
            let on = |r: R| inside(mx, my, r.0, r.1, r.2, r.3);
            if on(panel) {
                if on(prev) {
                    self.cal_shift -= 1;
                } else if on(next) {
                    self.cal_shift += 1;
                } else if on(open) {
                    self.cal_open = false;
                    self.launch_or_focus(8);
                }
                return;
            }
            self.cal_open = false;
            return;
        }

        if self.cc_open {
            let (cx, cy) = self.cc_origin();
            let (cw, ch) = self.cc.size();
            if inside(mx, my, cx, cy, cw, ch) {
                self.cc_click(cx, cy, mx, my);
                return;
            }
            self.cc_open = false;
            if self.cc.editing {
                self.cc.editing = false;
                self.cc.release();
            }
            return;
        }

        if self.notif_open {
            let (panel, clear, cards) = self.notif_layout();
            if inside(mx, my, panel.0, panel.1, panel.2, panel.3) {
                if !self.notifs.is_empty() && inside(mx, my, clear.0, clear.1, clear.2, clear.3) {
                    self.notifs.clear();
                    return;
                }
                if let Some(&(i, r)) = cards.iter().find(|(_, r)| inside(mx, my, r.0, r.1, r.2, r.3)) {
                    let c = Self::card_close(r);
                    let app = self.notifs[i].app;
                    if inside(mx, my, c.0, c.1, c.2, c.3) {
                        self.notifs.remove(i);
                    } else if let Some(a) = app {
                        // open the app that posted it
                        self.notifs.remove(i);
                        self.notif_open = false;
                        self.launch_or_focus(a);
                    }
                }
                return;
            }
            self.notif_open = false;
            return;
        }

        // a banner: open its app
        if self.toast_visible(now) {
            let (tw, th) = (NOTIF_W - 24, 68);
            if inside(mx, my, self.w - 12 - tw, top() - 2, tw, th) {
                self.last_toast_at = 0;
                if let Some(a) = self.notifs.last().and_then(|n| n.app) {
                    self.launch_or_focus(a);
                } else {
                    self.notif_open = true;
                }
                return;
            }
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

        if let Some(&(i, r)) = self.dock_previews().iter().find(|(_, r)| inside(mx, my, r.0, r.1, r.2, r.3)) {
            let b = preview_buttons(r);
            let on = |q: R| inside(mx, my, q.0, q.1, q.2, q.3);
            if on(b[2]) {
                self.run_menu(MenuAct::Close(i));
            } else if on(b[1]) {
                self.wins[i].min = false;
                raise(&mut self.z, i);
                if self.resizable(i) {
                    self.toggle_max(i);
                }
                self.preview_app = None;
            } else if on(b[0]) {
                self.wins[i].min = !self.wins[i].min;
                if !self.wins[i].min {
                    raise(&mut self.z, i);
                }
            } else {
                self.wins[i].min = false;
                raise(&mut self.z, i);
                self.preview_app = None;
            }
            return;
        }
        // the launcher is drawn above windows, so it takes clicks first
        match launcher() {
            L_SHELF => {
                let b = shelf_button(self.w, self.h);
                if inside(mx, my, b.0, b.1, b.2, b.3) {
                    self.lib_open = true;
                    self.cc_open = false;
                    self.notif_open = false;
                    return;
                }
            }
            L_WORKBENCH => {
                let wins = self.running_windows();
                if let Some(k) = workbench_chips(self.w, self.h, wins.len()).iter().position(|r| inside(mx, my, r.0, r.1, r.2, r.3)) {
                    let i = wins[k];
                    if self.wins[i].min {
                        self.wins[i].min = false;
                        raise(&mut self.z, i);
                    } else if self.z.last() == Some(&i) {
                        self.wins[i].min = true;
                    } else {
                        raise(&mut self.z, i);
                    }
                    return;
                }
                let (sd, all) = workbench_buttons(self.w, self.h);
                if inside(mx, my, sd.0, sd.1, sd.2, sd.3) {
                    let any = (0..self.wins.len()).any(|i| self.wins[i].open && !self.wins[i].min);
                    for i in 0..self.wins.len() {
                        if self.wins[i].open {
                            self.wins[i].min = any;
                        }
                    }
                    return;
                }
                if inside(mx, my, all.0, all.1, all.2, all.3) {
                    self.lib_open = true;
                    return;
                }
            }
            _ => {}
        }
        let (lp, _) = launcher_layout(self.w, self.h);
        let on_launcher = launcher() != L_SHELF && inside(mx, my, lp.0, lp.1, lp.2, lp.3);

        // windows (top of z-order first)
        let order: Vec<usize> = if on_launcher { Vec::new() } else { self.z.iter().rev().copied().collect() };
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
                let ctl = ctl_rects(x, y, ww);
                let on = |r: R| inside(mx, my, r.0, r.1, r.2, r.3);
                if on(ctl[2]) {
                    if let Some(e) = &self.ext[app] {
                        let (cid, id) = (e.client, e.id);
                        self.send_to(cid, wmsg(&[win::CLOSE_REQUESTED, id]));
                    } else {
                        self.close_app(app);
                    }
                } else if on(ctl[1]) {
                    self.toggle_max(app);
                } else if on(ctl[0]) {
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
        if crate::install::live() {
            let c = self.install_card();
            if inside(mx, my, c.0, c.1, c.2, c.3) {
                self.launch(13, Some(c));
                return;
            }
        }
        // a widget: open its app (in edit mode: pick it up)
        if let Some(i) = self.widgets.hit(mx, my) {
            let w = self.widgets.list[i];
            if self.widgets.editing {
                self.widgets.drag = Some((i, mx - w.x, my - w.y));
            } else if w.kind == crate::widgets::Kind::Shortcuts {
                if let Some((app, r)) = crate::widgets::shortcut_tiles(&w).into_iter().find(|(_, r)| inside(mx, my, r.0 - 4, r.1 - 4, r.2 + 8, r.3 + 16)) {
                    self.launch(app, Some(r));
                }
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

    /// Top-left of the Control Centre panel (it slides in from the right).
    fn cc_origin(&self) -> (i32, i32) {
        let (cw, _) = self.cc.size();
        (self.w - cw - 12 + ((1.0 - self.cc_pos) * (cw + 24) as f32) as i32, top() - 2)
    }

    fn cc_ctx<'a>(&self, clock: &'a str, date: &'a str) -> crate::ctlcenter::Ctx<'a> {
        let (wifi, bt) = self.net_status();
        let now = apic::now_ms();
        crate::ctlcenter::Ctx {
            accent: self.accent,
            wifi,
            bt,
            airplane: self.airplane,
            dnd: self.dnd,
            night: self.night,
            mute: self.mute,
            bright: self.brightness_frac(),
            vol: self.volume,
            armed: self.power_arm.filter(|&(_, t)| now.wrapping_sub(t) < 4000).map(|(a, _)| a),
            clock,
            date,
            now,
        }
    }

    fn cc_click(&mut self, cx: i32, cy: i32, mx: i32, my: i32) {
        let (clock, date) = (self.clock.clone(), self.date.clone());
        let ctx = self.cc_ctx(&clock, &date);
        if let Some(a) = self.cc.press(mx - cx, my - cy, &ctx) {
            self.cc_act(a);
        }
    }

    /// Do what a Control Centre control asks for.
    fn cc_act(&mut self, a: crate::ctlcenter::Act) {
        use crate::ctlcenter::Act;
        match a {
            Act::Wifi => self.notify("Wi-Fi", "QuartzOS has no driver for this wireless card yet"),
            Act::Bluetooth => self.notify("Bluetooth", "QuartzOS has no Bluetooth driver yet"),
            Act::Airplane => self.airplane = !self.airplane,
            Act::Dnd => self.dnd = !self.dnd,
            Act::Night => self.night = !self.night,
            Act::Mute => self.mute = !self.mute,
            Act::Bright(f) => self.brightness = f * 0.7 + 0.3,
            Act::Vol(f) => {
                self.volume = f;
                if f > 0.0 {
                    self.mute = false;
                }
            }
            Act::Lock => {
                self.cc_open = false;
                self.apply_setting(win::S_LOCK_NOW, 1);
            }
            Act::Restart | Act::Power => {
                // press once to arm, again to confirm
                let action = if a == Act::Restart { 2u8 } else { 1u8 };
                let now = apic::now_ms();
                match self.power_arm {
                    Some((x, t)) if x == action && now.wrapping_sub(t) < 4000 => {
                        self.power_arm = None;
                        self.power_go = Some((action, now));
                        self.cc_open = false;
                    }
                    _ => self.power_arm = Some((action, now)),
                }
            }
            Act::Launch(app) => {
                self.cc_open = false;
                self.launch_or_focus(app);
            }
        }
        self.dirty = true;
    }

    /// Frosted panel, or a solid one with "Reduce transparency".
    fn glass(&self, cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, r: i32, tint: Rgb, a: u8) {
        let a = if self.reduce_transparency { 252 } else { a };
        cv.mica(x, y, w, h, r, &self.blur, tint, a);
    }

    /// The floating panel look shared by the Control Centre, notifications
    /// and banners: shadow, glass, a dark hairline and an inner highlight.
    fn panel(&self, cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, r: i32) {
        soft_shadow(cv, x, y, w, h, r);
        self.glass(cv, x, y, w, h, r, (244, 245, 248), 200);
        cv.stroke_round(x, y, w, h, r, (0, 0, 0), 34, 1.0);
        cv.stroke_round(x + 1, y + 1, w - 2, h - 2, r - 1, WHITE, 120, 1.0);
    }

    fn start_onboarding(&mut self) {
        let now = apic::now_ms();
        let name = crate::memfs::read(USER_NAME).map(|b| String::from(String::from_utf8_lossy(&b).trim())).unwrap_or_default();
        self.onboard = Some(Onboard { step: 0, t0: now, start: now, name, last_frame: 0 });
        self.locked = true;
        self.cc_open = false;
        self.notif_open = false;
        self.menu = None;
        self.dirty = true;
    }

    /// The welcome's buttons: (primary, back).
    fn onboard_buttons(&self) -> (R, R) {
        let (cw, ch) = (520, 360);
        let (cx, cy) = ((self.w - cw) / 2, (self.h - ch) / 2 + 30);
        if self.onboard.as_ref().is_some_and(|o| o.step == 0) {
            let bw = 200;
            ((self.w / 2 - bw / 2, self.h * 72 / 100, bw, 48), (0, 0, 0, 0))
        } else {
            ((cx + cw - 32 - 160, cy + ch - 32 - 44, 160, 44), (cx + 32, cy + ch - 32 - 44, 100, 44))
        }
    }

    fn onboard_swatches(&self) -> Vec<(Rgb, R)> {
        let (cw, ch) = (520, 360);
        let (cx, cy) = ((self.w - cw) / 2, (self.h - ch) / 2 + 30);
        let cols: [Rgb; 8] = [(10, 132, 255), (94, 92, 230), (175, 82, 222), (255, 55, 95), (255, 69, 58), (255, 149, 10), (48, 199, 136), (90, 96, 104)];
        cols.iter().enumerate().map(|(k, &c)| (c, (cx + 44 + k as i32 * 56, cy + 150, 40, 40))).collect()
    }

    fn onboard_next(&mut self, now: u64) {
        let Some(o) = self.onboard.as_mut() else { return };
        if o.step >= 3 {
            // done: remember, and lift into the desktop
            let name = o.name.clone();
            self.onboard = None;
            let _ = crate::memfs::mkdir("home/.config");
            let _ = crate::memfs::write(ONBOARDED, b"1\n", false);
            if !name.is_empty() {
                let _ = crate::memfs::write(USER_NAME, name.as_bytes(), false);
            }
            self.locked = false;
            self.lock_anim = self.animations.then_some((false, now));
            self.last_input = now;
        } else {
            o.step += 1;
            o.t0 = now;
        }
        self.dirty = true;
    }

    fn onboard_update(&mut self, now: u64, click: bool) {
        // ~60 frames a second while it plays
        if let Some(o) = self.onboard.as_mut() {
            if now.wrapping_sub(o.last_frame) >= 16 {
                o.last_frame = now;
                self.dirty = true;
            }
        }
        while let Some(c) = kbd::pop_char() {
            let Some(o) = self.onboard.as_mut() else { break };
            match c {
                b'\n' | b'\r' => {
                    if o.step != 0 || now.wrapping_sub(o.start) > 2400 {
                        self.onboard_next(now);
                    }
                }
                0x08 if o.step == 1 => {
                    o.name.pop();
                }
                0x1b if o.step > 0 => {
                    o.step -= 1;
                    o.t0 = now;
                }
                c if o.step == 1 && (0x20..0x7f).contains(&c) && o.name.len() < 24 => o.name.push(c as char),
                _ => {}
            }
            self.dirty = true;
        }
        if !click {
            return;
        }
        let (mx, my) = (self.mx, self.my);
        let (next, back) = self.onboard_buttons();
        let step = self.onboard.as_ref().map_or(0, |o| o.step);
        if inside(mx, my, next.0, next.1, next.2, next.3) {
            self.onboard_next(now);
        } else if step > 0 && inside(mx, my, back.0, back.1, back.2, back.3) {
            if let Some(o) = self.onboard.as_mut() {
                o.step -= 1;
                o.t0 = now;
            }
        } else if step == 2 {
            if let Some(&(c, _)) = self.onboard_swatches().iter().find(|(_, r)| inside(mx, my, r.0, r.1, r.2, r.3)) {
                let v = (c.0 as u32) << 16 | (c.1 as u32) << 8 | c.2 as u32;
                self.apply_setting(win::S_ACCENT, v);
            }
        }
        self.dirty = true;
    }

    /// "QuartzOS", one letter at a time: each drops in, stretched while it
    /// falls, lands with a jelly squash and wobbles still.
    fn draw_wordmark(&self, cv: &mut Canvas, t: f32, cy: i32, size: i32, alpha: u8) {
        let word = "QuartzOS";
        let total = font::measure_clock(word, size, false);
        let top = font::clock_digit_top(size, false);
        let mut pen = (self.w - total) / 2;
        let y = cy - top;
        for (i, ch) in word.chars().enumerate() {
            let d = 0.25 + i as f32 * 0.16; // when this letter starts falling (s)
            let fall = 0.46;
            let u = t - d;
            let adv = font::measure_clock(ch.encode_utf8(&mut [0; 4]), size, false);
            if u > 0.0 {
                let (dy, sx, sy) = if u < fall {
                    let p = u / fall;
                    let h = (cy + size) as f32;
                    (-(1.0 - p * p) * h, 1.0 - 0.14 * p, 1.0 + 0.3 * p)
                } else {
                    // landed: a damped wobble around 1
                    let v = u - fall;
                    let env = decay(v * 5.0);
                    let wob = 0.34 * env * cos(v * TAU * 3.0);
                    (0.0, 1.0 + wob * 0.75, 1.0 - wob)
                };
                let col = if i >= 6 { self.accent } else { WHITE };
                font::draw_clock_char_scaled(cv, ch, pen, y + dy as i32, size, false, sx, sy, col, alpha);
            }
            pen += adv;
        }
    }

    fn draw_onboarding(&self, cv: &mut Canvas, now: u64) {
        let Some(o) = &self.onboard else { return };
        let (w, h) = (self.w, self.h);
        cv.blit_cached(if self.lock_bg.is_empty() { &self.blur } else { &self.lock_bg });
        cv.fill_rect_blend(0, 0, w as usize, h as usize, (6, 8, 14), 120);
        let st = now.wrapping_sub(o.t0) as f32 / 1000.0;
        let ease = |v: f32| {
            let v = v.clamp(0.0, 1.0);
            1.0 - (1.0 - v) * (1.0 - v) * (1.0 - v)
        };
        if o.step == 0 {
            let t = now.wrapping_sub(o.start) as f32 / 1000.0;
            let size = if h >= 1000 { 200 } else { 150 };
            let top_y = h * 34 / 100;
            self.draw_wordmark(cv, t, top_y, size, 255);
            // under the letters (their full height plus room for the squash)
            let below = top_y + font::clock_digit_height(size, false) + 46;
            let a = ease((t - 1.9) / 0.6);
            if a > 0.0 {
                let sub = "Welcome to your new computer";
                let sw = font::measure(sub, F_BIG + 4, false);
                let lift = ((1.0 - a) * 14.0) as i32;
                // a soft glass band behind it so it reads on any photo
                let bw = sw + 64;
                self.glass(cv, (w - bw) / 2, below - 12 + lift, bw, 52, 26, (250, 250, 253), (110.0 * a) as u8);
                font::draw(cv, sub, (w - sw) / 2, below + lift, (24, 26, 32), F_BIG + 4, false);
                let _ = a;
            }
            let b = ease((t - 2.4) / 0.5);
            if b > 0.0 {
                let (r, _) = self.onboard_buttons();
                let lift = ((1.0 - b) * 16.0) as i32;
                let hov = inside(self.mx, self.my, r.0, r.1, r.2, r.3);
                cv.fill_round(r.0, r.1 + lift, r.2, r.3, r.3 / 2, WHITE, (b * if hov { 255.0 } else { 235.0 }) as u8);
                font::draw_centered(cv, "Get started", r.0, r.1 + lift + 15, r.2, INK, F_HEAD, true);
            }
            return;
        }
        // the card slides in from the right as each step begins
        let p = ease(st / 0.45);
        let (cw, ch) = (520, 360);
        let cx = (w - cw) / 2 + ((1.0 - p) * 60.0) as i32;
        let cy = (h - ch) / 2 + 30;
        // the wordmark stays, smaller, above the card
        let small = 72;
        let top = font::clock_digit_top(small, false);
        let ww = font::measure_clock("QuartzOS", small, false);
        font::draw_clock(cv, "Quartz", (w - ww) / 2, cy - 104 - top, WHITE, small, false);
        let qw = font::measure_clock("Quartz", small, false);
        font::draw_clock(cv, "OS", (w - ww) / 2 + qw, cy - 104 - top, self.accent, small, false);
        // frosted like the windows: the blurred photo shows through
        soft_shadow(cv, cx, cy, cw, ch, 26);
        self.glass(cv, cx, cy, cw, ch, 26, (250, 250, 253), 196);
        cv.stroke_round(cx, cy, cw, ch, 26, (0, 0, 0), 30, 1.0);
        cv.stroke_round(cx + 1, cy + 1, cw - 2, ch - 2, 25, WHITE, 150, 1.0);
        // step dots
        for k in 0..3 {
            let on = k + 1 == o.step as i32;
            cv.fill_round(cx + 32 + k * 18, cy + 30, if on { 22 } else { 8 }, 8, 4, if on { self.accent } else { (200, 202, 210) }, 255);
        }
        let (title, sub) = match o.step {
            1 => ("What should we call you?", "Your name appears in the Terminal and on this computer."),
            2 => ("Pick a colour", "Buttons, highlights and the pointer use it. Change it any time in Settings."),
            _ => ("You're all set", "Right-click the desktop for wallpapers and widgets; Win key opens your apps."),
        };
        let title = if o.step == 3 && !o.name.is_empty() { format!("You're all set, {}", o.name) } else { String::from(title) };
        font::draw(cv, &title, cx + 32, cy + 58, INK, F_BIG + 4, true);
        font::draw(cv, &ellipsize(sub, F_MENU, false, cw - 64), cx + 32, cy + 98, SUBINK, F_MENU, false);
        match o.step {
            1 => {
                let r = (cx + 32, cy + 150, cw - 64, 48);
                cv.fill_round(r.0, r.1, r.2, r.3, 12, WHITE, 255);
                cv.stroke_round(r.0, r.1, r.2, r.3, 12, self.accent, 255, 2.0);
                let shown = if o.name.is_empty() { "Your name" } else { o.name.as_str() };
                let end = font::draw(cv, shown, r.0 + 16, r.1 + 14, if o.name.is_empty() { DIM } else { INK }, F_HEAD, false);
                if (now / 500) % 2 == 0 {
                    let x = if o.name.is_empty() { r.0 + 16 } else { end + 1 };
                    cv.fill_rect(x as usize, (r.1 + 12) as usize, 2, 24, self.accent);
                }
            }
            2 => {
                for (k, (c, r)) in self.onboard_swatches().iter().enumerate() {
                    // the swatches pop in one after another
                    let a = ease((st - 0.1 - k as f32 * 0.05) / 0.3);
                    let s = (r.2 as f32 * (0.6 + 0.4 * a)) as i32;
                    let (mx, my) = (r.0 + r.2 / 2, r.1 + r.3 / 2);
                    if *c == self.accent {
                        cv.fill_round(mx - s / 2 - 5, my - s / 2 - 5, s + 10, s + 10, (s + 10) / 2, *c, (a * 255.0) as u8);
                        cv.fill_round(mx - s / 2 - 2, my - s / 2 - 2, s + 4, s + 4, (s + 4) / 2, WHITE, (a * 255.0) as u8);
                    }
                    cv.fill_round(mx - s / 2, my - s / 2, s, s, s / 2, *c, (a * 255.0) as u8);
                }
            }
            _ => {
                // a little celebration: the wordmark drops in again inside the card
                self.draw_wordmark_in(cv, st, cx, cy + 150, cw);
            }
        }
        let (next, back) = self.onboard_buttons();
        let label = match o.step {
            3 => "Start",
            _ => "Continue",
        };
        let hov = inside(self.mx, self.my, next.0, next.1, next.2, next.3);
        cv.fill_round(next.0, next.1, next.2, next.3, 14, self.accent, if hov { 230 } else { 255 });
        font::draw_centered(cv, label, next.0, next.1 + 13, next.2, WHITE, F_MENU, true);
        let hb = inside(self.mx, self.my, back.0, back.1, back.2, back.3);
        cv.fill_round(back.0, back.1, back.2, back.3, 14, (0, 0, 0), if hb { 26 } else { 12 });
        font::draw_centered(cv, "Back", back.0, back.1 + 13, back.2, INK, F_MENU, true);
    }

    /// The wordmark's letter drop, small, inside the last card.
    fn draw_wordmark_in(&self, cv: &mut Canvas, t: f32, cx: i32, y: i32, cw: i32) {
        let size = 72;
        let total = font::measure_clock("QuartzOS", size, false);
        let top = font::clock_digit_top(size, false);
        let mut pen = cx + (cw - total) / 2;
        for (i, ch) in "QuartzOS".chars().enumerate() {
            let u = t - 0.15 - i as f32 * 0.07;
            let adv = font::measure_clock(ch.encode_utf8(&mut [0; 4]), size, false);
            if u > 0.0 {
                let (dy, sx, sy) = if u < 0.3 {
                    let p = u / 0.3;
                    (-(1.0 - p * p) * 70.0, 1.0, 1.0 + 0.2 * p)
                } else {
                    let v = u - 0.3;
                    let env = (1.0 - v / 0.7).max(0.0);
                    let wob = 0.3 * env * env * cos(v * TAU * 3.0);
                    (0.0, 1.0 + wob * 0.7, 1.0 - wob)
                };
                let col = if i >= 6 { self.accent } else { INK };
                let a = ((u / 0.15).min(1.0) * 255.0) as u8;
                font::draw_clock_char_scaled(cv, ch, pen, y - top + dy as i32, size, false, sx, sy, col, a);
            }
            pen += adv;
        }
    }

    /// The volume indicator: a glass pill above the dock, 16 steps.
    fn draw_osd(&self, cv: &mut Canvas, now: u64) {
        if self.osd_at == 0 {
            return;
        }
        let age = now.wrapping_sub(self.osd_at);
        let a = if age < 120 { age as f32 / 120.0 } else if age > 1400 { (1800u64.saturating_sub(age)) as f32 / 400.0 } else { 1.0 };
        if a <= 0.01 {
            return;
        }
        let (w, h) = (300, 56);
        let x = (self.w - w) / 2;
        let rise = ((1.0 - a) * 12.0) as i32;
        let y = self.dock_top().min(self.h) - h - 24 + rise;
        soft_shadow(cv, x, y, w, h, 28);
        self.glass(cv, x, y, w, h, 28, FROST, (205.0 * a) as u8 + 20);
        cv.stroke_round(x, y, w, h, 28, WHITE, (130.0 * a) as u8, 1.0);
        let ic = if self.mute || self.volume <= 0.0 { Icon::SpeakerSlash } else { Icon::Speaker };
        icon::draw_a(cv, ic, x + 18, y + 16, 24, INK, (255.0 * a) as u8);
        let lit = if self.mute { 0 } else { (self.volume * 16.0 + 0.5) as i32 };
        let (bx, bw) = (x + 56, w - 76);
        let sw = bw / 16;
        for k in 0..16 {
            let on = k < lit;
            cv.fill_round(bx + k * sw, y + 23, sw - 4, 10, 3, if on { INK } else { (0, 0, 0) }, if on { (230.0 * a) as u8 } else { (40.0 * a) as u8 });
        }
    }

    /// The "Install QuartzOS" card in the corner of a live session.
    fn install_card(&self) -> R {
        let (x, y, _, h) = self.work_area();
        (x + 12, y + h - 84, 312, 70)
    }

    fn draw_install_card(&self, cv: &mut Canvas) {
        let (x, y, w, h) = self.install_card();
        let hov = inside(self.mx, self.my, x, y, w, h) && self.top_at(self.mx, self.my).is_none();
        soft_shadow(cv, x, y, w, h, 18);
        self.glass(cv, x, y, w, h, 18, FROST, if hov { 238 } else { 214 });
        cv.stroke_round(x, y, w, h, 18, (0, 0, 0), 30, 1.0);
        cv.stroke_round(x + 1, y + 1, w - 2, h - 2, 17, WHITE, 130, 1.0);
        self.draw_app_tile(cv, 13, x + 14, y + 13, 44);
        font::draw(cv, "Install QuartzOS", x + 72, y + 16, INK, F_MENU, true);
        font::draw(cv, "Running from the USB stick", x + 72, y + 38, SUBINK, F_SMALL, false);
        let ax = x + w - 34 + if hov { 3 } else { 0 };
        icon::draw(cv, Icon::CaretRight, ax, y + 23, 22, if hov { self.accent } else { DIM });
    }

    /// The calendar panel under the clock: (panel, previous month, next
    /// month, "Open Calendar").
    fn cal_layout(&self) -> (R, R, R, R) {
        let x = self.w - CAL_W - 12 + ((1.0 - self.cal_pos) * (CAL_W + 24) as f32) as i32;
        let y = top() - 2;
        let panel = (x, y, CAL_W, CAL_H);
        let prev = (x + CAL_W - 78, y + 14, 30, 30);
        let next = (x + CAL_W - 44, y + 14, 30, 30);
        let open = (x + 14, y + CAL_H - 46, CAL_W - 28, 32);
        (panel, prev, next, open)
    }

    /// The month the calendar panel shows: (year, month 1..=12).
    fn cal_month(&self) -> (i64, i64) {
        let t = rtc::now();
        let m = t.year as i64 * 12 + t.month as i64 - 1 + self.cal_shift as i64;
        (m.div_euclid(12), m.rem_euclid(12) + 1)
    }

    fn draw_cal(&self, cv: &mut Canvas) {
        use crate::widgets::{days_from_civil, days_in, short_day, upcoming, MONTHS};
        let ((x, y, w, h), prev, next, open) = self.cal_layout();
        self.panel(cv, x, y, w, h, 18);
        let t = rtc::now();
        let (yy, mm) = self.cal_month();
        let title = format!("{} {}", MONTHS[(mm - 1) as usize], yy);
        font::draw(cv, &title, x + 18, y + 19, INK, F_HEAD, true);
        for (r, ic) in [(prev, Icon::CaretLeft), (next, Icon::CaretRight)] {
            if inside(self.mx, self.my, r.0, r.1, r.2, r.3) {
                cv.fill_round(r.0, r.1, r.2, r.3, 9, (0, 0, 0), 20);
            }
            icon::draw(cv, ic, r.0 + 6, r.1 + 6, 18, SUBINK);
        }
        let gx = x + 14;
        let cw = (w - 28) / 7;
        let gy = y + 60;
        for (i, l) in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"].iter().enumerate() {
            font::draw_centered(cv, l, gx + i as i32 * cw, gy, cw, DIM, 12, true);
        }
        let first = days_from_civil(yy, mm, 1);
        let start = ((first + 4).rem_euclid(7) + 6) % 7; // Monday first
        let n = days_in(yy, mm);
        let today = days_from_civil(t.year as i64, t.month as i64, t.day as i64);
        let events = upcoming(first.min(today), 64);
        let ch = 34;
        for d in 1..=n {
            let cell = start + d - 1;
            let (cx, cy) = (gx + (cell % 7) as i32 * cw, gy + 22 + (cell / 7) as i32 * ch);
            let day = first + d - 1;
            let is_today = day == today;
            if is_today {
                cv.fill_circle(cx + cw / 2, cy + ch / 2 - 1, 14, self.accent);
            } else if inside(self.mx, self.my, cx, cy, cw, ch) {
                cv.fill_circle(cx + cw / 2, cy + ch / 2 - 1, 14, (0, 0, 0));
                cv.fill_circle(cx + cw / 2, cy + ch / 2 - 1, 13, (238, 239, 243));
            }
            let fg = if is_today {
                WHITE
            } else if cell % 7 >= 5 {
                SUBINK
            } else {
                INK
            };
            font::draw_centered(cv, &format!("{d}"), cx, cy + (ch - 18) / 2 - 1, cw, fg, F_MENU, is_today);
            if events.iter().any(|e| e.day == day) {
                cv.fill_circle(cx + cw / 2, cy + ch - 5, 2, if is_today { WHITE } else { self.accent });
            }
        }
        // what is coming up
        let ey = gy + 22 + 6 * ch + 4;
        cv.fill_rect((x + 16) as usize, ey as usize, (w - 32) as usize, 1, (0, 0, 0));
        cv.fill_rect_blend((x + 16) as usize, ey as usize, (w - 32) as usize, 1, (244, 245, 248), 220);
        font::draw(cv, "Up next", x + 18, ey + 10, SUBINK, 12, true);
        let soon: Vec<_> = upcoming(today, 2);
        if soon.is_empty() {
            font::draw(cv, "Nothing planned", x + 18, ey + 30, DIM, F_SMALL, false);
        }
        for (k, e) in soon.iter().enumerate() {
            let ry = ey + 28 + k as i32 * 22;
            cv.fill_round(x + 18, ry + 2, 3, 14, 1, self.accent, 255);
            let when = match e.minute {
                Some(m) => format!("{} {}:{:02}", short_day(e.day, today), m / 60, m % 60),
                None => String::from(short_day(e.day, today)),
            };
            let ww = font::measure(&when, F_SMALL, false);
            font::draw(cv, &when, x + 28, ry, DIM, F_SMALL, false);
            font::draw(cv, &ellipsize(&e.title, F_SMALL, true, w - 60 - ww), x + 36 + ww, ry, INK, F_SMALL, true);
        }
        let on = inside(self.mx, self.my, open.0, open.1, open.2, open.3);
        cv.fill_round(open.0, open.1, open.2, open.3, 10, (0, 0, 0), if on { 26 } else { 12 });
        font::draw_centered(cv, "Open Calendar", open.0, open.1 + 8, open.2, INK, F_SMALL, true);
    }

    /// The top bar's clickable parts, left to right.
    fn bar_items(&self) -> Vec<(R, Bar)> {
        let name = self.z.last().map(|&t| self.title(t)).unwrap_or("Desktop");
        let nw = font::measure(name, F_MENU, true);
        let cw = font::measure(&self.bar_clock(), F_MENU, true);
        let (y, h) = if self.topbar == 0 { (0, 32) } else { (10, 34) };
        let x0 = if self.topbar == 0 { 6 } else { 14 };
        let mut v = vec![((x0, y, 36, h), Bar::Launcher), ((x0 + 36, y, nw + 16, h), Bar::AppName)];
        let right = self.w - if self.topbar == 0 { 6 } else { 14 };
        let clock = (right - cw - 16, y, cw + 16, h);
        let bell = (clock.0 - 34, y, 34, h);
        let status = (bell.0 - 92, y, 92, h);
        let search = (status.0 - 34, y, 34, h);
        v.extend([(search, Bar::Search), (status, Bar::Status), (bell, Bar::Bell), (clock, Bar::Clock)]);
        v
    }

    /// The clock text in the bar: weekday, date and time.
    fn bar_clock(&self) -> String {
        if self.topbar == 0 && self.bar_date {
            format!("{}   {}", self.date, self.bar_time)
        } else {
            self.bar_time.clone()
        }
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
        // The lock screen is a frosted sheet over the desktop. Unlocking lifts
        // it off the top while the dock rises into place; locking drops it.
        let mut cover = self.lock_cover(now);
        // being dragged up: the sheet follows the pointer
        if self.locked {
            if let Some((sy, _)) = self.drag_unlock {
                let lift = (sy - self.my).max(0) as f32;
                cover = (1.0 - lift / self.h as f32).clamp(0.0, 1.0);
            }
        }
        if self.onboard.is_some() {
            self.draw_onboarding(cv, now);
            self.dim_brightness(cv);
            return;
        }
        if self.locked && cover >= 0.999 {
            self.draw_lock(cv, 0);
            self.dim_brightness(cv);
            return;
        }

        cv.pump_cursor();
        self.widgets.draw(cv, &self.blur, self.accent, now, self.mx, self.my);
        if crate::install::live() {
            self.draw_install_card(cv);
        }
        cv.pump_cursor();
        for &app in &self.z {
            self.draw_window(cv, app, self.z.last() == Some(&app), now);
            cv.pump_cursor();
        }
        if self.widgets.editing {
            self.widgets.draw_gallery(cv, &self.blur, self.accent, self.w, self.dock_top(), self.mx, self.my);
        }
        self.draw_dock(cv, (cover * 130.0) as i32);
        cv.pump_cursor();
        self.draw_pills(cv);
        if self.cc_pos > 0.01 {
            self.draw_cc(cv);
        }
        if self.notif_pos > 0.01 {
            self.draw_notifs(cv);
        }
        if self.cal_pos > 0.01 {
            self.draw_cal(cv);
        }
        self.draw_toast(cv, now);
        if self.lib_pos > 0.01 {
            self.draw_app_library(cv);
        }
        self.draw_menu(cv);
        self.draw_osd(cv, now);
        self.draw_ripples(cv, now);
        if cover > 0.001 {
            let dy = -((1.0 - cover) * self.h as f32) as i32;
            self.draw_lock(cv, dy);
            self.draw_lock_edge(cv, dy);
        }
        self.dim_brightness(cv);
    }

    /// How much of the screen the lock sheet covers (1 = all), following
    /// the lock/unlock animation.
    fn lock_cover(&self, now: u64) -> f32 {
        match self.lock_anim {
            None => {
                if self.locked {
                    1.0
                } else {
                    0.0
                }
            }
            Some((locking, t0)) => {
                let p = (now.wrapping_sub(t0) as f32 / lock_ms(locking) as f32).min(1.0);
                if locking {
                    // ease in-out: settles softly onto the screen
                    if p < 0.5 {
                        4.0 * p * p * p
                    } else {
                        let q = 1.0 - p;
                        1.0 - 4.0 * q * q * q
                    }
                } else {
                    // ease out: quick lift, gentle finish
                    let q = 1.0 - p;
                    q * q * q
                }
            }
        }
    }

    /// Lock the screen (animated when animations are on).
    fn lock_screen(&mut self) {
        if self.locked {
            return;
        }
        self.locked = true;
        self.cc_open = false;
        self.notif_open = false;
        self.menu = None;
        self.lock_anim = self.animations.then(|| (true, apic::now_ms()));
        self.dirty = true;
    }

    fn dim_brightness(&self, cv: &mut Canvas) {
        if self.night {
            cv.warm(self.night_warmth * 255 / 100);
        }
        let a = ((1.0 - self.brightness) * 200.0) as u8;
        if a > 0 {
            cv.fill_rect_blend(0, 0, self.w as usize, self.h as usize, (0, 0, 0), a);
        }
    }

    /// Build the lock screen's background once per wallpaper: the photo with
    /// atmospheric depth (darker sky and ground, a soft light behind the
    /// clock).
    fn build_lock_layer(&mut self, cv: &mut Canvas) {
        let (w, h) = (self.w, self.h);
        cv.blit_cached(&self.bg);
        // gentle overall dim, then deeper at the top and bottom edges
        cv.fill_rect_blend(0, 0, w as usize, h as usize, (6, 8, 14), 46);
        for y in 0..h {
            let t = y * 1000 / h.max(1);
            let a = if t < 360 {
                (360 - t) * 150 / 360
            } else if t > 640 {
                (t - 640) * 190 / 360
            } else {
                0
            };
            if a > 0 {
                cv.fill_rect_blend(0, y as usize, w as usize, 1, (4, 6, 12), a as u8);
            }
        }
        // atmospheric light: a wide, soft bloom behind the clock
        let (cx, cy) = (w / 2, h * 3 / 10);
        for k in 0..14 {
            let rw = w * (30 + k * 5) / 100;
            let rh = h * (10 + k * 2) / 100;
            cv.fill_round(cx - rw / 2, cy - rh / 2, rw, rh, rh / 2, (255, 246, 232), 4);
        }
        // a darker vignette at the sides
        for x in 0..w / 6 {
            let a = ((w / 6 - x) * 70 / (w / 6).max(1)) as u8;
            cv.fill_rect_blend(x as usize, 0, 1, h as usize, (4, 6, 12), a);
            cv.fill_rect_blend((w - 1 - x) as usize, 0, 1, h as usize, (4, 6, 12), a);
        }
        self.lock_bg = cv.snapshot();
    }

    /// The lock sheet, moved `dy` px vertically (0 = covering the screen).
    /// While it lifts its layers move at different speeds (the clock leaves
    /// first, the cards follow); after locking everything settles in from
    /// above; at rest the swipe hint drifts gently.
    fn draw_lock(&self, cv: &mut Canvas, dy: i32) {
        let (w, h) = (self.w, self.h);
        let now = apic::now_ms();
        cv.blit_cached_shifted(if self.lock_bg.is_empty() { &self.blur } else { &self.lock_bg }, dy);
        let lift = -dy;
        // settle-in after locking: a short drop into place
        let settle = match self.lock_anim {
            Some((true, t0)) => {
                let p = (now.wrapping_sub(t0) as f32 / 760.0).min(1.0);
                let q = 1.0 - p;
                (q * q * q * 40.0) as i32
            }
            _ => 0,
        };
        let ty = dy - lift * 7 / 10 - settle; // clock: fastest
        let cards_y = dy + lift / 6 - settle / 2; // cards: a little slower than the sheet
        icon::draw(cv, Icon::Lock, w / 2 - 11, 30 + ty, 22, (236, 238, 244));
        // huge clock with the full date under it
        let size = if h >= 1000 { 200 } else { 150 };
        let cw = font::measure_clock(&self.clock, size, true);
        let top = font::clock_digit_top(size, true);
        let dh = font::clock_digit_height(size, true);
        let cy = h * 3 / 10 - dh / 2 + ty;
        font::draw_clock(cv, &self.clock, (w - cw) / 2, cy - top, WHITE, size, true);
        let t = rtc::now();
        let long_date = format!(
            "{}, {} {}",
            WEEKDAYS[t.wday as usize % 7],
            t.day,
            crate::widgets::MONTHS[(t.month as usize).saturating_sub(1).min(11)]
        );
        let dw = font::measure(&long_date, F_HEAD, false);
        font::draw(cv, &long_date, (w - dw) / 2, cy + dh + 24, (234, 236, 242), F_HEAD, false);
        let mut y = h * 3 / 10 + dh / 2 + 84 + cards_y;
        // the next event today or tomorrow, as a quiet pill
        let today = crate::widgets::days_from_civil(t.year as i64, t.month as i64, t.day as i64);
        if let Some(e) = crate::widgets::upcoming(today, 1).into_iter().find(|e| e.day <= today + 1) {
            let when = match e.minute {
                Some(m) => format!("{} {}:{:02}", crate::widgets::short_day(e.day, today), m / 60, m % 60),
                None => String::from(crate::widgets::short_day(e.day, today)),
            };
            let text = format!("{when}  -  {}", ellipsize(&e.title, F_SMALL, true, 260));
            let pw = font::measure(&text, F_SMALL, true) + 48;
            let px = (w - pw) / 2;
            cv.fill_round(px, y, pw, 32, 16, WHITE, 40);
            icon::draw(cv, Icon::CalendarLine, px + 12, y + 7, 18, WHITE);
            font::draw(cv, &text, px + 36, y + 8, WHITE, F_SMALL, true);
            y += 46;
        }
        // waiting notifications: the newest three as cards, or a count
        let n = self.notifs.len();
        if n > 0 && self.lock_notifs {
            let cwid = (w - 80).min(420);
            let cx = (w - cwid) / 2;
            for (k, nt) in self.notifs.iter().rev().take(3).enumerate() {
                self.draw_card(cv, nt, (cx, y + k as i32 * 76, cwid, 68), now, false);
            }
            if n > 3 {
                let more = format!("{} more", n - 3);
                font::draw_centered(cv, &more, cx, y + 3 * 76 + 4, cwid, (220, 222, 230), F_SMALL, true);
            }
        } else if n > 0 {
            let s = if n == 1 { "1 notification".to_string() } else { format!("{n} notifications") };
            let sw = font::measure(&s, F_SMALL, true) + 28;
            let sx = (w - sw) / 2;
            cv.fill_round(sx, y, sw, 28, 9, WHITE, 36);
            font::draw_centered(cv, &s, sx, y + 7, sw, WHITE, F_SMALL, true);
        }
        // swipe-up affordance: a chevron that drifts up and down, a hint and a handle
        let phase = (now % 2400) as f32 / 2400.0;
        let bob = if self.animations { (sin(phase * TAU) * 5.0) as i32 } else { 0 };
        icon::draw_a(cv, Icon::ArrowUp, w / 2 - 10, h - 104 + dy + bob, 20, WHITE, 210);
        let hint = "Swipe up or press any key";
        let hw = font::measure(hint, F_SMALL, false);
        font::draw(cv, hint, (w - hw) / 2, h - 62 + dy, (214, 216, 224), F_SMALL, false);
        cv.fill_round(w / 2 - 60, h - 28 + dy, 120, 5, 3, WHITE, 200);
        let _ = (self.drag_unlock, &cv);
    }

    /// The soft shadow under the lock sheet's bottom edge while it moves.
    fn draw_lock_edge(&self, cv: &mut Canvas, dy: i32) {
        let (w, h) = (self.w, self.h);
        if dy < 0 {
            for i in 0..26 {
                let y = dy + h + i;
                if (0..h).contains(&y) {
                    cv.fill_rect_blend(0, y as usize, w as usize, 1, (0, 0, 0), (52 - i * 2) as u8);
                }
            }
        }
    }
    fn draw_pills(&self, cv: &mut Canvas) {
        let items = self.bar_items();
        let full = self.topbar == 0;
        if full {
            // one frosted bar across the top edge
            self.glass(cv, 0, 0, self.w, 32, 0, FROST, 175);
            cv.fill_rect_blend(0, 31, self.w as usize, 1, (0, 0, 0), 28);
        } else {
            // two floating pills
            let l = (items[0].0 .0, 10, items[1].0 .0 + items[1].0 .2 - items[0].0 .0, 34);
            let r0 = items[2].0;
            let r = (r0.0, 10, self.w - 14 - r0.0, 34);
            for p in [l, r] {
                self.glass(cv, p.0, p.1, p.2, p.3, 13, FROST, 165);
                cv.stroke_round(p.0, p.1, p.2, p.3, 13, WHITE, 85, 1.0);
            }
        }
        for (k, (r, item)) in items.iter().enumerate() {
            let (x, y, w, h) = *r;
            let hov = inside(self.mx, self.my, x, y, w, h) && *item != Bar::AppName;
            let open = match item {
                Bar::Status => self.cc_open,
                Bar::Bell => self.notif_open,
                Bar::Clock => self.cal_open,
                Bar::Launcher | Bar::Search => self.lib_open,
                _ => false,
            };
            // hover: with the animation on, the highlight grows out of the
            // middle of the item as the pointer arrives and melts away after
            let g = if self.bar_hover == 1 && self.animations { self.bar_glow.get(k).copied().unwrap_or(0.0) } else if hov { 1.0 } else { 0.0 };
            if open {
                cv.fill_round(x + 2, y + 4, w - 4, h - 8, 8, (0, 0, 0), 30);
            } else if g > 0.01 {
                let e = g * g * (3.0 - 2.0 * g);
                let pw = ((w - 4) as f32 * (0.6 + 0.4 * e)) as i32;
                let ph = ((h - 8) as f32 * (0.72 + 0.28 * e)) as i32;
                cv.fill_round(x + (w - pw) / 2, y + (h - ph) / 2, pw, ph, 8, (0, 0, 0), (19.0 * e) as u8);
            }
            let cy = y + h / 2;
            match item {
                Bar::Launcher => {
                    // the QuartzOS mark; it grows a little under the pointer
                    let ms = 18 + (4.0 * g) as i32 / 2 * 2;
                    draw_mark(cv, x + 18 - ms / 2, cy - ms / 2, ms, INK, 255);
                }
                Bar::AppName => {
                    let name = self.z.last().map(|&t| self.title(t)).unwrap_or("Desktop");
                    font::draw(cv, name, x + 6, cy - 8, INK, F_MENU, true);
                }
                Bar::Search => icon::draw(cv, Icon::Search, x + 7, cy - 10, 20, INK),
                Bar::Status => {
                    // Wi-Fi, Bluetooth and volume, as they really are
                    let net = self.net_status();
                    let dim = (150, 152, 160);
                    let (wc, bc) = (if net.0 { INK } else { dim }, if net.1 { INK } else { dim });
                    let online = crate::net::connected();
                    if online {
                        // a wired / tethered connection: the globe, lit
                        icon::draw(cv, Icon::Globe, x + 6, cy - 10, 20, INK);
                    } else {
                        icon::draw(cv, Icon::Wifi, x + 6, cy - 10, 20, wc);
                    }
                    if !net.0 && !online {
                        cv.aa_line16((x + 9) * 16, (cy + 8) * 16, (x + 25) * 16, (cy - 8) * 16, 22, dim, 255);
                    }
                    icon::draw(cv, Icon::Bluetooth, x + 34, cy - 10, 20, bc);
                    let vol = if self.mute || self.volume <= 0.0 { Icon::SpeakerSlash } else { Icon::Speaker };
                    icon::draw(cv, vol, x + 62, cy - 10, 20, INK);
                }
                Bar::Bell => {
                    icon::draw(cv, Icon::Bell, x + 7, cy - 10, 20, INK);
                    if !self.notifs.is_empty() {
                        cv.fill_circle(x + 24, cy - 7, 3, self.accent);
                    }
                }
                Bar::Clock => {
                    font::draw(cv, &self.bar_clock(), x + 8, cy - 8, INK, F_MENU, true);
                }
            }
        }
    }

    /// (Wi-Fi connected, Bluetooth on). False until those drivers exist.
    fn net_status(&self) -> (bool, bool) {
        (false, false)
    }

    fn draw_cc(&self, cv: &mut Canvas) {
        let (x, y) = self.cc_origin();
        let (w, h) = self.cc.size();
        self.panel(cv, x, y, w, h, 24);
        let ctx = self.cc_ctx(&self.clock, &self.date);
        self.cc.draw(cv, x, y, &ctx, self.mx, self.my);
    }

    fn brightness_frac(&self) -> f32 {
        (self.brightness - 0.3) / 0.7
    }

    /// A slim slider in the row `r` (track centred vertically).
    fn slider(&self, cv: &mut Canvas, r: R, frac: f32, active: bool) {
        let (x, y, w, h) = r;
        let cy = y + h / 2 + 4;
        cv.fill_round(x, cy - 3, w, 6, 3, (0, 0, 0), 26);
        let fw = (w as f32 * frac.clamp(0.0, 1.0)) as i32;
        let col = if active { self.accent } else { (170, 172, 180) };
        if fw > 0 {
            cv.fill_round(x, cy - 3, fw.max(6), 6, 3, col, 255);
        }
        let kx = x + fw.clamp(9, w - 9);
        cv.fill_round(kx - 10, cy - 9, 20, 20, 10, (0, 0, 0), 30); // shadow
        cv.fill_circle(kx, cy - 1, 9, WHITE);
        cv.stroke_round(kx - 9, cy - 10, 18, 18, 9, (0, 0, 0), 36, 1.0);
    }

    /// Notification centre panel rect, its "Clear" button, and the cards
    /// on screen as (index into `notifs`, rect).
    fn notif_layout(&self) -> (R, R, Vec<(usize, R)>) {
        let x = self.w - NOTIF_W - 12 + ((1.0 - self.notif_pos) * (NOTIF_W + 24) as f32) as i32;
        let y = top() - 2;
        let (head, card_h, gap, pad) = (54, 68, 8, 12);
        let max_h = self.h - y - 12;
        let fit = ((max_h - head - pad) / (card_h + gap)).max(1) as usize;
        let n = self.notifs.len().min(fit);
        let mut cards = Vec::new();
        for (k, i) in (0..self.notifs.len()).rev().take(n).enumerate() {
            cards.push((i, (x + pad, y + head + k as i32 * (card_h + gap), NOTIF_W - pad * 2, card_h)));
        }
        let h = if n == 0 { head + 120 } else { head + n as i32 * (card_h + gap) - gap + pad };
        let clear_w = font::measure("Clear all", F_SMALL, true) + 20;
        ((x, y, NOTIF_W, h.min(max_h)), (x + NOTIF_W - pad - clear_w, y + 14, clear_w, 28), cards)
    }

    /// The dismiss button of a notification card.
    fn card_close(r: R) -> R {
        (r.0 + r.2 - 30, r.1 + 8, 22, 22)
    }

    /// One notification: app icon, title, age, body.
    fn draw_card(&self, cv: &mut Canvas, n: &Notif, r: R, now: u64, closable: bool) {
        let (x, y, w, h) = r;
        let hov = inside(self.mx, self.my, x, y, w, h);
        cv.fill_round(x, y, w, h, 14, WHITE, if hov && closable { 235 } else { 190 });
        cv.stroke_round(x, y, w, h, 14, (0, 0, 0), 18, 1.0);
        match n.app {
            Some(a) => self.draw_app_tile(cv, a, x + 12, y + (h - 36) / 2, 36),
            None => {
                cv.fill_round(x + 12, y + (h - 36) / 2, 36, 36, 10, self.accent, 255);
                icon::draw(cv, Icon::Bell, x + 18, y + (h - 36) / 2 + 6, 24, WHITE);
            }
        }
        let tx = x + 60;
        let age = now.wrapping_sub(n.at) / 1000;
        let ago = if age < 60 {
            "now".to_string()
        } else if age < 3600 {
            format!("{}m ago", age / 60)
        } else {
            format!("{}h ago", age / 3600)
        };
        let aw = font::measure(&ago, F_SMALL, false);
        let right = x + w - 12;
        if hov && closable {
            let c = Self::card_close(r);
            let on = inside(self.mx, self.my, c.0, c.1, c.2, c.3);
            cv.fill_round(c.0, c.1, c.2, c.3, 11, (0, 0, 0), if on { 40 } else { 18 });
            let (cx, cy) = ((c.0 * 16) + c.2 * 8, (c.1 * 16) + c.3 * 8);
            cv.aa_line16(cx - 52, cy - 52, cx + 52, cy + 52, 24, SUBINK, 255);
            cv.aa_line16(cx - 52, cy + 52, cx + 52, cy - 52, 24, SUBINK, 255);
        } else {
            font::draw(cv, &ago, right - aw, y + 14, DIM, F_SMALL, false);
        }
        let title = ellipsize(&n.title, F_MENU, true, right - aw - 10 - tx);
        font::draw(cv, &title, tx, y + 13, INK, F_MENU, true);
        let body = ellipsize(&n.body, F_SMALL, false, right - tx);
        font::draw(cv, &body, tx, y + 36, SUBINK, F_SMALL, false);
    }

    fn draw_notifs(&self, cv: &mut Canvas) {
        let now = apic::now_ms();
        let ((x, y, w, h), clear, cards) = self.notif_layout();
        self.panel(cv, x, y, w, h, 18);
        font::draw(cv, "Notifications", x + 18, y + 18, INK, F_HEAD, true);
        if self.notifs.is_empty() {
            icon::draw(cv, Icon::BellSlash, x + (w - 32) / 2, y + 62, 32, DIM);
            font::draw_centered(cv, "No new notifications", x, y + 104, w, SUBINK, F_MENU, false);
            return;
        }
        let on = inside(self.mx, self.my, clear.0, clear.1, clear.2, clear.3);
        cv.fill_round(clear.0, clear.1, clear.2, clear.3, 9, (0, 0, 0), if on { 26 } else { 12 });
        font::draw_centered(cv, "Clear all", clear.0, clear.1 + 7, clear.2, INK, F_SMALL, true);
        for (i, r) in cards {
            self.draw_card(cv, &self.notifs[i], r, now, true);
        }
    }

    /// Is the banner for the newest notification on screen?
    fn toast_visible(&self, now: u64) -> bool {
        !self.notif_open && !self.notifs.is_empty() && self.last_toast_at != 0 && now.wrapping_sub(self.last_toast_at) <= 4000
    }

    fn draw_toast(&self, cv: &mut Canvas, now: u64) {
        if !self.toast_visible(now) {
            return;
        }
        let n = self.notifs.last().unwrap();
        // slide in from the right edge over ~200 ms
        let t = (now.wrapping_sub(self.last_toast_at) as f32 / 200.0).min(1.0);
        let ease = 1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t);
        let (tw, th) = (NOTIF_W - 24, 68);
        let tx = self.w - 12 - tw + ((1.0 - ease) * (tw + 24) as f32) as i32;
        let ty = top() - 2;
        soft_shadow(cv, tx, ty, tw, th, 14);
        self.glass(cv, tx, ty, tw, th, 14, (244, 245, 248), 200);
        cv.stroke_round(tx, ty, tw, th, 14, (0, 0, 0), 30, 1.0);
        self.draw_card(cv, n, (tx, ty, tw, th), now, false);
    }

    fn draw_window(&self, cv: &mut Canvas, app: usize, focused: bool, now: u64) {
        let w = self.wins[app];
        if !w.open {
            return;
        }
        let (mut x, mut y, mut ww, mut hh) = w.rect();
        if ww < 8 || hh < 8 {
            return;
        }
        let (ix, iy, dsz) = self.dock_icon_rect(self.win_app(app).unwrap_or(app));
        // Genie: a minimizing or restoring window pours into its dock icon.
        if w.genie && self.min_effect == 0 && self.animations {
            if let Some(e) = &self.ext[app] {
                let t = 1.0 - ((w.aw - dsz as f32) / (w.nw - dsz).max(1) as f32).clamp(0.0, 1.0);
                if t < 0.995 {
                    let from = (w.nx, w.ny, w.nw, w.nh);
                    cv.blit_shm_genie(e.shm.frames(), e.bw, e.bh, TITLE_H, (246, 247, 250), from, (ix, iy, dsz, dsz), t);
                }
                return;
            }
        }
        if w.min && ww <= dsz + 8 {
            return; // tucked away into the dock
        }
        // How far the open/close animation is (1 = at full size).
        let p = ((w.aw / w.nw.max(1) as f32 + w.ah / w.nh.max(1) as f32) / 2.0).clamp(0.0, 1.0);
        let moving = p < 0.995 && self.transitions && self.animations && !w.maxed;
        let smooth = |v: f32| v * v * (3.0 - 2.0 * v);
        let mut rad = 11;
        if moving {
            match self.open_anim {
                // Shape Morph: a rounded tile that squares off into the window
                0 => {
                    let r0 = (ww.min(hh) / 2) as f32;
                    rad = (r0 + (11.0 - r0) * smooth(p)) as i32;
                }
                // Fluid Unfold: opens across first, then unfolds downwards
                2 => {
                    let (cx, cy) = (x + ww / 2, y + hh / 2);
                    let fw = (w.nw as f32 * smooth((p * 1.6).min(1.0))) as i32;
                    let fh = (w.nh as f32 * smooth(((p - 0.35) / 0.65).clamp(0.0, 1.0))) as i32;
                    ww = fw.max(dsz);
                    hh = fh.max(TITLE_H.min(dsz));
                    x = cx - ww / 2;
                    y = cy - hh / 2;
                    rad = (14 - (3.0 * p) as i32).max(8);
                }
                // Spatial Expansion: the rect itself flies and grows
                _ => {}
            }
        }
        rad = rad.min(ww / 2).min(hh / 2).max(2);
        soft_shadow(cv, x, y, ww, hh, rad);
        // frosted (Mica) window body + a slightly lighter header
        self.glass(cv, x, y, ww, hh, rad, (252, 252, 254), 216);
        if moving && p < 0.55 {
            // the shell alone: tinted, with the app's icon (no content yet)
            cv.fill_round(x, y, ww, hh, rad, self.accent, ((0.55 - p) * 180.0) as u8);
            cv.stroke_round(x, y, ww, hh, rad, WHITE, 90, 1.0);
            if let Some(a) = self.win_app(app) {
                let s = (ww.min(hh) as f32 * 0.46) as i32;
                if s > 8 {
                    self.draw_app_tile(cv, a, x + (ww - s) / 2, y + (hh - s) / 2, s);
                }
            }
            return;
        }
        // the terminal gets a dark title bar to match its body
        let dark = app == 0 && self.ext[app].is_none();
        if dark {
            self.glass(cv, x, y, ww, TITLE_H.min(hh), rad, (34, 35, 42), 240);
            cv.fill_rect((x + 1).max(0) as usize, (y + TITLE_H).max(0) as usize, (ww - 2).max(0) as usize, 1, (52, 54, 62));
        } else {
            self.glass(cv, x, y, ww, TITLE_H.min(hh), rad, (246, 247, 250), 198);
            cv.fill_rect((x + 1).max(0) as usize, (y + TITLE_H).max(0) as usize, (ww - 2).max(0) as usize, 1, BORDER);
        }
        cv.stroke_round(x, y, ww, hh, rad, BORDER, 220, 1.0);

        self.draw_controls(cv, app, x, y, ww, focused);

        // app icon + title, left-aligned
        let mut tx = x + 14;
        if let Some(a) = self.win_app(app) {
            self.draw_app_tile(cv, a, x + 12, y + (TITLE_H - 20) / 2, 20);
            tx = x + 40;
        }
        let ctl = ctl_rects(x, y, ww);
        let room = ctl[0].0 - 16 - tx;
        if room > 20 {
            let t = ellipsize(self.title(app), F_MENU, true, room);
            let tc = match (dark, focused) {
                (true, true) => (232, 234, 240),
                (true, false) => (140, 142, 150),
                (false, true) => INK,
                (false, false) => DIM,
            };
            font::draw(cv, &t, tx, y + (TITLE_H - 16) / 2, tc, F_MENU, true);
        }

        // content fades in over the last part of the animation
        let fade = if moving { (((p - 0.55) / 0.4).clamp(0.0, 1.0) * 256.0) as u32 } else { 256 };

        if let Some(e) = &self.ext[app] {
            let (cw, ch) = (ww - 2, hh - TITLE_H - 2);
            if ch < 4 {
                return;
            }
            let (_, _, tw, th) = self.target_rect(app);
            let settled = (w.aw - tw).abs() < 1.0 && (w.ah - th).abs() < 1.0;
            if e.resizable && settled && (e.bw as i32 != ww || e.bh as i32 != hh - TITLE_H) {
                // the app hasn't redrawn at the new size yet: show its last
                // frame at 1:1 (no stretching) on the window background
                let (bw, bh) = ((e.bw as i32).min(cw), (e.bh as i32).min(ch));
                cv.fill_round(x + 1, y + TITLE_H + 1, cw, ch, 10, (250, 250, 252), 255);
                cv.blit_shm_crop(x + 1, y + TITLE_H + 1, bw, bh, e.shm.frames(), e.bw, e.bh);
            } else {
                let glass = (!self.reduce_transparency && self.window_glass > 0).then(|| (&self.blur[..], 256 - self.window_glass * 2));
                cv.blit_shm(x + 1, y + TITLE_H + 1, cw, ch, e.shm.frames(), e.bw, e.bh, 10, glass, fade);
            }
        } else if ww >= 160 && hh >= 110 {
            self.render_app(cv, app, x, y + TITLE_H, ww, hh - TITLE_H, now);
        }
    }

    /// QuartzOS window controls: one soft capsule holding three line
    /// glyphs (minimize, maximize/restore, close). Hovering a segment
    /// fills it; close turns red.
    fn draw_controls(&self, cv: &mut Canvas, app: usize, x: i32, y: i32, ww: i32, focused: bool) {
        let r = ctl_rects(x, y, ww);
        let cap = ctl_capsule(&r);
        let dark = app == 0 && self.ext[app].is_none();
        let edge = if dark { WHITE } else { (0, 0, 0) };
        cv.fill_round(cap.0, cap.1, cap.2, cap.3, 9, edge, if focused { 10 } else { 6 });
        cv.stroke_round(cap.0, cap.1, cap.2, cap.3, 9, edge, if focused { 18 } else { 10 }, 1.0);
        let can_max = self.resizable(app);
        let maxed = self.wins[app].maxed;
        let ink = match (dark, focused) {
            (true, true) => (214, 216, 224),
            (true, false) => (120, 122, 130),
            (false, true) => (64, 66, 74),
            (false, false) => (150, 152, 160),
        };
        for (k, b) in r.iter().enumerate() {
            let hov = inside(self.mx, self.my, b.0, b.1, b.2, b.3) && (k != 1 || can_max);
            let mut fg = ink;
            if hov {
                if k == 2 {
                    cv.fill_round(b.0, b.1, b.2, b.3, 7, (226, 66, 58), 255);
                    fg = WHITE;
                } else {
                    cv.fill_round(b.0, b.1, b.2, b.3, 7, edge, if dark { 34 } else { 22 });
                    fg = if dark { WHITE } else { INK };
                }
            }
            let a = if k == 1 && !can_max { 70 } else { 255 };
            // glyph centre in 1/16 px
            let (cx, cy) = (b.0 * 16 + b.2 * 8, b.1 * 16 + b.3 * 8);
            let sw = 22; // stroke ~1.4 px
            match k {
                0 => cv.aa_line16(cx - 72, cy, cx + 72, cy, sw, fg, a),
                1 if maxed => {
                    // restore: two offset squares
                    let s = 56;
                    let (ox, oy) = (cx - 16, cy + 16);
                    square16(cv, ox, oy, s, sw, fg, a);
                    cv.aa_line16(ox - s + 32, oy - s - 32, ox + s + 32, oy - s - 32, sw, fg, a);
                    cv.aa_line16(ox + s + 32, oy - s - 32, ox + s + 32, oy + s - 32, sw, fg, a);
                }
                1 => square16(cv, cx, cy, 64, sw, fg, a),
                _ => {
                    let d = 60;
                    cv.aa_line16(cx - d, cy - d, cx + d, cy + d, sw, fg, a);
                    cv.aa_line16(cx - d, cy + d, cx + d, cy - d, sw, fg, a);
                }
            }
        }
    }

    /// On-screen rect of an app's tile in the App Library.
    fn lib_tile_rect(&self, app: usize) -> (i32, i32, i32, i32) {
        let cols = NAPPS.min(5) as i32;
        let (cell, tile) = (140, 86);
        let gx = self.w / 2 - cols * cell / 2;
        let k = library_apps().iter().position(|&a| a == app).unwrap_or(0) as i32;
        let col = k % cols;
        let row = k / cols;
        (gx + col * cell + (cell - tile) / 2, 170 + row * (cell + 20), tile, tile)
    }

    fn render_app(&self, cv: &mut Canvas, app: usize, x: i32, y: i32, w: i32, h: i32, now: u64) {
        match app {
            0 => {
                // the whole window body is the dark terminal
                cv.fill_rect((x + 1).max(0) as usize, y.max(0) as usize, (w - 2).max(0) as usize, 12, TERM_BG);
                cv.fill_round(x + 1, y, w - 2, h - 1, 11, TERM_BG, 255);
                self.term.render(cv, (x + 20) as usize, (y + 14) as usize, (w - 40) as usize, (h - 28) as usize, now, self.accent);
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
        draw_mark(cv, x + 4, y + 4, 96, INK, 255);
        let tx = x + 124;
        font::draw(cv, "QuartzOS", tx, y + 10, INK, 40, true);
        font::draw(cv, "Version 0.1 developer preview  -  x86-64", tx, y + 58, DIM, F_SMALL, false);
        let hw = crate::smbios::info();
        let model = format!("{} {}", hw.vendor.trim(), hw.product.trim());
        font::draw(cv, &ellipsize(model.trim(), F_MENU, true, 330), tx, y + 80, SUBINK, F_MENU, true);
        let secs = now / 1000;
        let (free, _, total) = crate::pmm::stats();
        let used_mib = (total - free) as u64 * 4096 / (1 << 20);
        let gpu = crate::pci::devices().into_iter().find(|d| d.class == 0x03).map(|d| crate::pci::vendor_name(d.vendor)).unwrap_or("Unknown");
        let disks = crate::ahci::disks();
        let storage = if crate::homestore::active() {
            format!("home/ saved on {}", crate::homestore::location())
        } else if disks.is_empty() {
            String::from("No supported disk (home/ in memory)")
        } else {
            format!("{} SATA disk(s), not formatted for QuartzOS", disks.len())
        };
        let audio = if crate::hda::present() { crate::hda::name() } else { String::from("None found") };
        let camera = if crate::uvc::PRESENT.load(core::sync::atomic::Ordering::Relaxed) { crate::uvc::NAME.lock().clone() } else { String::from("None found") };
        let cpu = crate::cpu::brand();
        let rows: [(&str, String); 10] = [
            ("Chip", String::from(cpu.trim())),
            ("Cores", format!("{} running ({} threads reported)", self.sys.cores, hw.threads.max(self.sys.cores as u32))),
            ("Memory", format!("{:.1} GB  -  {} MiB in use", self.sys.total_mib as f32 / 1024.0, used_mib)),
            ("Graphics", format!("{gpu}  -  {} x {}", self.w, self.h)),
            ("Storage", storage),
            ("Audio", audio),
            ("Camera", camera),
            ("Firmware", String::from(hw.bios.trim())),
            ("Kernel", String::from("Rust, preemptive SMP, own UEFI loader")),
            ("Uptime", fmt_time(secs)),
        ];
        let mut yy = y + 126;
        for (k, v) in rows.iter() {
            font::draw(cv, k, x, yy, DIM, F_MENU, false);
            let v = if v.is_empty() { "Unknown" } else { v.as_str() };
            font::draw(cv, &ellipsize(v, F_MENU, true, 330), x + 110, yy, INK, F_MENU, true);
            yy += 27;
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

    /// The launcher in the chosen style, moved `shift` px off its screen
    /// edge (it slides into place on unlock).
    fn draw_dock(&self, cv: &mut Canvas, shift: i32) {
        let (w, h) = (self.w, self.h);
        let (p, slots) = launcher_layout(w, h);
        let style = launcher();
        // move away from the edge it hugs
        let (sx, sy) = match style {
            L_RAIL_LEFT => (-shift, 0),
            L_RAIL_RIGHT => (shift, 0),
            L_DOCK_TOP => (0, -shift),
            _ => (0, shift),
        };
        let mv = |r: R| (r.0 + sx, r.1 + sy, r.2, r.3);
        let (px, py, pw, ph) = mv(p);
        match style {
            L_RAIL_LEFT | L_RAIL_RIGHT => {
                // attached to the edge: round only the inner corners by
                // drawing the panel partly off screen
                let (x, ww) = if style == L_RAIL_LEFT { (px - 18, pw + 18) } else { (px, pw + 18) };
                soft_shadow(cv, x, py, ww, ph, 18);
                self.glass(cv, x, py, ww, ph, 18, FROST, 170);
                cv.stroke_round(x, py, ww, ph, 18, WHITE, 85, 1.0);
            }
            L_WORKBENCH => {
                self.glass(cv, px, py, pw, ph, 0, FROST, 182);
                cv.fill_rect(px.max(0) as usize, py.max(0) as usize, pw as usize, 1, (255, 255, 255));
                cv.fill_rect_blend(px.max(0) as usize, (py + 1).max(0) as usize, pw as usize, 1, (0, 0, 0), 24);
            }
            L_SHELF => {
                let hov = inside(self.mx, self.my, px, py, pw, ph);
                soft_shadow(cv, px, py, pw, ph, 16);
                self.glass(cv, px, py, pw, ph, 16, FROST, if hov { 210 } else { 175 });
                cv.stroke_round(px, py, pw, ph, 16, WHITE, 90, 1.0);
                // a 3x3 grid of dots
                for k in 0..9 {
                    let (gx, gy) = (px + 16 + (k % 3) * 10, py + 16 + (k / 3) * 10);
                    cv.fill_round(gx, gy, 6, 6, 3, if self.lib_open { self.accent } else { INK }, 230);
                }
                return;
            }
            _ => {
                soft_shadow(cv, px, py, pw, ph, 20);
                self.glass(cv, px, py, pw, ph, 20, FROST, 160);
                cv.stroke_round(px, py, pw, ph, 20, WHITE, 85, 1.0);
            }
        }
        let mut label: Option<(usize, R)> = None;
        // Magnify: bigger icons push their neighbours apart, centred on the
        // pointer, so nothing overlaps.
        let base = slots.first().map_or(48, |x| x.1 .2) as f32;
        let extra: Vec<f32> = (0..slots.len()).map(|k| (self.dock_scale.get(k).copied().unwrap_or(1.0) - 1.0) * base).collect();
        let total: f32 = extra.iter().sum();
        let mut before = 0.0f32;
        for (k, &(app, r)) in slots.iter().enumerate() {
            let (ix, iy, s, _) = mv(r);
            let hov = inside(self.mx, self.my, ix, iy, s, s);
            let sc = self.dock_scale.get(k).copied().unwrap_or(1.0);
            let ns = (s as f32 * sc + 0.5) as i32;
            let grow = ns - s;
            let shift = if self.dock_hover == 0 { (before + extra[k] / 2.0 - total / 2.0) as i32 } else { 0 };
            before += extra[k];
            // Lift: the icon rises out of the dock
            let lift = if self.dock_hover == 1 { ((sc - 1.0) * 120.0) as i32 } else { 0 };
            let (gx, gy) = match style {
                L_DOCK => (ix + shift - grow / 2, iy - grow - lift),
                L_DOCK_TOP => (ix + shift - grow / 2, iy + lift),
                L_RAIL_LEFT => (ix + lift, iy + shift - grow / 2),
                L_RAIL_RIGHT => (ix - grow - lift, iy + shift - grow / 2),
                _ => (ix - grow / 2, iy - grow / 2),
            };
            if self.dock_hover == 1 && lift > 1 && matches!(style, L_DOCK | L_DOCK_TOP) {
                // a soft light on the dock under the lifted icon
                let gw = s * 3 / 4;
                let ly = if style == L_DOCK { iy + s - 3 } else { iy - 1 };
                cv.fill_round(ix + (s - gw) / 2, ly, gw, 4, 2, self.accent, (lift * 12).min(150) as u8);
            }
            self.draw_app_tile(cv, app, gx, gy, ns);
            if self.app_running(app) {
                match style {
                    L_RAIL_LEFT => cv.fill_round(px + 2, iy + s / 2 - 8, 3, 16, 2, (60, 62, 70), 255),
                    L_RAIL_RIGHT => cv.fill_round(px + pw - 5, iy + s / 2 - 8, 3, 16, 2, (60, 62, 70), 255),
                    L_WORKBENCH => cv.fill_round(ix + s / 2 - 6, py + ph - 4, 12, 3, 2, self.accent, 255),
                    L_DOCK_TOP => cv.fill_circle(ix + s / 2, py + 3, 2, (70, 70, 78)),
                    _ => cv.fill_circle(ix + s / 2, py + ph - 3, 2, (70, 70, 78)),
                }
            }
            if hov && matches!(style, L_RAIL_LEFT | L_RAIL_RIGHT) {
                label = Some((app, (ix, iy, s, s)));
            }
        }
        self.draw_previews(cv);
        // Edge Rail: the name slides out next to the hovered icon
        if let Some((app, (ix, iy, s, _))) = label {
            let name = APP_NAMES[app];
            let tw = font::measure(name, F_MENU, true) + 24;
            let lx = if style == L_RAIL_LEFT { px + pw + 8 } else { px - 8 - tw };
            let ly = iy + (s - 30) / 2;
            soft_shadow(cv, lx, ly, tw, 30, 10);
            self.glass(cv, lx, ly, tw, 30, 10, FROST, 225);
            cv.stroke_round(lx, ly, tw, 30, 10, (0, 0, 0), 26, 1.0);
            font::draw_centered(cv, name, lx, ly + 7, tw, INK, F_MENU, true);
            let _ = ix;
        }
        if style == L_WORKBENCH {
            // running windows, then show-desktop and all-apps buttons
            let wins = self.running_windows();
            for (k, r) in workbench_chips(w, h, wins.len()).iter().enumerate() {
                let i = wins[k];
                let r = mv(*r);
                let focused = self.z.last() == Some(&i) && !self.wins[i].min;
                let hov = inside(self.mx, self.my, r.0, r.1, r.2, r.3);
                cv.fill_round(r.0, r.1, r.2, r.3, 9, WHITE, if focused { 235 } else if hov { 190 } else { 120 });
                if focused {
                    cv.fill_round(r.0 + 10, r.1 + r.3 - 3, r.2 - 20, 3, 2, self.accent, 255);
                }
                let is = r.3 - 12;
                if let Some(a) = self.win_app(i) {
                    self.draw_app_tile(cv, a, r.0 + 6, r.1 + 6, is);
                }
                let t = ellipsize(self.title(i), F_SMALL, focused, r.2 - is - 20);
                font::draw(cv, &t, r.0 + is + 12, r.1 + (r.3 - 14) / 2, if self.wins[i].min { DIM } else { INK }, F_SMALL, focused);
            }
            let (sd, all) = workbench_buttons(w, h);
            for (r, ic) in [(mv(sd), Icon::Expand), (mv(all), Icon::Dots)] {
                if inside(self.mx, self.my, r.0, r.1, r.2, r.3) {
                    cv.fill_round(r.0, r.1, r.2, r.3, 9, WHITE, 190);
                }
                icon::draw(cv, ic, r.0 + (r.2 - 24) / 2, r.1 + (r.3 - 24) / 2, 24, SUBINK);
            }
        }
    }

    /// Preview cards for the windows of the dock icon under the pointer:
    /// (window, card rect).
    fn dock_previews(&self) -> Vec<(usize, R)> {
        let Some(app) = self.preview_app else { return Vec::new() };
        let wins: Vec<usize> = self.app_windows(app).into_iter().rev().take(4).collect();
        if wins.is_empty() {
            return Vec::new();
        }
        let (p, _) = launcher_layout(self.w, self.h);
        let (ix, iy, s) = self.dock_icon_rect(app);
        let (cw, ch, gap) = (232, 168, 10);
        let n = wins.len() as i32;
        let style = launcher();
        let mut out = Vec::new();
        if matches!(style, L_RAIL_LEFT | L_RAIL_RIGHT) {
            let x = if style == L_RAIL_LEFT { p.0 + p.2 + 12 } else { p.0 - 12 - cw };
            let total = n * ch + (n - 1) * gap;
            let y0 = (iy + s / 2 - total / 2).clamp(top() + 4, self.h - total - 8);
            for (k, &i) in wins.iter().enumerate() {
                out.push((i, (x, y0 + k as i32 * (ch + gap), cw, ch)));
            }
        } else {
            let total = n * cw + (n - 1) * gap;
            let x0 = (ix + s / 2 - total / 2).clamp(8, self.w - total - 8);
            let y = if style == L_DOCK_TOP { p.1 + p.3 + 12 } else { p.1 - 12 - ch };
            for (k, &i) in wins.iter().enumerate() {
                out.push((i, (x0 + k as i32 * (cw + gap), y, cw, ch)));
            }
        }
        out
    }

    /// The area that keeps the previews open (cards plus the gap to the dock).
    fn preview_zone(&self) -> Option<R> {
        let cards = self.dock_previews();
        let (p, _) = launcher_layout(self.w, self.h);
        let first = cards.first()?.1;
        let last = cards.last()?.1;
        let (x0, y0) = (first.0.min(last.0), first.1.min(last.1));
        let (x1, y1) = ((first.0 + first.2).max(last.0 + last.2), (first.1 + first.3).max(last.1 + last.3));
        // stretch toward the launcher panel so the pointer can cross the gap
        let (x0, y0, x1, y1) = (x0.min(p.0.max(x0 - 40)), y0.min(p.1), x1.max((p.0 + p.2).min(x1 + 40)), y1.max(p.1 + p.3));
        Some((x0, y0, x1 - x0, y1 - y0))
    }

    fn draw_previews(&self, cv: &mut Canvas) {
        for (i, (x, y, w, h)) in self.dock_previews() {
            let Some(e) = &self.ext[i] else { continue };
            let hov = inside(self.mx, self.my, x, y, w, h);
            soft_shadow(cv, x, y, w, h, 14);
            self.glass(cv, x, y, w, h, 14, FROST, if hov { 235 } else { 215 });
            cv.stroke_round(x, y, w, h, 14, if hov { self.accent } else { WHITE }, if hov { 200 } else { 110 }, 1.0);
            let btn = preview_buttons((x, y, w, h));
            let t = ellipsize(self.title(i), F_SMALL, true, btn[0].0 - x - 18);
            font::draw(cv, &t, x + 12, y + 9, INK, F_SMALL, true);
            // minimize, maximize and close, like the title bar's capsule
            let cap = (btn[0].0 - 2, btn[0].1 - 2, btn[2].0 + btn[2].2 - btn[0].0 + 4, btn[0].3 + 4);
            cv.fill_round(cap.0, cap.1, cap.2, cap.3, 8, (0, 0, 0), 12);
            for (k, b) in btn.iter().enumerate() {
                let hot = inside(self.mx, self.my, b.0, b.1, b.2, b.3);
                if hot {
                    cv.fill_round(b.0, b.1, b.2, b.3, 6, if k == 2 { (226, 66, 58) } else { (0, 0, 0) }, if k == 2 { 255 } else { 24 });
                }
                let fg = if hot && k == 2 { WHITE } else { (64, 66, 74) };
                let (cx, cy) = (b.0 * 16 + b.2 * 8, b.1 * 16 + b.3 * 8);
                match k {
                    0 => cv.aa_line16(cx - 56, cy, cx + 56, cy, 20, fg, 255),
                    1 => square16(cv, cx, cy, 48, 20, fg, if self.resizable(i) { 255 } else { 90 }),
                    _ => {
                        cv.aa_line16(cx - 46, cy - 46, cx + 46, cy + 46, 20, fg, 255);
                        cv.aa_line16(cx - 46, cy + 46, cx + 46, cy - 46, 20, fg, 255);
                    }
                }
            }
            // the window's last frame, scaled to fit
            let (aw, ah) = (w - 20, h - 42);
            let sc = ((aw * 1000) / e.bw.max(1) as i32).min((ah * 1000) / e.bh.max(1) as i32);
            let (dw, dh) = (e.bw as i32 * sc / 1000, e.bh as i32 * sc / 1000);
            let (dx, dy) = (x + (w - dw) / 2, y + 32 + (ah - dh) / 2);
            cv.blit_shm(dx, dy, dw, dh, e.shm.frames(), e.bw, e.bh, 6, None, 256);
            if self.wins[i].min {
                cv.fill_round(x + w - 70, y + h - 24, 62, 18, 9, (0, 0, 0), 60);
                font::draw_centered(cv, "minimized", x + w - 70, y + h - 22, 62, WHITE, 12, false);
            }
        }
    }

    /// Program and built-in windows that are open, oldest first.
    fn running_windows(&self) -> Vec<usize> {
        (0..self.wins.len()).filter(|&i| self.wins[i].open && !self.wins[i].closing && (i < NAPPS || self.ext[i].is_some())).collect()
    }
    fn draw_app_tile(&self, cv: &mut Canvas, app: usize, x: i32, y: i32, s: i32) {
        if app == 14 {
            // the App Store: a white bag on accent-blue glass
            cv.fill_round(x, y, s, s, s * 23 / 100, (24, 122, 250), 255);
            cv.fill_round(x, y, s, s / 2, s * 23 / 100, (255, 255, 255), 30);
            icon::draw(cv, Icon::Bag, x + s / 5, y + s / 5, s * 3 / 5, WHITE);
            return;
        }
        if app == 13 {
            // the installer: the crystal on a dark tile
            cv.fill_round(x, y, s, s, s * 23 / 100, (30, 32, 42), 255);
            cv.fill_round(x, y, s, s / 2, s * 23 / 100, (255, 255, 255), 14);
            draw_mark(cv, x + s / 5, y + s / 5, s * 3 / 5, WHITE, 255);
            return;
        }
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
        for (k, app) in library_apps().into_iter().enumerate() {
            let col = k as i32 % cols;
            let row = k as i32 / cols;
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
        for (k, app) in library_apps().into_iter().enumerate() {
            let col = k as i32 % cols;
            let row = k as i32 / cols;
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
            mem: format!("{} MiB", crate::heap::size() / (1 << 20)),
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

/// Easing step for `dt` ms: 1 - 0.66^(dt/16), so motion takes the same
/// time whatever the frame rate.
fn ease_k(dt: u64) -> f32 {
    ease_keep(dt, 0.66)
}

/// 1 - keep^(dt/16): the share of the remaining distance to cover in `dt` ms
/// when `keep` of it is left after every 16 ms.
fn ease_keep(dt: u64, keep16: f32) -> f32 {
    let steps = dt as f32 / 16.0;
    let mut keep = 1.0f32;
    let whole = steps as u32;
    for _ in 0..whole.min(12) {
        keep *= keep16;
    }
    keep *= 1.0 - (1.0 - keep16) * (steps - whole as f32);
    (1.0 - keep).clamp(0.02, 0.97)
}

/// e^-x for x >= 0 (no libm in the kernel).
fn decay(x: f32) -> f32 {
    if x <= 0.0 {
        return 1.0;
    }
    let mut e = 1.0f32;
    let mut k = x;
    while k > 1.0 {
        e *= 0.367_879_4;
        k -= 1.0;
    }
    e / (1.0 + k + k * k / 2.0 + k * k * k / 6.0 + k * k * k * k / 24.0)
}

/// Cube root (Newton's method; no libm in the kernel).
fn cbrt(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut r = x.max(0.3);
    for _ in 0..12 {
        r -= (r * r * r - x) / (3.0 * r * r);
    }
    r
}

const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// Length of the unlock (lift) and lock (drop) animations.
fn lock_ms(locking: bool) -> u64 {
    if locking {
        760
    } else {
        620
    }
}

/// Top bar items.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bar {
    Launcher,
    AppName,
    Search,
    Status,
    Bell,
    Clock,
}

/// Height of the area the top bar takes (windows and panels start below).
static TOP_INSET: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(40);

fn top() -> i32 {
    TOP_INSET.load(core::sync::atomic::Ordering::Relaxed)
}

/// Launcher style (Settings > Desktop & Dock), see `win::S_LAUNCHER`.
static LAUNCHER: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub const L_DOCK: u32 = 0;
pub const L_RAIL_LEFT: u32 = 1;
pub const L_RAIL_RIGHT: u32 = 2;
pub const L_DOCK_TOP: u32 = 3;
pub const L_WORKBENCH: u32 = 4;
pub const L_SHELF: u32 = 5;

fn launcher() -> u32 {
    LAUNCHER.load(core::sync::atomic::Ordering::Relaxed)
}

/// Where the launcher and each pinned app sit: (panel, [(app, icon rect)]).
/// The App Shelf has no pinned icons; its single button is [`shelf_button`].
fn launcher_layout(w: i32, h: i32) -> (R, Vec<(usize, R)>) {
    let big = DOCK_ICON.load(core::sync::atomic::Ordering::Relaxed);
    let apps = dock_apps();
    let n = apps.len() as i32;
    match launcher() {
        L_RAIL_LEFT | L_RAIL_RIGHT => {
            // slim vertical rail attached to the screen edge
            let icon = (big - 8).clamp(36, 52);
            let (gap, pad) = (icon / 4, 10);
            let ph = (n * icon + (n - 1) * gap + pad * 2).min(h - 70);
            let step = (ph - pad * 2 - icon) / (n - 1).max(1);
            let pw = icon + pad * 2;
            let px = if launcher() == L_RAIL_LEFT { 0 } else { w - pw };
            let py = top() + (h - top() - ph) / 2;
            let slots = apps.iter().enumerate().map(|(i, &a)| (a, (px + pad, py + pad + i as i32 * step, icon, icon))).collect();
            ((px, py, pw, ph), slots)
        }
        L_WORKBENCH => {
            // full-width strip on the bottom edge: pinned apps on the left
            let icon = (big - 18).clamp(30, 44);
            let bh = icon + 16;
            let slots = apps.iter().enumerate().map(|(i, &a)| (a, (12 + i as i32 * (icon + 8), h - bh + 8, icon, icon))).collect();
            ((0, h - bh, w, bh), slots)
        }
        L_SHELF => {
            let b = shelf_button(w, h);
            (b, Vec::new())
        }
        style => {
            let icon = big;
            let (gap, pad) = (icon / 3, 12i32);
            let dw = n * icon + (n - 1) * gap + pad * 2;
            let dh = icon + pad * 2;
            let dy = if style == L_DOCK_TOP { top() } else { h - dh - 14 };
            let dx = w / 2 - dw / 2;
            let slots = apps.iter().enumerate().map(|(i, &a)| (a, (dx + pad + i as i32 * (icon + gap), dy + pad, icon, icon))).collect();
            ((dx, dy, dw, dh), slots)
        }
    }
}

/// The App Shelf's launcher button (bottom-left corner).
fn shelf_button(_w: i32, h: i32) -> R {
    (16, h - 16 - 52, 52, 52)
}

/// Workbench right-hand section: (show desktop, all apps) buttons.
fn workbench_buttons(w: i32, h: i32) -> (R, R) {
    let (panel, _) = launcher_layout(w, h);
    let s = panel.3 - 16;
    ((w - 12 - s, panel.1 + 8, s, s), (w - 20 - 2 * s, panel.1 + 8, s, s))
}

/// Workbench middle section: one chip per open window.
fn workbench_chips(w: i32, h: i32, count: usize) -> Vec<R> {
    let (panel, slots) = launcher_layout(w, h);
    let start = slots.last().map_or(12, |s| s.1 .0 + s.1 .2) + 24;
    let (sd, _) = workbench_buttons(w, h);
    let end = sd.0 - panel.3 - 24;
    let cw = if count == 0 { 0 } else { ((end - start) / count as i32 - 6).min(200) };
    (0..count).map(|i| (start + i as i32 * (cw + 6), panel.1 + 8, cw, panel.3 - 16)).collect()
}

fn dock_hit(mx: i32, my: i32, w: i32, h: i32) -> Option<usize> {
    let (_, slots) = launcher_layout(w, h);
    let lift = if matches!(launcher(), L_DOCK) { 8 } else { 0 };
    slots.iter().find(|(_, r)| inside(mx, my, r.0, r.1 - lift, r.2, r.3 + lift)).map(|(a, _)| *a)
}
/// Minimize, maximize and close on a dock preview card.
fn preview_buttons(card: R) -> [R; 3] {
    let (bw, bh) = (24, 20);
    let y = card.1 + 6;
    let close = (card.0 + card.2 - 8 - bw, y, bw, bh);
    let max = (close.0 - 2 - bw, y, bw, bh);
    let min = (max.0 - 2 - bw, y, bw, bh);
    [min, max, close]
}

/// Title-bar buttons of a window at (x, y), width ww: minimize, maximize,
/// close (right to left ends at the window's right edge).
fn ctl_rects(x: i32, y: i32, ww: i32) -> [R; 3] {
    let (bw, bh, gap) = (30, 24, 2);
    let by = y + (TITLE_H - bh) / 2;
    let close = (x + ww - 10 - bw, by, bw, bh);
    let max = (close.0 - gap - bw, by, bw, bh);
    let min = (max.0 - gap - bw, by, bw, bh);
    [min, max, close]
}

/// The capsule drawn around the three buttons.
fn ctl_capsule(r: &[R; 3]) -> R {
    let (x0, y0) = (r[0].0 - 2, r[0].1 - 2);
    let x1 = r[2].0 + r[2].2 + 2;
    (x0, y0, x1 - x0, r[0].3 + 4)
}

/// Square outline centred at (cx, cy), half-size `s` (1/16 px units).
fn square16(cv: &mut Canvas, cx: i32, cy: i32, s: i32, sw: i32, c: Rgb, a: u8) {
    cv.aa_line16(cx - s, cy - s, cx + s, cy - s, sw, c, a);
    cv.aa_line16(cx + s, cy - s, cx + s, cy + s, sw, c, a);
    cv.aa_line16(cx + s, cy + s, cx - s, cy + s, sw, c, a);
    cv.aa_line16(cx - s, cy + s, cx - s, cy - s, sw, c, a);
}

/// Shorten `s` with an ellipsis so it fits in `max` px.
fn ellipsize(s: &str, size: i32, bold: bool, max: i32) -> String {
    if font::measure(s, size, bold) <= max {
        return s.to_string();
    }
    // the kernel font is ASCII only
    let dots = font::measure("...", size, bold);
    let mut out = String::new();
    for c in s.chars() {
        out.push(c);
        if font::measure(&out, size, bold) + dots > max {
            out.pop();
            break;
        }
    }
    let trimmed = out.trim_end().to_string();
    trimmed + "..."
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
