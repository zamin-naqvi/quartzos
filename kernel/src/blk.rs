//! One view of every disk QuartzOS can use (SATA, NVMe, USB), plus GPT
//! reading. Disk ids are stable for a boot: 100+n SATA, 200+n NVMe,
//! 300+n USB.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::{ahci, nvme, usbstore};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Disk {
    Ahci(usize),
    Nvme(usize),
    Usb(u32),
}

impl Disk {
    pub fn id(self) -> u32 {
        match self {
            Disk::Ahci(i) => 100 + i as u32,
            Disk::Nvme(i) => 200 + i as u32,
            Disk::Usb(i) => 300 + i,
        }
    }
    pub fn from_id(id: u32) -> Option<Disk> {
        match id {
            100..=199 => Some(Disk::Ahci((id - 100) as usize)),
            200..=299 => Some(Disk::Nvme((id - 200) as usize)),
            300.. => Some(Disk::Usb(id - 300)),
            _ => None,
        }
    }
    pub fn kind(self) -> &'static str {
        match self {
            Disk::Ahci(_) => "SATA",
            Disk::Nvme(_) => "NVMe",
            Disk::Usb(_) => "USB",
        }
    }
}

#[derive(Clone)]
pub struct Info {
    pub disk: Disk,
    pub name: String,
    pub sectors: u64,
    pub block: u32,
}

pub fn list() -> Vec<Info> {
    let mut v = Vec::new();
    for d in ahci::disks() {
        v.push(Info { disk: Disk::Ahci(d.index), name: d.model.clone(), sectors: d.sectors, block: 512 });
    }
    for d in nvme::disks() {
        v.push(Info { disk: Disk::Nvme(d.index), name: d.model.clone(), sectors: d.sectors, block: d.block });
    }
    for d in usbstore::disks() {
        v.push(Info { disk: Disk::Usb(d.id), name: d.name.clone(), sectors: d.blocks, block: d.block });
    }
    v
}

pub fn info(d: Disk) -> Option<Info> {
    list().into_iter().find(|i| i.disk == d)
}

pub fn read(d: Disk, lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    match d {
        Disk::Ahci(i) => ahci::read(i, lba, buf),
        Disk::Nvme(i) => nvme::read(i, lba, buf),
        Disk::Usb(i) => usbstore::read(i, lba, buf),
    }
}

pub fn write(d: Disk, lba: u64, buf: &[u8]) -> Result<(), &'static str> {
    match d {
        Disk::Ahci(i) => ahci::write(i, lba, buf),
        Disk::Nvme(i) => nvme::write(i, lba, buf),
        Disk::Usb(i) => usbstore::write(i, lba, buf),
    }
}

pub fn flush(d: Disk) -> Result<(), &'static str> {
    match d {
        Disk::Ahci(i) => ahci::flush(i),
        Disk::Nvme(i) => nvme::flush(i),
        Disk::Usb(i) => usbstore::flush(i),
    }
}

// ------------------------------------------------------------------ GPT

pub const ESP_TYPE: [u8; 16] = guid("C12A7328-F81F-11D2-BA4B-00A0C93EC93B");
pub const MS_BASIC: [u8; 16] = guid("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7");
pub const MS_RESERVED: [u8; 16] = guid("E3C9E316-0B5C-4DB8-817D-F92DF00215AE");
pub const MS_RECOVERY: [u8; 16] = guid("DE94BBA4-06D1-4D40-A16A-BFD50179D6AC");
pub const LINUX_FS: [u8; 16] = guid("0FC63DAF-8483-4772-8E79-3D69D8477DE4");

const fn hex(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => c - b'A' + 10,
    }
}

/// A GUID string in the GPT's mixed-endian byte order.
pub const fn guid(s: &str) -> [u8; 16] {
    let b = s.as_bytes();
    let mut raw = [0u8; 16];
    let mut i = 0;
    let mut k = 0;
    while i < b.len() && k < 16 {
        if b[i] == b'-' {
            i += 1;
            continue;
        }
        raw[k] = hex(b[i]) << 4 | hex(b[i + 1]);
        k += 1;
        i += 2;
    }
    [raw[3], raw[2], raw[1], raw[0], raw[5], raw[4], raw[7], raw[6], raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15]]
}

