//! WPA2-Personal: the key handshake and CCMP encryption, in software.
//!
//! SHA-1, HMAC-SHA1, PBKDF2 (passphrase -> PMK), the 802.11 PRF (PMK ->
//! PTK), AES key unwrap (RFC 3394, for the group key) and CCMP (AES-CCM
//! with 8-byte MIC, IEEE 802.11 12.5.3). AES itself is the TLS module's.

use alloc::vec::Vec;

#[path = "../../user/libquartz/src/tls/aes.rs"]
pub mod aes;

pub struct Sha1 {
    h: [u32; 5],
    buf: [u8; 64],
    n: usize,
    len: u64,
}

impl Sha1 {
    pub fn new() -> Sha1 {
        Sha1 { h: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0], buf: [0; 64], n: 0, len: 0 }
    }
    fn block(&mut self, b: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b_, mut c, mut d, mut e] = self.h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b_ & c) | (!b_ & d), 0x5a827999),
                20..=39 => (b_ ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b_ & c) | (b_ & d) | (c & d), 0x8f1bbcdc),
                _ => (b_ ^ c ^ d, 0xca62c1d6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b_.rotate_left(30);
            b_ = a;
            a = t;
        }
        for (x, y) in self.h.iter_mut().zip([a, b_, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    pub fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        while !data.is_empty() {
            let take = (64 - self.n).min(data.len());
            self.buf[self.n..self.n + take].copy_from_slice(&data[..take]);
            self.n += take;
            data = &data[take..];
            if self.n == 64 {
                let b = self.buf;
                self.block(&b);
                self.n = 0;
            }
        }
    }
    pub fn finish(mut self) -> [u8; 20] {
        let bits = self.len * 8;
        self.update(&[0x80]);
        while self.n != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut out = [0u8; 20];
        for (i, v) in self.h.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }
}

pub fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let mut h = Sha1::new();
        h.update(key);
        k[..20].copy_from_slice(&h.finish());
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha1::new();
    let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    inner.update(&ipad);
    for p in parts {
        inner.update(p);
    }
    let ih = inner.finish();
    let mut outer = Sha1::new();
    let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    outer.update(&opad);
    outer.update(&ih);
    outer.finish()
}

/// PMK = PBKDF2-HMAC-SHA1(passphrase, ssid, 4096, 32).
pub fn pmk(pass: &[u8], ssid: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for blk in 0..2u32 {
        let mut u = hmac_sha1(pass, &[ssid, &(blk + 1).to_be_bytes()]);
        let mut t = u;
        for _ in 1..4096 {
            u = hmac_sha1(pass, &[&u]);
            for (x, y) in t.iter_mut().zip(u.iter()) {
                *x ^= y;
            }
        }
        let n = if blk == 0 { 20 } else { 12 };
        out[blk as usize * 20..blk as usize * 20 + n].copy_from_slice(&t[..n]);
    }
    out
}

/// 802.11 PRF-n with HMAC-SHA1.
pub fn prf(key: &[u8], label: &[u8], data: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0u8;
    while out.len() < len {
        out.extend_from_slice(&hmac_sha1(key, &[label, &[0], data, &[i]]));
        i += 1;
    }
    out.truncate(len);
    out
}

/// PTK (KCK 16 | KEK 16 | TK 16) for CCMP.
pub fn ptk(pmk: &[u8], aa: &[u8; 6], spa: &[u8; 6], anonce: &[u8], snonce: &[u8]) -> Vec<u8> {
    let mut d = Vec::new();
    let (a1, a2) = if aa < spa { (aa, spa) } else { (spa, aa) };
    d.extend_from_slice(a1);
    d.extend_from_slice(a2);
    let (n1, n2) = if anonce < snonce { (anonce, snonce) } else { (snonce, anonce) };
    d.extend_from_slice(n1);
    d.extend_from_slice(n2);
    prf(pmk, b"Pairwise key expansion", &d, 48)
}

/// RFC 3394 AES key unwrap; `None` if the integrity check fails.
pub fn key_unwrap(kek: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 24 || data.len() % 8 != 0 {
        return None;
    }
    let n = data.len() / 8 - 1;
    let aes = aes::Aes::new(kek);
    let mut a: [u8; 8] = data[..8].try_into().ok()?;
    let mut r: Vec<[u8; 8]> = data[8..].chunks(8).map(|c| c.try_into().unwrap()).collect();
    for j in (0..6).rev() {
        for i in (1..=n).rev() {
            let t = (n * j + i) as u64;
            let mut b = [0u8; 16];
            let av = u64::from_be_bytes(a) ^ t;
            b[..8].copy_from_slice(&av.to_be_bytes());
            b[8..].copy_from_slice(&r[i - 1]);
            aes.decrypt(&mut b);
            a.copy_from_slice(&b[..8]);
            r[i - 1].copy_from_slice(&b[8..]);
        }
    }
    if a != [0xa6; 8] {
        return None;
    }
    Some(r.concat())
}

fn ccm_nonce(a2: &[u8], pn: u64, prio: u8) -> [u8; 13] {
    let mut n = [0u8; 13];
    n[0] = prio;
    n[1..7].copy_from_slice(a2);
    n[7..13].copy_from_slice(&pn.to_be_bytes()[2..]);
    n
}

