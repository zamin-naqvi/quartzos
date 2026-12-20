//! Hardware write guard: every port write, MSR write, PCI configuration
//! write and MMIO mapping in the kernel goes through here, and anything not
//! on an allow list is refused and logged instead of reaching the hardware.
//!
//! What can never be written, by construction:
//! - firmware storage: the SPI flash controller (00:1f.5), the LPC/eSPI
//!   bridge, P2SB, SMBus with the RAM SPD chips, the host bridge, and UEFI
//!   variables (no code calls runtime services at all); PCI functions of
//!   classes QuartzOS has no driver for are never written either;
//! - the embedded controller (ports 0x62/0x66) and Super I/O (0x2e/0x4e);
//! - CMOS beyond the clock: data writes only to the time and date
//!   registers and status B (reading any register is allowed);
//! - MSRs other than the APIC, syscall, segment-base and PAT ones (no power
//!   limits, voltages, fan or charge control);
//! - I2C addresses where EEPROMs live (0x30-0x37, 0x50-0x57).
//!
//! The guard catches our own bugs; it is not a security boundary.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use x86_64::instructions::port::Port;

static BLOCKED: AtomicU64 = AtomicU64::new(0);
static LOG: spin::Mutex<Vec<String>> = spin::Mutex::new(Vec::new());
/// Ports the ACPI tables name (PM1 control, reset register, SMI command).
static EXTRA_PORTS: spin::Mutex<Vec<(u16, u16)>> = spin::Mutex::new(Vec::new());
static SMI_CMD: AtomicU32 = AtomicU32::new(0);
static ACPI_ENABLE: AtomicU8 = AtomicU8::new(0);
/// Known MMIO ranges outside PCI BARs (local APIC, I/O APIC, ACPI reset).
static EXTRA_MMIO: spin::Mutex<Vec<(u64, u64)>> = spin::Mutex::new(Vec::new());
static CMOS_INDEX: AtomicU8 = AtomicU8::new(0);
static VIRTUAL: AtomicBool = AtomicBool::new(false);
static VIRT_CHECKED: AtomicBool = AtomicBool::new(false);

fn block(what: String) {
    let n = BLOCKED.fetch_add(1, Ordering::Relaxed);
    if n < 64 {
        crate::serial_println!("guard: BLOCKED {what}");
        let mut l = LOG.lock();
        if l.len() < 16 {
            l.push(what);
        }
    }
}

/// Writes refused so far, and the first few of them.
pub fn report() -> (u64, Vec<String>) {
    (BLOCKED.load(Ordering::Relaxed), LOG.lock().clone())
}

/// Running under a hypervisor (QEMU, VirtualBox)?
pub fn virtual_machine() -> bool {
    if !VIRT_CHECKED.swap(true, Ordering::AcqRel) {
        let ecx = unsafe { core::arch::x86_64::__cpuid(1) }.ecx;
        VIRTUAL.store(ecx & (1 << 31) != 0, Ordering::Release);
    }
    VIRTUAL.load(Ordering::Acquire)
}

// ------------------------------------------------------------------ ports

/// Ports from the ACPI FADT (called by `power::init`).
pub(crate) fn allow_acpi_port(port: u16, len: u16) {
    if port != 0 {
        EXTRA_PORTS.lock().push((port, len.max(1)));
    }
}

/// The SMI command port, writable only with the "enable ACPI" value.
pub(crate) fn allow_smi(port: u16, acpi_enable: u8) {
    SMI_CMD.store(port as u32, Ordering::Relaxed);
    ACPI_ENABLE.store(acpi_enable, Ordering::Relaxed);
}

/// i8042 controller commands we use (anything else is refused).
const KBC_CMDS: [u8; 11] = [0x20, 0x60, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xad, 0xae, 0xd4, 0xfe];

