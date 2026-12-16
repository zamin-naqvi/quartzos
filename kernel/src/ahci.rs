//! AHCI (SATA) disk driver: polled DMA reads, writes and cache flushes.
//!
//! Finds AHCI controllers on PCI, takes over every port with a SATA disk
//! attached (ATAPI drives such as CD/DVD are left alone), and issues
//! READ/WRITE DMA EXT with up to 64 KiB per command. Completion is polled
//! (no interrupts yet), so the caller's thread waits; between polls it yields
//! the CPU once the scheduler runs.

use alloc::string::String;
use alloc::vec::Vec;

use spin::Mutex;

use crate::{apic, pci, pmm, serial_println, vmm};

pub const SECTOR: usize = 512;
/// Sectors per command: 16 PRDT entries of one 4 KiB frame each.
const MAX_SECTORS: usize = 128;
const PRDT_ENTRIES: usize = MAX_SECTORS * SECTOR / 4096;

// HBA registers
const GHC: usize = 0x04;
const PI: usize = 0x0c;
const VS: usize = 0x10;
// port registers (offsets inside the port's 0x80-byte block)
const P_CLB: usize = 0x00;
const P_CLBU: usize = 0x04;
const P_FB: usize = 0x08;
const P_FBU: usize = 0x0c;
const P_IS: usize = 0x10;
const P_IE: usize = 0x14;
const P_CMD: usize = 0x18;
const P_TFD: usize = 0x20;
const P_SIG: usize = 0x24;
const P_SSTS: usize = 0x28;
const P_SERR: usize = 0x30;
const P_CI: usize = 0x38;

const CMD_ST: u32 = 1 << 0;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;
const TFD_ERR: u32 = 1 << 0;
const TFD_DRQ: u32 = 1 << 3;
const TFD_BSY: u32 = 1 << 7;
const IS_TFES: u32 = 1 << 30;
const SIG_SATA: u32 = 0x0000_0101;

const ATA_IDENTIFY: u8 = 0xec;
const ATA_READ_DMA_EXT: u8 = 0x25;
const ATA_WRITE_DMA_EXT: u8 = 0x35;
const ATA_FLUSH_EXT: u8 = 0xea;

struct Port {
    base: u64,
    /// Frame holding the command list (0x000), received FIS (0x400) and the
    /// single command table (0x800).
    mem_phys: u64,
    /// DMA bounce frames, one per PRDT entry.
    bufs: [u64; PRDT_ENTRIES],
}

pub struct Disk {
    port: Port,
    pub sectors: u64,
    pub model: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct DiskInfo {
    pub index: usize,
    pub sectors: u64,
    pub model: String,
    pub name: String,
}

static DISKS: Mutex<Vec<Disk>> = Mutex::new(Vec::new());

fn rd(addr: u64) -> u32 {
    unsafe { core::ptr::read_volatile(addr as *const u32) }
}

fn wr(addr: u64, v: u32) {
    unsafe { core::ptr::write_volatile(addr as *mut u32, v) }
}

/// Spin (yielding once the scheduler runs) until `f` holds or `ms` pass.
fn wait_until(ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let start = apic::now_ms();
    let mut spins = 0u32;
    loop {
        if f() {
            return true;
        }
        if apic::now_ms().saturating_sub(start) > ms {
            return f();
        }
        spins += 1;
        if spins > 2000 && crate::sched::current_tid() != 0 {
            crate::sched::yield_now();
        } else {
            core::hint::spin_loop();
        }
    }
}

impl Port {
    fn reg(&self, off: usize) -> u64 {
        self.base + off as u64
    }

    fn stop(&self) -> bool {
        let cmd = rd(self.reg(P_CMD));
        wr(self.reg(P_CMD), cmd & !CMD_ST);
        if !wait_until(500, || rd(self.reg(P_CMD)) & CMD_CR == 0) {
            return false;
        }
        let cmd = rd(self.reg(P_CMD));
        wr(self.reg(P_CMD), cmd & !CMD_FRE);
        wait_until(500, || rd(self.reg(P_CMD)) & CMD_FR == 0)
    }

    fn start(&self) -> bool {
        wr(self.reg(P_CMD), rd(self.reg(P_CMD)) | CMD_FRE);
        if !wait_until(1000, || rd(self.reg(P_TFD)) & (TFD_BSY | TFD_DRQ) == 0) {
            return false;
        }
        wr(self.reg(P_CMD), rd(self.reg(P_CMD)) | CMD_ST);
        true
    }

