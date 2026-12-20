//! ECDSA signature verification on NIST P-256 and P-384 (FIPS 186-4).

use alloc::vec::Vec;

use super::bignum::{self, Limbs, Mont};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Curve {
    P256,
    P384,
}

struct Params {
    bytes: usize,
    p: &'static str,
    n: &'static str,
    b: &'static str,
    gx: &'static str,
    gy: &'static str,
}

const P256: Params = Params {
    bytes: 32,
    p: "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff",
    n: "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551",
    b: "5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b",
    gx: "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
    gy: "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
};

const P384: Params = Params {
    bytes: 48,
    p: "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff",
    n: "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973",
    b: "b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef",
    gx: "aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7",
    gy: "3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
};

fn hex(s: &str) -> Vec<u8> {
    let v: Vec<u8> = s.bytes().map(|c| (c as char).to_digit(16).unwrap() as u8).collect();
    v.chunks(2).map(|p| p[0] << 4 | p[1]).collect()
}

impl Curve {
    fn params(self) -> &'static Params {
        match self {
            Curve::P256 => &P256,
            Curve::P384 => &P384,
        }
    }
    pub fn bytes(self) -> usize {
        self.params().bytes
    }
}

/// Jacobian point in Montgomery form; z = 0 is infinity.
#[derive(Clone)]
struct Pt {
    x: Limbs,
    y: Limbs,
    z: Limbs,
}

struct Ctx {
    f: Mont,
    b: Limbs,
    k: usize,
}

impl Ctx {
    fn inf(&self) -> Pt {
        Pt { x: self.f.one.clone(), y: self.f.one.clone(), z: alloc::vec![0; self.k] }
    }

    fn double(&self, p: &Pt) -> Pt {
        if bignum::is_zero(&p.z) {
            return p.clone();
        }
        let f = &self.f;
        // dbl-2001-b (a = -3)
        let delta = f.mul(&p.z, &p.z);
        let gamma = f.mul(&p.y, &p.y);
        let beta = f.mul(&p.x, &gamma);
        let t = f.mul(&f.sub(&p.x, &delta), &f.add(&p.x, &delta));
        let alpha = f.add(&f.add(&t, &t), &t);
        let beta4 = f.add(&f.add(&beta, &beta), &f.add(&beta, &beta));
        let beta8 = f.add(&beta4, &beta4);
        let x3 = f.sub(&f.mul(&alpha, &alpha), &beta8);
        let yz = f.add(&p.y, &p.z);
        let z3 = f.sub(&f.sub(&f.mul(&yz, &yz), &gamma), &delta);
        let g2 = f.mul(&gamma, &gamma);
        let g8 = {
            let a = f.add(&g2, &g2);
            let b = f.add(&a, &a);
            f.add(&b, &b)
        };
        let y3 = f.sub(&f.mul(&alpha, &f.sub(&beta4, &x3)), &g8);
        Pt { x: x3, y: y3, z: z3 }
    }

    fn add(&self, p: &Pt, q: &Pt) -> Pt {
        if bignum::is_zero(&p.z) {
            return q.clone();
        }
        if bignum::is_zero(&q.z) {
            return p.clone();
        }
        let f = &self.f;
        let z1z1 = f.mul(&p.z, &p.z);
        let z2z2 = f.mul(&q.z, &q.z);
        let u1 = f.mul(&p.x, &z2z2);
        let u2 = f.mul(&q.x, &z1z1);
        let s1 = f.mul(&f.mul(&p.y, &q.z), &z2z2);
        let s2 = f.mul(&f.mul(&q.y, &p.z), &z1z1);
        let h = f.sub(&u2, &u1);
        let r = f.sub(&s2, &s1);
        if bignum::is_zero(&h) {
            return if bignum::is_zero(&r) { self.double(p) } else { self.inf() };
        }
        let hh = f.mul(&h, &h);
        let hhh = f.mul(&h, &hh);
        let v = f.mul(&u1, &hh);
        let x3 = f.sub(&f.sub(&f.mul(&r, &r), &hhh), &f.add(&v, &v));
        let y3 = f.sub(&f.mul(&r, &f.sub(&v, &x3)), &f.mul(&s1, &hhh));
        let z3 = f.mul(&f.mul(&p.z, &q.z), &h);
        Pt { x: x3, y: y3, z: z3 }
    }

