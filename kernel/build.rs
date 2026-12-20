//! Build-time asset pipeline.
//!
//! * Points the linker at the higher-half linker script.
//! * Assembles the SMP trampoline with nasm.
//! * Decodes the PNG logo to raw RGBA.
//! * Decodes the JPEG desktop wallpaper to raw RGB (cover-fit to 1920x1200).
//! * Rasterizes the UI font (Regular + Bold) into anti-aliased coverage atlases
//!   at several pixel sizes, so the kernel has no font rasterizer at runtime.

use std::fmt::Write as _;
use std::path::PathBuf;

/// Side length the logo is downscaled to for the boot splash.
const LOGO_SIZE: u32 = 240;
/// Wallpaper is baked at this size; the kernel cover-scales it to the real fb.
const WALL_W: u32 = 1920;
const WALL_H: u32 = 1200;
/// UI font pixel sizes to pre-rasterize. The kernel snaps to the nearest.
const FONT_SIZES: &[u32] = &[12, 13, 14, 16, 18, 22, 28, 40, 64];
/// Clock display face (Urbanist) sizes: widgets and the lock screen.
const CLOCK_SIZES: &[u32] = &[48, 72, 104, 150, 200];
const CLOCK_CHARS: &str = "0123456789: APMQuartzOS"; // + the onboarding wordmark

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=-T{dir}/linker.ld");
    println!("cargo:rustc-link-arg=-no-pie");
    println!("cargo:rustc-link-arg=-znoexecstack");
    println!("cargo:rerun-if-changed=linker.ld");

    embed_initrd(&dir);
    embed_logo(&dir);
    embed_wallpaper(&dir);
    embed_app_icons(&dir);
    embed_fonts(&dir);
    embed_icons(&dir);
    assemble_trampoline(&dir);
}

/// App icons rasterized to RGBA at build time: the QuartzOS PNG set where it
/// has the app, otherwise the Papirus SVG.
/// Order maps to `APP_ICONS` indices used in desktop.rs.
const APP_ICON_FILES: &[&str] = &["terminal", "files", "monitor", "settings", "calculator", "clock", "notes", "calendar", "paint", "camera", "photos", "music", "videos", "downloads", "chrome"];
const APP_ICON_PX: u32 = 128;

