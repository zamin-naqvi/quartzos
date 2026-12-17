//! USB Video Class (UVC) cameras: descriptors, stream negotiation data,
//! frame reassembly, and the latest-frame store programs read from.
//!
//! The xHCI driver owns the device and moves the bytes; this module knows
//! what they mean:
//! * `parse` reads the video interfaces of a configuration descriptor: the
//!   control and streaming interface numbers, every MJPEG / uncompressed
//!   YUY2 format with its frame sizes, and each streaming alternate setting's
//!   endpoint (bulk or isochronous).
//! * `Assembler` turns UVC payloads (a 2..12-byte header, then data) into
//!   whole frames using the header's frame-ID toggle and end-of-frame bit.
//! * The newest complete frame is kept in `LATEST`; `CAMERA_FRAME` copies it
//!   out. Programs decode it (MJPEG is JPEG; YUY2 is raw 4:2:2).
//!
//! Start/stop requests from programs are handed to the `usb` thread through
//! atomics, so all device access stays on that thread.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::sync::IrqMutex;

pub const FMT_MJPEG: u32 = 1;
pub const FMT_YUY2: u32 = 2;
/// Largest frame accepted (uncompressed 1280x720 YUY2 is 1.8 MB).
pub const MAX_FRAME: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct FrameDesc {
    pub index: u8,
    pub w: u16,
    pub h: u16,
    /// 100 ns units
    pub interval: u32,
}

#[derive(Clone, Debug)]
pub struct Format {
    pub index: u8,
    pub kind: u32,
    pub frames: Vec<FrameDesc>,
}

#[derive(Clone, Copy, Debug)]
pub struct Alt {
    pub alt: u8,
    pub ep: u8, // endpoint address (with the IN bit)
    pub maxp: u16,
    /// extra transactions per microframe (high-bandwidth isochronous)
    pub mult: u8,
    pub isoch: bool,
    pub interval: u8,
}

#[derive(Clone, Debug)]
pub struct Camera {
    pub vc_iface: u8,
    pub vs_iface: u8,
    pub formats: Vec<Format>,
    pub alts: Vec<Alt>,
}

