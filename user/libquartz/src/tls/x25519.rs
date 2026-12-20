//! X25519 key agreement (RFC 7748), field elements as 5 x 51-bit limbs.

type Fe = [u64; 5];

const MASK: u64 = (1 << 51) - 1;

fn load(b: &[u8; 32]) -> Fe {
    let r = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    [r(0) & MASK, (r(6) >> 3) & MASK, (r(12) >> 6) & MASK, (r(19) >> 1) & MASK, (r(24) >> 12) & MASK]
}

fn reduce(mut a: Fe) -> Fe {
    let mut c;
    for _ in 0..2 {
        c = a[0] >> 51;
        a[0] &= MASK;
        a[1] += c;
        c = a[1] >> 51;
        a[1] &= MASK;
        a[2] += c;
        c = a[2] >> 51;
        a[2] &= MASK;
        a[3] += c;
        c = a[3] >> 51;
        a[3] &= MASK;
        a[4] += c;
        c = a[4] >> 51;
        a[4] &= MASK;
        a[0] += c * 19;
    }
    a
}

fn store(a: Fe) -> [u8; 32] {
    let mut a = reduce(a);
    // fully reduce: subtract p if a >= p
    let mut q = (a[0] + 19) >> 51;
    q = (a[1] + q) >> 51;
    q = (a[2] + q) >> 51;
    q = (a[3] + q) >> 51;
    q = (a[4] + q) >> 51;
    a[0] += 19 * q;
    let mut c = a[0] >> 51;
    a[0] &= MASK;
    a[1] += c;
    c = a[1] >> 51;
    a[1] &= MASK;
    a[2] += c;
    c = a[2] >> 51;
    a[2] &= MASK;
    a[3] += c;
    c = a[3] >> 51;
    a[3] &= MASK;
    a[4] += c;
    a[4] &= MASK;
    let mut out = [0u8; 32];
    let v0 = a[0] | a[1] << 51;
    let v1 = a[1] >> 13 | a[2] << 38;
    let v2 = a[2] >> 26 | a[3] << 25;
    let v3 = a[3] >> 39 | a[4] << 12;
    out[0..8].copy_from_slice(&v0.to_le_bytes());
    out[8..16].copy_from_slice(&v1.to_le_bytes());
    out[16..24].copy_from_slice(&v2.to_le_bytes());
    out[24..32].copy_from_slice(&v3.to_le_bytes());
    out
}

fn add(a: Fe, b: Fe) -> Fe {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3], a[4] + b[4]]
}

fn sub(a: Fe, b: Fe) -> Fe {
    // add 2p before subtracting so limbs stay positive
    let r = [
        a[0] + 0xfffffffffffda - b[0],
        a[1] + 0xffffffffffffe - b[1],
        a[2] + 0xffffffffffffe - b[2],
        a[3] + 0xffffffffffffe - b[3],
        a[4] + 0xffffffffffffe - b[4],
    ];
    reduce(r)
}

fn mul(a: Fe, b: Fe) -> Fe {
    let m = |x: u64, y: u64| x as u128 * y as u128;
    let (b1, b2, b3, b4) = (b[1] * 19, b[2] * 19, b[3] * 19, b[4] * 19);
    let t0 = m(a[0], b[0]) + m(a[1], b4) + m(a[2], b3) + m(a[3], b2) + m(a[4], b1);
    let mut t1 = m(a[0], b[1]) + m(a[1], b[0]) + m(a[2], b4) + m(a[3], b3) + m(a[4], b2);
    let mut t2 = m(a[0], b[2]) + m(a[1], b[1]) + m(a[2], b[0]) + m(a[3], b4) + m(a[4], b3);
    let mut t3 = m(a[0], b[3]) + m(a[1], b[2]) + m(a[2], b[1]) + m(a[3], b[0]) + m(a[4], b4);
    let mut t4 = m(a[0], b[4]) + m(a[1], b[3]) + m(a[2], b[2]) + m(a[3], b[1]) + m(a[4], b[0]);
    let m51 = MASK as u128;
    let mut r = [0u64; 5];
    t1 += t0 >> 51;
    r[0] = (t0 & m51) as u64;
    t2 += t1 >> 51;
    r[1] = (t1 & m51) as u64;
    t3 += t2 >> 51;
    r[2] = (t2 & m51) as u64;
    t4 += t3 >> 51;
    r[3] = (t3 & m51) as u64;
    let c = (t4 >> 51) as u64;
    r[4] = (t4 & m51) as u64;
    r[0] += c * 19;
    let c = r[0] >> 51;
    r[0] &= MASK;
    r[1] += c;
    r
}

