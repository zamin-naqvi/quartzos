//! Intel Wi-Fi transport (22000 family: AX201 "QuZ"), polled.
//!
//! Boots the firmware through the context-info mechanism (the device DMAs
//! the firmware sections itself), runs one RX queue (256 descriptors, 128
//! 4 KiB buffers) and the host-command queue, and one TX queue for frames.
//! Interrupts stay masked: the RX status word in host memory is polled.
//! Register and structure layouts follow Linux's iwlwifi (pcie/ctxt-info.c,
//! pcie/trans-gen2.c, queue/tx.c, fw/api/*.h).

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering};

use crate::{apic, pmm, sched, vmm};

// CSR registers
const CSR_HW_IF_CONFIG: u64 = 0x000;
const CSR_INT: u64 = 0x008;
const CSR_INT_MASK: u64 = 0x00c;
const CSR_RESET: u64 = 0x020;
const CSR_GP_CNTRL: u64 = 0x024;
const CSR_HW_REV: u64 = 0x028;
const CSR_GIO: u64 = 0x03c;
const CSR_CTXT_INFO_BA: u64 = 0x040;
const CSR_UCODE_DRV_GP1: u64 = 0x054;
const CSR_UCODE_DRV_GP1_CLR: u64 = 0x05c;
const CSR_MBOX_SET: u64 = 0x088;
const CSR_MAC_SHADOW_REG_CTRL: u64 = 0x0a8;
const CSR_GIO_CHICKEN: u64 = 0x100;
const CSR_DBG_HPET_MEM: u64 = 0x240;
const CSR_DBG_LINK_PWR_MGMT: u64 = 0x250;
const CSR_MAC_ADDR0_OTP: u64 = 0x380;
const CSR_MAC_ADDR0_STRAP: u64 = 0x388;
const HBUS_TARG_PRPH_WADDR: u64 = 0x444;
const HBUS_TARG_PRPH_WDAT: u64 = 0x44c;
const HBUS_TARG_WRPTR: u64 = 0x460;
const RFH_Q0_FRBDCB_WIDX_TRG: u64 = 0x1c80;
const UREG_CPU_INIT_RUN: u32 = 0xa05c44;

const GP_MAC_CLOCK_READY: u32 = 1 << 0;
const GP_INIT_DONE: u32 = 1 << 2;
const GP_MAC_ACCESS_REQ: u32 = 1 << 3;
const GP_GOING_TO_SLEEP: u32 = 1 << 4;
const GP_RFKILL_SW: u32 = 1 << 27;

const RX_RING: usize = 256;
const RX_BUFS: usize = 128;
const CMD_SLOTS: usize = 32;
const TFD_WRAP: u32 = 256;
pub const TX_SLOTS: usize = 64;

pub static LOG: spin::Mutex<VecDeque<String>> = spin::Mutex::new(VecDeque::new());

pub fn log(s: String) {
    crate::serial_println!("wifi: {s}");
    let mut l = LOG.lock();
    if l.len() >= 80 {
        l.pop_front();
    }
    l.push_back(s);
}

#[macro_export]
macro_rules! wlog {
    ($($a:tt)*) => { $crate::iwl::log(alloc::format!($($a)*)) };
}

#[derive(Clone, Copy)]
pub struct Dma {
    pub phys: u64,
    pub virt: u64,
}

pub fn dma(bytes: usize) -> Option<Dma> {
    let pages = bytes.div_ceil(4096).max(1);
    let phys = pmm::alloc_contiguous(pages)?;
    let virt = vmm::phys_to_virt(phys);
    unsafe { core::ptr::write_bytes(virt as *mut u8, 0, pages * 4096) };
    Some(Dma { phys, virt })
}

