//! AES-128 and AES-256 (FIPS 197) in GCM mode (NIST SP 800-38D).

use alloc::vec::Vec;

const SBOX: [u8; 256] = {
    // generated from the multiplicative inverse in GF(2^8) and the affine map
    let mut s = [0u8; 256];
    let mut p: u8 = 1;
    let mut q: u8 = 1;
    loop {
        // p *= 3
        p = p ^ (p << 1) ^ (if p & 0x80 != 0 { 0x1b } else { 0 });
        // q /= 3
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        s[p as usize] = x ^ 0x63;
        if p == 1 {
            break;
        }
    }
    s[0] = 0x63;
    s
};

const INV_SBOX: [u8; 256] = {
    let mut inv = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        inv[SBOX[i] as usize] = i as u8;
        i += 1;
    }
    inv
};

fn gmul8(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    while b != 0 {
        if b & 1 != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

fn xtime(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1b } else { 0 }
}

pub struct Aes {
    rk: Vec<[u8; 16]>,
}

impl Aes {
    pub fn new(key: &[u8]) -> Aes {
        let nk = key.len() / 4;
        let rounds = nk + 6;
        let mut w: Vec<[u8; 4]> = key.chunks(4).map(|c| [c[0], c[1], c[2], c[3]]).collect();
        let mut rcon: u8 = 1;
        for i in nk..4 * (rounds + 1) {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t = [SBOX[t[1] as usize] ^ rcon, SBOX[t[2] as usize], SBOX[t[3] as usize], SBOX[t[0] as usize]];
                rcon = xtime(rcon);
            } else if nk > 6 && i % nk == 4 {
                t = [SBOX[t[0] as usize], SBOX[t[1] as usize], SBOX[t[2] as usize], SBOX[t[3] as usize]];
            }
            let p = w[i - nk];
            w.push([p[0] ^ t[0], p[1] ^ t[1], p[2] ^ t[2], p[3] ^ t[3]]);
        }
        let rk = w
            .chunks(4)
            .map(|c| {
                let mut k = [0u8; 16];
                for (j, word) in c.iter().enumerate() {
                    k[4 * j..4 * j + 4].copy_from_slice(word);
                }
                k
            })
            .collect();
        Aes { rk }
    }

    pub fn encrypt(&self, block: &mut [u8; 16]) {
        let n = self.rk.len() - 1;
        for i in 0..16 {
            block[i] ^= self.rk[0][i];
        }
        for r in 1..=n {
            // SubBytes + ShiftRows
            let mut t = [0u8; 16];
            for c in 0..4 {
                for row in 0..4 {
                    t[4 * c + row] = SBOX[block[4 * ((c + row) % 4) + row] as usize];
                }
            }
            if r != n {
                // MixColumns
                for c in 0..4 {
                    let a = [t[4 * c], t[4 * c + 1], t[4 * c + 2], t[4 * c + 3]];
                    let all = a[0] ^ a[1] ^ a[2] ^ a[3];
                    for row in 0..4 {
                        t[4 * c + row] = a[row] ^ all ^ xtime(a[row] ^ a[(row + 1) % 4]);
                    }
                }
            }
            for i in 0..16 {
                block[i] = t[i] ^ self.rk[r][i];
            }
        }
    }
}

impl Aes {
    /// The inverse cipher (key unwrap needs it).
    pub fn decrypt(&self, block: &mut [u8; 16]) {
        let n = self.rk.len() - 1;
        for i in 0..16 {
            block[i] ^= self.rk[n][i];
        }
        for r in (0..n).rev() {
            // InvShiftRows + InvSubBytes
            let mut t = [0u8; 16];
            for c in 0..4 {
                for row in 0..4 {
                    t[4 * ((c + row) % 4) + row] = INV_SBOX[block[4 * c + row] as usize];
                }
            }
            for i in 0..16 {
                t[i] ^= self.rk[r][i];
            }
            if r != 0 {
                // InvMixColumns
                for c in 0..4 {
                    let a = [t[4 * c], t[4 * c + 1], t[4 * c + 2], t[4 * c + 3]];
                    for row in 0..4 {
                        t[4 * c + row] = gmul8(a[row], 14) ^ gmul8(a[(row + 1) % 4], 11) ^ gmul8(a[(row + 2) % 4], 13) ^ gmul8(a[(row + 3) % 4], 9);
                    }
                }
            }
            *block = t;
        }
    }
}

/// GHASH multiplication in GF(2^128) (bit-reflected, as in the spec).
fn gmul(x: u128, y: u128) -> u128 {
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        if (x >> (127 - i)) & 1 == 1 {
            z ^= v;
        }
        v = if v & 1 == 1 { (v >> 1) ^ (0xe1u128 << 120) } else { v >> 1 };
    }
    z
}

fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> u128 {
    let mut y = 0u128;
    for part in [aad, ct] {
        for chunk in part.chunks(16) {
            let mut b = [0u8; 16];
            b[..chunk.len()].copy_from_slice(chunk);
            y = gmul(y ^ u128::from_be_bytes(b), h);
        }
    }
    let lens = ((aad.len() as u128 * 8) << 64) | (ct.len() as u128 * 8);
    gmul(y ^ lens, h)
}

pub struct Gcm {
    aes: Aes,
    h: u128,
}

impl Gcm {
    pub fn new(key: &[u8]) -> Gcm {
        let aes = Aes::new(key);
        let mut z = [0u8; 16];
        aes.encrypt(&mut z);
        Gcm { aes, h: u128::from_be_bytes(z) }
    }

    fn ctr(&self, nonce: &[u8; 12], data: &mut [u8]) {
        for (i, chunk) in data.chunks_mut(16).enumerate() {
            let mut cb = [0u8; 16];
            cb[..12].copy_from_slice(nonce);
            cb[12..].copy_from_slice(&(i as u32 + 2).to_be_bytes());
            self.aes.encrypt(&mut cb);
            for (b, k) in chunk.iter_mut().zip(cb.iter()) {
                *b ^= k;
            }
        }
    }

    fn tag(&self, nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let s = ghash(self.h, aad, ct);
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        self.aes.encrypt(&mut j0);
        (u128::from_be_bytes(j0) ^ s).to_be_bytes()
    }

    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], plain: &[u8]) -> Vec<u8> {
        let mut out = plain.to_vec();
        self.ctr(nonce, &mut out);
        let t = self.tag(nonce, aad, &out);
        out.extend_from_slice(&t);
        out
    }

    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &[u8]) -> Option<Vec<u8>> {
        if data.len() < 16 {
            return None;
        }
        let (ct, t) = data.split_at(data.len() - 16);
        let want = self.tag(nonce, aad, ct);
        let mut diff = 0u8;
        for (a, b) in want.iter().zip(t) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return None;
        }
        let mut out = ct.to_vec();
        self.ctr(nonce, &mut out);
        Some(out)
    }
}