fn port_ok(port: u16, val: u32) -> bool {
    match port {
        0x20 | 0x21 | 0xa0 | 0xa1 => true,      // legacy PIC (masked)
        0x40..=0x43 => true,                    // PIT
        0x61 => true,                           // PIT channel 2 gate
        0x60 => true,                           // PS/2 data
        0x64 => KBC_CMDS.contains(&(val as u8)), // PS/2 controller commands
        0x70 => {
            // selecting a CMOS register (to read it) is harmless
            CMOS_INDEX.store((val & 0x7f) as u8, Ordering::Relaxed);
            true
        }
        // CMOS data writes: the clock's time and date, and status B
        // (its SET bit), nothing else - BIOS settings live in the rest
        0x71 => matches!(CMOS_INDEX.load(Ordering::Relaxed), 0x00 | 0x02 | 0x04 | 0x06 | 0x07 | 0x08 | 0x09 | 0x0b),
        0x3f8..=0x3ff => true, // COM1
        0xcf8 => true,         // PCI config address (data writes are checked)
        0x80 => true,          // POST code
        0x604 | 0xb004 | 0x4004 => virtual_machine(), // emulator power-off ports
        p if p as u32 == SMI_CMD.load(Ordering::Relaxed) && p != 0 => val as u8 == ACPI_ENABLE.load(Ordering::Relaxed),
        p => EXTRA_PORTS.lock().iter().any(|&(b, n)| p >= b && p < b + n),
    }
}

pub fn out8(port: u16, val: u8) {
    if port_ok(port, val as u32) {
        unsafe { Port::<u8>::new(port).write(val) };
    } else {
        block(format!("port {port:#x} <- {val:#x}"));
    }
}

pub fn out16(port: u16, val: u16) {
    if port_ok(port, val as u32) {
        unsafe { Port::<u16>::new(port).write(val) };
    } else {
        block(format!("port {port:#x} <- {val:#x} (16-bit)"));
    }
}

/// PCI configuration data writes go through [`pci_write`], not here.
pub fn out32(port: u16, val: u32) {
    if port != 0xcfc && port_ok(port, val) {
        unsafe { Port::<u32>::new(port).write(val) };
    } else {
        block(format!("port {port:#x} <- {val:#x} (32-bit)"));
    }
}

// ------------------------------------------------------------------- MSRs

fn msr_ok(msr: u32) -> bool {
    matches!(msr,
        0x1b                         // APIC base (enable / x2APIC mode)
        | 0x277                      // PAT
        | 0x6e0                      // TSC deadline
        | 0x800..=0x8ff              // x2APIC registers
        | 0xc000_0080..=0xc000_0084  // EFER, STAR, LSTAR, CSTAR, SFMASK
        | 0xc000_0100..=0xc000_0102) // FS, GS, kernel GS base
}

pub fn wrmsr(msr: u32, val: u64) {
    if !msr_ok(msr) {
        return block(format!("MSR {msr:#x} <- {val:#x}"));
    }
    if msr == 0x1b {
        // only the enable bits may change, never the APIC's address
        let cur = unsafe { x86_64::registers::model_specific::Msr::new(0x1b).read() };
        if (cur ^ val) & !((1 << 10) | (1 << 11)) != 0 {
            return block(format!("APIC base {cur:#x} -> {val:#x}"));
        }
    }
    unsafe { x86_64::registers::model_specific::Msr::new(msr).write(val) };
}

// ------------------------------------------------------------ PCI config

/// Devices we drive, by class (and vendor where it matters).
fn driven(d: &crate::pci::Device) -> bool {
    matches!((d.class, d.subclass, d.prog_if), (0x0c, 0x03, 0x30) | (0x01, 0x06, 0x01) | (0x01, 0x08, 0x02) | (0x04, 0x03, _))
        || (d.class, d.subclass, d.vendor) == (0x04, 0x01, 0x8086)
        || (d.class == 0x02 && d.subclass == 0x00 && d.vendor == 0x8086 && crate::e1000::IDS.contains(&d.device))
        // Intel Wi-Fi (wifi.rs; identity registers are read, nothing written yet)
        || (d.class == 0x02 && d.subclass == 0x80 && d.vendor == 0x8086)
        || (d.class == 0x0c && d.subclass == 0x80 && d.bus == 0 && (d.dev == 0x10 || d.dev == 0x15 || d.dev == 0x19))
}

