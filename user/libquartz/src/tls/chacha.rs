//! ChaCha20-Poly1305 AEAD (RFC 8439).

use alloc::vec::Vec;

fn quarter(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

fn block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut s = [0u32; 16];
    s[0] = 0x61707865;
    s[1] = 0x3320646e;
    s[2] = 0x79622d32;
    s[3] = 0x6b206574;
    for i in 0..8 {
        s[4 + i] = u32::from_le_bytes(key[4 * i..4 * i + 4].try_into().unwrap());
    }
    s[12] = counter;
    for i in 0..3 {
        s[13 + i] = u32::from_le_bytes(nonce[4 * i..4 * i + 4].try_into().unwrap());
    }
    let init = s;
    for _ in 0..10 {
        quarter(&mut s, 0, 4, 8, 12);
        quarter(&mut s, 1, 5, 9, 13);
        quarter(&mut s, 2, 6, 10, 14);
        quarter(&mut s, 3, 7, 11, 15);
        quarter(&mut s, 0, 5, 10, 15);
        quarter(&mut s, 1, 6, 11, 12);
        quarter(&mut s, 2, 7, 8, 13);
        quarter(&mut s, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        out[4 * i..4 * i + 4].copy_from_slice(&s[i].wrapping_add(init[i]).to_le_bytes());
    }
    out
}

fn xor_stream(key: &[u8; 32], counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    for (i, chunk) in data.chunks_mut(64).enumerate() {
        let ks = block(key, counter.wrapping_add(i as u32), nonce);
        for (b, k) in chunk.iter_mut().zip(ks.iter()) {
            *b ^= k;
        }
    }
}

/// Poly1305 one-time authenticator (26-bit limbs).
fn poly1305(key: &[u8; 32], msg: &[u8]) -> [u8; 16] {
    let le = |o: usize| u32::from_le_bytes(key[o..o + 4].try_into().unwrap());
    let r0 = le(0) & 0x3ffffff;
    let r1 = (le(3) >> 2) & 0x3ffff03;
    let r2 = (le(6) >> 4) & 0x3ffc0ff;
    let r3 = (le(9) >> 6) & 0x3f03fff;
    let r4 = (le(12) >> 8) & 0x00fffff;
    let (s1, s2, s3, s4) = (r1 * 5, r2 * 5, r3 * 5, r4 * 5);
    let (mut h0, mut h1, mut h2, mut h3, mut h4) = (0u32, 0u32, 0u32, 0u32, 0u32);
    for chunk in msg.chunks(16) {
        let mut b = [0u8; 17];
        b[..chunk.len()].copy_from_slice(chunk);
        b[chunk.len()] = 1;
        let g = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        h0 = h0.wrapping_add(g(0) & 0x3ffffff);
        h1 = h1.wrapping_add((g(3) >> 2) & 0x3ffffff);
        h2 = h2.wrapping_add((g(6) >> 4) & 0x3ffffff);
        h3 = h3.wrapping_add((g(9) >> 6) & 0x3ffffff);
        h4 = h4.wrapping_add((g(12) >> 8) | (b[16] as u32) << 24);
        let m = |a: u32, b: u32| a as u64 * b as u64;
        let d0 = m(h0, r0) + m(h1, s4) + m(h2, s3) + m(h3, s2) + m(h4, s1);
        let mut d1 = m(h0, r1) + m(h1, r0) + m(h2, s4) + m(h3, s3) + m(h4, s2);
        let mut d2 = m(h0, r2) + m(h1, r1) + m(h2, r0) + m(h3, s4) + m(h4, s3);
        let mut d3 = m(h0, r3) + m(h1, r2) + m(h2, r1) + m(h3, r0) + m(h4, s4);
        let mut d4 = m(h0, r4) + m(h1, r3) + m(h2, r2) + m(h3, r1) + m(h4, r0);
        let mut c = (d0 >> 26) as u32;
        h0 = d0 as u32 & 0x3ffffff;
        d1 += c as u64;
        c = (d1 >> 26) as u32;
        h1 = d1 as u32 & 0x3ffffff;
        d2 += c as u64;
        c = (d2 >> 26) as u32;
        h2 = d2 as u32 & 0x3ffffff;
        d3 += c as u64;
        c = (d3 >> 26) as u32;
        h3 = d3 as u32 & 0x3ffffff;
        d4 += c as u64;
        c = (d4 >> 26) as u32;
        h4 = d4 as u32 & 0x3ffffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x3ffffff;
        h1 += c;
    }
    // full carry, then h + -p
    let mut c = h1 >> 26;
    h1 &= 0x3ffffff;
    h2 += c;
    c = h2 >> 26;
    h2 &= 0x3ffffff;
    h3 += c;
    c = h3 >> 26;
    h3 &= 0x3ffffff;
    h4 += c;
    c = h4 >> 26;
    h4 &= 0x3ffffff;
    h0 += c * 5;
    c = h0 >> 26;
    h0 &= 0x3ffffff;
    h1 += c;
    let mut g0 = h0.wrapping_add(5);
    c = g0 >> 26;
    g0 &= 0x3ffffff;
    let mut g1 = h1.wrapping_add(c);
    c = g1 >> 26;
    g1 &= 0x3ffffff;
    let mut g2 = h2.wrapping_add(c);
    c = g2 >> 26;
    g2 &= 0x3ffffff;
    let mut g3 = h3.wrapping_add(c);
    c = g3 >> 26;
    g3 &= 0x3ffffff;
    let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);
    let mask = (g4 >> 31).wrapping_sub(1); // all ones if h >= p
    let nm = !mask;
    h0 = (h0 & nm) | (g0 & mask);
    h1 = (h1 & nm) | (g1 & mask);
    h2 = (h2 & nm) | (g2 & mask);
    h3 = (h3 & nm) | (g3 & mask);
    h4 = (h4 & nm) | (g4 & mask);
    let f0 = (h0 | h1 << 26) as u64;
    let f1 = (h1 >> 6 | h2 << 20) as u64;
    let f2 = (h2 >> 12 | h3 << 14) as u64;
    let f3 = (h3 >> 18 | h4 << 8) as u64;
    let s = |o: usize| u32::from_le_bytes(key[16 + o..20 + o].try_into().unwrap()) as u64;
    let mut out = [0u8; 16];
    let mut acc = (f0 & 0xffffffff) + s(0);
    out[0..4].copy_from_slice(&(acc as u32).to_le_bytes());
    acc = (f1 & 0xffffffff) + s(4) + (acc >> 32);
    out[4..8].copy_from_slice(&(acc as u32).to_le_bytes());
    acc = (f2 & 0xffffffff) + s(8) + (acc >> 32);
    out[8..12].copy_from_slice(&(acc as u32).to_le_bytes());
    acc = (f3 & 0xffffffff) + s(12) + (acc >> 32);
    out[12..16].copy_from_slice(&(acc as u32).to_le_bytes());
    out
}

