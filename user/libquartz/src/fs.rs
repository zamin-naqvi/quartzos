//! Files: the read-only boot image plus the writable in-memory `home/`.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::sys::{self, nr, Result};

/// Every path: boot-image files (`bin/shell`, `readme.txt`, ...) and the
/// entries under `home/` (directories end with `/`).
pub fn list() -> Vec<String> {
    let total = unsafe { sys::syscall2(nr::FS_LIST, 0, 0) };
    let total = sys::check(total).unwrap_or(0) as usize;
    let mut buf = vec![0u8; total];
    let n = unsafe { sys::syscall2(nr::FS_LIST, buf.as_mut_ptr() as u64, buf.len() as u64) };
    let n = sys::check(n).unwrap_or(0) as usize;
    buf.truncate(n.min(total));
    String::from_utf8_lossy(&buf).lines().map(String::from).collect()
}

/// One directory entry for [`read_dir`].
#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: usize,
}

/// Entries directly inside `dir` (e.g. `home/Documents`, `bin`, or "" for
/// the root, which shows the boot image's top level plus `home`).
pub fn read_dir(dir: &str) -> Vec<DirEntry> {
    let d = dir.trim_matches('/');
    let prefix = if d.is_empty() { String::new() } else { alloc::format!("{d}/") };
    let mut out: Vec<DirEntry> = Vec::new();
    for p in list() {
        let Some(rest) = p.strip_prefix(prefix.as_str()) else { continue };
        if rest.is_empty() {
            continue;
        }
        let (name, is_dir) = match rest.split_once('/') {
            Some((first, _)) => (first, true),
            None => (rest, false),
        };
        if out.iter().any(|e| e.name == name) {
            continue;
        }
        let path = alloc::format!("{prefix}{name}");
        let size = if is_dir { 0 } else { self::size(&path).unwrap_or(0) };
        out.push(DirEntry { name: String::from(name), path, is_dir, size });
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

pub fn size(path: &str) -> Result<usize> {
    sys::check(unsafe { sys::syscall5(nr::FS_READ, path.as_ptr() as u64, path.len() as u64, 0, 0, 0) }).map(|n| n as usize)
}

/// Read a whole file.
pub fn read(path: &str) -> Result<Vec<u8>> {
    let size = size(path)?;
    let mut buf = vec![0u8; size];
    let mut off = 0;
    while off < size {
        let n = sys::check(unsafe {
            sys::syscall5(
                nr::FS_READ,
                path.as_ptr() as u64,
                path.len() as u64,
                buf[off..].as_mut_ptr() as u64,
                (size - off) as u64,
                off as u64,
            )
        })? as usize;
        if n == 0 {
            break;
        }
        off += n;
    }
    buf.truncate(off);
    Ok(buf)
}

/// Create or replace a file under `home/`.
pub fn write(path: &str, data: &[u8]) -> Result<()> {
    sys::check(unsafe { sys::syscall5(nr::FS_WRITE, path.as_ptr() as u64, path.len() as u64, data.as_ptr() as u64, data.len() as u64, 0) })
        .map(|_| ())
}

pub fn append(path: &str, data: &[u8]) -> Result<()> {
    sys::check(unsafe {
        sys::syscall5(nr::FS_WRITE, path.as_ptr() as u64, path.len() as u64, data.as_ptr() as u64, data.len() as u64, quartz_abi::FS_APPEND)
    })
    .map(|_| ())
}

/// Delete a file, or a directory and everything in it, under `home/`.
pub fn delete(path: &str) -> Result<()> {
    sys::check(unsafe { sys::syscall2(nr::FS_DELETE, path.as_ptr() as u64, path.len() as u64) }).map(|_| ())
}

pub fn mkdir(path: &str) -> Result<()> {
    sys::check(unsafe { sys::syscall2(nr::FS_MKDIR, path.as_ptr() as u64, path.len() as u64) }).map(|_| ())
}

/// Is `path` writable (inside `home/`)?
pub fn writable(path: &str) -> bool {
    let p = path.trim_start_matches('/');
    p.starts_with(quartz_abi::HOME) && p.len() > quartz_abi::HOME.len()
}
