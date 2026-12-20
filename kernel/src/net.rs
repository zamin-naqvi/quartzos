//! TCP/IP: Ethernet, ARP, IPv4, ICMP, UDP, DHCP, DNS and TCP (client side).
//!
//! Network drivers (Intel e1000 cards, USB tethering from a phone) only move
//! Ethernet frames: they push what they receive with [`rx`] and send what
//! [`take_tx`] gives them. The `net` thread runs this stack: it reads the
//! received frames, answers ARP and ping, gets an address with DHCP and
//! drives TCP's retransmissions. Programs use it through syscalls
//! (`NET_INFO`, `NET_RESOLVE`, `NET_PING`, `TCP_*`).

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::sync::IrqMutex;
use crate::{apic, sched, serial_println};

const BCAST: [u8; 6] = [0xff; 6];
const MSS: usize = 1400;
const RCV_CAP: usize = 512 * 1024;

/// Frames waiting in each direction, per interface (drivers' side).
struct Queues {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
    alive: bool,
}

static QUEUES: IrqMutex<Vec<Queues>> = IrqMutex::new(Vec::new());

/// A new network interface (called by a driver). Returns its index.
pub fn add_iface(name: &str, mac: [u8; 6]) -> usize {
    let i = {
        let mut q = QUEUES.lock();
        q.push(Queues { rx: VecDeque::new(), tx: VecDeque::new(), alive: true });
        q.len() - 1
    };
    let mut st = STACK.lock();
    while st.ifs.len() <= i {
        st.ifs.push(Iface::new());
    }
    let f = &mut st.ifs[i];
    *f = Iface::new();
    f.name = String::from(name);
    f.mac = mac;
    f.alive = true;
    serial_println!("net : {name}: interface {i}, MAC {}", mac_str(&mac));
    i
}

pub fn remove_iface(i: usize) {
    if let Some(q) = QUEUES.lock().get_mut(i) {
        q.alive = false;
        q.rx.clear();
        q.tx.clear();
    }
    if let Some(f) = STACK.lock().ifs.get_mut(i) {
        f.alive = false;
        f.ip = 0;
        serial_println!("net : {}: gone", f.name);
    }
}

/// A received Ethernet frame.
pub fn rx(i: usize, frame: &[u8]) {
    if let Some(q) = QUEUES.lock().get_mut(i) {
        if q.alive && q.rx.len() < 512 {
            q.rx.push_back(frame.to_vec());
        }
    }
}

/// The next frame to send on interface `i`.
pub fn take_tx(i: usize) -> Option<Vec<u8>> {
    QUEUES.lock().get_mut(i)?.tx.pop_front()
}

fn tx(i: usize, frame: Vec<u8>) {
    if let Some(q) = QUEUES.lock().get_mut(i) {
        if q.alive && q.tx.len() < 512 {
            q.tx.push_back(frame);
        }
    }
}

pub fn ip_str(ip: u32) -> String {
    format!("{}.{}.{}.{}", ip >> 24, (ip >> 16) & 255, (ip >> 8) & 255, ip & 255)
}

fn mac_str(m: &[u8; 6]) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

pub fn parse_ip(s: &str) -> Option<u32> {
    let mut v = 0u32;
    let mut n = 0;
    for part in s.split('.') {
        let b: u32 = part.parse().ok()?;
        if b > 255 {
            return None;
        }
        v = v << 8 | b;
        n += 1;
    }
    (n == 4).then_some(v)
}

// ------------------------------------------------------------------ state

struct Iface {
    name: String,
    mac: [u8; 6],
    alive: bool,
    ip: u32,
    mask: u32,
    gw: u32,
    dns: u32,
    /// DHCP: 0 discovering, 1 requesting, 2 bound
    dhcp: u8,
    xid: u32,
    offered: u32,
    server: u32,
    next: u64,
    lease_end: u64,
    arp: Vec<(u32, [u8; 6])>,
    /// IP packets waiting for ARP: (next hop, packet, when)
    pending: Vec<(u32, Vec<u8>, u64)>,
    arp_asked: u64,
    rx_frames: u64,
    tx_frames: u64,
}

