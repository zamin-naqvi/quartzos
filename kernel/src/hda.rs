//! Intel High Definition Audio: speakers/headphones and microphone.
//!
//! The controller is driven through its CORB/RIRB command rings; each codec
//! on the link is walked to find
//! * an output path: an audio output converter (DAC) that reaches an output
//!   pin (speaker, headphone or line out) through mixers/selectors, and
//! * an input path: a microphone or line-in pin that reaches an audio input
//!   converter (ADC).
//! Amplifiers on the path are unmuted, the pins enabled, and one output and
//! one input DMA stream run continuously over 64 KiB cyclic buffers at
//! 48 kHz, 16-bit stereo.
//!
//! The `audio` kernel thread keeps the output buffer filled ~85 ms ahead of
//! the hardware position with a mix of every program's queued samples (and
//! system sounds), scaled by the system volume; silence when nothing plays.
//! While a program records, it copies captured samples into a ring that
//! `AUDIO_READ` drains. Completion is polled (no interrupts).

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::sync::IrqMutex;
use crate::{apic, pci, pmm, sched, serial_println, vmm};

pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
/// Stream format: 48 kHz, 16 bits, 2 channels.
const FMT: u16 = 0x0011;
const BUF: usize = 64 * 1024;
const FRAMES: usize = BUF / 4096;
/// How far ahead of the DMA position the output is kept filled (bytes).
const AHEAD: usize = 16 * 1024;
const CHUNK: usize = 1024;
/// Most audio one program may queue: 0.5 s.
const MAX_QUEUE: usize = (RATE * CHANNELS / 2) as usize;
/// Captured audio kept for readers: 2 s.
const MAX_CAPTURE: usize = (RATE * CHANNELS * 2) as usize;

// controller registers
const GCAP: u64 = 0x00;
const GCTL: u64 = 0x08;
const STATESTS: u64 = 0x0e;
const CORBLBASE: u64 = 0x40;
const CORBUBASE: u64 = 0x44;
const CORBWP: u64 = 0x48;
const CORBRP: u64 = 0x4a;
const CORBCTL: u64 = 0x4c;
const CORBSIZE: u64 = 0x4e;
const RIRBLBASE: u64 = 0x50;
const RIRBUBASE: u64 = 0x54;
const RIRBWP: u64 = 0x58;
const RINTCNT: u64 = 0x5a;
const RIRBCTL: u64 = 0x5c;
const RIRBSIZE: u64 = 0x5e;
// stream descriptor registers (relative to the descriptor)
const SD_CTL: u64 = 0x00;
const SD_STS: u64 = 0x03;
const SD_LPIB: u64 = 0x04;
const SD_CBL: u64 = 0x08;
const SD_LVI: u64 = 0x0c;
const SD_FMT: u64 = 0x12;
const SD_BDPL: u64 = 0x18;
const SD_BDPU: u64 = 0x1c;

// widget types
const W_OUT: u32 = 0;
const W_IN: u32 = 1;
const W_MIX: u32 = 2;
const W_SEL: u32 = 3;
const W_PIN: u32 = 4;

struct Ctrl {
    base: u64,
    corb: (u64, u64),
    rirb: (u64, u64),
    corb_n: u16,
    rirb_rp: u16,
}

struct Stream {
    sd: u64,
    buf: Vec<u64>, // physical frames
    pos: usize,    // our fill/read position in the cyclic buffer
}

struct Hda {
    ctrl: Ctrl,
    out: Option<Stream>,
    inp: Option<Stream>,
    name: String,
    /// Every output path that was set up: (codec, pin, DAC, pin device type).
    outs: Vec<(u32, u32, u32, u32)>,
    /// Codec vendor/device ids, by address.
    codecs: Vec<(u32, u32)>,
}

/// What the driver found and did, for Settings > Sound and hardware.log.
static DIAG: IrqMutex<String> = IrqMutex::new(String::new());
/// Times the playback DMA position was seen moving.
static DMA_MOVES: AtomicU64 = AtomicU64::new(0);

static DEV: IrqMutex<Option<Hda>> = IrqMutex::new(None);
static PRESENT: AtomicBool = AtomicBool::new(false);
static HAS_INPUT: AtomicBool = AtomicBool::new(false);
static VOLUME: AtomicU32 = AtomicU32::new(70);
static CAPTURING: AtomicBool = AtomicBool::new(false);
static LAST_READ_MS: AtomicU64 = AtomicU64::new(0);
static LEVEL: AtomicU32 = AtomicU32::new(0);

