//! Read-only boot filesystem.
//!
//! QuartzOS has no disk driver or VFS yet (Phase 9), so programs and a few
//! text files ship inside the kernel image as a standard POSIX ustar archive
//! (`build/initrd.tar`, created by `scripts/build.sh` and embedded by
//! `kernel/build.rs`). This module indexes it once at boot and serves reads.
//! Paths are archive paths without a leading `./` or `/`, e.g. `bin/shell`.

use alloc::string::String;
use alloc::vec::Vec;

use spin::Once;

static ARCHIVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/initrd.tar"));

pub struct Entry {
    pub path: String,
    pub data: &'static [u8],
}

static INDEX: Once<Vec<Entry>> = Once::new();
/// The bootloader's apps archive (HHDM address, length), set before `init`.
static EXTRA: spin::Mutex<(u64, usize)> = spin::Mutex::new((0, 0));

/// The apps archive (empty if the boot drive had none).
pub fn extra() -> &'static [u8] {
    let (v, n) = *EXTRA.lock();
    if v == 0 {
        return &[];
    }
    unsafe { core::slice::from_raw_parts(v as *const u8, n) }
}

pub fn set_extra(virt: u64, len: usize) {
    *EXTRA.lock() = (virt, len);
}

fn octal(field: &[u8]) -> Option<usize> {
    let mut v = 0usize;
    let mut seen = false;
    for &c in field {
        match c {
            b'0'..=b'7' => {
                v = v.checked_mul(8)?.checked_add((c - b'0') as usize)?;
                seen = true;
            }
            b' ' | 0 if seen => break,
            b' ' | 0 => continue,
            _ => return None,
        }
    }
    Some(v)
}

fn cstr(field: &[u8]) -> &[u8] {
    let n = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    &field[..n]
}

fn parse() -> Vec<Entry> {
    let mut out = parse_tar(ARCHIVE);
    let (v, n) = *EXTRA.lock();
    if v != 0 && n > 0 {
        let extra: &'static [u8] = unsafe { core::slice::from_raw_parts(v as *const u8, n) };
        out.extend(parse_tar(extra));
    }
    out
}

fn parse_tar(archive: &'static [u8]) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 512 <= archive.len() {
        let h = &archive[off..off + 512];
        if h.iter().all(|&b| b == 0) {
            break; // end-of-archive marker
        }
        let Some(size) = octal(&h[124..136]) else { break };
        let typeflag = h[156];
        let mut name = Vec::new();
        if &h[257..262] == b"ustar" {
            let prefix = cstr(&h[345..500]);
            if !prefix.is_empty() {
                name.extend_from_slice(prefix);
                name.push(b'/');
            }
        }
        name.extend_from_slice(cstr(&h[0..100]));
        let data_start = off + 512;
        let data_end = data_start + size;
        if data_end > archive.len() {
            break;
        }
        if typeflag == b'0' || typeflag == 0 {
            let mut path = String::from_utf8_lossy(&name).into_owned();
            while let Some(p) = path.strip_prefix("./").or_else(|| path.strip_prefix('/')) {
                path = String::from(p);
            }
            if !path.is_empty() {
                out.push(Entry { path, data: &archive[data_start..data_end] });
            }
        }
        off = data_start + size.div_ceil(512) * 512;
    }
    out
}

pub fn init() -> usize {
    INDEX.call_once(parse).len()
}

pub fn entries() -> &'static [Entry] {
    INDEX.call_once(parse)
}

fn normalize(path: &str) -> &str {
    path.trim_start_matches("./").trim_start_matches('/')
}

pub fn get(path: &str) -> Option<&'static [u8]> {
    let p = normalize(path);
    entries().iter().find(|e| e.path == p).map(|e| e.data)
}

/// Resolve a program name: an exact path, else `bin/<name>`.
pub fn find_program(name: &str) -> Option<(&'static str, &'static [u8])> {
    let p = normalize(name);
    entries()
        .iter()
        .find(|e| e.path == p)
        .or_else(|| {
            entries()
                .iter()
                .find(|e| e.path.strip_prefix("bin/") == Some(p))
        })
        .map(|e| (e.path.as_str(), e.data))
}
