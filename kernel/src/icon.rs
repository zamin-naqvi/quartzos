//! Phosphor icon rendering from build-time coverage bitmaps.
//!
//! `build.rs` rasterizes each Phosphor glyph (Regular for UI/status, Fill for
//! app icons) at several pixel sizes into coverage bitmaps (`icon_gen.rs`). At
//! runtime we pick the nearest baked size, center the glyph in a square box, and
//! alpha-composite it in any tint color.

use crate::gfx::{Canvas, Rgb};

pub struct IconGlyph {
    pub px: i32,
    pub w: u16,
    pub h: u16,
    pub cov: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/icon_gen.rs"));

/// Icon ids — order MUST match the `PHOSPHOR` table in build.rs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Terminal = 0,
    Files = 1,
    Monitor = 2,
    Settings = 3,
    About = 4,
    TextEditor = 5,
    Calculator = 6,
    Browser = 7,
    Music = 8,
    Photos = 9,
    Calendar = 10,
    Notes = 11,
    Clock = 12,
    Camera = 13,
    Mail = 14,
    Maps = 15,
    Store = 16,
    Games = 17,
    Wifi = 18,
    Bluetooth = 19,
    Battery = 20,
    Bell = 21,
    Search = 22,
    Sliders = 23,
    Sun = 24,
    Speaker = 25,
    Moon = 26,
    Gear = 27,
    Airplane = 28,
    Close = 29,
    Minus = 30,
    Expand = 31,
    List = 32,
    Power = 33,
    Dots = 34,
    Cursor = 35,
    Hand = 36,
    Lock = 37,
    Restart = 38,
    Sparkle = 39,
    BellSlash = 40,
    SpeakerSlash = 41,
    MoonStars = 42,
    Image = 43,
    Grid = 44,
    Display = 45,
    NotePen = 46,
    FolderLine = 47,
    TerminalLine = 48,
    Pulse = 49,
    Desktop = 50,
    InfoLine = 51,
    LockLine = 52,
    Square = 53,
    Copy = 54,
    Trash = 55,
    FolderPlus = 56,
    CalendarLine = 57,
    Play = 58,
    Pause = 59,
    SkipFwd = 60,
    SkipBack = 61,
    UserCircle = 62,
    Cpu = 63,
    Drives = 64,
    Memory = 65,
    BatteryHigh = 66,
    Microphone = 67,
    CaretLeft = 68,
    CaretRight = 69,
    Lightning = 70,
    Keyboard = 71,
    ArrowUp = 72,
    Plus = 73,
    Warning = 74,
    Globe = 75,
    PaintBrush = 76,
    Eye = 77,
    WifiSlash = 78,
    BluetoothSlash = 79,
    CornersIn = 80,
    CornersOut = 81,
    MusicNote = 82,
    CloudSun = 83,
    Bag = 84,
}

fn nearest(set: &'static [IconGlyph], size: i32) -> &'static IconGlyph {
    let mut best = &set[0];
    let mut bd = (best.px - size).abs();
    for g in &set[1..] {
        let d = (g.px - size).abs();
        if d < bd {
            bd = d;
            best = g;
        }
    }
    best
}

/// Draw `icon` centered in a `size`x`size` box at (`x`,`y`), tinted `color`.
pub fn draw(cv: &mut Canvas, icon: Icon, x: i32, y: i32, size: i32, color: Rgb) {
    draw_a(cv, icon, x, y, size, color, 255);
}

/// Composite an icon into a straight-alpha RGBA buffer (used to bake sprites
/// like the mouse cursor once, so they can be blitted cheaply every frame).
pub fn stamp_rgba(buf: &mut [u8], bw: usize, bh: usize, icon: Icon, x: i32, y: i32, size: i32, color: Rgb) {
    let set = ICONS[icon as usize];
    let g = nearest(set, size);
    let gx = x + (size - g.w as i32) / 2;
    let gy = y + (size - g.h as i32) / 2;
    let gw = g.w as i32;
    for row in 0..g.h as i32 {
        let py = gy + row;
        if py < 0 || py >= bh as i32 {
            continue;
        }
        for col in 0..gw {
            let px = gx + col;
            if px < 0 || px >= bw as i32 {
                continue;
            }
            let sa = g.cov[(row * gw + col) as usize] as u32;
            if sa == 0 {
                continue;
            }
            let di = (py as usize * bw + px as usize) * 4;
            let da = buf[di + 3] as u32;
            let outa = sa + da * (255 - sa) / 255;
            if outa == 0 {
                continue;
            }
            let comp = |sc: u8, dc: u8| (((sc as u32 * sa) + (dc as u32 * da * (255 - sa) / 255)) / outa) as u8;
            buf[di] = comp(color.0, buf[di]);
            buf[di + 1] = comp(color.1, buf[di + 1]);
            buf[di + 2] = comp(color.2, buf[di + 2]);
            buf[di + 3] = outa as u8;
        }
    }
}

/// Draw with an extra global alpha (0..=255).
pub fn draw_a(cv: &mut Canvas, icon: Icon, x: i32, y: i32, size: i32, color: Rgb, alpha: u8) {
    let set = ICONS[icon as usize];
    let g = nearest(set, size);
    let gx = x + (size - g.w as i32) / 2;
    let gy = y + (size - g.h as i32) / 2;
    let w = g.w as i32;
    for row in 0..g.h as i32 {
        let py = gy + row;
        if py < 0 {
            continue;
        }
        let base = (row * w) as usize;
        for col in 0..w {
            let px = gx + col;
            if px < 0 {
                continue;
            }
            let cov = g.cov[base + col as usize];
            if cov == 0 {
                continue;
            }
            let a = ((cov as u16 * alpha as u16) / 255) as u8;
            cv.blend(px as usize, py as usize, color, a);
        }
    }
}
