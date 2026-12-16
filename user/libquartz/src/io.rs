//! Console I/O over the bootstrap channel (console protocol v1).
//!
//! A program started by a terminal (or by the shell on the terminal's behalf)
//! receives a channel as its bootstrap handle: it reads keystrokes from it and
//! writes UTF-8 output to it. Without a console, output goes to the kernel log.

use alloc::vec::Vec;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU64, Ordering};

use quartz_abi::MAX_MESSAGE;

use crate::ipc::{Channel, Handle};
use crate::sys::{Error, Result};

static CONSOLE: AtomicU64 = AtomicU64::new(0);

/// Unconsumed input for [`read_line`]. Processes are single-threaded (ABI v1).
struct Pending(core::cell::UnsafeCell<Vec<u8>>);
unsafe impl Sync for Pending {}
impl Pending {
    fn take(&self) -> Vec<u8> {
        core::mem::take(unsafe { &mut *self.0.get() })
    }
    fn set(&self, v: Vec<u8>) {
        unsafe { *self.0.get() = v };
    }
}
static PENDING: Pending = Pending(core::cell::UnsafeCell::new(Vec::new()));

pub(crate) fn set_console(raw: u64) {
    CONSOLE.store(raw, Ordering::Relaxed);
}

/// The console channel, if this process has one. Borrowed: not closed on drop.
pub fn console() -> Option<ConsoleRef> {
    match CONSOLE.load(Ordering::Relaxed) {
        0 => None,
        h => Some(ConsoleRef(h)),
    }
}

/// Take ownership of the console handle (e.g. to pass a duplicate to a child).
pub fn console_handle() -> Option<u64> {
    match CONSOLE.load(Ordering::Relaxed) {
        0 => None,
        h => Some(h),
    }
}

pub struct ConsoleRef(u64);

impl ConsoleRef {
    fn with<R>(&self, f: impl FnOnce(&Channel) -> R) -> R {
        let ch = Channel(unsafe { Handle::from_raw(self.0) });
        let r = f(&ch);
        core::mem::forget(ch);
        r
    }

    pub fn write(&self, data: &[u8]) -> Result<()> {
        self.with(|c| {
            for chunk in data.chunks(MAX_MESSAGE) {
                c.send_all(chunk)?;
            }
            Ok(())
        })
    }

    /// Block for the next chunk of input.
    pub fn read(&self, buf: &mut [u8]) -> Result<usize> {
        self.with(|c| c.recv(buf).map(|r| r.len))
    }

    pub fn try_read(&self, buf: &mut [u8]) -> Result<usize> {
        self.with(|c| c.try_recv(buf).map(|r| r.len))
    }

    /// A second handle to the console, to give to a child process.
    pub fn dup(&self) -> Result<Handle> {
        self.with(|c| c.0.dup())
    }
}

/// Write bytes to the console (or the kernel log if there is none).
pub fn write_bytes(data: &[u8]) {
    match console() {
        Some(c) => {
            if c.write(data).is_err() {
                // Terminal gone: fall back to the log so nothing is silently lost.
                crate::process::debug_log(&alloc::string::String::from_utf8_lossy(data));
            }
        }
        None => crate::process::debug_log(&alloc::string::String::from_utf8_lossy(data)),
    }
}

/// Buffers formatted output and sends it in as few messages as possible.
struct Writer {
    buf: Vec<u8>,
}

impl Write for Writer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.buf.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    let mut w = Writer { buf: Vec::new() };
    let _ = w.write_fmt(args);
    write_bytes(&w.buf);
}

/// Read one line with echo and backspace editing. Returns `None` if the
/// console closed. Ctrl-C clears the line and returns `Some("")`.
pub fn read_line() -> Option<alloc::string::String> {
    let c = console()?;
    let mut line = alloc::string::String::new();
    let mut buf = [0u8; 256];
    loop {
        // Serve type-ahead left over from the previous call first: a single
        // console message may contain the end of one line and the next.
        let chunk: Vec<u8> = {
            let mut p = PENDING.take();
            if p.is_empty() {
                let n = match c.read(&mut buf) {
                    Ok(n) => n,
                    Err(Error::PeerClosed) | Err(_) => return None,
                };
                p.extend_from_slice(&buf[..n]);
            }
            p
        };
        for (i, &b) in chunk.iter().enumerate() {
            match b {
                b'\n' => {
                    let _ = c.write(b"\n");
                    PENDING.set(chunk[i + 1..].to_vec());
                    return Some(line);
                }
                0x08 => {
                    if line.pop().is_some() {
                        let _ = c.write(b"\x08 \x08");
                    }
                }
                0x03 => {
                    let _ = c.write(b"^C\n");
                    PENDING.set(chunk[i + 1..].to_vec());
                    return Some(alloc::string::String::new());
                }
                0x20..=0x7e => {
                    line.push(b as char);
                    let _ = c.write(&[b]);
                }
                _ => {}
            }
        }
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => { $crate::io::_print(format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! println {
    () => { $crate::io::_print(format_args!("\n")) };
    ($($arg:tt)*) => { $crate::io::_print(format_args!("{}\n", format_args!($($arg)*))) };
}
