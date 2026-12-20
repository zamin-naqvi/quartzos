//! Writable filesystem mounted at `home/`, held in memory.
//!
//! Every change bumps a counter; when the machine has a data disk,
//! `homestore` writes a snapshot of the whole tree to it shortly after
//! changes stop and loads it back at boot, so files survive reboots. Without
//! a data disk they last until the machine reboots. Paths are plain strings
//! like `home/Documents/notes.txt`; directories are explicit entries. The
//! boot image (`bootfs`) stays read-only alongside it.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use quartz_abi::{Error, HOME, MAX_FILE};

use crate::sync::IrqMutex;

struct Fs {
    files: BTreeMap<String, Vec<u8>>,
    dirs: BTreeSet<String>, // without trailing slash, e.g. "home/Documents"
    bytes: usize,
}

static FS: IrqMutex<Fs> = IrqMutex::new(Fs { files: BTreeMap::new(), dirs: BTreeSet::new(), bytes: 0 });

/// Total bytes all files may occupy (keeps a runaway app from eating RAM).
pub const MAX_TOTAL: usize = quartz_abi::HOME_CAPACITY;

/// Bumped on every successful change; `homestore` compares it with what it
/// last saved.
static CHANGES: AtomicU64 = AtomicU64::new(0);
/// Uptime (ms) of the last change.
static LAST_CHANGE_MS: AtomicU64 = AtomicU64::new(0);

fn changed() {
    CHANGES.fetch_add(1, Ordering::AcqRel);
    LAST_CHANGE_MS.store(crate::apic::now_ms(), Ordering::Release);
}

/// Bumped when home/ was replaced by a snapshot from a disk found late (a
/// USB stick): the desktop reloads its preferences then.
static RESTORES: AtomicU64 = AtomicU64::new(0);

pub fn note_restored() {
    RESTORES.fetch_add(1, Ordering::AcqRel);
}

pub fn restores() -> u64 {
    RESTORES.load(Ordering::Acquire)
}

/// Log files the system rewrites every few seconds: kept in memory only,
/// so they don't make the disk rewrite home/ again and again.
/// The custom wallpaper's pixels (wallpaper.qwp, ~7 MB) are rebuilt from
/// the chosen photo at boot, so they stay out of the saved snapshot too.
fn volatile(p: &str) -> bool {
    p.ends_with(".log") || p.ends_with(".qwp") || p.trim_start_matches('/').starts_with("home/.tmp/")
}

/// (change counter, uptime ms of the last change)
pub fn changes() -> (u64, u64) {
    (CHANGES.load(Ordering::Acquire), LAST_CHANGE_MS.load(Ordering::Acquire))
}

fn norm(path: &str) -> Result<String, Error> {
    let p = path.trim_start_matches("./").trim_start_matches('/').trim_end_matches('/');
    if p != HOME.trim_end_matches('/') && !p.starts_with(HOME) {
        return Err(Error::PermissionDenied); // only home/ is writable
    }
    if p.len() > 255 || p.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
        return Err(Error::InvalidArgument);
    }
    if p.chars().any(|c| c.is_control()) {
        return Err(Error::InvalidArgument);
    }
    Ok(p.to_string())
}

fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(a, _)| a)
}

impl Fs {
    fn is_dir(&self, p: &str) -> bool {
        p == "home" || self.dirs.contains(p)
    }
}

pub fn init() {
    let mut fs = FS.lock();
    for d in ["home/Documents", "home/Pictures", "home/Downloads", "home/Desktop"] {
        fs.dirs.insert(d.to_string());
    }
    let welcome = WELCOME_RAM.to_vec();
    fs.bytes += welcome.len();
    fs.files.insert("home/Documents/Welcome.txt".to_string(), welcome);
}

const WELCOME_RAM: &[u8] = b"Welcome to QuartzOS.\n\nThis folder is your home. This machine has no data disk, so files you\ncreate here are kept in memory until it reboots.\n\nTry the Files app to browse, and Notes to edit text.\n";
pub const WELCOME_DISK: &[u8] = b"Welcome to QuartzOS.\n\nThis folder is your home. Files you create here are saved to the data\ndisk a moment after you change them, and are still here after a reboot.\n\nTry the Files app to browse, and Notes to edit text.\n";

/// Replace the welcome note (only if the user hasn't changed it).
pub fn set_welcome(text: &[u8]) {
    let mut fs = FS.lock();
    let p = "home/Documents/Welcome.txt";
    if fs.files.get(p).is_some_and(|f| f.as_slice() == WELCOME_RAM) {
        fs.bytes = fs.bytes - WELCOME_RAM.len() + text.len();
        fs.files.insert(p.to_string(), text.to_vec());
    }
}

const SNAP_MAGIC: &[u8; 4] = b"QHF1";