struct Mixer {
    queues: BTreeMap<u64, (VecDeque<i16>, u64)>, // pid -> (samples, last write ms)
    capture: VecDeque<i16>,
}

static MIX: IrqMutex<Mixer> = IrqMutex::new(Mixer { queues: BTreeMap::new(), capture: VecDeque::new() });

fn r8(a: u64) -> u8 {
    unsafe { core::ptr::read_volatile(a as *const u8) }
}
fn r16(a: u64) -> u16 {
    unsafe { core::ptr::read_volatile(a as *const u16) }
}
fn r32(a: u64) -> u32 {
    unsafe { core::ptr::read_volatile(a as *const u32) }
}
fn w8(a: u64, v: u8) {
    unsafe { core::ptr::write_volatile(a as *mut u8, v) }
}
fn w16(a: u64, v: u16) {
    unsafe { core::ptr::write_volatile(a as *mut u16, v) }
}
fn w32(a: u64, v: u32) {
    unsafe { core::ptr::write_volatile(a as *mut u32, v) }
}

fn wait_until(ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let t0 = apic::now_ms();
    while apic::now_ms().saturating_sub(t0) <= ms {
        if f() {
            return true;
        }
        core::hint::spin_loop();
    }
    f()
}

fn frame() -> Option<(u64, u64)> {
    let p = pmm::alloc_frame()?;
    let v = vmm::phys_to_virt(p);
    unsafe { core::ptr::write_bytes(v as *mut u8, 0, 4096) };
    Some((p, v))
}

impl Ctrl {
    /// Send one verb and return the codec's response.
    fn cmd(&mut self, cad: u32, nid: u32, verb: u32) -> Option<u32> {
        let b = self.base;
        let wp = (r16(b + CORBWP) & 0xff).wrapping_add(1) % self.corb_n;
        let word = cad << 28 | (nid & 0x7f) << 20 | (verb & 0xf_ffff);
        unsafe { core::ptr::write_volatile((self.corb.1 + wp as u64 * 4) as *mut u32, word) };
        w16(b + CORBWP, wp);
        let rp = self.rirb_rp;
        if !wait_until(20, || r16(b + RIRBWP) & 0xff != rp) {
            return None;
        }
        self.rirb_rp = (rp + 1) % 256;
        let resp = unsafe { core::ptr::read_volatile((self.rirb.1 + self.rirb_rp as u64 * 8) as *const u32) };
        w8(b + 0x5d, 0x05); // clear RIRBSTS
        Some(resp)
    }

    fn param(&mut self, cad: u32, nid: u32, p: u32) -> u32 {
        self.cmd(cad, nid, 0xf00 << 8 | p).unwrap_or(0)
    }

    /// Connection list of a widget.
    fn conns(&mut self, cad: u32, nid: u32) -> Vec<u32> {
        let len = self.param(cad, nid, 0x0e);
        let long = len & 0x80 != 0;
        let n = (len & 0x7f) as usize;
        let mut out = Vec::new();
        let per = if long { 2 } else { 4 };
        let mut i = 0;
        while i < n.min(32) {
            let r = self.cmd(cad, nid, 0xf02 << 8 | i as u32).unwrap_or(0);
            for k in 0..per {
                if i + k >= n {
                    break;
                }
                let v = if long { (r >> (16 * k)) & 0xffff } else { (r >> (8 * k)) & 0xff };
                // a range entry (bit 7/15) means "everything from the previous one"
                let range = if long { v & 0x8000 != 0 } else { v & 0x80 != 0 };
                let id = if long { v & 0x7fff } else { v & 0x7f };
                if range {
                    if let Some(&prev) = out.last() {
                        for x in prev + 1..=id {
                            out.push(x);
                        }
                    }
                } else {
                    out.push(id);
                }
            }
            i += per;
        }
        out
    }

    /// Unmute an amplifier at 0 dB (its "offset" step).
    fn unmute(&mut self, cad: u32, nid: u32, output: bool, index: u32) {
        let caps = self.param(cad, nid, if output { 0x12 } else { 0x0d });
        let gain = caps & 0x7f;
        let payload = if output { 1 << 15 } else { 1 << 14 } | 3 << 12 | (index & 0xf) << 8 | gain;
        let _ = self.cmd(cad, nid, 0x3 << 16 | payload);
    }
}

