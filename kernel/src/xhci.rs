//! xHCI (USB 3) host controller driver: enough to use USB keyboards, mice
//! and tablets, so QuartzOS works on PCs without PS/2.
//!
//! One kernel thread (`usb`) owns every controller. It takes the controller
//! from the firmware (BIOS handoff), resets it, sets up the command and event
//! rings, enumerates devices on the root ports (port reset, Enable Slot,
//! Address Device, descriptors, Configure Endpoint) and then polls the event
//! ring every scheduler tick for HID reports and plug/unplug events.
//!
//! Devices: hubs, HID keyboards and pointing devices, UVC cameras, and USB
//! mass storage (bulk-only transport with SCSI commands; see `usbstore` for
//! how other threads read and write those disks). Completion is polled (no
//! MSI), one event-ring segment and 255 TRBs per ring.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering};

use crate::usbhid::{Keyboard, Pointer};
use crate::{usbstore, uvc};
use crate::{apic, pci, pmm, sched, serial_println, vmm};

const TRBS: usize = 256;

// TRB types
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_DISABLE_SLOT: u32 = 10;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_EP: u32 = 12;
const TRB_EVALUATE_CTX: u32 = 13;
const TRB_RESET_EP: u32 = 14;
const TRB_SET_TR_DEQUEUE: u32 = 16;
const TRB_STOP_EP: u32 = 15;
const TRB_NOOP: u32 = 8;
const TRB_ISOCH: u32 = 17;
const EV_TRANSFER: u32 = 32;
const EV_CMD_COMPLETE: u32 = 33;
const EV_PORT_CHANGE: u32 = 34;

const CC_SUCCESS: u32 = 1;
const CC_SHORT_PACKET: u32 = 13;
const CC_STALL: u32 = 6;

// PORTSC
const PORT_CCS: u32 = 1 << 0;
const PORT_PED: u32 = 1 << 1;
const PORT_PR: u32 = 1 << 4;
const PORT_PRC: u32 = 1 << 21;
const PORT_CHANGES: u32 = 0x00fe_0000; // CSC..CEC, write 1 to clear

fn frame() -> Option<(u64, u64)> {
    let p = pmm::alloc_frame()?;
    let v = vmm::phys_to_virt(p);
    unsafe { core::ptr::write_bytes(v as *mut u8, 0, 4096) };
    Some((p, v))
}

fn rd32(a: u64) -> u32 {
    unsafe { core::ptr::read_volatile(a as *const u32) }
}
fn wr32(a: u64, v: u32) {
    unsafe { core::ptr::write_volatile(a as *mut u32, v) }
}
fn wr64(a: u64, v: u64) {
    wr32(a, v as u32);
    wr32(a + 4, (v >> 32) as u32);
}

/// Wait until `f` holds or `ms` pass, yielding the CPU between checks.
fn wait_until(ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let t0 = apic::now_ms();
    loop {
        if f() {
            return true;
        }
        if apic::now_ms().saturating_sub(t0) > ms {
            return f();
        }
        sched::yield_now();
    }
}

/// A transfer or command ring: one 4 KiB frame of TRBs ending in a Link TRB.
struct Ring {
    phys: u64,
    virt: u64,
    idx: usize,
    cycle: bool,
}

impl Ring {
    fn new() -> Option<Ring> {
        let (phys, virt) = frame()?;
        let link = virt + ((TRBS - 1) * 16) as u64;
        unsafe {
            core::ptr::write_volatile(link as *mut u64, phys);
            core::ptr::write_volatile((link + 12) as *mut u32, TRB_LINK << 10 | 1 << 1); // toggle cycle
        }
        Some(Ring { phys, virt, idx: 0, cycle: true })
    }

    /// Enqueue a TRB; returns its physical address.
    fn push(&mut self, param: u64, status: u32, control: u32) -> u64 {
        let at = self.virt + (self.idx * 16) as u64;
        let phys = self.phys + (self.idx * 16) as u64;
        unsafe {
            core::ptr::write_volatile(at as *mut u64, param);
            core::ptr::write_volatile((at + 8) as *mut u32, status);
            fence(Ordering::SeqCst);
            core::ptr::write_volatile((at + 12) as *mut u32, control | self.cycle as u32);
        }
        self.idx += 1;
        if self.idx == TRBS - 1 {
            let link = self.virt + ((TRBS - 1) * 16) as u64 + 12;
            unsafe { core::ptr::write_volatile(link as *mut u32, TRB_LINK << 10 | 1 << 1 | self.cycle as u32) };
            self.idx = 0;
            self.cycle = !self.cycle;
        }
        phys
    }

    /// Free slots before the link TRB.
    fn room(&self) -> usize {
        TRBS - 1 - self.idx
    }

    /// Fill up to the link TRB with No-Ops so a multi-TRB TD never spans it.
    fn pad_for(&mut self, n: usize) {
        if self.room() < n {
            while self.idx != 0 {
                self.push(0, 0, TRB_NOOP << 10);
            }
        }
    }

    /// Dequeue pointer for Set TR Dequeue (next TRB to be used).
    fn dequeue(&self) -> u64 {
        self.phys + (self.idx * 16) as u64 | self.cycle as u64
    }

    fn free(&self) {
        pmm::free_frame(self.phys);
    }
}

#[derive(Clone, Copy)]
struct Event {
    param: u64,
    status: u32,
    control: u32,
}

impl Event {
    fn kind(&self) -> u32 {
        (self.control >> 10) & 0x3f
    }
    fn code(&self) -> u32 {
        self.status >> 24
    }
    fn slot(&self) -> u8 {
        (self.control >> 24) as u8
    }
    fn ep(&self) -> u8 {
        ((self.control >> 16) & 0x1f) as u8
    }
}

enum HidKind {
    Keyboard(Keyboard),
    Pointer(Pointer),
}

struct HidEp {
    dci: u8,
    ring: Ring,
    buf: (u64, u64),
    maxp: u16,
    kind: HidKind,
}

/// A transfer descriptor queued on the camera's streaming endpoint.
struct CamTd {
    /// physical TRB addresses (one per 4 KiB buffer frame)
    trbs: Vec<u64>,
    frames: Vec<(u64, u64)>,
}

struct CamStream {
    dci: u8,
    alt: u8,
    isoch: bool,
    ring: Ring,
    tds: alloc::collections::VecDeque<CamTd>,
    /// bulk: bytes of one UVC payload collected over several TDs
    partial: Vec<u8>,
    max_payload: usize,
    /// bytes per isochronous service interval
    esit: usize,
    asm: uvc::Assembler,
    started_ms: u64,
}

struct CamDev {
    cam: uvc::Camera,
    speed: u32,
    stream: Option<CamStream>,
}

/// A USB mass-storage device (bulk-only transport, SCSI commands).
struct Msc {
    iface: u8,
    in_dci: u8,
    out_dci: u8,
    /// endpoint addresses (IN has bit 7 set)
    in_ep: u8,
    out_ep: u8,
    in_ring: Ring,
    out_ring: Ring,
    /// physically contiguous data buffer (MSC_FRAMES pages)
    buf: (u64, u64),
    /// command block and status (CBW at 0, CSW at 512)
    cbw: (u64, u64),
    tag: u32,
    /// `usbstore` disk id (0 until the disk answered READ CAPACITY)
    id: u32,
    block: u32,
}

/// USB network adapters: a phone sharing its connection (USB tethering)
/// or a USB Ethernet dongle. RNDIS (most Android phones), CDC-ECM and
/// CDC-NCM (newer Android, many dongles).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NetKind {
    Rndis,
    Ecm,
    Ncm,
    /// Apple's iPhone/iPad tethering protocol (Linux ipheth).
    Ipheth,
}

struct UsbNet {
    kind: NetKind,
    in_dci: u8,
    out_dci: u8,
    in_ring: Ring,
    out_ring: Ring,
    /// receive buffers queued on the IN ring: (TRB address, page)
    rx_q: alloc::collections::VecDeque<(u64, (u64, u64))>,
    tx_bufs: Vec<(u64, u64)>,
    tx_next: usize,
    tx_inflight: usize,
    maxp: u16,
    iface: usize,
    seq: u16,
}

struct NetDesc {
    kind: NetKind,
    ctrl: u8,
    data: u8,
    alt: u8,
    inp: (u8, u16),
    out: (u8, u16),
    mac_idx: u8,
}

/// Find a USB network function in a configuration descriptor.
fn parse_usbnet(cfg: &[u8]) -> Option<NetDesc> {
    let mut found: Option<(NetKind, u8)> = None;
    let mut mac_idx = 0u8;
    let mut cur: (u8, u8, u8, u8, u8) = (0, 0, 0, 0, 0); // num, alt, class, sub, proto
    let (mut inp, mut out, mut data, mut alt) = (None, None, 0u8, 0u8);
    let mut i = 0;
    while i + 2 <= cfg.len() {
        let len = cfg[i] as usize;
        if len < 2 || i + len > cfg.len() {
            break;
        }
        let d = &cfg[i..i + len];
        match d[1] {
            4 if len >= 9 => {
                if inp.is_some() && out.is_some() {
                    break;
                }
                cur = (d[2], d[3], d[5], d[6], d[7]);
                inp = None;
                out = None;
                if found.is_none() {
                    let k = match (d[5], d[6], d[7]) {
                        (0xe0, 1, 3) | (2, 2, 0xff) | (0xef, 4, 1) => Some(NetKind::Rndis),
                        (2, 6, _) => Some(NetKind::Ecm),
                        (2, 0x0d, _) => Some(NetKind::Ncm),
                        (0xff, 0xfd, 1) => Some(NetKind::Ipheth),
                        _ => None,
                    };
                    if let Some(k) = k {
                        found = Some((k, d[2]));
                    }
                }
            }
            0x24 if len >= 4 && d[2] == 0x0f && found.is_some() => mac_idx = d[3],
            5 if len >= 7 && found.is_some() && (cur.2 == 0x0a || (cur.2, cur.3) == (0xff, 0xfd)) && d[3] & 3 == 2 => {
                let mp = u16::from_le_bytes([d[4], d[5]]) & 0x7ff;
                data = cur.0;
                alt = cur.1;
                if d[2] & 0x80 != 0 {
                    inp.get_or_insert((d[2], mp));
                } else {
                    out.get_or_insert((d[2], mp));
                }
            }
            _ => {}
        }
        i += len;
    }
    let (kind, ctrl) = found?;
    Some(NetDesc { kind, ctrl, data, alt, inp: inp?, out: out?, mac_idx })
}

