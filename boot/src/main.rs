//! Our own UEFI bootloader.
//!
//! Sequence (all firmware calls happen before `exit_boot_services`):
//!   1. Initialize UEFI helpers (allocator, logger, panic handler).
//!   2. Query the GOP framebuffer.
//!   3. Read `kernel.elf` from the boot volume.
//!   4. Build kernel page tables and load the kernel image (see `paging`).
//!   5. Allocate the kernel stack and the `BootInfo`/memory-map buffers.
//!   6. Find the ACPI RSDP in the UEFI configuration table.
//!   7. Exit boot services, snapshot the memory map into our buffer.
//!   8. Install the new page tables, switch stacks, and jump to the kernel.

#![no_std]
#![no_main]

mod paging;
mod serial;

use boot_protocol::{
    BootInfo, Framebuffer, MemoryKind, MemoryRegion, BOOT_MAGIC, BOOT_PROTOCOL_REVISION,
    HHDM_OFFSET,
};
use uefi::boot::{self, AllocateType, MemoryType};
use uefi::mem::memory_map::{MemoryMap, MemoryType as MmType};
use uefi::prelude::*;
use uefi::proto::console::gop::{GraphicsOutput, Mode, PixelFormat};
use uefi::table::cfg::ConfigTableEntry;
use x86_64::registers::control::{Efer, EferFlags};
use x86_64::registers::model_specific::Msr;

/// IA32_PAT MSR.
const IA32_PAT: u32 = 0x277;
/// PAT programmed so index 1 = Write-Combining (WC), others left sane.
/// Bytes PA0..PA7 = WB, WC, UC-, UC, WB, WC, UC-, UC.
const PAT_VALUE: u64 = 0x0007_0106_0007_0106;

/// Raw framebuffer info captured from GOP before we build page tables.
struct FbRaw {
    phys: u64,
    width: usize,
    height: usize,
    stride: usize,
    red_shift: u8,
    green_shift: u8,
    blue_shift: u8,
}

/// The kernel image, embedded at build time (see build.rs).
/// The ELF parser needs the image 8-byte aligned; `include_bytes!` alone
/// guarantees nothing.
#[repr(C, align(4096))]
struct Aligned<T: ?Sized>(T);
static KERNEL_ALIGNED: &Aligned<[u8]> = &Aligned(*include_bytes!(concat!(env!("OUT_DIR"), "/kernel.bin")));
static KERNEL_ELF: &[u8] = &KERNEL_ALIGNED.0;

/// Kernel stack: 128 KiB.
const KERNEL_STACK_PAGES: usize = 32;
/// Memory-map scratch buffer: 4 pages (~680 regions), far more than firmware reports.
const MEMMAP_PAGES: usize = 4;

