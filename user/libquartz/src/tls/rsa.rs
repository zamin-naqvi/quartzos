//! RSA signature verification: PKCS #1 v1.5 and PSS (RFC 8017).

use alloc::vec::Vec;

use super::bignum::{self, Mont};
use super::sha2::Hash;

/// s^e mod n as a big-endian block the size of n.
fn public_op(n: &[u8], e: &[u8], sig: &[u8]) -> Option<Vec<u8>> {
    let n = {
        let mut n = n;
        while n.len() > 1 && n[0] == 0 {
            n = &n[1..];
        }
        n
    };
    if sig.len() != n.len() || n.len() < 128 || n.len() > 1024 || n[n.len() - 1] & 1 == 0 {
        return None;
    }
    let k = n.len().div_ceil(4);
    let nl = bignum::from_be(n, k);
    let s = bignum::from_be(sig, k);
    if bignum::cmp(&s, &nl) != core::cmp::Ordering::Less {
        return None;
    }
    let m = Mont::new(nl);
    let el = bignum::from_be(e, e.len().div_ceil(4).max(1));
    Some(bignum::to_be(&m.pow(&s, &el), n.len()))
}

fn digest_info(h: Hash) -> &'static [u8] {
    match h {
        Hash::Sha256 => &[0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20],
        Hash::Sha384 => &[0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02, 0x05, 0x00, 0x04, 0x30],
        Hash::Sha512 => &[0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00, 0x04, 0x40],
    }
}

pub fn verify_pkcs1(n: &[u8], e: &[u8], h: Hash, msg: &[u8], sig: &[u8]) -> bool {
    let Some(em) = public_op(n, e, sig) else { return false };
    let di = digest_info(h);
    let digest = h.digest(msg);
    let t_len = di.len() + digest.len();
    if em.len() < t_len + 11 {
        return false;
    }
    let ps_len = em.len() - t_len - 3;
    em[0] == 0
        && em[1] == 1
        && em[2..2 + ps_len].iter().all(|&b| b == 0xff)
        && em[2 + ps_len] == 0
        && &em[3 + ps_len..3 + ps_len + di.len()] == di
        && em[3 + ps_len + di.len()..] == digest[..]
}

fn mgf1(h: Hash, seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut c = 0u32;
    while out.len() < len {
        let mut d = seed.to_vec();
        d.extend_from_slice(&c.to_be_bytes());
        out.extend(h.digest(&d));
        c += 1;
    }
    out.truncate(len);
    out
}

/// RSASSA-PSS with MGF1 of the same hash and salt length = hash length.
pub fn verify_pss(n: &[u8], e: &[u8], h: Hash, msg: &[u8], sig: &[u8]) -> bool {
    let Some(em_full) = public_op(n, e, sig) else { return false };
    let mod_bits = {
        let mut n = n;
        while n.len() > 1 && n[0] == 0 {
            n = &n[1..];
        }
        n.len() * 8 - n[0].leading_zeros() as usize
    };
    let em_bits = mod_bits - 1;
    let em_len = em_bits.div_ceil(8);
    let em = &em_full[em_full.len() - em_len..];
    if em_full.len() > em_len && em_full[0] != 0 {
        return false;
    }
    let hl = h.len();
    let s_len = hl;
    if em_len < hl + s_len + 2 || em[em_len - 1] != 0xbc {
        return false;
    }
    let (masked, rest) = em.split_at(em_len - hl - 1);
    let hh = &rest[..hl];
    let top_bits = 8 * em_len - em_bits;
    if top_bits > 0 && masked[0] >> (8 - top_bits) != 0 {
        return false;
    }
    let mask = mgf1(h, hh, masked.len());
    let mut db: Vec<u8> = masked.iter().zip(&mask).map(|(a, b)| a ^ b).collect();
    if top_bits > 0 {
        db[0] &= 0xff >> top_bits;
    }
    let ps = em_len - hl - s_len - 2;
    if db[..ps].iter().any(|&b| b != 0) || db[ps] != 1 {
        return false;
    }
    let salt = &db[db.len() - s_len..];
    let mut m2 = alloc::vec![0u8; 8];
    m2.extend(h.digest(msg));
    m2.extend_from_slice(salt);
    h.digest(&m2) == hh
}