impl Dma {
    fn w8(&self, off: usize, v: u8) {
        unsafe { core::ptr::write_volatile((self.virt + off as u64) as *mut u8, v) }
    }
    fn w16(&self, off: usize, v: u16) {
        unsafe { core::ptr::write_volatile((self.virt + off as u64) as *mut u16, v) }
    }
    fn w32(&self, off: usize, v: u32) {
        unsafe { core::ptr::write_volatile((self.virt + off as u64) as *mut u32, v) }
    }
    fn w64(&self, off: usize, v: u64) {
        unsafe { core::ptr::write_unaligned((self.virt + off as u64) as *mut u64, v) }
    }
    fn r16(&self, off: usize) -> u16 {
        unsafe { core::ptr::read_volatile((self.virt + off as u64) as *const u16) }
    }
    fn r32(&self, off: usize) -> u32 {
        unsafe { core::ptr::read_volatile((self.virt + off as u64) as *const u32) }
    }
    fn copy_in(&self, off: usize, d: &[u8]) {
        unsafe { core::ptr::copy_nonoverlapping(d.as_ptr(), (self.virt + off as u64) as *mut u8, d.len()) }
    }
    fn slice(&self, off: usize, len: usize) -> &[u8] {
        unsafe { core::slice::from_raw_parts((self.virt + off as u64) as *const u8, len) }
    }
}

/// A packet from the firmware (notification or command response).
pub struct Pkt {
    pub cmd: u8,
    pub group: u8,
    pub seq: u16,
    pub data: Vec<u8>,
}

/// Firmware image: sections split at the two separators, the PHY SKU word.
pub struct Fw {
    pub lmac: Vec<&'static [u8]>,
    pub umac: Vec<&'static [u8]>,
    pub paging: Vec<&'static [u8]>,
    pub phy_sku: u32,
    pub version: String,
}