struct Widget {
    nid: u32,
    ty: u32,
    caps: u32,
    conns: Vec<u32>,
    pin_cfg: u32,
    pin_caps: u32,
}

/// Depth-first search from `from` through mixers/selectors for a widget of
/// type `want`; returns the path (from ... target) as indexes into `ws`.
fn find_path(ws: &[Widget], from: usize, want: u32, depth: u32, path: &mut Vec<usize>) -> bool {
    path.push(from);
    if depth > 0 && ws[from].ty == want {
        return true;
    }
    if depth < 6 && (depth == 0 || matches!(ws[from].ty, W_MIX | W_SEL)) {
        for &c in &ws[from].conns {
            if let Some(i) = ws.iter().position(|w| w.nid == c) {
                if !path.contains(&i) && find_path(ws, i, want, depth + 1, path) {
                    return true;
                }
            }
        }
    }
    path.pop();
    false
}

impl Hda {
    fn configure_codec(&mut self, cad: u32) -> (Option<u32>, Option<u32>) {
        let c = &mut self.ctrl;
        let vendor = c.param(cad, 0, 0x00);
        let sub = c.param(cad, 0, 0x04);
        let (start, count) = ((sub >> 16) & 0xff, sub & 0xff);
        let mut dac = None;
        let mut adc = None;
        for fg in start..start + count {
            if c.param(cad, fg, 0x05) & 0xff != 1 {
                continue; // not an audio function group
            }
            let _ = c.cmd(cad, fg, 0x705 << 8); // D0
            let sub = c.param(cad, fg, 0x04);
            let (ws_start, ws_n) = ((sub >> 16) & 0xff, sub & 0xff);
            let mut ws = Vec::new();
            for nid in ws_start..ws_start + ws_n.min(96) {
                let caps = c.param(cad, nid, 0x09);
                let ty = (caps >> 20) & 0xf;
                let conns = if caps & (1 << 8) != 0 { c.conns(cad, nid) } else { Vec::new() };
                let (pin_cfg, pin_caps) = if ty == W_PIN { (c.cmd(cad, nid, 0xf1c << 8).unwrap_or(0), c.param(cad, nid, 0x0c)) } else { (0, 0) };
                let _ = c.cmd(cad, nid, 0x705 << 8);
                ws.push(Widget { nid, ty, caps, conns, pin_cfg, pin_caps });
            }
            // ---- output: prefer speaker, then headphone, then line out
            let connected = |w: &Widget| (w.pin_cfg >> 30) & 3 != 1;
            let dev = |w: &Widget| (w.pin_cfg >> 20) & 0xf;
            // every speaker, headphone and line-out pin gets a path (laptops
            // often split speakers over two pins, e.g. tweeters and woofers)
            for want_dev in [1u32, 2, 0] {
                for pi in 0..ws.len() {
                    let w = &ws[pi];
                    if w.ty != W_PIN || w.pin_caps & (1 << 4) == 0 || !connected(w) || dev(w) != want_dev {
                        continue;
                    }
                    let mut path = Vec::new();
                    if !find_path(&ws, pi, W_OUT, 0, &mut path) {
                        continue;
                    }
                    // path: pin, [mixers/selectors], dac
                    for k in 0..path.len() {
                        let wi = path[k];
                        let nid = ws[wi].nid;
                        if k + 1 < path.len() {
                            let next = ws[path[k + 1]].nid;
                            if let Some(idx) = ws[wi].conns.iter().position(|&x| x == next) {
                                if ws[wi].ty != W_MIX {
                                    let _ = c.cmd(cad, nid, 0x701 << 8 | idx as u32);
                                }
                                if ws[wi].caps & (1 << 1) != 0 {
                                    c.unmute(cad, nid, false, idx as u32);
                                }
                            }
                        }
                        if ws[wi].caps & (1 << 2) != 0 {
                            c.unmute(cad, nid, true, 0);
                        }
                    }
                    let pin = ws[pi].nid;
                    let hp = if ws[pi].pin_caps & (1 << 3) != 0 { 0x80 } else { 0 };
                    let _ = c.cmd(cad, pin, 0x707 << 8 | 0x40 | hp);
                    if ws[pi].pin_caps & (1 << 16) != 0 {
                        let _ = c.cmd(cad, pin, 0x70c << 8 | 0x02); // EAPD on
                    }
                    let d = ws[*path.last().unwrap()].nid;
                    dac = dac.or(Some(cad << 8 | d));
                    self.outs.push((cad, pin, d, want_dev));
                    serial_println!("hda : codec {cad} ({vendor:#010x}): output pin {pin} ({}) -> DAC {d} ({} hops)", ["line out", "speaker", "headphone"][want_dev.min(2) as usize], path.len() - 1);
                }
            }
            // Realtek: power the class-D speaker amplifier (coefficient 0x10
            // bit 9 cleared, as Linux's alc_fill_eapd_coef does on ALC28x)
            if vendor >> 16 == 0x10ec {
                let _ = c.cmd(cad, 0x20, 0x5 << 16 | 0x10);
                if let Some(v) = c.cmd(cad, 0x20, 0xc << 16) {
                    let _ = c.cmd(cad, 0x20, 0x5 << 16 | 0x10);
                    let _ = c.cmd(cad, 0x20, 0x4 << 16 | (v & 0xffff & !(1 << 9)));
                }
            }
            // ---- input: a mic pin (then line in) that an ADC can reach
            for want_dev in [0xau32, 8] {
                if adc.is_some() {
                    break;
                }
                for ai in 0..ws.len() {
                    if ws[ai].ty != W_IN {
                        continue;
                    }
                    let mut path = Vec::new();
                    let ok = find_path(&ws, ai, W_PIN, 0, &mut path)
                        && ws[*path.last().unwrap()].pin_caps & (1 << 5) != 0
                        && connected(&ws[*path.last().unwrap()])
                        && dev(&ws[*path.last().unwrap()]) == want_dev;
                    if !ok {
                        continue;
                    }
                    // path: adc, [mixers/selectors], pin
                    for k in 0..path.len() {
                        let wi = path[k];
                        let nid = ws[wi].nid;
                        if k + 1 < path.len() {
                            let next = ws[path[k + 1]].nid;
                            if let Some(idx) = ws[wi].conns.iter().position(|&x| x == next) {
                                if ws[wi].ty != W_MIX {
                                    let _ = c.cmd(cad, nid, 0x701 << 8 | idx as u32);
                                }
                                if ws[wi].caps & (1 << 1) != 0 {
                                    c.unmute(cad, nid, false, idx as u32);
                                }
                            }
                        }
                        if ws[wi].caps & (1 << 2) != 0 && k > 0 {
                            c.unmute(cad, nid, true, 0);
                        }
                    }
                    let pin = ws[*path.last().unwrap()].nid;
                    let pc = ws[*path.last().unwrap()].pin_caps;
                    // input enable, with mic bias (80 % VREF) if the pin has it
                    let vref = if pc & (1 << 10) != 0 { 4 } else if pc & (1 << 9) != 0 { 1 } else { 0 };
                    let _ = c.cmd(cad, pin, 0x707 << 8 | 0x20 | vref);
                    if ws[*path.last().unwrap()].caps & (1 << 1) != 0 {
                        c.unmute(cad, pin, false, 0);
                    }
                    let a = ws[ai].nid;
                    adc = Some(cad << 8 | a);
                    serial_println!("hda : codec {cad}: input pin {pin} -> ADC {a}");
                    break;
                }
            }
        }
        (dac, adc)
    }
}

