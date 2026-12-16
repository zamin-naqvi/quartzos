//! Writable in-memory filesystem mounted at `home/`.
//!
//! Until there is a disk driver and VFS (Phases 8–9), user files live in RAM:
//! they survive for the whole session but are lost at reboot. Paths are plain
//! strings like `home/Documents/notes.txt`; directories are explicit entries.
//! The boot image (`bootfs`) stays read-only alongside it.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use quartz_abi::{Error, HOME, MAX_FILE};

use crate::sync::IrqMutex;

struct Fs {
    files: BTreeMap<String, Vec<u8>>,
    dirs: BTreeSet<String>, // without trailing slash, e.g. "home/Documents"
    bytes: usize,
}

static FS: IrqMutex<Fs> = IrqMutex::new(Fs { files: BTreeMap::new(), dirs: BTreeSet::new(), bytes: 0 });

/// Total bytes all files may occupy (keeps a runaway app from eating RAM).
const MAX_TOTAL: usize = 64 * 1024 * 1024;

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
    let welcome = b"Welcome to QuartzOS.\n\nThis folder is your home. Files you create here are kept in memory\nuntil the machine reboots (there is no disk driver yet).\n\nTry the Files app to browse, and Notes to edit text.\n".to_vec();
    fs.bytes += welcome.len();
    fs.files.insert("home/Documents/Welcome.txt".to_string(), welcome);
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

pub fn size(path: &str) -> Option<usize> {
    let p = path.trim_start_matches("./").trim_start_matches('/');
    FS.lock().files.get(p).map(Vec::len)
}