fn tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let otk: [u8; 32] = block(key, 0, nonce)[..32].try_into().unwrap();
    let mut mac = Vec::with_capacity(aad.len() + ct.len() + 48);
    mac.extend_from_slice(aad);
    mac.resize(mac.len().div_ceil(16) * 16, 0);
    mac.extend_from_slice(ct);
    mac.resize(mac.len().div_ceil(16) * 16, 0);
    mac.extend_from_slice(&(aad.len() as u64).to_le_bytes());
    mac.extend_from_slice(&(ct.len() as u64).to_le_bytes());
    poly1305(&otk, &mac)
}

/// Encrypt in place and return the ciphertext with its 16-byte tag.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plain: &[u8]) -> Vec<u8> {
    let mut out = plain.to_vec();
    xor_stream(key, 1, nonce, &mut out);
    let t = tag(key, nonce, aad, &out);
    out.extend_from_slice(&t);
    out
}

/// Decrypt `ct || tag`; `None` if the tag does not match.
pub fn open(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 16 {
        return None;
    }
    let (ct, t) = data.split_at(data.len() - 16);
    let want = tag(key, nonce, aad, ct);
    let mut diff = 0u8;
    for (a, b) in want.iter().zip(t) {
        diff |= a ^ b;
    }
    if diff != 0 {
        return None;
    }
    let mut out = ct.to_vec();
    xor_stream(key, 1, nonce, &mut out);
    Some(out)
}