fn setup_stream(base: u64, index: u32, tag: u32) -> Option<Stream> {
    let sd = base + 0x80 + index as u64 * 0x20;
    // reset the stream
    w8(sd + SD_CTL, r8(sd + SD_CTL) | 1);
    wait_until(10, || r8(sd + SD_CTL) & 1 != 0);
    w8(sd + SD_CTL, r8(sd + SD_CTL) & !1);
    wait_until(10, || r8(sd + SD_CTL) & 1 == 0);
    let (bdl_p, bdl_v) = frame()?;
    let mut buf = Vec::with_capacity(FRAMES);
    for i in 0..FRAMES {
        let (p, _) = frame()?;
        unsafe {
            let e = (bdl_v + i as u64 * 16) as *mut u32;
            core::ptr::write_volatile(e, p as u32);
            core::ptr::write_volatile(e.add(1), (p >> 32) as u32);
            core::ptr::write_volatile(e.add(2), 4096);
            core::ptr::write_volatile(e.add(3), 0);
        }
        buf.push(p);
    }
    w32(sd + SD_BDPL, bdl_p as u32);
    w32(sd + SD_BDPU, (bdl_p >> 32) as u32);
    w32(sd + SD_CBL, BUF as u32);
    w16(sd + SD_LVI, (FRAMES - 1) as u16);
    w16(sd + SD_FMT, FMT);
    w8(sd + SD_STS, 0x1c);
    w8(sd + SD_CTL + 2, (tag << 4) as u8);
    w8(sd + SD_CTL, r8(sd + SD_CTL) | 0x02); // run
    Some(Stream { sd, buf, pos: 0 })
}

