//! Intel Wi-Fi (AX201 and the 22000 family): finding networks, joining them
//! (open or WPA2-Personal), and carrying IP traffic for the network stack.
//!
//! `iwl.rs` boots the firmware and moves packets; this file speaks the
//! firmware's command language (PHY, MAC, binding and station contexts, TX
//! queue, session protection) and 802.11 itself: networks are found by
//! listening for beacons channel by channel, then open authentication,
//! association, the WPA2 4-way handshake (wpa.rs) and CCMP in software.
//! The firmware enforces the radio rules (it only transmits where the
//! regulatory data allows); QuartzOS never transmits during the scan.
//!
//! Limits: WPA3-only (SAE) and enterprise networks are not supported; legacy
//! rates only (no 802.11n/ac/ax yet), so throughput is modest.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::iwl::{self, Iwl};
use crate::wlog;
use crate::{apic, bootfs, memfs, net, pci, sched, vmm, wpa};

const FIRMWARE: &str = "linux/lib/firmware/iwlwifi-QuZ-a0-hr-b0-77.ucode";
const SAVED: &str = "home/.config/wifi";
const CHANNELS: &[u8] = &[1, 6, 11, 2, 3, 4, 5, 7, 8, 9, 10, 12, 13, 36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144, 149, 153, 157, 161, 165];

#[derive(Clone)]
pub struct Ap {
    pub ssid: String,
    pub bssid: [u8; 6],
    pub ch: u8,
    pub signal: i8,
    pub sec: Sec,
    cap: u16,
    bi: u16,
    dtim: u8,
    rates: Vec<u8>,
    group: [u8; 4],
}

#[derive(Clone, Copy, PartialEq)]
pub enum Sec {
    Open,
    Wpa2,
    Wpa3Only,
    Unsupported,
}

impl Sec {
    fn name(self) -> &'static str {
        match self {
            Sec::Open => "open",
            Sec::Wpa2 => "WPA2",
            Sec::Wpa3Only => "WPA3",
            Sec::Unsupported => "other",
        }
    }
}

pub enum Req {
    Scan,
    Connect(String, String),
    Disconnect,
}

struct Status {
    state: &'static str,
    card: String,
    ssid: String,
    detail: String,
    aps: Vec<Ap>,
}

static STATUS: spin::Mutex<Status> = spin::Mutex::new(Status { state: "off", card: String::new(), ssid: String::new(), detail: String::new(), aps: Vec::new() });
static REQS: spin::Mutex<VecDeque<Req>> = spin::Mutex::new(VecDeque::new());
static DEV: spin::Mutex<Option<pci::Device>> = spin::Mutex::new(None);

fn set(state: &'static str, detail: String) {
    let mut s = STATUS.lock();
    s.state = state;
    s.detail = detail;
}

fn card_name(id: u16) -> &'static str {
    match id {
        0xa0f0 | 0x02f0 | 0x06f0 | 0x34f0 | 0x4df0 | 0x3df0 | 0x43f0 => "Intel Wi-Fi 6 AX201",
        0x51f0 | 0x54f0 | 0x7af0 | 0x7a70 => "Intel Wi-Fi 6E AX211",
        0x2723 => "Intel Wi-Fi 6 AX200",
        0x2725 => "Intel Wi-Fi 6E AX210",
        _ => "Intel wireless card",
    }
}

/// Boot: find the card (no hardware writes here).
pub fn init() {
    let Some(d) = pci::find_class(0x02, 0x80).into_iter().find(|d| d.vendor == 0x8086) else { return };
    let mut s = STATUS.lock();
    s.card = format!("{} (8086:{:04x})", card_name(d.device), d.device);
    s.state = "off";
    s.detail = String::from("turn it on in Settings > Network (or: wifi scan)");
    drop(s);
    crate::serial_println!("wifi: {:02x}:{:02x}.{} {}", d.bus, d.dev, d.func, card_name(d.device));
    *DEV.lock() = Some(d);
}

pub fn present() -> bool {
    DEV.lock().is_some()
}

pub fn request(r: Req) {
    REQS.lock().push_back(r);
}

/// `wifi=state|card|ssid|detail` and one `wifiap=ssid|bssid|channel|signal|security` per network.
pub fn info_lines() -> String {
    if !present() {
        return String::new();
    }
    let s = STATUS.lock();
    let clean = |t: &str| t.replace(['|', '\n'], " ");
    let mut o = format!("wifi={}|{}|{}|{}\n", s.state, clean(&s.card), clean(&s.ssid), clean(&s.detail));
    for a in &s.aps {
        o.push_str(&format!("wifiap={}|{}|{}|{}|{}\n", clean(&a.ssid), mac_str(&a.bssid), a.ch, a.signal, a.sec.name()));
    }
    o
}

pub fn log_text() -> String {
    let l = iwl::LOG.lock();
    let mut s = String::new();
    for x in l.iter() {
        s.push_str(x);
        s.push('\n');
    }
    s
}

fn mac_str(m: &[u8; 6]) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

// ------------------------------------------------------------- driver

struct Keys {
    kck: Vec<u8>,
    kek: Vec<u8>,
    tk: Vec<u8>,
    gtk: [Option<Vec<u8>>; 4],
    pn: u64,
}