    /// Issue one ATA command in slot 0 and wait for it. `write` selects the
    /// DMA direction; `bytes` of the bounce frames take part.
    fn command(&self, cmd: u8, lba: u64, count: u16, bytes: usize, write: bool) -> Result<(), &'static str> {
        let mem = vmm::phys_to_virt(self.mem_phys);
        let table_phys = self.mem_phys + 0x800;
        let table = mem + 0x800;
        if !wait_until(1000, || rd(self.reg(P_TFD)) & (TFD_BSY | TFD_DRQ) == 0) {
            return Err("port busy");
        }
        let prdtl = bytes.div_ceil(4096);
        unsafe {
            // command table: FIS + PRDT
            core::ptr::write_bytes(table as *mut u8, 0, 0x80 + PRDT_ENTRIES * 16);
            let fis = table as *mut u8;
            let f = |i: usize, v: u8| *fis.add(i) = v;
            f(0, 0x27); // H2D register FIS
            f(1, 0x80); // command, not control
            f(2, cmd);
            f(4, lba as u8);
            f(5, (lba >> 8) as u8);
            f(6, (lba >> 16) as u8);
            f(7, 0x40); // LBA mode
            f(8, (lba >> 24) as u8);
            f(9, (lba >> 32) as u8);
            f(10, (lba >> 40) as u8);
            f(12, count as u8);
            f(13, (count >> 8) as u8);
            for i in 0..prdtl {
                let e = (table + 0x80 + i as u64 * 16) as *mut u32;
                let len = (bytes - i * 4096).min(4096);
                *e = self.bufs[i] as u32;
                *e.add(1) = (self.bufs[i] >> 32) as u32;
                *e.add(3) = (len as u32 - 1) & 0x3f_ffff;
            }
            // command header, slot 0
            let hdr = mem as *mut u32;
            *hdr = 5 | if write { 1 << 6 } else { 0 } | (prdtl as u32) << 16;
            *hdr.add(1) = 0;
            *hdr.add(2) = table_phys as u32;
            *hdr.add(3) = (table_phys >> 32) as u32;
        }
        wr(self.reg(P_IS), 0xffff_ffff);
        wr(self.reg(P_CI), 1);
        let done = wait_until(10_000, || rd(self.reg(P_CI)) & 1 == 0 || rd(self.reg(P_IS)) & IS_TFES != 0);
        let tfd = rd(self.reg(P_TFD));
        if !done {
            return Err("command timed out");
        }
        if rd(self.reg(P_IS)) & IS_TFES != 0 || tfd & TFD_ERR != 0 {
            // recover the port for the next command
            self.stop();
            wr(self.reg(P_SERR), 0xffff_ffff);
            wr(self.reg(P_IS), 0xffff_ffff);
            self.start();
            return Err("device reported an error");
        }
        Ok(())
    }

    fn buf(&self, i: usize) -> *mut u8 {
        vmm::phys_to_virt(self.bufs[i]) as *mut u8
    }
}

fn ata_string(words: &[u16]) -> String {
    let mut s = String::new();
    for w in words {
        for b in [(w >> 8) as u8, *w as u8] {
            if (0x20..0x7f).contains(&b) {
                s.push(b as char);
            }
        }
    }
    String::from(s.trim())
}

fn init_port(abar: u64, p: usize, ctl: usize) -> Option<Disk> {
    let base = abar + 0x100 + p as u64 * 0x80;
    let ssts = rd(base + P_SSTS as u64);
    if ssts & 0xf != 3 {
        return None; // no device / no link
    }
    let sig = rd(base + P_SIG as u64);
    if sig != SIG_SATA {
        serial_println!("ahci: port {p}: signature {sig:#010x} (not a SATA disk), skipped");
        return None;
    }
    let mem_phys = pmm::alloc_frame()?;
    let mut bufs = [0u64; PRDT_ENTRIES];
    for b in bufs.iter_mut() {
        *b = pmm::alloc_frame()?;
    }
    unsafe { core::ptr::write_bytes(vmm::phys_to_virt(mem_phys) as *mut u8, 0, 4096) };
    let port = Port { base, mem_phys, bufs };
    if !port.stop() {
        serial_println!("ahci: port {p}: would not stop, skipped");
        return None;
    }
    wr(port.reg(P_CLB), mem_phys as u32);
    wr(port.reg(P_CLBU), (mem_phys >> 32) as u32);
    wr(port.reg(P_FB), (mem_phys + 0x400) as u32);
    wr(port.reg(P_FBU), ((mem_phys + 0x400) >> 32) as u32);
    wr(port.reg(P_SERR), 0xffff_ffff);
    wr(port.reg(P_IS), 0xffff_ffff);
    wr(port.reg(P_IE), 0);
    if !port.start() {
        serial_println!("ahci: port {p}: would not start, skipped");
        return None;
    }
    if let Err(e) = port.command(ATA_IDENTIFY, 0, 0, SECTOR, false) {
        serial_println!("ahci: port {p}: IDENTIFY failed: {e}");
        return None;
    }
    let mut id = [0u16; 256];
    unsafe { core::ptr::copy_nonoverlapping(port.buf(0) as *const u16, id.as_mut_ptr(), 256) };
    let lba48 = id[83] & (1 << 10) != 0;
    let sectors = if lba48 {
        id[100] as u64 | (id[101] as u64) << 16 | (id[102] as u64) << 32 | (id[103] as u64) << 48
    } else {
        id[60] as u64 | (id[61] as u64) << 16
    };
    let model = ata_string(&id[27..47]);
    let name = alloc::format!("sata{ctl}.{p}");
    serial_println!("ahci: {name}: {model}, {} MiB{}", sectors * SECTOR as u64 / (1024 * 1024), if lba48 { "" } else { " (LBA28)" });
    Some(Disk { port, sectors, model, name })
}