/// Find a camera in a configuration descriptor.
pub fn parse(cfg: &[u8]) -> Option<Camera> {
    let mut cam = Camera { vc_iface: 0, vs_iface: 0, formats: Vec::new(), alts: Vec::new() };
    let mut have_vc = false;
    let mut have_vs = false;
    // the interface/alternate setting the following descriptors belong to
    let mut cur: Option<(u8, u8, u8)> = None; // (iface, alt, subclass)
    let mut i = 0;
    while i + 2 <= cfg.len() {
        let len = cfg[i] as usize;
        if len < 2 || i + len > cfg.len() {
            break;
        }
        let d = &cfg[i..i + len];
        match d[1] {
            4 if len >= 9 => {
                cur = None;
                if d[5] == 0x0e {
                    cur = Some((d[2], d[3], d[6]));
                    match d[6] {
                        1 if !have_vc => {
                            cam.vc_iface = d[2];
                            have_vc = true;
                        }
                        2 if !have_vs => {
                            cam.vs_iface = d[2];
                            have_vs = true;
                        }
                        _ => {}
                    }
                }
            }
            0x24 if len >= 3 => {
                if let Some((iface, _, 2)) = cur {
                    if iface == cam.vs_iface {
                        match d[2] {
                            // MJPEG / uncompressed format
                            0x06 if len >= 11 => cam.formats.push(Format { index: d[3], kind: FMT_MJPEG, frames: Vec::new() }),
                            0x04 if len >= 27 => {
                                // GUID "YUY2" = 32595559-0000-0010-8000-00AA00389B71
                                let yuy2 = &d[5..9] == b"YUY2";
                                cam.formats.push(Format { index: d[3], kind: if yuy2 { FMT_YUY2 } else { 0 }, frames: Vec::new() });
                            }
                            // frame descriptors follow their format
                            0x07 | 0x05 if len >= 26 => {
                                let le16 = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]);
                                let le32 = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
                                if let Some(f) = cam.formats.last_mut() {
                                    f.frames.push(FrameDesc { index: d[3], w: le16(5), h: le16(7), interval: le32(21) });
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            5 if len >= 7 => {
                if let Some((iface, alt, 2)) = cur {
                    if iface == cam.vs_iface && d[2] & 0x80 != 0 {
                        let raw = u16::from_le_bytes([d[4], d[5]]);
                        let ty = d[3] & 3;
                        if ty == 1 || ty == 2 {
                            cam.alts.push(Alt {
                                alt,
                                ep: d[2],
                                maxp: raw & 0x7ff,
                                mult: ((raw >> 11) & 3) as u8,
                                isoch: ty == 1,
                                interval: d[6],
                            });
                        }
                    }
                }
            }
            _ => {}
        }
        i += len;
    }
    cam.formats.retain(|f| f.kind != 0 && !f.frames.is_empty());
    (have_vc && have_vs && !cam.formats.is_empty() && !cam.alts.is_empty()).then_some(cam)
}

impl Camera {
    /// Pick a format and frame size: MJPEG first (it fits USB bandwidth),
    /// the size closest to the request without going over 1280x720.
    pub fn choose(&self, want_w: u32, want_h: u32) -> Option<(&Format, &FrameDesc)> {
        let score = |fr: &FrameDesc| {
            let (w, h) = (fr.w as i64, fr.h as i64);
            if w > 1280 || h > 720 {
                return i64::MAX;
            }
            (w * h - want_w as i64 * want_h as i64).abs()
        };
        for kind in [FMT_MJPEG, FMT_YUY2] {
            let best = self
                .formats
                .iter()
                .filter(|f| f.kind == kind)
                .flat_map(|f| f.frames.iter().map(move |fr| (f, fr)))
                .min_by_key(|(_, fr)| score(fr));
            if let Some(b) = best {
                if score(b.1) != i64::MAX {
                    return Some(b);
                }
            }
        }
        None
    }

    pub fn summary(&self) -> String {
        let mut s = String::new();
        for f in &self.formats {
            let name = if f.kind == FMT_MJPEG { "MJPEG" } else { "YUY2" };
            let sizes: Vec<String> = f.frames.iter().map(|fr| alloc::format!("{}x{}", fr.w, fr.h)).collect();
            s.push_str(&alloc::format!("{name} {}; ", sizes.join(" ")));
        }
        let kinds: Vec<String> = self.alts.iter().map(|a| alloc::format!("alt{} {} {}x{}", a.alt, if a.isoch { "iso" } else { "bulk" }, a.maxp, a.mult as u32 + 1)).collect();
        s.push_str(&kinds.join(", "));
        s
    }
}

/// The 26-byte UVC 1.0 probe/commit block.
pub fn probe_block(format: u8, frame: u8, interval: u32) -> [u8; 26] {
    let mut b = [0u8; 26];
    b[0] = 1; // bmHint: keep dwFrameInterval
    b[2] = format;
    b[3] = frame;
    b[4..8].copy_from_slice(&interval.to_le_bytes());
    b
}

// ------------------------------------------------------------ assembly

pub struct Assembler {
    buf: Vec<u8>,
    fid: Option<bool>,
    broken: bool,
    pub kind: u32,
    pub w: u32,
    pub h: u32,
}

impl Assembler {
    pub fn new(kind: u32, w: u32, h: u32) -> Self {
        Assembler { buf: Vec::with_capacity(256 * 1024), fid: None, broken: false, kind, w, h }
    }

    fn finish(&mut self) {
        let ok = !self.broken
            && match self.kind {
                FMT_MJPEG => self.buf.len() > 4 && self.buf[0] == 0xff && self.buf[1] == 0xd8,
                _ => self.buf.len() == (self.w * self.h * 2) as usize,
            };
        if ok {
            publish(&self.buf, self.kind, self.w, self.h);
        } else if !self.buf.is_empty() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        self.buf.clear();
        self.broken = false;
    }

    /// One payload as received from the streaming endpoint.
    pub fn payload(&mut self, p: &[u8]) {
        if p.len() < 2 {
            return;
        }
        let hl = p[0] as usize;
        if hl < 2 || hl > p.len() {
            return; // not a UVC header: ignore the transfer
        }
        let info = p[1];
        let fid = info & 1 != 0;
        if self.fid.is_some_and(|f| f != fid) {
            self.finish(); // the frame ID toggled: a new frame starts
        }
        self.fid = Some(fid);
        if info & 0x40 != 0 {
            self.broken = true; // the device reported an error in this frame
        }
        if self.buf.len() + p.len() - hl <= MAX_FRAME {
            self.buf.extend_from_slice(&p[hl..]);
        } else {
            self.broken = true;
        }
        if info & 2 != 0 {
            self.finish(); // end of frame
            self.fid = None;
        }
    }
}

// ---------------------------------------------------------- frame store

struct Latest {
    data: Vec<u8>,
    seq: u64,
    kind: u32,
    w: u32,
    h: u32,
}

static LATEST: IrqMutex<Latest> = IrqMutex::new(Latest { data: Vec::new(), seq: 0, kind: 0, w: 0, h: 0 });
static DROPPED: AtomicU64 = AtomicU64::new(0);
/// A camera is attached.
pub static PRESENT: AtomicBool = AtomicBool::new(false);
/// Program asked for streaming (1) or not (0).
pub static WANT: AtomicBool = AtomicBool::new(false);
pub static WANT_SIZE: AtomicU32 = AtomicU32::new(640 << 16 | 480);
/// The stream is running.
pub static STREAMING: AtomicBool = AtomicBool::new(false);
/// Last time a program asked for a frame (stop when nobody looks).
pub static LAST_POLL_MS: AtomicU64 = AtomicU64::new(0);
pub static NAME: IrqMutex<String> = IrqMutex::new(String::new());
static ERROR: IrqMutex<String> = IrqMutex::new(String::new());

fn publish(data: &[u8], kind: u32, w: u32, h: u32) {
    let mut l = LATEST.lock();
    l.data.clear();
    l.data.extend_from_slice(data);
    l.seq += 1;
    l.kind = kind;
    l.w = w;
    l.h = h;
}

pub fn set_error(e: &str) {
    *ERROR.lock() = String::from(e);
}

pub fn error() -> String {
    ERROR.lock().clone()
}

/// (seq, kind, w, h, len) of the newest frame.
pub fn latest_info() -> (u64, u32, u32, u32, usize) {
    let l = LATEST.lock();
    (l.seq, l.kind, l.w, l.h, l.data.len())
}

/// Copy the newest frame if it is newer than `after`.
pub fn copy_latest(after: u64, cap: usize) -> Option<(Vec<u8>, u64, u32, u32, u32)> {
    let l = LATEST.lock();
    if l.seq == after || l.data.is_empty() {
        return None;
    }
    let n = l.data.len().min(cap);
    Some((l.data[..n].to_vec(), l.seq, l.kind, l.w, l.h))
}

pub fn dropped() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

pub fn request(on: bool, w: u32, h: u32) {
    if on {
        WANT_SIZE.store(w.min(1280) << 16 | h.min(720), Ordering::Relaxed);
        LAST_POLL_MS.store(crate::apic::now_ms(), Ordering::Relaxed);
        set_error("");
    }
    WANT.store(on, Ordering::Release);
}