/// Firmware-owned functions that are never written, whatever asks: the
/// host bridge, and on Intel chipsets 00:1f.0 (LPC/eSPI bridge), .1 (P2SB),
/// .4 (SMBus, where the RAM's SPD EEPROMs are) and .5 (SPI flash = BIOS).
/// 00:1f.3 (audio) and QEMU's 00:1f.2 (SATA) are ordinary devices.
fn forbidden(bus: u8, dev: u8, func: u8) -> bool {
    bus == 0 && (dev == 0 || (dev == 0x1f && matches!(func, 0 | 1 | 4 | 5)))
}

/// May `off` of this function's configuration space be written? Only for
/// devices we drive: the command register, the BARs, the power-management
/// control register, and Intel xHCI port routing.
pub fn pci_write_allowed(bus: u8, dev: u8, func: u8, off: u8, val: u32) -> bool {
    let what = || format!("PCI {bus:02x}:{dev:02x}.{func} +{off:#x} <- {val:#x}");
    if forbidden(bus, dev, func) {
        block(what());
        return false;
    }
    let Some(d) = crate::pci::devices().into_iter().find(|d| d.bus == bus && d.dev == dev && d.func == func) else {
        block(what());
        return false;
    };
    let pm = pm_cap(&d);
    let ok = driven(&d)
        && (off == 0x04
            || (0x10..=0x24).contains(&off)
            || pm.is_some_and(|c| off == c + 4)
            || (d.vendor == 0x8086 && d.class == 0x0c && matches!(off, 0xd0 | 0xd8)));
    if !ok {
        block(what());
    }
    ok
}

fn pm_cap(d: &crate::pci::Device) -> Option<u8> {
    if (d.read32(0x04) >> 16) & 0x10 == 0 {
        return None;
    }
    let mut cap = (d.read32(0x34) & 0xfc) as u8;
    for _ in 0..48 {
        if cap == 0 {
            return None;
        }
        let hdr = d.read32(cap);
        if hdr & 0xff == 1 {
            return Some(cap);
        }
        cap = ((hdr >> 8) & 0xfc) as u8;
    }
    None
}

// ------------------------------------------------------------------- MMIO

pub(crate) fn allow_mmio(base: u64, len: u64) {
    if base != 0 {
        EXTRA_MMIO.lock().push((base & !0xfff, len.max(1)));
    }
}

/// May `size` bytes at `phys` be mapped writable? Inside a BAR of a device
/// we drive, or a range the ACPI tables name.
pub fn mmio_ok(phys: u64, size: u64) -> bool {
    let end = phys + size.max(1);
    if EXTRA_MMIO.lock().iter().any(|&(b, n)| phys >= b && end <= b + n.max(4096)) {
        return true;
    }
    for d in crate::pci::devices() {
        if forbidden(d.bus, d.dev, d.func) || !driven(&d) {
            continue;
        }
        for n in 0..6 {
            let Some(b) = d.bar_mem(n) else { continue };
            // generous: the BAR's natural size is at least what drivers map
            if phys >= b && end <= b + 0x10_0000 {
                return true;
            }
        }
    }
    false
}

/// Refused mapping: report it (the caller gets a harmless scratch page).
pub fn mmio_blocked(phys: u64, size: u64) {
    block(format!("MMIO map {phys:#x} (+{size:#x})"));
}

// -------------------------------------------------------------------- I2C

/// May an I2C write go to `addr`? Never to EEPROM / SPD addresses.
pub fn i2c_write_ok(addr: u8) -> bool {
    let ok = !matches!(addr, 0x30..=0x37 | 0x50..=0x57);
    if !ok {
        block(format!("I2C write to {addr:#04x}"));
    }
    ok
}
