//! Keeps `home/` on a data disk: crash-safe snapshots in two slots.
//!
//! The data disk is either a whole SATA disk, or a partition of a USB disk
//! with the QuartzOS home partition type ([`HOME_TYPE`], made by
//! `scripts/make-usb.ps1` next to the boot partition on the stick).
//!
//! Layout (512-byte sectors, from the start of that disk or partition):
//!
//! | sectors | contents |
//! |---------|----------|
//! | 0 | superblock: `QUARTZHS`, version 1, slot size in sectors, CRC32 |
//! | 8 .. 8+S | slot A: header sector, then the snapshot payload |
//! | 8+S .. 8+2S | slot B |
//!
//! A slot header holds `QHSNAP01`, a generation number, the payload length
//! and the payload's CRC32, and its own CRC32. A save writes the payload to
//! the slot holding the *older* snapshot, flushes the drive cache, then
//! writes that slot's header with the next generation and flushes again.
//! The header is one sector, so it is written atomically: a crash at any
//! point leaves at least one complete, checksummed snapshot, and boot picks
//! the newest valid one.
//!
//! What is written to: a SATA disk that already carries this superblock or
//! whose first 8 sectors are all zero (a new, empty disk); or a USB
//! partition of the QuartzOS home type (that type is the permission: it is
//! formatted if it has no superblock yet). Anything else (other disks,
//! other partitions, the boot partition) is never written.
//!
//! Saving rewrites the whole tree (at most 64 MiB), which is simple and safe
//! for the small amounts of data `home/` holds today; a real on-disk
//! filesystem replaces this with Phase 9.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::blk::{self, Disk};
use crate::{ahci, memfs, sched, serial_println, usbstore};

const SB_MAGIC: &[u8; 8] = b"QUARTZHS";
const SNAP_MAGIC: &[u8; 8] = b"QHSNAP01";
const VERSION: u32 = 1;
const SLOT0: u64 = 8;
const SECTOR: usize = ahci::SECTOR;
/// Largest slot: the memfs limit plus metadata headroom.
/// Slot size limit. Fixed (64 MiB of files + 8 MiB): it decides where slot B
/// sits on the disk, so changing it would hide existing saves.
const MAX_SLOT_SECTORS: u64 = ((64 * 1024 * 1024 + 8 * 1024 * 1024) / SECTOR) as u64;
/// Smallest usable disk.
const MIN_SECTORS: u64 = 4096; // 2 MiB

/// GPT partition type of a QuartzOS home partition,
/// 51A27205-3D0A-4F2E-9C62-0E5B7A1D4C33, in its on-disk byte order.
pub const HOME_TYPE: [u8; 16] = [0x05, 0x72, 0xa2, 0x51, 0x0a, 0x3d, 0x2e, 0x4f, 0x9c, 0x62, 0x0e, 0x5b, 0x7a, 0x1d, 0x4c, 0x33];

/// Where the snapshots live: `sectors` sectors of `disk` from `base` on.
#[derive(Clone, Copy)]
struct Dev {
    disk: Disk,
    base: u64,
    sectors: u64,
}

fn dev_read(d: Dev, lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    if lba + (buf.len() / SECTOR) as u64 > d.sectors {
        return Err("outside the home partition");
    }
    blk::read(d.disk, d.base + lba, buf)
}

fn dev_write(d: Dev, lba: u64, buf: &[u8]) -> Result<(), &'static str> {
    if lba + (buf.len() / SECTOR) as u64 > d.sectors {
        return Err("outside the home partition");
    }
    blk::write(d.disk, d.base + lba, buf)
}

fn dev_flush(d: Dev) -> Result<(), &'static str> {
    blk::flush(d.disk)
}

struct Store {
    dev: Dev,
    slot_sectors: u64,
    /// Generation of the newest snapshot on disk, and its slot.
    gen: u64,
    slot: usize,
}

