//! Bake the UI font (Geist, Regular + SemiBold) and a set of Phosphor icons
//! into coverage atlases for `libquartz::gui`. Same record format as the
//! kernel's font atlases (see kernel/build.rs).

use std::fmt::Write as _;
use std::path::PathBuf;

use fontdue::{Font, FontSettings};

const FONT_SIZES: &[u32] = &[12, 13, 14, 16, 18, 22, 28];
const ICON_SIZES: &[u32] = &[16, 20, 24, 32, 48];
/// Large "display" sizes (Regular only) for numbers: clocks, calculators.
/// Only these characters are rasterized, which keeps every app small.
const DISPLAY_SIZES: &[u32] = &[40, 56];
const DISPLAY_CHARS: &str = "0123456789.,:-+=%()e ×÷−";
/// Characters beyond printable ASCII in every face, in this order after the
/// 95 ASCII records: multiply, divide, minus, ellipsis, degree, middle dot,
/// bullet, em dash.
const EXTRA_CHARS: &str = "×÷−…°·•—";

/// (enum name, phosphor name, fill?, codepoint) — order defines `gui::Icon`.
const ICONS: &[(&str, &str, bool, u32)] = &[
    ("Folder", "folder", true, 0xe24a),
    ("FileText", "file-text", true, 0xe23a),
    ("File", "file", true, 0xe230),
    ("App", "terminal-window", true, 0xeae8),
    ("House", "house", false, 0xe2c2),
    ("ArrowLeft", "arrow-left", false, 0xe058),
    ("ArrowUp", "arrow-up", false, 0xe08e),
    ("CaretRight", "caret-right", false, 0xe13a),
    ("Plus", "plus", false, 0xe3d4),
    ("Trash", "trash", false, 0xe4a6),
    ("Check", "check", false, 0xe182),
    ("FolderPlus", "folder-plus", false, 0xe258),
    ("FilePlus", "file-plus", false, 0xe236),
    ("Search", "magnifying-glass", false, 0xe30c),
    ("Pencil", "pencil-simple", false, 0xe3b4),
    ("Palette", "palette", false, 0xe6c8),
    ("Monitor", "monitor", false, 0xe32e),
    ("Speaker", "speaker-high", false, 0xe44a),
    ("Info", "info", false, 0xe2ce),
    ("Cursor", "cursor", false, 0xe1dc),
    ("Sparkle", "sparkle", false, 0xe6a2),
    ("Disk", "floppy-disk", false, 0xe248),
    ("Desktop", "desktop", false, 0xe560),
    ("Drives", "hard-drives", false, 0xe2a0),
    ("Download", "download-simple", false, 0xe20c),
    ("Image", "image", false, 0xe2ca),
    ("Cpu", "cpu", false, 0xe610),
    ("Wifi", "wifi-high", false, 0xe4ea),
    ("Sun", "sun", false, 0xe472),
    ("Copy", "copy", false, 0xe1ca),
    ("Grid", "squares-four", false, 0xe464),
    ("List", "list", false, 0xe2f0),
    ("Refresh", "arrow-clockwise", false, 0xe036),
    ("X", "x", false, 0xe4f6),
    ("Gear", "gear-six", true, 0xe272),
    ("Note", "note-pencil", true, 0xe34c),
    ("Clock", "clock", false, 0xe19a),
    ("Timer", "timer", false, 0xe492),
    ("Play", "play", true, 0xe3d0),
    ("Pause", "pause", true, 0xe39e),
    ("Flag", "flag", false, 0xe244),
    ("Reset", "arrow-counter-clockwise", false, 0xe038),
    ("Backspace", "backspace", false, 0xe0ae),
    ("Bell", "bell", false, 0xe0ce),
    ("Calculator", "calculator", false, 0xe538),
    ("ChartLine", "chart-line", false, 0xe154),
    ("Memory", "memory", false, 0xe9c4),
    ("Hourglass", "hourglass", false, 0xe2b2),
    ("Pulse", "pulse", false, 0xe000),
    ("Stop", "stop", true, 0xe46c),
    ("Divide", "divide", false, 0xe1fa),
    ("Minus", "minus", false, 0xe32a),
    ("Equals", "equals", false, 0xe21c),
    ("PlusMinus", "plus-minus", false, 0xe3d8),
    ("Percent", "percent", false, 0xe3b6),
    ("CaretDown", "caret-down", false, 0xe136),
    ("CaretUp", "caret-up", false, 0xe13c),
    ("CaretLeft", "caret-left", false, 0xe138),
    ("Calendar", "calendar-blank", false, 0xe10a),
    ("Brush", "paint-brush", false, 0xe6f0),
    ("Eraser", "eraser", false, 0xe21e),
    ("Undo", "arrow-u-up-left", false, 0xe08a),
    ("Bucket", "paint-bucket", false, 0xe392),
    ("FolderOpen", "folder-open", false, 0xe256),
    ("LineSeg", "line-segment", false, 0xe6d2),
    ("Rectangle", "rectangle", false, 0xe3f0),
    ("Circle", "circle", false, 0xe18a),
    // added for the calendar / notes / clock apps (codepoints checked against Phosphor 2.1)
    ("Star", "star", false, 0xe46a),
    ("StarFill", "star", true, 0xe46a),
    ("PushPin", "push-pin", false, 0xe3e2),
    ("PushPinFill", "push-pin", true, 0xe3e2),
    ("Sliders", "sliders-horizontal", false, 0xe434),
    ("Moon", "moon", false, 0xe330),
    ("Globe", "globe", false, 0xe288),
    ("Alarm", "alarm", false, 0xe006),
    ("Repeat", "repeat", false, 0xe3f6),
    ("TextB", "text-b", false, 0xe5be),
    ("TextItalic", "text-italic", false, 0xe5c0),
    ("ListBullets", "list-bullets", false, 0xe2f2),
    ("ListNumbers", "list-numbers", false, 0xe2f6),
    ("CheckSquare", "check-square", false, 0xe186),
    ("Square", "square", false, 0xe45e),
    ("Tag", "tag", false, 0xe478),
    ("Eye", "eye", false, 0xe220),
    ("EyeSlash", "eye-slash", false, 0xe224),
    ("Warning", "warning", false, 0xe4e0),
    ("CheckCircle", "check-circle", false, 0xe184),
    ("XCircle", "x-circle", false, 0xe4f8),
    ("DotsThree", "dots-three", false, 0xe1fe),
    ("Hash", "hash", false, 0xe2a2),
    ("MoonStars", "moon-stars", false, 0xe58e),
    ("Lightning", "lightning", false, 0xe2de),
    ("Heart", "heart", false, 0xe2a8),
    ("Keyboard", "keyboard", false, 0xe2d8),
    ("Archive", "archive", false, 0xe00c),
    ("CalendarCheck", "calendar-check", false, 0xe712),
    ("CalendarPlus", "calendar-plus", false, 0xe714),
    ("StickyNote", "note", false, 0xe34a),
    ("BellSlash", "bell-slash", false, 0xe0d4),
    ("TextAa", "text-aa", false, 0xe6ee),
    ("SortAsc", "sort-ascending", false, 0xe444),
    ("Funnel", "funnel", false, 0xe266),
    ("Clipboard", "clipboard", false, 0xe196),
    ("MapPin", "map-pin", false, 0xe316),
    // camera, photos, music, voice recording
    ("Camera", "camera", false, 0xe10e),
    ("Microphone", "microphone", false, 0xe326),
    ("Waveform", "waveform", false, 0xe802),
    ("Record", "record", true, 0xe3ee),
    ("MusicNotes", "music-notes", true, 0xe340),
    ("SpeakerSlash", "speaker-slash", false, 0xe45a),
    ("FrameCorners", "frame-corners", false, 0xe626),
    // settings
    ("Lock", "lock-simple", false, 0xe308),
    ("Mouse", "mouse", false, 0xe33a),
    ("SunDim", "sun-dim", false, 0xe474),
    ("SpeakerLow", "speaker-low", false, 0xe44c),
    // added for menus, Settings and Files
    ("Bluetooth", "bluetooth", false, 0xe0da),
    ("Scissors", "scissors", false, 0xeae0),
    ("ArrowSquareOut", "arrow-square-out", false, 0xe5de),
    ("CornersOut", "corners-out", false, 0xe1d0),
];

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let fonts = format!("{dir}/../../assets/fonts");
    for f in ["Geist-Regular.ttf", "Geist-SemiBold.ttf", "Phosphor.ttf", "Phosphor-Fill.ttf"] {
        println!("cargo:rerun-if-changed={fonts}/{f}");
    }
    let load = |f: &str| Font::from_bytes(std::fs::read(format!("{fonts}/{f}")).unwrap().as_slice(), FontSettings::default()).unwrap();
    let regular = load("Geist-Regular.ttf");
    let semibold = load("Geist-SemiBold.ttf");
    let reg = load("Phosphor.ttf");
    let fill = load("Phosphor-Fill.ttf");

    let mut body = String::from("// Generated by libquartz/build.rs.\n");
    for (wname, bold) in [("REGULAR", false), ("BOLD", true)] {
        let mut faces = String::new();
        for &px in FONT_SIZES {
            let (meta, atlas, line) = rasterize_face(if bold { &semibold } else { &regular }, px, false, None);
            let m = format!("f_{}_{px}.meta", wname.to_lowercase());
            let a = format!("f_{}_{px}.atlas", wname.to_lowercase());
            std::fs::write(out.join(&m), meta).unwrap();
            std::fs::write(out.join(&a), atlas).unwrap();
            writeln!(faces, "    FaceData {{ px: {px}, line_height: {line}, meta: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{m}\")), atlas: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{a}\")) }},").unwrap();
        }
        writeln!(body, "pub(crate) static {wname}: &[FaceData] = &[\n{faces}];").unwrap();
    }
    let mut faces = String::new();
    for &px in DISPLAY_SIZES {
        let (meta, atlas, line) = rasterize_face(&regular, px, false, Some(DISPLAY_CHARS));
        let m = format!("f_display_{px}.meta");
        let a = format!("f_display_{px}.atlas");
        std::fs::write(out.join(&m), meta).unwrap();
        std::fs::write(out.join(&a), atlas).unwrap();
        writeln!(faces, "    FaceData {{ px: {px}, line_height: {line}, meta: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{m}\")), atlas: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{a}\")) }},").unwrap();
    }
    writeln!(body, "pub(crate) static DISPLAY: &[FaceData] = &[\n{faces}];").unwrap();
    writeln!(body, "pub(crate) const EXTRA_CHARS: &str = {EXTRA_CHARS:?};").unwrap();

    let mut enum_src = String::from("/// Phosphor icons available to apps (MIT licensed).\n#[derive(Clone, Copy, PartialEq, Eq, Debug)]\npub enum Icon {\n");
    let mut table = String::from("pub(crate) static ICONS: &[&[IconGlyph]] = &[\n");
    for (i, (ename, _, isfill, cp)) in ICONS.iter().enumerate() {
        writeln!(enum_src, "    {ename} = {i},").unwrap();
        let font = if *isfill { &fill } else { &reg };
        let ch = char::from_u32(*cp).unwrap();
        assert!(font.lookup_glyph_index(ch) != 0, "icon {ename}: U+{cp:X} is not in the Phosphor font");
        let mut g = String::new();
        for &px in ICON_SIZES {
            let (m, bmp) = font.rasterize(ch, px as f32);
            let f = format!("i_{i}_{px}.cov");
            std::fs::write(out.join(&f), bmp).unwrap();
            writeln!(g, "    IconGlyph {{ px: {px}, w: {}, h: {}, cov: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{f}\")) }},", m.width, m.height).unwrap();
        }
        writeln!(body, "static ICON_{i}: &[IconGlyph] = &[\n{g}];").unwrap();
        writeln!(table, "    ICON_{i},").unwrap();
    }
    enum_src.push_str("}\n");
    table.push_str("];\n");
    body.push_str(&table);
    body.push_str(&enum_src);
    std::fs::write(out.join("gui_assets.rs"), body).unwrap();
}

