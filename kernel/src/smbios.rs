//! SMBIOS: the firmware's hardware inventory. Read once at boot for the
//! Task Manager and About: computer maker and model, BIOS, processor name
//! and speed, and each memory module (size, type, speed, slot).

use alloc::string::String;
use alloc::vec::Vec;

use crate::sync::IrqMutex;

#[derive(Clone, Default)]
pub struct Info {
    pub vendor: String,
    pub product: String,
    pub bios: String,
    pub cpu: String,
    pub cpu_mhz: u32,
    pub cpu_max_mhz: u32,
    pub cores: u32,
    pub threads: u32,
    /// (size MiB, type, speed MT/s, slot, maker, form factor)
    pub dimms: Vec<(u32, String, u32, String, String, String)>,
}

static INFO: IrqMutex<Option<Info>> = IrqMutex::new(None);

pub fn info() -> Info {
    INFO.lock().clone().unwrap_or_default()
}

#[inline]
unsafe fn rd<T: Copy>(a: u64) -> T {
    (a as *const T).read_unaligned()
}

fn mem_type(t: u8) -> &'static str {
    match t {
        0x12 => "DDR",
        0x13 => "DDR2",
        0x18 => "DDR3",
        0x1a => "DDR4",
        0x1b => "LPDDR",
        0x1c => "LPDDR2",
        0x1d => "LPDDR3",
        0x1e => "LPDDR4",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
        0x07 => "RAM",
        _ => "Unknown",
    }
}

fn form(f: u8) -> &'static str {
    match f {
        0x09 => "DIMM",
        0x0d => "SODIMM",
        0x0b => "Row of chips",
        0x10 => "FB-DIMM",
        0x0f => "Die",
        _ => "",
    }
}

/// Parse the tables behind the entry point at physical `ep`.
pub fn init(ep: u64, hhdm: u64) {
    if ep == 0 {
        crate::serial_println!("smbios: no table from the firmware");
        return;
    }
    let e = hhdm + ep;
    let (table, len, max) = unsafe {
        if rd::<[u8; 5]>(e) == *b"_SM3_" {
            (rd::<u64>(e + 0x10), rd::<u32>(e + 0x0c) as u64, u32::MAX)
        } else if rd::<[u8; 4]>(e) == *b"_SM_" {
            (rd::<u32>(e + 0x18) as u64, rd::<u16>(e + 0x16) as u64, rd::<u16>(e + 0x1c) as u32)
        } else {
            crate::serial_println!("smbios: unknown entry point");
            return;
        }
    };
    if table == 0 || len == 0 || len > 1 << 20 {
        return;
    }
    let mut info = Info::default();
    let mut p = hhdm + table;
    let end = p + len;
    let mut count = 0u32;
    while p + 4 <= end && count < max && count < 512 {
        count += 1;
        let (ty, l) = unsafe { (rd::<u8>(p), rd::<u8>(p + 1) as u64) };
        if l < 4 {
            break;
        }
        // strings follow the formatted area, ending with a double NUL
        let strs = p + l;
        let mut q = strs;
        let mut strings: Vec<String> = Vec::new();
        while q + 1 < end {
            let mut s = String::new();
            while q < end {
                let c = unsafe { rd::<u8>(q) };
                q += 1;
                if c == 0 {
                    break;
                }
                if (0x20..0x7f).contains(&c) {
                    s.push(c as char);
                }
            }
            if s.is_empty() {
                break;
            }
            strings.push(s);
            if unsafe { rd::<u8>(q) } == 0 {
                q += 1;
                break;
            }
        }
        if q == strs + 1 || strings.is_empty() {
            q = strs + 2; // no strings: two NULs
        }
        let st = |o: u64| -> String {
            if o >= l {
                return String::new();
            }
            let i = unsafe { rd::<u8>(p + o) } as usize;
            strings.get(i.wrapping_sub(1)).cloned().unwrap_or_default().trim().into()
        };
        unsafe {
            match ty {
                0 => info.bios = alloc::format!("{} {}", st(4), st(5)),
                1 => {
                    info.vendor = st(4);
                    info.product = st(5);
                    let ver = st(6);
                    if !ver.is_empty() && !info.product.contains(&ver) {
                        info.product = alloc::format!("{} ({})", info.product, ver);
                    }
                }
                4 if info.cpu.is_empty() => {
                    info.cpu = st(0x10);
                    info.cpu_max_mhz = rd::<u16>(p + 0x14) as u32;
                    info.cpu_mhz = rd::<u16>(p + 0x16) as u32;
                    if l > 0x25 {
                        info.cores = rd::<u8>(p + 0x23) as u32;
                        info.threads = rd::<u8>(p + 0x25) as u32;
                    }
                }
                17 => {
                    let size = rd::<u16>(p + 0x0c);
                    let mib = match size {
                        0 | 0xffff => 0,
                        0x7fff if l > 0x1c => rd::<u32>(p + 0x1c) & 0x7fff_ffff,
                        s if s & 0x8000 != 0 => (s & 0x7fff) as u32 / 1024,
                        s => s as u32,
                    };
                    if mib > 0 {
                        let speed = if l > 0x20 { rd::<u16>(p + 0x20) as u32 } else { rd::<u16>(p + 0x15) as u32 };
                        let speed = if speed == 0 && l > 0x15 { rd::<u16>(p + 0x15) as u32 } else { speed };
                        info.dimms.push((mib, mem_type(rd::<u8>(p + 0x12)).into(), speed, st(0x10), st(0x17), form(rd::<u8>(p + 0x0e)).into()));
                    }
                }
                127 => break,
                _ => {}
            }
        }
        p = q;
    }
    crate::serial_println!(
        "smbios: {} {}; cpu {} ({} MHz); {} memory module(s)",
        info.vendor,
        info.product,
        info.cpu,
        info.cpu_mhz,
        info.dimms.len()
    );
    *INFO.lock() = Some(info);
}

/// The inventory as `key=value` lines (for the HW_INFO system call).
pub fn text() -> String {
    let i = info();
    let mut s = alloc::format!(
        "vendor={}\nproduct={}\nbios={}\ncpu={}\ncpu_mhz={}\ncpu_max_mhz={}\ncpu_cores={}\ncpu_threads={}\n",
        i.vendor, i.product, i.bios, i.cpu, i.cpu_mhz, i.cpu_max_mhz, i.cores, i.threads
    );
    for (mib, ty, speed, slot, maker, ff) in &i.dimms {
        s.push_str(&alloc::format!("dimm={mib}|{ty}|{speed}|{slot}|{maker}|{ff}\n"));
    }
    s
}
