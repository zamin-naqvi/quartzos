//! Laptop touchpads over I2C: Intel LPSS (Serial IO) I2C controllers, which
//! are Synopsys DesignWare cores, and the HID-over-I2C protocol.
//!
//! Finding devices: every Intel serial-bus PCI function (class 0C/80) whose
//! registers identify as a DesignWare I2C master is woken (PCI D0, LPSS
//! reset released) and set up for ~150-330 kHz (safe for any LPSS input
//! clock up to 216 MHz). Touchpads and touch screens sit at a handful of
//! well-known addresses with the HID descriptor at register 0x0001 (Elan,
//! Wacom) or 0x0020 (Synaptics); each is probed and the descriptor checked
//! before anything else is sent. The ACPI tables name the exact address, but
//! reading them needs an AML interpreter, which QuartzOS doesn't have yet.
//!
//! Precision touchpads are switched to multi-touch mode (Input Mode = 3) and
//! their finger reports go to 	ouch.rs for gestures: move, tap, two-finger
//! tap, two-finger scroll, click and drag. If that fails they stay in mouse
//! mode (plain relative reports). Touch screens and pens are handled too.
//! Every step is logged to home/input.log (inputlog.rs).
//!
//! No interrupts yet: a kernel thread reads the input register every few
//! milliseconds. A read with no new report returns a zero length (HID over
//! I2C spec). Reads queue the bytes in the controller FIFO and sleep while
//! the bus clocks them in, so polling costs almost no CPU.

use alloc::vec;
use alloc::vec::Vec;

use crate::hidparse::{self, Desc};
use crate::touch::{self, Digitizer};
use crate::usbhid::Pointer;
use crate::{apic, ilog, inputlog, pci, sched, vmm};

// DesignWare I2C registers
const IC_CON: u64 = 0x00;
const IC_TAR: u64 = 0x04;
const IC_DATA_CMD: u64 = 0x10;
const IC_SS_SCL_HCNT: u64 = 0x14;
const IC_SS_SCL_LCNT: u64 = 0x18;
const IC_FS_SCL_HCNT: u64 = 0x1c;
const IC_FS_SCL_LCNT: u64 = 0x20;
const IC_INTR_MASK: u64 = 0x30;
const IC_RAW_INTR_STAT: u64 = 0x34;
const IC_RX_TL: u64 = 0x38;
const IC_TX_TL: u64 = 0x3c;
const IC_CLR_INTR: u64 = 0x40;
const IC_CLR_TX_ABRT: u64 = 0x54;
const IC_CLR_STOP_DET: u64 = 0x60;
const IC_ENABLE: u64 = 0x6c;
const IC_STATUS: u64 = 0x70;
const IC_SDA_HOLD: u64 = 0x7c;
const IC_TX_ABRT_SOURCE: u64 = 0x80;
const IC_ENABLE_STATUS: u64 = 0x9c;
const IC_COMP_PARAM_1: u64 = 0xf4;
const IC_COMP_TYPE: u64 = 0xfc;
const DW_I2C_TYPE: u32 = 0x4457_0140;
/// LPSS private registers (reset control) after the I2C block.
const LPSS_RESETS: u64 = 0x204;
const LPSS_REMAP_LO: u64 = 0x240;
const LPSS_REMAP_HI: u64 = 0x244;

const ST_TFNF: u32 = 1 << 1;
const ST_RFNE: u32 = 1 << 3;
const INTR_TX_ABRT: u32 = 1 << 6;
const INTR_STOP_DET: u32 = 1 << 9;
const CMD_READ: u32 = 1 << 8;
const CMD_STOP: u32 = 1 << 9;
const CMD_RESTART: u32 = 1 << 10;

/// (address, HID descriptor register) pairs touch devices use.
const CANDIDATES: [(u8, u16); 7] = [(0x15, 0x0001), (0x2c, 0x0020), (0x20, 0x0001), (0x2c, 0x0001), (0x10, 0x0001), (0x0a, 0x0001), (0x14, 0x0001)];

