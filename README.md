# QuartzOS

A from-scratch x86-64 operating system: our own UEFI bootloader, our own
`no_std` Rust kernel, our own memory managers and scheduler, built up toward a
full graphical desktop. No Limine, no GRUB — we own every stage from firmware
handoff to pixels.

- **Architecture:** x86-64, UEFI firmware
- **Languages:** Rust (`no_std`) + x86-64 assembly where the hardware demands it
- **Bootloader:** our own, written in Rust against the UEFI `uefi` crate
- **Kernel model:** higher-half (`0xffffffff80000000`), with a Higher Half
  Direct Map of physical memory
- **Toolchain:** Rust nightly, Cargo, LLVM/LLD
- **Debugging:** QEMU + OVMF, GDB

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for the design and
[`docs/ROADMAP.md`](docs/ROADMAP.md) for the full phase plan.

## Repository layout

```
operating_system/
├── boot/            # UEFI bootloader (target: x86_64-unknown-uefi)
│   ├── src/main.rs      firmware handoff, ELF load, exit boot services, jump
│   └── src/paging.rs    identity + HHDM + kernel page tables
├── kernel/          # kernel (target: x86_64-unknown-none, higher-half ELF)
│   ├── src/main.rs      _start entry, boot info, phase-1 bring-up
│   ├── src/serial.rs    16550 COM1 driver + print macros
│   ├── src/framebuffer.rs  linear framebuffer drawing
│   └── linker.ld        higher-half link script (W^X segments)
├── boot_protocol/   # shared #[repr(C)] handoff contract (BootInfo, memory map)
├── scripts/         # build / run / test helpers
└── docs/            # architecture + roadmap
```

## Prerequisites (Ubuntu / WSL)

Rust nightly (pinned by `rust-toolchain.toml`) plus:

```
build-essential nasm qemu-system-x86 ovmf gdisk mtools gdb
```

The Rust targets `x86_64-unknown-none` and `x86_64-unknown-uefi` are installed
automatically from the toolchain file.

## Build and run

From the repository root, inside WSL/Ubuntu:

```bash
make build      # build bootloader + kernel, assemble ESP and GPT disk image
make run        # build, then boot in QEMU with serial on your terminal
make run-gui    # same, but with the QEMU graphical window
make test-boot  # headless boot with a timeout, prints the serial log (CI-style)
```

Or call the scripts directly:

```bash
./scripts/build.sh          # -> build/disk.img
./scripts/run.sh            # TIMEOUT=0 interactive, else headless with timeout
KVM=1 ./scripts/run.sh      # enable KVM acceleration
```

## Status

**Phase 7 foundation is in.** Programs run as isolated ring-3 processes, each in
its own address space, talking to the kernel through a documented syscall ABI
([docs/ABI.md](docs/ABI.md)) and to each other through channels, named ports
and shared memory. The desktop Terminal runs `bin/shell` as a user process.
Graphical apps (Files, Notes, Settings, Calculator, Calendar, Paint, Camera,
Photos, Music, Clock, Monitor) are
separate processes too, using
the window protocol; programs can be written in Rust (`user/libquartz`) or
C/C++ (`sdk/c`). `home/` is saved to a data disk (SATA/AHCI) and survives
reboots; Shut Down and Restart (Control Center or the shell) save it first
and use ACPI. Type `test` in the terminal to run the 97-check self-test
suite; see
[docs/TESTING.md](docs/TESTING.md). User programs live in [`user/`](user)
(Rust SDK: `user/libquartz`).

Earlier history:

**Phases 1–4 are complete.** The bootloader hands off to a higher-half kernel
that brings up the full CPU and memory foundation, then shows an animated boot
splash. Verified boot (under `-smp 4`):

```
=== QuartzOS booting ===
GDT + TSS loaded; IDT installed
pmm : stress 2,000,000 alloc/free OK, no leak; contiguous OK
vmm : map/write/translate/protect/unmap OK
cpu : GenuineIntel apic=true x2apic=true tsc=true sse2=true
acpi: 4 CPU(s), lapic 0xfee00000, ioapic 0xfec00000, kbd gsi 1
apic: tsc 2996422/ms, lapic 62607/ms; 100 Hz timer armed, keyboard routed
[kbd] scancode 0xfa
time: 100 ms elapsed, ticks 1 -> 10 (hardware interrupts live)
smp : 3/3 application processors online
splash: shown
[#BP] breakpoint at ... - caught, continuing
=== phase 2 complete: halting ===
```

- **Phase 2** — GDT/TSS, IDT, CPU exceptions (deliberate crash caught), CPUID,
  Local + I/O APIC, 100 Hz timer, PS/2 keyboard, and SMP (all cores online).
- **Phase 3** — bitmap physical frame allocator (stress-tested).
- **Phase 4** — virtual memory manager (map/unmap/protect/translate + MMIO).
- **Phase 5** — kernel heap (`Box`/`Vec`/`String` work).
- **Phase 6** — preemptive round-robin scheduler with kernel threads; a live
  status screen shows uptime, cores, memory, and per-thread activity.
- The boot splash animation is paced by the APIC-calibrated clock.

Next: Phase 6 extras (sync primitives, multicore scheduling) and Phase 7
(processes + syscalls). See [`docs/ROADMAP.md`](docs/ROADMAP.md).

## Run it in VirtualBox

`make build` produces `build/quartzos.iso` (UEFI CD) and `build/quartzos.vdi`
(disk). In VirtualBox, create a VM, **enable EFI** (Settings → System →
Motherboard), attach the ISO to the optical drive (or the VDI as a SATA disk),
and boot. Full steps: [`docs/RUNNING-VIRTUALBOX.md`](docs/RUNNING-VIRTUALBOX.md).

### Boot splash asset

The splash logo is `assets/logo.png`. `kernel/build.rs` decodes and downscales
it at build time into a raw RGBA blob embedded in the kernel, so there is no PNG
decoder at runtime. Replace that file to change the logo.
