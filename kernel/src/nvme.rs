//! NVMe SSD driver (polled): admin queue, one I/O queue pair, namespace 1.
//!
//! Enough to read the partition table, install QuartzOS next to another
//! system, and keep `home/` on an NVMe partition. Commands complete by
//! polling the completion queue's phase bit; no interrupts. Each disk has a
//! 128 KiB bounce buffer described by a PRP list, so callers can pass any
//! buffer.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering};

use crate::{apic, pci, pmm, serial_println, vmm};

const QSIZE: u16 = 64;
/// Bounce buffer pages per disk (one I/O at most this big).
const BUF_PAGES: usize = 32;

fn rd32(a: u64) -> u32 {
    unsafe { core::ptr::read_volatile(a as *const u32) }
}
fn wr32(a: u64, v: u32) {
    unsafe { core::ptr::write_volatile(a as *mut u32, v) }
}
fn rd64(a: u64) -> u64 {
    rd32(a) as u64 | (rd32(a + 4) as u64) << 32
}
fn wr64(a: u64, v: u64) {
    wr32(a, v as u32);
    wr32(a + 4, (v >> 32) as u32);
}

fn frame() -> Option<(u64, u64)> {
    let p = pmm::alloc_frame()?;
    let v = vmm::phys_to_virt(p);
    unsafe { core::ptr::write_bytes(v as *mut u8, 0, 4096) };
    Some((p, v))
}

struct Queue {
    sq: (u64, u64),
    cq: (u64, u64),
    size: u16,
    tail: u16,
    head: u16,
    phase: bool,
    sq_db: u64,
    cq_db: u64,
}

pub struct Disk {
    regs: u64,
    admin: Queue,
    io: Queue,
    cid: u16,
    nsid: u32,
    pub sectors: u64,
    pub block: u32,
    max_bytes: usize,
    buf: (u64, u64),
    prp_list: (u64, u64),
    pub model: String,
    pub name: String,
}

#[derive(Clone)]
pub struct DiskInfo {
    pub index: usize,
    pub sectors: u64,
    pub block: u32,
    pub model: String,
    pub name: String,
}

static DISKS: spin::Mutex<Vec<Disk>> = spin::Mutex::new(Vec::new());

impl Disk {
    /// Submit one command on `admin` or the I/O queue and wait for it.
    fn exec(&mut self, admin: bool, mut cmd: [u32; 16]) -> Result<u32, &'static str> {
        self.cid = self.cid.wrapping_add(1);
        cmd[0] |= (self.cid as u32) << 16;
        let cid = self.cid;
        let q = if admin { &mut self.admin } else { &mut self.io };
        let slot = q.sq.1 + q.tail as u64 * 64;
        for (k, w) in cmd.iter().enumerate() {
            wr32(slot + 4 * k as u64, *w);
        }
        q.tail = (q.tail + 1) % q.size;
        fence(Ordering::SeqCst);
        wr32(q.sq_db, q.tail as u32);
        let t0 = apic::now_ms();
        loop {
            let e = q.cq.1 + q.head as u64 * 16;
            let dw3 = rd32(e + 12);
            if (dw3 >> 16) & 1 == q.phase as u32 {
                fence(Ordering::SeqCst);
                let dw0 = rd32(e);
                q.head = (q.head + 1) % q.size;
                if q.head == 0 {
                    q.phase = !q.phase;
                }
                wr32(q.cq_db, q.head as u32);
                if dw3 & 0xffff != cid as u32 {
                    continue; // a stale completion
                }
                let status = (dw3 >> 17) & 0x7fff;
                return if status == 0 { Ok(dw0) } else { Err("the SSD reported an error") };
            }
            if apic::now_ms().saturating_sub(t0) > 30_000 {
                serial_println!("nvme: command {:#x} (cid {cid}) timed out; status {:#x}", cmd[0] & 0xff, rd32(self.regs + 0x1c));
                return Err("the SSD did not answer");
            }
            core::hint::spin_loop();
        }
    }

    /// PRP1/PRP2 for `len` bytes of the bounce buffer.
    fn prps(&self, len: usize) -> (u64, u64) {
        let pages = len.div_ceil(4096).max(1);
        match pages {
            1 => (self.buf.0, 0),
            2 => (self.buf.0, self.buf.0 + 4096),
            _ => (self.buf.0, self.prp_list.0),
        }
    }

    fn io(&mut self, write: bool, lba: u64, count: u32) -> Result<(), &'static str> {
        let len = count as usize * self.block as usize;
        let (p1, p2) = self.prps(len);
        let mut c = [0u32; 16];
        c[0] = if write { 0x01 } else { 0x02 };
        c[1] = self.nsid;
        c[6] = p1 as u32;
        c[7] = (p1 >> 32) as u32;
        c[8] = p2 as u32;
        c[9] = (p2 >> 32) as u32;
        c[10] = lba as u32;
        c[11] = (lba >> 32) as u32;
        c[12] = count - 1;
        self.exec(false, c).map(|_| ())
    }
}