static STORE: spin::Mutex<Option<Store>> = spin::Mutex::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static SAVES: AtomicU64 = AtomicU64::new(0);
/// Where home/ is kept, for Settings and About.
static WHERE: spin::Mutex<String> = spin::Mutex::new(String::new());

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn seal(sector: &mut [u8]) {
    let c = crc32(&sector[..508]);
    sector[508..512].copy_from_slice(&c.to_le_bytes());
}

fn sealed(sector: &[u8]) -> bool {
    crc32(&sector[..508]) == le32(sector, 508)
}

fn slot_lba(st: &Store, slot: usize) -> u64 {
    SLOT0 + slot as u64 * st.slot_sectors
}

/// Read and verify one slot: Some((generation, payload)).
fn read_slot(dev: Dev, lba: u64, slot_sectors: u64) -> Option<(u64, Vec<u8>)> {
    let mut h = vec![0u8; SECTOR];
    dev_read(dev, lba, &mut h).ok()?;
    if &h[..8] != SNAP_MAGIC || !sealed(&h) {
        return None;
    }
    let gen = le64(&h, 8);
    let len = le64(&h, 16) as usize;
    let crc = le32(&h, 24);
    if len as u64 > (slot_sectors - 1) * SECTOR as u64 {
        return None;
    }
    let mut payload = vec![0u8; len.div_ceil(SECTOR) * SECTOR];
    if !payload.is_empty() {
        dev_read(dev, lba + 1, &mut payload).ok()?;
    }
    payload.truncate(len);
    (crc32(&payload) == crc).then_some((gen, payload))
}

/// A valid superblock's slot size, if `sb` is one that fits `sectors`.
fn superblock(sb: &[u8], sectors: u64) -> Option<u64> {
    if &sb[..8] != SB_MAGIC || !sealed(&sb[..SECTOR]) || le32(sb, 8) != VERSION {
        return None;
    }
    let slot = le64(sb, 16);
    (slot >= 2 && SLOT0 + 2 * slot <= sectors).then_some(slot)
}

/// Write a fresh superblock (an empty store).
fn format(dev: Dev, sectors: u64) -> Result<u64, &'static str> {
    let slot = ((sectors - SLOT0) / 2).min(MAX_SLOT_SECTORS);
    let mut sb = vec![0u8; SECTOR * 8];
    sb[..8].copy_from_slice(SB_MAGIC);
    sb[8..12].copy_from_slice(&VERSION.to_le_bytes());
    sb[16..24].copy_from_slice(&slot.to_le_bytes());
    seal(&mut sb[..SECTOR]);
    // the two slot headers too, so stale bytes never look like a snapshot
    dev_write(dev, 0, &sb)?;
    let zero = vec![0u8; SECTOR];
    dev_write(dev, SLOT0, &zero)?;
    dev_write(dev, SLOT0 + slot, &zero)?;
    dev_flush(dev)?;
    Ok(slot)
}

/// Load the newest snapshot from a store and make it the live one.
fn open(dev: Dev, slot_sectors: u64, fresh: bool, name: &str) {
    let (gen, slot) = if fresh {
        memfs::set_welcome(memfs::WELCOME_DISK);
        (0, 1)
    } else {
        let a = read_slot(dev, SLOT0, slot_sectors);
        let b = read_slot(dev, SLOT0 + slot_sectors, slot_sectors);
        let pick = match (&a, &b) {
            (Some(x), Some(y)) => Some(if x.0 >= y.0 { (0, x) } else { (1, y) }),
            (Some(x), None) => Some((0, x)),
            (None, Some(y)) => Some((1, y)),
            (None, None) => None,
        };
        match pick {
            Some((slot, (gen, payload))) => match memfs::restore(payload) {
                Ok((nd, nf)) => {
                    serial_println!("home: {name}: loaded snapshot {gen} (slot {}): {nd} folders, {nf} files, {} bytes", if slot == 0 { 'A' } else { 'B' }, payload.len());
                    (*gen, slot)
                }
                Err(e) => {
                    serial_println!("home: {name}: snapshot {gen} unreadable ({e}); starting fresh");
                    (*gen, slot)
                }
            },
            None => {
                serial_println!("home: {name}: no valid snapshot yet");
                memfs::set_welcome(memfs::WELCOME_DISK);
                (0, 1)
            }
        }
    };
    *WHERE.lock() = String::from(name);
    *STORE.lock() = Some(Store { dev, slot_sectors, gen, slot });
    ACTIVE.store(true, Ordering::Release);
    if fresh {
        save_now();
    }
}

