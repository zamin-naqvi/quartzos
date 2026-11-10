# Architecture and Foundations

This document records the decisions the rest of the system is built on. When a
choice has real trade-offs, the reasoning is here so we don't relitigate it.

## Target: x86-64 + UEFI

- **x86-64** is the primary architecture. 64-bit, widely available under QEMU and
  on real hardware, and the best-documented path for a hobby OS.
- **UEFI** is the firmware interface, not legacy BIOS. UEFI hands us a clean
  64-bit long-mode environment, a linear framebuffer (GOP), and a structured
  memory map, so we skip real-mode and the legacy boot mess entirely.

## We write our own bootloader

The bootloader lives in [`boot/`](../boot) and is ours end to end. It uses the
`uefi` crate only as typed bindings to firmware services we do not control (the
same way the kernel uses `core`); all the real logic — reading the kernel,
parsing ELF, building page tables, the handoff — is our code.

What it does, in order (all firmware calls happen before exit):

1. Initialize UEFI helpers (allocator, logger, panic handler) and COM1 tracing.
2. Query the GOP framebuffer (address, geometry, pixel layout).
3. Read `kernel.elf` from the boot volume's EFI System Partition.
4. Parse the ELF and load each `PT_LOAD` segment into freshly allocated frames.
5. Build fresh page tables (see Memory layout below).
6. Allocate the kernel stack and the `BootInfo` + memory-map buffers.
7. Locate the ACPI RSDP in the UEFI configuration table.
8. `exit_boot_services`, snapshot the final memory map into our buffer.
9. Load CR3, switch to the kernel stack, jump to the kernel entry with a
   pointer to `BootInfo` in `RDI`.

## Boot protocol

The handoff contract is our own, defined in [`boot_protocol/`](../boot_protocol)
and shared `#[repr(C)]` by both sides. `BootInfo` carries: a magic + revision,
the HHDM offset, the framebuffer description, a normalized physical memory map,
the ACPI RSDP address, and the kernel's physical/virtual base. Pointer fields are
HHDM virtual addresses, valid once our page tables are installed.

Keeping this a clean, documented struct means the bootloader is a *replaceable*
component: a different bootloader (or a future BIOS path) only has to produce the
same `BootInfo`.

## Memory layout and privilege boundaries

Virtual address space the bootloader establishes before the jump:

| Region            | Virtual base              | Contents                                   |
|-------------------|---------------------------|--------------------------------------------|
| Identity map      | `0x0`                     | Low 4 GiB, phys == virt (survives CR3 load)|
| Higher Half Direct Map (HHDM) | `0xffff800000000000` | Low 4 GiB again: window onto all phys RAM |
| Kernel image      | `0xffffffff80000000`      | `PT_LOAD` segments, mapped W^X             |

- The **identity map** exists only so the instruction pointer stays valid across
  the `mov cr3` in the handoff (our bootloader code runs in low physical memory).
  The kernel may drop it later.
- The **HHDM** gives the kernel O(1) access to any physical address as
  `phys + 0xffff800000000000`, without walking page tables. The framebuffer,
  stack, and boot-info buffers are all handed over as HHDM pointers.
- The **kernel** is linked at `-2 GiB` (`code-model=kernel`), a non-PIE `ET_EXEC`.
- **W^X**: segments are mapped from their ELF flags — `.text` R-X, `.rodata` R--,
  `.data`/`.bss` RW- (NX). `EFER.NXE` is enabled before the jump so NX is honored.

Privilege: everything currently runs in ring 0. User mode, per-process address
spaces, and the syscall boundary arrive in Phase 7.

## Toolchain

- **Rust nightly**, pinned by `rust-toolchain.toml`. Nightly is required because
  the `x86_64` crate uses the unstable `abi_x86_interrupt` feature (for
  `extern "x86-interrupt"` handlers we need when we build the IDT in Phase 2).
- Targets: `x86_64-unknown-uefi` (bootloader) and `x86_64-unknown-none`
  (kernel). The kernel target disables SSE and the red zone and uses soft-float,
  which is correct for kernel code that runs before FPU/SSE state is managed.
- `panic = "abort"` everywhere; neither environment can unwind.
- Each binary crate selects its target via its own `.cargo/config.toml`, so the
  workspace builds two architectures cleanly. The kernel's linker script is wired
  in with an absolute path from `kernel/build.rs`.

## Testing and debugging

- **QEMU** (`qemu-system-x86_64`, q35 machine) with **OVMF** UEFI firmware.
- The ESP is shipped as a real **GPT disk image** (`build/disk.img`, built with
  `sgdisk` + `mtools`) attached over AHCI. This boots far more reliably under
  OVMF than QEMU's VVFAT directory emulation.
- Serial (COM1, `0x3F8`) is the primary log channel. Automated runs capture it
  with `-serial file:` (reliable under redirection); interactive runs use
  `-serial mon:stdio`.
- GDB attaches to QEMU's stub for source-level kernel debugging (later phases).

## Coding standards

- Safe Rust by default; `unsafe` is confined to hardware/MMIO/boundary code and
  carries a `# Safety` note explaining the invariants it relies on.
- One concept, one module. Hardware interfaces are typed, not magic numbers.
- No `std`, no allocation in the kernel until the heap exists (Phase 5); the
  bootloader may allocate through firmware before exit.
