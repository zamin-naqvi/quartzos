//! Installing QuartzOS on a disk (the Installer app's back end).
//!
//! An install adds two partitions to a GPT disk, either in unallocated space
//! (nothing existing is touched) or after erasing the whole disk:
//!
//! 1. "QuartzOS": an EFI system partition (256 MiB, FAT32) holding
//!    `\EFI\BOOT\BOOTX64.EFI`, a copy of the loader the live stick booted
//!    (the kernel is embedded in it);
//! 2. "QuartzOS home": the home partition (`homestore::HOME_TYPE`), with the
//!    current `home/` copied in if asked.
//!
//! The partition contents are written first and the partition table last,
//! so a failure part-way leaves the disk's table as it was. Finally a
//! "QuartzOS" boot entry is added to the firmware (`efirt`), first in the
//! boot order if asked.
//!
//! Safety rules: only 512-byte-sector disks; the GPT must check out (header
//! and entry CRCs) before anything is written; the requested region must be
//! inside unallocated space; the disk holding the running system is refused.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::blk::{self, Disk, Gpt};
use crate::{apic, efirt, homestore, rtc, sched, serial_println, vmm};

const SECTOR: usize = 512;
/// Size of the QuartzOS boot partition.
const ESP_SECTORS: u64 = 256 * 1024 * 1024 / SECTOR as u64;
/// Smallest QuartzOS install (boot + home).
pub const MIN_SECTORS: u64 = 1024 * 1024 * 1024 / SECTOR as u64;

pub const F_ERASE: u32 = 1;
pub const F_DEFAULT: u32 = 2;
pub const F_FILES: u32 = 4;

static LIVE: AtomicBool = AtomicBool::new(false);
static BOOT_GUID: spin::Mutex<[u8; 16]> = spin::Mutex::new([0; 16]);
static IMAGE: AtomicU64 = AtomicU64::new(0);
static IMAGE_LEN: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);

struct Status {
    state: &'static str,
    step: String,
    pct: u32,
    msg: String,
}

static STATUS: spin::Mutex<Status> = spin::Mutex::new(Status { state: "idle", step: String::new(), pct: 0, msg: String::new() });

#[derive(Clone, Copy)]
struct Job {
    disk: Disk,
    first: u64,
    sectors: u64,
    flags: u32,
}

static JOB: spin::Mutex<Option<Job>> = spin::Mutex::new(None);

pub fn init(flags: u64, image: u64, len: u64, guid: [u8; 16]) {
    LIVE.store(flags & boot_protocol::BOOT_LIVE != 0, Ordering::Release);
    IMAGE.store(image, Ordering::Release);
    IMAGE_LEN.store(len, Ordering::Release);
    *BOOT_GUID.lock() = guid;
    serial_println!("boot: {} system, loader image {} bytes", if live() { "live (USB)" } else { "installed" }, len);
}

/// Running from the live USB stick?
pub fn live() -> bool {
    LIVE.load(Ordering::Acquire)
}