fn init_controller(dev: &pci::Device) -> Result<Hda, &'static str> {
    let was = dev.wake_d0();
    let bar = match dev.bar_mem(0) {
        Some(b) => b,
        None => {
            let b = dev.assign_bar64().ok_or("no MMIO BAR (and none could be assigned)")?;
            serial_println!("hda : {:02x}:{:02x}.{}: firmware left BAR 0 empty (was D{was}); assigned {b:#x}", dev.bus, dev.dev, dev.func);
            b
        }
    };
    dev.enable_mmio_dma();
    let base = vmm::map_mmio(bar, 0x4000);
    // controller reset
    w32(base + GCTL, r32(base + GCTL) & !1);
    if !wait_until(100, || r32(base + GCTL) & 1 == 0) {
        return Err("reset did not assert");
    }
    sched_sleep(1);
    w32(base + GCTL, r32(base + GCTL) | 1);
    if !wait_until(100, || r32(base + GCTL) & 1 != 0) {
        return Err("controller did not come out of reset");
    }
    sched_sleep(2); // codecs announce themselves within 521 us
    let gcap = r16(base + GCAP);
    let (iss, oss) = (((gcap >> 8) & 0xf) as u32, ((gcap >> 12) & 0xf) as u32);
    let codecs = r16(base + STATESTS) & 0x7fff;
    if codecs == 0 {
        return Err("no codecs on the link");
    }

    // CORB / RIRB
    let corb = frame().ok_or("out of memory")?;
    let rirb = frame().ok_or("out of memory")?;
    w8(base + CORBCTL, 0);
    w8(base + RIRBCTL, 0);
    wait_until(10, || r8(base + CORBCTL) & 2 == 0 && r8(base + RIRBCTL) & 2 == 0);
    let corb_cap = r8(base + CORBSIZE) >> 4;
    let (corb_sel, corb_n) = if corb_cap & 4 != 0 { (2, 256) } else if corb_cap & 2 != 0 { (1, 16) } else { (0, 2) };
    w8(base + CORBSIZE, corb_sel);
    w32(base + CORBLBASE, corb.0 as u32);
    w32(base + CORBUBASE, (corb.0 >> 32) as u32);
    w16(base + CORBWP, 0);
    w16(base + CORBRP, 1 << 15);
    wait_until(10, || r16(base + CORBRP) & (1 << 15) != 0);
    w16(base + CORBRP, 0);
    wait_until(10, || r16(base + CORBRP) & (1 << 15) == 0);
    let rirb_cap = r8(base + RIRBSIZE) >> 4;
    let rirb_sel = if rirb_cap & 4 != 0 { 2 } else if rirb_cap & 2 != 0 { 1 } else { 0 };
    w8(base + RIRBSIZE, rirb_sel);
    w32(base + RIRBLBASE, rirb.0 as u32);
    w32(base + RIRBUBASE, (rirb.0 >> 32) as u32);
    w16(base + RIRBWP, 1 << 15);
    w16(base + RINTCNT, 1);
    w8(base + CORBCTL, 2);
    // DMA on + response flag: some controllers (QEMU's among them) hold
    // further responses until that flag is acknowledged in RIRBSTS.
    w8(base + RIRBCTL, 3);
    wait_until(10, || r8(base + CORBCTL) & 2 != 0);

    let mut h = Hda {
        ctrl: Ctrl { base, corb, rirb, corb_n, rirb_rp: 0 },
        out: None,
        inp: None,
        name: String::from("HD Audio"),
        outs: Vec::new(),
        codecs: Vec::new(),
    };
    let mut dac = None;
    let mut adc = None;
    for cad in 0..15u32 {
        if codecs & (1 << cad) == 0 {
            continue;
        }
        let v = h.ctrl.param(cad, 0, 0x00);
        h.codecs.push((cad, v));
        let (d, a) = h.configure_codec(cad);
        dac = dac.or(d);
        adc = adc.or(a);
    }
    let Some(d) = dac else {
        *DIAG.lock() = alloc::format!("codecs: {}\nno output path found", h.codecs.iter().map(|(c, v)| alloc::format!("{c}={v:08x}")).collect::<Vec<_>>().join(" "));
        return Err("no output path found");
    };
    let vendor = h.ctrl.param(d >> 8, 0, 0x00);
    h.name = alloc::format!("HD Audio ({:04x}:{:04x})", vendor >> 16, vendor & 0xffff);
    // output: stream tag 1 on every DAC that feeds a pin of that codec, so
    // all speakers (and the headphone jack) play the same stream
    let mut done: Vec<u32> = Vec::new();
    for &(cad, _, dn, _) in h.outs.iter().filter(|o| o.0 == d >> 8) {
        if done.contains(&dn) {
            continue;
        }
        done.push(dn);
        let _ = h.ctrl.cmd(cad, dn, 0x706 << 8 | 1 << 4);
        let _ = h.ctrl.cmd(cad, dn, 0x2 << 16 | FMT as u32);
    }
    {
        let names = ["line out", "speaker", "headphone"];
        let outs: Vec<String> = h.outs.iter().map(|&(c, p, dn, t)| alloc::format!("{c}:{p}->{dn} {}", names[t.min(2) as usize])).collect();
        *DIAG.lock() = alloc::format!(
            "controller {:04x}:{:04x} at {:02x}:{:02x}.{}\ncodecs: {}\noutputs: {}",
            dev.vendor,
            dev.device,
            dev.bus,
            dev.dev,
            dev.func,
            h.codecs.iter().map(|(c, v)| alloc::format!("{c}={v:08x}")).collect::<Vec<_>>().join(" "),
            outs.join(", ")
        );
    }
    h.out = setup_stream(base, iss, 1);
    if let (Some(a), true) = (adc, iss > 0) {
        let _ = h.ctrl.cmd(a >> 8, a & 0xff, 0x706 << 8 | 2 << 4);
        let _ = h.ctrl.cmd(a >> 8, a & 0xff, 0x2 << 16 | FMT as u32);
        h.inp = setup_stream(base, 0, 2);
    }
    serial_println!(
        "hda : {} at {bar:#x}: {iss} in / {oss} out streams; playback {}, recording {}",
        h.name,
        if h.out.is_some() { "on" } else { "unavailable" },
        if h.inp.is_some() { "on" } else { "unavailable" }
    );
    Ok(h)
}

