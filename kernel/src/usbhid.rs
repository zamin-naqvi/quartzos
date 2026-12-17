//! USB HID: keyboards (boot protocol) and pointing devices (report
//! protocol, from a parsed report descriptor).
//!
//! Keyboards are put in the boot protocol, whose 8-byte report every USB
//! keyboard supports: modifier bits, a reserved byte and up to six pressed
//! key usages. New presses become console-protocol bytes (the same stream the
//! PS/2 driver produces), with key repeat after 500 ms.
//!
//! Mice and tablets keep the report protocol. Their report descriptor is
//! parsed for the button bits and the X, Y and wheel fields, relative or
//! absolute, so ordinary mice, mice with report IDs and absolute tablets
//! (QEMU's and VirtualBox's) all work.

use alloc::vec::Vec;

use crate::{kbd, mouse};

// ------------------------------------------------------------ keyboard

const MOD_CTRL: u8 = 0x01 | 0x10;
const MOD_SHIFT: u8 = 0x02 | 0x20;
/// Key repeat speed (Settings > Keyboard): 0 slow, 1 normal, 2 fast.
pub static REPEAT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);

fn repeat_delay() -> u64 {
    [700, 500, 260][REPEAT.load(core::sync::atomic::Ordering::Relaxed).min(2) as usize]
}

fn repeat_rate() -> u64 {
    [90, 40, 24][REPEAT.load(core::sync::atomic::Ordering::Relaxed).min(2) as usize]
}

#[derive(Default)]
pub struct Keyboard {
    prev: [u8; 6],
    mods: u8,
    caps: bool,
    /// Key being held for repeat: (usage, next repeat time).
    repeat: Option<(u8, u64)>,
    /// The GUI key was combined with another key since it went down.
    gui_used: bool,
}

/// Console-protocol bytes for one key usage (empty if it produces none).
fn key_bytes(usage: u8, shift: bool, caps: bool, ctrl: bool, out: &mut Vec<u8>) {
    const NUM: &[u8; 10] = b"1234567890";
    const NUM_SH: &[u8; 10] = b"!@#$%^&*()";
    let c = match usage {
        0x04..=0x1d => {
            let lower = b'a' + (usage - 0x04);
            if ctrl {
                out.push(lower - b'a' + 1);
                return;
            }
            if shift ^ caps { lower.to_ascii_uppercase() } else { lower }
        }
        0x1e..=0x27 => {
            let i = (usage - 0x1e) as usize;
            if shift { NUM_SH[i] } else { NUM[i] }
        }
        0x28 | 0x58 => b'\n',
        0x29 => 0x1b,
        0x2a => 0x08,
        0x2b => b'\t',
        0x2c => b' ',
        0x2d => if shift { b'_' } else { b'-' },
        0x2e => if shift { b'+' } else { b'=' },
        0x2f => if shift { b'{' } else { b'[' },
        0x30 => if shift { b'}' } else { b']' },
        0x31 | 0x32 => if shift { b'|' } else { b'\\' },
        0x33 => if shift { b':' } else { b';' },
        0x34 => if shift { b'"' } else { b'\'' },
        0x35 => if shift { b'~' } else { b'`' },
        0x36 => if shift { b'<' } else { b',' },
        0x37 => if shift { b'>' } else { b'.' },
        0x38 => if shift { b'?' } else { b'/' },
        0x4f..=0x52 => {
            let d = match usage {
                0x4f => b'C',
                0x50 => b'D',
                0x51 => b'B',
                _ => b'A',
            };
            out.extend_from_slice(&[0x1b, b'[', d]);
            return;
        }
        0x54 => b'/',
        0x55 => b'*',
        0x56 => b'-',
        0x57 => b'+',
        0x59..=0x61 => b'1' + (usage - 0x59),
        0x62 => b'0',
        0x63 => b'.',
        _ => return,
    };
    out.push(c);
}