fn sqr(a: Fe) -> Fe {
    mul(a, a)
}

fn mul_small(a: Fe, k: u64) -> Fe {
    let mut r = [0u64; 5];
    let mut c: u128 = 0;
    for i in 0..5 {
        let t = a[i] as u128 * k as u128 + c;
        r[i] = (t as u64) & MASK;
        c = t >> 51;
    }
    r[0] += (c as u64) * 19;
    reduce(r)
}

fn invert(z: Fe) -> Fe {
    // z^(p-2), p - 2 = 2^255 - 21
    let z2 = sqr(z);
    let z9 = mul(sqr(sqr(z2)), z);
    let z11 = mul(z9, z2);
    let z2_5_0 = mul(sqr(z11), z9);
    let mut t = z2_5_0;
    for _ in 0..5 {
        t = sqr(t);
    }
    let z2_10_0 = mul(t, z2_5_0);
    t = z2_10_0;
    for _ in 0..10 {
        t = sqr(t);
    }
    let z2_20_0 = mul(t, z2_10_0);
    t = z2_20_0;
    for _ in 0..20 {
        t = sqr(t);
    }
    t = mul(t, z2_20_0);
    for _ in 0..10 {
        t = sqr(t);
    }
    let z2_50_0 = mul(t, z2_10_0);
    t = z2_50_0;
    for _ in 0..50 {
        t = sqr(t);
    }
    let z2_100_0 = mul(t, z2_50_0);
    t = z2_100_0;
    for _ in 0..100 {
        t = sqr(t);
    }
    t = mul(t, z2_100_0);
    for _ in 0..50 {
        t = sqr(t);
    }
    t = mul(t, z2_50_0);
    for _ in 0..5 {
        t = sqr(t);
    }
    mul(t, z11)
}

fn cswap(a: &mut Fe, b: &mut Fe, swap: u64) {
    let m = 0u64.wrapping_sub(swap);
    for i in 0..5 {
        let x = m & (a[i] ^ b[i]);
        a[i] ^= x;
        b[i] ^= x;
    }
}

/// X25519(scalar, u-coordinate).
pub fn x25519(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    let mut u = *point;
    u[31] &= 127;
    let x1 = load(&u);
    let (mut x2, mut z2, mut x3, mut z3) = ([1, 0, 0, 0, 0], [0u64; 5], x1, [1, 0, 0, 0, 0]);
    let mut swap = 0u64;
    for t in (0..255).rev() {
        let bit = ((k[t / 8] >> (t % 8)) & 1) as u64;
        swap ^= bit;
        cswap(&mut x2, &mut x3, swap);
        cswap(&mut z2, &mut z3, swap);
        swap = bit;
        let a = reduce(add(x2, z2));
        let aa = sqr(a);
        let b = sub(x2, z2);
        let bb = sqr(b);
        let e = sub(aa, bb);
        let c = reduce(add(x3, z3));
        let d = sub(x3, z3);
        let da = mul(d, a);
        let cb = mul(c, b);
        x3 = sqr(reduce(add(da, cb)));
        z3 = mul(x1, sqr(sub(da, cb)));
        x2 = mul(aa, bb);
        z2 = mul(e, reduce(add(aa, mul_small(e, 121665))));
    }
    cswap(&mut x2, &mut x3, swap);
    cswap(&mut z2, &mut z3, swap);
    store(mul(x2, invert(z2)))
}

/// Public key for a private scalar.
pub fn public(scalar: &[u8; 32]) -> [u8; 32] {
    let mut base = [0u8; 32];
    base[0] = 9;
    x25519(scalar, &base)
}
