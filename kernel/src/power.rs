//! Shut down and restart through ACPI.
//!
//! Shutdown enters sleep state S5: the `\_S5_` package in the DSDT gives the
//! SLP_TYP values, written with SLP_EN to the PM1 control registers named in
//! the FADT. Restart uses the FADT reset register when the firmware offers
//! one, then the keyboard controller's reset line, then a triple fault.
//! Before either, `home/` is saved to the data disk.

use x86_64::instructions::port::Port;

use crate::{homestore, serial_println};
use spin::Once;

#[derive(Clone, Copy, Debug, Default)]
struct Fadt {
    pm1a_cnt: u16,
    pm1b_cnt: u16,
    smi_cmd: u16,
    acpi_enable: u8,
    slp_typ_a: Option<u8>,
    slp_typ_b: u8,
    /// (address space, address, value)
    reset: Option<(u8, u64, u8)>,
}

static FADT: Once<Fadt> = Once::new();

#[inline]
unsafe fn rd<T: Copy>(va: u64) -> T {
    (va as *const T).read_unaligned()
}

/// Parse an AML package element at `p`: returns (value, bytes used).
unsafe fn aml_int(p: u64) -> Option<(u8, u64)> {
    match rd::<u8>(p) {
        0x0a => Some((rd::<u8>(p + 1), 2)), // BytePrefix
        0x00 => Some((0, 1)),               // ZeroOp
        0x01 => Some((1, 1)),               // OneOp
        0x0b => Some((rd::<u16>(p + 1) as u8, 3)),
        0x0c => Some((rd::<u32>(p + 1) as u8, 5)),
        b if b < 0x0a => Some((b, 1)),
        _ => None,
    }
}

/// Find `Name(_S5_, Package() { a, b, ... })` in the DSDT body.
unsafe fn find_s5(dsdt: u64) -> Option<(u8, u8)> {
    let len: u32 = rd(dsdt + 4);
    let end = dsdt + len as u64;
    let mut p = dsdt + 36;
    while p + 8 < end {
        if rd::<[u8; 4]>(p) == *b"_S5_" {
            let named = rd::<u8>(p - 1) == 0x08 || (rd::<u8>(p - 1) == b'\\' && rd::<u8>(p - 2) == 0x08);
            if named && rd::<u8>(p + 4) == 0x12 {
                let lead = rd::<u8>(p + 5);
                let pkg_len_bytes = 1 + (lead >> 6) as u64;
                let mut q = p + 5 + pkg_len_bytes + 1; // skip PkgLength, NumElements
                let (a, used) = aml_int(q)?;
                q += used;
                let b = aml_int(q).map_or(0, |v| v.0);
                return Some((a, b));
            }
        }
        p += 1;
    }
    None
}

pub fn init(rsdp_phys: u64, hhdm: u64) {
    let Some(fadt_phys) = crate::acpi::find_table(rsdp_phys, hhdm, b"FACP") else {
        serial_println!("power: no FADT; shutdown and restart use fallbacks");
        FADT.call_once(Fadt::default);
        return;
    };
    let f = hhdm + fadt_phys;
    let f = unsafe {
        let len: u32 = rd(f + 4);
        let mut out = Fadt {
            pm1a_cnt: rd::<u32>(f + 64) as u16,
            pm1b_cnt: rd::<u32>(f + 68) as u16,
            smi_cmd: rd::<u32>(f + 48) as u16,
            acpi_enable: rd(f + 52),
            ..Default::default()
        };
        let flags: u32 = if len >= 116 { rd(f + 112) } else { 0 };
        if len >= 129 && flags & (1 << 10) != 0 {
            out.reset = Some((rd(f + 116), rd(f + 120), rd(f + 128)));
        }
        let mut dsdt = rd::<u32>(f + 40) as u64;
        if len >= 148 {
            let x: u64 = rd(f + 140);
            if x != 0 {
                dsdt = x;
            }
        }
        if dsdt != 0 && rd::<[u8; 4]>(hhdm + dsdt) == *b"DSDT" {
            if let Some((a, b)) = find_s5(hhdm + dsdt) {
                out.slp_typ_a = Some(a);
                out.slp_typ_b = b;
            }
        }
        out
    };
    serial_println!(
        "power: PM1a_CNT {:#x}, S5 {}, reset {}",
        f.pm1a_cnt,
        f.slp_typ_a.map_or("not found".into(), |a| alloc::format!("SLP_TYP {a}/{}", f.slp_typ_b)),
        f.reset.map_or("via keyboard controller".into(), |(s, a, v)| alloc::format!("register {a:#x} (space {s}) <- {v:#x}"))
    );
    // the registers the guard lets us write
    crate::hwguard::allow_acpi_port(f.pm1a_cnt, 2);
    crate::hwguard::allow_acpi_port(f.pm1b_cnt, 2);
    if f.smi_cmd != 0 && f.acpi_enable != 0 {
        crate::hwguard::allow_smi(f.smi_cmd, f.acpi_enable);
    }
    if let Some((space, addr, _)) = f.reset {
        match space {
            1 => crate::hwguard::allow_acpi_port(addr as u16, 1),
            0 => crate::hwguard::allow_mmio(addr, 1),
            _ => {}
        }
    }
    FADT.call_once(|| f);
}

