//! USB mass-storage disks as block devices for the rest of the kernel.
//!
//! The `usb` thread owns every xHCI controller, so it is the only one that
//! may talk to a USB stick. Other threads (the home store) call [`read`],
//! [`write`] and [`flush`] here: each call queues requests of at most
//! [`MAX_BYTES`] and sleeps until the `usb` thread has run them
//! (`xhci::Xhci::msc_service`, every few milliseconds).

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::sync::IrqMutex;
use crate::{apic, sched};

/// Largest single SCSI READ/WRITE the driver issues (120 KiB, what most
/// sticks accept).
pub const MAX_BYTES: usize = 120 * 1024;

#[derive(Clone)]
pub struct Info {
    pub id: u32,
    pub name: String,
    pub blocks: u64,
    pub block: u32,
}

pub const OP_READ: u8 = 0;
pub const OP_WRITE: u8 = 1;
pub const OP_FLUSH: u8 = 2;

pub struct Req {
    pub id: u32,
    pub lba: u64,
    pub count: u32,
    pub op: u8,
    pub data: Vec<u8>,
    pub result: Option<Result<(), &'static str>>,
}

pub type Slot = Arc<IrqMutex<Req>>;

static DISKS: IrqMutex<Vec<Info>> = IrqMutex::new(Vec::new());
static QUEUE: IrqMutex<VecDeque<Slot>> = IrqMutex::new(VecDeque::new());
static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static HOME_STARTED: AtomicBool = AtomicBool::new(false);

/// A new disk (called by the `usb` thread). Starts the thread that looks
/// for a QuartzOS home partition on it.
pub fn add(name: String, blocks: u64, block: u32) -> u32 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    DISKS.lock().push(Info { id, name, blocks, block });
    if !HOME_STARTED.swap(true, Ordering::AcqRel) {
        sched::spawn_kernel("homeusb", crate::homestore::usb_main);
    }
    id
}

/// The disk was unplugged: fail whatever still waits for it.
pub fn remove(id: u32) {
    DISKS.lock().retain(|d| d.id != id);
    let mut q = QUEUE.lock();
    q.retain(|s| {
        let mut r = s.lock();
        if r.id == id {
            r.result = Some(Err("the USB disk was removed"));
            false
        } else {
            true
        }
    });
}

pub fn disks() -> Vec<Info> {
    DISKS.lock().clone()
}

pub fn info(id: u32) -> Option<Info> {
    DISKS.lock().iter().find(|d| d.id == id).cloned()
}

/// Next request for disk `id` (the `usb` thread calls this).
pub fn take(id: u32) -> Option<Slot> {
    let mut q = QUEUE.lock();
    let pos = q.iter().position(|s| s.lock().id == id)?;
    q.remove(pos)
}

pub fn finish(s: &Slot, r: Result<(), &'static str>) {
    s.lock().result = Some(r);
}

fn submit(id: u32, lba: u64, count: u32, op: u8, data: Vec<u8>) -> Result<Vec<u8>, &'static str> {
    let slot: Slot = Arc::new(IrqMutex::new(Req { id, lba, count, op, data, result: None }));
    QUEUE.lock().push_back(slot.clone());
    let t0 = apic::now_ms();
    loop {
        {
            let mut r = slot.lock();
            if let Some(res) = r.result.take() {
                return res.map(|_| core::mem::take(&mut r.data));
            }
        }
        if apic::now_ms().saturating_sub(t0) > 20_000 {
            QUEUE.lock().retain(|s| !Arc::ptr_eq(s, &slot));
            return Err("the USB disk did not answer");
        }
        sched::sleep_ms(1);
    }
}

fn block_of(id: u32) -> Result<(u32, u64), &'static str> {
    let d = info(id).ok_or("no such USB disk")?;
    Ok((d.block.max(1), d.blocks))
}

/// Read `buf.len()` bytes (whole blocks) from block `lba` on.
pub fn read(id: u32, lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    let (bs, blocks) = block_of(id)?;
    if buf.len() % bs as usize != 0 {
        return Err("length is not a whole number of blocks");
    }
    if lba + (buf.len() / bs as usize) as u64 > blocks {
        return Err("read past the end of the disk");
    }
    let per = MAX_BYTES / bs as usize * bs as usize;
    for (k, chunk) in buf.chunks_mut(per).enumerate() {
        let at = lba + (k * per / bs as usize) as u64;
        let n = (chunk.len() / bs as usize) as u32;
        let data = submit(id, at, n, OP_READ, Vec::new())?;
        if data.len() < chunk.len() {
            return Err("short read");
        }
        chunk.copy_from_slice(&data[..chunk.len()]);
    }
    Ok(())
}

/// Write `buf` (whole blocks) from block `lba` on.
pub fn write(id: u32, lba: u64, buf: &[u8]) -> Result<(), &'static str> {
    let (bs, blocks) = block_of(id)?;
    if buf.len() % bs as usize != 0 {
        return Err("length is not a whole number of blocks");
    }
    if lba + (buf.len() / bs as usize) as u64 > blocks {
        return Err("write past the end of the disk");
    }
    let per = MAX_BYTES / bs as usize * bs as usize;
    for (k, chunk) in buf.chunks(per).enumerate() {
        let at = lba + (k * per / bs as usize) as u64;
        let n = (chunk.len() / bs as usize) as u32;
        submit(id, at, n, OP_WRITE, chunk.to_vec())?;
    }
    Ok(())
}

/// Ask the disk to commit its write cache.
pub fn flush(id: u32) -> Result<(), &'static str> {
    submit(id, 0, 0, OP_FLUSH, vec![]).map(|_| ())
}