struct Link {
    ap: Ap,
    pmk: Option<[u8; 32]>,
    snonce: [u8; 32],
    anonce: [u8; 32],
    keys: Option<Keys>,
    iface: Option<usize>,
    eapol_ver: u8,
    /// last time a beacon of the network was seen
    since: u64,
    aid: u16,
}

struct Drv {
    t: Iwl,
    mac: [u8; 6],
    sku: u32,
    ch: u8,
    seq: u16,
    link: Option<Link>,
    /// last beacon of the joined network: (tsf, gp2, dtim count)
    last_beacon: (u64, u32, u8),
    retry: Option<(String, String, u64, u32)>,
}

fn rate_for(ch: u8, data: bool) -> u32 {
    // rate_n_flags v2: antenna A, 20 MHz
    match (ch <= 14, data) {
        (true, false) => 0x4000,  // 1 Mbps CCK
        (true, true) => 0x4102,   // 12 Mbps OFDM
        (false, false) => 0x4100, // 6 Mbps OFDM
        (false, true) => 0x4102,
    }
}

impl Drv {
    fn c(&mut self, group: u8, id: u8, data: &[u8]) -> Result<Vec<u8>, String> {
        self.t.cmd(group, id, data)
    }

    fn mvm_init(&mut self) -> Result<(), String> {
        self.c(2, 0x03, &2u32.to_le_bytes())?; // INIT_EXTENDED_CFG: NVM
        self.c(0xc, 0x00, &[0; 4])?; // NVM_ACCESS_COMPLETE
        if self.t.wait_note(1, 0x04, 3000).is_none() {
            return Err(format!("the firmware did not finish initialising ({})", self.t.regs_text()));
        }
        let tx_ant = (self.sku >> 16) & 0xf;
        self.c(1, 0x98, &tx_ant.max(1).to_le_bytes())?; // TX_ANT_CONFIGURATION
        self.c(1, 0x9b, &[1, 0, 0, 0, 0, 0, 0, 0])?; // BT_CONFIG: coexistence on
        self.c(1, 0x77, &[0, 0, 0, 0])?; // DEVICE_POWER: always on
        let _ = self.c(1, 0xc8, &[0x5a, 0x5a, 0, 0]); // MCC "ZZ" (world rules)
        // contexts: PHY 0 on channel 1, RLC, MAC 0 (station), binding
        self.phy(1, 1)?;
        self.rlc()?;
        self.mac_ctx(1, [0; 6], 1, false)?;
        let mut b = Vec::new();
        for v in [0u32, 1, 0, 0xffff_ffff, 0xffff_ffff, 0, 0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        self.c(1, 0x2b, &b)?; // BINDING add
        Ok(())
    }

    fn phy(&mut self, action: u32, ch: u8) -> Result<(), String> {
        let band = if ch <= 14 { 1 } else { 0 };
        let mut d = Vec::new();
        d.extend_from_slice(&0u32.to_le_bytes());
        d.extend_from_slice(&action.to_le_bytes());
        d.extend_from_slice(&[band, ch, 0, 0, 0, 0, 0, 0]);
        for _ in 0..4 {
            d.extend_from_slice(&0u32.to_le_bytes()); // lmac, rx chain (reserved), dsp, reserved
        }
        self.c(1, 0x08, &d)?;
        self.ch = ch;
        Ok(())
    }

    fn rlc(&mut self) -> Result<(), String> {
        let rx = (self.sku >> 20) & 0xf;
        let chains = (rx << 1) | (1 << 10) | ((rx.count_ones().max(1)) << 12);
        let mut d = Vec::new();
        d.extend_from_slice(&0u32.to_le_bytes());
        d.extend_from_slice(&chains.to_le_bytes());
        d.extend_from_slice(&[0u8; 4 + 16 + 4]);
        self.c(5, 0x08, &d).map(|_| ())
    }

    fn mac_ctx(&mut self, action: u32, bssid: [u8; 6], ch: u8, assoc: bool) -> Result<(), String> {
        let mut d = vec![0u8; 148];
        let put = |d: &mut Vec<u8>, o: usize, v: u32| d[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut d, 4, action);
        put(&mut d, 8, 5); // BSS station
        d[16..22].copy_from_slice(&self.mac);
        d[24..30].copy_from_slice(&bssid);
        put(&mut d, 32, if ch <= 14 { 0xf } else { 0 });
        put(&mut d, 36, 0xff);
        put(&mut d, 48, 1 << 4); // short slot
        let filter = 4 | 8 | 16 | if assoc { 0 } else { 64 }; // group, no hw decrypt, beacons
        put(&mut d, 52, filter);
        put(&mut d, 56, 1); // update EDCA
        // EDCA per gen2 FIFO: 1 BK, 2 BE, 3 VI, 4 VO
        for (fifo, cwmin, cwmax, aifs, txop) in [(1usize, 15u16, 1023u16, 7u8, 0u16), (2, 15, 1023, 3, 0), (3, 7, 15, 2, 94), (4, 3, 7, 2, 47)] {
            let o = 60 + fifo * 8;
            d[o..o + 2].copy_from_slice(&cwmin.to_le_bytes());
            d[o + 2..o + 4].copy_from_slice(&cwmax.to_le_bytes());
            d[o + 4] = aifs;
            d[o + 5] = 1 << fifo;
            d[o + 6..o + 8].copy_from_slice(&txop.to_le_bytes());
        }
        if assoc {
            if let Some(l) = &self.link {
                let bi = l.ap.bi.max(1) as u32;
                let dtim = l.ap.dtim.max(1) as u32;
                let (tsf, gp2, count) = self.last_beacon;
                put(&mut d, 100, 1);
                let wait = count as u64 * bi as u64 * 1024;
                put(&mut d, 104, gp2.wrapping_add(wait as u32));
                d[108..116].copy_from_slice(&(tsf + wait).to_le_bytes());
                put(&mut d, 116, bi);
                put(&mut d, 124, bi * dtim);
                put(&mut d, 132, 10);
                put(&mut d, 136, l.aid as u32);
            }
        }
        self.c(1, 0x28, &d).map(|_| ())
    }

    fn session(&mut self, action: u32, tu: u32) -> Result<(), String> {
        let mut d = Vec::new();
        for v in [0u32, action, 0, tu, 1, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        self.c(3, 0x05, &d).map(|_| ())
    }

    fn add_sta(&mut self, modify: bool, addr: [u8; 6], aid: u16) -> Result<(), String> {
        let mut d = vec![0u8; 48];
        d[0] = modify as u8;
        d[2..4].copy_from_slice(&0xffffu16.to_le_bytes());
        d[8..14].copy_from_slice(&addr);
        d[16] = 0; // station 0 = the access point
        d[36..38].copy_from_slice(&aid.to_le_bytes());
        let r = self.c(1, 0x18, &d)?;
        let st = r.first().copied().unwrap_or(0);
        if st != 1 {
            return Err(format!("the firmware refused the station ({st})"));
        }
        Ok(())
    }

    fn frame(&mut self, fc: [u8; 2], a1: [u8; 6], a3: [u8; 6], body: &[u8]) -> Vec<u8> {
        let mut f = Vec::with_capacity(24 + body.len());
        f.extend_from_slice(&fc);
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(&a1);
        f.extend_from_slice(&self.mac);
        f.extend_from_slice(&a3);
        self.seq = (self.seq + 1) & 0xfff;
        f.extend_from_slice(&(self.seq << 4).to_le_bytes());
        f.extend_from_slice(body);
        f
    }

    fn send_mgmt(&mut self, fc: [u8; 2], bssid: [u8; 6], body: &[u8]) -> Result<(), String> {
        let f = self.frame(fc, bssid, bssid, body);
        let r = rate_for(self.ch, false);
        self.t.tx(&f, r)
    }
}

/// A received 802.11 frame from an RX_MPDU notification.
struct Rx {
    frame: Vec<u8>,
    signal: i8,
    gp2: u32,
}

fn parse_mpdu(d: &[u8]) -> Option<Rx> {
    const DESC: usize = 52;
    if d.len() < DESC + 24 {
        return None;
    }
    let len = le16(d, 0) as usize;
    let flags2 = d[3];
    let status = u32::from_le_bytes(d[20..24].try_into().unwrap());
    if status & 3 != 3 {
        return None; // CRC or overrun error
    }
    let mut f = d.get(DESC..DESC + len)?.to_vec();
    if flags2 & 0x20 != 0 && f.len() > 28 {
        // the firmware padded a 26-byte (QoS) header to 28
        let hl = hdr_len(&f);
        if hl % 4 != 0 && f.len() > hl + 2 {
            f.drain(hl..hl + 2);
        }
    }
    let (ea, eb) = (d[36], d[37]);
    let e = match (ea, eb) {
        (0, 0) => 100,
        (0, x) | (x, 0) => x,
        (x, y) => x.min(y),
    };
    let gp2 = u32::from_le_bytes(d[40..44].try_into().unwrap());
    Some(Rx { frame: f, signal: -(e.min(127) as i8), gp2 })
}

fn hdr_len(f: &[u8]) -> usize {
    let (ty, sub) = ((f[0] >> 2) & 3, f[0] >> 4);
    let mut l = 24;
    if ty == 2 {
        if f[1] & 3 == 3 {
            l += 6;
        }
        if sub & 8 != 0 {
            l += 2;
        }
    }
    l
}

fn ies(b: &[u8]) -> Vec<(u8, &[u8])> {
    let mut v = Vec::new();
    let mut i = 0;
    while i + 2 <= b.len() {
        let (id, l) = (b[i], b[i + 1] as usize);
        let Some(d) = b.get(i + 2..i + 2 + l) else { break };
        v.push((id, d));
        i += 2 + l;
    }
    v
}

/// A beacon or probe response -> network.
fn parse_beacon(rx: &Rx, ch_now: u8) -> Option<(Ap, u64, u8)> {
    let f = &rx.frame;
    if f.len() < 36 || f[0] & 0x0c != 0 || !(f[0] >> 4 == 8 || f[0] >> 4 == 5) {
        return None;
    }
    let bssid: [u8; 6] = f[16..22].try_into().unwrap();
    let tsf = u64::from_le_bytes(f[24..32].try_into().unwrap());
    let bi = le16(f, 32);
    let cap = le16(f, 34);
    let (mut ssid, mut ch, mut rates, mut rsn, mut dtim, mut dtim_count, mut wpa1) = (String::new(), ch_now, Vec::new(), None, 1u8, 0u8, false);
    for (id, d) in ies(&f[36..]) {
        match id {
            0 => ssid = String::from_utf8_lossy(d).into_owned(),
            1 | 50 => {
                rates.push(id);
                rates.push(d.len() as u8);
                rates.extend_from_slice(d);
            }
            3 if !d.is_empty() => ch = d[0],
            5 if d.len() >= 2 => {
                dtim_count = d[0];
                dtim = d[1];
            }
            48 => rsn = Some(d.to_vec()),
            221 if d.len() >= 4 && d[..4] == [0x00, 0x50, 0xf2, 0x01] => wpa1 = true,
            _ => {}
        }
    }
    let mut group = [0, 0x0f, 0xac, 4];
    let sec = match rsn {
        Some(r) if r.len() >= 8 => {
            group.copy_from_slice(&r[2..6]);
            let mut i = 6;
            let mut ccmp = false;
            let n = le16(&r, i) as usize;
            i += 2;
            for k in 0..n {
                if r.get(i + 4 * k..i + 4 * k + 4) == Some(&[0, 0x0f, 0xac, 4][..]) {
                    ccmp = true;
                }
            }
            i += 4 * n;
            let (mut psk, mut sae) = (false, false);
            if i + 2 <= r.len() {
                let m = le16(&r, i) as usize;
                i += 2;
                for k in 0..m {
                    match r.get(i + 4 * k..i + 4 * k + 4) {
                        Some([0, 0x0f, 0xac, 2]) => psk = true,
                        Some([0, 0x0f, 0xac, 8]) => sae = true,
                        _ => {}
                    }
                }
                i += 4 * m;
            }
            let mfpr = r.get(i..i + 2).is_some_and(|c| c[0] & 0x40 != 0);
            if psk && ccmp && group[3] == 4 && !mfpr {
                Sec::Wpa2
            } else if sae {
                Sec::Wpa3Only
            } else {
                Sec::Unsupported
            }
        }
        _ if wpa1 || cap & 0x10 != 0 => Sec::Unsupported,
        _ => Sec::Open,
    };
    let ap = Ap { ssid, bssid, ch, signal: rx.signal, sec, cap, bi, dtim, rates, group };
    Some((ap, tsf, dtim_count))
}

impl Drv {
    /// Handle firmware notifications; returns the frames received.
    fn pump(&mut self) -> Vec<Rx> {
        let mut pkts: Vec<iwl::Pkt> = self.t.notes.drain(..).collect();
        pkts.extend(self.t.poll_rx());
        let mut out = Vec::new();
        for p in pkts {
            match (p.group, p.cmd) {
                (0 | 1, 0xc1) => {
                    if let Some(rx) = parse_mpdu(&p.data) {
                        out.push(rx);
                    }
                }
                (0 | 1, 0x1c) => {
                    if let Some(q) = self.t.txq.as_mut() {
                        q.inflight = q.inflight.saturating_sub(1);
                    }
                    let st = p.data.get(40).copied().unwrap_or(1);
                    if st != 1 && st != 2 {
                        wlog!("a frame was not delivered (status {st:#x})");
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn scan(&mut self) -> Result<(), String> {
        set("scanning", "looking for networks".into());
        let mut found: Vec<Ap> = Vec::new();
        for &ch in CHANNELS {
            self.phy(2, ch)?;
            let _ = self.session(3, 0);
            self.session(1, 120)?;
            let t0 = apic::now_ms();
            while apic::now_ms() - t0 < 130 {
                for rx in self.pump() {
                    if let Some((ap, _, _)) = parse_beacon(&rx, ch) {
                        if ap.ssid.is_empty() || ap.ssid.bytes().all(|b| b == 0) {
                            continue;
                        }
                        match found.iter_mut().find(|a| a.bssid == ap.bssid) {
                            Some(a) => a.signal = a.signal.max(ap.signal),
                            None => found.push(ap),
                        }
                    }
                }
                sched::sleep_ms(5);
            }
        }
        let _ = self.session(3, 0);
        found.sort_by(|a, b| b.signal.cmp(&a.signal));
        wlog!("scan: {} networks", found.len());
        let n = found.len();
        let mut s = STATUS.lock();
        s.aps = found;
        if self.link.is_none() {
            s.state = "ready";
            s.detail = format!("{n} networks found");
        }
        Ok(())
    }

    fn wait_mgmt(&mut self, subtype: u8, ms: u64) -> Option<Vec<u8>> {
        let bssid = self.link.as_ref()?.ap.bssid;
        let t0 = apic::now_ms();
        while apic::now_ms() - t0 < ms {
            for rx in self.pump() {
                let f = &rx.frame;
                if f.len() >= 24 && f[0] & 0x0c == 0 && f[0] >> 4 == subtype && f[4..10] == self.mac && f[10..16] == bssid {
                    return Some(f.clone());
                }
                if let Some((ap, tsf, cnt)) = parse_beacon(&rx, self.ch) {
                    if ap.bssid == bssid {
                        self.last_beacon = (tsf, rx.gp2, cnt);
                    }
                }
            }
            sched::sleep_ms(2);
        }
        None
    }

    fn connect(&mut self, ssid: &str, pass: &str) -> Result<(), String> {
        self.disconnect("switching network");
        let pick = |aps: &[Ap]| aps.iter().filter(|a| a.ssid == ssid).max_by_key(|a| a.signal).cloned();
        let mut ap = pick(&STATUS.lock().aps);
        if ap.is_none() {
            self.scan()?;
            ap = pick(&STATUS.lock().aps);
        }
        let ap = ap.ok_or_else(|| format!("no network called \"{ssid}\" in range"))?;
        let pmk = match ap.sec {
            Sec::Open => None,
            Sec::Wpa2 => {
                if pass.len() < 8 || pass.len() > 63 {
                    return Err("a WPA2 password has 8 to 63 characters".into());
                }
                Some(wpa::pmk(pass.as_bytes(), ssid.as_bytes()))
            }
            Sec::Wpa3Only => return Err("this network only allows WPA3, which is not supported yet".into()),
            Sec::Unsupported => return Err("this network uses a security type QuartzOS does not support yet (WEP, TKIP or enterprise)".into()),
        };
        {
            let mut s = STATUS.lock();
            s.state = "connecting";
            s.ssid = ssid.to_string();
            s.detail = format!("joining on channel {}", ap.ch);
        }
        wlog!("joining {} ({}) on channel {}, {}", ssid, mac_str(&ap.bssid), ap.ch, ap.sec.name());
        self.link = Some(Link { ap: ap.clone(), pmk, snonce: [0; 32], anonce: [0; 32], keys: None, iface: None, eapol_ver: 1, since: apic::now_ms(), aid: 0 });
        self.phy(2, ap.ch)?;
        self.mac_ctx(2, ap.bssid, ap.ch, false)?;
        self.add_sta(false, ap.bssid, 0)?;
        if self.t.txq.is_none() {
            self.t.add_txq(0, 8)?;
        }
        let _ = self.session(3, 0);
        self.session(1, 1000)?;

        // open-system authentication
        let mut ok = false;
        for _ in 0..3 {
            self.send_mgmt([0xb0, 0], ap.bssid, &[0, 0, 1, 0, 0, 0])?;
            if let Some(f) = self.wait_mgmt(0xb, 400) {
                let st = if f.len() >= 30 { le16(&f, 28) } else { 1 };
                if st != 0 {
                    return Err(format!("the network refused authentication (status {st})"));
                }
                ok = true;
                break;
            }
        }
        if !ok {
            return Err("the access point did not answer (too far away?)".into());
        }
        // association
        let mut cap: u16 = 0x0001 | if ap.ch <= 14 { 0x0400 } else { 0 };
        let mut body = Vec::new();
        if ap.cap & 0x0100 != 0 {
            cap |= 0x0100;
        }
        body.extend_from_slice(&cap.to_le_bytes());
        body.extend_from_slice(&10u16.to_le_bytes());
        body.push(0);
        body.push(ssid.len() as u8);
        body.extend_from_slice(ssid.as_bytes());
        if ap.rates.is_empty() {
            body.extend_from_slice(if ap.ch <= 14 { &[1, 8, 0x82, 0x84, 0x8b, 0x96, 0x0c, 0x12, 0x18, 0x24] } else { &[1, 8, 0x8c, 0x12, 0x98, 0x24, 0xb0, 0x48, 0x60, 0x6c] });
        } else {
            body.extend_from_slice(&ap.rates);
        }
        if ap.cap & 0x0100 != 0 {
            body.extend_from_slice(&[33, 2, 0, 20]); // power capability
            body.extend_from_slice(&[36, 8, 36, 4, 52, 4, 100, 12, 149, 5]); // supported channels
        }
        if ap.sec == Sec::Wpa2 {
            body.extend_from_slice(&rsn_ie(&ap.group));
        }
        let mut assoc = None;
        for _ in 0..3 {
            self.send_mgmt([0x00, 0], ap.bssid, &body)?;
            if let Some(f) = self.wait_mgmt(0x1, 500) {
                assoc = Some(f);
                break;
            }
        }
        let f = assoc.ok_or("the access point did not answer the association request")?;
        if f.len() < 30 {
            return Err("bad association answer".into());
        }
        let st = le16(&f, 26);
        if st != 0 {
            return Err(format!("the network refused to associate (status {st})"));
        }
        let aid = le16(&f, 28) & 0x3fff;
        wlog!("associated, AID {aid}");
        if let Some(l) = self.link.as_mut() {
            l.aid = aid;
        }
        self.mac_ctx(2, ap.bssid, ap.ch, true)?;
        self.add_sta(true, ap.bssid, aid)?;
        if ap.sec == Sec::Open {
            self.link_up();
        } else {
            set("connecting", "checking the password".into());
        }
        Ok(())
    }

    fn link_up(&mut self) {
        let mac = self.mac;
        let Some(l) = self.link.as_mut() else { return };
        if l.iface.is_none() {
            l.iface = Some(net::add_iface("wlan0", mac));
        }
        let ssid = l.ap.ssid.clone();
        wlog!("connected to {ssid}");
        let mut s = STATUS.lock();
        s.state = "connected";
        s.ssid = ssid;
        s.detail = format!("channel {}, signal {} dBm", l.ap.ch, l.ap.signal);
    }

    fn disconnect(&mut self, why: &str) {
        let Some(l) = self.link.take() else { return };
        if let Some(i) = l.iface {
            net::remove_iface(i);
        }
        let _ = self.send_mgmt([0xc0, 0], l.ap.bssid, &[3, 0]); // deauth: leaving
        let _ = self.mac_ctx(2, [0; 6], self.ch, false);
        let _ = self.session(3, 0);
        wlog!("disconnected: {why}");
        set("ready", why.to_string());
    }
}

fn rsn_ie(group: &[u8; 4]) -> Vec<u8> {
    let mut v = vec![48, 20, 1, 0];
    v.extend_from_slice(group);
    v.extend_from_slice(&[1, 0, 0, 0x0f, 0xac, 4, 1, 0, 0, 0x0f, 0xac, 2, 0, 0]);
    v
}

fn be16(b: &[u8], o: usize) -> usize {
    (b[o] as usize) << 8 | b[o + 1] as usize
}

fn key_frame(kck: &[u8], ver: u8, ki: u16, replay: &[u8], nonce: &[u8], data: &[u8]) -> Vec<u8> {
    let len = 95 + data.len();
    let mut e = vec![ver, 3, (len >> 8) as u8, len as u8, 2, (ki >> 8) as u8, ki as u8, 0, 0];
    e.extend_from_slice(&replay[..8]);
    e.extend_from_slice(&nonce[..32]);
    e.extend_from_slice(&[0u8; 16 + 8 + 8 + 16]);
    e.extend_from_slice(&(data.len() as u16).to_be_bytes());
    e.extend_from_slice(data);
    let mic = wpa::eapol_mic(kck, &e);
    e[81..97].copy_from_slice(&mic);
    e
}

impl Drv {
    fn send_data(&mut self, dst: [u8; 6], ethertype: u16, payload: &[u8]) -> Result<(), String> {
        let Some(l) = self.link.as_ref() else { return Err("not connected".into()) };
        let bssid = l.ap.bssid;
        let mut body = vec![0xaa, 0xaa, 0x03, 0, 0, 0];
        body.extend_from_slice(&ethertype.to_be_bytes());
        body.extend_from_slice(payload);
        let hdr = self.frame([0x08, 0x01], bssid, dst, &[]);
        let ch = self.ch;
        let f = match self.link.as_mut().and_then(|l| l.keys.as_mut()).filter(|k| k.pn > 0 && !k.tk.is_empty()) {
            Some(k) if ethertype != 0x888e || k.gtk.iter().any(|g| g.is_some()) => {
                let f = wpa::ccmp_encrypt(&k.tk, &hdr, &body, k.pn, 0);
                k.pn += 1;
                f
            }
            _ => {
                let mut f = hdr;
                f.extend_from_slice(&body);
                f
            }
        };
        self.t.tx(&f, rate_for(ch, true))
    }

    fn on_data(&mut self, f: &[u8]) {
        let Some(l) = self.link.as_ref() else { return };
        if f.len() < 24 || f[1] & 3 != 2 || f[10..16] != l.ap.bssid {
            return; // only FromDS frames from our access point
        }
        let hl = hdr_len(f);
        let da: [u8; 6] = f[4..10].try_into().unwrap();
        let sa: [u8; 6] = f[16..22].try_into().unwrap();
        if sa == self.mac || f[0] >> 4 & 4 != 0 {
            return; // our own broadcast relayed back, or a null frame
        }
        let body: Vec<u8> = if f[1] & 0x40 != 0 {
            if hl != 24 {
                return; // protected QoS data: not advertised, not handled
            }
            let Some(k) = l.keys.as_ref() else { return };
            let group = da[0] & 1 != 0;
            let r = wpa::ccmp_decrypt(|id| if group { k.gtk[id as usize & 3].clone() } else { Some(k.tk.clone()) }, f);
            match r {
                Some((_, _, b)) => b,
                None => return,
            }
        } else {
            f[hl..].to_vec()
        };
        if body.len() < 8 || body[..6] != [0xaa, 0xaa, 0x03, 0, 0, 0] {
            return;
        }
        let ty = be16(&body, 6) as u16;
        if ty == 0x888e {
            let e = body[8..].to_vec();
            self.eapol(&e);
            return;
        }
        if let Some(i) = l.iface {
            if l.keys.is_none() && l.ap.sec != Sec::Open {
                return;
            }
            let mut eth = Vec::with_capacity(14 + body.len());
            eth.extend_from_slice(&da);
            eth.extend_from_slice(&sa);
            eth.extend_from_slice(&body[6..]);
            net::rx(i, &eth);
        }
    }

    fn eapol(&mut self, e: &[u8]) {
        if e.len() < 99 || e[1] != 3 {
            return;
        }
        let tot = (4 + be16(e, 2)).min(e.len());
        let e = &e[..tot];
        let ki = be16(e, 5) as u16;
        let replay = e[9..17].to_vec();
        let dlen = be16(e, 97).min(e.len() - 99);
        let kd = e[99..99 + dlen].to_vec();
        let mac = self.mac;
        let Some(l) = self.link.as_mut() else { return };
        let Some(pmk) = l.pmk else { return };
        l.eapol_ver = e[0];
        let ver = e[0];
        let bssid = l.ap.bssid;
        let pairwise = ki & 0x08 != 0;
        let has_mic = ki & 0x100 != 0;
        if pairwise && ki & 0x80 != 0 && !has_mic {
            // message 1: the access point's nonce
            l.anonce.copy_from_slice(&e[17..49]);
            let sn = crate::linux::random_bytes(32);
            l.snonce.copy_from_slice(&sn);
            let ptk = wpa::ptk(&pmk, &bssid, &mac, &l.anonce, &l.snonce);
            l.keys = Some(Keys { kck: ptk[..16].to_vec(), kek: ptk[16..32].to_vec(), tk: Vec::new(), gtk: [None, None, None, None], pn: 0 });
            let tk = ptk[32..48].to_vec();
            let group = l.ap.group;
            let m2 = key_frame(&ptk[..16], ver, 0x010a, &replay, &l.snonce, &rsn_ie(&group));
            if let Some(k) = l.keys.as_mut() {
                k.tk = tk; // installed after message 4 (pn stays 0 until then)
            }
            wlog!("password check: step 1 of 2");
            let _ = self.send_data(bssid, 0x888e, &m2);
            return;
        }
        let Some(k) = l.keys.as_ref() else { return };
        if !has_mic || wpa::eapol_mic(&k.kck, e) != e[81..97] {
            wlog!("password check: the access point's message did not verify");
            return;
        }
        let gtk_from = |kd: &[u8], kek: &[u8]| -> Option<(usize, Vec<u8>)> {
            let plain = wpa::key_unwrap(kek, kd)?;
            let mut i = 0;
            while i + 2 <= plain.len() {
                let (id, len) = (plain[i], plain[i + 1] as usize);
                if id == 0xdd && len >= 6 && plain.get(i + 2..i + 6) == Some(&[0, 0x0f, 0xac, 1][..]) {
                    let kid = (plain[i + 6] & 3) as usize;
                    return Some((kid, plain.get(i + 8..i + 2 + len)?.to_vec()));
                }
                if id == 0 {
                    break;
                }
                i += 2 + len;
            }
            None
        };
        if pairwise && ki & 0x40 != 0 {
            // message 3: group key, then we confirm and switch encryption on
            let gtk = if ki & 0x1000 != 0 { gtk_from(&kd, &k.kek) } else { None };
            let kck = k.kck.clone();
            let m4 = key_frame(&kck, ver, 0x030a, &replay, &[0u8; 32], &[]);
            let _ = self.send_data(bssid, 0x888e, &m4);
            if let Some(k) = self.link.as_mut().and_then(|l| l.keys.as_mut()) {
                k.pn = 1;
                if let Some((id, g)) = gtk {
                    k.gtk[id] = Some(g);
                }
            }
            wlog!("password accepted");
            if let Some((s, p, _, _)) = self.retry.clone() {
                let _ = memfs::write(SAVED, format!("{s}\n{p}\n").as_bytes(), false);
            }
            self.retry = None;
            self.link_up();
        } else if !pairwise {
            // group key update
            if let Some((id, g)) = gtk_from(&kd, &k.kek) {
                let kck = k.kck.clone();
                if let Some(k) = self.link.as_mut().and_then(|l| l.keys.as_mut()) {
                    k.gtk[id] = Some(g);
                }
                let m2 = key_frame(&kck, ver, 0x0302, &replay, &[0u8; 32], &[]);
                let _ = self.send_data(bssid, 0x888e, &m2);
            }
        }
    }

    fn service(&mut self) {
        let frames = self.pump();
        let now = apic::now_ms();
        for rx in frames {
            let f = &rx.frame;
            if f.len() < 24 {
                continue;
            }
            let (ty, sub) = ((f[0] >> 2) & 3, f[0] >> 4);
            let Some(bssid) = self.link.as_ref().map(|l| l.ap.bssid) else { continue };
            if ty == 0 && f[10..16] == bssid {
                if (sub == 0xc || sub == 0xa) && f[4..10] == self.mac {
                    let reason = if f.len() >= 26 { le16(f, 24) } else { 0 };
                    let up = self.link.as_ref().is_some_and(|l| l.iface.is_some());
                    if !up && (reason == 15 || reason == 2 || reason == 23) {
                        self.retry = None;
                        self.disconnect("the network rejected the password");
                        set("error", "wrong password?".into());
                    } else {
                        self.disconnect(&format!("the network disconnected us (reason {reason})"));
                    }
                    continue;
                }
                if sub == 8 {
                    if let Some((_, tsf, cnt)) = parse_beacon(&rx, self.ch) {
                        self.last_beacon = (tsf, rx.gp2, cnt);
                    }
                    if let Some(l) = self.link.as_mut() {
                        l.since = now;
                        l.ap.signal = rx.signal;
                    }
                }
            } else if ty == 2 {
                let f = f.clone();
                self.on_data(&f);
            }
        }
        // traffic from the network stack
        if let Some(i) = self.link.as_ref().and_then(|l| l.iface) {
            while self.t.txq.as_ref().is_some_and(|q| q.inflight < iwl::TX_SLOTS - 4) {
                let Some(eth) = net::take_tx(i) else { break };
                if eth.len() < 14 {
                    continue;
                }
                let dst: [u8; 6] = eth[..6].try_into().unwrap();
                let ty = be16(&eth, 12) as u16;
                let _ = self.send_data(dst, ty, &eth[14..]);
            }
        }
        // link health
        let lost = self.link.as_ref().map(|l| (now.saturating_sub(l.since), l.iface.is_some()));
        match lost {
            Some((age, true)) if age > 12_000 => {
                self.disconnect("lost the signal");
                if let Some(r) = self.retry.as_mut() {
                    r.2 = now + 3000;
                }
            }
            Some((age, false)) if age > 10_000 => {
                self.disconnect("the password check timed out");
                set("error", "no answer to the password check".into());
            }
            _ => {}
        }
    }
}

fn fail(d: &mut Drv, e: String) {
    wlog!("{e}");
    d.disconnect("could not connect");
    set("error", e);
}

/// Kernel thread: start the card, then serve requests and traffic.
pub fn main() {
    let Some(dev) = DEV.lock().clone() else { return };
    if crate::install::safe_mode() {
        set("off", "safe mode".into());
        return;
    }
    // wait until Wi-Fi is wanted
    if memfs::read(SAVED).is_none() {
        loop {
            let wanted = REQS.lock().front().is_some_and(|r| !matches!(r, Req::Disconnect));
            if wanted {
                break;
            }
            REQS.lock().clear();
            sched::sleep_ms(200);
        }
    }
    let Some(fwd) = bootfs::get(FIRMWARE) else {
        set("error", "the Intel firmware file is missing".into());
        return;
    };
    let fw = match iwl::parse_fw(fwd) {
        Ok(f) => f,
        Err(e) => return set("error", e),
    };
    wlog!("firmware {}: {} + {} + {} sections", fw.version, fw.lmac.len(), fw.umac.len(), fw.paging.len());
    dev.wake_d0();
    dev.enable_mmio_dma();
    let Some(bar) = dev.bar_mem(0) else { return set("error", "the card has no register window".into()) };
    let regs = vmm::map_mmio(bar, 0x4000);
    set("starting", "loading the firmware".into());
    let t = match Iwl::start(regs, &fw) {
        Ok(t) => t,
        Err(e) => {
            wlog!("start failed: {e}");
            return set("error", e);
        }
    };
    wlog!("firmware is running (hardware {:#x})", t.hw_rev);
    let mut mac = t.mac();
    if mac == [0; 6] {
        let r = crate::linux::random_bytes(6);
        mac.copy_from_slice(&r);
        mac[0] = (mac[0] & 0xfe) | 0x02;
    }
    wlog!("address {}", mac_str(&mac));
    let mut d = Drv { t, mac, sku: fw.phy_sku, ch: 1, seq: 0, link: None, last_beacon: (0, 0, 0), retry: None };
    if let Err(e) = d.mvm_init() {
        wlog!("setup failed: {e}");
        return set("error", e);
    }
    set("ready", String::new());
    if let Err(e) = d.scan() {
        wlog!("scan failed: {e}");
        set("error", e);
    }
    if let Some(saved) = memfs::read(SAVED) {
        let t = String::from_utf8_lossy(&saved).into_owned();
        let mut it = t.lines();
        if let (Some(s), p) = (it.next(), it.next().unwrap_or("")) {
            if !s.is_empty() {
                request(Req::Connect(s.to_string(), p.to_string()));
            }
        }
    }
    loop {
        let req = REQS.lock().pop_front();
        match req {
            Some(Req::Scan) => {
                if let Err(e) = d.scan() {
                    set("error", e);
                }
            }
            Some(Req::Connect(s, p)) => {
                d.retry = Some((s.clone(), p.clone(), 0, 0));
                if let Err(e) = d.connect(&s, &p) {
                    fail(&mut d, e);
                }
            }
            Some(Req::Disconnect) => {
                d.retry = None;
                let _ = memfs::delete(SAVED);
                d.disconnect("turned off");
            }
            None => {}
        }
        d.service();
        // reconnect after a drop
        let now = apic::now_ms();
        if d.link.is_none() {
            if let Some((s, p, at, n)) = d.retry.clone() {
                if at != 0 && now >= at && n < 5 {
                    d.retry = Some((s.clone(), p.clone(), 0, n + 1));
                    if let Err(e) = d.connect(&s, &p) {
                        fail(&mut d, e);
                        if let Some(r) = d.retry.as_mut() {
                            r.2 = now + 5000;
                        }
                    }
                }
            }
        }
        sched::sleep_ms(2);
    }
}