pub fn parse_fw(d: &'static [u8]) -> Result<Fw, String> {
    if d.len() < 88 || d[0..4] != [0, 0, 0, 0] || &d[4..8] != b"IWL\n" {
        return Err("not an iwlwifi firmware file".into());
    }
    let version = String::from_utf8_lossy(&d[8..72]).trim_end_matches('\0').trim().into();
    let mut secs: Vec<(u32, &'static [u8])> = Vec::new();
    let mut phy_sku = 0;
    let mut o = 88;
    while o + 8 <= d.len() {
        let ty = u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
        let len = u32::from_le_bytes(d[o + 4..o + 8].try_into().unwrap()) as usize;
        let body = d.get(o + 8..o + 8 + len).ok_or("truncated firmware")?;
        match ty {
            19 | 24 if len >= 4 => secs.push((u32::from_le_bytes(body[..4].try_into().unwrap()), &body[4..])),
            23 if len >= 4 => phy_sku = u32::from_le_bytes(body[..4].try_into().unwrap()),
            _ => {}
        }
        o += 8 + ((len + 3) & !3);
    }
    let mut parts: [Vec<&'static [u8]>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut k = 0;
    for (off, data) in secs {
        if off == 0xffff_cccc || off == 0xaaaa_bbbb {
            k = (k + 1).min(2);
            continue;
        }
        parts[k].push(data);
    }
    let [lmac, umac, paging] = parts;
    if lmac.is_empty() || umac.is_empty() || lmac.len() > 64 || umac.len() > 64 || paging.len() > 64 {
        return Err(format!("unexpected firmware layout ({} / {} / {} sections)", lmac.len(), umac.len(), paging.len()));
    }
    Ok(Fw { lmac, umac, paging, phy_sku, version })
}

pub struct TxQ {
    pub id: u16,
    tfd: Dma,
    bc: Dma,
    bufs: Vec<Dma>,
    wp: u32,
    pub inflight: usize,
}

pub struct Iwl {
    regs: u64,
    pub hw_rev: u32,
    rx_free: Dma,
    rx_used: Dma,
    rx_stts: Dma,
    rbs: Vec<Dma>,
    rx_write: usize,
    rx_read: usize,
    cmdq: Dma,
    cmd_bufs: Dma,
    cmd_wp: u32,
    pub txq: Option<TxQ>,
    pub notes: VecDeque<Pkt>,
    pub alive: bool,
}

impl Iwl {
    pub fn rd(&self, off: u64) -> u32 {
        unsafe { core::ptr::read_volatile((self.regs + off) as *const u32) }
    }
    fn wr(&self, off: u64, v: u32) {
        unsafe { core::ptr::write_volatile((self.regs + off) as *mut u32, v) }
    }
    fn set(&self, off: u64, bits: u32) {
        self.wr(off, self.rd(off) | bits);
    }
    fn clear(&self, off: u64, bits: u32) {
        self.wr(off, self.rd(off) & !bits);
    }
    fn poll(&self, off: u64, mask: u32, want: u32, ms: u64) -> bool {
        let t0 = apic::now_ms();
        loop {
            if self.rd(off) & mask == want {
                return true;
            }
            if apic::now_ms() - t0 > ms {
                return false;
            }
            apic::delay_ms(1);
        }
    }

    fn grab_nic(&self) -> bool {
        self.set(CSR_GP_CNTRL, GP_MAC_ACCESS_REQ);
        self.poll(CSR_GP_CNTRL, GP_MAC_CLOCK_READY | GP_GOING_TO_SLEEP, GP_MAC_CLOCK_READY, 15)
    }
    fn release_nic(&self) {
        self.clear(CSR_GP_CNTRL, GP_MAC_ACCESS_REQ);
    }
    fn write_prph(&self, addr: u32, v: u32) -> bool {
        if !self.grab_nic() {
            return false;
        }
        self.wr(HBUS_TARG_PRPH_WADDR, (addr & 0x00ff_ffff) | (3 << 24));
        self.wr(HBUS_TARG_PRPH_WDAT, v);
        self.release_nic();
        true
    }

    /// Diagnostic register snapshot.
    pub fn regs_text(&self) -> String {
        format!(
            "int {:#x} gp {:#x} reset {:#x} gp1 {:#x} ifcfg {:#x}",
            self.rd(CSR_INT),
            self.rd(CSR_GP_CNTRL),
            self.rd(CSR_RESET),
            self.rd(CSR_UCODE_DRV_GP1),
            self.rd(CSR_HW_IF_CONFIG)
        )
    }

    /// The card's MAC address (strap value, else OTP).
    pub fn mac(&self) -> [u8; 6] {
        let flip = |a0: u32, a1: u32| {
            let (x, y) = (a0.to_le_bytes(), a1.to_le_bytes());
            [x[3], x[2], x[1], x[0], y[1], y[0]]
        };
        let ok = |m: &[u8; 6]| m[0] & 1 == 0 && *m != [0; 6] && *m != [0xff; 6];
        if !self.grab_nic() {
            return [0; 6];
        }
        let mut m = flip(self.rd(CSR_MAC_ADDR0_STRAP), self.rd(CSR_MAC_ADDR0_STRAP + 4));
        if !ok(&m) {
            m = flip(self.rd(CSR_MAC_ADDR0_OTP), self.rd(CSR_MAC_ADDR0_OTP + 4));
        }
        self.release_nic();
        if ok(&m) {
            m
        } else {
            [0; 6]
        }
    }

    /// Reset the card, load the firmware and wait for its ALIVE message.
    pub fn start(regs: u64, fw: &Fw) -> Result<Iwl, String> {
        let mut t = Iwl {
            regs,
            hw_rev: 0,
            rx_free: dma(RX_RING * 8).ok_or("out of memory")?,
            rx_used: dma(RX_RING * 4).ok_or("out of memory")?,
            rx_stts: dma(64).ok_or("out of memory")?,
            rbs: Vec::new(),
            rx_write: 0,
            rx_read: 0,
            cmdq: dma(CMD_SLOTS * 256).ok_or("out of memory")?,
            cmd_bufs: dma(CMD_SLOTS * 512).ok_or("out of memory")?,
            cmd_wp: 0,
            txq: None,
            notes: VecDeque::new(),
            alive: false,
        };
        for _ in 0..RX_BUFS {
            t.rbs.push(dma(4096).ok_or("out of memory")?);
        }
        let hw = t.rd(CSR_HW_REV);
        if hw == 0xffff_ffff {
            return Err("the card does not answer (powered down?)".into());
        }
        t.hw_rev = (hw & 0xfff0) | ((hw & 3) << 2);

        // software reset
        t.set(CSR_RESET, 1 << 7);
        apic::delay_ms(6);

        // prepare_card_hw: NIC_READY handshake
        let mut ready = false;
        'outer: for iter in 0..10 {
            for _ in 0..(if iter == 0 { 1 } else { 150 }) {
                t.set(CSR_HW_IF_CONFIG, 1 << 22);
                if t.poll(CSR_HW_IF_CONFIG, 1 << 22, 1 << 22, 1) {
                    t.set(CSR_MBOX_SET, 1 << 5);
                    ready = true;
                    break 'outer;
                }
                if iter == 0 {
                    t.set(CSR_DBG_LINK_PWR_MGMT, 1 << 31);
                    apic::delay_ms(2);
                }
            }
            t.set(CSR_HW_IF_CONFIG, 1 << 27); // PREPARE
            apic::delay_ms(25);
        }
        if !ready {
            return Err(format!("the card did not become ready ({})", t.regs_text()));
        }
        if t.rd(CSR_GP_CNTRL) & GP_RFKILL_SW == 0 {
            crate::wlog!("radio switch reports OFF (rfkill); continuing");
        }
        t.wr(CSR_INT, 0xffff_ffff);
        t.wr(CSR_INT_MASK, 0);
        t.wr(CSR_UCODE_DRV_GP1_CLR, (1 << 1) | (1 << 2));
        t.wr(CSR_INT, 0xffff_ffff);

        // APM init (gen2)
        t.set(CSR_GIO_CHICKEN, (1 << 29) | (1 << 23));
        t.set(CSR_DBG_HPET_MEM, 0xffff_0000);
        t.set(CSR_HW_IF_CONFIG, 1 << 19);
        t.set(CSR_GIO, 1 << 1); // L0s off
        t.set(CSR_GP_CNTRL, GP_INIT_DONE);
        if !t.poll(CSR_GP_CNTRL, GP_MAC_CLOCK_READY, GP_MAC_CLOCK_READY, 25) {
            return Err(format!("the card's clock did not start ({})", t.regs_text()));
        }

        // NIC config (MAC step/dash from the revision, radio from the PHY SKU)
        let sku = fw.phy_sku;
        let val = ((t.hw_rev >> 2) & 3) << 2 | (t.hw_rev & 3) | (sku & 3) << 10 | ((sku >> 2) & 3) << 14 | ((sku >> 4) & 3) << 12 | (1 << 9);
        let mask = 0xf | 0xc00 | 0x3000 | 0xc000 | (1 << 9) | (1 << 8);
        t.wr(CSR_HW_IF_CONFIG, (t.rd(CSR_HW_IF_CONFIG) & !mask) | val);

        // RX: post every buffer
        for i in 0..RX_BUFS {
            t.rx_free.w64(i * 8, t.rbs[i].phys | (i as u64 + 1));
        }
        t.rx_write = RX_BUFS;
        t.wr(RFH_Q0_FRBDCB_WIDX_TRG, (t.rx_write & !7) as u32);
        t.set(CSR_MAC_SHADOW_REG_CTRL, 0x800f_ffff);

        // context info
        let ci = dma(1920).ok_or("out of memory")?;
        ci.w16(0, t.hw_rev as u16);
        ci.w16(2, 0);
        ci.w16(4, (1920 / 4) as u16);
        ci.w32(8, 0x100 | (8 << 4) | (4 << 9)); // long TFDs, 256 RBDs, 4K buffers
        ci.w64(24, t.rx_free.phys);
        ci.w64(32, t.rx_used.phys);
        ci.w64(40, t.rx_stts.phys);
        ci.w64(48, t.cmdq.phys);
        ci.w8(56, 2); // 32 command slots
        let mut load = |base: usize, secs: &[&'static [u8]]| -> Result<(), String> {
            for (i, s) in secs.iter().enumerate() {
                let m = dma(s.len()).ok_or("out of memory for the firmware")?;
                m.copy_in(0, s);
                ci.w64(base + i * 8, m.phys);
            }
            Ok(())
        };
        load(320, &fw.umac)?;
        load(832, &fw.lmac)?;
        load(1344, &fw.paging)?;
        fence(Ordering::SeqCst);
        t.wr(CSR_CTXT_INFO_BA, ci.phys as u32);
        t.wr(CSR_CTXT_INFO_BA + 4, (ci.phys >> 32) as u32);
        if !t.write_prph(UREG_CPU_INIT_RUN, 1) {
            crate::wlog!("could not wake the card for CPU_INIT_RUN (continuing)");
        }

        // wait for ALIVE
        let t0 = apic::now_ms();
        while apic::now_ms() - t0 < 2000 {
            for p in t.poll_rx() {
                if p.cmd == 0x01 && p.group <= 1 {
                    let st = p.data.first().copied().unwrap_or(0) as u16 | (p.data.get(1).copied().unwrap_or(0) as u16) << 8;
                    if st != 0xcafe {
                        return Err(format!("the firmware reported a bad ALIVE status {st:#x}"));
                    }
                    t.alive = true;
                    return Ok(t);
                }
                t.notes.push_back(p);
            }
            sched::sleep_ms(5);
        }
        Err(format!("the firmware did not start ({})", t.regs_text()))
    }

    /// Collect packets the firmware wrote and give the buffers back.
    pub fn poll_rx(&mut self) -> Vec<Pkt> {
        let mut out = Vec::new();
        fence(Ordering::SeqCst);
        let closed = (self.rx_stts.r16(0) & 0xfff) as usize % RX_RING;
        let mut moved = false;
        while self.rx_read != closed {
            let vid = (self.rx_used.r32(self.rx_read * 4) & 0xfff) as usize;
            self.rx_read = (self.rx_read + 1) % RX_RING;
            if vid == 0 || vid > self.rbs.len() {
                continue;
            }
            let rb = self.rbs[vid - 1];
            let page = rb.slice(0, 4096);
            let mut off = 0;
            while off + 8 <= 4096 {
                let lf = u32::from_le_bytes(page[off..off + 4].try_into().unwrap());
                if lf == 0 || lf == 0x5555_0000 {
                    break;
                }
                let len = (lf & 0x3fff) as usize;
                if len < 4 || off + 4 + len > 4096 {
                    break;
                }
                out.push(Pkt {
                    cmd: page[off + 4],
                    group: page[off + 5],
                    seq: u16::from_le_bytes([page[off + 6], page[off + 7]]),
                    data: page[off + 8..off + 4 + len].to_vec(),
                });
                off += (len + 4 + 63) & !63;
            }
            // repost the buffer
            unsafe { core::ptr::write_bytes(rb.virt as *mut u8, 0, 64) };
            self.rx_free.w64(self.rx_write % RX_RING * 8, rb.phys | vid as u64);
            self.rx_write = (self.rx_write + 1) % RX_RING;
            moved = true;
        }
        if moved {
            fence(Ordering::SeqCst);
            self.wr(RFH_Q0_FRBDCB_WIDX_TRG, (self.rx_write & !7) as u32);
        }
        out
    }

    /// Send a host command and wait for its response.
    pub fn cmd(&mut self, group: u8, id: u8, data: &[u8]) -> Result<Vec<u8>, String> {
        let wp = self.cmd_wp;
        let slot = wp as usize % CMD_SLOTS;
        let seq = (wp & 0xff) as u16; // queue 0
        let total = 8 + data.len();
        if total > 512 {
            return Err("command too long".into());
        }
        let b = slot * 512;
        let hdr = [id, group, seq as u8, (seq >> 8) as u8, data.len() as u8, (data.len() >> 8) as u8, 0, 0];
        self.cmd_bufs.copy_in(b, &hdr);
        self.cmd_bufs.copy_in(b + 8, data);
        let tfd = slot * 256;
        unsafe { core::ptr::write_bytes((self.cmdq.virt + tfd as u64) as *mut u8, 0, 256) };
        let phys = self.cmd_bufs.phys + b as u64;
        let first = total.min(20);
        self.cmdq.w16(tfd + 2, first as u16);
        self.cmdq.w64(tfd + 4, phys);
        let mut n = 1;
        if total > first {
            self.cmdq.w16(tfd + 12, (total - first) as u16);
            self.cmdq.w64(tfd + 14, phys + first as u64);
            n = 2;
        }
        self.cmdq.w16(tfd, n);
        fence(Ordering::SeqCst);
        self.cmd_wp = (wp + 1) % TFD_WRAP;
        self.wr(HBUS_TARG_WRPTR, self.cmd_wp);
        let t0 = apic::now_ms();
        while apic::now_ms() - t0 < 2000 {
            for p in self.poll_rx() {
                if p.seq & 0x8000 == 0 && p.seq == seq && (p.seq >> 8) == 0 {
                    return Ok(p.data);
                }
                self.notes.push_back(p);
            }
            sched::sleep_ms(1);
        }
        Err(format!("command {group:x}:{id:02x} got no answer ({})", self.regs_text()))
    }

    /// Wait for a notification `group:id`, keeping the others.
    pub fn wait_note(&mut self, group: u8, id: u8, ms: u64) -> Option<Pkt> {
        let t0 = apic::now_ms();
        loop {
            if let Some(i) = self.notes.iter().position(|p| p.cmd == id && (p.group == group || (group <= 1 && p.group <= 1))) {
                return self.notes.remove(i);
            }
            let ps = self.poll_rx();
            self.notes.extend(ps);
            if apic::now_ms() - t0 > ms {
                return None;
            }
            sched::sleep_ms(2);
        }
    }

    /// Allocate the TX queue for station `sta` (SCD_QUEUE_CONFIG v3).
    pub fn add_txq(&mut self, sta: u8, tid: u8) -> Result<(), String> {
        let tfd = dma(TX_SLOTS * 256).ok_or("out of memory")?;
        let bc = dma(4096).ok_or("out of memory")?;
        let mut bufs = Vec::new();
        for _ in 0..TX_SLOTS {
            bufs.push(dma(4096).ok_or("out of memory")?);
        }
        let mut c = Vec::new();
        c.extend_from_slice(&0u32.to_le_bytes()); // IWL_SCD_QUEUE_ADD
        c.extend_from_slice(&(1u32 << sta).to_le_bytes());
        c.extend_from_slice(&[tid, 0, 0, 0]);
        c.extend_from_slice(&0u32.to_le_bytes()); // flags
        c.extend_from_slice(&3u32.to_le_bytes()); // 64 entries
        c.extend_from_slice(&bc.phys.to_le_bytes());
        c.extend_from_slice(&tfd.phys.to_le_bytes());
        let r = self.cmd(5, 0x17, &c)?;
        if r.len() < 6 {
            return Err("bad queue answer".into());
        }
        let id = u16::from_le_bytes([r[0], r[1]]);
        let wp = u16::from_le_bytes([r[4], r[5]]) as u32 % TFD_WRAP;
        crate::wlog!("TX queue {id} (write pointer {wp})");
        self.txq = Some(TxQ { id, tfd, bc, bufs, wp, inflight: 0 });
        Ok(())
    }

    /// Queue one 802.11 frame (header + body) at a fixed rate.
    pub fn tx(&mut self, frame: &[u8], rate: u32) -> Result<(), String> {
        let Some(q) = self.txq.as_mut() else { return Err("no TX queue".into()) };
        if q.inflight >= TX_SLOTS - 2 {
            return Err("TX queue full".into());
        }
        if frame.len() + 24 > 4096 || frame.len() < 24 {
            return Err("bad frame length".into());
        }
        let slot = q.wp as usize % TX_SLOTS;
        let buf = q.bufs[slot];
        let seq = ((q.id & 0x1f) << 8) | (q.wp as u16 & 0xff);
        let mut c = Vec::with_capacity(24 + frame.len());
        c.extend_from_slice(&[0x1c, 0, seq as u8, (seq >> 8) as u8]);
        c.extend_from_slice(&(frame.len() as u16).to_le_bytes());
        c.extend_from_slice(&0u16.to_le_bytes()); // offload assist
        c.extend_from_slice(&(1u32 | 2).to_le_bytes()); // CMD_RATE | ENCRYPT_DIS
        c.extend_from_slice(&[0u8; 8]); // dram info
        c.extend_from_slice(&rate.to_le_bytes());
        c.extend_from_slice(frame);
        buf.copy_in(0, &c);
        let t = slot * 256;
        unsafe { core::ptr::write_bytes((q.tfd.virt + t as u64) as *mut u8, 0, 256) };
        let hdr_end = 24 + 24; // tx command + MAC header
        let tbs: [(u64, usize); 3] = [(0, 20), (20, hdr_end - 20), (hdr_end as u64, c.len() - hdr_end)];
        let mut n = 0;
        for (off, len) in tbs {
            if len == 0 {
                continue;
            }
            q.tfd.w16(t + 2 + n * 10, len as u16);
            q.tfd.w64(t + 4 + n * 10, buf.phys + off);
            n += 1;
        }
        q.tfd.w16(t, n as u16);
        let filled = 2 + n * 10;
        let chunks = filled.div_ceil(64) - 1;
        q.bc.w16(slot * 2, (frame.len().div_ceil(4) | chunks << 12) as u16);
        fence(Ordering::SeqCst);
        q.wp = (q.wp + 1) % TFD_WRAP;
        q.inflight += 1;
        let v = q.wp | (q.id as u32) << 16;
        self.wr(HBUS_TARG_WRPTR, v);
        Ok(())
    }
}