/// 95 ASCII glyphs then `EXTRA_CHARS`; 14-byte records: off u32, w u16, h u16,
/// adv i16, xmin i16, top i16.
fn rasterize_face(font: &Font, px: u32, bold: bool, only: Option<&str>) -> (Vec<u8>, Vec<u8>, i32) {
    let fpx = px as f32;
    let lm = font.horizontal_line_metrics(fpx).unwrap();
    let ascent = lm.ascent;
    let line = (lm.ascent - lm.descent + lm.line_gap).round() as i32;
    let (mut meta, mut atlas) = (Vec::new(), Vec::new());
    for code in (0x20u8..=0x7E).map(char::from).chain(EXTRA_CHARS.chars()) {
        let (mut m, mut bmp) = font.rasterize(code, fpx);
        if only.is_some_and(|set| !set.contains(code)) {
            // Not in this face: no bitmap (the advance is kept for layout).
            m.width = 0;
            m.height = 0;
            bmp.clear();
        }
        if bold && m.width > 0 {
            let src = bmp.clone();
            for y in 0..m.height {
                for x in 1..m.width {
                    let i = y * m.width + x;
                    bmp[i] = bmp[i].max(src[i - 1]);
                }
            }
        }
        contrast(&mut bmp);
        let off = atlas.len() as u32;
        atlas.extend_from_slice(&bmp);
        meta.extend_from_slice(&off.to_le_bytes());
        meta.extend_from_slice(&(m.width as u16).to_le_bytes());
        meta.extend_from_slice(&(m.height as u16).to_le_bytes());
        meta.extend_from_slice(&((m.advance_width.round() as i16) + bold as i16).to_le_bytes());
        meta.extend_from_slice(&(m.xmin as i16).to_le_bytes());
        meta.extend_from_slice(&((ascent - (m.ymin as f32 + m.height as f32)).round() as i16).to_le_bytes());
    }
    (meta, atlas, line)
}

/// Text contrast: lift partial coverage a little (coverage^0.8) so dark text
/// on light backgrounds looks solid instead of thin and grainy.
fn contrast(bmp: &mut [u8]) {
    for c in bmp.iter_mut() {
        let v = *c as f32 / 255.0;
        *c = (v.powf(0.8) * 255.0 + 0.5).min(255.0) as u8;
    }
}