#[entry]
fn main() -> Status {
    // Blind, unpolled marker: proves the image is executing at all, independent
    // of UART state or LSR polling.
    unsafe {
        for &b in b"BL-START\r\n" {
            core::arch::asm!("out dx, al", in("dx") 0x3f8u16, in("al") b,
                options(nomem, nostack, preserves_flags));
        }
    }

    serial::init();
    bprintln!("=== UEFI bootloader starting ===");
    uefi::helpers::init().expect("uefi helpers init failed");
    say("QuartzOS loader: starting");

    // Hold S (or press it now) for safe mode.
    say("QuartzOS loader: press S for safe mode");
    let mut safe = false;
    for _ in 0..12 {
        let k = uefi::system::with_stdin(|i| i.read_key());
        if let Ok(Some(uefi::proto::console::text::Key::Printable(c))) = k {
            let c = u16::from(c);
            if c == b's' as u16 || c == b'S' as u16 {
                safe = true;
                break;
            }
        }
        boot::stall(core::time::Duration::from_millis(50));
    }
    if safe {
        say("QuartzOS loader: SAFE MODE");
    }
    let fbr = query_framebuffer();
    say("QuartzOS loader: screen ready, preparing the kernel");
    let fb_size = (fbr.stride as u64 * 4) * fbr.height as u64;
    bprintln!(
        "framebuffer {}x{} stride={} phys={:#x} size={:#x}",
        fbr.width,
        fbr.height,
        fbr.stride,
        fbr.phys,
        fb_size
    );

    let kernel_elf: &[u8] = KERNEL_ELF;
    bprintln!("kernel is {} bytes (embedded)", kernel_elf.len());

    // Build the kernel address space, load the image, map the framebuffer WC.
    let prep = paging::prepare(kernel_elf, fbr.phys, fb_size);
    bprintln!(
        "kernel entry {:#018x}, phys base {:#018x}, pml4 {:#x}, fb_virt {:#x}",
        prep.entry,
        prep.kernel_phys_base,
        prep.pml4_phys,
        prep.fb_virt
    );

    let fb = Framebuffer {
        addr: prep.fb_virt,
        width: fbr.width as u32,
        height: fbr.height as u32,
        pitch: (fbr.stride * 4) as u32,
        bpp: 32,
        red_shift: fbr.red_shift,
        green_shift: fbr.green_shift,
        blue_shift: fbr.blue_shift,
        _reserved: 0,
    };

    // Allocate the kernel stack and handoff buffers while allocation still works.
    let stack_phys = alloc_zeroed_pages(KERNEL_STACK_PAGES);
    let stack_top = HHDM_OFFSET + stack_phys + (KERNEL_STACK_PAGES * 4096) as u64;

    let bootinfo_phys = alloc_zeroed_pages(1);
    let memmap_phys = alloc_zeroed_pages(MEMMAP_PAGES);
    let memmap_capacity = (MEMMAP_PAGES * 4096) / core::mem::size_of::<MemoryRegion>();

    let rsdp = find_rsdp();
    let smbios = find_smbios();
    let (live, part_guid) = boot_source();
    let (img_phys, img_len) = read_own_image();
    // safe mode boots without the big apps file (Chrome, video engine)
    let (apps_phys, apps_len) = if safe { (0, 0) } else { read_apps() };
    // never handed on: QuartzOS does not call firmware runtime services
    let efi_runtime = 0u64;
    bprintln!("live={live} image={img_len} bytes runtime={efi_runtime:#x}");
    bprintln!("rsdp at {rsdp:#018x}; stack_top {stack_top:#x}; exiting boot services");
    say("QuartzOS loader: starting the kernel");

    // --- Point of no return: after this, no firmware calls, only memory ops. ---
    let uefi_map = unsafe { boot::exit_boot_services(Some(MemoryType::LOADER_DATA)) };

    // Snapshot the final memory map into our pre-allocated buffer (identity still
    // active because we have not switched CR3 yet).
    let regions = unsafe {
        core::slice::from_raw_parts_mut(memmap_phys as *mut MemoryRegion, memmap_capacity)
    };
    let mut count = 0usize;
    for desc in uefi_map.entries() {
        if count >= memmap_capacity {
            break;
        }
        regions[count] = MemoryRegion {
            start: desc.phys_start,
            len: desc.page_count * 4096,
            kind: classify(desc.ty),
        };
        count += 1;
    }

    // Fill in the handoff struct via its identity-mapped physical address.
    let boot_info = unsafe { &mut *(bootinfo_phys as *mut BootInfo) };
    *boot_info = BootInfo {
        magic: BOOT_MAGIC,
        revision: BOOT_PROTOCOL_REVISION,
        hhdm_offset: HHDM_OFFSET,
        framebuffer: fb,
        memory_map_ptr: HHDM_OFFSET + memmap_phys,
        memory_map_len: count as u64,
        rsdp_addr: rsdp,
        kernel_phys_base: prep.kernel_phys_base,
        kernel_virt_base: prep.kernel_virt_base,
        smbios_addr: smbios,
        boot_flags: if live { boot_protocol::BOOT_LIVE } else { 0 } | if safe { boot_protocol::BOOT_SAFE } else { 0 },
        loader_image: img_phys,
        loader_image_len: img_len,
        efi_runtime,
        boot_part_guid: part_guid,
        apps_image: apps_phys,
        apps_len,
    };

    // The kernel reads BootInfo through the HHDM window.
    let boot_info_virt = HHDM_OFFSET + bootinfo_phys;

    bprintln!("{} mmap regions; jumping to kernel entry {:#x}", count, prep.entry);

    // Enable NX (for W^X), program PAT so the framebuffer's WC mapping is really
    // write-combining, then hand off.
    unsafe {
        Efer::update(|f| f.insert(EferFlags::NO_EXECUTE_ENABLE));
        Msr::new(IA32_PAT).write(PAT_VALUE);
        jump_to_kernel(prep.pml4_phys, stack_top, boot_info_virt, prep.entry);
    }
}