fn save_home() {
    if homestore::active() {
        homestore::save_now();
    }
}

/// Save `home/` and turn the machine off. Returns only if every method failed.
pub fn shutdown() {
    save_home();
    serial_println!("power: shutting down");
    let f = FADT.get().copied().unwrap_or_default();
    x86_64::instructions::interrupts::disable();
    unsafe {
        if let (Some(a), true) = (f.slp_typ_a, f.pm1a_cnt != 0) {
            let mut cnt = Port::<u16>::new(f.pm1a_cnt);
            // Switch to ACPI mode first if the firmware left it off (SCI_EN).
            if cnt.read() & 1 == 0 && f.smi_cmd != 0 && f.acpi_enable != 0 {
                crate::hwguard::out8(f.smi_cmd, f.acpi_enable);
                for _ in 0..3_000_000 {
                    if cnt.read() & 1 != 0 {
                        break;
                    }
                    core::hint::spin_loop();
                }
            }
            crate::hwguard::out16(f.pm1a_cnt, (a as u16) << 10 | 1 << 13);
            if f.pm1b_cnt != 0 {
                crate::hwguard::out16(f.pm1b_cnt, (f.slp_typ_b as u16) << 10 | 1 << 13);
            }
            for _ in 0..10_000_000 {
                core::hint::spin_loop();
            }
        }
        // Emulator power-off ports, for firmware without a usable \_S5_:
        // QEMU (PIIX/ICH9 PM base defaults) and Bochs/VirtualBox.
        // (the guard only lets these through inside a virtual machine)
        crate::hwguard::out16(0x604, 0x2000);
        crate::hwguard::out16(0xb004, 0x2000);
        crate::hwguard::out16(0x4004, 0x3400);
    }
    serial_println!("power: shutdown did not take effect");
    x86_64::instructions::interrupts::enable();
}

/// Save `home/` and reboot. Never returns.
pub fn restart() -> ! {
    save_home();
    serial_println!("power: restarting");
    let f = FADT.get().copied().unwrap_or_default();
    x86_64::instructions::interrupts::disable();
    unsafe {
        if let Some((space, addr, val)) = f.reset {
            match space {
                1 => crate::hwguard::out8(addr as u16, val),
                0 => {
                    let va = crate::vmm::map_mmio(addr, 1);
                    core::ptr::write_volatile(va as *mut u8, val);
                }
                _ => {}
            }
            for _ in 0..5_000_000 {
                core::hint::spin_loop();
            }
        }
        // Keyboard controller: pulse the CPU reset line.
        let mut status = Port::<u8>::new(0x64);
        for _ in 0..100_000 {
            if status.read() & 2 == 0 {
                break;
            }
        }
        crate::hwguard::out8(0x64, 0xfe);
        for _ in 0..5_000_000 {
            core::hint::spin_loop();
        }
        // Last resort: triple fault with an empty IDT.
        let idt = x86_64::structures::DescriptorTablePointer { limit: 0, base: x86_64::VirtAddr::new(0) };
        x86_64::instructions::tables::lidt(&idt);
        core::arch::asm!("int3");
    }
    loop {
        x86_64::instructions::hlt();
    }
}