fn sched_sleep(ms: u64) {
    if sched::current_tid() != 0 {
        sched::sleep_ms(ms);
    } else {
        apic::delay_ms(ms);
    }
}

/// Find and start the first HD Audio controller.
pub fn init() {
    // Plain HD Audio controllers, plus Intel Smart Sound (class 04.01) ones:
    // those also run the HD Audio register interface ("legacy" mode), which
    // drives the codec (speakers, headphones, jack microphone). Digital
    // microphone arrays behind the DSP need its firmware and stay silent.
    let sst: Vec<pci::Device> = pci::find_class(0x04, 0x01).into_iter().filter(|d| d.vendor == 0x8086).collect();
    for d in &sst {
        crate::serial_println!("hda : Intel Smart Sound controller {:04x} at {:02x}:{:02x}.{}: trying HD Audio legacy mode", d.device, d.bus, d.dev, d.func);
    }
    for dev in pci::find(0x04, 0x03, 0x00).iter().chain(pci::find(0x04, 0x03, 0x80).iter()).chain(sst.iter()) {
        match init_controller(dev) {
            Ok(h) => {
                PRESENT.store(h.out.is_some(), Ordering::Release);
                HAS_INPUT.store(h.inp.is_some(), Ordering::Release);
                *DEV.lock() = Some(h);
                return;
            }
            Err(e) => serial_println!("hda : {:02x}:{:02x}.{}: {e}", dev.bus, dev.dev, dev.func),
        }
    }
}

pub fn present() -> bool {
    PRESENT.load(Ordering::Acquire)
}
pub fn has_input() -> bool {
    HAS_INPUT.load(Ordering::Acquire)
}
pub fn capturing() -> bool {
    CAPTURING.load(Ordering::Acquire)
}
pub fn volume() -> u32 {
    VOLUME.load(Ordering::Relaxed)
}
pub fn set_volume(v: u32) {
    VOLUME.store(v.min(100), Ordering::Relaxed);
}
/// Peak input level of the last captured block, 0..=1000.
pub fn input_level() -> u32 {
    LEVEL.load(Ordering::Relaxed)
}
/// What the driver found, several lines, plus whether playback DMA runs.
pub fn diag() -> String {
    let d = DIAG.lock().clone();
    let moves = DMA_MOVES.load(Ordering::Relaxed);
    if d.is_empty() {
        return String::from("no HD Audio controller answered");
    }
    alloc::format!("{d}\nplayback DMA: {}", if moves > 2 { "running" } else { "not moving" })
}