fn embed_app_icons(manifest_dir: &str) {
    use resvg::{tiny_skia, usvg};

    let out = out_dir();
    let mut arr = String::from("pub static APP_ICONS: &[(usize, usize, &[u8])] = &[\n");
    for (i, name) in APP_ICON_FILES.iter().enumerate() {
        // The QuartzOS icon set (assets/icons/png, 1024 px tiles) wins over
        // the Papirus SVG of the same name.
        let png = format!("{manifest_dir}/../assets/icons/png/{name}.png");
        println!("cargo:rerun-if-changed={png}");
        if let Ok(img) = image::open(&png) {
            let mut im = img.to_rgba8();
            // premultiply, scale, un-premultiply: no dark fringe at the edges
            for p in im.pixels_mut() {
                let a = p[3] as u32;
                for c in 0..3 {
                    p[c] = (p[c] as u32 * a / 255) as u8;
                }
            }
            let mut sm = image::imageops::resize(&im, APP_ICON_PX, APP_ICON_PX, image::imageops::FilterType::Lanczos3);
            for p in sm.pixels_mut() {
                let a = p[3] as u32;
                if a > 0 && a < 255 {
                    for c in 0..3 {
                        p[c] = ((p[c] as u32 * 255 / a).min(255)) as u8;
                    }
                }
            }
            let fname = format!("appicon_{i}.rgba");
            std::fs::write(out.join(&fname), sm.as_raw()).unwrap();
            writeln!(arr, "    ({APP_ICON_PX}, {APP_ICON_PX}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{fname}\"))), // {name} (png)").unwrap();
            continue;
        }
        let path = format!("{manifest_dir}/../assets/icons/{name}.svg");
        println!("cargo:rerun-if-changed={path}");
        let data = std::fs::read(&path).unwrap_or_else(|_| panic!("read {name}.svg"));

        let opt = usvg::Options::default();
        let tree = usvg::Tree::from_data(&data, &opt).unwrap_or_else(|_| panic!("parse {name}.svg"));
        let size = tree.size();
        let t = APP_ICON_PX as f32;
        let scale = (t / size.width()).min(t / size.height());
        let dw = size.width() * scale;
        let dh = size.height() * scale;
        let tx = (t - dw) / 2.0;
        let ty = (t - dh) / 2.0;

        let mut pm = tiny_skia::Pixmap::new(APP_ICON_PX, APP_ICON_PX).unwrap();
        let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
        resvg::render(&tree, transform, &mut pm.as_mut());

        // tiny_skia pixmaps are premultiplied; un-premultiply to straight RGBA.
        let mut rgba = pm.data().to_vec();
        for px in rgba.chunks_mut(4) {
            let a = px[3] as u32;
            if a > 0 && a < 255 {
                px[0] = ((px[0] as u32 * 255 / a).min(255)) as u8;
                px[1] = ((px[1] as u32 * 255 / a).min(255)) as u8;
                px[2] = ((px[2] as u32 * 255 / a).min(255)) as u8;
            }
        }
        let fname = format!("appicon_{i}.rgba");
        std::fs::write(out.join(&fname), &rgba).unwrap();
        writeln!(
            arr,
            "    ({APP_ICON_PX}, {APP_ICON_PX}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{fname}\"))), // {name}"
        )
        .unwrap();
    }
    arr.push_str("];\n");
    let mut existing = std::fs::read_to_string(out.join("assets_gen.rs")).unwrap_or_default();
    existing.push_str(&arr);
    std::fs::write(out.join("assets_gen.rs"), existing).unwrap();
}

/// Embed the boot image (`build/initrd.tar`, a ustar archive of user programs
/// and files that scripts/build.sh assembles before building the kernel).
/// If it does not exist yet, embed an empty archive and warn: the kernel still
/// boots, and the terminal falls back to its built-in console.
fn embed_initrd(manifest_dir: &str) {
    let src = format!("{manifest_dir}/../build/initrd.tar");
    println!("cargo:rerun-if-changed={src}");
    let dst = out_dir().join("initrd.tar");
    match std::fs::read(&src) {
        Ok(data) => std::fs::write(&dst, data).unwrap(),
        Err(_) => {
            println!("cargo:warning=build/initrd.tar not found; embedding an empty boot image (run scripts/build.sh)");
            std::fs::write(&dst, vec![0u8; 1024]).unwrap();
        }
    }
}

fn out_dir() -> PathBuf {
    PathBuf::from(std::env::var("OUT_DIR").unwrap())
}

/// Assemble the AP startup trampoline (16/32/64-bit) into a flat binary.
fn assemble_trampoline(manifest_dir: &str) {
    let out = out_dir();
    let src = format!("{manifest_dir}/src/trampoline.asm");
    println!("cargo:rerun-if-changed={src}");
    let bin = out.join("trampoline.bin");
    let status = std::process::Command::new("nasm")
        .args(["-f", "bin", &src, "-o", bin.to_str().unwrap()])
        .status()
        .expect("failed to run nasm (is it installed?)");
    assert!(status.success(), "nasm failed to assemble the trampoline");
}

