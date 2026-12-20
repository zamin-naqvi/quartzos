//! libquartz: the QuartzOS Rust SDK.
//!
//! Provides the process entry point, a thread-safe heap (`alloc` works),
//! typed wrappers for the system calls, IPC types, console I/O, files,
//! threads and futex-based locks, and a GUI toolkit.
//!
//! ```ignore
//! #![no_std]
//! #![no_main]
//! use libquartz::prelude::*;
//!
//! libquartz::entry!(main);
//! fn main(args: Args) -> i32 {
//!     println!("hello from pid {}", process::getpid());
//!     0
//! }
//! ```

#![no_std]

extern crate alloc;

pub mod audio;
pub mod camera;
pub mod fs;
pub mod net;
pub mod tls;
pub mod gui;
pub mod io;
pub mod ipc;
pub mod mem;
pub mod process;
pub mod sync;
pub mod sys;
pub mod thread;

pub use quartz_abi as abi;

pub mod prelude {
    pub use crate::ipc::{Channel, Handle, Port, Shm};
    pub use crate::sync::{Condvar, Mutex};
    pub use crate::{print, println, process, thread, Args};
    pub use alloc::boxed::Box;
    pub use alloc::format;
    pub use alloc::string::{String, ToString};
    pub use alloc::vec;
    pub use alloc::vec::Vec;
}

/// Command-line arguments; `get(0)` is the program path.
#[derive(Clone, Copy)]
pub struct Args {
    argc: usize,
    argv: *const *const u8,
}

impl Args {
    pub fn len(&self) -> usize {
        self.argc
    }
    pub fn is_empty(&self) -> bool {
        self.argc == 0
    }
    pub fn get(&self, i: usize) -> Option<&'static str> {
        if i >= self.argc {
            return None;
        }
        unsafe {
            let p = *self.argv.add(i);
            if p.is_null() {
                return None;
            }
            let mut n = 0;
            while *p.add(n) != 0 {
                n += 1;
            }
            core::str::from_utf8(core::slice::from_raw_parts(p, n)).ok()
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = &'static str> + '_ {
        (0..self.argc).filter_map(move |i| self.get(i))
    }
}

/// Bootstrap handle received at start (taken by the first caller).
static BOOTSTRAP: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The bootstrap handle the parent passed, if any. Programs started from a
/// terminal or the shell get their console here; `io` uses it automatically.
pub fn bootstrap_raw() -> u64 {
    BOOTSTRAP.load(core::sync::atomic::Ordering::Relaxed)
}

#[doc(hidden)]
/// Tells the kernel this is a native QuartzOS program (an executable in
/// `home/` without it is started as a Linux program).
#[used]
pub static NATIVE_MARK: [u8; 19] = *b"QuartzOS-native-ABI";

pub fn _init(argc: u64, argv: u64, boot: u64) -> Args {
    core::hint::black_box(&NATIVE_MARK);
    mem::init_heap();
    BOOTSTRAP.store(boot, core::sync::atomic::Ordering::Relaxed);
    io::set_console(boot);
    Args { argc: argc as usize, argv: argv as *const *const u8 }
}

/// Define the program entry point. `main` takes [`Args`] and returns the exit
/// code.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(naked)]
        #[no_mangle]
        #[link_section = ".text._start"]
        pub unsafe extern "C" fn _start() -> ! {
            // The kernel enters with rsp 16-byte aligned and no return
            // address. Calling realigns to the SysV convention (rsp % 16 == 8
            // at function entry). rdi/rsi/rdx pass through untouched.
            core::arch::naked_asm!("and rsp, -16", "call {}", "ud2", sym __quartz_start);
        }

        #[doc(hidden)]
        extern "C" fn __quartz_start(argc: u64, argv: u64, boot: u64) -> ! {
            let args = $crate::_init(argc, argv, boot);
            let f: fn($crate::Args) -> i32 = $main;
            $crate::process::exit(f(args))
        }
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let msg = alloc::format!("\x1b[31mpanic in pid {}: {}\x1b[0m\n", process::getpid(), info);
    io::write_bytes(msg.as_bytes());
    process::debug_log(&msg);
    process::exit(101)
}
