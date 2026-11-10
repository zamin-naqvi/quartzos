# Running QuartzOS in Oracle VirtualBox

QuartzOS is a **UEFI** operating system, so VirtualBox must be told to use EFI.
A normal (BIOS) VM will not boot it.

The build produces two artifacts in `build/`:

- `build/quartzos.iso` — a UEFI-bootable CD image (attach to the optical drive).
- `build/quartzos.vdi` — a VirtualBox disk image (attach as a SATA hard disk).

Either one works. The ISO is the simplest.

## Create the VM

1. **Machine → New**
   - Name: `QuartzOS`
   - Type: `Other`, Version: `Other/Unknown (64-bit)`
   - Memory: `512 MB` (or more)
   - Processors: 1–4 (QuartzOS brings up all cores)
   - Do **not** create a disk if you are booting the ISO.
2. **Settings → System → Motherboard**
   - ✅ **Enable EFI (special OSes only)** ← required
   - Pointing device: PS/2 (default is fine)
3. **Settings → Display → Screen**
   - Graphics Controller: `VBoxSVGA` (default) — it provides the EFI framebuffer.

## Option A — boot the ISO

4. **Settings → Storage**
   - Select the optical drive and choose the disc file
     `...\operating_system\build\quartzos.iso`.
5. **Start.**

## Option B — boot the VDI (hard disk)

4. **Settings → Storage**
   - Add a SATA controller if needed, then **Add Hard Disk →** choose existing
     `...\operating_system\build\quartzos.vdi`.
5. **Start.**

## What you should see

1. A white splash: the QuartzOS gem logo, the wordmark revealing letter by
   letter, and a loading bar that fills.
2. The **live status screen**: logo + wordmark, a spinner, uptime counting up,
   the core count, free memory, and three thread activity counters ticking
   upward (the worker threads, proof the preemptive scheduler is running).

## Troubleshooting

- **Black screen / nothing boots:** make sure *Enable EFI* is checked. Without
  it, VirtualBox uses BIOS and cannot load our UEFI bootloader.
- **Drops to the UEFI Shell:** type `FS0:` then press Enter, then
  `\EFI\BOOT\BOOTX64.EFI` and Enter. (Auto-boot should normally handle this.)
- **No text/animation but the VM is "running":** try the other graphics
  controller (VBoxVGA) under Display settings.
- QuartzOS logs everything to the first serial port (COM1). To capture it,
  enable a serial port in **Settings → Serial Ports** (Port 1, connect to a
  file/named pipe). This is optional; the on-screen status is enough.
