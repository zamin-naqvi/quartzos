//! Big unsigned integers for signature verification: Montgomery arithmetic
//! modulo an odd number (RSA moduli, elliptic-curve primes and orders).
//! Numbers are little-endian `u32` limbs. Verification handles public data
//! only, so constant time is not needed here.

use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

pub type Limbs = Vec<u32>;

pub fn from_be(b: &[u8], limbs: usize) -> Limbs {
    let mut v = vec![0u32; limbs.max(b.len().div_ceil(4))];
    for (i, &byte) in b.iter().rev().enumerate() {
        v[i / 4] |= (byte as u32) << (8 * (i % 4));
    }
    v.truncate(limbs.max(1));
    v
}

pub fn to_be(a: &[u32], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for i in 0..len {
        let limb = i / 4;
        if limb < a.len() {
            out[len - 1 - i] = (a[limb] >> (8 * (i % 4))) as u8;
        }
    }
    out
}

pub fn cmp(a: &[u32], b: &[u32]) -> Ordering {
    let n = a.len().max(b.len());
    for i in (0..n).rev() {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x.cmp(&y);
        }
    }
    Ordering::Equal
}

pub fn is_zero(a: &[u32]) -> bool {
    a.iter().all(|&x| x == 0)
}

/// a -= b (a >= b), same length.
fn sub_in(a: &mut [u32], b: &[u32]) {
    let mut borrow = 0i64;
    for i in 0..a.len() {
        let t = a[i] as i64 - b.get(i).copied().unwrap_or(0) as i64 - borrow;
        a[i] = t as u32;
        borrow = (t < 0) as i64;
    }
}

/// Montgomery context for an odd modulus.
#[derive(Clone)]
pub struct Mont {
    pub n: Limbs,
    n0: u32,
    r2: Limbs,
    pub one: Limbs,
}

impl Mont {
    pub fn new(n: Limbs) -> Mont {
        let k = n.len();
        // n0 = -n^-1 mod 2^32 (Newton iteration)
        let mut inv: u32 = 1;
        for _ in 0..5 {
            inv = inv.wrapping_mul(2u32.wrapping_sub(n[0].wrapping_mul(inv)));
        }
        let n0 = inv.wrapping_neg();
        // R mod n, then R^2 mod n by doubling
        let mut r = vec![0u32; k];
        r[0] = 1;
        let mut m = Mont { n: n.clone(), n0, r2: Vec::new(), one: Vec::new() };
        for _ in 0..(64 * k) {
            m.double_mod(&mut r);
        }
        m.r2 = r;
        m.one = m.to_mont(&{
            let mut o = vec![0u32; k];
            o[0] = 1;
            o
        });
        m
    }

    fn double_mod(&self, a: &mut [u32]) {
        let mut carry = 0u32;
        for x in a.iter_mut() {
            let nc = *x >> 31;
            *x = (*x << 1) | carry;
            carry = nc;
        }
        if carry != 0 || cmp(a, &self.n) != Ordering::Less {
            sub_in(a, &self.n);
        }
    }

    /// a * b * R^-1 mod n (CIOS).
    pub fn mul(&self, a: &[u32], b: &[u32]) -> Limbs {
        let k = self.n.len();
        let mut t = vec![0u32; k + 2];
        for i in 0..k {
            let ai = a[i] as u64;
            let mut c = 0u64;
            for j in 0..k {
                let s = t[j] as u64 + ai * b[j] as u64 + c;
                t[j] = s as u32;
                c = s >> 32;
            }
            let s = t[k] as u64 + c;
            t[k] = s as u32;
            t[k + 1] = (s >> 32) as u32;
            let m = t[0].wrapping_mul(self.n0) as u64;
            let s = t[0] as u64 + m * self.n[0] as u64;
            let mut c = s >> 32;
            for j in 1..k {
                let s = t[j] as u64 + m * self.n[j] as u64 + c;
                t[j - 1] = s as u32;
                c = s >> 32;
            }
            let s = t[k] as u64 + c;
            t[k - 1] = s as u32;
            t[k] = t[k + 1] + (s >> 32) as u32;
        }
        let mut r: Limbs = t[..k].to_vec();
        if t[k] != 0 || cmp(&r, &self.n) != Ordering::Less {
            sub_in(&mut r, &self.n);
        }
        r
    }

    pub fn to_mont(&self, a: &[u32]) -> Limbs {
        let mut x = a.to_vec();
        x.resize(self.n.len(), 0);
        self.mul(&x, &self.r2)
    }

    pub fn from_mont(&self, a: &[u32]) -> Limbs {
        let mut one = vec![0u32; self.n.len()];
        one[0] = 1;
        self.mul(a, &one)
    }

    pub fn add(&self, a: &[u32], b: &[u32]) -> Limbs {
        let k = self.n.len();
        let mut r = vec![0u32; k];
        let mut c = 0u64;
        for i in 0..k {
            let s = a[i] as u64 + b[i] as u64 + c;
            r[i] = s as u32;
            c = s >> 32;
        }
        if c != 0 || cmp(&r, &self.n) != Ordering::Less {
            sub_in(&mut r, &self.n);
        }
        r
    }

    pub fn sub(&self, a: &[u32], b: &[u32]) -> Limbs {
        let mut r = a.to_vec();
        if cmp(a, b) == Ordering::Less {
            // r = a + n - b
            let mut c = 0u64;
            for i in 0..r.len() {
                let s = r[i] as u64 + self.n[i] as u64 + c;
                r[i] = s as u32;
                c = s >> 32;
            }
            // the carry out of the top limb cancels against the borrow below
            sub_in_wrapping(&mut r, b);
        } else {
            sub_in(&mut r, b);
        }
        r
    }

    /// base^exp mod n, everything in normal (non-Montgomery) form.
    pub fn pow(&self, base: &[u32], exp: &[u32]) -> Limbs {
        let b = self.to_mont(base);
        let mut acc = self.one.clone();
        let bits = exp.len() * 32;
        let mut started = false;
        for i in (0..bits).rev() {
            if started {
                acc = self.mul(&acc, &acc);
            }
            if (exp[i / 32] >> (i % 32)) & 1 == 1 {
                acc = self.mul(&acc, &b);
                started = true;
            }
        }
        self.from_mont(&acc)
    }

    /// a^-1 mod n for prime n (Fermat), Montgomery form in and out.
    pub fn inv(&self, a: &[u32]) -> Limbs {
        let mut e = self.n.clone();
        let mut borrow = 2u64;
        for x in e.iter_mut() {
            let t = *x as i64 - borrow as i64;
            *x = t as u32;
            borrow = (t < 0) as u64;
        }
        // exponentiate in Montgomery form
        let mut acc = self.one.clone();
        for i in (0..e.len() * 32).rev() {
            acc = self.mul(&acc, &acc);
            if (e[i / 32] >> (i % 32)) & 1 == 1 {
                acc = self.mul(&acc, a);
            }
        }
        acc
    }

    /// x mod n for x below 2n (one conditional subtraction).
    pub fn reduce_once(&self, x: &[u32]) -> Limbs {
        let mut r = x.to_vec();
        r.resize(self.n.len(), 0);
        if cmp(&r, &self.n) != Ordering::Less {
            sub_in(&mut r, &self.n);
        }
        r
    }
}

fn sub_in_wrapping(a: &mut [u32], b: &[u32]) {
    let mut borrow = 0i64;
    for i in 0..a.len() {
        let t = a[i] as i64 - b.get(i).copied().unwrap_or(0) as i64 - borrow;
        a[i] = t as u32;
        borrow = (t < 0) as i64;
    }
}
