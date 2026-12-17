//! HID report descriptor parser: every data field of every report, with
//! its usage, position, range and the collections it sits in. Used for
//! touchpads (multi-touch digitizer reports), touch screens and pens.

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug)]
pub struct Field {
    pub id: u8,
    /// 0 input, 1 output, 2 feature
    pub kind: u8,
    pub bit: u32,
    pub size: u32,
    /// (usage page << 16) | usage
    pub usage: u32,
    pub lmin: i32,
    pub lmax: i32,
    /// Input/feature item flags (bit 2 = relative).
    pub flags: u32,
    /// Usage of the enclosing application collection.
    pub app: u32,
    /// Index of the innermost collection (unique per collection).
    pub coll: u16,
    pub coll_usage: u32,
}

impl Field {
    pub fn relative(&self) -> bool {
        self.flags & 4 != 0
    }
}

pub struct Desc {
    pub fields: Vec<Field>,
    /// Size in bits of each (report id, kind), without the id byte.
    pub sizes: Vec<((u8, u8), u32)>,
    pub has_ids: bool,
}

impl Desc {
    pub fn report_bytes(&self, id: u8, kind: u8) -> usize {
        self.sizes.iter().find(|(k, _)| *k == (id, kind)).map_or(0, |(_, b)| b.div_ceil(8) as usize)
    }
}

/// Value of field `f` in `data` (the report without its id byte).
pub fn get(data: &[u8], f: &Field) -> i32 {
    let mut v: u32 = 0;
    for i in 0..f.size.min(32) {
        let b = f.bit + i;
        let byte = data.get((b / 8) as usize).copied().unwrap_or(0);
        v |= (((byte >> (b % 8)) & 1) as u32) << i;
    }
    if f.lmin < 0 && f.size < 32 && v & (1 << (f.size - 1)) != 0 {
        v |= !0u32 << f.size;
    }
    v as i32
}

/// Store `v` in field `f` of `data`.
pub fn set(data: &mut [u8], f: &Field, v: u32) {
    for i in 0..f.size.min(32) {
        let b = f.bit + i;
        if let Some(byte) = data.get_mut((b / 8) as usize) {
            let m = 1u8 << (b % 8);
            if v >> i & 1 != 0 {
                *byte |= m;
            } else {
                *byte &= !m;
            }
        }
    }
}

pub fn parse(desc: &[u8]) -> Desc {
    #[derive(Clone, Copy, Default)]
    struct G {
        page: u32,
        lmin: i32,
        lmax: i32,
        size: u32,
        count: u32,
        id: u8,
    }
    let mut g = G::default();
    let mut gstack: Vec<G> = Vec::new();
    let mut usages: Vec<u32> = Vec::new();
    let (mut umin, mut umax) = (None::<u32>, None::<u32>);
    // (index, usage, type)
    let mut colls: Vec<(u16, u32, u8)> = Vec::new();
    let mut next_coll: u16 = 1;
    let mut sizes: Vec<((u8, u8), u32)> = Vec::new();
    let mut fields: Vec<Field> = Vec::new();
    let mut has_ids = false;
    let mut i = 0;
    while i < desc.len() {
        let b = desc[i];
        if b == 0xfe {
            let n = desc.get(i + 1).copied().unwrap_or(0) as usize;
            i += 3 + n;
            continue;
        }
        let n = [0, 1, 2, 4][(b & 3) as usize];
        let Some(data) = desc.get(i + 1..i + 1 + n) else { break };
        let mut u: u32 = 0;
        for (k, &d) in data.iter().enumerate() {
            u |= (d as u32) << (8 * k);
        }
        let s: i32 = match n {
            1 => data[0] as i8 as i32,
            2 => u as u16 as i16 as i32,
            4 => u as i32,
            _ => 0,
        };
        let (ty, tag) = ((b >> 2) & 3, b >> 4);
        let full = |u: u32, page: u32| if n == 4 { u } else { page << 16 | u };
        match ty {
            1 => match tag {
                0 => g.page = u,
                1 => g.lmin = s,
                2 => g.lmax = if g.lmin >= 0 && n < 4 { u as i32 } else { s },
                7 => g.size = u,
                8 => {
                    g.id = u as u8;
                    has_ids = true;
                }
                9 => g.count = u,
                10 => gstack.push(g),
                11 => g = gstack.pop().unwrap_or(g),
                _ => {}
            },
            2 => match tag {
                0 => usages.push(full(u, g.page)),
                1 => umin = Some(full(u, g.page)),
                2 => umax = Some(full(u, g.page)),
                _ => {}
            },
            0 => {
                match tag {
                    0xa => {
                        let usage = usages.first().copied().or(umin).unwrap_or(0);
                        colls.push((next_coll, usage, u as u8));
                        next_coll = next_coll.wrapping_add(1);
                    }
                    0xc => {
                        colls.pop();
                    }
                    0x8 | 0x9 | 0xb => {
                        let kind = match tag {
                            0x8 => 0,
                            0x9 => 1,
                            _ => 2,
                        };
                        let key = (g.id, kind);
                        let pos = match sizes.iter().position(|o| o.0 == key) {
                            Some(p) => p,
                            None => {
                                sizes.push((key, 0));
                                sizes.len() - 1
                            }
                        };
                        let start = sizes[pos].1;
                        let app = colls.iter().rev().find(|c| c.2 == 1).map_or(0, |c| c.1);
                        let (coll, coll_usage) = colls.last().map_or((0, 0), |c| (c.0, c.1));
                        if u & 1 == 0 {
                            for k in 0..g.count {
                                let usage = if !usages.is_empty() {
                                    usages[(k as usize).min(usages.len() - 1)]
                                } else if let (Some(a), Some(z)) = (umin, umax) {
                                    (a + k).min(z)
                                } else {
                                    0
                                };
                                fields.push(Field {
                                    id: g.id,
                                    kind,
                                    bit: start + k * g.size,
                                    size: g.size,
                                    usage,
                                    lmin: g.lmin,
                                    lmax: g.lmax,
                                    flags: u,
                                    app,
                                    coll,
                                    coll_usage,
                                });
                            }
                        }
                        sizes[pos].1 = start + g.size * g.count;
                    }
                    _ => {}
                }
                usages.clear();
                umin = None;
                umax = None;
            }
            _ => {}
        }
        i += 1 + n;
    }
    Desc { fields, sizes, has_ids }
}