/// Additional authenticated data from a (non-QoS, 3-address) data header.
fn ccm_aad(hdr: &[u8]) -> Vec<u8> {
    let fc = u16::from_le_bytes([hdr[0], hdr[1]]);
    let fc = (fc & !0x0070 & !0x3800) | 0x4000;
    let mut a = Vec::with_capacity(22);
    a.extend_from_slice(&fc.to_le_bytes());
    a.extend_from_slice(&hdr[4..22]);
    let sc = u16::from_le_bytes([hdr[22], hdr[23]]) & 0x000f;
    a.extend_from_slice(&sc.to_le_bytes());
    a
}

fn ccm_core(aes: &aes::Aes, nonce: &[u8; 13], aad: &[u8], msg: &mut [u8], encrypt: bool) -> [u8; 8] {
    // counter mode
    let ctr = |i: u16| {
        let mut b = [0u8; 16];
        b[0] = 1;
        b[1..14].copy_from_slice(nonce);
        b[14..16].copy_from_slice(&i.to_be_bytes());
        aes.encrypt(&mut b);
        b
    };
    let mut plain = msg.to_vec();
    if !encrypt {
        for (k, chunk) in plain.chunks_mut(16).enumerate() {
            let s = ctr(k as u16 + 1);
            for (x, y) in chunk.iter_mut().zip(s.iter()) {
                *x ^= y;
            }
        }
    }
    // CBC-MAC
    let mut x = [0u8; 16];
    x[0] = 0x59;
    x[1..14].copy_from_slice(nonce);
    x[14..16].copy_from_slice(&(plain.len() as u16).to_be_bytes());
    aes.encrypt(&mut x);
    let mut a = Vec::new();
    a.extend_from_slice(&(aad.len() as u16).to_be_bytes());
    a.extend_from_slice(aad);
    while a.len() % 16 != 0 {
        a.push(0);
    }
    for blocks in [&a[..], &plain[..]] {
        for chunk in blocks.chunks(16) {
            for (i, b) in chunk.iter().enumerate() {
                x[i] ^= b;
            }
            aes.encrypt(&mut x);
        }
    }
    let s0 = ctr(0);
    let mut mic = [0u8; 8];
    for i in 0..8 {
        mic[i] = x[i] ^ s0[i];
    }
    if encrypt {
        for (k, chunk) in msg.chunks_mut(16).enumerate() {
            let s = ctr(k as u16 + 1);
            for (x, y) in chunk.iter_mut().zip(s.iter()) {
                *x ^= y;
            }
        }
    } else {
        msg.copy_from_slice(&plain);
    }
    mic
}

/// Encrypt a data frame body: returns header || CCMP header || ciphertext || MIC.
/// `hdr` is the 24-byte MAC header (the Protected bit is set here).
pub fn ccmp_encrypt(tk: &[u8], hdr: &[u8], body: &[u8], pn: u64, key_id: u8) -> Vec<u8> {
    let mut h = hdr[..24].to_vec();
    h[1] |= 0x40;
    let aes = aes::Aes::new(tk);
    let nonce = ccm_nonce(&h[10..16], pn, 0);
    let aad = ccm_aad(&h);
    let mut data = body.to_vec();
    let mic = ccm_core(&aes, &nonce, &aad, &mut data, true);
    let p = pn.to_le_bytes();
    let mut out = h;
    out.extend_from_slice(&[p[0], p[1], 0, 0x20 | (key_id << 6), p[2], p[3], p[4], p[5]]);
    out.extend_from_slice(&data);
    out.extend_from_slice(&mic);
    out
}

/// Decrypt a protected 24-byte-header data frame: (key id, PN, plaintext body).
pub fn ccmp_decrypt(key_for: impl Fn(u8) -> Option<Vec<u8>>, frame: &[u8]) -> Option<(u8, u64, Vec<u8>)> {
    if frame.len() < 24 + 8 + 8 {
        return None;
    }
    let hdr = &frame[..24];
    let ch = &frame[24..32];
    if ch[3] & 0x20 == 0 {
        return None; // not an extended IV: not CCMP
    }
    let key_id = ch[3] >> 6;
    let pn = u64::from_le_bytes([ch[0], ch[1], ch[4], ch[5], ch[6], ch[7], 0, 0]);
    let tk = key_for(key_id)?;
    let aes = aes::Aes::new(&tk);
    let nonce = ccm_nonce(&hdr[10..16], pn, 0);
    let aad = ccm_aad(hdr);
    let (ct, mic) = frame[32..].split_at(frame.len() - 32 - 8);
    let mut data = ct.to_vec();
    let want = ccm_core(&aes, &nonce, &aad, &mut data, false);
    if want != mic {
        return None;
    }
    Some((key_id, pn, data))
}

/// EAPOL-Key MIC (HMAC-SHA1-128 over the frame with a zero MIC field).
pub fn eapol_mic(kck: &[u8], frame: &[u8]) -> [u8; 16] {
    let mut f = frame.to_vec();
    if f.len() >= 97 {
        f[81..97].fill(0);
    }
    let h = hmac_sha1(kck, &[&f]);
    h[..16].try_into().unwrap()
}