/// Find controllers and disks. Returns the number of disks.
pub fn init() -> usize {
    let mut disks = Vec::new();
    for (ci, dev) in pci::find(0x01, 0x06, 0x01).iter().enumerate() {
        let Some(bar) = dev.bar_mem(5) else {
            serial_println!("ahci: controller {ci} has no ABAR, skipped");
            continue;
        };
        dev.enable_mmio_dma();
        let abar = vmm::map_mmio(bar, 0x1100);
        wr(abar + GHC as u64, rd(abar + GHC as u64) | 1 << 31); // AHCI mode
        let vs = rd(abar + VS as u64);
        let pi = rd(abar + PI as u64);
        serial_println!("ahci: controller {ci} at {bar:#x}, AHCI {}.{}, ports {pi:#x}", vs >> 16, (vs >> 8) & 0xff);
        for p in 0..32 {
            if pi & (1 << p) != 0 {
                if let Some(d) = init_port(abar, p, ci) {
                    disks.push(d);
                }
            }
        }
    }
    let n = disks.len();
    *DISKS.lock() = disks;
    n
}

pub fn disks() -> Vec<DiskInfo> {
    DISKS.lock().iter().enumerate().map(|(index, d)| DiskInfo { index, sectors: d.sectors, model: d.model.clone(), name: d.name.clone() }).collect()
}

fn check(d: &Disk, lba: u64, len: usize) -> Result<(), &'static str> {
    if len % SECTOR != 0 {
        return Err("length is not a whole number of sectors");
    }
    if lba.checked_add((len / SECTOR) as u64).is_none_or(|e| e > d.sectors) {
        return Err("beyond the end of the disk");
    }
    Ok(())
}

/// Read `buf.len()` bytes (a multiple of 512) starting at sector `lba`.
pub fn read(disk: usize, lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    let disks = DISKS.lock();
    let d = disks.get(disk).ok_or("no such disk")?;
    check(d, lba, buf.len())?;
    for (k, chunk) in buf.chunks_mut(MAX_SECTORS * SECTOR).enumerate() {
        let n = chunk.len() / SECTOR;
        d.port.command(ATA_READ_DMA_EXT, lba + (k * MAX_SECTORS) as u64, n as u16, chunk.len(), false)?;
        for (i, part) in chunk.chunks_mut(4096).enumerate() {
            unsafe { core::ptr::copy_nonoverlapping(d.port.buf(i), part.as_mut_ptr(), part.len()) };
        }
    }
    Ok(())
}

/// Write `buf` (a multiple of 512 bytes) starting at sector `lba`.
pub fn write(disk: usize, lba: u64, buf: &[u8]) -> Result<(), &'static str> {
    let disks = DISKS.lock();
    let d = disks.get(disk).ok_or("no such disk")?;
    check(d, lba, buf.len())?;
    for (k, chunk) in buf.chunks(MAX_SECTORS * SECTOR).enumerate() {
        let n = chunk.len() / SECTOR;
        for (i, part) in chunk.chunks(4096).enumerate() {
            unsafe { core::ptr::copy_nonoverlapping(part.as_ptr(), d.port.buf(i), part.len()) };
        }
        d.port.command(ATA_WRITE_DMA_EXT, lba + (k * MAX_SECTORS) as u64, n as u16, chunk.len(), true)?;
    }
    Ok(())
}

/// Make everything written so far durable (drive write cache flushed).
pub fn flush(disk: usize) -> Result<(), &'static str> {
    let disks = DISKS.lock();
    let d = disks.get(disk).ok_or("no such disk")?;
    d.port.command(ATA_FLUSH_EXT, 0, 0, 0, false)
}
