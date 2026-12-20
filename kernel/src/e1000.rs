//! Intel PRO/1000 (e1000, 8254x) Ethernet: the card QEMU and VirtualBox
//! emulate, and the one in many older PCs. Polled, legacy descriptors.

use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering};

use crate::{pci, pmm, serial_println, vmm};

const NRX: usize = 32;
const NTX: usize = 32;

const CTRL: u64 = 0x0000;
const STATUS: u64 = 0x0008;
const EERD: u64 = 0x0014;
const IMC: u64 = 0x00d8;
const RCTL: u64 = 0x0100;
const TCTL: u64 = 0x0400;
const TIPG: u64 = 0x0410;
const RDBAL: u64 = 0x2800;
const RDBAH: u64 = 0x2804;
const RDLEN: u64 = 0x2808;
const RDH: u64 = 0x2810;
const RDT: u64 = 0x2818;
const TDBAL: u64 = 0x3800;
const TDBAH: u64 = 0x3804;
const TDLEN: u64 = 0x3808;
const TDH: u64 = 0x3810;
const TDT: u64 = 0x3818;
const MTA: u64 = 0x5200;
const RAL: u64 = 0x5400;
const RAH: u64 = 0x5404;

/// Device ids: 82540EM (QEMU, VirtualBox), 82545EM, 82543GC, 82544, 82541.
pub const IDS: [u16; 7] = [0x100e, 0x100f, 0x1004, 0x1008, 0x100c, 0x1076, 0x107c];

struct Nic {
    regs: u64,
    rx: (u64, u64),
    tx: (u64, u64),
    rx_bufs: Vec<(u64, u64)>,
    tx_bufs: Vec<(u64, u64)>,
    rx_cur: usize,
    tx_cur: usize,
    iface: usize,
}

static NICS: spin::Mutex<Vec<Nic>> = spin::Mutex::new(Vec::new());

fn r(n: &Nic, off: u64) -> u32 {
    unsafe { core::ptr::read_volatile((n.regs + off) as *const u32) }
}
fn w(n: &Nic, off: u64, v: u32) {
    unsafe { core::ptr::write_volatile((n.regs + off) as *mut u32, v) }
}

fn frame() -> Option<(u64, u64)> {
    let p = pmm::alloc_frame()?;
    let v = vmm::phys_to_virt(p);
    unsafe { core::ptr::write_bytes(v as *mut u8, 0, 4096) };
    Some((p, v))
}

