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

/// Configuration writes are checked by the hardware-write guard (only
/// devices QuartzOS drives, only registers it needs; never 00:1f.x).
pub fn write32(bus: u8, dev: u8, func: u8, off: u8, v: u32) {
    if !crate::hwguard::pci_write_allowed(bus, dev, func, off, v) {
        return;
    }
    let _g = LOCK.lock();
    unsafe {
        Port::<u32>::new(0xCF8).write(addr(bus, dev, func, off));
        Port::<u32>::new(0xCFC).write(v);
    }
}

/// Next free address for BARs we assign ourselves (0 = not set up yet).
static NEXT_BAR: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

impl Device {
    /// Put the function in power state D0 (from D3hot). Leaving D3 resets
    /// functions without No_Soft_Reset, so BAR 0/1 and the command register
    /// are saved and restored around it. Returns the previous state.
    pub fn wake_d0(&self) -> u32 {
        if (self.read32(0x04) >> 16) & 0x10 == 0 {
            return 0;
        }
        let (cmd, b0, b1) = (self.read32(0x04) & 0xffff, self.read32(0x10), self.read32(0x14));
        let mut cap = (self.read32(0x34) & 0xfc) as u8;
        for _ in 0..48 {
            if cap == 0 {
                break;
            }
            let hdr = self.read32(cap);
            if hdr & 0xff == 0x01 {
                let pmcsr = self.read32(cap + 4);
                let was = pmcsr & 3;
                if was != 0 {
                    self.write32(cap + 4, pmcsr & !3);
                    crate::apic::delay_ms(20);
                    if self.read32(0x10) != b0 || self.read32(0x14) != b1 {
                        self.write32(0x10, b0);
                        self.write32(0x14, b1);
                    }
                    self.write32(0x04, cmd);
                }
                return was;
            }
            cap = ((hdr >> 8) & 0xfc) as u8;
        }
        0
    }
    /// Give an unassigned 64-bit memory BAR 0 an address, the way Windows does:
    /// top-down from the top of the CPU's physical address space, where the
    /// PCI root bridge's 64-bit window ends on Intel client platforms. Skips
    /// anything another device's BAR already uses.
    pub fn assign_bar64(&self) -> Option<u64> {
            let d = self;
        use core::sync::atomic::Ordering::Relaxed;
        let lo = d.read32(0x10);
        if lo & 1 != 0 || (lo >> 1) & 3 != 2 {
            return None; // only 64-bit memory BARs
        }
        // size it with memory decoding off
        let cmd = d.read32(0x04) & 0xffff;
        d.write32(0x04, cmd & !0x2);
        let hi = d.read32(0x14);
        d.write32(0x10, 0xffff_ffff);
        d.write32(0x14, 0xffff_ffff);
        let mask = (d.read32(0x14) as u64) << 32 | (d.read32(0x10) & !0xf) as u64;
        d.write32(0x10, lo);
        d.write32(0x14, hi);
        if mask == 0 {
            d.write32(0x04, cmd);
            return None;
        }
        let size = (!mask).wrapping_add(1).max(0x1000);
        if size > 0x10_0000 {
            d.write32(0x04, cmd);
            return None;
        }
        if NEXT_BAR.load(Relaxed) == 0 {
            let bits = (unsafe { core::arch::x86_64::__cpuid(0x8000_0008) }.eax & 0xff).clamp(36, 46);
            NEXT_BAR.store((1u64 << bits) - 0x20_0000, Relaxed);
        }
        // addresses other devices already decode
        let mut used: Vec<u64> = Vec::new();
        for o in devices() {
            for n in 0..6 {
                if let Some(b) = o.bar_mem(n) {
                    used.push(b);
                }
            }
        }
        let mut addr = NEXT_BAR.load(Relaxed).div_ceil(size) * size;
        while used.iter().any(|&u| u >= addr && u < addr + size) {
            addr += size;
        }
        NEXT_BAR.store(addr + size, Relaxed);
        d.write32(0x10, (lo & 0xf) | addr as u32);
        d.write32(0x14, (addr >> 32) as u32);
        d.write32(0x04, cmd | 0x2 | 0x4);
        let got = d.bar_mem(0)?;
        (got == addr).then_some(addr)
    }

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

/// A PCI vendor's name, for the few vendors a PC usually has.
pub fn vendor_name(v: u16) -> &'static str {
    match v {
        0x8086 => "Intel",
        0x1002 | 0x1022 => "AMD",
        0x10de => "NVIDIA",
        0x144d => "Samsung",
        0x15b7 => "SanDisk / WD",
        0x1c5c => "SK hynix",
        0x1987 => "Phison",
        0x10ec => "Realtek",
        0x14e4 => "Broadcom",
        0x168c | 0x17cb => "Qualcomm",
        0x1234 => "QEMU",
        0x1af4 => "Red Hat (virtio)",
        0x80ee => "VirtualBox",
        0x15ad => "VMware",
        _ => "Unknown vendor",
    }
}

pub fn kind(d: &Device) -> &'static str {
    match (d.class, d.subclass, d.prog_if) {
        (0x01, 0x06, 0x01) => "SATA controller (AHCI)",
        (0x01, 0x01, _) => "IDE controller",
        (0x01, 0x08, 0x02) => "NVMe controller",
        (0x01, _, _) => "storage controller",
        (0x02, 0x80, _) => "wireless network controller",
        (0x02, _, _) => "network controller",
        (0x03, 0x00, _) => "VGA display controller",
        (0x04, 0x01, _) => "audio DSP (Smart Sound)",
        (0x04, 0x03, _) => "HD Audio controller",
        (0x0c, 0x80, _) => "serial bus (I2C/SPI/UART)",
        (0x11, _, _) => "signal processing (thermal)",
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