fn r32(a: u64) -> u32 {
    unsafe { core::ptr::read_volatile(a as *const u32) }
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

/// One DesignWare I2C master.
struct Bus {
    name: alloc::string::String,
    base: u64,
    /// RX FIFO depth (reads we may have in flight).
    fifo: usize,
    tar: Option<u8>,
}

impl Bus {
    fn r(&self, o: u64) -> u32 {
        r32(self.base + o)
    }
    fn w(&self, o: u64, v: u32) {
        w32(self.base + o, v)
    }

    fn disable(&self) -> bool {
        self.w(IC_ENABLE, 0);
        wait_until(25, || self.r(IC_ENABLE_STATUS) & 1 == 0)
    }

    fn setup(&mut self) -> bool {
        if !self.disable() {
            return false;
        }
        // master, fast mode, restart allowed, slave off
        self.w(IC_CON, 0x01 | (2 << 1) | 0x20 | 0x40);
        // ~150 kHz at a 100 MHz input clock, ~330 kHz at 216 MHz: both
        // within the 400 kHz fast-mode limits.
        self.w(IC_FS_SCL_HCNT, 0xf0);
        self.w(IC_FS_SCL_LCNT, 0x1a0);
        self.w(IC_SS_SCL_HCNT, 0x264);
        self.w(IC_SS_SCL_LCNT, 0x2c2);
        self.w(IC_SDA_HOLD, 0x1c);
        self.w(IC_RX_TL, 0);
        self.w(IC_TX_TL, 0);
        self.w(IC_INTR_MASK, 0);
        let _ = self.r(IC_CLR_INTR);
        self.tar = None;
        true
    }

    fn set_target(&mut self, addr: u8) {
        if self.tar == Some(addr) {
            return;
        }
        self.disable();
        self.w(IC_TAR, addr as u32);
        self.w(IC_ENABLE, 1);
        self.tar = Some(addr);
    }

    /// Write `wr`, then (after a repeated start) read `rd.len()` bytes.
    /// `sleepy` sleeps between FIFO refills instead of spinning (polling).
    /// Err carries the abort source (0 = timeout).
    fn xfer(&mut self, addr: u8, wr: &[u8], rd: &mut [u8], sleepy: bool) -> Result<(), u32> {
        self.set_target(addr);
        let _ = self.r(IC_CLR_TX_ABRT);
        let _ = self.r(IC_CLR_INTR);
        while self.r(IC_STATUS) & ST_RFNE != 0 {
            let _ = self.r(IC_DATA_CMD);
        }
        let n = rd.len();
        let total = wr.len() + n;
        let (mut sent, mut got) = (0usize, 0usize);
        let t0 = apic::now_ms();
        while sent < total || got < n {
            while sent < total && self.r(IC_STATUS) & ST_TFNF != 0 {
                let v = if sent < wr.len() {
                    let mut v = wr[sent] as u32;
                    if sent == wr.len() - 1 && n == 0 {
                        v |= CMD_STOP;
                    }
                    v
                } else {
                    let k = sent - wr.len();
                    if k - got.min(k) >= self.fifo {
                        break; // RX FIFO would overflow
                    }
                    let mut v = CMD_READ;
                    if k == 0 && !wr.is_empty() {
                        v |= CMD_RESTART;
                    }
                    if k == n - 1 {
                        v |= CMD_STOP;
                    }
                    v
                };
                self.w(IC_DATA_CMD, v);
                sent += 1;
            }
            while got < n && self.r(IC_STATUS) & ST_RFNE != 0 {
                rd[got] = self.r(IC_DATA_CMD) as u8;
                got += 1;
            }
            if self.r(IC_RAW_INTR_STAT) & INTR_TX_ABRT != 0 {
                let src = self.r(IC_TX_ABRT_SOURCE);
                let _ = self.r(IC_CLR_TX_ABRT);
                return Err(src.max(1));
            }
            if apic::now_ms().saturating_sub(t0) > 80 {
                // stuck: reset the controller
                self.setup();
                return Err(0);
            }
            if sleepy && (got < n || sent < total) {
                sched::sleep_ms(1);
            } else {
                core::hint::spin_loop();
            }
        }
        wait_until(10, || self.r(IC_RAW_INTR_STAT) & (INTR_STOP_DET | INTR_TX_ABRT) != 0);
        let abort = self.r(IC_RAW_INTR_STAT) & INTR_TX_ABRT != 0;
        let src = self.r(IC_TX_ABRT_SOURCE);
        let _ = self.r(IC_CLR_STOP_DET);
        let _ = self.r(IC_CLR_TX_ABRT);
        if abort {
            return Err(src.max(1));
        }
        Ok(())
    }
}

/// Wake an LPSS function and return its DesignWare I2C master, if it is one.
fn open_controller(d: &pci::Device) -> Option<Bus> {
    let name = alloc::format!("{:02x}:{:02x}.{}", d.bus, d.dev, d.func);
    // Leaving D3 resets a function without No_Soft_Reset: its BARs and
    // command register go back to zero. Save them first, restore after.
    let saved_cmd = d.read32(0x04) & 0xffff;
    let (bar_lo, bar_hi) = (d.read32(0x10), d.read32(0x14));
    let mut pm_before = 0xff;
    // PCI power management: go to D0.
    if (d.read32(0x04) >> 16) & 0x10 != 0 {
        let mut cap = (d.read32(0x34) & 0xfc) as u8;
        let mut guard = 0;
        while cap != 0 && guard < 48 {
            let hdr = d.read32(cap);
            if hdr & 0xff == 0x01 {
                let pmcsr = d.read32(cap + 4);
                pm_before = pmcsr & 3;
                if pmcsr & 3 != 0 {
                    d.write32(cap + 4, pmcsr & !3);
                    apic::delay_ms(20);
                }
                break;
            }
            cap = ((hdr >> 8) & 0xfc) as u8;
            guard += 1;
        }
    }
    if d.read32(0x10) != bar_lo || d.read32(0x14) != bar_hi {
        d.write32(0x10, bar_lo);
        d.write32(0x14, bar_hi);
    }
    d.write32(0x04, saved_cmd);
    let bar = match d.bar_mem(0) {
        Some(b) => b,
        None => {
            // The firmware left it unassigned (Windows assigns it itself).
            match assign_bar(d) {
                Some(b) => {
                    ilog!("i2c : {name}: firmware gave no BAR (was D{}); assigned {:#x}", pm_before, b);
                    b
                }
                None => {
                    ilog!("i2c : {name}: no memory BAR (lo {:#x} hi {:#x}, power D{}) and could not assign one", bar_lo, bar_hi, pm_before);
                    return None;
                }
            }
        }
    };
    d.enable_mmio_dma();
    let base = vmm::map_mmio(bar, 0x1000);
    let mut ty = r32(base + IC_COMP_TYPE);
    if ty != DW_I2C_TYPE {
        // maybe held in LPSS reset: release it and look again
        w32(base + LPSS_RESETS, 0x7);
        apic::delay_ms(5);
        ty = r32(base + IC_COMP_TYPE);
    }
    ilog!("i2c : {name}: BAR {:#x}, was D{}, resets {:#x}, component {:#010x}", bar, pm_before, r32(base + LPSS_RESETS), ty);
    if ty != DW_I2C_TYPE {
        return None;
    }
    w32(base + LPSS_RESETS, 0x7);
    w32(base + LPSS_REMAP_LO, bar as u32);
    w32(base + LPSS_REMAP_HI, (bar >> 32) as u32);
    let p1 = r32(base + IC_COMP_PARAM_1);
    let fifo = (((p1 >> 8) & 0xff) as usize + 1).clamp(8, 256);
    let mut b = Bus { name: alloc::format!("{:02x}:{:02x}.{}", d.bus, d.dev, d.func), base, fifo, tar: None };
    if !b.setup() {
        ilog!("i2c : {}: controller did not stop", b.name);
        return None;
    }
    Some(b)
}


/// Next free address for BARs we assign ourselves (0 = not set up yet).
/// Intel PCH I2C controllers live at devices 0x15 (I2C0-3), 0x19 (I2C4-5)
/// and 0x10 (I2C6-7). Other serial-bus functions (0x1f.5 is the BIOS SPI
/// flash controller) must never be touched.
fn is_i2c_slot(d: &pci::Device) -> bool {
    d.vendor == 0x8086 && d.bus == 0 && matches!(d.dev, 0x10 | 0x15 | 0x19)
}

static NEXT_BAR: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Give an unassigned 64-bit memory BAR 0 an address, the way Windows does:
/// top-down from the top of the CPU's physical address space, where the
/// PCI root bridge's 64-bit window ends on Intel client platforms. Skips
/// anything another device's BAR already uses.
fn assign_bar(d: &pci::Device) -> Option<u64> {
    use core::sync::atomic::Ordering::Relaxed;
    let lo = d.read32(0x10);
    if lo & 1 != 0 || (lo >> 1) & 3 != 2 {
        return None; // only 64-bit memory BARs
    }
    // size it with memory decoding off
    let cmd = d.read32(0x04) & 0xffff;
    d.write32(0x04, cmd & !0x2);
    let hi = d.read32(0x14);
    d.write32(0x10, 0xffff_ffff);
    d.write32(0x14, 0xffff_ffff);
    let mask = (d.read32(0x14) as u64) << 32 | (d.read32(0x10) & !0xf) as u64;
    d.write32(0x10, lo);
    d.write32(0x14, hi);
    if mask == 0 {
        d.write32(0x04, cmd);
        return None;
    }
    let size = (!mask).wrapping_add(1).max(0x1000);
    if size > 0x10_0000 {
        d.write32(0x04, cmd);
        return None;
    }
    if NEXT_BAR.load(Relaxed) == 0 {
        let bits = (unsafe { core::arch::x86_64::__cpuid(0x8000_0008) }.eax & 0xff).clamp(36, 46);
        NEXT_BAR.store((1u64 << bits) - 0x20_0000, Relaxed);
    }
    // addresses other devices already decode
    let mut used: Vec<u64> = Vec::new();
    for o in pci::devices() {
        for n in 0..6 {
            if let Some(b) = o.bar_mem(n) {
                used.push(b);
            }
        }
    }
    let mut addr = NEXT_BAR.load(Relaxed).div_ceil(size) * size;
    while used.iter().any(|&u| u >= addr && u < addr + size) {
        addr += size;
    }
    NEXT_BAR.store(addr + size, Relaxed);
    d.write32(0x10, (lo & 0xf) | addr as u32);
    d.write32(0x14, (addr >> 32) as u32);
    d.write32(0x04, cmd | 0x2 | 0x4);
    let got = d.bar_mem(0)?;
    (got == addr).then_some(addr)
}

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn hex(b: &[u8]) -> alloc::string::String {
    let mut s = alloc::string::String::new();
    for x in b.iter().take(48) {
        s.push_str(&alloc::format!("{x:02x} "));
    }
    s
}

/// A HID-over-I2C device.
struct Device {
    bus: usize,
    addr: u8,
    input_len: usize,
    cmd_reg: u16,
    data_reg: u16,
    has_ids: bool,
    /// Multi-touch digitizers (touchpad in PTP mode, touch screen, pen).
    digis: Vec<Digitizer>,
    /// Relative mouse reports (touchpad still in mouse mode).
    pointers: Vec<Pointer>,
    buf: Vec<u8>,
    reports: u64,
    logged: u32,
    name: &'static str,
}

/// HID SET_REPORT (feature) over I2C.
fn set_feature(bus: &mut Bus, dev: &Device, id: u8, payload: &[u8]) -> Result<(), u32> {
    let c = dev.cmd_reg.to_le_bytes();
    let d = dev.data_reg.to_le_bytes();
    let mut m: Vec<u8> = vec![c[0], c[1], 0x30 | id.min(15), 0x03];
    if id >= 15 {
        m.push(id);
    }
    let len = (2 + 1 + payload.len()) as u16;
    m.extend_from_slice(&[d[0], d[1], len as u8, (len >> 8) as u8, id]);
    m.extend_from_slice(payload);
    bus.xfer(dev.addr, &m, &mut [], false)
}

/// Put a Precision Touchpad into multi-touch mode: Input Mode = 3, and
/// surface + button reporting on.
fn enable_ptp(bus: &mut Bus, dev: &Device, desc: &Desc) -> bool {
    let feats: Vec<&hidparse::Field> = desc.fields.iter().filter(|f| f.kind == 2).collect();
    let Some(mode) = feats.iter().find(|f| f.usage == touch::U_INPUT_MODE) else {
        ilog!("i2c :   no Input Mode feature; touchpad stays in mouse mode");
        return false;
    };
    let mut ok = true;
    let n = desc.report_bytes(mode.id, 2);
    let mut r = vec![0u8; n];
    hidparse::set(&mut r, mode, 3);
    if let Err(e) = set_feature(bus, dev, mode.id, &r) {
        ilog!("i2c :   setting multi-touch mode failed (abort {:#x})", e);
        ok = false;
    }
    // selective reporting (surface and buttons), when the pad has it
    if let Some(sw) = feats.iter().find(|f| f.usage == touch::U_SURFACE) {
        let n = desc.report_bytes(sw.id, 2);
        let mut r = vec![0u8; n];
        for f in feats.iter().filter(|f| f.id == sw.id && (f.usage == touch::U_SURFACE || f.usage == touch::U_BUTTON_SWITCH)) {
            hidparse::set(&mut r, f, 1);
        }
        let _ = set_feature(bus, dev, sw.id, &r);
    }
    ilog!("i2c :   multi-touch mode {}", if ok { "on (report {})" } else { "failed" }.replace("{}", &alloc::format!("{}", mode.id)));
    ok
}

/// Probe one address; set up a HID touch device found there.
fn probe(bus: &mut Bus, bi: usize, addr: u8, desc_reg: u16) -> Option<Device> {
    let mut d = [0u8; 30];
    if let Err(e) = bus.xfer(addr, &desc_reg.to_le_bytes(), &mut d, false) {
        if e != 0 && e & 0x7 == 0 {
            ilog!("i2c : {} {:#04x}: abort {:#x}", bus.name, addr, e);
        }
        return None;
    }
    let (len, ver) = (le16(&d, 0), le16(&d, 2));
    let (rd_len, rd_reg, input_len, cmd_reg, data_reg) = (le16(&d, 4) as usize, le16(&d, 6), le16(&d, 10) as usize, le16(&d, 16), le16(&d, 18));
    if len != 30 || ver != 0x0100 || rd_len == 0 || rd_len > 8192 || !(3..=1024).contains(&input_len) {
        ilog!("i2c : {} {:#04x} reg {:#06x}: answers, not a HID descriptor: {}", bus.name, addr, desc_reg, hex(&d));
        return None;
    }
    let (vid, pid) = (le16(&d, 20), le16(&d, 22));
    ilog!("i2c : {} {:#04x}: HID {:04x}:{:04x}, report descriptor {} bytes, input {} bytes", bus.name, addr, vid, pid, rd_len, input_len);
    let c = cmd_reg.to_le_bytes();
    // power on, reset, then clear the reset's zero-length report
    // SET_POWER(ON): [state, opcode 8]
    let _ = bus.xfer(addr, &[c[0], c[1], 0x00, 0x08], &mut [], false);
    apic::delay_ms(5);
    let _ = bus.xfer(addr, &[c[0], c[1], 0x00, 0x01], &mut [], false);
    apic::delay_ms(120);
    let mut junk = vec![0u8; input_len];
    let _ = bus.xfer(addr, &[], &mut junk, false);
    let mut rdesc = vec![0u8; rd_len];
    if let Err(e) = bus.xfer(addr, &rd_reg.to_le_bytes(), &mut rdesc, false) {
        ilog!("i2c :   report descriptor read failed (abort {:#x})", e);
        return None;
    }
    let desc = hidparse::parse(&rdesc);
    let mut dev = Device {
        bus: bi,
        addr,
        input_len,
        cmd_reg,
        data_reg,
        has_ids: desc.has_ids,
        digis: Digitizer::find(&desc),
        pointers: Pointer::parse_relative(&rdesc),
        buf: vec![0u8; input_len],
        reports: 0,
        logged: 0,
        name: "device",
    };
    for g in &dev.digis {
        ilog!("i2c :   {}", g.describe());
    }
    ilog!("i2c :   {} mouse report(s), {} fields", dev.pointers.len(), desc.fields.len());
    let pad = dev.digis.iter().any(|g| g.app == touch::APP_PAD);
    if pad {
        dev.name = "Touchpad";
        if enable_ptp(bus, &dev, &desc) {
            dev.pointers.clear(); // gestures come from the digitizer now
        } else {
            dev.digis.retain(|g| g.app != touch::APP_PAD);
        }
    } else if dev.digis.iter().any(|g| g.app == touch::APP_SCREEN) {
        dev.name = "Touch screen";
        dev.pointers.clear();
    } else if !dev.pointers.is_empty() {
        dev.name = "Touchpad";
    }
    if dev.digis.is_empty() && dev.pointers.is_empty() {
        ilog!("i2c :   nothing usable in it");
        return None;
    }
    Some(dev)
}

static PRESENT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Are there Intel LPSS serial-bus functions (so the touchpad thread should
/// run)?
pub fn present() -> bool {
    PRESENT.load(core::sync::atomic::Ordering::Relaxed)
}

/// Note candidate controllers (cheap; the real work is in [`touchpad_main`]).
pub fn init() {
    let all = pci::find_class(0x0c, 0x80);
    for d in &all {
        ilog!("i2c : serial-bus function {:02x}:{:02x}.{} {:04x}:{:04x}", d.bus, d.dev, d.func, d.vendor, d.device);
    }
    let any = all.iter().any(is_i2c_slot);
    if !any {
        ilog!("i2c : no Intel serial IO controllers");
    }
    PRESENT.store(any, core::sync::atomic::Ordering::Relaxed);
}

/// Kernel thread: find touchpads and touch screens, then poll them.
pub fn touchpad_main() {
    let mut buses: Vec<Bus> = Vec::new();
    for d in pci::find_class(0x0c, 0x80).iter().filter(|d| is_i2c_slot(d)) {
        match open_controller(d) {
            Some(b) => {
                ilog!("i2c : {}: DesignWare I2C ({:04x}), FIFO {}", b.name, d.device, b.fifo);
                buses.push(b);
            }
            None => ilog!("i2c : {:02x}:{:02x}.{} ({:04x}): not an I2C controller (or did not wake)", d.bus, d.dev, d.func, d.device),
        }
    }
    let mut devs: Vec<Device> = Vec::new();
    for bi in 0..buses.len() {
        for &(addr, reg) in &CANDIDATES {
            if devs.iter().any(|d| d.bus == bi && d.addr == addr) {
                continue;
            }
            if let Some(d) = probe(&mut buses[bi], bi, addr, reg) {
                devs.push(d);
            }
        }
    }
    let summary = if devs.is_empty() {
        alloc::format!("no I2C touch device found on {} controller(s)", buses.len())
    } else {
        devs.iter().map(|d| alloc::format!("{} at {:#04x}", d.name, d.addr)).collect::<Vec<_>>().join(", ")
    };
    ilog!("i2c : {}", summary);
    inputlog::set_touchpad(&summary);
    if devs.is_empty() {
        inputlog::notice("Touchpad not found", "Type cat home/input.log in Terminal and send a photo");
        return;
    }
    inputlog::notice("Touch input ready", &summary);
    let mut announced = false;
    loop {
        let now = apic::now_ms();
        for d in devs.iter_mut() {
            for g in d.digis.iter_mut() {
                g.tick(now);
            }
            let bus = &mut buses[d.bus];
            if bus.xfer(d.addr, &[], &mut d.buf, true).is_err() {
                continue;
            }
            let len = le16(&d.buf, 0) as usize;
            if len < 3 || len > d.input_len {
                continue; // no new report
            }
            d.reports += 1;
            if d.logged < 6 {
                d.logged += 1;
                ilog!("i2c : {:#04x} report: {}", d.addr, hex(&d.buf[..len]));
            }
            let report = &d.buf[2..len];
            let (id, data) = if d.has_ids { (report[0], &report[1..]) } else { (0, report) };
            for g in d.digis.iter_mut().filter(|g| g.wants(id)) {
                g.report(id, data, now);
            }
            for p in &d.pointers {
                p.report(report);
            }
        }
        if !announced && devs.iter().any(|d| d.reports > 0) {
            announced = true;
            ilog!("i2c : input reports are arriving");
        }
        sched::sleep_ms(4);
    }
}