pub fn boot_guid() -> [u8; 16] {
    *BOOT_GUID.lock()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Does `d` hold the partition the running system booted from?
fn holds_boot(g: &Gpt) -> bool {
    let b = boot_guid();
    b != [0; 16] && g.parts.iter().any(|p| p.uniq == b)
}

/// The disks and their layout, as `key=value` lines for the Installer:
/// `disk=id|kind|name|sectors|block|state`, `part=id|num|first|last|type|name`,
/// `free=id|first|sectors`, plus `live=` and `image=`.
pub fn report() -> String {
    let mut s = format!("live={}\nimage={}\nfirmware_vars={}\nmin={}\n", live() as u8, IMAGE_LEN.load(Ordering::Relaxed), efirt::available() as u8, MIN_SECTORS);
    for d in blk::list() {
        let id = d.disk.id();
        let gpt = if d.block == SECTOR as u32 { blk::read_gpt(d.disk) } else { Ok(None) };
        let state = match (&gpt, d.block) {
            (_, b) if b != SECTOR as u32 => String::from("badblock"),
            (Err(e), _) => format!("error:{e}"),
            (Ok(Some(g)), _) if holds_boot(g) => String::from("boot"),
            (Ok(Some(_)), _) => String::from("gpt"),
            (Ok(None), _) => String::from("nogpt"),
        };
        let state = if d.sectors < MIN_SECTORS + 4096 { String::from("small") } else { state };
        s.push_str(&format!("disk={id}|{}|{}|{}|{}|{state}\n", d.disk.kind(), d.name.replace('|', "/"), d.sectors, d.block));
        if let Ok(Some(g)) = &gpt {
            for p in &g.parts {
                s.push_str(&format!("part={id}|{}|{}|{}|{}|{}\n", p.index + 1, p.first, p.last, blk::type_name(p), p.name.replace('|', "/")));
            }
            for (a, n) in blk::free_regions(g, d.block) {
                s.push_str(&format!("free={id}|{a}|{n}\n"));
            }
        }
    }
    s
}

pub fn status() -> String {
    let st = STATUS.lock();
    format!("state={}\nstep={}\npct={}\nmsg={}\n", st.state, st.step, st.pct, st.msg)
}

fn set_step(step: &str, pct: u32) {
    let mut st = STATUS.lock();
    st.step = String::from(step);
    st.pct = pct;
    serial_println!("install: {step} ({pct}%)");
}

/// Start an install (checked again in the install thread).
pub fn start(disk_id: u32, first: u64, sectors: u64, flags: u32) -> Result<(), &'static str> {
    let disk = Disk::from_id(disk_id).ok_or("no such disk")?;
    if BUSY.swap(true, Ordering::AcqRel) {
        return Err("an install is already running");
    }
    if IMAGE_LEN.load(Ordering::Acquire) == 0 {
        BUSY.store(false, Ordering::Release);
        return Err("the loader image is missing (boot from the QuartzOS stick)");
    }
    *JOB.lock() = Some(Job { disk, first, sectors, flags });
    *STATUS.lock() = Status { state: "running", step: String::from("Starting"), pct: 0, msg: String::new() };
    sched::spawn_kernel("install", install_main);
    Ok(())
}

fn install_main() {
    let job = JOB.lock().take();
    let r = match job {
        Some(j) => run(j),
        None => Err(String::from("nothing to install")),
    };
    {
        let mut st = STATUS.lock();
        match r {
            Ok(msg) => {
                st.state = "done";
                st.pct = 100;
                st.step = String::from("Done");
                st.msg = msg;
            }
            Err(e) => {
                serial_println!("install: failed: {e}");
                st.state = "failed";
                st.msg = e;
            }
        }
    }
    BUSY.store(false, Ordering::Release);
}

// --------------------------------------------------------------- helpers

static SEED: AtomicU64 = AtomicU64::new(0);

fn random_u64() -> u64 {
    let mut x = SEED.load(Ordering::Relaxed) ^ unsafe { core::arch::x86_64::_rdtsc() } ^ apic::now_ms().rotate_left(32);
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    SEED.store(x, Ordering::Relaxed);
    x
}

/// A random (version 4) GUID in on-disk byte order.
fn new_guid() -> [u8; 16] {
    let mut g = [0u8; 16];
    g[..8].copy_from_slice(&random_u64().to_le_bytes());
    g[8..].copy_from_slice(&random_u64().to_le_bytes());
    g[7] = (g[7] & 0x0f) | 0x40;
    g[8] = (g[8] & 0x3f) | 0x80;
    g
}

fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn entry(ty: &[u8; 16], uniq: &[u8; 16], first: u64, last: u64, name: &str, esize: usize) -> Vec<u8> {
    let mut e = vec![0u8; esize];
    e[..16].copy_from_slice(ty);
    e[16..32].copy_from_slice(uniq);
    put64(&mut e, 32, first);
    put64(&mut e, 40, last);
    for (k, u) in name.encode_utf16().take(36).enumerate() {
        e[56 + 2 * k..58 + 2 * k].copy_from_slice(&u.to_le_bytes());
    }
    e
}

/// Primary and backup GPT headers for `entries` (header bytes are a
/// template: an existing header, or a fresh one).
fn headers(template: &[u8], entries: &[u8], backup_entries_lba: u64) -> (Vec<u8>, Vec<u8>) {
    let crc = homestore::crc32(entries);
    let mut p = template[..SECTOR].to_vec();
    put32(&mut p, 88, crc);
    put32(&mut p, 16, 0);
    let hs = u32::from_le_bytes(p[12..16].try_into().unwrap()).clamp(92, 512) as usize;
    let c = homestore::crc32(&p[..hs]);
    put32(&mut p, 16, c);
    let mut b = p.clone();
    let (my, alt) = (le64(&p, 24), le64(&p, 32));
    put64(&mut b, 24, alt);
    put64(&mut b, 32, my);
    put64(&mut b, 72, backup_entries_lba);
    put32(&mut b, 16, 0);
    let c = homestore::crc32(&b[..hs]);
    put32(&mut b, 16, c);
    (p, b)
}

// ------------------------------------------------------------------ FAT32

fn fat_name(name: &str, ext: &str) -> [u8; 11] {
    let mut n = [b' '; 11];
    for (i, c) in name.bytes().take(8).enumerate() {
        n[i] = c.to_ascii_uppercase();
    }
    for (i, c) in ext.bytes().take(3).enumerate() {
        n[8 + i] = c.to_ascii_uppercase();
    }
    n
}

