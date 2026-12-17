//! PS/2 mouse: enables the auxiliary device and tracks cursor position/buttons.
//!
//! IRQ 12 delivers 3-byte packets. We keep an absolute cursor position (clamped
//! to the screen) updated from the relative deltas, plus a left-button click
//! latch the desktop can consume.

use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crate::sync::IrqMutex;
use x86_64::instructions::port::Port;

const DATA: u16 = 0x60;
const STATUS_CMD: u16 = 0x64;
const SPIN_LIMIT: u32 = 100_000;

static MOUSE_X: AtomicI32 = AtomicI32::new(100);
static MOUSE_Y: AtomicI32 = AtomicI32::new(100);
static LEFT_DOWN: AtomicBool = AtomicBool::new(false);
static CLICK_LATCH: AtomicBool = AtomicBool::new(false);
static RIGHT_DOWN: AtomicBool = AtomicBool::new(false);
static RCLICK_LATCH: AtomicBool = AtomicBool::new(false);
static MAX_X: AtomicI32 = AtomicI32::new(1279);
static MAX_Y: AtomicI32 = AtomicI32::new(799);

struct PacketState {
    cycle: u8,
    bytes: [u8; 4],
}
static STATE: IrqMutex<PacketState> = IrqMutex::new(PacketState { cycle: 0, bytes: [0; 4] });
/// The mouse speaks the IntelliMouse protocol (4-byte packets with a wheel).
static WHEEL_MODE: AtomicBool = AtomicBool::new(false);
/// Wheel notches since the last 	ake_wheel (positive = towards the user).
static WHEEL: AtomicI32 = AtomicI32::new(0);
/// Pointer speed in percent, and the sub-pixel remainders it leaves.
static SPEED: AtomicI32 = AtomicI32::new(100);
static REM_X: AtomicI32 = AtomicI32::new(0);
static REM_Y: AtomicI32 = AtomicI32::new(0);

/// Set the pointer speed for relative devices (percent, 40..250).
pub fn set_speed(pct: u32) {
    SPEED.store(pct.clamp(40, 250) as i32, Ordering::Relaxed);
}

fn status() -> u8 {
    unsafe { Port::<u8>::new(STATUS_CMD).read() }
}
fn wait_input_clear() {
    for _ in 0..SPIN_LIMIT {
        if status() & 0b10 == 0 {
            return;
        }
    }
}
fn wait_output_full() -> bool {
    for _ in 0..SPIN_LIMIT {
        if status() & 0b01 != 0 {
            return true;
        }
    }
    false
}
fn write_cmd(b: u8) {
    wait_input_clear();
    unsafe { Port::<u8>::new(STATUS_CMD).write(b) };
}
fn write_data(b: u8) {
    wait_input_clear();
    unsafe { Port::<u8>::new(DATA).write(b) };
}
fn read_data() -> u8 {
    unsafe { Port::<u8>::new(DATA).read() }
}

/// Send a command byte to the mouse (via the 0xD4 prefix) and eat the ACK.
fn mouse_cmd(b: u8) {
    write_cmd(0xD4);
    write_data(b);
    if wait_output_full() {
        let _ = read_data();
    }
}

/// Set the screen bounds the cursor is clamped to, and center it.
pub fn set_bounds(w: i32, h: i32) {
    MAX_X.store(w - 1, Ordering::Relaxed);
    MAX_Y.store(h - 1, Ordering::Relaxed);
    MOUSE_X.store(w / 2, Ordering::Relaxed);
    MOUSE_Y.store(h / 2, Ordering::Relaxed);
}