pub fn name() -> String {
    DEV.lock().as_ref().map_or(String::new(), |h| h.name.clone())
}

/// Queue samples (interleaved stereo i16) from `pid`. Returns how many were
/// taken (fewer when its queue is full).
pub fn write(pid: u64, samples: &[i16]) -> usize {
    if !present() {
        return 0;
    }
    let mut m = MIX.lock();
    let now = apic::now_ms();
    let q = m.queues.entry(pid).or_insert_with(|| (VecDeque::new(), now));
    let room = MAX_QUEUE.saturating_sub(q.0.len()) & !1;
    let n = samples.len().min(room);
    q.0.extend(&samples[..n]);
    q.1 = now;
    n
}

/// Samples queued for `pid` (for "how much is still to play").
pub fn queued(pid: u64) -> usize {
    MIX.lock().queues.get(&pid).map_or(0, |q| q.0.len())
}

/// Turn recording on or off.
pub fn capture(on: bool) {
    if on && !has_input() {
        return;
    }
    if on {
        LAST_READ_MS.store(apic::now_ms(), Ordering::Relaxed);
    }
    if CAPTURING.swap(on, Ordering::AcqRel) != on {
        MIX.lock().capture.clear();
        if let Some(h) = DEV.lock().as_mut() {
            if let Some(s) = h.inp.as_mut() {
                s.pos = r32(s.sd + SD_LPIB) as usize % BUF & !3;
            }
        }
    }
}

/// Take captured samples (recording starts on the first call).
pub fn read(out: &mut [i16]) -> usize {
    if !capturing() {
        capture(true);
    }
    LAST_READ_MS.store(apic::now_ms(), Ordering::Relaxed);
    let mut m = MIX.lock();
    let n = out.len().min(m.capture.len()) & !1;
    for o in out.iter_mut().take(n) {
        *o = m.capture.pop_front().unwrap_or(0);
    }
    n
}

/// A short two-note chime for notifications (generated once).
pub fn chime() {
    static CHIME: spin::Once<Vec<i16>> = spin::Once::new();
    if !present() {
        return;
    }
    let s = CHIME.call_once(|| {
        let mut v = Vec::new();
        // integer sine via a 64-step table
        let table: Vec<i32> = (0..64).map(|i| isin(i * 1024 / 64)).collect();
        for (freq, dur, start) in [(880u32, 140u32, 0u32), (1320, 220, 90)] {
            let n0 = (start * RATE / 1000) as usize;
            let n = (dur * RATE / 1000) as usize;
            if v.len() < (n0 + n) * 2 {
                v.resize((n0 + n) * 2, 0i16);
            }
            for i in 0..n {
                let phase = (i as u64 * freq as u64 * 64 / RATE as u64) as usize % 64;
                // fast attack, linear decay
                let env = if i < 240 { i as i32 * 1000 / 240 } else { (n - i) as i32 * 1000 / n as i32 };
                let sample = table[phase] * 6000 / 1024 * env / 1000;
                let k = (n0 + i) * 2;
                v[k] = (v[k] as i32 + sample).clamp(-32767, 32767) as i16;
                v[k + 1] = v[k];
            }
        }
        v
    });
    write(0, s);
}

/// A short soft tick, played at the new volume after a volume key.
pub fn click() {
    static CLICK: spin::Once<Vec<i16>> = spin::Once::new();
    if !present() {
        return;
    }
    let s = CLICK.call_once(|| {
        let n = (RATE * 40 / 1000) as usize;
        let mut v = Vec::with_capacity(n * 2);
        for i in 0..n {
            let phase = (i as u64 * 1200 * 1024 / RATE as u64) as u32;
            let env = ((n - i) as i32 * 1000 / n as i32).pow(2) / 1000;
            let x = (isin(phase) * 9000 / 1024 * env / 1000) as i16;
            v.push(x);
            v.push(x);
        }
        v
    });
    if queued(0) == 0 {
        write(0, s);
    }
}

