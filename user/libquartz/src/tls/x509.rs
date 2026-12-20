//! X.509 certificates (RFC 5280): DER parsing, signature checks, chain
//! building to a trusted root, host name matching.

use alloc::string::String;
use alloc::vec::Vec;

use super::ecc::{self, Curve};
use super::rsa;
use super::sha2::Hash;

/// One DER element: (tag, contents, total length including the header).
pub fn der(b: &[u8]) -> Option<(u8, &[u8], usize)> {
    let tag = *b.first()?;
    let l0 = *b.get(1)? as usize;
    let (len, hdr) = if l0 < 0x80 {
        (l0, 2)
    } else {
        let n = l0 & 0x7f;
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = len << 8 | *b.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let end = hdr.checked_add(len)?;
    Some((tag, b.get(hdr..end)?, end))
}

/// The elements inside a constructed value.
pub fn items(mut b: &[u8]) -> Vec<(u8, &[u8], &[u8])> {
    let mut v = Vec::new();
    while !b.is_empty() {
        let Some((t, c, n)) = der(b) else { break };
        v.push((t, c, &b[..n]));
        b = &b[n..];
    }
    v
}

#[derive(Clone, Debug)]
pub enum Key {
    Rsa { n: Vec<u8>, e: Vec<u8> },
    Ec { curve: Curve, point: Vec<u8> },
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SigAlg {
    RsaPkcs1(Hash),
    RsaPss(Hash),
    Ecdsa(Hash),
    Unknown,
}

pub struct Cert {
    pub der: Vec<u8>,
    tbs: (usize, usize),
    pub sig_alg: SigAlg,
    pub sig: Vec<u8>,
    pub issuer: Vec<u8>,
    pub subject: Vec<u8>,
    pub key: Key,
    pub not_before: i64,
    pub not_after: i64,
    pub dns_names: Vec<String>,
    pub is_ca: Option<bool>,
}

const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];

fn sig_alg(oid: &[u8]) -> SigAlg {
    match oid {
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b] => SigAlg::RsaPkcs1(Hash::Sha256),
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c] => SigAlg::RsaPkcs1(Hash::Sha384),
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d] => SigAlg::RsaPkcs1(Hash::Sha512),
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a] => SigAlg::RsaPss(Hash::Sha256),
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02] => SigAlg::Ecdsa(Hash::Sha256),
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03] => SigAlg::Ecdsa(Hash::Sha384),
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04] => SigAlg::Ecdsa(Hash::Sha512),
        _ => SigAlg::Unknown,
    }
}

fn parse_time(tag: u8, c: &[u8]) -> Option<i64> {
    let s = core::str::from_utf8(c).ok()?;
    let d = |i: usize| s.get(i..i + 2)?.parse::<i64>().ok();
    let (year, off) = if tag == 0x17 {
        let y = d(0)?;
        (if y >= 50 { 1900 + y } else { 2000 + y }, 2)
    } else {
        (s.get(0..4)?.parse::<i64>().ok()?, 4)
    };
    let (mo, da, h, mi, se) = (d(off)?, d(off + 2)?, d(off + 4)?, d(off + 6)?, d(off + 8).unwrap_or(0));
    Some(days_from_civil(year, mo, da) * 86400 + h * 3600 + mi * 60 + se)
}

pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn parse_spki(spki: &[u8]) -> Key {
    let parts = items(spki);
    let (Some(alg), Some(bits)) = (parts.first(), parts.get(1)) else { return Key::Unknown };
    let a = items(alg.1);
    let Some(oid) = a.first() else { return Key::Unknown };
    let key = bits.1.get(1..).unwrap_or(&[]); // BIT STRING: skip unused-bits byte
    if oid.1 == OID_RSA {
        if let Some((_, seq, _)) = der(key) {
            let f = items(seq);
            if f.len() >= 2 {
                return Key::Rsa { n: f[0].1.to_vec(), e: f[1].1.to_vec() };
            }
        }
    } else if oid.1 == OID_EC {
        let curve = match a.get(1).map(|x| x.1) {
            Some(OID_P256) => Curve::P256,
            Some(OID_P384) => Curve::P384,
            _ => return Key::Unknown,
        };
        return Key::Ec { curve, point: key.to_vec() };
    }
    Key::Unknown
}