impl Keyboard {
    /// Handle one boot-protocol report.
    pub fn report(&mut self, r: &[u8], now: u64) {
        if r.len() < 8 {
            return;
        }
        // 0x01 in every slot = "too many keys pressed": keep the old state.
        if r[2..8].iter().all(|&k| k == 0x01) {
            return;
        }
        // GUI (Windows) keys: tap alone = launcher; with a letter = shortcut
        let gui = r[0] & 0x88 != 0;
        let had_gui = self.mods & 0x88 != 0;
        let keys_now = r[2..8].iter().any(|&k| k >= 4);
        if gui && keys_now {
            self.gui_used = true;
        }
        if had_gui && !gui && !self.gui_used {
            kbd::super_tap();
        }
        if !had_gui && gui {
            self.gui_used = false;
        }
        self.mods = r[0];
        if gui {
            for &k in &r[2..8] {
                if (4..=29).contains(&k) && !self.prev.contains(&k) {
                    kbd::super_shortcut(b'a' + (k - 4));
                }
            }
            self.prev.copy_from_slice(&r[2..8]);
            return;
        }
        let shift = self.mods & MOD_SHIFT != 0;
        let ctrl = self.mods & MOD_CTRL != 0;
        let mut out = Vec::new();
        let mut newest = None;
        for &k in &r[2..8] {
            if k < 4 || self.prev.contains(&k) {
                continue;
            }
            if k == 0x39 {
                self.caps = !self.caps;
                continue;
            }
            key_bytes(k, shift, self.caps, ctrl, &mut out);
            newest = Some(k);
        }
        if let Some(k) = newest {
            self.repeat = Some((k, now + repeat_delay()));
        } else if let Some((k, _)) = self.repeat {
            if !r[2..8].contains(&k) {
                self.repeat = None;
            }
        }
        self.prev.copy_from_slice(&r[2..8]);
        if !out.is_empty() {
            kbd::push_bytes(&out);
        }
    }

    /// Typematic repeat; call regularly.
    pub fn tick(&mut self, now: u64) {
        let Some((k, at)) = self.repeat else { return };
        if now < at {
            return;
        }
        let mut out = Vec::new();
        key_bytes(k, self.mods & MOD_SHIFT != 0, self.caps, self.mods & MOD_CTRL != 0, &mut out);
        kbd::push_bytes(&out);
        self.repeat = Some((k, now + repeat_rate()));
    }
}

// ------------------------------------------------------------- pointer

#[derive(Clone, Copy, Debug)]
struct Field {
    bit: u32,
    size: u32,
    signed: bool,
    max: i32,
    abs: bool,
}

/// Where the pointer data sits in a report.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pointer {
    report_id: Option<u8>,
    buttons: Option<Field>,
    x: Option<Field>,
    y: Option<Field>,
    wheel: Option<Field>,
}

fn bits(data: &[u8], f: &Field) -> i32 {
    let mut v: u32 = 0;
    for i in 0..f.size.min(32) {
        let b = f.bit + i;
        let byte = data.get((b / 8) as usize).copied().unwrap_or(0);
        v |= (((byte >> (b % 8)) & 1) as u32) << i;
    }
    if f.signed && f.size < 32 && v & (1 << (f.size - 1)) != 0 {
        v |= !0u32 << f.size;
    }
    v as i32
}

impl Pointer {
    /// Parse a HID report descriptor. None if it has no X/Y pointer input.
    pub fn parse(desc: &[u8]) -> Option<Pointer> {
        Self::collect(desc)?.into_iter().find(|p| p.x.is_some() && p.y.is_some())
    }