/// sin(x / 1024 * 2pi) * 1024, integer (Bhaskara I approximation).
fn isin(x: u32) -> i32 {
    let x = (x % 1024) as i64;
    let (neg, x) = if x >= 512 { (true, x - 512) } else { (false, x) };
    // x in 0..512 maps to 0..pi
    let p = x * (512 - x);
    let v = (4 * p * 1024) / (5 * 512 * 512 / 4 - p).max(1);
    let v = v as i32;
    if neg {
        -v
    } else {
        v
    }
}

fn mix_chunk(out: &mut [i16]) {
    // perceptual curve (/10000): 50 % -> 0.38, 70 % -> 0.6, 100 % -> 1.0;
    // ramped from the last chunk's gain so a change never jumps
    let vol = VOLUME.load(Ordering::Relaxed) as i32;
    let target = vol * vol / 2 + vol * 50;
    static LAST_GAIN: AtomicU32 = AtomicU32::new(0);
    let from = LAST_GAIN.swap(target as u32, Ordering::Relaxed) as i32;
    let mut acc = vec![0i32; out.len()];
    let mut m = MIX.lock();
    let now = apic::now_ms();
    m.queues.retain(|_, q| !(q.0.is_empty() && now.saturating_sub(q.1) > 3000));
    for (_, q) in m.queues.iter_mut() {
        for a in acc.iter_mut() {
            match q.0.pop_front() {
                Some(s) => *a += s as i32,
                None => break,
            }
        }
    }
    drop(m);
    let n = out.len().max(1) as i64;
    for (k, (o, a)) in out.iter_mut().zip(acc).enumerate() {
        let g = from as i64 + (target - from) as i64 * k as i64 / n;
        *o = (a as i64 * g / 10000).clamp(-32767, 32767) as i16;
    }
}

/// The `audio` kernel thread.
pub fn audio_main() {
    let mut chunk = vec![0i16; CHUNK / 2];
    loop {
        {
            let mut g = DEV.lock();
            if let Some(h) = g.as_mut() {
                if let Some(s) = h.out.as_mut() {
                    let hw = r32(s.sd + SD_LPIB) as usize % BUF;
                    {
                        static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
                        if LAST.swap(hw as u64, Ordering::Relaxed) != hw as u64 {
                            DMA_MOVES.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    loop {
                        let ahead = (s.pos + BUF - hw) % BUF;
                        if ahead >= AHEAD && ahead < BUF - CHUNK {
                            break;
                        }
                        if ahead >= BUF - CHUNK {
                            // we fell behind the hardware: jump ahead of it
                            s.pos = (hw + CHUNK) % BUF & !3;
                        }
                        mix_chunk(&mut chunk);
                        let f = s.buf[s.pos / 4096];
                        let off = s.pos % 4096;
                        unsafe {
                            core::ptr::copy_nonoverlapping(chunk.as_ptr() as *const u8, (vmm::phys_to_virt(f) + off as u64) as *mut u8, CHUNK);
                        }
                        s.pos = (s.pos + CHUNK) % BUF;
                    }
                }
                if CAPTURING.load(Ordering::Acquire) {
                    if apic::now_ms().saturating_sub(LAST_READ_MS.load(Ordering::Relaxed)) > 1500 {
                        CAPTURING.store(false, Ordering::Release); // nobody is reading
                    } else if let Some(s) = h.inp.as_mut() {
                        let hw = r32(s.sd + SD_LPIB) as usize % BUF & !3;
                        let mut m = MIX.lock();
                        let mut peak = 0i32;
                        while s.pos != hw {
                            let f = s.buf[s.pos / 4096];
                            let off = s.pos % 4096;
                            let n = (4096 - off).min((hw + BUF - s.pos) % BUF);
                            let p = (vmm::phys_to_virt(f) + off as u64) as *const i16;
                            for i in 0..n / 2 {
                                let v = unsafe { p.add(i).read_volatile() };
                                peak = peak.max((v as i32).abs());
                                m.capture.push_back(v);
                            }
                            s.pos = (s.pos + n) % BUF;
                        }
                        while m.capture.len() > MAX_CAPTURE {
                            m.capture.pop_front();
                        }
                        if peak > 0 || LEVEL.load(Ordering::Relaxed) > 0 {
                            LEVEL.store((peak as u32 * 1000 / 32767).min(1000), Ordering::Relaxed);
                        }
                    }
                }
            }
        }
        sched::sleep_ms(4);
    }
}
