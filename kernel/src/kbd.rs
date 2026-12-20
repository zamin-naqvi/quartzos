//! Minimal i8042 PS/2 controller setup so the keyboard raises IRQ 1.
//!
//! The firmware typically leaves the controller with interrupts disabled. We
//! enable the first PS/2 port, set the controller config byte to raise IRQ 1,
//! and tell the keyboard to start scanning. All polling loops are bounded so a
//! misbehaving controller can never hang the boot.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::sync::IrqMutex;
use x86_64::instructions::port::Port;

const DATA: u16 = 0x60;
const STATUS_CMD: u16 = 0x64;
const SPIN_LIMIT: u32 = 100_000;

fn status() -> u8 {
    unsafe { Port::<u8>::new(STATUS_CMD).read() }
}

fn wait_input_clear() {
    // Input buffer (bit 1) must be empty before we write.
    for _ in 0..SPIN_LIMIT {
        if status() & 0b10 == 0 {
            return;
        }
    }
}

fn wait_output_full() -> bool {
    // Output buffer (bit 0) must be full before we read.
    for _ in 0..SPIN_LIMIT {
        if status() & 0b01 != 0 {
            return true;
        }
    }
    false
}

fn write_cmd(byte: u8) {
    wait_input_clear();
    crate::hwguard::out8(STATUS_CMD, byte);
}

fn write_data(byte: u8) {
    wait_input_clear();
    crate::hwguard::out8(DATA, byte);
}

fn read_data() -> u8 {
    unsafe { Port::<u8>::new(DATA).read() }
}