/// Decode the PNG logo at build time and emit a raw RGBA blob plus dimensions.
fn embed_logo(manifest_dir: &str) {
    let out = out_dir();
    let logo_path = format!("{manifest_dir}/../assets/logo.png");
    println!("cargo:rerun-if-changed={logo_path}");

    let img = image::open(&logo_path)
        .expect("failed to open assets/logo.png")
        .to_rgba8();
    let scaled = image::imageops::resize(
        &img,
        LOGO_SIZE,
        LOGO_SIZE,
        image::imageops::FilterType::Lanczos3,
    );
    let (w, h) = (scaled.width(), scaled.height());
    std::fs::write(out.join("logo.bin"), scaled.as_raw()).unwrap();
    let mut gen = format!(
        "pub const LOGO_W: usize = {w};\n\
         pub const LOGO_H: usize = {h};\n\
         pub static LOGO_RGBA: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/logo.bin\"));\n"
    );
    // The QuartzOS mark (a faceted crystal), as tintable coverage masks at
    // the sizes the UI draws it (scripts/make_mark.py makes the PNG).
    let mark_path = format!("{manifest_dir}/../assets/quartz-mark.png");
    println!("cargo:rerun-if-changed={mark_path}");
    let mark = image::open(&mark_path).expect("assets/quartz-mark.png").to_rgba8();
    gen.push_str("pub static MARKS: &[(usize, &[u8])] = &[\n");
    for px in [14u32, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64, 96, 128] {
        let m = image::imageops::resize(&mark, px, px, image::imageops::FilterType::Lanczos3);
        let cov: Vec<u8> = m.pixels().map(|p| p.0[3]).collect();
        let f = format!("mark_{px}.bin");
        std::fs::write(out.join(&f), cov).unwrap();
        gen.push_str(&format!("    ({px}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{f}\"))),\n"));
    }
    gen.push_str("];\n");
    std::fs::write(out.join("assets_gen.rs"), gen).unwrap();
}

/// Decode the JPEG wallpaper, cover-fit to WALL_W x WALL_H, store as raw RGB.
fn embed_wallpaper(manifest_dir: &str) {
    let out = out_dir();
    let path = format!("{manifest_dir}/../assets/quino-al-mBQIfKlvowM-unsplash.jpg");
    println!("cargo:rerun-if-changed={path}");

    let img = image::open(&path).expect("failed to open wallpaper jpg");
    // resize_to_fill = cover (scale to fill then center-crop), no distortion.
    let filled = img.resize_to_fill(WALL_W, WALL_H, image::imageops::FilterType::Lanczos3);
    let rgb = filled.to_rgb8();

    std::fs::write(out.join("wallpaper.bin"), rgb.as_raw()).unwrap();
    let mut s = String::new();
    writeln!(s, "pub const WALL_W: usize = {WALL_W};").unwrap();
    writeln!(s, "pub const WALL_H: usize = {WALL_H};").unwrap();
    writeln!(
        s,
        "pub static WALL_RGB: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/wallpaper.bin\"));"
    )
    .unwrap();
    // append to assets_gen.rs
    let mut existing = std::fs::read_to_string(out.join("assets_gen.rs")).unwrap_or_default();
    existing.push_str(&s);
    std::fs::write(out.join("assets_gen.rs"), existing).unwrap();
}

