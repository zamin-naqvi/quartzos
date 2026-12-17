//! Input-device diagnostics: a small log (also on serial) that the desktop
//! saves as `home/input.log`, and notices it shows as notifications. On a
//! real PC there is no serial port, so this is how a driver problem gets
//! seen: `cat home/input.log` in the Terminal.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::sync::IrqMutex;

static LOG: IrqMutex<String> = IrqMutex::new(String::new());
static VERSION: AtomicU64 = AtomicU64::new(0);
static NOTICES: IrqMutex<Vec<(String, String)>> = IrqMutex::new(Vec::new());
/// One-line touchpad status for the boot summary.
static TOUCHPAD: IrqMutex<String> = IrqMutex::new(String::new());

pub fn log(s: &str) {
    crate::serial_println!("{}", s);
    let now = crate::apic::now_ms();
    let mut l = LOG.lock();
    if l.len() < 48 * 1024 {
        l.push_str(&alloc::format!("[{:>5}.{:03}] {}\n", now / 1000, now % 1000, s));
    }
    VERSION.fetch_add(1, Ordering::Relaxed);
}

#[macro_export]
macro_rules! ilog {
    ($($arg:tt)*) => { $crate::inputlog::log(&alloc::format!($($arg)*)) };
}

pub fn version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

pub fn text() -> String {
    LOG.lock().clone()
}

/// Show a notification (the desktop picks it up).
pub fn notice(title: &str, body: &str) {
    NOTICES.lock().push((String::from(title), String::from(body)));
}

pub fn take_notices() -> Vec<(String, String)> {
    core::mem::take(&mut *NOTICES.lock())
}

pub fn set_touchpad(s: &str) {
    *TOUCHPAD.lock() = String::from(s);
}

pub fn touchpad() -> String {
    TOUCHPAD.lock().clone()
}