/// Read every byte the i8042 holds and hand each to the keyboard or the
/// pointer, by the status register's AUX bit (not by which IRQ fired: on
/// real controllers the two can arrive out of step). Called from both IRQ
/// handlers and, as a fallback for a lost interrupt, from the desktop loop.
/// Key repeat speed for a PS/2 keyboard (0 slow, 1 normal, 2 fast): the
/// keyboard repeats keys itself, at the rate set with command 0xF3.
pub fn set_repeat(speed: u32) {
    if !present() {
        return;
    }
    // bits 5-6 delay (0 = 250 ms .. 3 = 1 s), bits 0-4 rate (0 = 30/s .. 0x1F = 2/s)
    let byte = match speed {
        0 => 2 << 5 | 0x14,
        2 => 0x02,
        _ => 1 << 5 | 0x0B,
    };
    let f = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();
    write_data(0xF3);
    for _ in 0..20000 {
        if status() & 1 != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    let _ = read_data();
    write_data(byte);
    for _ in 0..20000 {
        if status() & 1 != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    let _ = read_data();
    if f {
        x86_64::instructions::interrupts::enable();
    }
}

pub fn drain_i8042() {
    drain(false);
}

/// From the IRQ12 handler: the first byte is pointer data even if this
/// controller doesn't set the status AUX bit (some embedded controllers).
pub fn drain_i8042_aux_first() {
    drain(true);
}

fn drain(aux_first: bool) {
    if !PRESENT.load(Ordering::Relaxed) {
        return;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        for i in 0..32 {
            let st = status();
            if st & 0x01 == 0 {
                break;
            }
            let b = read_data();
            if st & 0x20 != 0 || (aux_first && i == 0) {
                crate::mouse::on_byte(b);
            } else {
                on_scancode(b);
            }
        }
    });
}

static PRESENT: AtomicBool = AtomicBool::new(false);

/// Is there an i8042 PS/2 controller? A missing one floats the status port
/// to 0xFF (many newer PCs have none; input then comes over USB).
pub fn present() -> bool {
    (0..4).any(|_| status() != 0xFF)
}

/// Start delivering bytes (after keyboard and mouse setup).
pub fn set_running() {
    PRESENT.store(true, Ordering::Relaxed);
}

/// Initialize the controller and keyboard so key presses generate IRQ 1.
pub fn init() {
    // Drain any stale bytes.
    for _ in 0..16 {
        if status() & 0b01 == 0 {
            break;
        }
        let _ = read_data();
    }

    // Enable the first PS/2 port.
    write_cmd(0xAE);

    // Read the controller config byte, enable IRQ 1 (bit 0), enable the
    // keyboard clock (clear bit 4), then write it back.
    write_cmd(0x20);
    let cfg = if wait_output_full() { read_data() } else { 0 };
    let cfg = (cfg | 0x01) & !0x10;
    write_cmd(0x60);
    write_data(cfg);

    // Tell the keyboard to enable scanning (0xF4); read its ACK.
    write_data(0xF4);
    if wait_output_full() {
        let _ = read_data();
    }
}

// --- Scancode (set 1) decoding + a small input ring buffer ---

static SHIFT: AtomicBool = AtomicBool::new(false);

struct Ring {
    buf: [u8; 256],
    head: usize,
    tail: usize,
}

impl Ring {
    fn push(&mut self, c: u8) {
        let n = (self.tail + 1) % 256;
        if n != self.head {
            self.buf[self.tail] = c;
            self.tail = n;
        }
    }
    fn pop(&mut self) -> Option<u8> {
        if self.head == self.tail {
            None
        } else {
            let c = self.buf[self.head];
            self.head = (self.head + 1) % 256;
            Some(c)
        }
    }
}

static INPUT: IrqMutex<Ring> = IrqMutex::new(Ring { buf: [0; 256], head: 0, tail: 0 });

/// Translate a set-1 make code to an ASCII byte (0 = none). Enter -> '\n',
/// Backspace -> 0x08, Tab -> '\t'.
fn translate(code: u8, shift: bool) -> u8 {
    let c = match code {
        0x02..=0x0B => {
            let base = b"1234567890";
            let sh = b"!@#$%^&*()";
            return if shift { sh[(code - 0x02) as usize] } else { base[(code - 0x02) as usize] };
        }
        0x0C => return if shift { b'_' } else { b'-' },
        0x0D => return if shift { b'+' } else { b'=' },
        0x01 => return 0x1B, // escape
        0x0E => return 0x08, // backspace
        0x0F => return b'\t',
        0x1C => return b'\n',
        0x39 => return b' ',
        0x1A => return if shift { b'{' } else { b'[' },
        0x1B => return if shift { b'}' } else { b']' },
        0x27 => return if shift { b':' } else { b';' },
        0x28 => return if shift { b'"' } else { b'\'' },
        0x29 => return if shift { b'~' } else { b'`' },
        0x2B => return if shift { b'|' } else { b'\\' },
        0x33 => return if shift { b'<' } else { b',' },
        0x34 => return if shift { b'>' } else { b'.' },
        0x35 => return if shift { b'?' } else { b'/' },
        // Letter rows, mapped to their characters.
        0x10 => b'q', 0x11 => b'w', 0x12 => b'e', 0x13 => b'r', 0x14 => b't',
        0x15 => b'y', 0x16 => b'u', 0x17 => b'i', 0x18 => b'o', 0x19 => b'p',
        0x1E => b'a', 0x1F => b's', 0x20 => b'd', 0x21 => b'f', 0x22 => b'g',
        0x23 => b'h', 0x24 => b'j', 0x25 => b'k', 0x26 => b'l',
        0x2C => b'z', 0x2D => b'x', 0x2E => b'c', 0x2F => b'v', 0x30 => b'b',
        0x31 => b'n', 0x32 => b'm',
        _ => return 0,
    };
    if shift {
        c.to_ascii_uppercase()
    } else {
        c
    }
}

static CTRL: AtomicBool = AtomicBool::new(false);
/// The Windows (Super) key is held; it was combined with another key; it
/// was tapped alone (consumed by [`take_super_tap`]).
static SUPER: AtomicBool = AtomicBool::new(false);
static SUPER_USED: AtomicBool = AtomicBool::new(false);
static SUPER_TAP: AtomicBool = AtomicBool::new(false);
/// A Super+letter shortcut waiting for the desktop (0 = none).
static SUPER_KEY: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// The Windows key was pressed and released on its own.
pub fn take_super_tap() -> bool {
    SUPER_TAP.swap(false, Ordering::Relaxed)
}

/// A Windows-key shortcut (lowercase letter), e.g. b'l' for Win+L.
pub fn take_super_key() -> Option<u8> {
    match SUPER_KEY.swap(0, Ordering::Relaxed) {
        0 => None,
        k => Some(k),
    }
}

/// Note a shortcut from another keyboard (USB HID).
pub fn super_shortcut(c: u8) {
    SUPER_KEY.store(c, Ordering::Relaxed);
}

/// A Windows-key tap from another keyboard (USB HID).
pub fn super_tap() {
    SUPER_TAP.store(true, Ordering::Relaxed);
}

/// The previous byte was the 0xE0 extended-key prefix.
static EXTENDED: AtomicBool = AtomicBool::new(false);

/// Feed a raw scancode (called from the IRQ 1 handler).
///
/// Produces the byte stream of console protocol v1 (see `quartz_abi::console`):
/// ASCII, Ctrl+letter as control codes (Ctrl-C = 0x03), and `ESC [ A..D` for
/// the arrow keys.
/// Volume key presses not yet handled: up, down, mute (also held repeats).
static VOL_UP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static VOL_DOWN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static MUTE_KEY: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// (up presses, down presses, mute presses) since the last call.
pub fn take_media() -> (u32, u32, u32) {
    (VOL_UP.swap(0, Ordering::Relaxed), VOL_DOWN.swap(0, Ordering::Relaxed), MUTE_KEY.swap(0, Ordering::Relaxed))
}

/// A volume key from a USB keyboard (consumer page): 0 up, 1 down, 2 mute.
pub fn media_key(k: u8) {
    match k {
        0 => VOL_UP.fetch_add(1, Ordering::Relaxed),
        1 => VOL_DOWN.fetch_add(1, Ordering::Relaxed),
        _ => MUTE_KEY.fetch_add(1, Ordering::Relaxed),
    };
}

pub fn on_scancode(code: u8) {
    if code == 0xFA {
        return; // ACK of a command we sent (typematic rate)
    }
    if code == 0xE0 {
        EXTENDED.store(true, Ordering::Relaxed);
        return;
    }
    if EXTENDED.swap(false, Ordering::Relaxed) {
        match code {
            0x1D => CTRL.store(true, Ordering::Relaxed),  // right Ctrl down
            0x9D => CTRL.store(false, Ordering::Relaxed), // right Ctrl up
            // Windows / Super key: down, and up (a tap opens the launcher)
            0x5B | 0x5C => {
                if !SUPER.swap(true, Ordering::Relaxed) {
                    SUPER_USED.store(false, Ordering::Relaxed);
                }
            }
            0xDB | 0xDC => {
                SUPER.store(false, Ordering::Relaxed);
                if !SUPER_USED.load(Ordering::Relaxed) {
                    SUPER_TAP.store(true, Ordering::Relaxed);
                }
            }
            0x30 => {
                VOL_UP.fetch_add(1, Ordering::Relaxed);
            }
            0x2E => {
                VOL_DOWN.fetch_add(1, Ordering::Relaxed);
            }
            0x20 => {
                MUTE_KEY.fetch_add(1, Ordering::Relaxed);
            }
            0x48 | 0x50 | 0x4D | 0x4B => {
                let dir = match code {
                    0x48 => b'A',
                    0x50 => b'B',
                    0x4D => b'C',
                    _ => b'D',
                };
                let mut q = INPUT.lock();
                q.push(0x1B);
                q.push(b'[');
                q.push(dir);
            }
            _ => {}
        }
        return;
    }
    match code {
        0x2A | 0x36 => SHIFT.store(true, Ordering::Relaxed),
        0xAA | 0xB6 => SHIFT.store(false, Ordering::Relaxed),
        0x1D => CTRL.store(true, Ordering::Relaxed),
        0x9D => CTRL.store(false, Ordering::Relaxed),
        _ if code & 0x80 == 0 => {
            let ch = translate(code, SHIFT.load(Ordering::Relaxed));
            if ch == 0 {
                return;
            }
            if SUPER.load(Ordering::Relaxed) {
                // Win+key: a desktop shortcut, not typing
                SUPER_USED.store(true, Ordering::Relaxed);
                SUPER_KEY.store(ch.to_ascii_lowercase(), Ordering::Relaxed);
                return;
            }
            let ch = if CTRL.load(Ordering::Relaxed) && ch.is_ascii_alphabetic() {
                ch.to_ascii_lowercase() - b'a' + 1 // Ctrl-A = 0x01 ... Ctrl-Z = 0x1A
            } else {
                ch
            };
            INPUT.lock().push(ch);
        }
        _ => {}
    }
}

/// Queue already-decoded console-protocol bytes (USB keyboards).
pub fn push_bytes(bytes: &[u8]) {
    let mut q = INPUT.lock();
    for &b in bytes {
        q.push(b);
    }
}

/// Pop the next decoded key, if any.
pub fn pop_char() -> Option<u8> {
    INPUT.lock().pop()
}