#[derive(Clone)]
pub struct Part {
    /// Index in the entry array (partition number - 1).
    pub index: usize,
    pub ty: [u8; 16],
    pub uniq: [u8; 16],
    pub first: u64,
    pub last: u64,
    pub attrs: u64,
    pub name: String,
}

pub struct Gpt {
    pub header: Vec<u8>,
    pub entries: Vec<u8>,
    pub entries_lba: u64,
    pub count: usize,
    pub esize: usize,
    pub first_usable: u64,
    pub last_usable: u64,
    pub backup_lba: u64,
    pub parts: Vec<Part>,
}

fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// Read and check a disk's GPT (header and entry CRCs). None if the disk
/// has no valid GPT.
pub fn read_gpt(d: Disk) -> Result<Option<Gpt>, &'static str> {
    let bs = info(d).ok_or("no such disk")?.block as usize;
    let mut hdr = vec![0u8; bs];
    read(d, 1, &mut hdr)?;
    if &hdr[..8] != b"EFI PART" {
        return Ok(None);
    }
    let hsize = (le32(&hdr, 12) as usize).clamp(92, bs);
    let mut h = hdr[..hsize].to_vec();
    let want = le32(&h, 16);
    h[16..20].fill(0);
    if crate::homestore::crc32(&h) != want {
        return Err("the partition table's header checksum is wrong");
    }
    let entries_lba = le64(&hdr, 72);
    let count = le32(&hdr, 80) as usize;
    let esize = le32(&hdr, 84) as usize;
    if !(128..=1024).contains(&esize) || count == 0 || count > 1024 {
        return Err("unusual partition table layout");
    }
    let bytes = (count * esize).div_ceil(bs) * bs;
    let mut ents = vec![0u8; bytes];
    read(d, entries_lba, &mut ents)?;
    ents.truncate(count * esize);
    if crate::homestore::crc32(&ents) != le32(&hdr, 88) {
        return Err("the partition list's checksum is wrong");
    }
    let mut parts = Vec::new();
    for k in 0..count {
        let e = &ents[k * esize..k * esize + esize];
        if e[..16].iter().all(|&b| b == 0) {
            continue;
        }
        let units: Vec<u16> = e[56..128].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
        let name: String = char::decode_utf16(units).map(|c| c.unwrap_or('?')).collect();
        parts.push(Part {
            index: k,
            ty: e[..16].try_into().unwrap(),
            uniq: e[16..32].try_into().unwrap(),
            first: le64(e, 32),
            last: le64(e, 40),
            attrs: le64(e, 48),
            name,
        });
    }
    parts.sort_by_key(|p| p.first);
    Ok(Some(Gpt {
        header: hdr,
        entries: ents,
        entries_lba,
        count,
        esize,
        first_usable: le64(&h, 40),
        last_usable: le64(&h, 48),
        backup_lba: le64(&h, 32),
        parts,
    }))
}

/// Unallocated stretches of a GPT disk, 1 MiB aligned: (first, sectors).
pub fn free_regions(g: &Gpt, bs: u32) -> Vec<(u64, u64)> {
    let align = (1024 * 1024 / bs as u64).max(1);
    let mut out = Vec::new();
    let mut cur = g.first_usable;
    let mut push = |a: u64, b: u64| {
        let a = a.div_ceil(align) * align;
        if b > a && b - a >= align {
            out.push((a, b - a));
        }
    };
    for p in &g.parts {
        if p.first > cur {
            push(cur, p.first);
        }
        cur = cur.max(p.last + 1);
    }
    push(cur, g.last_usable + 1);
    out
}

/// A human name for a partition type.
pub fn type_name(p: &Part) -> &'static str {
    if p.ty == ESP_TYPE {
        if p.name == "QuartzOS" {
            "QuartzOS boot"
        } else {
            "EFI system"
        }
    } else if p.ty == crate::homestore::HOME_TYPE {
        "QuartzOS home"
    } else if p.ty == MS_BASIC {
        "Windows or data"
    } else if p.ty == MS_RESERVED {
        "Microsoft reserved"
    } else if p.ty == MS_RECOVERY {
        "Windows recovery"
    } else if p.ty == LINUX_FS {
        "Linux"
    } else {
        "Other"
    }
}