fn open(dev: &pci::Device, n: usize) -> Result<Disk, &'static str> {
    dev.wake_d0();
    let bar = match dev.bar_mem(0) {
        Some(b) => b,
        None => dev.assign_bar64().ok_or("no memory BAR")?,
    };
    dev.enable_mmio_dma();
    let regs = vmm::map_mmio(bar, 0x4000);
    let cap = rd64(regs);
    let stride = 4u64 << ((cap >> 32) & 0xf);
    let timeout = ((cap >> 24) & 0xff).max(1) * 500;
    let mqes = (cap & 0xffff) as u16 + 1;
    if mqes < 2 || (cap >> 37) & 1 == 0 {
        return Err("controller does not support the NVM command set");
    }
    let qs = QSIZE.min(mqes);
    // disable, then set up the admin queues
    wr32(regs + 0x14, rd32(regs + 0x14) & !1);
    let t0 = apic::now_ms();
    while rd32(regs + 0x1c) & 1 != 0 {
        if apic::now_ms().saturating_sub(t0) > timeout {
            return Err("controller would not stop");
        }
        core::hint::spin_loop();
    }
    let asq = frame().ok_or("out of memory")?;
    let acq = frame().ok_or("out of memory")?;
    wr32(regs + 0x24, ((qs as u32 - 1) << 16) | (qs as u32 - 1));
    wr64(regs + 0x28, asq.0);
    wr64(regs + 0x30, acq.0);
    // NVM command set, 4 KiB pages, 64-byte SQ and 16-byte CQ entries
    wr32(regs + 0x14, 6 << 16 | 4 << 20 | 1);
    let t0 = apic::now_ms();
    while rd32(regs + 0x1c) & 1 == 0 {
        if rd32(regs + 0x1c) & 2 != 0 {
            return Err("controller fatal status");
        }
        if apic::now_ms().saturating_sub(t0) > timeout {
            return Err("controller would not start");
        }
        core::hint::spin_loop();
    }
    let db = |q: u64, cq: bool| regs + 0x1000 + (2 * q + cq as u64) * stride;
    let buf_p = pmm::alloc_contiguous(BUF_PAGES).ok_or("out of memory")?;
    let prp_list = frame().ok_or("out of memory")?;
    for k in 1..BUF_PAGES as u64 {
        unsafe { core::ptr::write_volatile((prp_list.1 + (k - 1) * 8) as *mut u64, buf_p + k * 4096) };
    }
    let mut d = Disk {
        regs,
        admin: Queue { sq: asq, cq: acq, size: qs, tail: 0, head: 0, phase: true, sq_db: db(0, false), cq_db: db(0, true) },
        io: Queue { sq: (0, 0), cq: (0, 0), size: qs, tail: 0, head: 0, phase: true, sq_db: db(1, false), cq_db: db(1, true) },
        cid: 0,
        nsid: 1,
        sectors: 0,
        block: 512,
        max_bytes: BUF_PAGES * 4096,
        buf: (buf_p, vmm::phys_to_virt(buf_p)),
        prp_list,
        model: String::new(),
        name: alloc::format!("nvme{n}"),
    };
    // identify controller: model and the transfer size limit
    let mut c = [0u32; 16];
    c[0] = 0x06;
    c[6] = d.buf.0 as u32;
    c[7] = (d.buf.0 >> 32) as u32;
    c[10] = 1;
    d.exec(true, c)?;
    let id = unsafe { core::slice::from_raw_parts(d.buf.1 as *const u8, 4096) };
    d.model = String::from(String::from_utf8_lossy(&id[24..64]).trim());
    let mdts = id[77];
    if mdts != 0 {
        let mps_min = 4096usize << ((cap >> 48) & 0xf);
        d.max_bytes = d.max_bytes.min(mps_min << mdts.min(10));
    }
    // namespace 1: size and block size
    let mut c = [0u32; 16];
    c[0] = 0x06;
    c[1] = 1;
    c[6] = d.buf.0 as u32;
    c[7] = (d.buf.0 >> 32) as u32;
    c[10] = 0;
    d.exec(true, c)?;
    let ns = unsafe { core::slice::from_raw_parts(d.buf.1 as *const u8, 4096) };
    d.sectors = u64::from_le_bytes(ns[0..8].try_into().unwrap());
    let fmt = (ns[26] & 0xf) as usize;
    let lbads = ns[128 + 4 * fmt + 2];
    d.block = 1u32 << lbads.clamp(9, 12);
    if d.sectors == 0 {
        return Err("namespace 1 is empty");
    }
    // one I/O completion + submission queue pair
    let iocq = frame().ok_or("out of memory")?;
    let iosq = frame().ok_or("out of memory")?;
    let mut c = [0u32; 16];
    c[0] = 0x05;
    c[6] = iocq.0 as u32;
    c[7] = (iocq.0 >> 32) as u32;
    c[10] = (qs as u32 - 1) << 16 | 1;
    c[11] = 1; // physically contiguous, no interrupts
    d.exec(true, c)?;
    let mut c = [0u32; 16];
    c[0] = 0x01;
    c[6] = iosq.0 as u32;
    c[7] = (iosq.0 >> 32) as u32;
    c[10] = (qs as u32 - 1) << 16 | 1;
    c[11] = 1 << 16 | 1;
    d.exec(true, c)?;
    d.io.sq = iosq;
    d.io.cq = iocq;
    serial_println!(
        "nvme: {}: {}, {} MiB, {}-byte blocks, {} KiB per command",
        d.name,
        d.model,
        d.sectors * d.block as u64 / (1024 * 1024),
        d.block,
        d.max_bytes / 1024
    );
    Ok(d)
}