/// Find and start every e1000 card. Returns how many.
pub fn init() -> usize {
    let mut list = NICS.lock();
    for d in pci::find(0x02, 0x00, 0x00).into_iter().filter(|d| d.vendor == 0x8086 && IDS.contains(&d.device)) {
        let Some(bar) = d.bar_mem(0) else { continue };
        d.enable_mmio_dma();
        let regs = vmm::map_mmio(bar, 0x2_0000);
        let mut n = Nic { regs, rx: (0, 0), tx: (0, 0), rx_bufs: Vec::new(), tx_bufs: Vec::new(), rx_cur: 0, tx_cur: 0, iface: 0 };
        // reset, then link up, interrupts off (polled)
        w(&n, CTRL, r(&n, CTRL) | 1 << 26);
        crate::apic::delay_ms(10);
        w(&n, IMC, 0xffff_ffff);
        w(&n, CTRL, (r(&n, CTRL) | 1 << 6 | 1 << 5) & !(1 << 3 | 1 << 31));
        // the MAC: receive address 0, or the EEPROM
        let (lo, hi) = (r(&n, RAL), r(&n, RAH));
        let mut mac = [lo as u8, (lo >> 8) as u8, (lo >> 16) as u8, (lo >> 24) as u8, hi as u8, (hi >> 8) as u8];
        if mac == [0; 6] {
            for k in 0..3u32 {
                w(&n, EERD, k << 8 | 1);
                let mut v = 0;
                for _ in 0..100_000 {
                    v = r(&n, EERD);
                    if v & 0x10 != 0 {
                        break;
                    }
                }
                mac[k as usize * 2] = (v >> 16) as u8;
                mac[k as usize * 2 + 1] = (v >> 24) as u8;
            }
            w(&n, RAL, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
            w(&n, RAH, u16::from_le_bytes([mac[4], mac[5]]) as u32 | 1 << 31);
        }
        for k in 0..128 {
            w(&n, MTA + 4 * k, 0);
        }
        // receive ring
        let Some(rx) = frame() else { continue };
        let Some(tx) = frame() else { continue };
        n.rx = rx;
        n.tx = tx;
        for k in 0..NRX {
            let Some(b) = frame() else { break };
            unsafe { core::ptr::write_volatile((rx.1 + 16 * k as u64) as *mut u64, b.0) };
            n.rx_bufs.push(b);
        }
        for _ in 0..NTX {
            let Some(b) = frame() else { break };
            n.tx_bufs.push(b);
        }
        w(&n, RDBAL, rx.0 as u32);
        w(&n, RDBAH, (rx.0 >> 32) as u32);
        w(&n, RDLEN, (NRX * 16) as u32);
        w(&n, RDH, 0);
        w(&n, RDT, NRX as u32 - 1);
        // enable, broadcast, strip CRC, 2 KiB buffers
        w(&n, RCTL, 1 << 1 | 1 << 15 | 1 << 26);
        w(&n, TDBAL, tx.0 as u32);
        w(&n, TDBAH, (tx.0 >> 32) as u32);
        w(&n, TDLEN, (NTX * 16) as u32);
        w(&n, TDH, 0);
        w(&n, TDT, 0);
        w(&n, TCTL, 1 << 1 | 1 << 3 | 0x0f << 4 | 0x40 << 12);
        w(&n, TIPG, 0x0060_200a);
        let link = r(&n, STATUS) & 2 != 0;
        let name = alloc::format!("eth{}", list.len());
        serial_println!("e1000: {:02x}:{:02x}.{} ({:04x}) at {bar:#x}, link {}", d.bus, d.dev, d.func, d.device, if link { "up" } else { "down" });
        n.iface = crate::net::add_iface(&name, mac);
        list.push(n);
    }
    list.len()
}

/// Move received frames to the stack and send queued ones.
pub fn poll() {
    let mut list = NICS.lock();
    for n in list.iter_mut() {
        // receive
        for _ in 0..NRX {
            let d = n.rx.1 + 16 * n.rx_cur as u64;
            let status = unsafe { core::ptr::read_volatile((d + 12) as *const u8) };
            if status & 1 == 0 {
                break;
            }
            fence(Ordering::SeqCst);
            let len = unsafe { core::ptr::read_volatile((d + 8) as *const u16) } as usize;
            let errs = unsafe { core::ptr::read_volatile((d + 13) as *const u8) };
            if status & 2 != 0 && errs == 0 && len <= 2048 {
                let buf = unsafe { core::slice::from_raw_parts(n.rx_bufs[n.rx_cur].1 as *const u8, len) };
                crate::net::rx(n.iface, buf);
            }
            unsafe { core::ptr::write_volatile((d + 12) as *mut u8, 0) };
            w(n, RDT, n.rx_cur as u32);
            n.rx_cur = (n.rx_cur + 1) % NRX;
        }
        // send
        while let Some(f) = crate::net::take_tx(n.iface) {
            let d = n.tx.1 + 16 * n.tx_cur as u64;
            let next = (n.tx_cur + 1) % NTX;
            if next == r(n, TDH) as usize {
                break; // ring full
            }
            let len = f.len().min(1518);
            let b = n.tx_bufs[n.tx_cur];
            unsafe {
                core::ptr::copy_nonoverlapping(f.as_ptr(), b.1 as *mut u8, len);
                core::ptr::write_volatile(d as *mut u64, b.0);
                core::ptr::write_volatile((d + 8) as *mut u16, len as u16);
                core::ptr::write_volatile((d + 10) as *mut u8, 0);
                core::ptr::write_volatile((d + 11) as *mut u8, 1 | 2 | 8); // EOP, insert FCS, report status
                core::ptr::write_volatile((d + 12) as *mut u8, 0);
            }
            fence(Ordering::SeqCst);
            n.tx_cur = next;
            w(n, TDT, next as u32);
        }
    }
}