/// The QuartzOS home partitions of internal disks: (disk, first, sectors,
/// is it on the disk we booted from).
fn internal_home_partitions() -> Vec<(Disk, u64, u64, bool)> {
    let boot = crate::install::boot_guid();
    let mut out = Vec::new();
    for d in blk::list() {
        if matches!(d.disk, Disk::Usb(_)) || d.block != SECTOR as u32 {
            continue;
        }
        let Ok(Some(g)) = blk::read_gpt(d.disk) else { continue };
        let ours = boot != [0; 16] && g.parts.iter().any(|p| p.uniq == boot);
        for p in g.parts.iter().filter(|p| p.ty == HOME_TYPE) {
            out.push((d.disk, p.first, p.last - p.first + 1, ours));
        }
    }
    out.sort_by_key(|x| !x.3);
    out
}

/// Open (formatting if needed) a home partition; false if unusable.
fn use_partition(dev: Dev, name: &str) -> bool {
    let mut sb = vec![0u8; SECTOR * 8];
    if dev.sectors < MIN_SECTORS || dev_read(dev, 0, &mut sb).is_err() {
        return false;
    }
    let (slot, fresh) = match superblock(&sb, dev.sectors) {
        Some(slot) => (slot, false),
        None => match format(dev, dev.sectors) {
            Ok(s) => {
                serial_println!("home: {name}: formatted ({} MiB per snapshot slot)", s * SECTOR as u64 / (1024 * 1024));
                (s, true)
            }
            Err(e) => {
                serial_println!("home: {name}: could not format: {e}");
                return false;
            }
        },
    };
    open(dev, slot, fresh, name);
    true
}

/// Prepare a new home partition for an installed system: format it and,
/// if `with_files`, put the current home/ in it as the first snapshot.
pub fn prepare(disk: Disk, base: u64, sectors: u64, with_files: bool) -> Result<(), &'static str> {
    let dev = Dev { disk, base, sectors };
    let slot = format(dev, sectors)?;
    if !with_files {
        return Ok(());
    }
    let (payload, _) = memfs::snapshot();
    if payload.len() as u64 > (slot - 1) * SECTOR as u64 {
        return Err("home/ does not fit the new partition");
    }
    let mut body = payload.clone();
    body.resize(payload.len().div_ceil(SECTOR) * SECTOR, 0);
    let mut h = vec![0u8; SECTOR];
    h[..8].copy_from_slice(SNAP_MAGIC);
    h[8..16].copy_from_slice(&1u64.to_le_bytes());
    h[16..24].copy_from_slice(&(payload.len() as u64).to_le_bytes());
    h[24..28].copy_from_slice(&crc32(&payload).to_le_bytes());
    seal(&mut h);
    if !body.is_empty() {
        dev_write(dev, SLOT0 + 1, &body)?;
    }
    dev_write(dev, SLOT0, &h)?;
    dev_flush(dev)
}

