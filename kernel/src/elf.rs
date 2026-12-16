//! ELF64 executable loader.
//!
//! Accepts statically linked x86-64 `ET_EXEC` programs (the SDK links them at
//! `layout::IMAGE_BASE`). Every header field is bounds-checked against the file
//! and every segment against the user part of the address space *before*
//! anything is mapped, so a malformed or hostile binary yields
//! `Error::NotExecutable` instead of corrupting the kernel.
//!
//! Segments are mapped page by page into fresh zeroed frames with their own
//! permissions: R, RW or RX. A segment that asks for W+X is rejected (W^X). The
//! `.bss` tail (memsz > filesz) stays zero.

use alloc::vec::Vec;

use quartz_abi::{layout, Error};

use crate::aspace::AddressSpace;

const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_W: u32 = 2;

pub struct Segment {
    pub vaddr: u64,
    pub memsz: u64,
    pub offset: u64,
    pub filesz: u64,
    pub write: bool,
    pub exec: bool,
}

pub struct Image {
    pub entry: u64,
    pub segments: Vec<Segment>,
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// Parse and validate an executable. Does not touch any address space.
pub fn parse(file: &[u8]) -> Result<Image, Error> {
    parse_inner(file).ok_or(Error::NotExecutable)
}

fn parse_inner(f: &[u8]) -> Option<Image> {
    // e_ident: magic, ELFCLASS64, little-endian, version 1
    if f.len() < 64 || &f[0..4] != b"\x7fELF" || f[4] != 2 || f[5] != 1 || f[6] != 1 {
        return None;
    }
    let e_type = u16_at(f, 16)?;
    let e_machine = u16_at(f, 18)?;
    if e_type != 2 || e_machine != 0x3E {
        return None; // ET_EXEC, EM_X86_64
    }
    let entry = u64_at(f, 24)?;
    let phoff = u64_at(f, 32)? as usize;
    let phentsize = u16_at(f, 54)? as usize;
    let phnum = u16_at(f, 56)? as usize;
    if phentsize < 56 || phnum == 0 || phnum > 64 {
        return None;
    }
    let ph_end = phoff.checked_add(phentsize.checked_mul(phnum)?)?;
    if ph_end > f.len() {
        return None;
    }

    let mut segments = Vec::new();
    for i in 0..phnum {
        let p = phoff + i * phentsize;
        if u32_at(f, p)? != PT_LOAD {
            continue;
        }
        let flags = u32_at(f, p + 4)?;
        let offset = u64_at(f, p + 8)?;
        let vaddr = u64_at(f, p + 16)?;
        let filesz = u64_at(f, p + 32)?;
        let memsz = u64_at(f, p + 40)?;
        let align = u64_at(f, p + 48)?;
        if memsz == 0 {
            continue;
        }
        let end = vaddr.checked_add(memsz)?;
        let fend = offset.checked_add(filesz)?;
        let ok = filesz <= memsz
            && fend <= f.len() as u64
            && vaddr >= layout::IMAGE_MIN
            && end <= layout::IMAGE_MAX
            && (align <= 1 || (align.is_power_of_two() && vaddr % 4096 == offset % 4096));
        let write = flags & PF_W != 0;
        let exec = flags & PF_X != 0;
        if !ok || (write && exec) {
            return None;
        }
        segments.push(Segment { vaddr, memsz, offset, filesz, write, exec });
    }
    if segments.is_empty() {
        return None;
    }
    // Segments may not overlap at page granularity (each page gets exactly
    // one set of permissions).
    let mut spans: Vec<(u64, u64)> = segments
        .iter()
        .map(|s| (s.vaddr & !0xfff, (s.vaddr + s.memsz + 0xfff) & !0xfff))
        .collect();
    spans.sort_unstable();
    if spans.windows(2).any(|w| w[0].1 > w[1].0) {
        return None;
    }
    // The entry point must lie inside an executable segment.
    if !segments.iter().any(|s| s.exec && entry >= s.vaddr && entry < s.vaddr + s.memsz) {
        return None;
    }
    Some(Image { entry, segments })
}

/// Map a validated image into `aspace`, copying file contents.
pub fn load(file: &[u8], img: &Image, aspace: &mut AddressSpace) -> Result<(), Error> {
    for s in &img.segments {
        let start = s.vaddr & !0xfff;
        let end = (s.vaddr + s.memsz + 0xfff) & !0xfff;
        let mut va = start;
        while va < end {
            aspace.map_new(va, s.write, s.exec)?;
            va += 4096;
        }
        let data = &file[s.offset as usize..(s.offset + s.filesz) as usize];
        aspace.write_bytes(s.vaddr, data)?;
    }
    Ok(())
}

/// Boot-time self-test: the parser must reject malformed images.
pub fn self_test(valid: Option<&[u8]>) -> Result<(), &'static str> {
    if parse(b"not an elf at all, just text padding to sixty-four bytes........").is_ok() {
        return Err("accepted non-ELF data");
    }
    if let Some(good) = valid {
        parse(good).map_err(|_| "rejected a valid program")?;
        // Truncated file.
        if parse(&good[..good.len().min(80)]).is_ok() {
            return Err("accepted a truncated ELF");
        }
        // 32-bit class.
        let mut bad = good.to_vec();
        bad[4] = 1;
        if parse(&bad).is_ok() {
            return Err("accepted ELFCLASS32");
        }
        // First PT_LOAD moved into kernel space.
        let mut bad = good.to_vec();
        let phoff = u64_at(&bad, 32).unwrap() as usize;
        let phentsize = u16_at(&bad, 54).unwrap() as usize;
        let phnum = u16_at(&bad, 56).unwrap() as usize;
        for i in 0..phnum {
            let p = phoff + i * phentsize;
            if u32_at(&bad, p) == Some(PT_LOAD) {
                bad[p + 16..p + 24].copy_from_slice(&0xffff_ffff_8000_0000u64.to_le_bytes());
                break;
            }
        }
        if parse(&bad).is_ok() {
            return Err("accepted a segment in kernel space");
        }
        // W+X segment.
        let mut bad = good.to_vec();
        for i in 0..phnum {
            let p = phoff + i * phentsize;
            if u32_at(&bad, p) == Some(PT_LOAD) {
                bad[p + 4..p + 8].copy_from_slice(&(PF_W | PF_X | 4).to_le_bytes());
                break;
            }
        }
        if parse(&bad).is_ok() {
            return Err("accepted a writable+executable segment");
        }
    }
    Ok(())
}
