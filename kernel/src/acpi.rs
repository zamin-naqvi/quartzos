//! Minimal ACPI MADT parser (no heap required).
//!
//! We only need what Phase 2 uses: the Local APIC base, the I/O APIC base and
//! its GSI base, the list of enabled CPU APIC IDs (for SMP), and the keyboard
//! IRQ-to-GSI routing. Tables are read through the HHDM. This deliberately
//! avoids the `acpi` crate, which needs an allocator we do not have yet.

/// Maximum CPUs we track.
pub const MAX_CPUS: usize = 64;

/// Parsed MADT facts.
#[derive(Clone, Copy)]
pub struct Madt {
    /// Local APIC MMIO physical base.
    pub lapic_base: u64,
    /// First I/O APIC MMIO physical base (0 if none).
    pub ioapic_base: u64,
    /// GSI base of that I/O APIC.
    pub ioapic_gsi_base: u32,
    /// Enabled CPU local-APIC IDs.
    pub cpu_apic_ids: [u32; MAX_CPUS],
    /// Number of valid entries in `cpu_apic_ids`.
    pub cpu_count: usize,
    /// GSI the PS/2 keyboard (IRQ 1) is wired to (after source overrides).
    pub keyboard_gsi: u32,
    /// GSI the PS/2 mouse (IRQ 12) is wired to (after source overrides).
    pub mouse_gsi: u32,
}

#[inline]
unsafe fn rd<T: Copy>(va: u64) -> T {
    (va as *const T).read_unaligned()
}

/// Physical address of the first ACPI table with signature `sig`.
pub fn find_table(rsdp_phys: u64, hhdm: u64, sig: &[u8; 4]) -> Option<u64> {
    if rsdp_phys == 0 {
        return None;
    }
    let rsdp = hhdm + rsdp_phys;
    let revision: u8 = unsafe { rd(rsdp + 15) };
    let (sdt_phys, entry_size) = if revision >= 2 {
        (unsafe { rd::<u64>(rsdp + 24) }, 8usize)
    } else {
        (unsafe { rd::<u32>(rsdp + 16) } as u64, 4usize)
    };
    let sdt = hhdm + sdt_phys;
    let sdt_len: u32 = unsafe { rd(sdt + 4) };
    let entries = (sdt_len as usize).saturating_sub(36) / entry_size;
    (0..entries).find_map(|i| {
        let ent_ptr = sdt + 36 + (i * entry_size) as u64;
        let table_phys = if entry_size == 8 { unsafe { rd::<u64>(ent_ptr) } } else { unsafe { rd::<u32>(ent_ptr) as u64 } };
        let t: [u8; 4] = unsafe { rd(hhdm + table_phys) };
        (&t == sig).then_some(table_phys)
    })
}

/// Parse the MADT given the (physical) RSDP address and the HHDM offset.
pub fn parse(rsdp_phys: u64, hhdm: u64) -> Option<Madt> {
    if rsdp_phys == 0 {
        return None;
    }
    let rsdp = hhdm + rsdp_phys;
    let revision: u8 = unsafe { rd(rsdp + 15) };

    // Locate the root table (prefer XSDT on ACPI 2.0+).
    let (sdt_phys, entry_size) = if revision >= 2 {
        (unsafe { rd::<u64>(rsdp + 24) }, 8usize)
    } else {
        (unsafe { rd::<u32>(rsdp + 16) } as u64, 4usize)
    };

    let sdt = hhdm + sdt_phys;
    let sdt_len: u32 = unsafe { rd(sdt + 4) };
    let entries = (sdt_len as usize).saturating_sub(36) / entry_size;

    // Find the MADT ("APIC").
    let mut madt_phys = 0u64;
    for i in 0..entries {
        let ent_ptr = sdt + 36 + (i * entry_size) as u64;
        let table_phys = if entry_size == 8 {
            unsafe { rd::<u64>(ent_ptr) }
        } else {
            unsafe { rd::<u32>(ent_ptr) as u64 }
        };
        let table = hhdm + table_phys;
        let sig: [u8; 4] = unsafe { rd(table) };
        if &sig == b"APIC" {
            madt_phys = table_phys;
            break;
        }
    }
    if madt_phys == 0 {
        return None;
    }

    let madt = hhdm + madt_phys;
    let madt_len: u32 = unsafe { rd(madt + 4) };
    let mut result = Madt {
        lapic_base: unsafe { rd::<u32>(madt + 36) as u64 },
        ioapic_base: 0,
        ioapic_gsi_base: 0,
        cpu_apic_ids: [0; MAX_CPUS],
        cpu_count: 0,
        keyboard_gsi: 1,  // default: IRQ 1 == GSI 1 unless overridden
        mouse_gsi: 12,    // default: IRQ 12 == GSI 12 unless overridden
    };

    // Walk the variable-length entries.
    let mut off = 44u32;
    while off + 2 <= madt_len {
        let ent = madt + off as u64;
        let etype: u8 = unsafe { rd(ent) };
        let elen: u8 = unsafe { rd(ent + 1) };
        if elen < 2 {
            break;
        }
        match etype {
            0 => {
                // Processor Local APIC: acpi_id(1), apic_id(1), flags(4)
                let apic_id: u8 = unsafe { rd(ent + 3) };
                let flags: u32 = unsafe { rd(ent + 4) };
                if flags & 1 != 0 && result.cpu_count < MAX_CPUS {
                    result.cpu_apic_ids[result.cpu_count] = apic_id as u32;
                    result.cpu_count += 1;
                }
            }
            1 => {
                // I/O APIC: id(1), reserved(1), address(4), gsi_base(4)
                if result.ioapic_base == 0 {
                    result.ioapic_base = unsafe { rd::<u32>(ent + 4) as u64 };
                    result.ioapic_gsi_base = unsafe { rd(ent + 8) };
                }
            }
            2 => {
                // Interrupt Source Override: bus(1), source(1), gsi(4), flags(2)
                let source: u8 = unsafe { rd(ent + 3) };
                let gsi: u32 = unsafe { rd(ent + 4) };
                if source == 1 {
                    result.keyboard_gsi = gsi;
                } else if source == 12 {
                    result.mouse_gsi = gsi;
                }
            }
            5 => {
                // Local APIC Address Override: reserved(2), address(8)
                result.lapic_base = unsafe { rd(ent + 4) };
            }
            9 => {
                // Processor Local x2APIC: reserved(2), x2apic_id(4), flags(4)
                let x2id: u32 = unsafe { rd(ent + 4) };
                let flags: u32 = unsafe { rd(ent + 8) };
                if flags & 1 != 0 && result.cpu_count < MAX_CPUS {
                    result.cpu_apic_ids[result.cpu_count] = x2id;
                    result.cpu_count += 1;
                }
            }
            _ => {}
        }
        off += elen as u32;
    }

    Some(result)
}
