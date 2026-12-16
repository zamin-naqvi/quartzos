//! Read-only access to the boot image (the only filesystem until Phase 9).

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::sys::{self, nr, Result};

/// All paths in the boot image, e.g. `bin/shell`, `readme.txt`.
pub fn list() -> Vec<String> {
    let total = unsafe { sys::syscall2(nr::BOOTFS_LIST, 0, 0) };
    let total = sys::check(total).unwrap_or(0) as usize;
    let mut buf = vec![0u8; total];
    let n = unsafe { sys::syscall2(nr::BOOTFS_LIST, buf.as_mut_ptr() as u64, buf.len() as u64) };
    let n = sys::check(n).unwrap_or(0) as usize;
    buf.truncate(n.min(total));
    String::from_utf8_lossy(&buf).lines().map(String::from).collect()
}

pub fn size(path: &str) -> Result<usize> {
    sys::check(unsafe { sys::syscall5(nr::BOOTFS_READ, path.as_ptr() as u64, path.len() as u64, 0, 0, 0) })
        .map(|n| n as usize)
}

/// Read a whole file.
pub fn read(path: &str) -> Result<Vec<u8>> {
    let size = size(path)?;
    let mut buf = vec![0u8; size];
    let mut off = 0;
    while off < size {
        let n = sys::check(unsafe {
            sys::syscall5(
                nr::BOOTFS_READ,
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