/// Find or prepare a data disk and load the newest snapshot (boot).
pub fn init() {
    // an installed system: the home partition on the disk we booted from
    if !crate::install::live() {
        for (disk, base, sectors, _) in internal_home_partitions() {
            let name = alloc::format!("{} ({} home partition)", blk::info(disk).map(|i| i.name).unwrap_or_default(), disk.kind());
            if use_partition(Dev { disk, base, sectors }, &name) {
                return;
            }
        }
    }
    let disks = ahci::disks();
    let mut chosen: Option<(usize, u64, bool)> = None; // disk, slot sectors, fresh
    for d in &disks {
        let mut sb = vec![0u8; SECTOR * 8];
        if ahci::read(d.index, 0, &mut sb).is_err() {
            continue;
        }
        if &sb[..8] == SB_MAGIC {
            match superblock(&sb, d.sectors) {
                Some(slot) => {
                    chosen = Some((d.index, slot, false));
                    break;
                }
                None => {
                    serial_println!("home: {}: superblock with an impossible layout, ignored", d.name);
                    continue;
                }
            }
        }
        if sb.iter().all(|&b| b == 0) && d.sectors >= MIN_SECTORS && chosen.is_none() {
            chosen = Some((d.index, 0, true));
        } else if !sb.iter().all(|&b| b == 0) {
            serial_println!("home: {}: has other data (not ours), left alone", d.name);
        }
    }
    let Some((disk, mut slot_sectors, fresh)) = chosen else {
        serial_println!("home: no SATA data disk; looking at USB disks once they are up");
        return;
    };
    let d = disks.iter().find(|d| d.index == disk).unwrap();
    let name = d.name.clone();
    let dev = Dev { disk: Disk::Ahci(disk), base: 0, sectors: d.sectors };
    if fresh {
        match format(dev, d.sectors) {
            Ok(s) => {
                slot_sectors = s;
                serial_println!("home: {name}: formatted ({} MiB per snapshot slot)", s * SECTOR as u64 / (1024 * 1024));
            }
            Err(e) => {
                serial_println!("home: {name}: could not write the superblock: {e}");
                return;
            }
        }
    }
    open(dev, slot_sectors, fresh, &name);
}

/// The QuartzOS home partition of USB disk `id`: (first LBA, sectors).
fn find_home_partition(id: u32) -> Option<(u64, u64)> {
    let info = usbstore::info(id)?;
    if info.block != SECTOR as u32 {
        serial_println!("home: USB disk {id}: {}-byte blocks are not supported", info.block);
        return None;
    }
    let mut hdr = vec![0u8; SECTOR];
    usbstore::read(id, 1, &mut hdr).ok()?;
    if &hdr[..8] != b"EFI PART" {
        return None; // not GPT
    }
    let entries_lba = le64(&hdr, 72);
    let count = le32(&hdr, 80).min(256) as usize;
    let size = le32(&hdr, 84) as usize;
    if !(128..=512).contains(&size) || count == 0 {
        return None;
    }
    let bytes = (count * size).div_ceil(SECTOR) * SECTOR;
    let mut ents = vec![0u8; bytes];
    usbstore::read(id, entries_lba, &mut ents).ok()?;
    for k in 0..count {
        let e = &ents[k * size..k * size + size];
        if e[..16] == HOME_TYPE {
            let (first, last) = (le64(e, 32), le64(e, 40));
            if last >= first && last < info.blocks {
                return Some((first, last - first + 1));
            }
        }
    }
    None
}

