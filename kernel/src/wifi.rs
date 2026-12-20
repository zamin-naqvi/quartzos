//! Intel Wi-Fi (the iwlwifi family: AX201 and relatives), stage 1.
//!
//! What this does today: finds the card on PCI, reads its identity
//! registers (hardware and radio revision; reads only, no register writes)
//! and checks the Intel firmware file in the boot image (Intel's
//! redistributable `iwlwifi-*.ucode`, the same file Linux loads). The
//! report shows in Settings > Network and `home/hardware.log`.
//!
//! Next stages (not written yet): wake the card and load the firmware
//! (PCIe gen2 context info), the command queue, scanning, association and
//! WPA2 (4-way handshake, CCMP keys installed in the firmware).

use alloc::format;
use alloc::string::{String, ToString};

use crate::{bootfs, pci, serial_println, vmm};

static STATUS: spin::Mutex<Option<String>> = spin::Mutex::new(None);

/// Firmware files, best first (Linux's names for the AX201 on Tiger Lake).
const FIRMWARE: &[&str] = &["linux/lib/firmware/iwlwifi-QuZ-a0-hr-b0-77.ucode"];

fn name(id: u16) -> &'static str {
    match id {
        0xa0f0 | 0x02f0 | 0x06f0 | 0x34f0 | 0x4df0 | 0x3df0 => "Intel Wi-Fi 6 AX201",
        0x51f0 | 0x54f0 | 0x7af0 | 0x7a70 => "Intel Wi-Fi 6E AX211",
        0x2723 => "Intel Wi-Fi 6 AX200",
        0x2725 => "Intel Wi-Fi 6E AX210",
        _ => "Intel wireless card",
    }
}

/// (description, size) of a TLV firmware file.
fn firmware() -> Option<(String, &'static str, usize)> {
    for path in FIRMWARE {
        let Some(d) = bootfs::get(path) else { continue };
        if d.len() < 88 || d[0..4] != [0, 0, 0, 0] || &d[4..8] != b"IWL\n" {
            return Some((String::from("not a valid firmware file"), path, d.len()));
        }
        let human = String::from_utf8_lossy(&d[8..72]).trim_end_matches('\0').trim().to_string();
        // count the runtime sections (TLV type 19, IWL_UCODE_TLV_SEC_RT)
        let (mut o, mut rt) = (88usize, 0);
        while o + 8 <= d.len() {
            let ty = u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
            let len = u32::from_le_bytes(d[o + 4..o + 8].try_into().unwrap()) as usize;
            if ty == 19 {
                rt += 1;
            }
            o += 8 + ((len + 3) & !3);
        }
        return Some((format!("{human}, {rt} sections"), path, d.len()));
    }
    None
}

pub fn init() {
    let cards: alloc::vec::Vec<pci::Device> = pci::find_class(0x02, 0x80).into_iter().filter(|d| d.vendor == 0x8086).collect();
    let Some(d) = cards.first() else { return };
    let mut s = format!("{}|8086:{:04x}|{:02x}:{:02x}.{}", name(d.device), d.device, d.bus, d.dev, d.func);
    // identity registers, only if the firmware left memory decoding on
    let cmd = d.read32(4) & 0xffff;
    let regs = if cmd & 2 != 0 { d.bar_mem(0) } else { None };
    match regs {
        Some(bar) => {
            let v = vmm::map_mmio(bar, 0x1000);
            let rd = |off: u64| unsafe { core::ptr::read_volatile((v + off) as *const u32) };
            let (hw, rf) = (rd(0x028), rd(0x09c));
            if hw == 0xffff_ffff {
                s.push_str("|asleep");
            } else {
                s.push_str(&format!("|hw {hw:#x} rf {rf:#x}"));
            }
        }
        None => s.push_str("|registers off"),
    }
    match firmware() {
        Some((desc, path, len)) => s.push_str(&format!("|firmware {} ({} KB, {desc})", path.rsplit('/').next().unwrap_or(path), len / 1024)),
        None => s.push_str("|no firmware file"),
    }
    serial_println!("wifi: {}", s.replace('|', ", "));
    *STATUS.lock() = Some(s);
}

/// `name|pci id|location|registers|firmware` for Settings and NET_INFO.
pub fn status() -> Option<String> {
    STATUS.lock().clone()
}
