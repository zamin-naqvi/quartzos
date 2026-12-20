//! Boot handoff protocol shared between our UEFI bootloader and the kernel.
//!
//! This is *our own* contract (not Limine, not Multiboot). The bootloader fills
//! in a [`BootInfo`] in physical memory, maps it into the higher-half direct map
//! (HHDM), and passes a pointer to it in `RDI` when it jumps to the kernel entry
//! point. The layout is `#[repr(C)]` and must stay in lockstep on both sides.

#![no_std]

/// Magic value stamped into [`BootInfo::magic`] so the kernel can sanity-check
/// that it was launched by our bootloader with a matching protocol.
pub const BOOT_MAGIC: u64 = 0x_0053_4e4f_5752_414b; // "KARWONS\0"-ish tag

/// Current protocol revision. Bump whenever the layout changes.
pub const BOOT_PROTOCOL_REVISION: u64 = 4;

/// [`BootInfo::boot_flags`]: running from a live USB stick (not installed).
pub const BOOT_LIVE: u64 = 1;
/// [`BootInfo::boot_flags`]: safe mode (S held at boot): skip the drivers
/// that poke the most hardware (audio, I2C touch, camera, NVMe).
pub const BOOT_SAFE: u64 = 2;

/// Base of the Higher Half Direct Map. Every byte of usable physical memory is
/// mapped at `phys + HHDM_OFFSET` by the bootloader, so the kernel can reach any
/// physical address without touching page tables.
pub const HHDM_OFFSET: u64 = 0xffff_8000_0000_0000;

/// Virtual base the kernel image is linked at (top 2 GiB, see `kernel/linker.ld`).
pub const KERNEL_VIRT_BASE: u64 = 0xffff_ffff_8000_0000;

/// A normalized physical memory region, derived from the UEFI memory map.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MemoryRegion {
    /// Physical start address.
    pub start: u64,
    /// Length in bytes.
    pub len: u64,
    /// What the region may be used for.
    pub kind: MemoryKind,
}

/// Coarse classification of a [`MemoryRegion`].
#[repr(u64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryKind {
    /// Free RAM the kernel may claim immediately.
    Usable = 0,
    /// Firmware/hardware reserved; never touch.
    Reserved = 1,
    /// ACPI tables; reclaimable once parsed.
    AcpiReclaimable = 2,
    /// ACPI non-volatile storage; leave alone.
    AcpiNvs = 3,
    /// Holds bootloader data (page tables, boot info, kernel image, stack).
    /// Reclaimable once the kernel has taken over its own mappings.
    BootloaderReclaimable = 4,
    /// The loaded kernel image and modules.
    KernelAndModules = 5,
    /// Memory-mapped framebuffer.
    Framebuffer = 6,
    /// Known-bad RAM; treat as reserved.
    BadMemory = 7,
}

/// Pixel layout of the linear framebuffer.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Framebuffer {
    /// Virtual (HHDM) address of the framebuffer, ready to write through.
    pub addr: u64,
    /// Visible width in pixels.
    pub width: u32,
    /// Visible height in pixels.
    pub height: u32,
    /// Bytes per scanline (may exceed `width * bytes_per_pixel`).
    pub pitch: u32,
    /// Bits per pixel (currently always 32).
    pub bpp: u32,
    /// Left-shift applied to the 8-bit red channel within a pixel word.
    pub red_shift: u8,
    /// Left-shift applied to the 8-bit green channel.
    pub green_shift: u8,
    /// Left-shift applied to the 8-bit blue channel.
    pub blue_shift: u8,
    /// Padding to keep the struct a clean size.
    pub _reserved: u8,
}

impl Framebuffer {
    /// Compose a 32-bit pixel word from 8-bit channels using this framebuffer's layout.
    #[inline]
    pub fn pixel(&self, r: u8, g: u8, b: u8) -> u32 {
        (r as u32) << self.red_shift
            | (g as u32) << self.green_shift
            | (b as u32) << self.blue_shift
    }
}

/// Everything the bootloader hands the kernel. Pointer fields are HHDM virtual
/// addresses, valid once the bootloader's page tables are installed.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct BootInfo {
    /// Must equal [`BOOT_MAGIC`].
    pub magic: u64,
    /// Must equal [`BOOT_PROTOCOL_REVISION`].
    pub revision: u64,
    /// The HHDM base the bootloader used (equals [`HHDM_OFFSET`]).
    pub hhdm_offset: u64,
    /// Linear framebuffer description.
    pub framebuffer: Framebuffer,
    /// Pointer to an array of [`MemoryRegion`] (HHDM virtual address).
    pub memory_map_ptr: u64,
    /// Number of entries in the memory map array.
    pub memory_map_len: u64,
    /// Physical address of the ACPI RSDP, or 0 if not found.
    pub rsdp_addr: u64,
    /// Physical base where the kernel image was loaded.
    pub kernel_phys_base: u64,
    /// Virtual base the kernel image is mapped at.
    pub kernel_virt_base: u64,
    /// Physical address of the SMBIOS entry point (3.0 preferred), or 0.
    /// Added in revision 2.
    pub smbios_addr: u64,
    /// [`BOOT_LIVE`] and friends. Added in revision 3.
    pub boot_flags: u64,
    /// Physical address and length of the loader's own `BOOTX64.EFI` file
    /// (read from the boot volume), so the installer can copy it to a disk.
    pub loader_image: u64,
    pub loader_image_len: u64,
    /// Always 0: QuartzOS never calls UEFI runtime services (no NVRAM
    /// writes, ever). Kept so the layout stays the same.
    pub efi_runtime: u64,
    /// Unique GUID of the GPT partition the loader was started from (zero
    /// if unknown), in on-disk byte order.
    pub boot_part_guid: [u8; 16],
    /// Revision 4: `\\QUARTZOS\\APPS.TAR` from the boot volume (big Linux
    /// programs such as Chrome), physical address and length; 0 if absent.
    pub apps_image: u64,
    pub apps_len: u64,
}

impl BootInfo {
    /// Borrow the memory map as a slice.
    ///
    /// # Safety
    /// `memory_map_ptr`/`memory_map_len` must describe a live, mapped array,
    /// which is guaranteed while the bootloader-provided page tables are active.
    pub unsafe fn memory_map(&self) -> &'static [MemoryRegion] {
        core::slice::from_raw_parts(
            self.memory_map_ptr as *const MemoryRegion,
            self.memory_map_len as usize,
        )
    }
}