/// Initialize the auxiliary (mouse) device and enable IRQ 12.
pub fn init() {
    write_cmd(0xA8); // enable aux device

    // Enable IRQ12 (bit1) in the controller config byte.
    write_cmd(0x20);
    let cfg = if wait_output_full() { read_data() } else { 0 };
    // IRQ12 on, aux clock on (bit 5 off: some firmware leaves it disabled)
    let cfg = (cfg | 0x02) & !0x20;
    write_cmd(0x60);
    write_data(cfg);

    // Reset the device (ThinkPad TrackPoints want this): ACK, then 0xAA 0x00.
    write_cmd(0xD4);
    write_data(0xFF);
    let mut reply = 0u32;
    for _ in 0..12 {
        if wait_output_full() {
            let b = read_data();
            reply = reply << 8 | b as u32;
            if b == 0x00 {
                break; // the device ID that follows a passed self-test
            }
        }
    }
    RESET_REPLY.store(reply, Ordering::Relaxed);

    mouse_cmd(0xF6); // defaults

    // IntelliMouse handshake: sample rates 200, 100, 80, then read the ID.
    // ID 3 means the mouse now sends a 4th byte with the wheel delta.
    for rate in [200u8, 100, 80] {
        mouse_cmd(0xF3);
        mouse_cmd(rate);
    }
    write_cmd(0xD4);
    write_data(0xF2);
    let mut id = 0u8;
    if wait_output_full() {
        let ack = read_data();
        if ack == 0xFA && wait_output_full() {
            id = read_data();
        }
    }
    WHEEL_MODE.store(id == 3 || id == 4, Ordering::Relaxed);
    mouse_cmd(0xF3);
    mouse_cmd(100); // normal sample rate

    // drop late replies so the enable's ACK is read correctly
    for _ in 0..16 {
        if status() & 0x01 == 0 {
            break;
        }
        let _ = read_data();
    }
    // enable data reporting; retry once if it isn't acknowledged
    let mut ack = 0u8;
    for _ in 0..2 {
        write_cmd(0xD4);
        write_data(0xF4);
        if wait_output_full() {
            ack = read_data();
        }
        if ack == 0xFA {
            break;
        }
    }
    // the aux port and IRQ12 on again (some commands above can reset them)
    write_cmd(0xA8);
    write_cmd(0x20);
    let cfg = if wait_output_full() { read_data() } else { 0 };
    write_cmd(0x60);
    write_data((cfg | 0x03) & !0x30);
    SETUP.store(id as u32 | (cfg as u32) << 8 | (ack as u32) << 16, Ordering::Relaxed);
}

/// Is wheel reporting active?
pub fn has_wheel() -> bool {
    WHEEL_MODE.load(Ordering::Relaxed)
}

/// Consume accumulated wheel notches.
pub fn take_wheel() -> i32 {
    WHEEL.swap(0, Ordering::Relaxed)
}

/// Called by the IRQ 12 handler with the byte available on port 0x60.
pub fn on_byte(byte: u8) {
    let n = AUX_BYTES.fetch_add(1, Ordering::Relaxed);
    if n < 8 {
        FIRST.fetch_or((byte as u64) << (n * 8), Ordering::Relaxed);
    }
    let mut st = STATE.lock();
    match st.cycle {
        0 => {
            // ACK (0xFA) / self-test (0xAA) replies are not packet data; they
            // also have bit3 set, so skip them to keep 3-byte framing aligned.
            if byte == 0xFA || byte == 0xAA {
                return;
            }
            // First packet byte must have bit3 set; otherwise resync.
            if byte & 0x08 == 0 {
                return;
            }
            st.bytes[0] = byte;
            st.cycle = 1;
        }
        1 => {
            st.bytes[1] = byte;
            st.cycle = 2;
        }
        2 if WHEEL_MODE.load(Ordering::Relaxed) => {
            st.bytes[2] = byte;
            st.cycle = 3;
        }
        _ => {
            if st.cycle == 3 {
                st.bytes[3] = byte;
                // low 4 bits: signed wheel delta (-8..7)
                let z = ((byte & 0x0F) as i8) << 4 >> 4;
                WHEEL.fetch_add(z as i32, Ordering::Relaxed);
            } else {
                st.bytes[2] = byte;
            }
            st.cycle = 0;
            let flags = st.bytes[0];
            let dx = st.bytes[1] as i8 as i32;
            let dy = st.bytes[2] as i8 as i32;
            // Screen Y grows downward; PS/2 mouse Y grows upward.
            PACKETS.fetch_add(1, Ordering::Relaxed);
            move_by(dx, -dy, flags & 0x03, 0);
        }
    }
}

/// Button bits: 1 left, 2 right.
fn set_buttons(b: u8) {
    let left = b & 1 != 0;
    if left && !LEFT_DOWN.load(Ordering::Relaxed) {
        CLICK_LATCH.store(true, Ordering::Relaxed); // press edge
    }
    LEFT_DOWN.store(left, Ordering::Relaxed);
    let right = b & 2 != 0;
    if right && !RIGHT_DOWN.load(Ordering::Relaxed) {
        RCLICK_LATCH.store(true, Ordering::Relaxed);
    }
    RIGHT_DOWN.store(right, Ordering::Relaxed);
}