/// Serialize the whole tree: "QHF1", dirs (u32 count, u16 len + path), files
/// (u32 count, u16 len + path, u32 len + data); little-endian. Returns the
/// bytes and the change counter they correspond to.
pub fn snapshot() -> (Vec<u8>, u64) {
    let fs = FS.lock();
    let gen = CHANGES.load(Ordering::Acquire);
    let mut out = Vec::with_capacity(fs.bytes + 64 * (fs.files.len() + fs.dirs.len()) + 16);
    out.extend_from_slice(SNAP_MAGIC);
    out.extend_from_slice(&(fs.dirs.len() as u32).to_le_bytes());
    for d in &fs.dirs {
        out.extend_from_slice(&(d.len() as u16).to_le_bytes());
        out.extend_from_slice(d.as_bytes());
    }
    let kept: Vec<(&String, &Vec<u8>)> = fs.files.iter().filter(|(p, _)| !volatile(p)).collect();
    out.extend_from_slice(&(kept.len() as u32).to_le_bytes());
    for (p, data) in kept {
        out.extend_from_slice(&(p.len() as u16).to_le_bytes());
        out.extend_from_slice(p.as_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
    (out, gen)
}

/// Replace the tree with a snapshot. Entries with invalid paths, files whose
/// folder is missing, and anything over the size limits are dropped.
pub fn restore(b: &[u8]) -> Result<(usize, usize), &'static str> {
    struct R<'a>(&'a [u8], usize);
    impl R<'_> {
        fn take(&mut self, n: usize) -> Result<&[u8], &'static str> {
            let s = self.0.get(self.1..self.1 + n).ok_or("snapshot truncated")?;
            self.1 += n;
            Ok(s)
        }
        fn u16(&mut self) -> Result<usize, &'static str> {
            Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as usize)
        }
        fn u32(&mut self) -> Result<usize, &'static str> {
            Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()) as usize)
        }
        fn path(&mut self) -> Result<Option<String>, &'static str> {
            let n = self.u16()?;
            let raw = self.take(n)?;
            Ok(core::str::from_utf8(raw).ok().and_then(|s| norm(s).ok()))
        }
    }
    let mut r = R(b, 0);
    if r.take(4)? != SNAP_MAGIC {
        return Err("not a home snapshot");
    }
    let mut dirs = BTreeSet::new();
    let nd = r.u32()?;
    for _ in 0..nd {
        if let Some(p) = r.path()? {
            if p != "home" {
                dirs.insert(p);
            }
        }
    }
    // a folder whose parent is missing would be unreachable: drop it
    let all = dirs.clone();
    dirs.retain(|d: &String| {
        let mut cur = parent(d);
        while cur != "home" {
            if !all.contains(cur) {
                return false;
            }
            cur = parent(cur);
        }
        true
    });
    let mut files = BTreeMap::new();
    let mut bytes = 0usize;
    let nf = r.u32()?;
    for _ in 0..nf {
        let p = r.path()?;
        let n = r.u32()?;
        let data = r.take(n)?;
        if let Some(p) = p {
            let pp = parent(&p);
            let dir_ok = pp == "home" || dirs.contains(pp);
            if dir_ok && !dirs.contains(&p) && n <= MAX_FILE && bytes + n <= MAX_TOTAL {
                bytes += n;
                files.insert(p, data.to_vec());
            }
        }
    }
    let counts = (dirs.len(), files.len());
    let mut fs = FS.lock();
    fs.dirs = dirs;
    fs.files = files;
    fs.bytes = bytes;
    Ok(counts)
}

pub fn read(path: &str) -> Option<Vec<u8>> {
    let p = path.trim_start_matches("./").trim_start_matches('/');
    FS.lock().files.get(p).cloned()
}

pub fn write(path: &str, data: &[u8], append: bool) -> Result<(), Error> {
    let p = norm(path)?;
    let mut fs = FS.lock();
    if fs.is_dir(&p) {
        return Err(Error::AlreadyExists);
    }
    if !fs.is_dir(parent(&p)) {
        return Err(Error::NotFound);
    }
    let old = fs.files.get(&p).map_or(0, Vec::len);
    let new_len = if append { old + data.len() } else { data.len() };
    if new_len > MAX_FILE {
        return Err(Error::TooLarge);
    }
    if fs.bytes - old + new_len > MAX_TOTAL {
        return Err(Error::NoMemory);
    }
    fs.bytes = fs.bytes - old + new_len;
    let f = fs.files.entry(p).or_default();
    if !append {
        f.clear();
    }
    f.extend_from_slice(data);
    drop(fs);
    if !volatile(path) {
        changed();
    }
    Ok(())
}

pub fn mkdir(path: &str) -> Result<(), Error> {
    let p = norm(path)?;
    let mut fs = FS.lock();
    if fs.is_dir(&p) || fs.files.contains_key(&p) {
        return Err(Error::AlreadyExists);
    }
    if !fs.is_dir(parent(&p)) {
        return Err(Error::NotFound);
    }
    fs.dirs.insert(p);
    drop(fs);
    changed();
    Ok(())
}

pub fn delete(path: &str) -> Result<(), Error> {
    let p = norm(path)?;
    if p == "home" {
        return Err(Error::PermissionDenied);
    }
    let mut fs = FS.lock();
    if let Some(f) = fs.files.remove(&p) {
        fs.bytes -= f.len();
        drop(fs);
        changed();
        return Ok(());
    }
    if !fs.dirs.remove(&p) {
        return Err(Error::NotFound);
    }
    let prefix = alloc::format!("{p}/");
    let files: Vec<String> = fs.files.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
    for k in files {
        if let Some(f) = fs.files.remove(&k) {
            fs.bytes -= f.len();
        }
    }
    fs.dirs.retain(|d| !d.starts_with(&prefix));
    drop(fs);
    changed();
    Ok(())
}

/// Every entry: directories with a trailing `/`, files without.
pub fn list() -> Vec<String> {
    let fs = FS.lock();
    let mut out: Vec<String> = Vec::new();
    out.push("home/".to_string());
    for d in &fs.dirs {
        out.push(alloc::format!("{d}/"));
    }
    for f in fs.files.keys() {
        out.push(f.clone());
    }
    out
}

/// (bytes in all files, number of files)
pub fn usage() -> (usize, usize) {
    let fs = FS.lock();
    (fs.bytes, fs.files.len())
}

pub fn size(path: &str) -> Option<usize> {
    let p = path.trim_start_matches("./").trim_start_matches('/');
    FS.lock().files.get(p).map(Vec::len)
}