/// Find and start every NVMe controller. Returns how many disks work.
pub fn init() -> usize {
    let mut list = DISKS.lock();
    for (n, dev) in pci::find(0x01, 0x08, 0x02).iter().enumerate() {
        match open(dev, n) {
            Ok(d) => list.push(d),
            Err(e) => serial_println!("nvme: {:02x}:{:02x}.{}: {e}", dev.bus, dev.dev, dev.func),
        }
    }
    list.len()
}

pub fn disks() -> Vec<DiskInfo> {
    DISKS.lock().iter().enumerate().map(|(index, d)| DiskInfo { index, sectors: d.sectors, block: d.block, model: d.model.clone(), name: d.name.clone() }).collect()
}

fn rw(disk: usize, lba: u64, len: usize, write: bool, mut each: impl FnMut(&mut [u8], usize)) -> Result<(), &'static str> {
    let mut g = DISKS.lock();
    let d = g.get_mut(disk).ok_or("no such disk")?;
    let bs = d.block as usize;
    if len % bs != 0 {
        return Err("length is not a whole number of blocks");
    }
    if lba.checked_add((len / bs) as u64).is_none_or(|e| e > d.sectors) {
        return Err("outside the disk");
    }
    let per = d.max_bytes / bs * bs;
    let mut done = 0;
    while done < len {
        let n = (len - done).min(per);
        let at = lba + (done / bs) as u64;
        let b = unsafe { core::slice::from_raw_parts_mut(d.buf.1 as *mut u8, n) };
        if write {
            each(b, done);
            d.io(true, at, (n / bs) as u32)?;
        } else {
            d.io(false, at, (n / bs) as u32)?;
            let b = unsafe { core::slice::from_raw_parts_mut(d.buf.1 as *mut u8, n) };
            each(b, done);
        }
        done += n;
    }
    Ok(())
}

/// Read `buf.len()` bytes (whole blocks) from block `lba` on.
pub fn read(disk: usize, lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    let len = buf.len();
    rw(disk, lba, len, false, |b, off| buf[off..off + b.len()].copy_from_slice(b))
}

/// Write `buf` (whole blocks) from block `lba` on.
pub fn write(disk: usize, lba: u64, buf: &[u8]) -> Result<(), &'static str> {
    rw(disk, lba, buf.len(), true, |b, off| b.copy_from_slice(&buf[off..off + b.len()]))
}

pub fn flush(disk: usize) -> Result<(), &'static str> {
    let mut g = DISKS.lock();
    let d = g.get_mut(disk).ok_or("no such disk")?;
    let mut c = [0u32; 16];
    c[1] = d.nsid;
    d.exec(false, c).map(|_| ())
}