/// Consume a pending right-click (press edge).
pub fn take_right_click() -> bool {
    RCLICK_LATCH.swap(false, Ordering::Relaxed)
}

/// Relative motion in screen directions (y grows downwards), from any
/// pointing device (PS/2, USB mouse). `wheel` > 0 scrolls towards the user.
pub fn move_by(dx: i32, dy: i32, buttons: u8, wheel: i32) {
    // Scale by the pointer-speed preference, carrying the remainder so slow
    // motion is not lost.
    let speed = SPEED.load(Ordering::Relaxed);
    let (dx, dy) = if speed == 100 {
        (dx, dy)
    } else {
        let sx = dx * speed + REM_X.load(Ordering::Relaxed);
        let sy = dy * speed + REM_Y.load(Ordering::Relaxed);
        REM_X.store(sx % 100, Ordering::Relaxed);
        REM_Y.store(sy % 100, Ordering::Relaxed);
        (sx / 100, sy / 100)
    };
    let nx = (MOUSE_X.load(Ordering::Relaxed) + dx).clamp(0, MAX_X.load(Ordering::Relaxed));
    let ny = (MOUSE_Y.load(Ordering::Relaxed) + dy).clamp(0, MAX_Y.load(Ordering::Relaxed));
    MOUSE_X.store(nx, Ordering::Relaxed);
    MOUSE_Y.store(ny, Ordering::Relaxed);
    if wheel != 0 {
        WHEEL.fetch_add(wheel, Ordering::Relaxed);
    }
    set_buttons(buttons);
}

/// Absolute position from a tablet-style device: `x`, `y` in `0..=max`.
pub fn move_to_abs(x: u32, y: u32, max_x: u32, max_y: u32, buttons: u8, wheel: i32) {
    let w = MAX_X.load(Ordering::Relaxed) as i64;
    let h = MAX_Y.load(Ordering::Relaxed) as i64;
    let nx = (x.min(max_x) as i64 * w / max_x.max(1) as i64) as i32;
    let ny = (y.min(max_y) as i64 * h / max_y.max(1) as i64) as i32;
    MOUSE_X.store(nx, Ordering::Relaxed);
    MOUSE_Y.store(ny, Ordering::Relaxed);
    if wheel != 0 {
        WHEEL.fetch_add(wheel, Ordering::Relaxed);
    }
    set_buttons(buttons);
}

/// Screen size the cursor moves in.
pub fn bounds() -> (i32, i32) {
    (MAX_X.load(Ordering::Relaxed) + 1, MAX_Y.load(Ordering::Relaxed) + 1)
}

/// PS/2 pointer packets received (diagnostics).
pub fn packets() -> u64 {
    PACKETS.load(Ordering::Relaxed)
}

static PACKETS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// What the PS/2 pointer answered at reset (diagnostics).
static RESET_REPLY: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn reset_reply() -> u32 {
    RESET_REPLY.load(Ordering::Relaxed)
}

static AUX_BYTES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static FIRST: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static IRQS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SETUP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// One line about the PS/2 pointer for the input log.
pub fn diag() -> alloc::string::String {
    let s = SETUP.load(Ordering::Relaxed);
    alloc::format!(
        "reset reply {:#x}, id {}, config {:#04x}, enable ack {:#04x}; {} aux bytes (first {:016x}), {} IRQ12s, {} packets",
        reset_reply(),
        s & 0xff,
        (s >> 8) & 0xff,
        (s >> 16) & 0xff,
        AUX_BYTES.load(Ordering::Relaxed),
        FIRST.load(Ordering::Relaxed).swap_bytes(),
        IRQS.load(Ordering::Relaxed),
        packets()
    )
}

/// Current cursor position.
pub fn position() -> (i32, i32) {
    (MOUSE_X.load(Ordering::Relaxed), MOUSE_Y.load(Ordering::Relaxed))
}

/// Whether the left button is currently held (for drag).
pub fn left_down() -> bool {
    LEFT_DOWN.load(Ordering::Relaxed)
}

/// Consume a pending left-click (press edge). Returns true once per click.
pub fn take_click() -> bool {
    CLICK_LATCH.swap(false, Ordering::Relaxed)
}