/// A progress line on serial and on the firmware's text console (visible on
/// a real screen; the kernel takes over the display after this).
fn say(msg: &str) {
    bprintln!("{}", msg);
    uefi::system::with_stdout(|out| {
        use core::fmt::Write;
        let _ = write!(out, "{}\r\n", msg);
    });
}

/// Query the Graphics Output Protocol and capture the linear framebuffer layout.
/// Returns the physical address and geometry; the mapping is done later.
fn query_framebuffer() -> FbRaw {
    let handle = boot::get_handle_for_protocol::<GraphicsOutput>()
        .expect("no GraphicsOutput handle");
    let mut gop = boot::open_protocol_exclusive::<GraphicsOutput>(handle)
        .expect("cannot open GraphicsOutput");

    // Pick a graphics mode and actually SET it: reading current_mode_info alone
    // does not put the hardware into that mode, so the display can stay in a
    // text mode and never scan out our linear framebuffer.
    let mut best: Option<Mode> = None;
    let mut best_score = 0usize;
    for m in gop.modes() {
        let info = m.info();
        match info.pixel_format() {
            PixelFormat::Rgb | PixelFormat::Bgr => {}
            _ => continue,
        }
        let (w, h) = info.resolution();
        if w > 1920 || h > 1200 {
            continue; // keep framebuffer fills cheap and layout sane
        }
        let score = if w == 1280 && h == 800 { usize::MAX } else { w * h };
        if score >= best_score {
            best_score = score;
            best = Some(m);
        }
    }
    if let Some(m) = best {
        gop.set_mode(&m).expect("failed to set graphics mode");
    }

    let mode = gop.current_mode_info();
    let (width, height) = mode.resolution();
    let stride = mode.stride();
    let (red_shift, green_shift, blue_shift) = match mode.pixel_format() {
        PixelFormat::Rgb => (0u8, 8, 16),
        PixelFormat::Bgr => (16u8, 8, 0),
        // Bitmask / BltOnly: assume a sane default; refined in a later phase.
        _ => (0u8, 8, 16),
    };

    let phys = gop.frame_buffer().as_mut_ptr() as u64;

    FbRaw {
        phys,
        width,
        height,
        stride,
        red_shift,
        green_shift,
        blue_shift,
    }
}

/// Allocate `count` zeroed 4 KiB pages; return the physical base address.
fn alloc_zeroed_pages(count: usize) -> u64 {
    // Below 4 GiB: the kernel reads these through its HHDM before it knows
    // anything about the machine.
    let ptr = boot::allocate_pages(AllocateType::MaxAddress(paging::ALLOC_MAX), MemoryType::LOADER_DATA, count)
        .expect("allocate_pages failed");
    let addr = ptr.as_ptr() as u64;
    unsafe { core::ptr::write_bytes(addr as *mut u8, 0, count * 4096) };
    addr
}

/// Where we were started from: (live USB stick?, GPT partition GUID).
/// Live = the boot volume has a `\QUARTZOS.LIVE` marker (written by
/// make-usb.ps1 and the build) or the device path goes through USB.
fn boot_source() -> (bool, [u8; 16]) {
    use uefi::proto::device_path::LoadedImageDevicePath;
    let mut usb = false;
    let mut guid = [0u8; 16];
    if let Ok(dp) = boot::open_protocol_exclusive::<LoadedImageDevicePath>(boot::image_handle()) {
        let dp: &uefi::proto::device_path::DevicePath = &dp;
        let mut p = dp as *const uefi::proto::device_path::DevicePath as *const u8;
        for _ in 0..64 {
            let (ty, sub) = unsafe { (*p, *p.add(1)) };
            let len = unsafe { u16::from_le_bytes([*p.add(2), *p.add(3)]) } as usize;
            if ty == 0x7f || len < 4 {
                break;
            }
            if ty == 3 && (sub == 5 || sub == 0x0f || sub == 0x10) {
                usb = true;
            }
            if ty == 4 && sub == 1 && len >= 42 && unsafe { *p.add(41) } == 2 {
                unsafe { core::ptr::copy_nonoverlapping(p.add(24), guid.as_mut_ptr(), 16) };
            }
            p = unsafe { p.add(len) };
        }
    }
    let marker = (|| {
        use uefi::proto::media::file::{File, FileAttribute, FileMode};
        let mut fs = boot::get_image_file_system(boot::image_handle()).ok()?;
        let mut root = fs.open_volume().ok()?;
        root.open(uefi::cstr16!("\\QUARTZOS.LIVE"), FileMode::Read, FileAttribute::empty()).ok()
    })()
    .is_some();
    (usb || marker, guid)
}

