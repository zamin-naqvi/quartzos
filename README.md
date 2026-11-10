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

**Phase 1 (boot + hello) is complete**, and **Phase 2 (GDT, IDT, exceptions) is
underway.** The bootloader loads the kernel, builds its address space (including
a write-combining framebuffer mapping), and hands off a boot-info struct. The
kernel installs its GDT/TSS and IDT, shows the QuartzOS boot splash (logo,
wordmark, loading bar), and proves exception handling by catching a deliberate
breakpoint and continuing:

```
=== QuartzOS booting ===
GDT + TSS loaded; IDT installed
splash: shown
self-test: triggering #BP breakpoint ...
[#BP] breakpoint at ... - caught, continuing
self-test: survived the breakpoint, exceptions work
memory map : 131 regions, 10 usable (466 MiB free)
=== phase 2 complete: halting ===
```

Still to come in Phase 2: APIC (local + I/O), hardware IRQs (timer/keyboard),
and SMP bring-up. See [`docs/ROADMAP.md`](docs/ROADMAP.md).

### Boot splash asset

The splash logo is `assets/logo.png`. `kernel/build.rs` decodes and downscales
it at build time into a raw RGBA blob embedded in the kernel, so there is no PNG
decoder at runtime. Replace that file to change the logo.