    /// u1*G + u2*Q (Shamir's trick).
    fn mul2(&self, u1: &[u32], g: &Pt, u2: &[u32], q: &Pt) -> Pt {
        let gq = self.add(g, q);
        let mut acc = self.inf();
        for i in (0..self.k * 32).rev() {
            acc = self.double(&acc);
            let a = (u1[i / 32] >> (i % 32)) & 1;
            let b = (u2[i / 32] >> (i % 32)) & 1;
            match (a, b) {
                (1, 1) => acc = self.add(&acc, &gq),
                (1, 0) => acc = self.add(&acc, g),
                (0, 1) => acc = self.add(&acc, q),
                _ => {}
            }
        }
        acc
    }

    fn on_curve(&self, x: &Limbs, y: &Limbs) -> bool {
        // y^2 = x^3 - 3x + b
        let f = &self.f;
        let y2 = f.mul(y, y);
        let x3 = f.mul(&f.mul(x, x), x);
        let three_x = f.add(&f.add(x, x), x);
        let rhs = f.add(&f.sub(&x3, &three_x), &self.b);
        y2 == rhs
    }
}

/// Verify an ECDSA signature: `public` is the uncompressed point
/// (0x04 || x || y), `hash` the message digest, (r, s) big-endian.
pub fn verify(curve: Curve, public: &[u8], hash: &[u8], r: &[u8], s: &[u8]) -> bool {
    let pr = curve.params();
    let len = pr.bytes;
    let k = len / 4;
    if public.len() != 1 + 2 * len || public[0] != 4 {
        return false;
    }
    let p = bignum::from_be(&hex(pr.p), k);
    let n = bignum::from_be(&hex(pr.n), k);
    let strip = |v: &[u8]| -> Option<Limbs> {
        let v: &[u8] = {
            let mut v = v;
            while v.len() > 1 && v[0] == 0 {
                v = &v[1..];
            }
            v
        };
        if v.len() > len {
            return None;
        }
        Some(bignum::from_be(v, k))
    };
    let (Some(r), Some(s)) = (strip(r), strip(s)) else { return false };
    let lt = |a: &Limbs, b: &Limbs| bignum::cmp(a, b) == core::cmp::Ordering::Less;
    if bignum::is_zero(&r) || bignum::is_zero(&s) || !lt(&r, &n) || !lt(&s, &n) {
        return false;
    }
    let f = Mont::new(p.clone());
    let fo = Mont::new(n.clone());
    let ctx = Ctx { b: f.to_mont(&bignum::from_be(&hex(pr.b), k)), f, k };
    let qx = bignum::from_be(&public[1..1 + len], k);
    let qy = bignum::from_be(&public[1 + len..], k);
    if !lt(&qx, &p) || !lt(&qy, &p) {
        return false;
    }
    let q = Pt { x: ctx.f.to_mont(&qx), y: ctx.f.to_mont(&qy), z: ctx.f.one.clone() };
    if !ctx.on_curve(&q.x, &q.y) {
        return false;
    }
    let g = Pt {
        x: ctx.f.to_mont(&bignum::from_be(&hex(pr.gx), k)),
        y: ctx.f.to_mont(&bignum::from_be(&hex(pr.gy), k)),
        z: ctx.f.one.clone(),
    };
    // z = leftmost bits of the hash, reduced mod n
    let h = if hash.len() > len { &hash[..len] } else { hash };
    let z = fo.reduce_once(&bignum::from_be(h, k));
    let w = fo.inv(&fo.to_mont(&s));
    let u1 = fo.from_mont(&fo.mul(&fo.to_mont(&z), &w));
    let u2 = fo.from_mont(&fo.mul(&fo.to_mont(&r), &w));
    let pt = ctx.mul2(&u1, &g, &u2, &q);
    if bignum::is_zero(&pt.z) {
        return false;
    }
    // affine x = X / Z^2
    let zi = ctx.f.inv(&pt.z);
    let x = ctx.f.from_mont(&ctx.f.mul(&pt.x, &ctx.f.mul(&zi, &zi)));
    let v = fo.reduce_once(&x);
    v == r
}