/// A tiny formatter into a byte buffer (no allocator in the loader).
struct Fmt<'a> {
    b: &'a mut [u8],
    n: usize,
}

impl core::fmt::Write for Fmt<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let k = s.len().min(self.b.len() - self.n);
        self.b[self.n..self.n + k].copy_from_slice(&s.as_bytes()[..k]);
        self.n += k;
        Ok(())
    }
}

/// Read `\QUARTZOS\APPS.TAR` (big programs, e.g. Chrome) if the volume has it.
fn read_apps() -> (u64, u64) {
    use uefi::proto::media::file::{File, FileAttribute, FileMode};
    use uefi::proto::media::fs::SimpleFileSystem;
    use uefi::Identify;
    let open_in = |mut fs: boot::ScopedProtocol<SimpleFileSystem>| -> Option<uefi::proto::media::file::RegularFile> {
        let mut root = fs.open_volume().ok()?;
        let f = root.open(uefi::cstr16!("\\QUARTZOS\\APPS.TAR"), FileMode::Read, FileAttribute::empty()).ok()?;
        f.into_regular_file()
    };
    let r = (|| {
        // our own boot volume first, then any other FAT volume (an installed
        // system keeps the apps on its second QuartzOS boot partition)
        let mut found = boot::get_image_file_system(boot::image_handle()).ok().and_then(|fs| open_in(fs));
        if found.is_none() {
            if let Ok(hs) = boot::locate_handle_buffer(boot::SearchType::ByProtocol(&SimpleFileSystem::GUID)) {
                for h in hs.iter() {
                    if let Ok(fs) = boot::open_protocol_exclusive::<SimpleFileSystem>(*h) {
                        found = open_in(fs);
                        if found.is_some() {
                            break;
                        }
                    }
                }
            }
        }
        let mut f = found?;
        f.set_position(u64::MAX).ok()?;
        let len = f.get_position().ok()? as usize;
        f.set_position(0).ok()?;
        if len == 0 || len > 2048 * 1024 * 1024 {
            return None;
        }
        say("QuartzOS loader: loading apps (Chrome)...");
        let pages = len.div_ceil(4096);
        let phys = boot::allocate_pages(AllocateType::AnyPages, MemoryType::LOADER_DATA, pages).ok()?.as_ptr() as u64;
        let buf = unsafe { core::slice::from_raw_parts_mut(phys as *mut u8, len) };
        let mut got = 0;
        let mut shown = 0;
        while got < len {
            let end = (got + 8 * 1024 * 1024).min(len);
            let n = f.read(&mut buf[got..end]).ok()?;
            if n == 0 {
                break;
            }
            got += n;
            if got - shown >= 64 * 1024 * 1024 || got == len {
                shown = got;
                let mut line = [0u8; 64];
                let mut w = Fmt { b: &mut line, n: 0 };
                let _ = core::fmt::Write::write_fmt(&mut w, format_args!("QuartzOS loader: apps {} of {} MB", got >> 20, len >> 20));
                let n = w.n;
                say(core::str::from_utf8(&line[..n]).unwrap_or(""));
            }
        }
        (got == len).then_some((phys, len as u64))
    })();
    r.unwrap_or((0, 0))
}