/// Rasterize the UI font (Geist Regular and SemiBold, static instances cut
/// from the variable font with fontTools) into coverage atlases. Emits
/// font_gen.rs defining `REGULAR` and `BOLD` as slices of `FaceData`.
fn embed_fonts(manifest_dir: &str) {
    use fontdue::{Font, FontSettings};

    let out = out_dir();
    // Geist (OFL), static instances: Regular for text, SemiBold for "bold".
    let load = |file: &str| {
        let path = format!("{manifest_dir}/../assets/fonts/{file}");
        println!("cargo:rerun-if-changed={path}");
        Font::from_bytes(std::fs::read(&path).expect("read UI font").as_slice(), FontSettings::default()).expect("parse UI font")
    };
    let regular = load("Geist-Regular.ttf");
    let semibold = load("Geist-SemiBold.ttf");

    // `FaceData` is already in scope where font_gen.rs is `include!`d (font.rs).
    let mut body = String::from("// Generated by build.rs. Do not edit.\n");

    for (weight_name, bold) in [("REGULAR", false), ("BOLD", true)] {
        let mut faces = String::new();
        for &px in FONT_SIZES {
            let (meta, atlas, ascent, line) = rasterize_face(if bold { &semibold } else { &regular }, px, false, None);
            let meta_name = format!("font_{}_{}.meta", weight_name.to_lowercase(), px);
            let atlas_name = format!("font_{}_{}.atlas", weight_name.to_lowercase(), px);
            std::fs::write(out.join(&meta_name), &meta).unwrap();
            std::fs::write(out.join(&atlas_name), &atlas).unwrap();
            writeln!(
                faces,
                "    FaceData {{ px: {px}, ascent: {ascent}, line_height: {line}, \
                 meta: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{meta_name}\")), \
                 atlas: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{atlas_name}\")) }},"
            )
            .unwrap();
        }
        writeln!(body, "pub static {weight_name}: &[FaceData] = &[\n{faces}];").unwrap();
    }

    for (set, file) in [("CLOCK_LIGHT", "Urbanist-Light.ttf"), ("CLOCK_MEDIUM", "Urbanist-Medium.ttf")] {
        let path = format!("{manifest_dir}/../assets/fonts/{file}");
        println!("cargo:rerun-if-changed={path}");
        let f = Font::from_bytes(std::fs::read(&path).expect("read Urbanist").as_slice(), FontSettings::default()).expect("parse Urbanist");
        let mut faces = String::new();
        for &px in CLOCK_SIZES {
            let (meta, atlas, ascent, line) = rasterize_face(&f, px, false, Some(CLOCK_CHARS));
            let mn = format!("clock_{}_{}.meta", set.to_lowercase(), px);
            let an = format!("clock_{}_{}.atlas", set.to_lowercase(), px);
            std::fs::write(out.join(&mn), &meta).unwrap();
            std::fs::write(out.join(&an), &atlas).unwrap();
            writeln!(
                faces,
                "    FaceData {{ px: {px}, ascent: {ascent}, line_height: {line}, \
                 meta: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{mn}\")), \
                 atlas: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{an}\")) }},"
            )
            .unwrap();
        }
        writeln!(body, "pub static {set}: &[FaceData] = &[\n{faces}];").unwrap();
    }

    std::fs::write(out.join("font_gen.rs"), body).unwrap();
}

/// Rasterize one (font, size) into (meta bytes, atlas bytes, ascent, line_height).
///
/// Covers ASCII 0x20..=0x7E (95 glyphs). Each 14-byte meta record is:
///   off:u32 LE, w:u16, h:u16, adv:i16, xmin:i16, top:i16   (all LE)
fn rasterize_face(font: &fontdue::Font, px: u32, bold: bool, only: Option<&str>) -> (Vec<u8>, Vec<u8>, i32, i32) {
    let fpx = px as f32;
    let lm = font.horizontal_line_metrics(fpx).expect("line metrics");
    let ascent = lm.ascent;
    let line_height = (lm.ascent - lm.descent + lm.line_gap).round() as i32;

    let mut meta = Vec::with_capacity(95 * 14);
    let mut atlas = Vec::new();

    for code in 0x20u8..=0x7E {
        let ch = code as char;
        let (m, mut bitmap) = font.rasterize(ch, fpx);
        // faces limited to a few characters store empty glyphs for the rest
        let (m, mut bitmap) = if only.is_some_and(|o| !o.contains(ch)) {
            (fontdue::Metrics { width: 0, height: 0, ..m }, Vec::new())
        } else {
            (m, bitmap)
        };
        if bold && m.width > 0 && m.height > 0 {
            bitmap = dilate_h(&bitmap, m.width, m.height);
        }
        if only.is_none() {
            contrast(&mut bitmap);
        }
        let off = atlas.len() as u32;
        atlas.extend_from_slice(&bitmap);
        let w = m.width as u16;
        let h = m.height as u16;
        let adv = m.advance_width.round() as i16;
        let xmin = m.xmin as i16;
        let top = (ascent - (m.ymin as f32 + m.height as f32)).round() as i16;

        meta.extend_from_slice(&off.to_le_bytes());
        meta.extend_from_slice(&w.to_le_bytes());
        meta.extend_from_slice(&h.to_le_bytes());
        meta.extend_from_slice(&adv.to_le_bytes());
        meta.extend_from_slice(&xmin.to_le_bytes());
        meta.extend_from_slice(&top.to_le_bytes());
    }

    (meta, atlas, ascent.round() as i32, line_height)
}

