//! Keeps `home/` on a data disk: crash-safe snapshots in two slots.
//!
//! Disk layout (512-byte sectors):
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
//! Only a disk that already carries this superblock, or whose first 8
//! sectors are all zero (a new, empty disk), is ever written: a disk with a
//! partition table or anything else on it is left alone.
//!
//! Saving rewrites the whole tree (at most 64 MiB), which is simple and safe
//! for the small amounts of data `home/` holds today; a real on-disk
//! filesystem replaces this with Phase 9.

use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::{ahci, memfs, sched, serial_println};

const SB_MAGIC: &[u8; 8] = b"QUARTZHS";
const SNAP_MAGIC: &[u8; 8] = b"QHSNAP01";
const VERSION: u32 = 1;
const SLOT0: u64 = 8;
const SECTOR: usize = ahci::SECTOR;
/// Largest slot: the memfs limit plus metadata headroom.
const MAX_SLOT_SECTORS: u64 = ((memfs::MAX_TOTAL + 8 * 1024 * 1024) / SECTOR) as u64;
/// Smallest usable disk.
const MIN_SECTORS: u64 = 4096; // 2 MiB

struct Store {
    disk: usize,
    slot_sectors: u64,
    /// Generation of the newest snapshot on disk, and its slot.
    gen: u64,
    slot: usize,
}

static STORE: spin::Mutex<Option<Store>> = spin::Mutex::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static SAVES: AtomicU64 = AtomicU64::new(0);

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
fn read_slot(disk: usize, lba: u64, slot_sectors: u64) -> Option<(u64, Vec<u8>)> {
    let mut h = vec![0u8; SECTOR];
    ahci::read(disk, lba, &mut h).ok()?;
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
        ahci::read(disk, lba + 1, &mut payload).ok()?;
    }
    payload.truncate(len);
    (crc32(&payload) == crc).then_some((gen, payload))
}

/// Find or prepare the data disk and load the newest snapshot into memfs.
pub fn init() {
    let disks = ahci::disks();
    let mut chosen: Option<(usize, u64, bool)> = None; // disk, slot sectors, fresh
    for d in &disks {
        let mut sb = vec![0u8; SECTOR * 8];
        if ahci::read(d.index, 0, &mut sb).is_err() {
            continue;
        }
        if &sb[..8] == SB_MAGIC && sealed(&sb[..SECTOR]) && le32(&sb, 8) == VERSION {
            let slot = le64(&sb, 16);
            if slot >= 2 && SLOT0 + 2 * slot <= d.sectors {
                chosen = Some((d.index, slot, false));
                break;
            }
            serial_println!("home: {}: superblock with an impossible layout, ignored", d.name);
            continue;
        }
        if sb.iter().all(|&b| b == 0) && d.sectors >= MIN_SECTORS && chosen.is_none() {
            let slot = ((d.sectors - SLOT0) / 2).min(MAX_SLOT_SECTORS);
            chosen = Some((d.index, slot, true));
        } else if !sb.iter().all(|&b| b == 0) {
            serial_println!("home: {}: has other data (not ours), left alone", d.name);
        }
    }
    let Some((disk, slot_sectors, fresh)) = chosen else {
        serial_println!("home: no data disk; home/ lives in memory until reboot");
        return;
    };
    let name = disks.iter().find(|d| d.index == disk).map(|d| d.name.clone()).unwrap_or_default();

    if fresh {
        let mut sb = vec![0u8; SECTOR];
        sb[..8].copy_from_slice(SB_MAGIC);
        sb[8..12].copy_from_slice(&VERSION.to_le_bytes());
        sb[16..24].copy_from_slice(&slot_sectors.to_le_bytes());
        seal(&mut sb);
        if let Err(e) = ahci::write(disk, 0, &sb).and_then(|_| ahci::flush(disk)) {
            serial_println!("home: {name}: could not write the superblock: {e}");
            return;
        }
        serial_println!("home: {name}: formatted ({} MiB per snapshot slot)", slot_sectors * SECTOR as u64 / (1024 * 1024));
        memfs::set_welcome(memfs::WELCOME_DISK);
        *STORE.lock() = Some(Store { disk, slot_sectors, gen: 0, slot: 1 });
        ACTIVE.store(true, Ordering::Release);
        save_now();
        return;
    }

    let a = read_slot(disk, SLOT0, slot_sectors);
    let b = read_slot(disk, SLOT0 + slot_sectors, slot_sectors);
    let pick = match (&a, &b) {
        (Some(x), Some(y)) => Some(if x.0 >= y.0 { (0, x) } else { (1, y) }),
        (Some(x), None) => Some((0, x)),
        (None, Some(y)) => Some((1, y)),
        (None, None) => None,
    };
    let (gen, slot) = match pick {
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
    };
    *STORE.lock() = Some(Store { disk, slot_sectors, gen, slot });
    ACTIVE.store(true, Ordering::Release);
}

/// Is `home/` backed by a disk?
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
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
    let r = (|| {
        if !body.is_empty() {
            ahci::write(st.disk, lba + 1, &body)?;
        }
        ahci::flush(st.disk)?;
        ahci::write(st.disk, lba, &h)?;
        ahci::flush(st.disk)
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