/// Read our own `\EFI\BOOT\BOOTX64.EFI` into memory (for the installer).
fn read_own_image() -> (u64, u64) {
    use uefi::proto::media::file::{File, FileAttribute, FileMode};
    let r = (|| {
        let mut fs = boot::get_image_file_system(boot::image_handle()).ok()?;
        let mut root = fs.open_volume().ok()?;
        let f = root.open(uefi::cstr16!("\\EFI\\BOOT\\BOOTX64.EFI"), FileMode::Read, FileAttribute::empty()).ok()?;
        let mut f = f.into_regular_file()?;
        f.set_position(u64::MAX).ok()?;
        let len = f.get_position().ok()? as usize;
        f.set_position(0).ok()?;
        if len == 0 || len > 256 * 1024 * 1024 {
            return None;
        }
        let pages = len.div_ceil(4096);
        let phys = boot::allocate_pages(AllocateType::AnyPages, MemoryType::LOADER_DATA, pages).ok()?.as_ptr() as u64;
        let buf = unsafe { core::slice::from_raw_parts_mut(phys as *mut u8, len) };
        let mut got = 0;
        while got < len {
            let n = f.read(&mut buf[got..]).ok()?;
            if n == 0 {
                break;
            }
            got += n;
        }
        (got == len).then_some((phys, len as u64))
    })();
    r.unwrap_or((0, 0))
}

/// Locate the ACPI 2.0 RSDP (fall back to 1.0) in the UEFI configuration table.
fn find_rsdp() -> u64 {
    let mut acpi1 = 0u64;
    let mut acpi2 = 0u64;
    uefi::system::with_config_table(|entries| {
        for e in entries {
            if e.guid == ConfigTableEntry::ACPI2_GUID {
                acpi2 = e.address as u64;
            } else if e.guid == ConfigTableEntry::ACPI_GUID {
                acpi1 = e.address as u64;
            }
        }
    });
    if acpi2 != 0 {
        acpi2
    } else {
        acpi1
    }
}

/// The SMBIOS entry point (hardware inventory: RAM sticks, CPU, model).
fn find_smbios() -> u64 {
    let (mut v2, mut v3) = (0u64, 0u64);
    uefi::system::with_config_table(|entries| {
        for e in entries {
            if e.guid == ConfigTableEntry::SMBIOS3_GUID {
                v3 = e.address as u64;
            } else if e.guid == ConfigTableEntry::SMBIOS_GUID {
                v2 = e.address as u64;
            }
        }
    });
    if v3 != 0 {
        v3
    } else {
        v2
    }
}

/// Map a UEFI memory type to our coarse [`MemoryKind`].
fn classify(ty: MmType) -> MemoryKind {
    match ty {
        MmType::CONVENTIONAL => MemoryKind::Usable,
        MmType::LOADER_CODE
        | MmType::LOADER_DATA
        | MmType::BOOT_SERVICES_CODE
        | MmType::BOOT_SERVICES_DATA => MemoryKind::BootloaderReclaimable,
        MmType::ACPI_RECLAIM => MemoryKind::AcpiReclaimable,
        MmType::ACPI_NON_VOLATILE => MemoryKind::AcpiNvs,
        MmType::UNUSABLE => MemoryKind::BadMemory,
        _ => MemoryKind::Reserved,
    }
}

/// Install the kernel page tables, switch to the kernel stack, and jump to the
/// kernel entry point with `BootInfo` in `RDI`. Never returns.
///
/// # Safety
/// `pml4_phys` must be a valid PML4 that maps the identity region (so the next
/// instructions stay valid across the `CR3` load), the kernel image at `entry`,
/// and the stack at `stack_top`.
unsafe fn jump_to_kernel(pml4_phys: u64, stack_top: u64, boot_info: u64, entry: u64) -> ! {
    core::arch::asm!(
        "cli",
        "mov cr3, {pml4}",     // install kernel page tables
        "mov rsp, {stack}",    // switch to the kernel stack (16-byte aligned)
        "push 0",              // fake return address -> correct SysV entry alignment
        "mov rdi, {info}",     // first argument: &BootInfo
        "jmp {entry}",
        pml4 = in(reg) pml4_phys,
        stack = in(reg) stack_top,
        info = in(reg) boot_info,
        entry = in(reg) entry,
        options(noreturn),
    )
}