/// Text contrast: lift partial coverage a little (coverage^0.8) so dark text
/// on light backgrounds looks solid instead of thin and grainy.
fn contrast(bmp: &mut [u8]) {
    for c in bmp.iter_mut() {
        let v = *c as f32 / 255.0;
        *c = (v.powf(0.8) * 255.0 + 0.5).min(255.0) as u8;
    }
}

/// Faux-bold: thicken stems by max-ing each pixel with its left neighbour.
fn dilate_h(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = src.to_vec();
    for y in 0..h {
        for x in 1..w {
            let left = src[y * w + x - 1];
            let cur = &mut out[y * w + x];
            *cur = (*cur).max(left);
        }
    }
    out
}

/// Pixel sizes each Phosphor icon is baked at (kernel snaps to nearest).
const ICON_SIZES: &[u32] = &[18, 24, 32, 44, 64];

/// Rasterize Phosphor icon glyphs into coverage bitmaps. Emits icon_gen.rs
/// defining `ICONS: &[&[IconGlyph]]` (one inner slice per icon, one entry per
/// baked size). The icon order matches the `Icon` enum in icon.rs.
fn embed_icons(manifest_dir: &str) {
    use fontdue::{Font, FontSettings};

    let out = out_dir();
    let reg_path = format!("{manifest_dir}/../assets/fonts/Phosphor.ttf");
    let fill_path = format!("{manifest_dir}/../assets/fonts/Phosphor-Fill.ttf");
    println!("cargo:rerun-if-changed={reg_path}");
    println!("cargo:rerun-if-changed={fill_path}");

    let reg = Font::from_bytes(std::fs::read(&reg_path).unwrap().as_slice(), FontSettings::default()).expect("Phosphor.ttf");
    let fill = Font::from_bytes(std::fs::read(&fill_path).unwrap().as_slice(), FontSettings::default()).expect("Phosphor-Fill.ttf");

    // (phosphor_name, is_fill, codepoint) — ORDER MUST MATCH `Icon` enum.
    const PHOSPHOR: &[(&str, bool, u32)] = &[
        ("terminal-window", true, 0xeae8),
        ("folder", true, 0xe24a),
        ("chart-bar", true, 0xe150),
        ("gear-six", true, 0xe272),
        ("info", true, 0xe2ce),
        ("note-pencil", true, 0xe34c),
        ("calculator", true, 0xe538),
        ("compass", true, 0xe1c8),
        ("music-notes", true, 0xe340),
        ("image", true, 0xe2ca),
        ("calendar-dots", true, 0xe7b4),
        ("note", true, 0xe348),
        ("clock", true, 0xe19a),
        ("camera", true, 0xe10e),
        ("envelope", true, 0xe214),
        ("map-trifold", true, 0xe31a),
        ("storefront", true, 0xe470),
        ("game-controller", true, 0xe26e),
        ("wifi-high", false, 0xe4ea),
        ("bluetooth", false, 0xe0da),
        ("battery-full", false, 0xe0c0),
        ("bell", false, 0xe0ce),
        ("magnifying-glass", false, 0xe30c),
        ("sliders-horizontal", false, 0xe434),
        ("sun", false, 0xe472),
        ("speaker-high", false, 0xe44a),
        ("moon", false, 0xe330),
        ("gear", false, 0xe270),
        ("airplane-tilt", false, 0xe5d6),
        ("x", false, 0xe4f6),
        ("minus", false, 0xe32a),
        ("arrows-out", false, 0xe0a2),
        ("list", false, 0xe2f0),
        ("power", false, 0xe3da),
        ("dots-three", false, 0xe1fe),
        ("cursor", true, 0xe1dc),
        ("hand-pointing", true, 0xe29a),
        ("lock-simple", true, 0xe308),
        ("arrow-clockwise", false, 0xe036),
        ("sparkle", true, 0xe6a2),
        ("bell-slash", false, 0xe0d4),
        ("speaker-slash", false, 0xe45a),
        ("moon-stars", false, 0xe58e),
        ("image", false, 0xe2ca),
        ("squares-four", false, 0xe464),
        ("monitor", false, 0xe32e),
        ("note-pencil", false, 0xe34c),
        ("folder", false, 0xe24a),
        ("terminal-window", false, 0xeae8),
        ("pulse", false, 0xe000),
        ("desktop", false, 0xe560),
        ("info", false, 0xe2ce),
        ("lock-simple", false, 0xe308),
        ("square", false, 0xe45e),
        ("copy", false, 0xe1ca),
        ("trash", false, 0xe4a6),
        ("folder-plus", false, 0xe258),
        ("calendar-blank", false, 0xe10a),
        ("play", true, 0xe3d0),
        ("pause", true, 0xe39e),
        ("skip-forward", true, 0xe5a6),
        ("skip-back", true, 0xe5a4),
        ("user-circle", true, 0xe4c4),
        ("cpu", false, 0xe610),
        ("hard-drives", false, 0xe2a0),
        ("memory", false, 0xe9c4),
        ("battery-high", false, 0xe0c2),
        ("microphone", false, 0xe326),
        ("caret-left", false, 0xe138),
        ("caret-right", false, 0xe13a),
        ("lightning", false, 0xe2de),
        ("keyboard", false, 0xe2d8),
        ("arrow-up", false, 0xe08e),
        ("plus", false, 0xe3d4),
        ("warning", false, 0xe4e0),
        ("globe", false, 0xe288),
        ("paint-brush", true, 0xe6f0),
        ("eye", false, 0xe220),
        ("wifi-slash", false, 0xe4f2),
        ("bluetooth-slash", false, 0xe0de),
        ("corners-in", false, 0xe1ce),
        ("corners-out", false, 0xe1d0),
        ("music-note", true, 0xe33c),
        ("cloud-sun", false, 0xe540),
        ("shopping-bag", true, 0xe416),
    ];

    let mut body = String::from("// Generated by build.rs. Do not edit.\n");
    let mut arr = String::from("pub static ICONS: &[&[IconGlyph]] = &[\n");

    for (idx, (_name, is_fill, cp)) in PHOSPHOR.iter().enumerate() {
        let font = if *is_fill { &fill } else { &reg };
        let ch = char::from_u32(*cp).unwrap();
        let mut glyphs = String::new();
        for &px in ICON_SIZES {
            let (m, bmp) = font.rasterize(ch, px as f32);
            let fname = format!("icon_{idx}_{px}.cov");
            std::fs::write(out.join(&fname), &bmp).unwrap();
            writeln!(
                glyphs,
                "    IconGlyph {{ px: {px}, w: {}, h: {}, cov: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{fname}\")) }},",
                m.width, m.height
            )
            .unwrap();
        }
        writeln!(body, "static ICON_{idx}: &[IconGlyph] = &[\n{glyphs}];").unwrap();
        writeln!(arr, "    ICON_{idx},").unwrap();
    }
    arr.push_str("];\n");
    body.push_str(&arr);
    std::fs::write(out.join("icon_gen.rs"), body).unwrap();
}