impl Ctx {
    fn new(curve: Curve) -> (Ctx, Mont, Pt) {
        let pr = curve.params();
        let k = pr.bytes / 4;
        let f = Mont::new(bignum::from_be(&hex(pr.p), k));
        let fo = Mont::new(bignum::from_be(&hex(pr.n), k));
        let ctx = Ctx { b: f.to_mont(&bignum::from_be(&hex(pr.b), k)), f, k };
        let g = Pt {
            x: ctx.f.to_mont(&bignum::from_be(&hex(pr.gx), k)),
            y: ctx.f.to_mont(&bignum::from_be(&hex(pr.gy), k)),
            z: ctx.f.one.clone(),
        };
        (ctx, fo, g)
    }

    fn mul1(&self, u: &[u32], p: &Pt) -> Pt {
        let mut acc = self.inf();
        for i in (0..self.k * 32).rev() {
            acc = self.double(&acc);
            if (u[i / 32] >> (i % 32)) & 1 == 1 {
                acc = self.add(&acc, p);
            }
        }
        acc
    }

    fn affine(&self, p: &Pt) -> (Limbs, Limbs) {
        let zi = self.f.inv(&p.z);
        let zi2 = self.f.mul(&zi, &zi);
        let x = self.f.from_mont(&self.f.mul(&p.x, &zi2));
        let y = self.f.from_mont(&self.f.mul(&p.y, &self.f.mul(&zi2, &zi)));
        (x, y)
    }
}

/// ECDH on P-256: a private scalar from 32 random bytes and its public point
/// (0x04 || x || y).
pub fn p256_keypair(random: &[u8; 32]) -> (Limbs, Vec<u8>) {
    let (ctx, fo, g) = Ctx::new(Curve::P256);
    let mut d = fo.reduce_once(&bignum::from_be(random, 8));
    if bignum::is_zero(&d) {
        d[0] = 1;
    }
    let (x, y) = ctx.affine(&ctx.mul1(&d, &g));
    let mut out = alloc::vec![4u8];
    out.extend(bignum::to_be(&x, 32));
    out.extend(bignum::to_be(&y, 32));
    (d, out)
}

/// The shared secret (x coordinate) with a peer's P-256 point.
pub fn p256_shared(d: &[u32], peer: &[u8]) -> Option<Vec<u8>> {
    if peer.len() != 65 || peer[0] != 4 {
        return None;
    }
    let (ctx, _, _) = Ctx::new(Curve::P256);
    let px = bignum::from_be(&peer[1..33], 8);
    let py = bignum::from_be(&peer[33..], 8);
    let lt = |a: &Limbs| bignum::cmp(a, &ctx.f.n) == core::cmp::Ordering::Less;
    if !lt(&px) || !lt(&py) {
        return None;
    }
    let q = Pt { x: ctx.f.to_mont(&px), y: ctx.f.to_mont(&py), z: ctx.f.one.clone() };
    if !ctx.on_curve(&q.x, &q.y) {
        return None;
    }
    let r = ctx.mul1(d, &q);
    if bignum::is_zero(&r.z) {
        return None;
    }
    Some(bignum::to_be(&ctx.affine(&r).0, 32))
}
