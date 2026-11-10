//! Minimal CMOS real-time-clock reader (ports 0x70/0x71).
//!
//! Gives the desktop a real wall-clock time and date. Handles BCD vs binary and
//! 12h vs 24h per status register B, and reads twice to avoid a mid-update tear.

use x86_64::instructions::port::Port;

#[derive(Clone, Copy, Default)]
pub struct DateTime {
    pub sec: u8,
    pub min: u8,
    pub hour: u8,
    pub day: u8,
    pub month: u8,
    pub year: u16,
    /// 0 = Sunday .. 6 = Saturday (computed from the date).
    pub wday: u8,
}

fn read(reg: u8) -> u8 {
    unsafe {
        let mut idx = Port::<u8>::new(0x70);
        let mut data = Port::<u8>::new(0x71);
        idx.write(reg);
        data.read()
    }
}

fn updating() -> bool {
    read(0x0A) & 0x80 != 0
}

/// Day of week via Sakamoto's method (0 = Sunday).
fn weekday(y: u16, m: u8, d: u8) -> u8 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut y = y as i32;
    if m < 3 {
        y -= 1;
    }
    let w = (y + y / 4 - y / 100 + y / 400 + T[(m as usize - 1).min(11)] + d as i32) % 7;
    ((w % 7 + 7) % 7) as u8
}

/// Read the current date/time. Spins briefly if an update is in progress.
pub fn now() -> DateTime {
    loop {
        let mut spins = 0u32;
        while updating() {
            spins += 1;
            if spins > 1_000_000 {
                break;
            }
        }
        let s = read(0x00);
        let mi = read(0x02);
        let h = read(0x04);
        let d = read(0x07);
        let mo = read(0x08);
        let y = read(0x09);
        let cent = read(0x32); // century register (often present)
        let statb = read(0x0B);

        while updating() {}
        if read(0x00) != s {
            continue; // rolled over mid-read; retry
        }

        let bcd = statb & 0x04 == 0;
        let conv = |v: u8| if bcd { (v & 0x0F) + ((v >> 4) * 10) } else { v };
        let h24 = statb & 0x02 != 0;

        let mut hour = conv(h & 0x7F);
        if !h24 && (h & 0x80 != 0) {
            hour = (hour % 12) + 12;
        }

        let mut year = conv(y) as u16;
        let century = conv(cent);
        year += if (20..=99).contains(&century) {
            century as u16 * 100
        } else {
            2000
        };

        let month = conv(mo).clamp(1, 12);
        let day = conv(d).clamp(1, 31);
        return DateTime {
            sec: conv(s),
            min: conv(mi),
            hour,
            day,
            month,
            year,
            wday: weekday(year, month, day),
        };
    }
}

pub const WDAY: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
pub const MONTH: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
