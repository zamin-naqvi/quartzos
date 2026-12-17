//! PCI configuration space (legacy port I/O mechanism #1) and bus scan.
//!
//! Ports 0xCF8/0xCFC reach the configuration space of every function on
//! buses 0-255 on PCs and in QEMU/VirtualBox. (PCIe ECAM via the ACPI MCFG
//! table would also reach extended registers; nothing here needs them yet.)

use alloc::vec::Vec;

use x86_64::instructions::port::Port;

use crate::serial_println;
use crate::sync::IrqMutex;

#[derive(Clone, Copy, Debug)]
pub struct Device {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
}

static LOCK: IrqMutex<()> = IrqMutex::new(());
static DEVICES: IrqMutex<Vec<Device>> = IrqMutex::new(Vec::new());

fn addr(bus: u8, dev: u8, func: u8, off: u8) -> u32 {
    0x8000_0000 | (bus as u32) << 16 | (dev as u32) << 11 | (func as u32) << 8 | (off as u32 & 0xfc)
}

pub fn read32(bus: u8, dev: u8, func: u8, off: u8) -> u32 {
    let _g = LOCK.lock();
    unsafe {
        Port::<u32>::new(0xCF8).write(addr(bus, dev, func, off));
        Port::<u32>::new(0xCFC).read()
    }
}

pub fn write32(bus: u8, dev: u8, func: u8, off: u8, v: u32) {
    let _g = LOCK.lock();
    unsafe {
        Port::<u32>::new(0xCF8).write(addr(bus, dev, func, off));
        Port::<u32>::new(0xCFC).write(v);
    }
}

impl Device {
    pub fn read32(&self, off: u8) -> u32 {
        read32(self.bus, self.dev, self.func, off)
    }

    pub fn write32(&self, off: u8, v: u32) {
        write32(self.bus, self.dev, self.func, off, v)
    }

    /// Physical address of memory BAR `n` (64-bit BARs combined), or None
    /// for I/O-space or empty BARs.
    pub fn bar_mem(&self, n: u8) -> Option<u64> {
        let off = 0x10 + 4 * n;
        let lo = self.read32(off);
        if lo & 1 != 0 {
            return None; // I/O space
        }
        let base = (lo & !0xf) as u64;
        let full = if (lo >> 1) & 3 == 2 { base | (self.read32(off + 4) as u64) << 32 } else { base };
        (full != 0).then_some(full)
    }

    /// Turn on memory decoding and bus mastering (DMA); leave legacy
    /// interrupts disabled since drivers poll for now.
    pub fn enable_mmio_dma(&self) {
        let cmd = self.read32(0x04) & 0xffff;
        let cmd = cmd | 0x2 | 0x4 | 0x400; // memory space, bus master, INTx disable
        self.write32(0x04, cmd);
    }
}

fn probe(bus: u8, dev: u8, func: u8) -> Option<Device> {
    let id = read32(bus, dev, func, 0);
    let vendor = (id & 0xffff) as u16;
    if vendor == 0xffff {
        return None;
    }
    let class = read32(bus, dev, func, 0x08);
    Some(Device {
        bus,
        dev,
        func,
        vendor,
        device: (id >> 16) as u16,
        class: (class >> 24) as u8,
        subclass: (class >> 16) as u8,
        prog_if: (class >> 8) as u8,
    })
}

fn kind(d: &Device) -> &'static str {
    match (d.class, d.subclass, d.prog_if) {
        (0x01, 0x06, 0x01) => "SATA controller (AHCI)",
        (0x01, 0x01, _) => "IDE controller",
        (0x01, 0x08, 0x02) => "NVMe controller",
        (0x01, _, _) => "storage controller",
        (0x02, _, _) => "network controller",
        (0x03, _, _) => "display controller",
        (0x04, _, _) => "multimedia controller",
        (0x06, 0x00, _) => "host bridge",
        (0x06, 0x01, _) => "ISA bridge",
        (0x06, 0x04, _) => "PCI bridge",
        (0x06, _, _) => "bridge",
        (0x0c, 0x03, 0x30) => "USB controller (xHCI)",
        (0x0c, 0x03, 0x20) => "USB controller (EHCI)",
        (0x0c, 0x03, _) => "USB controller",
        (0x0c, 0x05, _) => "SMBus controller",
        (0x08, _, _) => "system peripheral",
        _ => "device",
    }
}

/// Scan every bus once and log what is there.
pub fn init() -> usize {
    let mut found = Vec::new();
    for bus in 0..=255u8 {
        for dev in 0..32u8 {
            let Some(d0) = probe(bus, dev, 0) else { continue };
            let multi = (read32(bus, dev, 0, 0x0c) >> 16) & 0x80 != 0;
            found.push(d0);
            if multi {
                for func in 1..8u8 {
                    if let Some(d) = probe(bus, dev, func) {
                        found.push(d);
                    }
                }
            }
        }
    }
    for d in &found {
        serial_println!(
            "pci : {:02x}:{:02x}.{} {:04x}:{:04x} class {:02x}.{:02x}.{:02x} {}",
            d.bus,
            d.dev,
            d.func,
            d.vendor,
            d.device,
            d.class,
            d.subclass,
            d.prog_if,
            kind(d)
        );
    }
    let n = found.len();
    *DEVICES.lock() = found;
    n
}

pub fn devices() -> Vec<Device> {
    DEVICES.lock().clone()
}

/// Functions of a class/subclass, any programming interface.
pub fn find_class(class: u8, subclass: u8) -> Vec<Device> {
    DEVICES.lock().iter().filter(|d| d.class == class && d.subclass == subclass).copied().collect()
}

pub fn find(class: u8, subclass: u8, prog_if: u8) -> Vec<Device> {
    DEVICES.lock().iter().filter(|d| d.class == class && d.subclass == subclass && d.prog_if == prog_if).copied().collect()
}
