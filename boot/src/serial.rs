//! Direct COM1 output for the bootloader.
//!
//! The UEFI logger writes to the firmware console, which is invisible when we
//! run QEMU headless. This writes straight to the 16550 UART at 0x3F8 (wired to
//! `-serial stdio`) so we can trace boot progress and, crucially, see how far we
//! got if the handoff goes wrong. It uses only port I/O, so it is valid both
//! before and after `exit_boot_services`.

use core::fmt::{self, Write};

const COM1: u16 = 0x3F8;

struct Com1;

impl Com1 {
    #[inline]
    unsafe fn outb(port: u16, val: u8) {
        core::arch::asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
    }

    #[inline]
    unsafe fn inb(port: u16) -> u8 {
        let val: u8;
        core::arch::asm!("in al, dx", out("al") val, in("dx") port, options(nomem, nostack, preserves_flags));
        val
    }

    fn init(&self) {
        unsafe {
            Self::outb(COM1 + 1, 0x00);
            Self::outb(COM1 + 3, 0x80);
            Self::outb(COM1 + 0, 0x01);
            Self::outb(COM1 + 1, 0x00);
            Self::outb(COM1 + 3, 0x03);
            Self::outb(COM1 + 2, 0xC7);
            Self::outb(COM1 + 4, 0x0B);
        }
    }

    fn send(&self, byte: u8) {
        unsafe {
            if byte == b'\n' {
                while Self::inb(COM1 + 5) & 0x20 == 0 {}
                Self::outb(COM1, b'\r');
            }
            while Self::inb(COM1 + 5) & 0x20 == 0 {}
            Self::outb(COM1, byte);
        }
    }
}

impl Write for Com1 {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            self.send(b);
        }
        Ok(())
    }
}

/// Initialize COM1 for bootloader tracing.
pub fn init() {
    Com1.init();
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    let _ = Com1.write_fmt(args);
}

/// Trace line to COM1 with a `boot:` prefix and trailing newline.
#[macro_export]
macro_rules! bprintln {
    () => { $crate::serial::_print(format_args!("\n")) };
    ($($arg:tt)*) => {
        $crate::serial::_print(format_args!("boot: {}\n", format_args!($($arg)*)))
    };
}
