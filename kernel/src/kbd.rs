//! Minimal i8042 PS/2 controller setup so the keyboard raises IRQ 1.
//!
//! The firmware typically leaves the controller with interrupts disabled. We
//! enable the first PS/2 port, set the controller config byte to raise IRQ 1,
//! and tell the keyboard to start scanning. All polling loops are bounded so a
//! misbehaving controller can never hang the boot.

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
    unsafe { Port::<u8>::new(STATUS_CMD).write(byte) };
}

fn write_data(byte: u8) {
    wait_input_clear();
    unsafe { Port::<u8>::new(DATA).write(byte) };
}

fn read_data() -> u8 {
    unsafe { Port::<u8>::new(DATA).read() }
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