fn dirent(out: &mut [u8], name: [u8; 11], attr: u8, cluster: u32, size: u32) {
    let t = rtc::now();
    let date = ((t.year.saturating_sub(1980) as u16) << 9) | ((t.month as u16) << 5) | t.day as u16;
    let time = ((t.hour as u16) << 11) | ((t.min as u16) << 5) | (t.sec as u16 / 2);
    out[..11].copy_from_slice(&name);
    out[11] = attr;
    out[14..16].copy_from_slice(&time.to_le_bytes());
    out[16..18].copy_from_slice(&date.to_le_bytes());
    out[18..20].copy_from_slice(&date.to_le_bytes());
    out[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    out[22..24].copy_from_slice(&time.to_le_bytes());
    out[24..26].copy_from_slice(&date.to_le_bytes());
    out[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    out[28..32].copy_from_slice(&size.to_le_bytes());
}

/// Format `sectors` sectors at `base` as FAT32 holding one file,
/// `\EFI\BOOT\BOOTX64.EFI` = `image`.
fn write_esp(d: Disk, base: u64, sectors: u64, image: &[u8]) -> Result<(), String> {
    let e = |m: &str| String::from(m);
    let (rsvd, spc, nfat) = (32u64, 2u64, 2u64);
    let fatsz = (sectors - rsvd).div_ceil((256 * spc + nfat) / 2);
    let data = rsvd + nfat * fatsz;
    let clusters = (sectors - data) / spc;
    if clusters < 65525 {
        return Err(e("boot partition too small for FAT32"));
    }
    let csize = (spc as usize) * SECTOR;
    let file_clusters = image.len().div_ceil(csize) as u64;
    if 5 + file_clusters > clusters + 2 {
        return Err(e("the loader does not fit the boot partition"));
    }
    let used = 3 + file_clusters; // root, EFI, BOOT, file
    // boot sector
    let mut bs = vec![0u8; SECTOR];
    bs[0..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
    bs[3..11].copy_from_slice(b"MSWIN4.1");
    bs[11..13].copy_from_slice(&512u16.to_le_bytes());
    bs[13] = spc as u8;
    bs[14..16].copy_from_slice(&(rsvd as u16).to_le_bytes());
    bs[16] = nfat as u8;
    bs[21] = 0xf8;
    bs[24..26].copy_from_slice(&63u16.to_le_bytes());
    bs[26..28].copy_from_slice(&255u16.to_le_bytes());
    put32(&mut bs, 28, base as u32);
    put32(&mut bs, 32, sectors as u32);
    put32(&mut bs, 36, fatsz as u32);
    put32(&mut bs, 44, 2); // root cluster
    bs[48..50].copy_from_slice(&1u16.to_le_bytes()); // FSInfo
    bs[50..52].copy_from_slice(&6u16.to_le_bytes()); // backup boot sector
    bs[64] = 0x80;
    bs[66] = 0x29;
    put32(&mut bs, 67, random_u64() as u32);
    bs[71..82].copy_from_slice(b"QUARTZOS   ");
    bs[82..90].copy_from_slice(b"FAT32   ");
    bs[510] = 0x55;
    bs[511] = 0xaa;
    let mut fsinfo = vec![0u8; SECTOR];
    put32(&mut fsinfo, 0, 0x4161_5252);
    put32(&mut fsinfo, 484, 0x6141_7272);
    put32(&mut fsinfo, 488, (clusters - used) as u32);
    put32(&mut fsinfo, 492, (2 + used) as u32);
    put32(&mut fsinfo, 508, 0xaa55_0000);
    let mut reserved = vec![0u8; rsvd as usize * SECTOR];
    reserved[..SECTOR].copy_from_slice(&bs);
    reserved[SECTOR..2 * SECTOR].copy_from_slice(&fsinfo);
    reserved[6 * SECTOR..7 * SECTOR].copy_from_slice(&bs);
    reserved[7 * SECTOR..8 * SECTOR].copy_from_slice(&fsinfo);
    blk::write(d, base, &reserved).map_err(e)?;
    // FAT: media, end marks for the three folders, the file's chain
    let mut fat = vec![0u8; fatsz as usize * SECTOR];
    let set = |fat: &mut [u8], c: u64, v: u32| put32(fat, c as usize * 4, v);
    set(&mut fat, 0, 0x0fff_fff8);
    set(&mut fat, 1, 0x0fff_ffff);
    for c in 2..5 {
        set(&mut fat, c, 0x0fff_ffff);
    }
    for k in 0..file_clusters {
        let c = 5 + k;
        set(&mut fat, c, if k + 1 == file_clusters { 0x0fff_ffff } else { (c + 1) as u32 });
    }
    for n in 0..nfat {
        blk::write(d, base + rsvd + n * fatsz, &fat).map_err(e)?;
    }
    // folders: root (cluster 2), EFI (3), BOOT (4)
    let at = |c: u64| base + data + (c - 2) * spc;
    let mut root = vec![0u8; csize];
    dirent(&mut root[0..32], *b"QUARTZOS   ", 0x08, 0, 0);
    dirent(&mut root[32..64], fat_name("EFI", ""), 0x10, 3, 0);
    blk::write(d, at(2), &root).map_err(e)?;
    let mut efi = vec![0u8; csize];
    dirent(&mut efi[0..32], *b".          ", 0x10, 3, 0);
    dirent(&mut efi[32..64], *b"..         ", 0x10, 0, 0);
    dirent(&mut efi[64..96], fat_name("BOOT", ""), 0x10, 4, 0);
    blk::write(d, at(3), &efi).map_err(e)?;
    let mut bootd = vec![0u8; csize];
    dirent(&mut bootd[0..32], *b".          ", 0x10, 4, 0);
    dirent(&mut bootd[32..64], *b"..         ", 0x10, 3, 0);
    dirent(&mut bootd[64..96], fat_name("BOOTX64", "EFI"), 0x20, 5, image.len() as u32);
    blk::write(d, at(4), &bootd).map_err(e)?;
    // the file, in 4 MiB pieces so the progress bar moves
    let whole = image.len() / SECTOR * SECTOR;
    let piece = 4 * 1024 * 1024;
    let mut off = 0;
    while off < whole {
        let n = (whole - off).min(piece);
        blk::write(d, at(5) + (off / SECTOR) as u64, &image[off..off + n]).map_err(e)?;
        off += n;
        set_step("Copying QuartzOS", 20 + (off * 55 / image.len().max(1)) as u32);
    }
    if whole < image.len() {
        let mut tail = vec![0u8; SECTOR];
        tail[..image.len() - whole].copy_from_slice(&image[whole..]);
        blk::write(d, at(5) + (whole / SECTOR) as u64, &tail).map_err(e)?;
    }
    blk::flush(d).map_err(e)?;
    // check: read the file back and compare
    set_step("Checking the copy", 78);
    let mut off = 0;
    let mut buf = vec![0u8; piece];
    while off < whole {
        let n = (whole - off).min(piece);
        blk::read(d, at(5) + (off / SECTOR) as u64, &mut buf[..n]).map_err(e)?;
        if buf[..n] != image[off..off + n] {
            return Err(format!("the copy on the disk differs from the original (at byte {off})"));
        }
        off += n;
    }
    Ok(())
}

// ------------------------------------------------------------ boot entry

/// EFI_LOAD_OPTION for `\EFI\BOOT\BOOTX64.EFI` on GPT partition `num`.
fn load_option(num: u32, first: u64, sectors: u64, uniq: &[u8; 16]) -> Vec<u8> {
    let mut dp = Vec::new();
    dp.extend_from_slice(&[4, 1, 42, 0]);
    dp.extend_from_slice(&num.to_le_bytes());
    dp.extend_from_slice(&first.to_le_bytes());
    dp.extend_from_slice(&sectors.to_le_bytes());
    dp.extend_from_slice(uniq);
    dp.extend_from_slice(&[2, 2]);
    let path: Vec<u16> = "\\EFI\\BOOT\\BOOTX64.EFI".encode_utf16().chain(core::iter::once(0)).collect();
    let plen = 4 + path.len() * 2;
    dp.extend_from_slice(&[4, 4, plen as u8, (plen >> 8) as u8]);
    for u in &path {
        dp.extend_from_slice(&u.to_le_bytes());
    }
    dp.extend_from_slice(&[0x7f, 0xff, 4, 0]);
    let mut o = Vec::new();
    o.extend_from_slice(&1u32.to_le_bytes()); // LOAD_OPTION_ACTIVE
    o.extend_from_slice(&(dp.len() as u16).to_le_bytes());
    for u in "QuartzOS".encode_utf16().chain(core::iter::once(0)) {
        o.extend_from_slice(&u.to_le_bytes());
    }
    o.extend_from_slice(&dp);
    o
}

fn option_description(o: &[u8]) -> String {
    let units: Vec<u16> = o.get(6..).unwrap_or(&[]).chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    char::decode_utf16(units).map(|c| c.unwrap_or('?')).collect()
}

/// Add (or update) the firmware's "QuartzOS" boot entry.
fn register_boot(num: u32, first: u64, sectors: u64, uniq: &[u8; 16], first_in_order: bool) -> Result<String, String> {
    if !efirt::available() {
        return Err(String::from("the firmware's variable services are not available"));
    }
    let order: Vec<u16> = efirt::get("BootOrder", &efirt::GLOBAL).map(|(d, _)| d.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()).unwrap_or_default();
    // reuse an old QuartzOS entry, else the lowest free number
    let mut slot = None;
    for n in 0..0x100u16 {
        match efirt::get(&format!("Boot{n:04X}"), &efirt::GLOBAL) {
            Some((d, _)) if option_description(&d) == "QuartzOS" => {
                slot = Some(n);
                break;
            }
            None if slot.is_none() && !order.contains(&n) => slot = Some(n),
            _ => {}
        }
    }
    let n = slot.ok_or_else(|| String::from("no free boot entry number"))?;
    let opt = load_option(num, first, sectors, uniq);
    efirt::set(&format!("Boot{n:04X}"), &efirt::GLOBAL, efirt::NV_BS_RT, &opt).map_err(|st| format!("the firmware refused the boot entry (status {st:#x})"))?;
    let mut new: Vec<u16> = order.iter().copied().filter(|&x| x != n).collect();
    if first_in_order {
        new.insert(0, n);
    } else {
        new.push(n);
    }
    let bytes: Vec<u8> = new.iter().flat_map(|x| x.to_le_bytes()).collect();
    efirt::set("BootOrder", &efirt::GLOBAL, efirt::NV_BS_RT, &bytes).map_err(|st| format!("the firmware refused the boot order (status {st:#x})"))?;
    // read it back
    let ok = efirt::get(&format!("Boot{n:04X}"), &efirt::GLOBAL).is_some_and(|(d, _)| d == opt);
    serial_println!("install: firmware entry Boot{n:04X} {}, boot order {:04X?}", if ok { "written" } else { "NOT readable back" }, new);
    if !ok {
        return Err(String::from("the boot entry did not stick"));
    }
    Ok(format!("Boot{n:04X}"))
}

// ------------------------------------------------------------------ install

fn run(j: Job) -> Result<String, String> {
    let e = |m: &str| String::from(m);
    let info = blk::info(j.disk).ok_or_else(|| e("the disk is gone"))?;
    if info.block != SECTOR as u32 {
        return Err(e("only disks with 512-byte sectors are supported"));
    }
    let image = unsafe { core::slice::from_raw_parts(vmm::phys_to_virt(IMAGE.load(Ordering::Acquire)) as *const u8, IMAGE_LEN.load(Ordering::Acquire) as usize) };
    set_step("Reading the partition table", 3);
    let erase = j.flags & F_ERASE != 0;
    let existing = blk::read_gpt(j.disk).map_err(e)?;
    if let Some(g) = &existing {
        if holds_boot(g) {
            return Err(e("this disk holds the system that is running now"));
        }
    }
    let total = info.sectors;
    // the table we will write
    let (template, mut entries, entries_lba, esize, backup_entries_lba, region) = if erase {
        let mut h = vec![0u8; SECTOR];
        h[..8].copy_from_slice(b"EFI PART");
        put32(&mut h, 8, 0x0001_0000);
        put32(&mut h, 12, 92);
        put64(&mut h, 24, 1);
        put64(&mut h, 32, total - 1);
        put64(&mut h, 40, 34);
        put64(&mut h, 48, total - 34);
        h[56..72].copy_from_slice(&new_guid());
        put64(&mut h, 72, 2);
        put32(&mut h, 80, 128);
        put32(&mut h, 84, 128);
        let last = total - 34;
        let first = 2048;
        let room = (last + 1 - first) / 2048 * 2048;
        let want = if j.sectors == 0 { room } else { j.sectors.min(room) };
        (h, vec![0u8; 128 * 128], 2, 128, total - 33, (first, want / 2048 * 2048))
    } else {
        let g = existing.as_ref().ok_or_else(|| e("the disk has no GPT partition table; choose Erase"))?;
        let free = blk::free_regions(g, info.block);
        let inside = free.iter().any(|&(a, n)| j.first >= a && j.first + j.sectors <= a + n);
        if !inside {
            return Err(e("that space is not free"));
        }
        // keep the backup table where it is
        let mut bh = vec![0u8; SECTOR];
        blk::read(j.disk, g.backup_lba, &mut bh).map_err(e)?;
        let bel = if &bh[..8] == b"EFI PART" { le64(&bh, 72) } else { g.backup_lba - ((g.count * g.esize).div_ceil(SECTOR) as u64) };
        (g.header.clone(), g.entries.clone(), g.entries_lba, g.esize, bel, (j.first, j.sectors))
    };
    let (first, sectors) = if erase { region } else { (region.0, region.1 / 2048 * 2048) };
    if sectors < MIN_SECTORS {
        return Err(format!("QuartzOS needs at least {} MiB", MIN_SECTORS * 512 / (1024 * 1024)));
    }
    // two free entry slots
    let count = entries.len() / esize;
    let free_slots: Vec<usize> = (0..count).filter(|&k| entries[k * esize..k * esize + 16].iter().all(|&b| b == 0)).take(2).collect();
    if free_slots.len() < 2 {
        return Err(e("the partition table is full"));
    }
    let esp = (first, first + ESP_SECTORS - 1);
    let home = (esp.1 + 1, first + sectors - 1);
    let esp_guid = new_guid();
    let home_guid = new_guid();
    // 1. contents
    set_step("Making the boot partition", 10);
    write_esp(j.disk, esp.0, ESP_SECTORS, image)?;
    set_step("Making your home partition", 82);
    homestore::prepare(j.disk, home.0, home.1 - home.0 + 1, j.flags & F_FILES != 0).map_err(e)?;
    // 2. partition table (primary, then backup)
    set_step("Writing the partition table", 88);
    let ea = entry(&blk::ESP_TYPE, &esp_guid, esp.0, esp.1, "QuartzOS", esize);
    let eb = entry(&homestore::HOME_TYPE, &home_guid, home.0, home.1, "QuartzOS home", esize);
    entries[free_slots[0] * esize..free_slots[0] * esize + esize].copy_from_slice(&ea);
    entries[free_slots[1] * esize..free_slots[1] * esize + esize].copy_from_slice(&eb);
    let mut padded = entries.clone();
    padded.resize(entries.len().div_ceil(SECTOR) * SECTOR, 0);
    let (ph, bh) = headers(&template, &entries, backup_entries_lba);
    if erase {
        let mut mbr = vec![0u8; SECTOR];
        let n = (total - 1).min(0xffff_ffff) as u32;
        mbr[446..462].copy_from_slice(&[0, 0, 2, 0, 0xee, 0xff, 0xff, 0xff, 1, 0, 0, 0, n as u8, (n >> 8) as u8, (n >> 16) as u8, (n >> 24) as u8]);
        mbr[510] = 0x55;
        mbr[511] = 0xaa;
        blk::write(j.disk, 0, &mbr).map_err(e)?;
    }
    blk::write(j.disk, entries_lba, &padded).map_err(e)?;
    blk::write(j.disk, 1, &ph).map_err(e)?;
    blk::write(j.disk, backup_entries_lba, &padded).map_err(e)?;
    blk::write(j.disk, le64(&bh, 24), &bh).map_err(e)?;
    blk::flush(j.disk).map_err(e)?;
    match blk::read_gpt(j.disk) {
        Ok(Some(g)) if g.parts.iter().any(|p| p.uniq == esp_guid) => {}
        _ => return Err(e("the new partition table did not read back correctly")),
    }
    // 3. firmware boot entry
    set_step("Adding QuartzOS to the boot menu", 94);
    let entry = register_boot(free_slots[0] as u32 + 1, esp.0, ESP_SECTORS, &esp_guid, j.flags & F_DEFAULT != 0);
    let t = sectors * 512 * 10 / (1024 * 1024 * 1024);
    let size = format!("{}.{} GB", t / 10, t % 10);
    Ok(match entry {
        Ok(n) => format!("Installed on {} ({size}). Boot entry {n}.", info.name),
        Err(m) => format!("Installed on {} ({size}), but {m}. Pick the disk in the firmware's boot menu (F12).", info.name),
    })
}