/// Thread started when the first USB disk appears: if no SATA disk holds
/// home/, use a QuartzOS home partition on a USB disk, then keep saving.
pub fn usb_main() {
    if active() {
        return;
    }
    // give other sticks a moment to show up too
    sched::sleep_ms(300);
    for d in usbstore::disks() {
        let Some((base, sectors)) = find_home_partition(d.id) else {
            serial_println!("home: USB disk {} ({}): no QuartzOS home partition", d.id, d.name);
            continue;
        };
        if sectors < MIN_SECTORS {
            continue;
        }
        let dev = Dev { disk: Disk::Usb(d.id), base, sectors };
        let name = alloc::format!("{} (USB, {} MiB partition)", d.name, sectors * SECTOR as u64 / (1024 * 1024));
        let mut sb = vec![0u8; SECTOR * 8];
        if dev_read(dev, 0, &mut sb).is_err() {
            continue;
        }
        let (slot, fresh) = match superblock(&sb, sectors) {
            Some(slot) => (slot, false),
            None => match format(dev, sectors) {
                Ok(s) => {
                    serial_println!("home: {name}: formatted ({} MiB per snapshot slot)", s * SECTOR as u64 / (1024 * 1024));
                    (s, true)
                }
                Err(e) => {
                    serial_println!("home: {name}: could not format: {e}");
                    continue;
                }
            },
        };
        // anything written to home/ before the stick was ready is kept if
        // the stick has no snapshot yet; otherwise the stick's copy wins
        open(dev, slot, fresh, &name);
        memfs::note_restored();
        crate::inputlog::notice("Your files are saved", "home/ is kept on the USB stick now");
        sync_main();
        return;
    }
}

/// Is `home/` backed by a disk?
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Where home/ is kept ("" when only in memory).
pub fn location() -> String {
    WHERE.lock().clone()
}

/// Number of snapshots written this boot.
pub fn saves() -> u64 {
    SAVES.load(Ordering::Relaxed)
}

/// Write a snapshot of `home/` now. Returns the change counter it covers.
pub fn save_now() -> Option<u64> {
    let mut guard = STORE.lock();
    let st = guard.as_mut()?;
    let (payload, covered) = memfs::snapshot();
    if payload.len() as u64 > (st.slot_sectors - 1) * SECTOR as u64 {
        serial_println!("home: snapshot of {} bytes does not fit the slot; not saved", payload.len());
        return None;
    }
    let target = 1 - st.slot;
    let lba = slot_lba(st, target);
    let mut body = payload.clone();
    body.resize(payload.len().div_ceil(SECTOR) * SECTOR, 0);
    let mut h = vec![0u8; SECTOR];
    h[..8].copy_from_slice(SNAP_MAGIC);
    h[8..16].copy_from_slice(&(st.gen + 1).to_le_bytes());
    h[16..24].copy_from_slice(&(payload.len() as u64).to_le_bytes());
    h[24..28].copy_from_slice(&crc32(&payload).to_le_bytes());
    seal(&mut h);
    let t0 = crate::apic::now_ms();
    let dev = st.dev;
    let r = (|| {
        if !body.is_empty() {
            dev_write(dev, lba + 1, &body)?;
        }
        dev_flush(dev)?;
        dev_write(dev, lba, &h)?;
        dev_flush(dev)
    })();
    match r {
        Ok(()) => {
            st.gen += 1;
            st.slot = target;
            SAVES.fetch_add(1, Ordering::Relaxed);
            serial_println!(
                "home: saved snapshot {} (slot {}, {} bytes, {} ms)",
                st.gen,
                if target == 0 { 'A' } else { 'B' },
                payload.len(),
                crate::apic::now_ms() - t0
            );
            Some(covered)
        }
        Err(e) => {
            serial_println!("home: save failed: {e}");
            None
        }
    }
}

/// Background thread: save shortly after changes stop (0.8 s of quiet), and
/// at least every 5 s while changes keep coming.
pub fn sync_main() {
    let mut saved = memfs::changes().0;
    let mut pending_since: Option<u64> = None;
    loop {
        sched::sleep_ms(250);
        let (ch, last) = memfs::changes();
        if ch == saved {
            pending_since = None;
            continue;
        }
        let now = crate::apic::now_ms();
        let since = *pending_since.get_or_insert(now);
        if now.saturating_sub(last) >= 800 || now.saturating_sub(since) >= 5000 {
            if let Some(c) = save_now() {
                saved = c;
                pending_since = None;
            } else {
                // retry later; don't spin on a failing disk
                sched::sleep_ms(2000);
            }
        }
    }
}