    /// Every pointer with relative X/Y in a descriptor (mouse collections;
    /// a touchpad's absolute finger reports are left out).
    pub fn parse_relative(desc: &[u8]) -> Vec<Pointer> {
        Self::collect(desc)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.x.is_some_and(|f| !f.abs) && p.y.is_some_and(|f| !f.abs))
            .collect()
    }

    fn collect(desc: &[u8]) -> Option<Vec<Pointer>> {
        #[derive(Clone, Copy, Default)]
        struct Globals {
            page: u32,
            lmin: i32,
            lmax: i32,
            size: u32,
            count: u32,
            id: u8,
        }
        let mut g = Globals::default();
        let mut stack: Vec<Globals> = Vec::new();
        let mut usages: Vec<u32> = Vec::new();
        let (mut umin, mut umax) = (None::<u32>, None::<u32>);
        // bit offset per report id
        let mut offsets: Vec<(u8, u32)> = Vec::new();
        let mut found: Vec<Pointer> = Vec::new();
        let mut i = 0;
        while i < desc.len() {
            let b = desc[i];
            if b == 0xfe {
                // long item: skip
                let n = *desc.get(i + 1)? as usize;
                i += 3 + n;
                continue;
            }
            let n = [0, 1, 2, 4][(b & 3) as usize];
            let data = desc.get(i + 1..i + 1 + n)?;
            let mut u: u32 = 0;
            for (k, &d) in data.iter().enumerate() {
                u |= (d as u32) << (8 * k);
            }
            let s: i32 = match n {
                1 => data[0] as i8 as i32,
                2 => u as u16 as i16 as i32,
                4 => u as i32,
                _ => 0,
            };
            let (ty, tag) = ((b >> 2) & 3, b >> 4);
            match ty {
                1 => match tag {
                    0 => g.page = u,
                    1 => g.lmin = s,
                    2 => g.lmax = if g.lmin >= 0 && n < 4 { u as i32 } else { s },
                    7 => g.size = u,
                    8 => g.id = u as u8,
                    9 => g.count = u,
                    10 => stack.push(g),
                    11 => g = stack.pop().unwrap_or(g),
                    _ => {}
                },
                2 => {
                    let full = |u: u32| if n == 4 { u } else { g.page << 16 | u };
                    match tag {
                        0 => usages.push(full(u)),
                        1 => umin = Some(full(u)),
                        2 => umax = Some(full(u)),
                        _ => {}
                    }
                }
                0 => {
                    if tag == 8 {
                        // Input item
                        let pos = match offsets.iter().position(|o| o.0 == g.id) {
                            Some(p) => p,
                            None => {
                                offsets.push((g.id, 0));
                                offsets.len() - 1
                            }
                        };
                        let start = offsets[pos].1;
                        let constant = u & 1 != 0;
                        let abs = u & 4 == 0;
                        if !constant {
                            let p = match found.iter().position(|p| p.report_id == (g.id != 0).then_some(g.id)) {
                                Some(p) => p,
                                None => {
                                    found.push(Pointer { report_id: (g.id != 0).then_some(g.id), ..Default::default() });
                                    found.len() - 1
                                }
                            };
                            for k in 0..g.count {
                                let usage = if !usages.is_empty() {
                                    usages[(k as usize).min(usages.len() - 1)]
                                } else if let (Some(a), Some(z)) = (umin, umax) {
                                    (a + k).min(z)
                                } else {
                                    0
                                };
                                let f = Field { bit: start + k * g.size, size: g.size, signed: g.lmin < 0, max: g.lmax, abs };
                                let ptr = &mut found[p];
                                match usage {
                                    0x0009_0001 if ptr.buttons.is_none() => {
                                        ptr.buttons = Some(Field { size: g.count.min(8), ..f });
                                    }
                                    0x0001_0030 if ptr.x.is_none() => ptr.x = Some(f),
                                    0x0001_0031 if ptr.y.is_none() => ptr.y = Some(f),
                                    0x0001_0038 if ptr.wheel.is_none() => ptr.wheel = Some(f),
                                    _ => {}
                                }
                            }
                        }
                        offsets[pos].1 = start + g.size * g.count;
                    }
                    usages.clear();
                    umin = None;
                    umax = None;
                }
                _ => {}
            }
            i += 1 + n;
        }
        Some(found)
    }

    /// The fixed 3-byte boot mouse report (for boot mice whose descriptor
    /// can't be parsed).
    pub fn boot_mouse() -> Pointer {
        let rel = |bit| Some(Field { bit, size: 8, signed: true, max: 127, abs: false });
        Pointer {
            report_id: None,
            buttons: Some(Field { bit: 0, size: 3, signed: false, max: 1, abs: false }),
            x: rel(8),
            y: rel(16),
            wheel: None,
        }
    }

    pub fn is_absolute(&self) -> bool {
        self.x.is_some_and(|f| f.abs)
    }

    pub fn report(&self, r: &[u8]) {
        let data = match self.report_id {
            Some(id) => match r.split_first() {
                Some((&first, rest)) if first == id => rest,
                _ => return,
            },
            None => r,
        };
        let buttons = self.buttons.map_or(0, |f| (bits(data, &f) & 3) as u8);
        // HID wheel: positive = away from the user; ours: towards the user.
        let wheel = self.wheel.map_or(0, |f| -bits(data, &f));
        let (Some(fx), Some(fy)) = (self.x, self.y) else { return };
        let (x, y) = (bits(data, &fx), bits(data, &fy));
        if fx.abs {
            mouse::move_to_abs(x.max(0) as u32, y.max(0) as u32, fx.max.max(1) as u32, fy.max.max(1) as u32, buttons, wheel);
        } else {
            mouse::move_by(x, y, buttons, wheel);
        }
    }
}
