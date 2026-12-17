//! Minimal 16550 UART driver for COM1, used as the kernel's primary log output.
//!
//! Under QEMU, COM1 (I/O port 0x3F8) is wired to `-serial stdio`, so anything we
//! print here shows up on the host terminal. This is our lifeline before any
//! display or interrupt handling exists.

use core::fmt::{self, Write};

use x86_64::instructions::port::Port;

use crate::sync::IrqMutex;

const COM1: u16 = 0x3F8;

/// A single 16550-compatible serial port addressed by its base I/O port.
pub struct SerialPort {
    base: u16,
}

impl SerialPort {
    /// Create a handle for the port at `base`. Does not touch hardware.
    pub const fn new(base: u16) -> Self {
        Self { base }
    }

    /// Program the UART: 115200 baud, 8 data bits, no parity, 1 stop bit, FIFO on.
    pub fn init(&mut self) {
        unsafe {
            Port::<u8>::new(self.base + 1).write(0x00); // disable interrupts
            Port::<u8>::new(self.base + 3).write(0x80); // enable DLAB (set baud divisor)
            Port::<u8>::new(self.base + 0).write(0x01); // divisor low  = 1  -> 115200 baud
            Port::<u8>::new(self.base + 1).write(0x00); // divisor high = 0
            Port::<u8>::new(self.base + 3).write(0x03); // 8 bits, no parity, 1 stop; DLAB off
            Port::<u8>::new(self.base + 2).write(0xC7); // enable+clear FIFO, 14-byte threshold
            Port::<u8>::new(self.base + 4).write(0x0B); // RTS/DSR set, OUT2 (IRQ gate) on
        }
    }

    fn transmit_empty(&self) -> bool {
        unsafe { Port::<u8>::new(self.base + 5).read() & 0x20 != 0 }
    }

    /// Send one byte, translating `\n` into `\r\n` for terminal friendliness.
    pub fn send(&mut self, byte: u8) {
        if byte == b'\n' {
            self.raw_send(b'\r');
        }
        self.raw_send(byte);
    }

    fn raw_send(&mut self, byte: u8) {
        while !self.transmit_empty() {
            core::hint::spin_loop();
        }
        unsafe { Port::<u8>::new(self.base).write(byte) };
    }
}

impl Write for SerialPort {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            self.send(byte);
        }
        Ok(())
    }
}

/// The global COM1 instance. Interrupt-safe: fault handlers and syscalls log
/// through it too.
pub static COM1_PORT: IrqMutex<SerialPort> = IrqMutex::new(SerialPort::new(COM1));

/// Initialize COM1. Call once early in `_start`.
pub fn init() {
    COM1_PORT.lock().init();
}

/// Writes to COM1, the kernel log buffer and, during boot, the screen.
struct Tee<'a>(&'a mut SerialPort);

impl Write for Tee<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let _ = self.0.write_str(s);
        crate::earlycon::write(s);
        klog_push(s);
        Ok(())
    }
}

/// The kernel log (everything printed with `serial_println!`), kept so it
/// can be read on machines without a serial port: the desktop saves it as
/// `home/system.log`. Holds the first 192 KiB (boot and driver messages).
static KLOG: IrqMutex<alloc::string::String> = IrqMutex::new(alloc::string::String::new());
static KLOG_VER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
const KLOG_MAX: usize = 192 * 1024;

fn klog_push(s: &str) {
    // the heap may not exist yet early in boot
    if !crate::heap::ready() {
        return;
    }
    if let Some(mut l) = KLOG.try_lock() {
        if l.len() + s.len() <= KLOG_MAX {
            l.push_str(s);
            KLOG_VER.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

pub fn klog_version() -> u64 {
    KLOG_VER.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn klog_text() -> alloc::string::String {
    KLOG.lock().clone()
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    let mut port = COM1_PORT.lock();
    Tee(&mut port).write_fmt(args).ok();
}

/// Print to COM1 without a trailing newline.
#[macro_export]
macro_rules! serial_print {
    ($($arg:tt)*) => { $crate::serial::_print(format_args!($($arg)*)) };
}

/// Print to COM1 with a trailing newline.
#[macro_export]
macro_rules! serial_println {
    () => { $crate::serial_print!("\n") };
    ($($arg:tt)*) => { $crate::serial::_print(format_args!("{}\n", format_args!($($arg)*))) };
}