impl Cert {
    pub fn parse(d: &[u8]) -> Option<Cert> {
        let (t, body, _) = der(d)?;
        if t != 0x30 {
            return None;
        }
        let top = items(body);
        let (tbs_raw, alg, sigbits) = (top.first()?.2, top.get(1)?.1, top.get(2)?.1);
        let tbs_off = tbs_raw.as_ptr() as usize - d.as_ptr() as usize;
        let sig_alg = sig_alg(items(alg).first()?.1);
        let sig = sigbits.get(1..)?.to_vec();
        let f = items(top.first()?.1);
        let mut i = 0;
        if f.first()?.0 == 0xa0 {
            i = 1; // version
        }
        let issuer = f.get(i + 2)?.2.to_vec();
        let validity = items(f.get(i + 3)?.1);
        let not_before = parse_time(validity.first()?.0, validity.first()?.1)?;
        let not_after = parse_time(validity.get(1)?.0, validity.get(1)?.1)?;
        let subject = f.get(i + 4)?.2.to_vec();
        let key = parse_spki(f.get(i + 5)?.1);
        let mut dns_names = Vec::new();
        let mut is_ca = None;
        for x in &f[i + 6..] {
            if x.0 != 0xa3 {
                continue;
            }
            let Some((_, exts, _)) = der(x.1) else { continue };
            for e in items(exts) {
                let parts = items(e.1);
                let Some(oid) = parts.first() else { continue };
                let value = parts.last().map(|p| p.1).unwrap_or(&[]);
                match oid.1 {
                    [0x55, 0x1d, 0x11] => {
                        if let Some((_, names, _)) = der(value) {
                            for n in items(names) {
                                if n.0 == 0x82 {
                                    dns_names.push(String::from_utf8_lossy(n.1).to_lowercase());
                                }
                            }
                        }
                    }
                    [0x55, 0x1d, 0x13] => {
                        let ca = der(value).map(|(_, s, _)| items(s).first().is_some_and(|b| b.0 == 0x01 && b.1.first() == Some(&0xff)));
                        is_ca = Some(ca.unwrap_or(false));
                    }
                    _ => {}
                }
            }
        }
        Some(Cert {
            der: d.to_vec(),
            tbs: (tbs_off, tbs_raw.len()),
            sig_alg,
            sig,
            issuer,
            subject,
            key,
            not_before,
            not_after,
            dns_names,
            is_ca,
        })
    }

    pub fn tbs(&self) -> &[u8] {
        &self.der[self.tbs.0..self.tbs.0 + self.tbs.1]
    }

    /// Is `self` signed by `issuer`'s key?
    pub fn signed_by(&self, issuer: &Key) -> bool {
        verify(issuer, self.sig_alg, self.tbs(), &self.sig)
    }

    pub fn matches_host(&self, host: &str) -> bool {
        let host = host.to_lowercase();
        self.dns_names.iter().any(|n| {
            if let Some(rest) = n.strip_prefix("*.") {
                host.split_once('.').is_some_and(|(first, tail)| !first.is_empty() && tail == rest)
            } else {
                *n == host
            }
        })
    }
}

/// Verify `sig` over `msg` with `key`.
pub fn verify(key: &Key, alg: SigAlg, msg: &[u8], sig: &[u8]) -> bool {
    match (key, alg) {
        (Key::Rsa { n, e }, SigAlg::RsaPkcs1(h)) => rsa::verify_pkcs1(n, e, h, msg, sig),
        (Key::Rsa { n, e }, SigAlg::RsaPss(h)) => rsa::verify_pss(n, e, h, msg, sig),
        (Key::Ec { curve, point }, SigAlg::Ecdsa(h)) => {
            let Some((_, seq, _)) = der(sig) else { return false };
            let rs = items(seq);
            if rs.len() != 2 {
                return false;
            }
            ecc::verify(*curve, point, &h.digest(msg), rs[0].1, rs[1].1)
        }
        _ => false,
    }
}

/// Trusted root certificates (from a PEM bundle).
pub struct Roots {
    pub certs: Vec<Cert>,
}

impl Roots {
    pub fn from_pem(pem: &[u8]) -> Roots {
        let text = String::from_utf8_lossy(pem);
        let mut certs = Vec::new();
        let mut cur: Option<String> = None;
        for line in text.lines() {
            let l = line.trim();
            if l == "-----BEGIN CERTIFICATE-----" {
                cur = Some(String::new());
            } else if l == "-----END CERTIFICATE-----" {
                if let Some(b64) = cur.take() {
                    if let Some(c) = base64(&b64).and_then(|d| Cert::parse(&d)) {
                        certs.push(c);
                    }
                }
            } else if let Some(c) = cur.as_mut() {
                c.push_str(l);
            }
        }
        Roots { certs }
    }
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        } as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Check a server's chain (leaf first) for `host` at Unix time `now`.
pub fn verify_chain(chain: &[Cert], host: &str, now: i64, roots: &Roots) -> Result<(), String> {
    let leaf = chain.first().ok_or("the server sent no certificate")?;
    if !leaf.matches_host(host) {
        return Err(alloc::format!("the certificate is for {:?}, not {host}", leaf.dns_names.first().map(|s| s.as_str()).unwrap_or("?")));
    }
    let slack = 86_400;
    let mut cur = leaf;
    for depth in 0..8 {
        if now + slack < cur.not_before || now - slack > cur.not_after {
            return Err(alloc::format!("certificate {} is expired or not yet valid (check the clock)", depth));
        }
        if depth > 0 && cur.is_ca == Some(false) {
            return Err("an intermediate certificate is not a CA".into());
        }
        // a trusted root signed it?
        for r in roots.certs.iter().filter(|r| r.subject == cur.issuer) {
            if cur.signed_by(&r.key) {
                return Ok(());
            }
        }
        // the certificate itself is a trusted root
        if roots.certs.iter().any(|r| r.der == cur.der) {
            return Ok(());
        }
        // next certificate the server sent
        let next = chain.iter().find(|c| c.subject == cur.issuer && !core::ptr::eq(*c, cur));
        match next {
            Some(n) if cur.signed_by(&n.key) => cur = n,
            Some(_) => return Err("a certificate signature does not verify".into()),
            None => return Err("the certificate is not from a trusted authority".into()),
        }
    }
    Err("certificate chain too long".into())
}