fn le32b(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn le16b(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

/// Pages in a mass-storage data buffer (128 KiB; commands use up to 120 KiB).
const MSC_FRAMES: usize = 32;

/// The bulk-only mass-storage interface in a configuration descriptor:
/// (interface, (IN address, max packet), (OUT address, max packet)).
fn parse_msc(cfg: &[u8]) -> Option<(u8, (u8, u16), (u8, u16))> {
    let (mut cur, mut inp, mut out) = (None, None, None);
    let mut i = 0;
    while i + 2 <= cfg.len() {
        let len = cfg[i] as usize;
        if len < 2 || i + len > cfg.len() {
            break;
        }
        let d = &cfg[i..i + len];
        match d[1] {
            4 if len >= 9 => {
                if cur.is_some() && inp.is_some() && out.is_some() {
                    break;
                }
                cur = (d[5] == 8 && d[6] == 6 && d[7] == 0x50).then_some(d[2]);
                inp = None;
                out = None;
            }
            5 if len >= 7 && cur.is_some() && d[3] & 3 == 2 => {
                let mp = u16::from_le_bytes([d[4], d[5]]) & 0x7ff;
                if d[2] & 0x80 != 0 {
                    inp.get_or_insert((d[2], mp));
                } else {
                    out.get_or_insert((d[2], mp));
                }
            }
            _ => {}
        }
        i += len;
    }
    Some((cur?, inp?, out?))
}

struct Hub {
    ports: u8,
    superspeed: bool,
    multi_tt: bool,
    next_poll: u64,
}

struct Device {
    slot: u8,
    /// root hub port the device is (ultimately) attached to
    port: u8,
    /// USB 3 route string: hub port per tier below the root port
    route: u32,
    /// tier below the root port (0 = on a root port)
    depth: u8,
    speed: u32,
    /// (hub slot, hub port) of the transaction translator for low/full-speed
    /// devices behind a high-speed hub
    tt: Option<(u8, u8)>,
    hub: Option<Hub>,
    cam: Option<CamDev>,
    ep0: Ring,
    in_ctx: (u64, u64),
    out_ctx: u64,
    data: (u64, u64),
    hid: Vec<HidEp>,
    msc: Option<Msc>,
    net: Option<UsbNet>,
    name: String,
}

struct Xhci {
    name: String,
    base: u64,
    op: u64,
    rt: u64,
    db: u64,
    ports: u8,
    slots: u8,
    ctx: u64, // context size (32 or 64)
    ac64: bool,
    dcbaa: u64,
    cmd: Ring,
    ev_phys: u64,
    ev_virt: u64,
    ev_idx: usize,
    ev_cycle: bool,
    usb3: Vec<(u8, u8)>, // (first port, count) of USB 3 ports
    devices: Vec<Device>,
    /// Ports reported by Port Status Change events while busy.
    port_events: Vec<u8>,
}

impl Xhci {
    fn portsc(&self, port: u8) -> u64 {
        self.op + 0x400 + 0x10 * (port as u64 - 1)
    }

    fn doorbell(&self, slot: u8, target: u32) {
        fence(Ordering::SeqCst);
        wr32(self.db + 4 * slot as u64, target);
    }

    fn is_usb3(&self, port: u8) -> bool {
        self.usb3.iter().any(|&(first, n)| port >= first && port < first.saturating_add(n))
    }

    fn next_event(&mut self) -> Option<Event> {
        let at = self.ev_virt + (self.ev_idx * 16) as u64;
        let control = rd32(at + 12);
        if (control & 1 != 0) != self.ev_cycle {
            return None;
        }
        fence(Ordering::SeqCst);
        let e = Event { param: unsafe { core::ptr::read_volatile(at as *const u64) }, status: rd32(at + 8), control };
        self.ev_idx += 1;
        if self.ev_idx == TRBS {
            self.ev_idx = 0;
            self.ev_cycle = !self.ev_cycle;
        }
        // advance the dequeue pointer and clear Event Handler Busy
        wr64(self.rt + 0x20 + 0x18, (self.ev_phys + (self.ev_idx * 16) as u64) | 1 << 3);
        Some(e)
    }

    /// Handle events that are not what a synchronous wait is looking for.
    fn dispatch(&mut self, e: Event) {
        match e.kind() {
            EV_TRANSFER => self.hid_event(e),
            EV_PORT_CHANGE => {
                let port = (e.param >> 24) as u8;
                if !self.port_events.contains(&port) {
                    self.port_events.push(port);
                }
            }
            _ => {}
        }
    }

    /// Wait for an event matching `want`, dispatching everything else.
    fn wait_event(&mut self, ms: u64, want: impl Fn(&Event) -> bool) -> Option<Event> {
        let t0 = apic::now_ms();
        loop {
            while let Some(e) = self.next_event() {
                if want(&e) {
                    return Some(e);
                }
                self.dispatch(e);
            }
            if apic::now_ms().saturating_sub(t0) > ms {
                return None;
            }
            sched::yield_now();
        }
    }

    fn command(&mut self, param: u64, control: u32) -> Result<Event, String> {
        let trb = self.cmd.push(param, 0, control);
        self.doorbell(0, 0);
        let e = self.wait_event(2000, |e| e.kind() == EV_CMD_COMPLETE && e.param == trb).ok_or("command timed out")?;
        if e.code() != CC_SUCCESS {
            return Err(format!("command {} failed with code {}", (control >> 10) & 0x3f, e.code()));
        }
        Ok(e)
    }

    // -------------------------------------------------------- control

    fn control(&mut self, di: usize, req_type: u8, req: u8, value: u16, index: u16, len: u16) -> Result<usize, String> {
        let dev = &mut self.devices[di];
        let setup = req_type as u64 | (req as u64) << 8 | (value as u64) << 16 | (index as u64) << 32 | (len as u64) << 48;
        let input = req_type & 0x80 != 0;
        let trt = if len == 0 { 0 } else if input { 3 } else { 2 };
        // an error in the setup or data stage is reported on that TRB
        let setup_trb = dev.ep0.push(setup, 8, TRB_SETUP << 10 | 1 << 6 | trt << 16);
        let mut data_trb = u64::MAX;
        if len > 0 {
            data_trb = dev.ep0.push(dev.data.0, len as u32, TRB_DATA << 10 | (input as u32) << 16);
        }
        let status_in = len == 0 || !input;
        let trb = dev.ep0.push(0, 0, TRB_STATUS << 10 | 1 << 5 | (status_in as u32) << 16);
        let slot = dev.slot;
        self.doorbell(slot, 1);
        let e = self
            .wait_event(1000, |e| e.kind() == EV_TRANSFER && e.slot() == slot && e.ep() == 1 && (e.param == trb || e.param == setup_trb || e.param == data_trb))
            .ok_or("control transfer timed out")?;
        match e.code() {
            CC_SUCCESS | CC_SHORT_PACKET => Ok(len as usize),
            CC_STALL => {
                self.recover_ep0(di)?;
                Err(String::from("request stalled"))
            }
            c => Err(format!("control transfer failed with code {c}")),
        }
    }

    /// After a STALL: reset EP0 and move its dequeue pointer past the
    /// failed TRBs.
    fn recover_ep0(&mut self, di: usize) -> Result<(), String> {
        let slot = self.devices[di].slot as u32;
        self.command(0, TRB_RESET_EP << 10 | 1 << 16 | slot << 24)?;
        let deq = self.devices[di].ep0.dequeue();
        self.command(deq, TRB_SET_TR_DEQUEUE << 10 | 1 << 16 | slot << 24)?;
        Ok(())
    }

    fn data(&self, di: usize, len: usize) -> Vec<u8> {
        let v = self.devices[di].data.1;
        let mut out = vec![0u8; len.min(4096)];
        unsafe { core::ptr::copy_nonoverlapping(v as *const u8, out.as_mut_ptr(), out.len()) };
        out
    }

    fn get_descriptor(&mut self, di: usize, ty: u8, index: u8, iface: u16, len: u16, req_type: u8) -> Result<Vec<u8>, String> {
        self.control(di, req_type, 6, (ty as u16) << 8 | index as u16, iface, len)?;
        Ok(self.data(di, len as usize))
    }

    // ---------------------------------------------------------- setup

    fn new(dev: &pci::Device, n: usize) -> Result<Xhci, String> {
        let bar = dev.bar_mem(0).ok_or("no MMIO BAR")?;
        dev.enable_mmio_dma();
        // Intel chipsets with both EHCI and xHCI: route every switchable
        // port to the xHCI controller.
        if dev.vendor == 0x8086 {
            let usb3 = dev.read32(0xdc);
            dev.write32(0xd8, usb3);
            let usb2 = dev.read32(0xd4);
            dev.write32(0xd0, usb2);
        }
        let mut base = vmm::map_mmio(bar, 0x1_0000);
        let caplen = rd32(base) & 0xff;
        let hcs1 = rd32(base + 4);
        let hcs2 = rd32(base + 8);
        let hcc1 = rd32(base + 0x10);
        let dboff = (rd32(base + 0x14) & !3) as u64;
        let rtsoff = (rd32(base + 0x18) & !0x1f) as u64;
        let slots = (hcs1 & 0xff).min(255) as u8;
        let ports = (hcs1 >> 24) as u8;
        let need = (dboff + 4 * 256).max(rtsoff + 0x40).max(caplen as u64 + 0x400 + 0x10 * ports as u64);
        if need > 0x1_0000 {
            base = vmm::map_mmio(bar, need);
        }
        let op = base + caplen as u64;
        let mut x = Xhci {
            name: format!("xhci{n}"),
            base,
            op,
            rt: base + rtsoff,
            db: base + dboff,
            ports,
            slots,
            ctx: if hcc1 & 4 != 0 { 64 } else { 32 },
            ac64: hcc1 & 1 != 0,
            dcbaa: 0,
            cmd: Ring::new().ok_or("out of memory")?,
            ev_phys: 0,
            ev_virt: 0,
            ev_idx: 0,
            ev_cycle: true,
            usb3: Vec::new(),
            devices: Vec::new(),
            port_events: Vec::new(),
        };

        // Extended capabilities: firmware handoff, port protocols.
        let mut xecp = ((hcc1 >> 16) & 0xffff) as u64 * 4;
        while xecp != 0 {
            let cap = base + xecp;
            let v = rd32(cap);
            match v & 0xff {
                1 => {
                    // USB legacy support: ask the firmware to let go
                    unsafe { core::ptr::write_volatile((cap + 3) as *mut u8, 1) };
                    let ok = wait_until(1000, || rd32(cap) & (1 << 16) == 0);
                    if !ok {
                        serial_println!("usb : {}: firmware did not release the controller; taking it anyway", x.name);
                        unsafe { core::ptr::write_volatile((cap + 2) as *mut u8, 0) };
                    }
                    // disable SMIs, clear their status
                    wr32(cap + 4, 0xe000_0000);
                }
                2 => {
                    let major = v >> 24;
                    let ports = rd32(cap + 8);
                    if major == 3 {
                        x.usb3.push(((ports & 0xff) as u8, ((ports >> 8) & 0xff) as u8));
                    }
                }
                _ => {}
            }
            let next = ((v >> 8) & 0xff) as u64;
            xecp = if next == 0 { 0 } else { xecp + next * 4 };
        }

        // Stop and reset.
        wr32(op, rd32(op) & !1);
        if !wait_until(500, || rd32(op + 4) & 1 != 0) {
            return Err("controller would not halt".into());
        }
        wr32(op, 1 << 1);
        if !wait_until(1000, || rd32(op) & (1 << 1) == 0 && rd32(op + 4) & (1 << 11) == 0) {
            return Err("controller reset timed out".into());
        }

        wr32(op + 0x38, slots as u32);
        let (dcbaa_p, dcbaa_v) = frame().ok_or("out of memory")?;
        x.dcbaa = dcbaa_v;
        let scratch = ((hcs2 >> 21) & 0x1f) << 5 | (hcs2 >> 27) & 0x1f;
        if scratch > 0 {
            let (arr_p, arr_v) = frame().ok_or("out of memory")?;
            for i in 0..scratch.min(512) as u64 {
                let (p, _) = frame().ok_or("out of memory")?;
                unsafe { core::ptr::write_volatile((arr_v + i * 8) as *mut u64, p) };
            }
            unsafe { core::ptr::write_volatile(dcbaa_v as *mut u64, arr_p) };
        }
        wr64(op + 0x30, dcbaa_p);
        wr64(op + 0x18, x.cmd.phys | 1);

        // Event ring: one segment, one ERST entry.
        let (ev_p, ev_v) = frame().ok_or("out of memory")?;
        let (erst_p, erst_v) = frame().ok_or("out of memory")?;
        unsafe {
            core::ptr::write_volatile(erst_v as *mut u64, ev_p);
            core::ptr::write_volatile((erst_v + 8) as *mut u32, TRBS as u32);
        }
        x.ev_phys = ev_p;
        x.ev_virt = ev_v;
        let ir = x.rt + 0x20;
        wr32(ir + 8, 1);
        wr64(ir + 0x18, ev_p);
        wr64(ir + 0x10, erst_p);
        if !x.ac64 && [dcbaa_p, ev_p, erst_p, x.cmd.phys].iter().any(|&p| p >> 32 != 0) {
            return Err("controller needs memory below 4 GiB".into());
        }

        wr32(op, 1); // run
        if !wait_until(500, || rd32(op + 4) & 1 == 0) {
            return Err("controller would not start".into());
        }
        serial_println!(
            "usb : {} at {bar:#x}: {} ports ({} USB 3), {} slots, {}-byte contexts{}",
            x.name,
            ports,
            x.usb3.iter().map(|p| p.1 as u32).sum::<u32>(),
            slots,
            x.ctx,
            if scratch > 0 { format!(", {scratch} scratchpad pages") } else { String::new() }
        );
        Ok(x)
    }

    /// Reset a port if needed; returns its speed once enabled.
    fn reset_port(&mut self, port: u8) -> Option<u32> {
        let reg = self.portsc(port);
        let sc = rd32(reg);
        if sc & PORT_CCS == 0 {
            return None;
        }
        if sc & PORT_PED == 0 || !self.is_usb3(port) {
            wr32(reg, (sc & !(PORT_PED | PORT_CHANGES)) | PORT_PR);
            if !wait_until(500, || rd32(reg) & PORT_PRC != 0) {
                serial_println!("usb : {}: port {port}: reset timed out", self.name);
                return None;
            }
            let sc = rd32(reg);
            wr32(reg, (sc & !(PORT_PED | PORT_CHANGES)) | PORT_PRC);
            wait_until(100, || rd32(reg) & PORT_PED != 0);
        }
        let sc = rd32(reg);
        // clear the remaining change bits
        wr32(reg, (sc & !PORT_PED) | (sc & PORT_CHANGES));
        (sc & PORT_PED != 0).then_some((sc >> 10) & 0xf)
    }

    fn in_slot(&self, di: usize) -> u64 {
        self.devices[di].in_ctx.1 + self.ctx
    }
    fn in_ep(&self, di: usize, dci: u8) -> u64 {
        self.devices[di].in_ctx.1 + self.ctx * (1 + dci as u64)
    }

    fn attach(&mut self, port: u8) -> Result<(), String> {
        if self.devices.iter().any(|d| d.port == port && d.depth == 0) {
            return Ok(());
        }
        // Debounce, then reset.
        sched::sleep_ms(100);
        let speed = self.reset_port(port).ok_or("port did not enable")?;
        sched::sleep_ms(20);
        self.enumerate(port, 0, 0, speed, None)
    }

    /// Give a newly reset device a slot and an address, then configure it.
    fn enumerate(&mut self, root: u8, route: u32, depth: u8, speed: u32, tt: Option<(u8, u8)>) -> Result<(), String> {
        let e = self.command(0, TRB_ENABLE_SLOT << 10)?;
        let slot = e.slot();
        if slot == 0 || slot > self.slots {
            return Err("no device slot".into());
        }
        let (in_p, in_v) = frame().ok_or("out of memory")?;
        let (out_p, _) = frame().ok_or("out of memory")?;
        let data = frame().ok_or("out of memory")?;
        let ep0 = Ring::new().ok_or("out of memory")?;
        unsafe { core::ptr::write_volatile((self.dcbaa + 8 * slot as u64) as *mut u64, out_p) };
        let speed_name = match speed {
            1 => "full speed",
            2 => "low speed",
            3 => "high speed",
            4 => "SuperSpeed",
            _ => "unknown speed",
        };
        self.devices.push(Device {
            slot,
            port: root,
            route,
            depth,
            speed,
            tt,
            hub: None,
            cam: None,
            ep0,
            in_ctx: (in_p, in_v),
            out_ctx: out_p,
            data,
            hid: Vec::new(),
            msc: None,
            net: None,
            name: String::new(),
        });
        let di = self.devices.len() - 1;
        let r = self.setup_device(di, root, speed);
        let place = if depth == 0 { format!("port {root}") } else { format!("port {root}, hub route {route:#x}") };
        match r {
            Ok(()) => {
                serial_println!("usb : {}: {place} ({speed_name}): {}", self.name, self.devices[di].name);
                Ok(())
            }
            Err(e) => {
                self.detach_index(di);
                Err(e)
            }
        }
    }

    /// Slot context dwords 0-2 for device `di`, with `entries` contexts.
    fn write_slot(&self, di: usize, entries: u32) {
        let d = &self.devices[di];
        let sc = self.in_slot(di);
        let (is_hub, ports, mtt) = match &d.hub {
            Some(h) => (1u32, h.ports as u32, h.multi_tt as u32),
            None => (0, 0, 0),
        };
        wr32(sc, (d.route & 0xf_ffff) | d.speed << 20 | mtt << 25 | is_hub << 26 | entries << 27);
        wr32(sc + 4, (d.port as u32) << 16 | ports << 24);
        let (tts, ttp) = d.tt.unwrap_or((0, 0));
        wr32(sc + 8, tts as u32 | (ttp as u32) << 8);
    }

    fn setup_device(&mut self, di: usize, port: u8, speed: u32) -> Result<(), String> {
        let slot = self.devices[di].slot;
        let mut mps: u32 = match speed {
            2 | 1 => 8,
            3 => 64,
            _ => 512,
        };
        // Address Device with slot + EP0 contexts.
        let ep0_deq = self.devices[di].ep0.phys | 1;
        let write_ep0 = |x: &Xhci, mps: u32| {
            let ep = x.in_ep(di, 1);
            unsafe {
                core::ptr::write_bytes(ep as *mut u8, 0, x.ctx as usize);
                wr32(ep + 4, 3 << 1 | 4 << 3 | mps << 16); // CErr 3, control
                wr64(ep + 8, ep0_deq);
                wr32(ep + 16, 8); // average TRB length
            }
        };
        let ic = self.devices[di].in_ctx.1;
        unsafe { core::ptr::write_bytes(ic as *mut u8, 0, 4096) };
        wr32(ic + 4, 0b11); // add slot + EP0
        let _ = port;
        self.write_slot(di, 1);
        write_ep0(self, mps);
        self.command(self.devices[di].in_ctx.0, TRB_ADDRESS_DEVICE << 10 | (slot as u32) << 24)?;
        sched::sleep_ms(10);

        // Device descriptor; fix EP0's packet size if it differs.
        let d8 = self.get_descriptor(di, 1, 0, 0, 8, 0x80)?;
        let real = if speed >= 4 { 1u32 << d8[7].min(9) } else { d8[7] as u32 };
        if real != mps && real >= 8 {
            mps = real;
            unsafe { core::ptr::write_bytes(ic as *mut u8, 0, 4096) };
            wr32(ic + 4, 0b10);
            write_ep0(self, mps);
            self.command(self.devices[di].in_ctx.0, TRB_EVALUATE_CTX << 10 | (slot as u32) << 24)?;
        }
        let dd = self.get_descriptor(di, 1, 0, 0, 18, 0x80)?;
        let (vid, pid) = (u16::from_le_bytes([dd[8], dd[9]]), u16::from_le_bytes([dd[10], dd[11]]));
        let product = if dd[15] != 0 { self.string(di, dd[15]) } else { None };

        // Configuration 1.
        let c9 = self.get_descriptor(di, 2, 0, 0, 9, 0x80)?;
        let total = u16::from_le_bytes([c9[2], c9[3]]).min(4096);
        let mut cfg = self.get_descriptor(di, 2, 0, 0, total, 0x80)?;
        // iPhones and iPads put USB tethering in a later configuration
        if vid == 0x05ac && dd[17] > 1 {
            for idx in 1..dd[17].min(8) {
                let Ok(h) = self.get_descriptor(di, 2, idx, 0, 9, 0x80) else { continue };
                let t = u16::from_le_bytes([h[2], h[3]]).min(4096);
                let Ok(c) = self.get_descriptor(di, 2, idx, 0, t, 0x80) else { continue };
                if parse_usbnet(&c).is_some_and(|n| n.kind == NetKind::Ipheth) {
                    serial_println!("usb : {}: Apple device: tethering in configuration {}", self.name, c[5]);
                    cfg = c;
                    break;
                }
            }
        }
        let config_value = cfg[5];
        if dd[4] == 9 {
            return self.setup_hub(di, config_value, product.unwrap_or_else(|| format!("hub {vid:04x}:{pid:04x}")));
        }

        // HID interfaces with an interrupt IN endpoint.
        struct Iface {
            num: u8,
            sub: u8,
            proto: u8,
            report_len: u16,
            ep: Option<(u8, u16, u8)>,
        }
        let mut ifaces: Vec<Iface> = Vec::new();
        let mut cur: Option<usize> = None;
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
                    if d[3] == 0 && d[5] == 3 {
                        ifaces.push(Iface { num: d[2], sub: d[6], proto: d[7], report_len: 0, ep: None });
                        cur = Some(ifaces.len() - 1);
                    }
                }
                0x21 if len >= 9 => {
                    if let Some(c) = cur {
                        ifaces[c].report_len = u16::from_le_bytes([d[7], d[8]]);
                    }
                }
                5 if len >= 7 => {
                    if let Some(c) = cur {
                        if d[2] & 0x80 != 0 && d[3] & 3 == 3 && ifaces[c].ep.is_none() {
                            ifaces[c].ep = Some((d[2] & 0x0f, u16::from_le_bytes([d[4], d[5]]) & 0x7ff, d[6]));
                        }
                    }
                }
                _ => {}
            }
            i += len;
        }

        // Decide what each interface is.
        let mut hid: Vec<(u8, u8, u16, u8, HidKind)> = Vec::new(); // iface, dci, maxp, interval, kind
        for f in &ifaces {
            let Some((epn, maxp, binterval)) = f.ep else { continue };
            let kind = if f.sub == 1 && f.proto == 1 {
                Some(HidKind::Keyboard(Keyboard::default()))
            } else {
                let mut ptr = None;
                if f.report_len > 0 {
                    if let Ok(rd) = self.get_descriptor(di, 0x22, 0, f.num as u16, f.report_len.min(4096), 0x81) {
                        ptr = Pointer::parse(&rd);
                    }
                }
                if ptr.is_none() && f.sub == 1 && f.proto == 2 {
                    ptr = Some(Pointer::boot_mouse());
                }
                ptr.map(HidKind::Pointer)
            };
            let Some(kind) = kind else { continue };
            let interval = if speed >= 3 {
                (binterval.clamp(1, 16) - 1) as u32
            } else {
                // frames (ms) -> 2^n microframes
                let mut n = 3;
                while n < 10 && (1u32 << (n + 1)) <= binterval as u32 * 8 {
                    n += 1;
                }
                n
            };
            hid.push((f.num, epn * 2 + 1, maxp.max(1), interval as u8, kind));
        }
        if hid.is_empty() {
            if let Some(nd) = parse_usbnet(&cfg) {
                let what = product.clone().unwrap_or_else(|| format!("network {vid:04x}:{pid:04x}"));
                return self.setup_net(di, config_value, nd, what);
            }
            if let Some(m) = parse_msc(&cfg) {
                let what = product.clone().unwrap_or_else(|| format!("storage {vid:04x}:{pid:04x}"));
                return self.setup_msc(di, config_value, m, what);
            }
            if let Some(cam) = uvc::parse(&cfg) {
                self.control(di, 0x00, 9, config_value as u16, 0, 0)?;
                let what = product.clone().unwrap_or_else(|| format!("camera {vid:04x}:{pid:04x}"));
                serial_println!("usb : {}: camera: {}", self.name, cam.summary());
                *uvc::NAME.lock() = what.clone();
                uvc::PRESENT.store(true, Ordering::Release);
                self.devices[di].name = format!("{what} [camera]");
                self.devices[di].cam = Some(CamDev { cam, speed, stream: None });
                return Ok(());
            }
            let what = product.clone().unwrap_or_else(|| format!("device {vid:04x}:{pid:04x}"));
            self.devices[di].name = format!("{what} (no keyboard or pointer interface; not used)");
            return Ok(());
        }

        // Configure the endpoints.
        unsafe { core::ptr::write_bytes(ic as *mut u8, 0, 4096) };
        let max_dci = hid.iter().map(|h| h.1).max().unwrap_or(1);
        let mut add = 1u32;
        for h in &hid {
            add |= 1 << h.1;
        }
        wr32(ic + 4, add);
        self.write_slot(di, max_dci as u32);
        let mut eps = Vec::new();
        for (num, dci, maxp, interval, kind) in hid {
            let ring = Ring::new().ok_or("out of memory")?;
            let buf = frame().ok_or("out of memory")?;
            let ep = self.in_ep(di, dci);
            wr32(ep, (interval as u32) << 16);
            wr32(ep + 4, 3 << 1 | 7 << 3 | (maxp as u32) << 16); // interrupt IN
            wr64(ep + 8, ring.phys | 1);
            wr32(ep + 16, maxp as u32 | (maxp as u32) << 16);
            eps.push((num, HidEp { dci, ring, buf, maxp, kind }));
        }
        let cfg_r = self.command(self.devices[di].in_ctx.0, TRB_CONFIGURE_EP << 10 | (slot as u32) << 24);
        if let Err(e) = cfg_r {
            for (_, h) in &eps {
                h.ring.free();
                pmm::free_frame(h.buf.0);
            }
            return Err(e);
        }
        self.control(di, 0x00, 9, config_value as u16, 0, 0)?;
        let mut kinds = Vec::new();
        for (num, h) in &eps {
            match h.kind {
                HidKind::Keyboard(_) => {
                    let _ = self.control(di, 0x21, 0x0b, 0, *num as u16, 0); // boot protocol
                    let _ = self.control(di, 0x21, 0x0a, 0, *num as u16, 0); // report only on change
                    kinds.push("keyboard");
                }
                HidKind::Pointer(p) => kinds.push(if p.is_absolute() { "tablet" } else { "mouse" }),
            }
        }
        let what = product.unwrap_or_else(|| format!("device {vid:04x}:{pid:04x}"));
        self.devices[di].name = format!("{what} [{}]", kinds.join(", "));
        for (_, h) in eps {
            self.devices[di].hid.push(h);
        }
        for k in 0..self.devices[di].hid.len() {
            self.queue_in(di, k);
        }
        Ok(())
    }

    fn string(&mut self, di: usize, index: u8) -> Option<String> {
        let langs = self.get_descriptor(di, 3, 0, 0, 4, 0x80).ok()?;
        let lang = if langs[0] >= 4 { u16::from_le_bytes([langs[2], langs[3]]) } else { 0x0409 };
        let head = self.get_descriptor(di, 3, index, lang, 2, 0x80).ok()?;
        let n = (head[0] as u16).max(2);
        let s = self.get_descriptor(di, 3, index, lang, n, 0x80).ok()?;
        let units: Vec<u16> = s[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let text: String = char::decode_utf16(units).map(|c| c.unwrap_or('?')).filter(|c| !c.is_control()).collect();
        let t = String::from(text.trim());
        (!t.is_empty()).then_some(t)
    }

    // -------------------------------------------------------------- hubs

    fn setup_hub(&mut self, di: usize, config_value: u8, what: String) -> Result<(), String> {
        let superspeed = self.devices[di].speed >= 4;
        self.control(di, 0x00, 9, config_value as u16, 0, 0)?;
        if superspeed {
            // SET_HUB_DEPTH: the hub's tier below the root port
            let depth = self.devices[di].depth as u16;
            let _ = self.control(di, 0x20, 12, depth, 0, 0);
        }
        let ty = if superspeed { 0x2a } else { 0x29 };
        let hd = self.get_descriptor(di, ty, 0, 0, 12, 0xa0)?;
        let ports = hd[2].min(15);
        let power_good_ms = hd[5] as u64 * 2;
        // one shared transaction translator (multi-TT needs the hub's
        // alternate setting 1; single-TT works with every high-speed hub)
        let multi_tt = false;
        self.devices[di].hub = Some(Hub { ports, superspeed, multi_tt, next_poll: 0 });
        // tell the controller this slot is a hub
        let ic = self.devices[di].in_ctx.1;
        unsafe { core::ptr::write_bytes(ic as *mut u8, 0, 4096) };
        wr32(ic + 4, 1);
        self.write_slot(di, 1);
        self.command(self.devices[di].in_ctx.0, TRB_CONFIGURE_EP << 10 | (self.devices[di].slot as u32) << 24)?;
        for port in 1..=ports {
            let _ = self.control(di, 0x23, 3, 8, port as u16, 0); // SET_FEATURE(PORT_POWER)
        }
        sched::sleep_ms(power_good_ms.max(20) + 20);
        self.devices[di].name = format!("{what} [hub, {ports} ports]");
        Ok(())
    }

    /// (status, change) of a hub port.
    fn hub_port_status(&mut self, di: usize, port: u8) -> Option<(u16, u16)> {
        self.control(di, 0xa3, 0, 0, port as u16, 4).ok()?;
        let d = self.data(di, 4);
        Some((u16::from_le_bytes([d[0], d[1]]), u16::from_le_bytes([d[2], d[3]])))
    }

    fn child_route(&self, di: usize, port: u8) -> (u32, u8) {
        let d = &self.devices[di];
        (d.route | (port.min(15) as u32) << (4 * d.depth as u32), d.depth + 1)
    }

    /// Look at every port of every hub (every 250 ms).
    fn poll_hubs(&mut self, now: u64) {
        let hubs: Vec<usize> = (0..self.devices.len()).filter(|&i| self.devices[i].hub.as_ref().is_some_and(|h| now >= h.next_poll)).collect();
        for di in hubs {
            if di >= self.devices.len() {
                break;
            }
            let (ports, ss) = match self.devices[di].hub.as_mut() {
                Some(h) => {
                    h.next_poll = now + 250;
                    (h.ports, h.superspeed)
                }
                None => continue,
            };
            for port in 1..=ports {
                let Some((st, ch)) = self.hub_port_status(di, port) else { continue };
                if ch & 1 != 0 {
                    let _ = self.control(di, 0x23, 1, 16, port as u16, 0); // C_PORT_CONNECTION
                }
                for (bit, feat) in [(1u16, 17u16), (2, 18), (3, 19), (4, 20)] {
                    if ch & (1 << bit) != 0 {
                        let _ = self.control(di, 0x23, 1, feat, port as u16, 0);
                    }
                }
                let (route, depth) = self.child_route(di, port);
                let root = self.devices[di].port;
                let child = self.devices.iter().position(|d| d.port == root && d.route == route && d.depth == depth);
                let connected = st & 1 != 0;
                match (connected, child) {
                    (false, Some(c)) => {
                        serial_println!("usb : {}: {} disconnected", self.name, self.devices[c].name);
                        self.detach_index(c);
                    }
                    (true, None) => {
                        if let Err(e) = self.hub_attach(di, port, ss) {
                            serial_println!("usb : {}: hub port {port}: {e}", self.name);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn hub_attach(&mut self, di: usize, port: u8, ss: bool) -> Result<(), String> {
        sched::sleep_ms(100); // debounce
        let _ = self.control(di, 0x23, 3, 4, port as u16, 0); // SET_FEATURE(PORT_RESET)
        let t0 = apic::now_ms();
        let mut st = 0u16;
        loop {
            sched::sleep_ms(10);
            if let Some((s, c)) = self.hub_port_status(di, port) {
                st = s;
                if c & (1 << 4) != 0 {
                    let _ = self.control(di, 0x23, 1, 20, port as u16, 0); // C_PORT_RESET
                    break;
                }
            }
            if apic::now_ms().saturating_sub(t0) > 500 {
                return Err("port reset timed out".into());
            }
        }
        if st & 2 == 0 {
            return Err("port did not enable".into());
        }
        sched::sleep_ms(20);
        let hub_speed = self.devices[di].speed;
        let speed = if ss {
            4
        } else if st & (1 << 9) != 0 {
            2
        } else if st & (1 << 10) != 0 {
            3
        } else {
            1
        };
        // low/full-speed devices behind a high-speed hub go through its TT
        let tt = if speed <= 2 && hub_speed == 3 { Some((self.devices[di].slot, port)) } else { self.devices[di].tt };
        let (route, depth) = self.child_route(di, port);
        if depth > 5 {
            return Err("hubs nested too deep".into());
        }
        let root = self.devices[di].port;
        self.enumerate(root, route, depth, speed, tt)
    }

    // ------------------------------------------------------ networking

    fn setup_net(&mut self, di: usize, config_value: u8, nd: NetDesc, what: String) -> Result<(), String> {
        let slot = self.devices[di].slot;
        self.control(di, 0x00, 9, config_value as u16, 0, 0)?;
        let in_dci = (nd.inp.0 & 0x0f) * 2 + 1;
        let out_dci = (nd.out.0 & 0x0f) * 2;
        let in_ring = Ring::new().ok_or("out of memory")?;
        let out_ring = Ring::new().ok_or("out of memory")?;
        let ic = self.devices[di].in_ctx.1;
        unsafe { core::ptr::write_bytes(ic as *mut u8, 0, 4096) };
        wr32(ic + 4, 1 | 1 << in_dci | 1 << out_dci);
        self.write_slot(di, in_dci.max(out_dci) as u32);
        for (dci, phys, maxp, ty) in [(in_dci, in_ring.phys, nd.inp.1, 6u32), (out_dci, out_ring.phys, nd.out.1, 2u32)] {
            let ep = self.in_ep(di, dci);
            wr32(ep, 0);
            wr32(ep + 4, 3 << 1 | ty << 3 | (maxp.max(8) as u32) << 16);
            wr64(ep + 8, phys | 1);
            wr32(ep + 16, 1514);
        }
        if let Err(e) = self.command(self.devices[di].in_ctx.0, TRB_CONFIGURE_EP << 10 | (slot as u32) << 24) {
            in_ring.free();
            out_ring.free();
            return Err(e);
        }
        let ctrl = nd.ctrl as u16;
        let mut mac = [0u8; 6];
        match nd.kind {
            NetKind::Rndis => {
                mac = self.rndis_init(di, ctrl).map_err(|e| format!("RNDIS: {e}"))?;
            }
            NetKind::Ipheth => {
                if nd.alt != 0 {
                    self.control(di, 0x01, 11, nd.alt as u16, nd.data as u16, 0).map_err(|e| format!("set interface: {e}"))?;
                }
                // IPHETH_CMD_GET_MACADDR
                if self.control(di, 0xc1, 0x00, 0, nd.data as u16, 6).is_ok() {
                    mac.copy_from_slice(&self.data(di, 6));
                }
                if mac == [0; 6] {
                    mac = [0x02, 0x51, 0x55, slot, 0xa9, 0x1e];
                }
            }
            NetKind::Ecm | NetKind::Ncm => {
                if nd.alt != 0 {
                    self.control(di, 0x01, 11, nd.alt as u16, nd.data as u16, 0).map_err(|e| format!("set interface: {e}"))?;
                }
                if nd.kind == NetKind::Ncm {
                    // ask for NTBs that fit one receive page
                    let _ = self.control_out(di, 0x21, 0x86, 0, ctrl, &4096u32.to_le_bytes());
                } else {
                    let _ = self.control(di, 0x21, 0x43, 0x0e, ctrl, 0); // directed, broadcast, all multicast
                }
                if nd.mac_idx != 0 {
                    if let Some(t) = self.string(di, nd.mac_idx) {
                        let h: Vec<u8> = t.bytes().filter(|c| c.is_ascii_hexdigit()).collect();
                        if h.len() >= 12 {
                            for k in 0..6 {
                                let hv = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
                                mac[k] = hv(h[2 * k]) << 4 | hv(h[2 * k + 1]);
                            }
                        }
                    }
                }
                if mac == [0; 6] {
                    mac = [0x02, 0x51, 0x55, slot, (crate::apic::now_ms() >> 8) as u8, crate::apic::now_ms() as u8];
                }
            }
        }
        let mut tx_bufs = Vec::new();
        for _ in 0..8 {
            tx_bufs.push(frame().ok_or("out of memory")?);
        }
        let name = format!("usb{}", di);
        let iface = crate::net::add_iface(&name, mac);
        let mut n = UsbNet { kind: nd.kind, in_dci, out_dci, in_ring, out_ring, rx_q: alloc::collections::VecDeque::new(), tx_bufs, tx_next: 0, tx_inflight: 0, maxp: nd.out.1.max(64), iface, seq: 0 };
        for _ in 0..16 {
            let b = frame().ok_or("out of memory")?;
            let trb = n.in_ring.push(b.0, 4096, TRB_NORMAL << 10 | 1 << 5 | 1 << 2);
            n.rx_q.push_back((trb, b));
        }
        self.doorbell(slot, in_dci as u32);
        let kind = match nd.kind {
            NetKind::Rndis => "RNDIS",
            NetKind::Ecm => "CDC-ECM",
            NetKind::Ncm => "CDC-NCM",
            NetKind::Ipheth => "iPhone",
        };
        serial_println!("usb : {}: network ({kind}) {what}", self.name);
        self.devices[di].net = Some(n);
        self.devices[di].name = format!("{what} [network, {kind}]");
        Ok(())
    }

    /// One RNDIS control message and its reply.
    fn rndis_call(&mut self, di: usize, ctrl: u16, msg: &[u8]) -> Result<Vec<u8>, String> {
        self.control_out(di, 0x21, 0x00, 0, ctrl, msg).map_err(|e| format!("send: {e}"))?;
        let want = le32b(msg, 8);
        for _ in 0..50 {
            sched::sleep_ms(10);
            if self.control(di, 0xa1, 0x01, 0, ctrl, 1025).is_err() {
                continue;
            }
            let r = self.data(di, 1025);
            let len = le32b(&r, 4) as usize;
            if len >= 16 && len <= 1025 && le32b(&r, 0) & 0x8000_0000 != 0 && le32b(&r, 8) == want {
                return Ok(r[..len].to_vec());
            }
        }
        Err(String::from("no reply"))
    }

    fn rndis_init(&mut self, di: usize, ctrl: u16) -> Result<[u8; 6], String> {
        let mut m = Vec::new();
        for v in [2u32, 24, 1, 1, 0, 4096] {
            m.extend_from_slice(&v.to_le_bytes());
        }
        let r = self.rndis_call(di, ctrl, &m)?;
        if le32b(&r, 12) != 0 {
            return Err(format!("initialize failed ({:#x})", le32b(&r, 12)));
        }
        // the MAC address (802.3 permanent address); like Linux, the query
        // carries an input buffer the size of the answer
        let mut q = Vec::new();
        for v in [4u32, 28 + 8, 2, 0x0101_0101, 8, 20, 0, 0, 0] {
            q.extend_from_slice(&v.to_le_bytes());
        }
        let r = self.rndis_call(di, ctrl, &q)?;
        let (n, off) = (le32b(&r, 16) as usize, le32b(&r, 20) as usize);
        let mut mac = [0u8; 6];
        if n >= 6 && 8 + off + 6 <= r.len() {
            mac.copy_from_slice(&r[8 + off..8 + off + 6]);
        }
        // receive: directed, all multicast, broadcast
        let mut sm = Vec::new();
        for v in [5u32, 32, 3, 0x0001_010e, 4, 20, 0, 0x0d] {
            sm.extend_from_slice(&v.to_le_bytes());
        }
        self.rndis_call(di, ctrl, &sm)?;
        Ok(mac)
    }

    /// A completed receive on a network adapter.
    fn net_event(&mut self, di: usize, e: Event) {
        let slot = self.devices[di].slot;
        let Some(n) = self.devices[di].net.as_mut() else { return };
        if e.ep() == n.out_dci {
            n.tx_inflight = n.tx_inflight.saturating_sub(1);
            return;
        }
        if e.ep() != n.in_dci {
            return;
        }
        let Some(pos) = n.rx_q.iter().position(|q| q.0 == e.param) else { return };
        let (_, buf) = n.rx_q.remove(pos).unwrap();
        let code = e.code();
        if code == CC_SUCCESS || code == CC_SHORT_PACKET {
            let len = 4096usize.saturating_sub((e.status & 0xff_ffff) as usize);
            let d = unsafe { core::slice::from_raw_parts(buf.1 as *const u8, len) };
            match n.kind {
                NetKind::Ecm => {
                    if len >= 14 {
                        crate::net::rx(n.iface, d);
                    }
                }
                NetKind::Ipheth => {
                    // two bytes of padding before each frame
                    if len >= 16 {
                        crate::net::rx(n.iface, &d[2..]);
                    }
                }
                NetKind::Rndis => {
                    let mut o = 0;
                    while o + 44 <= len {
                        let (ty, ml, doff, dl) = (le32b(d, o), le32b(d, o + 4) as usize, le32b(d, o + 8) as usize, le32b(d, o + 12) as usize);
                        if ty != 1 || ml < 44 {
                            break;
                        }
                        let a = o + 8 + doff;
                        if a + dl <= len {
                            crate::net::rx(n.iface, &d[a..a + dl]);
                        }
                        o += ml;
                    }
                }
                NetKind::Ncm => {
                    if len >= 12 && &d[0..4] == b"NCMH" {
                        let mut ndp = le16b(d, 10) as usize;
                        let mut guard = 0;
                        while ndp != 0 && ndp + 8 <= len && guard < 8 {
                            guard += 1;
                            let mut k = ndp + 8;
                            while k + 4 <= len {
                                let (idx, l) = (le16b(d, k) as usize, le16b(d, k + 2) as usize);
                                if idx == 0 || l == 0 {
                                    break;
                                }
                                if idx + l <= len {
                                    crate::net::rx(n.iface, &d[idx..idx + l]);
                                }
                                k += 4;
                            }
                            ndp = le16b(d, ndp + 6) as usize;
                        }
                    }
                }
            }
        }
        // requeue the page
        let trb = n.in_ring.push(buf.0, 4096, TRB_NORMAL << 10 | 1 << 5 | 1 << 2);
        n.rx_q.push_back((trb, buf));
        let dci = n.in_dci as u32;
        self.doorbell(slot, dci);
    }

    /// Send frames the network stack queued for USB adapters.
    fn net_service(&mut self) {
        for di in 0..self.devices.len() {
            let slot = self.devices[di].slot;
            let Some(n) = self.devices[di].net.as_mut() else { continue };
            let mut rang = false;
            while n.tx_inflight < n.tx_bufs.len() {
                let Some(f) = crate::net::take_tx(n.iface) else { break };
                let b = n.tx_bufs[n.tx_next];
                n.tx_next = (n.tx_next + 1) % n.tx_bufs.len();
                let out = unsafe { core::slice::from_raw_parts_mut(b.1 as *mut u8, 4096) };
                let fl = f.len().min(1514);
                let mut len = match n.kind {
                    NetKind::Ecm | NetKind::Ipheth => {
                        out[..fl].copy_from_slice(&f[..fl]);
                        fl
                    }
                    NetKind::Rndis => {
                        out[..44].fill(0);
                        let total = 44 + fl;
                        out[0..4].copy_from_slice(&1u32.to_le_bytes());
                        out[4..8].copy_from_slice(&(total as u32).to_le_bytes());
                        out[8..12].copy_from_slice(&36u32.to_le_bytes());
                        out[12..16].copy_from_slice(&(fl as u32).to_le_bytes());
                        out[44..44 + fl].copy_from_slice(&f[..fl]);
                        total
                    }
                    NetKind::Ncm => {
                        out[..32].fill(0);
                        n.seq = n.seq.wrapping_add(1);
                        let total = 32 + fl;
                        out[0..4].copy_from_slice(b"NCMH");
                        out[4..6].copy_from_slice(&12u16.to_le_bytes());
                        out[6..8].copy_from_slice(&n.seq.to_le_bytes());
                        out[8..10].copy_from_slice(&(total as u16).to_le_bytes());
                        out[10..12].copy_from_slice(&12u16.to_le_bytes());
                        out[12..16].copy_from_slice(b"NCM0");
                        out[16..18].copy_from_slice(&16u16.to_le_bytes());
                        out[20..22].copy_from_slice(&32u16.to_le_bytes());
                        out[22..24].copy_from_slice(&(fl as u16).to_le_bytes());
                        out[32..32 + fl].copy_from_slice(&f[..fl]);
                        total
                    }
                };
                // a transfer that is a whole number of packets would need a
                // zero-length packet; one spare byte is simpler and harmless
                if len % n.maxp as usize == 0 {
                    out[len] = 0;
                    len += 1;
                    if n.kind == NetKind::Rndis {
                        out[4..8].copy_from_slice(&(len as u32).to_le_bytes());
                    }
                }
                n.out_ring.push(b.0, len as u32, TRB_NORMAL << 10 | 1 << 5);
                n.tx_inflight += 1;
                rang = true;
            }
            if rang {
                let dci = n.out_dci as u32;
                self.doorbell(slot, dci);
            }
        }
    }

    // ----------------------------------------------------- mass storage

    fn setup_msc(&mut self, di: usize, config_value: u8, m: (u8, (u8, u16), (u8, u16)), what: String) -> Result<(), String> {
        let (iface, (ie, imp), (oe, omp)) = m;
        let slot = self.devices[di].slot;
        let in_dci = (ie & 0x0f) * 2 + 1;
        let out_dci = (oe & 0x0f) * 2;
        let in_ring = Ring::new().ok_or("out of memory")?;
        let out_ring = Ring::new().ok_or("out of memory")?;
        let ic = self.devices[di].in_ctx.1;
        unsafe { core::ptr::write_bytes(ic as *mut u8, 0, 4096) };
        wr32(ic + 4, 1 | 1 << in_dci | 1 << out_dci);
        self.write_slot(di, in_dci.max(out_dci) as u32);
        for (dci, phys, maxp, ty) in [(in_dci, in_ring.phys, imp, 6u32), (out_dci, out_ring.phys, omp, 2u32)] {
            let ep = self.in_ep(di, dci);
            wr32(ep, 0);
            wr32(ep + 4, 3 << 1 | ty << 3 | (maxp.max(8) as u32) << 16); // bulk, CErr 3
            wr64(ep + 8, phys | 1);
            wr32(ep + 16, 3072);
        }
        if let Err(e) = self.command(self.devices[di].in_ctx.0, TRB_CONFIGURE_EP << 10 | (slot as u32) << 24) {
            in_ring.free();
            out_ring.free();
            return Err(e);
        }
        self.control(di, 0x00, 9, config_value as u16, 0, 0)?;
        let bp = pmm::alloc_contiguous(MSC_FRAMES).ok_or("out of memory")?;
        let buf = (bp, vmm::phys_to_virt(bp));
        let cbw = frame().ok_or("out of memory")?;
        self.devices[di].msc = Some(Msc { iface, in_dci, out_dci, in_ep: ie, out_ep: oe, in_ring, out_ring, buf, cbw, tag: 0, id: 0, block: 512 });
        self.devices[di].name = match self.msc_start(di, &what) {
            Ok(desc) => format!("{what} [storage, {desc}]"),
            Err(e) => format!("{what} [storage: {e}]"),
        };
        Ok(())
    }

    /// A bulk transfer of `len` bytes at `phys` (contiguous). Returns the
    /// bytes moved, or the completion code it failed with.
    fn bulk(&mut self, di: usize, out: bool, phys: u64, len: usize) -> Result<usize, u32> {
        let slot = self.devices[di].slot;
        let m = self.devices[di].msc.as_mut().ok_or(0u32)?;
        let dci = if out { m.out_dci } else { m.in_dci };
        let ring = if out { &mut m.out_ring } else { &mut m.in_ring };
        let n = len.div_ceil(4096).max(1);
        ring.pad_for(n);
        let mut trbs = Vec::with_capacity(n);
        for k in 0..n {
            let off = k * 4096;
            let l = len.saturating_sub(off).min(4096);
            // interrupt on short packet, chain all but the last
            let ctl = TRB_NORMAL << 10 | 1 << 2 | if k + 1 == n { 1 << 5 } else { 1 << 4 };
            trbs.push(ring.push(phys + off as u64, l as u32, ctl));
        }
        self.doorbell(slot, dci as u32);
        let e = self.wait_event(8000, |e| e.kind() == EV_TRANSFER && e.slot() == slot && e.ep() == dci && trbs.contains(&e.param)).ok_or(0u32)?;
        let idx = trbs.iter().position(|&t| t == e.param).unwrap_or(n - 1);
        match e.code() {
            CC_SUCCESS | CC_SHORT_PACKET => {
                let this = len.saturating_sub(idx * 4096).min(4096);
                let residual = (e.status & 0xff_ffff) as usize;
                if idx + 1 < n {
                    // short in the middle: some controllers still report the last TRB
                    let last = *trbs.last().unwrap();
                    let _ = self.wait_event(15, |e| e.kind() == EV_TRANSFER && e.slot() == slot && e.ep() == dci && e.param == last);
                }
                Ok(idx * 4096 + this.saturating_sub(residual))
            }
            c => Err(c),
        }
    }

    /// Clear a halted bulk endpoint on both ends.
    fn msc_clear(&mut self, di: usize, ep_addr: u8) {
        let slot = self.devices[di].slot as u32;
        let Some(m) = self.devices[di].msc.as_ref() else { return };
        let (dci, deq) = if ep_addr & 0x80 != 0 { (m.in_dci, m.in_ring.dequeue()) } else { (m.out_dci, m.out_ring.dequeue()) };
        let _ = self.command(0, TRB_RESET_EP << 10 | (dci as u32) << 16 | slot << 24);
        let _ = self.command(deq, TRB_SET_TR_DEQUEUE << 10 | (dci as u32) << 16 | slot << 24);
        let _ = self.control(di, 0x02, 1, 0, ep_addr as u16, 0); // CLEAR_FEATURE(ENDPOINT_HALT)
    }

    /// Bulk-only reset recovery: class reset, then clear both endpoints.
    fn msc_reset(&mut self, di: usize) {
        let Some((iface, ie, oe)) = self.devices[di].msc.as_ref().map(|m| (m.iface, m.in_ep, m.out_ep)) else { return };
        let _ = self.control(di, 0x21, 0xff, 0, iface as u16, 0);
        self.msc_clear(di, ie);
        self.msc_clear(di, oe);
    }

    /// One SCSI command: CBW, optional data phase in the buffer, CSW.
    /// Returns the bytes of data moved.
    fn scsi(&mut self, di: usize, cdb: &[u8], dir_in: bool, len: usize) -> Result<usize, &'static str> {
        let (tag, cbw, buf, in_ep, out_ep) = {
            let m = self.devices[di].msc.as_mut().ok_or("not a storage device")?;
            m.tag = m.tag.wrapping_add(1);
            (m.tag, m.cbw, m.buf, m.in_ep, m.out_ep)
        };
        let mut c = [0u8; 31];
        c[0..4].copy_from_slice(b"USBC");
        c[4..8].copy_from_slice(&tag.to_le_bytes());
        c[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        c[12] = if dir_in { 0x80 } else { 0 };
        c[14] = cdb.len() as u8;
        c[15..15 + cdb.len()].copy_from_slice(cdb);
        unsafe { core::ptr::copy_nonoverlapping(c.as_ptr(), cbw.1 as *mut u8, 31) };
        if let Err(code) = self.bulk(di, true, cbw.0, 31) {
            if code == CC_STALL {
                self.msc_reset(di);
            }
            return Err("the disk did not take the command");
        }
        let mut got = 0;
        if len > 0 {
            match self.bulk(di, !dir_in, buf.0, len) {
                Ok(n) => got = n,
                Err(CC_STALL) => self.msc_clear(di, if dir_in { in_ep } else { out_ep }),
                Err(_) => {
                    self.msc_reset(di);
                    return Err("data transfer failed");
                }
            }
        }
        let csw = (cbw.0 + 512, cbw.1 + 512);
        let mut r = self.bulk(di, false, csw.0, 13);
        if r == Err(CC_STALL) {
            self.msc_clear(di, in_ep);
            r = self.bulk(di, false, csw.0, 13);
        }
        if r.is_err() {
            self.msc_reset(di);
            return Err("no status from the disk");
        }
        let mut st = [0u8; 13];
        unsafe { core::ptr::copy_nonoverlapping(csw.1 as *const u8, st.as_mut_ptr(), 13) };
        if &st[0..4] != b"USBS" || u32::from_le_bytes([st[4], st[5], st[6], st[7]]) != tag {
            self.msc_reset(di);
            return Err("bad status from the disk");
        }
        match st[12] {
            0 => Ok(got),
            1 => Err("the disk refused the command"),
            _ => {
                self.msc_reset(di);
                Err("phase error")
            }
        }
    }

    fn msc_bytes(&self, di: usize, n: usize) -> Vec<u8> {
        let v = self.devices[di].msc.as_ref().map_or(0, |m| m.buf.1);
        let mut out = vec![0u8; n];
        if v != 0 {
            unsafe { core::ptr::copy_nonoverlapping(v as *const u8, out.as_mut_ptr(), n) };
        }
        out
    }

    /// Identify the disk, wait until it is ready, read its size and hand
    /// it to `usbstore`.
    fn msc_start(&mut self, di: usize, what: &str) -> Result<String, &'static str> {
        let _ = self.control(di, 0xa1, 0xfe, 0, self.devices[di].msc.as_ref().map_or(0, |m| m.iface) as u16, 1); // GET MAX LUN (LUN 0 used)
        self.scsi(di, &[0x12, 0, 0, 0, 36, 0], true, 36)?;
        let inq = self.msc_bytes(di, 36);
        let text = |a: usize, b: usize| String::from_utf8_lossy(&inq[a..b]).trim().into();
        let (vendor, model): (String, String) = (text(8, 16), text(16, 32));
        let mut ready = false;
        for _ in 0..40 {
            if self.scsi(di, &[0; 6], false, 0).is_ok() {
                ready = true;
                break;
            }
            let _ = self.scsi(di, &[0x03, 0, 0, 0, 18, 0], true, 18); // REQUEST SENSE
            sched::sleep_ms(50);
        }
        if !ready {
            return Err("not ready");
        }
        self.scsi(di, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], true, 8)?;
        let cap = self.msc_bytes(di, 8);
        let last = u32::from_be_bytes([cap[0], cap[1], cap[2], cap[3]]) as u64;
        let block = u32::from_be_bytes([cap[4], cap[5], cap[6], cap[7]]);
        if block == 0 || block > 4096 || last == 0 || last == u32::MAX as u64 {
            return Err("size unknown (or larger than 2 TB)");
        }
        let blocks = last + 1;
        let label = String::from(format!("{} {}", vendor, model).trim());
        let label = if label.is_empty() { String::from(what) } else { label };
        let mib = blocks * block as u64 / (1024 * 1024);
        let id = usbstore::add(label.clone(), blocks, block);
        if let Some(m) = self.devices[di].msc.as_mut() {
            m.id = id;
            m.block = block;
        }
        serial_println!("usb : {}: storage \"{label}\", {blocks} blocks of {block} bytes ({mib} MiB), disk {id}", self.name);
        Ok(format!("{mib} MiB"))
    }

    /// One queued read, write or flush.
    fn msc_rw(&mut self, di: usize, r: &usbstore::Slot) -> Result<(), &'static str> {
        let (lba, count, op) = {
            let q = r.lock();
            (q.lba, q.count, q.op)
        };
        let block = self.devices[di].msc.as_ref().map_or(512, |m| m.block) as usize;
        let len = count as usize * block;
        if len > MSC_FRAMES * 4096 || lba > u32::MAX as u64 {
            return Err("request too large");
        }
        let l = (lba as u32).to_be_bytes();
        let n = (count as u16).to_be_bytes();
        match op {
            usbstore::OP_READ => {
                self.scsi(di, &[0x28, 0, l[0], l[1], l[2], l[3], 0, n[0], n[1], 0], true, len)?;
                let data = self.msc_bytes(di, len);
                r.lock().data = data;
                Ok(())
            }
            usbstore::OP_WRITE => {
                {
                    let q = r.lock();
                    let v = self.devices[di].msc.as_ref().map_or(0, |m| m.buf.1);
                    let k = q.data.len().min(len);
                    unsafe { core::ptr::copy_nonoverlapping(q.data.as_ptr(), v as *mut u8, k) };
                }
                self.scsi(di, &[0x2a, 0, l[0], l[1], l[2], l[3], 0, n[0], n[1], 0], false, len).map(|_| ())
            }
            _ => {
                // SYNCHRONIZE CACHE; sticks without a cache may refuse it
                let _ = self.scsi(di, &[0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0], false, 0);
                Ok(())
            }
        }
    }

    /// Run what other threads queued for this controller's disks.
    fn msc_service(&mut self) {
        for di in 0..self.devices.len() {
            let Some(id) = self.devices[di].msc.as_ref().map(|m| m.id).filter(|&id| id != 0) else { continue };
            let mut idle = 0;
            let t0 = apic::now_ms();
            // keep going while requests keep coming (a big save is many of them)
            while idle < 3 && apic::now_ms().saturating_sub(t0) < 400 {
                match usbstore::take(id) {
                    Some(r) => {
                        let res = self.msc_rw(di, &r);
                        usbstore::finish(&r, res);
                        idle = 0;
                    }
                    None => {
                        idle += 1;
                        sched::yield_now();
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ camera

    fn control_out(&mut self, di: usize, req_type: u8, req: u8, value: u16, index: u16, bytes: &[u8]) -> Result<usize, String> {
        let v = self.devices[di].data.1;
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), v as *mut u8, bytes.len().min(4096)) };
        self.control(di, req_type, req, value, index, bytes.len() as u16)
    }

    /// Negotiate a format with the camera and start its stream.
    fn cam_start(&mut self, di: usize) -> Result<(), String> {
        let size = uvc::WANT_SIZE.load(Ordering::Relaxed);
        let (want_w, want_h) = (size >> 16, size & 0xffff);
        let (cam, speed) = {
            let c = self.devices[di].cam.as_ref().ok_or("not a camera")?;
            (c.cam.clone(), c.speed)
        };
        let (fmt, fr) = cam.choose(want_w, want_h).ok_or("no usable video format")?;
        let (fmt_i, fr_i, interval, kind, w, h) = (fmt.index, fr.index, fr.interval, fmt.kind, fr.w as u32, fr.h as u32);
        let vs = cam.vs_iface as u16;

        // probe, read back what the camera chose, commit
        let mut block = uvc::probe_block(fmt_i, fr_i, interval).to_vec();
        let mut ok = false;
        for len in [34usize, 26] {
            block.resize(len, 0);
            if self.control_out(di, 0x21, 0x01, 0x0100, vs, &block).is_ok() {
                ok = true;
                break;
            }
        }
        if !ok {
            return Err("the camera refused the stream settings".into());
        }
        let got = self.control(di, 0xa1, 0x81, 0x0100, vs, block.len() as u16).ok().map(|_| self.data(di, block.len()));
        if let Some(g) = &got {
            let n = block.len();
            block.copy_from_slice(&g[..n]);
        }
        let max_payload = u32::from_le_bytes([block[22], block[23], block[24], block[25]]) as usize;
        self.control_out(di, 0x21, 0x01, 0x0200, vs, &block).map_err(|e| format!("commit: {e}"))?;

        // pick the streaming endpoint: bulk if there is one, otherwise the
        // smallest isochronous alternate setting that carries a payload
        let alt = match cam.alts.iter().find(|a| !a.isoch) {
            Some(a) => *a,
            None => {
                let need = max_payload.max(1);
                let mut alts: Vec<uvc::Alt> = cam.alts.iter().copied().filter(|a| a.isoch).collect();
                alts.sort_by_key(|a| a.maxp as usize * (a.mult as usize + 1));
                alts.iter().copied().find(|a| a.maxp as usize * (a.mult as usize + 1) >= need).or(alts.last().copied()).ok_or("no streaming endpoint")?
            }
        };
        if alt.alt != 0 {
            self.control(di, 0x01, 11, alt.alt as u16, vs, 0).map_err(|e| format!("set interface: {e}"))?;
        }

        // endpoint context
        let slot = self.devices[di].slot;
        let port = self.devices[di].port;
        let dci = (alt.ep & 0x0f) * 2 + 1;
        let ring = Ring::new().ok_or("out of memory")?;
        let ic = self.devices[di].in_ctx.1;
        unsafe { core::ptr::write_bytes(ic as *mut u8, 0, 4096) };
        wr32(ic + 4, 1 | 1 << dci);
        let _ = (port, speed);
        self.write_slot(di, dci as u32);
        let ep = self.in_ep(di, dci);
        let esit = alt.maxp as u32 * (alt.mult as u32 + 1);
        if alt.isoch {
            let interval = if speed >= 3 { (alt.interval.clamp(1, 16) - 1) as u32 } else { alt.interval.clamp(1, 16) as u32 + 2 };
            wr32(ep, interval << 16 | (esit >> 16) << 24);
            wr32(ep + 4, 5 << 3 | (alt.maxp as u32) << 16 | (alt.mult as u32) << 8); // isoch IN, CErr 0
            wr32(ep + 16, esit.min(0xffff) | (esit & 0xffff) << 16);
        } else {
            wr32(ep, 0);
            wr32(ep + 4, 3 << 1 | 6 << 3 | (alt.maxp.max(64) as u32) << 16); // bulk IN
            wr32(ep + 16, 4096);
        }
        wr64(ep + 8, ring.phys | 1);
        if let Err(e) = self.command(self.devices[di].in_ctx.0, TRB_CONFIGURE_EP << 10 | (slot as u32) << 24) {
            ring.free();
            return Err(e);
        }

        let mut st = CamStream {
            dci,
            alt: alt.alt,
            isoch: alt.isoch,
            ring,
            tds: alloc::collections::VecDeque::new(),
            partial: Vec::new(),
            max_payload: max_payload.max(1024),
            esit: esit as usize,
            asm: uvc::Assembler::new(kind, w, h),
            started_ms: apic::now_ms(),
        };
        // queue the transfers
        let (tds, per_td) = if alt.isoch { (128usize, 1usize) } else { (6, (max_payload.div_ceil(4096)).clamp(4, 32)) };
        for _ in 0..tds {
            let mut frames = Vec::new();
            for _ in 0..per_td {
                frames.push(frame().ok_or("out of memory")?);
            }
            st.tds.push_back(CamTd { trbs: Vec::new(), frames });
        }
        for t in 0..st.tds.len() {
            Self::cam_queue_td(&mut st, t);
        }
        self.doorbell(slot, dci as u32);
        let fmt_name = if kind == uvc::FMT_MJPEG { "MJPEG" } else { "YUY2" };
        serial_println!(
            "usb : camera streaming {w}x{h} {fmt_name}, {} alt {} (packet {} x {}), payload {max_payload}",
            if alt.isoch { "isochronous" } else { "bulk" },
            alt.alt,
            alt.maxp,
            alt.mult as u32 + 1
        );
        uvc::STREAMING.store(true, Ordering::Release);
        self.devices[di].cam.as_mut().unwrap().stream = Some(st);
        Ok(())
    }

    /// (Re)queue TD `t` on the stream's ring.
    fn cam_queue_td(st: &mut CamStream, t: usize) {
        let esit = st.esit;
        let isoch = st.isoch;
        let n = st.tds[t].frames.len();
        st.ring.pad_for(n);
        let mut trbs = Vec::with_capacity(n);
        for k in 0..n {
            let (phys, _) = st.tds[t].frames[k];
            let last = k + 1 == n;
            let trb = if isoch {
                st.ring.push(phys, esit.min(4096) as u32, TRB_ISOCH << 10 | 1 << 31 | 1 << 5 | 1 << 2)
            } else {
                let ctl = TRB_NORMAL << 10 | 1 << 2 | if last { 1 << 5 } else { 1 << 4 };
                st.ring.push(phys, 4096, ctl)
            };
            trbs.push(trb);
        }
        st.tds[t].trbs = trbs;
    }

    fn cam_stop(&mut self, di: usize) {
        let slot = self.devices[di].slot as u32;
        let Some(st) = self.devices[di].cam.as_mut().and_then(|c| c.stream.take()) else { return };
        let _ = self.command(0, TRB_STOP_EP << 10 | (st.dci as u32) << 16 | slot << 24);
        // drop the endpoint context
        let ic = self.devices[di].in_ctx.1;
        unsafe { core::ptr::write_bytes(ic as *mut u8, 0, 4096) };
        wr32(ic, 1 << st.dci);
        wr32(ic + 4, 1);
        self.write_slot(di, 1);
        let _ = self.command(self.devices[di].in_ctx.0, TRB_CONFIGURE_EP << 10 | slot << 24);
        if st.alt != 0 {
            let vs = self.devices[di].cam.as_ref().map_or(0, |c| c.cam.vs_iface) as u16;
            let _ = self.control(di, 0x01, 11, 0, vs, 0);
        }
        st.ring.free();
        for td in &st.tds {
            for f in &td.frames {
                pmm::free_frame(f.0);
            }
        }
        uvc::STREAMING.store(false, Ordering::Release);
        serial_println!("usb : camera stopped");
    }

    fn cam_event(&mut self, di: usize, e: Event) {
        let slot = self.devices[di].slot;
        let Some(st) = self.devices[di].cam.as_mut().and_then(|c| c.stream.as_mut()) else { return };
        if e.ep() != st.dci {
            return;
        }
        // which TD finished (events arrive in order; skipped TRBs of a short
        // bulk TD produce no event of their own)
        let Some(t) = st.tds.iter().position(|td| td.trbs.contains(&e.param)) else { return };
        let code = e.code();
        let residual = (e.status & 0xff_ffff) as usize;
        let idx = st.tds[t].trbs.iter().position(|&x| x == e.param).unwrap_or(0);
        if code == CC_SUCCESS || code == CC_SHORT_PACKET {
            if st.isoch {
                let (_, v) = st.tds[t].frames[0];
                let len = st.esit.min(4096).saturating_sub(residual);
                if len > 0 {
                    let data = unsafe { core::slice::from_raw_parts(v as *const u8, len) };
                    st.asm.payload(data);
                }
            } else {
                // bytes received: full frames before `idx`, then this one
                let mut got = Vec::new();
                for k in 0..=idx {
                    let (_, v) = st.tds[t].frames[k];
                    let n = if k == idx { 4096 - residual.min(4096) } else { 4096 };
                    got.extend_from_slice(unsafe { core::slice::from_raw_parts(v as *const u8, n) });
                }
                let short = code == CC_SHORT_PACKET || idx + 1 < st.tds[t].frames.len();
                st.partial.extend_from_slice(&got);
                if short || st.partial.len() >= st.max_payload {
                    let payload = core::mem::take(&mut st.partial);
                    st.asm.payload(&payload);
                }
            }
        }
        // requeue it at the end of the ring
        let td = st.tds.remove(t).unwrap();
        st.tds.push_back(td);
        let last = st.tds.len() - 1;
        Self::cam_queue_td(st, last);
        let dci = st.dci;
        self.doorbell(slot, dci as u32);
    }

    /// Start or stop streaming as programs ask.
    fn cam_poll(&mut self, now: u64) {
        if crate::install::safe_mode() {
            return; // safe mode: no camera streaming
        }
        let Some(di) = self.devices.iter().position(|d| d.cam.is_some()) else { return };
        let streaming = self.devices[di].cam.as_ref().is_some_and(|c| c.stream.is_some());
        let idle = now.saturating_sub(uvc::LAST_POLL_MS.load(Ordering::Relaxed)) > 3000;
        let want = uvc::WANT.load(Ordering::Acquire) && !idle;
        if want && !streaming {
            if let Err(e) = self.cam_start(di) {
                serial_println!("usb : camera: {e}");
                uvc::set_error(&e);
                uvc::WANT.store(false, Ordering::Release);
            }
        } else if !want && streaming {
            self.cam_stop(di);
            uvc::WANT.store(false, Ordering::Release);
        } else if streaming {
            // no frame for 3 s after starting: report it
            let started = self.devices[di].cam.as_ref().and_then(|c| c.stream.as_ref()).map_or(now, |s| s.started_ms);
            if uvc::latest_info().0 == 0 && now.saturating_sub(started) > 3000 && uvc::error().is_empty() {
                uvc::set_error("the camera is not sending frames");
            }
        }
    }

    fn queue_in(&mut self, di: usize, k: usize) {
        let slot = self.devices[di].slot;
        let h = &mut self.devices[di].hid[k];
        h.ring.push(h.buf.0, h.maxp as u32, TRB_NORMAL << 10 | 1 << 5 | 1 << 2);
        let dci = h.dci as u32;
        self.doorbell(slot, dci);
    }

    fn hid_event(&mut self, e: Event) {
        let Some(di) = self.devices.iter().position(|d| d.slot == e.slot()) else { return };
        if self.devices[di].cam.is_some() {
            self.cam_event(di, e);
            return;
        }
        if self.devices[di].net.is_some() {
            self.net_event(di, e);
            return;
        }
        let Some(k) = self.devices[di].hid.iter().position(|h| h.dci == e.ep()) else { return };
        let now = apic::now_ms();
        let code = e.code();
        if code == CC_SUCCESS || code == CC_SHORT_PACKET {
            let h = &mut self.devices[di].hid[k];
            let len = (h.maxp as usize).saturating_sub((e.status & 0xff_ffff) as usize).min(64);
            let mut buf = [0u8; 64];
            unsafe { core::ptr::copy_nonoverlapping(h.buf.1 as *const u8, buf.as_mut_ptr(), len) };
            match &mut h.kind {
                HidKind::Keyboard(kb) => kb.report(&buf[..len], now),
                HidKind::Pointer(p) => p.report(&buf[..len]),
            }
            self.queue_in(di, k);
        } else if code == CC_STALL {
            // Halted endpoint: reset it and continue polling.
            let slot = self.devices[di].slot as u32;
            let dci = self.devices[di].hid[k].dci as u32;
            if self.command(0, TRB_RESET_EP << 10 | dci << 16 | slot << 24).is_ok() {
                let deq = self.devices[di].hid[k].ring.dequeue();
                if self.command(deq, TRB_SET_TR_DEQUEUE << 10 | dci << 16 | slot << 24).is_ok() {
                    self.queue_in(di, k);
                }
            }
        }
        // other codes: the device is probably gone; the port change cleans up
    }

    fn detach_index(&mut self, di: usize) {
        if self.devices[di].hub.is_some() {
            let (root, route, depth) = (self.devices[di].port, self.devices[di].route, self.devices[di].depth);
            let mask = if depth == 0 { 0 } else { (1u32 << (4 * depth as u32)) - 1 };
            while let Some(c) = self.devices.iter().position(|d| d.port == root && d.depth > depth && d.route & mask == route) {
                serial_println!("usb : {}: {} disconnected", self.name, self.devices[c].name);
                self.detach_index(c);
            }
        }
        let di = di.min(self.devices.len() - 1);
        if self.devices[di].cam.is_some() {
            self.cam_stop(di);
            uvc::PRESENT.store(false, Ordering::Release);
        }
        if let Some(n) = &self.devices[di].net {
            crate::net::remove_iface(n.iface);
        }
        if let Some(m) = &self.devices[di].msc {
            if m.id != 0 {
                usbstore::remove(m.id);
            }
        }
        let d = self.devices.remove(di);
        let _ = self.command(0, TRB_DISABLE_SLOT << 10 | (d.slot as u32) << 24);
        if let Some(m) = &d.msc {
            m.in_ring.free();
            m.out_ring.free();
            for k in 0..MSC_FRAMES as u64 {
                pmm::free_frame(m.buf.0 + k * 4096);
            }
            pmm::free_frame(m.cbw.0);
        }
        unsafe { core::ptr::write_volatile((self.dcbaa + 8 * d.slot as u64) as *mut u64, 0) };
        d.ep0.free();
        for h in &d.hid {
            h.ring.free();
            pmm::free_frame(h.buf.0);
        }
        pmm::free_frame(d.in_ctx.0);
        pmm::free_frame(d.out_ctx);
        pmm::free_frame(d.data.0);
    }

    fn port_changed(&mut self, port: u8) {
        if port == 0 || port > self.ports {
            return;
        }
        let reg = self.portsc(port);
        let sc = rd32(reg);
        // acknowledge the change bits (keep PED: writing 1 would disable)
        wr32(reg, (sc & !PORT_PED) | (sc & PORT_CHANGES));
        let present = self.devices.iter().position(|d| d.port == port && d.depth == 0);
        if sc & PORT_CCS == 0 {
            if let Some(di) = present {
                serial_println!("usb : {}: port {port}: {} disconnected", self.name, self.devices[di].name);
                self.detach_index(di);
            }
        } else if present.is_none() {
            if let Err(e) = self.attach(port) {
                serial_println!("usb : {}: port {port}: {e}", self.name);
            }
        }
    }

    fn tick(&mut self) {
        while let Some(e) = self.next_event() {
            self.dispatch(e);
        }
        while let Some(p) = self.port_events.pop() {
            self.port_changed(p);
        }
        let now = apic::now_ms();
        self.poll_hubs(now);
        self.cam_poll(now);
        self.msc_service();
        self.net_service();
        for d in &mut self.devices {
            for h in &mut d.hid {
                if let HidKind::Keyboard(kb) = &mut h.kind {
                    kb.tick(now);
                }
            }
        }
        let _ = self.base;
    }
}

/// Are there xHCI controllers? (Decides whether to start the USB thread.)
pub fn present() -> bool {
    !pci::find(0x0c, 0x03, 0x30).is_empty()
}

/// The `usb` kernel thread.
pub fn usb_main() {
    let mut hcs = Vec::new();
    for (n, dev) in pci::find(0x0c, 0x03, 0x30).iter().enumerate() {
        match Xhci::new(dev, n) {
            Ok(x) => hcs.push(x),
            Err(e) => serial_println!("usb : xhci{n}: {e}"),
        }
    }
    // Initial scan: every connected root port.
    for x in &mut hcs {
        for port in 1..=x.ports {
            if rd32(x.portsc(port)) & PORT_CCS != 0 {
                if let Err(e) = x.attach(port) {
                    serial_println!("usb : {}: port {port}: {e}", x.name);
                }
            }
        }
        x.port_events.clear();
    }
    let n: usize = hcs.iter().map(|x| x.devices.len()).sum();
    serial_println!("usb : {} controller(s), {n} device(s)", hcs.len());
    loop {
        for x in &mut hcs {
            x.tick();
        }
        sched::sleep_ms(4);
    }
}