impl Iface {
    const fn new() -> Iface {
        Iface {
            name: String::new(),
            mac: [0; 6],
            alive: false,
            ip: 0,
            mask: 0,
            gw: 0,
            dns: 0,
            dhcp: 0,
            xid: 0,
            offered: 0,
            server: 0,
            next: 0,
            lease_end: 0,
            arp: Vec::new(),
            pending: Vec::new(),
            arp_asked: 0,
            rx_frames: 0,
            tx_frames: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TcpState {
    SynSent,
    Established,
    Closed,
}

struct Tcp {
    owner: u64,
    lport: u16,
    rip: u32,
    rport: u16,
    state: TcpState,
    iss: u32,
    snd_una: u32,
    snd_nxt: u32,
    snd_wnd: u32,
    /// bytes not yet acknowledged, from snd_una
    sndbuf: VecDeque<u8>,
    fin_queued: bool,
    fin_sent: bool,
    fin_acked: bool,
    rcv_nxt: u32,
    rcvbuf: VecDeque<u8>,
    peer_fin: bool,
    last_tx: u64,
    rto: u64,
    mss: usize,
    err: Option<&'static str>,
    started: u64,
    closing_since: u64,
}

struct Udp {
    port: u16,
    rx: VecDeque<(u32, u16, Vec<u8>)>,
}

struct Stack {
    ifs: Vec<Iface>,
    udp: Vec<Udp>,
    tcp: Vec<Option<Tcp>>,
    next_port: u16,
    ip_id: u16,
    /// ping: (id, seq, sent ms, reply ms)
    pings: Vec<(u16, u16, u64, u64)>,
}

static STACK: spin::Mutex<Stack> = spin::Mutex::new(Stack { ifs: Vec::new(), udp: Vec::new(), tcp: Vec::new(), next_port: 49152, ip_id: 1, pings: Vec::new() });

fn rand32() -> u32 {
    let t = unsafe { core::arch::x86_64::_rdtsc() };
    (t ^ (t >> 29) ^ (t << 13)) as u32
}

fn csum(data: &[u8], init: u32) -> u16 {
    let mut s = init;
    let mut i = 0;
    while i + 1 < data.len() {
        s += (data[i] as u32) << 8 | data[i + 1] as u32;
        i += 2;
    }
    if i < data.len() {
        s += (data[i] as u32) << 8;
    }
    while s >> 16 != 0 {
        s = (s & 0xffff) + (s >> 16);
    }
    !(s as u16)
}

fn pseudo(src: u32, dst: u32, proto: u8, len: usize) -> u32 {
    (src >> 16) + (src & 0xffff) + (dst >> 16) + (dst & 0xffff) + proto as u32 + len as u32
}

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}
fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

impl Stack {
    /// The interface to reach the outside with: the first one that has an
    /// address.
    fn default_if(&self) -> Option<usize> {
        self.ifs.iter().position(|f| f.alive && f.ip != 0)
    }

    fn eth(&mut self, i: usize, dst: [u8; 6], ty: u16, payload: &[u8]) {
        let mut f = Vec::with_capacity(14 + payload.len());
        f.extend_from_slice(&dst);
        f.extend_from_slice(&self.ifs[i].mac);
        f.extend_from_slice(&ty.to_be_bytes());
        f.extend_from_slice(payload);
        if f.len() < 60 {
            f.resize(60, 0);
        }
        self.ifs[i].tx_frames += 1;
        tx(i, f);
    }

    fn arp_send(&mut self, i: usize, op: u16, tha: [u8; 6], tpa: u32, dst: [u8; 6]) {
        let f = &self.ifs[i];
        let mut p = vec![0, 1, 8, 0, 6, 4];
        p.extend_from_slice(&op.to_be_bytes());
        p.extend_from_slice(&f.mac);
        p.extend_from_slice(&f.ip.to_be_bytes());
        p.extend_from_slice(&tha);
        p.extend_from_slice(&tpa.to_be_bytes());
        self.eth(i, dst, 0x0806, &p);
    }

    /// Build and send an IPv4 packet (ARP first if needed).
    fn send_ip(&mut self, i: usize, dst: u32, proto: u8, payload: &[u8]) {
        let src = self.ifs[i].ip;
        self.ip_id = self.ip_id.wrapping_add(1);
        let mut p = vec![0u8; 20];
        p[0] = 0x45;
        p[2..4].copy_from_slice(&((20 + payload.len()) as u16).to_be_bytes());
        p[4..6].copy_from_slice(&self.ip_id.to_be_bytes());
        p[6] = 0x40; // don't fragment
        p[8] = 64;
        p[9] = proto;
        p[12..16].copy_from_slice(&src.to_be_bytes());
        p[16..20].copy_from_slice(&dst.to_be_bytes());
        let c = csum(&p, 0);
        p[10..12].copy_from_slice(&c.to_be_bytes());
        p.extend_from_slice(payload);
        let f = &self.ifs[i];
        if dst == 0xffff_ffff || (f.mask != 0 && dst == f.ip | !f.mask) {
            self.eth(i, BCAST, 0x0800, &p);
            return;
        }
        let hop = if f.mask != 0 && dst & f.mask == f.ip & f.mask { dst } else { f.gw };
        let found = f.arp.iter().find(|e| e.0 == hop).map(|e| e.1);
        if let Some(mac) = found {
            self.eth(i, mac, 0x0800, &p);
            return;
        }
        let now = apic::now_ms();
        let f = &mut self.ifs[i];
        if f.pending.len() < 64 {
            f.pending.push((hop, p, now));
        }
        if now.saturating_sub(f.arp_asked) > 200 {
            f.arp_asked = now;
            self.arp_send(i, 1, [0; 6], hop, BCAST);
        }
    }

    fn send_udp(&mut self, i: usize, sport: u16, dst: u32, dport: u16, data: &[u8]) {
        let mut u = vec![0u8; 8];
        u[0..2].copy_from_slice(&sport.to_be_bytes());
        u[2..4].copy_from_slice(&dport.to_be_bytes());
        u[4..6].copy_from_slice(&((8 + data.len()) as u16).to_be_bytes());
        u.extend_from_slice(data);
        let c = csum(&u, pseudo(self.ifs[i].ip, dst, 17, u.len()));
        u[6..8].copy_from_slice(&(if c == 0 { 0xffff } else { c }).to_be_bytes());
        self.send_ip(i, dst, 17, &u);
    }

    // ------------------------------------------------------------- DHCP

    fn dhcp_send(&mut self, i: usize, kind: u8) {
        let f = &self.ifs[i];
        let mut b = vec![0u8; 240];
        b[0] = 1;
        b[1] = 1;
        b[2] = 6;
        b[4..8].copy_from_slice(&f.xid.to_be_bytes());
        b[10] = 0x80; // broadcast replies
        b[28..34].copy_from_slice(&f.mac);
        b[236..240].copy_from_slice(&[99, 130, 83, 99]);
        b.extend_from_slice(&[53, 1, kind]);
        if kind == 3 {
            b.extend_from_slice(&[50, 4]);
            b.extend_from_slice(&f.offered.to_be_bytes());
            b.extend_from_slice(&[54, 4]);
            b.extend_from_slice(&f.server.to_be_bytes());
        }
        b.extend_from_slice(&[12, 8]);
        b.extend_from_slice(b"quartzos");
        b.extend_from_slice(&[55, 3, 1, 3, 6, 255]);
        let ip = self.ifs[i].ip;
        self.ifs[i].ip = 0;
        self.send_udp(i, 68, 0xffff_ffff, 67, &b);
        self.ifs[i].ip = ip;
    }

    fn dhcp_rx(&mut self, i: usize, d: &[u8]) {
        if d.len() < 240 || be32(d, 4) != self.ifs[i].xid || d[236..240] != [99, 130, 83, 99] {
            return;
        }
        let yiaddr = be32(d, 16);
        let (mut kind, mut mask, mut gw, mut dns, mut server, mut lease) = (0u8, 0u32, 0u32, 0u32, 0u32, 3600u32);
        let mut o = 240;
        while o + 1 < d.len() {
            let t = d[o];
            if t == 255 {
                break;
            }
            if t == 0 {
                o += 1;
                continue;
            }
            let l = d[o + 1] as usize;
            let v = &d[(o + 2).min(d.len())..(o + 2 + l).min(d.len())];
            let v32 = || if v.len() >= 4 { be32(v, 0) } else { 0 };
            match t {
                53 if !v.is_empty() => kind = v[0],
                1 => mask = v32(),
                3 => gw = v32(),
                6 => dns = v32(),
                54 => server = v32(),
                51 => lease = v32(),
                _ => {}
            }
            o += 2 + l;
        }
        let now = apic::now_ms();
        let f = &mut self.ifs[i];
        match (kind, f.dhcp) {
            (2, 0) => {
                f.offered = yiaddr;
                f.server = server;
                f.dhcp = 1;
                f.next = now;
                self.dhcp_send(i, 3);
                self.ifs[i].next = now + 2000;
            }
            (5, _) => {
                f.ip = yiaddr;
                f.mask = if mask != 0 { mask } else { 0xffff_ff00 };
                f.gw = gw;
                f.dns = if dns != 0 { dns } else { gw };
                f.dhcp = 2;
                f.lease_end = now + (lease.clamp(60, 86400) as u64) * 1000;
                f.next = now + (lease.clamp(60, 86400) as u64) * 500;
                serial_println!("net : {}: address {} / {}, gateway {}, DNS {}", f.name, ip_str(f.ip), ip_str(f.mask), ip_str(f.gw), ip_str(f.dns));
                crate::inputlog::notice("Connected to the internet", &format!("{} on {}", ip_str(yiaddr), f.name));
            }
            (6, _) => {
                f.dhcp = 0;
                f.ip = 0;
                f.next = now + 1000;
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------- input

    fn input(&mut self, i: usize, fr: &[u8]) {
        if fr.len() < 14 {
            return;
        }
        self.ifs[i].rx_frames += 1;
        let ty = be16(fr, 12);
        let p = &fr[14..];
        match ty {
            0x0806 if p.len() >= 28 => {
                let op = be16(p, 6);
                let sha: [u8; 6] = p[8..14].try_into().unwrap();
                let spa = be32(p, 14);
                let tpa = be32(p, 24);
                self.learn(i, spa, sha);
                let me = self.ifs[i].ip;
                if op == 1 && me != 0 && tpa == me {
                    self.arp_send(i, 2, sha, spa, sha);
                }
            }
            0x0800 if p.len() >= 20 && p[0] >> 4 == 4 => {
                let ihl = (p[0] & 15) as usize * 4;
                let total = (be16(p, 2) as usize).min(p.len());
                if ihl < 20 || total < ihl || be16(p, 6) & 0x3fff != 0 {
                    return; // fragments are not handled
                }
                let (proto, src, dst) = (p[9], be32(p, 12), be32(p, 16));
                let me = self.ifs[i].ip;
                if dst != me && dst != 0xffff_ffff && me != 0 && dst != (me | !self.ifs[i].mask) {
                    return;
                }
                let body = &p[ihl..total];
                match proto {
                    1 => self.icmp_rx(i, src, body),
                    17 if body.len() >= 8 => {
                        let (sport, dport) = (be16(body, 0), be16(body, 2));
                        let data = &body[8..(be16(body, 4) as usize).clamp(8, body.len())];
                        if dport == 68 {
                            self.dhcp_rx(i, data);
                        } else if let Some(u) = self.udp.iter_mut().find(|u| u.port == dport) {
                            if u.rx.len() < 64 {
                                u.rx.push_back((src, sport, data.to_vec()));
                            }
                        }
                    }
                    6 if body.len() >= 20 => self.tcp_rx(i, src, body),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn learn(&mut self, i: usize, ip: u32, mac: [u8; 6]) {
        if ip == 0 {
            return;
        }
        let f = &mut self.ifs[i];
        let pos = f.arp.iter().position(|e| e.0 == ip);
        if let Some(k) = pos {
            f.arp[k].1 = mac;
        } else {
            if f.arp.len() > 64 {
                f.arp.remove(0);
            }
            f.arp.push((ip, mac));
        }
        // packets that waited for this address
        let ready: Vec<Vec<u8>> = {
            let f = &mut self.ifs[i];
            let mut out = Vec::new();
            f.pending.retain(|(hop, p, _)| {
                if *hop == ip {
                    out.push(p.clone());
                    false
                } else {
                    true
                }
            });
            out
        };
        for p in ready {
            self.eth(i, mac, 0x0800, &p);
        }
    }

    fn icmp_rx(&mut self, i: usize, src: u32, b: &[u8]) {
        if b.len() < 8 {
            return;
        }
        match b[0] {
            8 => {
                let mut r = b.to_vec();
                r[0] = 0;
                r[2] = 0;
                r[3] = 0;
                let c = csum(&r, 0);
                r[2..4].copy_from_slice(&c.to_be_bytes());
                self.send_ip(i, src, 1, &r);
            }
            0 => {
                let (id, seq) = (be16(b, 4), be16(b, 6));
                let now = apic::now_ms();
                if let Some(p) = self.pings.iter_mut().find(|p| p.0 == id && p.1 == seq) {
                    p.3 = now;
                }
            }
            _ => {}
        }
    }

    // -------------------------------------------------------------- TCP

    fn tcp_send(&mut self, k: usize, seq: u32, flags: u8, data: &[u8]) {
        let Some(Some(t)) = self.tcp.get(k) else { return };
        let Some(i) = self.default_if() else { return };
        let syn = flags & 0x02 != 0;
        let hl = if syn { 24 } else { 20 };
        let mut h = vec![0u8; hl];
        h[0..2].copy_from_slice(&t.lport.to_be_bytes());
        h[2..4].copy_from_slice(&t.rport.to_be_bytes());
        h[4..8].copy_from_slice(&seq.to_be_bytes());
        let ack = if t.state == TcpState::SynSent { 0 } else { t.rcv_nxt };
        h[8..12].copy_from_slice(&ack.to_be_bytes());
        h[12] = (hl as u8 / 4) << 4;
        h[13] = flags | if t.state == TcpState::SynSent { 0 } else { 0x10 };
        let wnd = (RCV_CAP.saturating_sub(t.rcvbuf.len())).min(65535) as u16;
        h[14..16].copy_from_slice(&wnd.to_be_bytes());
        if syn {
            h[20..24].copy_from_slice(&[2, 4, (MSS >> 8) as u8, MSS as u8]);
        }
        h.extend_from_slice(data);
        let rip = t.rip;
        let c = csum(&h, pseudo(self.ifs[i].ip, rip, 6, h.len()));
        h[16..18].copy_from_slice(&c.to_be_bytes());
        self.send_ip(i, rip, 6, &h);
    }

    /// Send what TCP socket `k` may send now (and retransmit).
    fn tcp_output(&mut self, k: usize, now: u64) {
        let Some(Some(t)) = self.tcp.get_mut(k) else { return };
        match t.state {
            TcpState::SynSent => {
                if t.last_tx == 0 || now.saturating_sub(t.last_tx) > t.rto {
                    if t.last_tx != 0 {
                        t.rto = (t.rto * 2).min(8000);
                    }
                    t.last_tx = now;
                    let iss = t.iss;
                    self.tcp_send(k, iss, 0x02, &[]);
                }
            }
            TcpState::Established => {
                // retransmit from the oldest unacknowledged byte
                if t.snd_nxt != t.snd_una && now.saturating_sub(t.last_tx) > t.rto {
                    t.snd_nxt = t.snd_una;
                    t.fin_sent = false;
                    t.rto = (t.rto * 2).min(8000);
                }
                loop {
                    let Some(Some(t)) = self.tcp.get_mut(k) else { return };
                    let off = t.snd_nxt.wrapping_sub(t.snd_una) as usize;
                    let wnd = (t.snd_wnd as usize).clamp(t.mss, 256 * 1024);
                    if off >= t.sndbuf.len() || off >= wnd {
                        break;
                    }
                    let n = (t.sndbuf.len() - off).min(t.mss).min(wnd - off);
                    let chunk: Vec<u8> = t.sndbuf.iter().skip(off).take(n).copied().collect();
                    let seq = t.snd_nxt;
                    t.snd_nxt = t.snd_nxt.wrapping_add(n as u32);
                    t.last_tx = now;
                    self.tcp_send(k, seq, 0x08, &chunk);
                }
                let Some(Some(t)) = self.tcp.get_mut(k) else { return };
                let off = t.snd_nxt.wrapping_sub(t.snd_una) as usize;
                if t.fin_queued && !t.fin_sent && off == t.sndbuf.len() {
                    t.fin_sent = true;
                    let seq = t.snd_nxt;
                    t.snd_nxt = t.snd_nxt.wrapping_add(1);
                    t.last_tx = now;
                    self.tcp_send(k, seq, 0x01, &[]);
                }
            }
            TcpState::Closed => {}
        }
    }

    fn tcp_rx(&mut self, _i: usize, src: u32, s: &[u8]) {
        let (sport, dport) = (be16(s, 0), be16(s, 2));
        let (seq, ack) = (be32(s, 4), be32(s, 8));
        let off = ((s[12] >> 4) as usize * 4).clamp(20, s.len());
        let flags = s[13];
        let wnd = be16(s, 14) as u32;
        let data = &s[off..];
        let Some(k) = self.tcp.iter().position(|t| t.as_ref().is_some_and(|t| t.lport == dport && t.rport == sport && t.rip == src && t.state != TcpState::Closed)) else {
            return;
        };
        let now = apic::now_ms();
        let t = self.tcp[k].as_mut().unwrap();
        if flags & 0x04 != 0 {
            t.state = TcpState::Closed;
            t.err = Some("the connection was reset");
            return;
        }
        if t.state == TcpState::SynSent {
            if flags & 0x12 == 0x12 && ack == t.iss.wrapping_add(1) {
                t.rcv_nxt = seq.wrapping_add(1);
                t.snd_una = ack;
                t.snd_nxt = ack;
                t.snd_wnd = wnd;
                t.state = TcpState::Established;
                t.rto = 1000;
                // MSS option
                let mut o = 20;
                while o + 1 < off {
                    match s[o] {
                        0 => break,
                        1 => o += 1,
                        2 if o + 3 < off => {
                            t.mss = (be16(s, o + 2) as usize).clamp(256, MSS);
                            o += 4;
                        }
                        _ => o += (s[o + 1] as usize).max(2),
                    }
                }
                let n = t.snd_nxt;
                self.tcp_send(k, n, 0, &[]);
            }
            return;
        }
        // acknowledgements
        if flags & 0x10 != 0 {
            let acked = ack.wrapping_sub(t.snd_una);
            let inflight = t.snd_nxt.wrapping_sub(t.snd_una);
            if acked > 0 && acked <= inflight {
                let bytes = (acked as usize).min(t.sndbuf.len());
                t.sndbuf.drain(..bytes);
                t.snd_una = ack;
                t.rto = 1000;
                t.last_tx = now;
                if t.fin_sent && t.snd_una == t.snd_nxt {
                    t.fin_acked = true;
                }
            }
            t.snd_wnd = wnd;
        }
        // data, in order only
        let mut reply = false;
        if !data.is_empty() || flags & 0x01 != 0 {
            reply = true;
            if seq == t.rcv_nxt {
                let take = data.len().min(RCV_CAP.saturating_sub(t.rcvbuf.len()));
                t.rcvbuf.extend(&data[..take]);
                t.rcv_nxt = t.rcv_nxt.wrapping_add(take as u32);
                if flags & 0x01 != 0 && take == data.len() {
                    t.rcv_nxt = t.rcv_nxt.wrapping_add(1);
                    t.peer_fin = true;
                }
            }
        }
        if t.fin_acked && t.peer_fin {
            t.state = TcpState::Closed;
        }
        if reply {
            let n = t.snd_nxt;
            self.tcp_send(k, n, 0, &[]);
        }
        self.tcp_output(k, now);
    }

    fn tick(&mut self, now: u64) {
        for i in 0..self.ifs.len() {
            if !self.ifs[i].alive {
                continue;
            }
            let f = &mut self.ifs[i];
            f.pending.retain(|p| now.saturating_sub(p.2) < 3000);
            if now >= f.next {
                match f.dhcp {
                    0 => {
                        f.xid = rand32();
                        f.next = now + 3000;
                        self.dhcp_send(i, 1);
                    }
                    1 => {
                        f.dhcp = 0;
                        f.next = now;
                    }
                    _ => {
                        // renew: ask again for the same address
                        f.dhcp = 1;
                        f.offered = f.ip;
                        f.xid = rand32();
                        f.next = now + 4000;
                        self.dhcp_send(i, 3);
                        if now > self.ifs[i].lease_end {
                            self.ifs[i].ip = 0;
                            self.ifs[i].dhcp = 0;
                        }
                    }
                }
            }
        }
        for k in 0..self.tcp.len() {
            self.tcp_output(k, now);
            if let Some(t) = &mut self.tcp[k] {
                if t.state == TcpState::SynSent && now.saturating_sub(t.started) > 12_000 {
                    t.state = TcpState::Closed;
                    t.err = Some("the server did not answer");
                }
                if t.closing_since != 0 && (t.state == TcpState::Closed || now.saturating_sub(t.closing_since) > 5000) {
                    self.tcp[k] = None;
                }
            }
        }
    }
}

// ------------------------------------------------------------- the thread

pub fn net_main() {
    loop {
        crate::e1000::poll();
        let mut frames: Vec<(usize, Vec<u8>)> = Vec::new();
        {
            let mut q = QUEUES.lock();
            for (i, f) in q.iter_mut().enumerate() {
                while let Some(fr) = f.rx.pop_front() {
                    frames.push((i, fr));
                }
            }
        }
        {
            let mut st = STACK.lock();
            for (i, fr) in &frames {
                if *i < st.ifs.len() && st.ifs[*i].alive {
                    st.input(*i, fr);
                }
            }
            st.tick(apic::now_ms());
        }
        crate::e1000::poll();
        sched::sleep_ms(2);
    }
}

/// Is there a connection to the outside (an interface with an address)?
pub fn connected() -> bool {
    STACK.lock().default_if().is_some()
}

/// Interfaces, as `key=value` lines for `NET_INFO`:
/// `if=name|mac|ip|mask|gateway|dns|state|rx|tx`.
pub fn info() -> String {
    let st = STACK.lock();
    let mut s = String::new();
    for f in st.ifs.iter().filter(|f| f.alive) {
        let state = match (f.ip, f.dhcp) {
            (0, _) => "looking for an address",
            _ => "connected",
        };
        s.push_str(&format!("if={}|{}|{}|{}|{}|{}|{}|{}|{}\n", f.name, mac_str(&f.mac), ip_str(f.ip), ip_str(f.mask), ip_str(f.gw), ip_str(f.dns), state, f.rx_frames, f.tx_frames));
    }
    drop(st);
    s.push_str(&crate::wifi::info_lines());
    s
}

fn wait<T>(ms: u64, mut f: impl FnMut(&mut Stack) -> Option<T>) -> Option<T> {
    let t0 = apic::now_ms();
    loop {
        if let Some(v) = f(&mut STACK.lock()) {
            return Some(v);
        }
        if apic::now_ms().saturating_sub(t0) > ms {
            return None;
        }
        sched::sleep_ms(4);
    }
}

fn new_port(st: &mut Stack) -> u16 {
    st.next_port = if st.next_port >= 65000 { 49152 } else { st.next_port + 1 };
    st.next_port
}

/// Resolve a host name to an IPv4 address with the DHCP-given DNS server.
pub fn resolve(name: &str) -> Result<u32, &'static str> {
    if let Some(ip) = parse_ip(name) {
        return Ok(ip);
    }
    if name.is_empty() || name.len() > 250 {
        return Err("bad host name");
    }
    for attempt in 0..3 {
        let id = rand32() as u16;
        let port = {
            let mut st = STACK.lock();
            let Some(i) = st.default_if() else { return Err("not connected to a network") };
            let port = new_port(&mut st);
            st.udp.push(Udp { port, rx: VecDeque::new() });
            let mut q = Vec::new();
            q.extend_from_slice(&id.to_be_bytes());
            q.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
            for label in name.trim_end_matches('.').split('.') {
                if label.is_empty() || label.len() > 63 {
                    return Err("bad host name");
                }
                q.push(label.len() as u8);
                q.extend_from_slice(label.as_bytes());
            }
            q.extend_from_slice(&[0, 0, 1, 0, 1]);
            let dns = st.ifs[i].dns;
            st.send_udp(i, port, dns, 53, &q);
            port
        };
        let r = wait(2000 + attempt * 1000, |st| {
            let u = st.udp.iter_mut().find(|u| u.port == port)?;
            let (_, _, d) = u.rx.pop_front()?;
            Some(d)
        });
        STACK.lock().udp.retain(|u| u.port != port);
        let Some(d) = r else { continue };
        if d.len() < 12 || be16(&d, 0) != id {
            continue;
        }
        if d[3] & 15 == 3 {
            return Err("no such host");
        }
        let (qd, an) = (be16(&d, 4), be16(&d, 6));
        let mut o = 12;
        let skip_name = |o: &mut usize| {
            while *o < d.len() {
                let l = d[*o];
                if l & 0xc0 == 0xc0 {
                    *o += 2;
                    return;
                }
                *o += 1 + l as usize;
                if l == 0 {
                    return;
                }
            }
        };
        for _ in 0..qd {
            skip_name(&mut o);
            o += 4;
        }
        for _ in 0..an {
            skip_name(&mut o);
            if o + 10 > d.len() {
                break;
            }
            let (ty, len) = (be16(&d, o), be16(&d, o + 8) as usize);
            o += 10;
            if ty == 1 && len == 4 && o + 4 <= d.len() {
                return Ok(be32(&d, o));
            }
            o += len;
        }
        return Err("the name has no IPv4 address");
    }
    Err("the DNS server did not answer")
}

/// Ping `ip`; the round trip in ms.
pub fn ping(ip: u32, timeout: u64) -> Result<u64, &'static str> {
    let (id, seq) = (rand32() as u16, 1u16);
    {
        let mut st = STACK.lock();
        let Some(i) = st.default_if() else { return Err("not connected to a network") };
        let now = apic::now_ms();
        st.pings.retain(|p| now.saturating_sub(p.2) < 30_000);
        st.pings.push((id, seq, now, 0));
        let mut m = vec![8u8, 0, 0, 0];
        m.extend_from_slice(&id.to_be_bytes());
        m.extend_from_slice(&seq.to_be_bytes());
        m.extend_from_slice(b"QuartzOS ping 0123456789abcdef");
        let c = csum(&m, 0);
        m[2..4].copy_from_slice(&c.to_be_bytes());
        st.send_ip(i, ip, 1, &m);
    }
    wait(timeout, |st| st.pings.iter().find(|p| p.0 == id && p.1 == seq && p.3 != 0).map(|p| p.3 - p.2)).ok_or("no reply")
}

/// Open a TCP connection (blocks until it is up). Returns a socket id.
pub fn tcp_connect(owner: u64, ip: u32, port: u16) -> Result<usize, &'static str> {
    let k = {
        let mut st = STACK.lock();
        if st.default_if().is_none() {
            return Err("not connected to a network");
        }
        let lport = new_port(&mut st);
        let iss = rand32();
        let now = apic::now_ms();
        let t = Tcp {
            owner,
            lport,
            rip: ip,
            rport: port,
            state: TcpState::SynSent,
            iss,
            snd_una: iss,
            snd_nxt: iss.wrapping_add(1),
            snd_wnd: 0,
            sndbuf: VecDeque::new(),
            fin_queued: false,
            fin_sent: false,
            fin_acked: false,
            rcv_nxt: 0,
            rcvbuf: VecDeque::new(),
            peer_fin: false,
            last_tx: 0,
            rto: 1000,
            mss: 536,
            err: None,
            started: now,
            closing_since: 0,
        };
        let k = match st.tcp.iter().position(|t| t.is_none()) {
            Some(k) => {
                st.tcp[k] = Some(t);
                k
            }
            None => {
                st.tcp.push(Some(t));
                st.tcp.len() - 1
            }
        };
        st.tcp_output(k, now);
        k
    };
    let r = wait(13_000, |st| {
        let t = st.tcp.get(k)?.as_ref()?;
        match (t.state, t.err) {
            (TcpState::Established, _) => Some(Ok(k)),
            (TcpState::Closed, e) => Some(Err(e.unwrap_or("the connection failed"))),
            _ => None,
        }
    });
    let r = r.unwrap_or(Err("the server did not answer"));
    if r.is_err() {
        STACK.lock().tcp[k] = None;
    }
    r
}

fn sock<'a>(st: &'a mut Stack, owner: u64, k: usize) -> Result<&'a mut Tcp, &'static str> {
    match st.tcp.get_mut(k) {
        Some(Some(t)) if t.owner == owner => Ok(t),
        _ => Err("no such connection"),
    }
}

/// Queue bytes to send; returns how many were taken.
pub fn tcp_send(owner: u64, k: usize, data: &[u8]) -> Result<usize, &'static str> {
    let r = wait(10_000, |st| {
        let t = match sock(st, owner, k) {
            Ok(t) => t,
            Err(e) => return Some(Err(e)),
        };
        if t.state == TcpState::Closed {
            return Some(Err(t.err.unwrap_or("the connection is closed")));
        }
        let room = (256 * 1024usize).saturating_sub(t.sndbuf.len());
        if room == 0 {
            return None;
        }
        let n = data.len().min(room);
        t.sndbuf.extend(&data[..n]);
        st.tcp_output(k, apic::now_ms());
        Some(Ok(n))
    });
    r.unwrap_or(Err("sending timed out"))
}

/// Receive up to `buf.len()` bytes; 0 = the other side closed.
pub fn tcp_recv(owner: u64, k: usize, buf: &mut [u8], timeout: u64) -> Result<usize, &'static str> {
    let r = wait(timeout, |st| {
        let t = match sock(st, owner, k) {
            Ok(t) => t,
            Err(e) => return Some(Err(e)),
        };
        if !t.rcvbuf.is_empty() {
            let n = buf.len().min(t.rcvbuf.len());
            for (d, s) in buf.iter_mut().zip(t.rcvbuf.drain(..n)) {
                *d = s;
            }
            // the window opened: tell the sender
            let nx = t.snd_nxt;
            st.tcp_send(k, nx, 0, &[]);
            return Some(Ok(n));
        }
        if t.peer_fin || t.state == TcpState::Closed {
            return Some(if t.err.is_some() && !t.peer_fin { Err(t.err.unwrap()) } else { Ok(0) });
        }
        None
    });
    r.unwrap_or(Err("timed out"))
}

/// Data (or the end) waiting on a connection?
pub fn tcp_readable(owner: u64, k: usize) -> bool {
    let mut st = STACK.lock();
    match sock(&mut st, owner, k) {
        Ok(t) => !t.rcvbuf.is_empty() || t.peer_fin || t.state == TcpState::Closed,
        Err(_) => true,
    }
}

pub fn tcp_close(owner: u64, k: usize) {
    let mut st = STACK.lock();
    if let Ok(t) = sock(&mut st, owner, k) {
        t.fin_queued = true;
        t.closing_since = apic::now_ms();
        let now = t.closing_since;
        st.tcp_output(k, now);
    }
}
