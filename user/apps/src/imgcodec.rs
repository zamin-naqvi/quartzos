//! Image decoding/encoding shared by Camera and Photos.
//!
//! Pixels are `0x00RRGGBB` `u32`s, row-major, like the window canvas.

use alloc::vec;
use alloc::vec::Vec;

pub struct Image {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

// ------------------------------------------------------------------ JPEG

/// The standard Huffman tables from the JPEG spec (Annex K.3). Webcams
/// streaming MJPEG usually leave them out of every frame ("AVI1" style), so
/// they are inserted when a frame has none.
fn std_dht() -> Vec<u8> {
    fn run(v: &mut Vec<u8>, a: u8, b: u8) {
        for x in a..=b {
            v.push(x);
        }
    }
    let dc_l_bits = [0u8, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
    let dc_c_bits = [0u8, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
    let dc_vals: Vec<u8> = (0..12).collect();
    let ac_l_bits = [0u8, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
    let mut ac_l = vec![
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1,
        0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26,
        0x27, 0x28, 0x29, 0x2a,
    ];
    run(&mut ac_l, 0x34, 0x3a);
    for hi in [0x40u8, 0x50, 0x60, 0x70, 0x80] {
        run(&mut ac_l, hi + 3, hi + 0xa);
    }
    for hi in [0x90u8, 0xa0, 0xb0, 0xc0, 0xd0] {
        run(&mut ac_l, hi + 2, hi + 0xa);
    }
    run(&mut ac_l, 0xe1, 0xea);
    run(&mut ac_l, 0xf1, 0xfa);
    let ac_c_bits = [0u8, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
    let mut ac_c = vec![
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42,
        0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19,
        0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a,
    ];
    run(&mut ac_c, 0x35, 0x3a);
    for hi in [0x40u8, 0x50, 0x60, 0x70] {
        run(&mut ac_c, hi + 3, hi + 0xa);
    }
    for hi in [0x80u8, 0x90, 0xa0, 0xb0, 0xc0, 0xd0, 0xe0, 0xf0] {
        run(&mut ac_c, hi + 2, hi + 0xa);
    }
    debug_assert!(ac_l.len() == 162 && ac_c.len() == 162);
    let mut seg = Vec::new();
    for (class_id, bits, vals) in [(0x00u8, &dc_l_bits, &dc_vals), (0x10, &ac_l_bits, &ac_l), (0x01, &dc_c_bits, &dc_vals), (0x11, &ac_c_bits, &ac_c)] {
        seg.push(class_id);
        seg.extend_from_slice(bits);
        seg.extend_from_slice(vals);
    }
    let mut out = vec![0xff, 0xc4];
    out.extend_from_slice(&((seg.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&seg);
    out
}

/// Insert the standard Huffman tables if the stream has none.
pub fn fix_mjpeg(d: &[u8]) -> Option<Vec<u8>> {
    if d.len() < 4 || d[0] != 0xff || d[1] != 0xd8 {
        return None;
    }
    let mut i = 2;
    while i + 4 <= d.len() {
        if d[i] != 0xff {
            return None;
        }
        let m = d[i + 1];
        if m == 0xc4 {
            return None; // has tables
        }
        if m == 0xda {
            let mut out = Vec::with_capacity(d.len() + 432);
            out.extend_from_slice(&d[..i]);
            out.extend_from_slice(&std_dht());
            out.extend_from_slice(&d[i..]);
            return Some(out);
        }
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        i += 2 + len;
    }
    None
}

pub fn decode_jpeg(data: &[u8]) -> Result<Image, &'static str> {
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let fixed = fix_mjpeg(data);
    let bytes: &[u8] = fixed.as_deref().unwrap_or(data);
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB).set_max_width(8192).set_max_height(8192);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(bytes, opts);
    let rgb = dec.decode().map_err(|_| "not a readable JPEG")?;
    let (w, h) = dec.dimensions().ok_or("no image size")?;
    let mut px = Vec::with_capacity(w * h);
    for c in rgb.chunks_exact(3).take(w * h) {
        px.push((c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32);
    }
    Ok(Image { w: w as i32, h: h as i32, px })
}

// ------------------------------------------------------------------ YUY2

fn clamp8(v: i32) -> u32 {
    v.clamp(0, 255) as u32
}

/// Packed 4:2:2 (Y0 U Y1 V) to RGB, BT.601 limited range, integer math.
pub fn decode_yuy2(d: &[u8], w: i32, h: i32) -> Image {
    let mut px = vec![0u32; (w * h) as usize];
    for (i, q) in d.chunks_exact(4).take((w * h / 2) as usize).enumerate() {
        let (u, v) = (q[1] as i32 - 128, q[3] as i32 - 128);
        for (k, y) in [q[0], q[2]].iter().enumerate() {
            let c = (*y as i32 - 16) * 298;
            let r = clamp8((c + 409 * v + 128) >> 8);
            let g = clamp8((c - 100 * u - 208 * v + 128) >> 8);
            let b = clamp8((c + 516 * u + 128) >> 8);
            px[i * 2 + k] = r << 16 | g << 8 | b;
        }
    }
    Image { w, h, px }
}

// ------------------------------------------------------------------- BMP

pub fn encode_bmp(img: &Image) -> Vec<u8> {
    let (w, h) = (img.w, img.h);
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
    u32le(&mut b, h as u32);
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    for v in [0u32, (row * h as usize) as u32, 2835, 2835, 0, 0] {
        u32le(&mut b, v);
    }
    for y in (0..h).rev() {
        let start = b.len();
        for x in 0..w {
            let p = img.px[(y * w + x) as usize];
            b.extend_from_slice(&[(p & 0xff) as u8, (p >> 8) as u8, (p >> 16) as u8]);
        }
        b.resize(start + row, 0);
    }
    b
}

pub fn decode_bmp(d: &[u8]) -> Result<Image, &'static str> {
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
    if w <= 0 || h <= 0 || w > 8192 || h > 8192 {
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
    Ok(Image { w, h, px })
}

/// Decode by content (JPEG or BMP).
pub fn decode(d: &[u8]) -> Result<Image, &'static str> {
    if d.len() > 2 && d[0] == 0xff && d[1] == 0xd8 {
        decode_jpeg(d)
    } else {
        decode_bmp(d)
    }
}

pub fn is_image_name(n: &str) -> bool {
    let l = n.to_lowercase();
    l.ends_with(".jpg") || l.ends_with(".jpeg") || l.ends_with(".bmp")
}

// --------------------------------------------------------------- scaling

/// Draw `img` scaled (bilinear, 8.8 fixed point) into the `dw`x`dh` area at
/// (dx, dy) of a `stride`-wide pixel buffer, clipped to `clip` (x, y, w, h).
/// `src` selects the visible part of the image (x, y, w, h) for zooming;
/// `mirror` flips horizontally.
#[allow(clippy::too_many_arguments)]
pub fn blit_scaled(dst: &mut [u32], stride: i32, clip: (i32, i32, i32, i32), img: &Image, src: (i32, i32, i32, i32), dx: i32, dy: i32, dw: i32, dh: i32, mirror: bool) {
    if dw <= 0 || dh <= 0 || img.w <= 0 || img.h <= 0 {
        return;
    }
    let (sx0, sy0, sw, sh) = src;
    let rows = dst.len() as i32 / stride.max(1);
    for j in 0..dh {
        let y = dy + j;
        if y < clip.1 || y >= clip.1 + clip.3 || y < 0 || y >= rows {
            continue;
        }
        // source y in 8.8
        let fy = (sy0 << 8) + ((j * 2 + 1) * sh << 8) / (2 * dh) - 128;
        let fy = fy.clamp(0, (img.h - 1) << 8);
        let (y0, wy) = (fy >> 8, (fy & 255) as u32);
        let y1 = (y0 + 1).min(img.h - 1);
        let r0 = (y0 * img.w) as usize;
        let r1 = (y1 * img.w) as usize;
        let drow = (y * stride) as usize;
        for i in 0..dw {
            let x = dx + i;
            if x < clip.0 || x >= clip.0 + clip.2 || x < 0 || x >= stride {
                continue;
            }
            let ii = if mirror { dw - 1 - i } else { i };
            let fx = (sx0 << 8) + ((ii * 2 + 1) * sw << 8) / (2 * dw) - 128;
            let fx = fx.clamp(0, (img.w - 1) << 8);
            let (x0, wx) = (fx >> 8, (fx & 255) as u32);
            let x1 = (x0 + 1).min(img.w - 1);
            let p = |r: usize, c: i32| img.px[r + c as usize];
            let mix2 = |a: u32, b: u32, t: u32| {
                let ch = |s: u32| (((a >> s) & 255) * (256 - t) + ((b >> s) & 255) * t) >> 8;
                ch(16) << 16 | ch(8) << 8 | ch(0)
            };
            let top = mix2(p(r0, x0), p(r0, x1), wx);
            let bot = mix2(p(r1, x0), p(r1, x1), wx);
            dst[drow + x as usize] = mix2(top, bot, wy);
        }
    }
}

/// Box-filtered thumbnail no larger than `max` x `max`.
pub fn thumbnail(img: &Image, max: i32) -> Image {
    let s = ((img.w.max(img.h) + max - 1) / max).max(1);
    let (w, h) = ((img.w / s).max(1), (img.h / s).max(1));
    let mut px = vec![0u32; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for yy in y * s..((y + 1) * s).min(img.h) {
                for xx in x * s..((x + 1) * s).min(img.w) {
                    let p = img.px[(yy * img.w + xx) as usize];
                    r += (p >> 16) & 255;
                    g += (p >> 8) & 255;
                    b += p & 255;
                    n += 1;
                }
            }
            let n = n.max(1);
            px[(y * w + x) as usize] = (r / n) << 16 | (g / n) << 8 | b / n;
        }
    }
    Image { w, h, px }
}

// --------------------------------------------------------------- filters

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Original,
    Vivid,
    Warm,
    Cool,
    Mono,
    Noir,
}

pub const FILTERS: [(Filter, &str); 6] =
    [(Filter::Original, "Original"), (Filter::Vivid, "Vivid"), (Filter::Warm, "Warm"), (Filter::Cool, "Cool"), (Filter::Mono, "Mono"), (Filter::Noir, "Noir")];

pub fn apply(f: Filter, p: u32) -> u32 {
    let (r, g, b) = (((p >> 16) & 255) as i32, ((p >> 8) & 255) as i32, (p & 255) as i32);
    let y = (r * 77 + g * 150 + b * 29) >> 8;
    let (r, g, b) = match f {
        Filter::Original => return p,
        Filter::Vivid => {
            let s = |c: i32| y + (c - y) * 3 / 2;
            (s(r), s(g), s(b))
        }
        Filter::Warm => (r + 18, g + 6, b - 14),
        Filter::Cool => (r - 12, g + 2, b + 18),
        Filter::Mono => (y, y, y),
        Filter::Noir => {
            // high-contrast black and white
            let c = ((y - 128) * 3 / 2 + 128).clamp(0, 255);
            (c, c, c)
        }
    };
    clamp8(r) << 16 | clamp8(g) << 8 | clamp8(b)
}

pub fn apply_all(f: Filter, img: &mut Image) {
    if f != Filter::Original {
        for p in img.px.iter_mut() {
            *p = apply(f, *p);
        }
    }
}
