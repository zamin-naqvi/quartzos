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

Privilege: the kernel runs in ring 0, programs in ring 3, each in its own
address space (see "Processes and system calls" below). The kernel adds these
regions at boot:

| Region            | Virtual base              | Contents                                   |
|-------------------|---------------------------|--------------------------------------------|
| Framebuffer (WC)  | `0xffff900000000000`      | linear framebuffer, write-combining        |
| MMIO              | `0xffffa00000000000`      | APIC registers, uncached                   |
| Kernel heap       | `0xffffc00000000000`      | 32 MiB                                     |
| Kernel stacks     | `0xffffd00000000000`      | 64 KiB per thread + unmapped guard page    |
| User half         | `0x0 – 0x7fffffffffff`    | per process; see [ABI.md](ABI.md)          |

## Toolchain

- **Rust nightly**, pinned by `rust-toolchain.toml`. Nightly is required because
  the `x86_64` crate uses the unstable `abi_x86_interrupt` feature (for
  `extern "x86-interrupt"` handlers we need when we build the IDT in Phase 2).
- Targets: `x86_64-unknown-uefi` (bootloader) and `x86_64-unknown-none`
  (kernel and user programs). This target disables SSE and the red zone and
  uses soft-float. The kernel never touches vector registers, so saving them
  only matters for user code (see `cpu.rs`). Soft-float makes floating-point
  slow, so kernel hot paths (the compositor) use integer math.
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

## Processor tables (Phase 2)

- **GDT**: null, kernel code, kernel data, user data, user code, and a TSS
  descriptor, in the order `SYSCALL`/`SYSRET` require. We reload all segment
  registers and `ltr` the TSS.
- **TSS + IST**: the double-fault handler runs on a dedicated Interrupt Stack
  Table stack, so a corrupt or overflowed kernel stack still yields a clean fault
  report instead of a triple-fault reboot.
- **IDT**: handlers for every architectural exception. In the kernel, `#BP` is
  recoverable and other faults print a register dump and halt; in user mode any
  exception terminates only the faulting process. Handlers use the
  `x86-interrupt` calling convention (the reason the toolchain is nightly).

## Display and the boot splash

- The bootloader **sets** a GOP graphics mode (it does not merely read the
  current one — the hardware can otherwise stay in a text mode and never scan out
  our linear framebuffer), prefers 1280×800, and reports the framebuffer.
- The framebuffer is mapped **write-combining**: the bootloader programs the PAT
  so index 1 = WC and maps the framebuffer pages with PWT set, at a dedicated
  virtual base (`0xffff900000000000`). Write-back caching would strand pixel
  writes in the CPU cache, invisible to the display controller.
- The kernel draws the QuartzOS splash (logo, wordmark, loading bar) and issues
  `sfence` to flush WC stores to VRAM.
- The logo is decoded and downscaled from `assets/logo.png` at build time
  (`kernel/build.rs`, `image` crate) into an embedded RGBA blob — no runtime PNG
  decoder. Text uses the `noto-sans-mono-bitmap` crate (no_std, anti-aliased).

> Note: a headless QEMU QMP `screendump` only reflects guest framebuffer writes
> reliably under TCG, not KVM (KVM dirty-tracking can leave the captured surface
> stale even though the pixels are in VRAM). `scripts/screenshot.sh` forces TCG.
> This is an emulator capture quirk, not an OS issue — the kernel reads its own
> pixels back as proof.

## Memory management (Phases 3–4)

- **Physical** (`pmm`): a bitmap frame allocator built from the boot memory map,
  one bit per 4 KiB frame, with a next-free hint and contiguous allocation. The
  low 1 MiB is reserved (real-mode/AP-trampoline space) and only `Usable`
  regions are ever handed out. A buddy allocator is a planned enhancement.
- **Virtual** (`vmm`): adopts the bootloader's page tables through an
  `OffsetPageTable` whose physical window is the HHDM, taking new page-table
  frames from the PMM. It offers map/unmap/protect/translate and a bump
  allocator of kernel virtual space for uncached device MMIO.

## Interrupts, APIC, and time (Phase 2)

- **ACPI**: a tiny hand-rolled MADT parser (no allocator needed) yields the
  Local APIC base, the I/O APIC base/GSI, the CPU APIC-ID list, and the keyboard
  GSI.
- **APIC**: the Local APIC (xAPIC MMIO, mapped uncached) is software-enabled;
  the Local APIC timer runs periodically at 250 Hz (vector 0x20), one tick per
  scheduling quantum. The keyboard
  is routed through the I/O APIC to vector 0x21; the legacy PICs are masked.
- **Clock**: the TSC and APIC timer are calibrated against a one-shot of the
  legacy PIT, giving a monotonic millisecond clock that paces the boot animation.
- **Keyboard**: the i8042 controller is initialized to raise IRQ 1; the handler
  reads scancodes from port 0x60.

## SMP (Phase 2)

Application processors are started with INIT-SIPI-SIPI pointing at a trampoline
(`kernel/src/trampoline.asm`, assembled by `build.rs`) copied to a reserved low
page. The trampoline walks 16 → 32 → 64-bit on the kernel's `CR3`, then calls a
Rust AP entry that loads the shared GDT (no TSS — the shared TSS is busy on the
BSP) and IDT, enables its Local APIC, records itself, and waits for the
scheduler to start. Then it gets its own GDT/TSS and SYSCALL entry stub,
becomes that CPU's idle thread and starts its timer (`smp.rs`, `percpu.rs`,
`sched.rs`). Bring-up is serial with a per-AP timeout, so the BSP never blocks.

## Processes and system calls (Phase 7)

The pieces, and where they live in `kernel/src/`:

| Module | Responsibility |
|--------|----------------|
| `sync.rs` | `IrqMutex`: spinlock that masks interrupts while held. Used for every lock reachable from interrupt context (scheduler, allocators, page tables, IPC, serial, input). Prevents the classic single-CPU deadlock where the timer interrupt spins on a lock its own CPU holds. |
| `kstack.rs` | Kernel stacks: 64 KiB per thread in a dedicated region, with an unmapped guard page, so overflows fault instead of corrupting memory. |
| `cpu.rs` | Enables SSE for user code; per-thread 512-byte FXSAVE areas, saved/restored on every switch so vector registers never leak between processes. |
| `gdt.rs` | GDT laid out for `SYSCALL`/`SYSRET`; TSS `RSP0` updated per switch. |
| `aspace.rs` | Per-process page tables. The kernel half is shared (all 256 kernel PML4 slots are pre-populated at boot, so a kernel mapping made at any time is visible in every address space). User pages are always 4 KiB, USER-flagged and W^X. Tear-down frees every user frame and page table. |
| `elf.rs` | Validating ELF64 loader (see ABI.md). Boot self-test feeds it five malformed images. |
| `bootfs.rs` | Read-only boot image: a ustar archive (`build/initrd.tar`) embedded in the kernel, holding `bin/*` and the files in `rootfs/`. |
| `sched.rs` | Preemptive round-robin at 250 Hz over kernel and user threads. States Running/Ready/Blocked/Sleeping/Dead, an idle thread that `hlt`s, real sleeping, per-thread CPU accounting. Threads that wake from a block or sleep go to the front of the run queue, so interactive work preempts CPU-bound work quickly. |
| `syscall.rs` | `SYSCALL` entry stub and dispatcher. Every user pointer is checked against the current page tables and copied before use. |
| `process.rs` | Process table, handle tables, threads, spawn/exit/wait/kill, memory mapping calls, process listing. |
| `futex.rs` | Futex wait queues keyed by (process, address); compare-and-sleep runs with interrupts off so a wake can't be lost. |
| `ipc.rs` | Channels, named ports, shared memory (see below). |
| `interrupts.rs` | An exception in ring 3 terminates that process (recorded as `ExitStatus { kind: FAULT }`); an exception in ring 0 is still a kernel bug that halts. |
| `terminal.rs` | The desktop terminal window: a VT-style emulator that runs `bin/shell` and talks to it over a channel. |
| `memfs.rs` | The `home/` tree in memory; counts changes and serializes/restores snapshots. |
| `pci.rs` | PCI configuration space (ports 0xCF8/0xCFC) and a full bus scan, logged at boot. |
| `ahci.rs` | SATA disks behind AHCI controllers: port takeover, IDENTIFY, polled READ/WRITE DMA EXT (64 KiB per command), FLUSH CACHE. ATAPI drives are skipped. |
| `homestore.rs` | Keeps `home/` on a data disk as checksummed snapshots in two alternating slots (header written last, cache flushed around it), so a crash or power cut always leaves a complete copy. Only empty disks or disks it formatted are touched. A kernel thread saves ~1 s after changes stop. |
| `xhci.rs` | USB 3 host controller: firmware handoff, command/event rings, enumeration on root ports and behind hubs, HID and video-class endpoints. One `usb` kernel thread owns it. |
| `usbhid.rs` | USB keyboards (boot protocol, repeat) and pointers (report descriptors parsed; relative mice and absolute tablets). |
| `uvc.rs` | USB video class: descriptors, stream negotiation, payload reassembly into frames, the newest-frame store behind `CAMERA_FRAME`. |
| `hda.rs` | Intel HD Audio: CORB/RIRB codec control, output and input path discovery, 48 kHz stereo DMA streams, the mixer thread (`audio`). |
| `widgets.rs` | Desktop widgets: layout, persistence, drawing from live data. |
| `power.rs` | ACPI shutdown (S5 from the DSDT's `\_S5_`, PM1 control from the FADT) and restart (FADT reset register, keyboard controller, triple fault), each after saving `home/`. |
| `desktop.rs` (window server) | Serves the window protocol on port `quartz.window`: program windows are shared-memory buffers composited with the same frosted chrome, shadows and animations as the built-in windows; input goes to the window under the pointer / with focus; settings are broadcast to all clients. |
| `cursor.rs` | Pointer sprites (arrow, hand, I-beam) rendered once per theme: AA shape, outline, soft shadow. |

**Life of a process.** `SPAWN` resolves a boot-image path, validates the ELF,
builds a fresh address space, maps each segment with its own permissions,
writes `argc/argv` onto a 256 KiB stack, and starts one thread that enters ring
3 with `iretq`. More threads join with `THREAD_CREATE` (stacks come from the
program; the SDKs map them with `VM_MAP` and a finishing thread unmaps its own
stack). The first thread to end the process (`EXIT`, a fault, `KILL`) records
the status and flags the others; each leaves at its next safe point, and only
the last one tears the process down, so the address space is never freed while
a thread could still run on it. A leaving thread switches to the kernel page
tables before it can be preempted. The process ends via `EXIT`, a CPU exception, or `KILL` from an
ancestor; its handles are closed, its address space is freed, and it waits as a
zombie (just an `ExitStatus`) until its parent calls `WAIT`. Orphans are
re-parented to the kernel and reaped automatically.

**Kill safety.** `KILL` only sets a flag and wakes the target. The target
terminates itself at a safe point: on its way back to ring 3 from a syscall or
a timer interrupt, or when a blocking call notices the flag. A process is never
torn down while it is half-way through kernel code.

**IPC.** Handles are the capability system: a process can only reach kernel
objects it holds a handle to.

- *Channels* are bidirectional, message-based (≤ 4096 bytes, 64 queued per
  direction), and can carry one handle per message, which is how capabilities
  move between processes. Closing the last handle to an end makes the other end
  see `PeerClosed` once its queue drains.
- *Ports* give a channel a system-wide name: a server registers `"name"`,
  clients `connect` and each gets a private channel to the server.
- *Shared memory* objects are frames that several processes map at once. Their
  pages are marked in the page tables so address-space tear-down leaves them to
  the object, which frees them when its last handle and mapping are gone.

**Why this shape.** It is the foundation the next layers need:

- A *userspace compositor* becomes a server on a port; each app connects,
  creates a shared-memory window buffer, sends its handle over the channel, and
  posts damage rectangles as messages.
- *Drivers* can move out of the kernel into processes that receive device
  handles.
- A *C/C++ SDK* only needs the documented register convention.
- *GPU work* later fits the same model: command buffers in shared memory,
  submission over a channel.

## Graphical apps (window protocol)

The compositor still runs inside the kernel (in the desktop thread), but apps
no longer do: Files, Notes, Settings, Calculator, Calendar, Paint, Clock and
Monitor are
ordinary user processes.

1. The app connects to `quartz.window`, creates a shared-memory buffer and
   sends `CREATE` with the buffer's handle attached.
2. It draws into the buffer with `libquartz::gui` and sends `PRESENT`.
3. The desktop reads the buffer straight from the shared frames when it
   composites, so presenting costs one small message, not a copy.
4. Input arrives as messages; the app blocks in `OBJECT_WAIT` between events,
   so an idle app uses no CPU.

Animations follow the desktop's settings. **Shared-element transitions**: a
window grows out of the dock or App Library icon that launched it and flies
back into its dock icon when closed; inside apps, elements move between views
(the Files folder icon flies into the header, a file tile grows into the
preview, the Settings highlight slides between rows). One switch in Settings
(or the sparkle button in Files) turns them off; turning off "Animations"
disables all motion.

Moving the compositor itself out of the kernel is the next step of this
design (see ROADMAP): the protocol is already the boundary.

**Current limits** (each is a planned extension, not a hidden shortcut):

- Up to 32 threads per process.
- Each process runs on one CPU for its whole life (no load balancing or
  migration yet); kernel threads, including the compositor, run on the boot CPU.
- No demand paging: all memory is mapped eagerly.
- Programs come only from the read-only boot image. `home/` is kept on a data
  disk as whole-tree snapshots (fine for the small amounts of data it holds
  today; every save rewrites everything). A real on-disk filesystem with
  per-file writes is Phase 9.
- Disk I/O is polled (no AHCI interrupts) and done by one kernel thread.
- The compositor and the Terminal emulator still run in the kernel; every
  other app is a process. (The kernel keeps its old built-in Calculator,
  Clock and Monitor only as a fallback if the program can't start.)
- Program windows have a fixed size (no resize/maximize yet).
- No users or permissions beyond the handle model and ancestor-only `KILL`.
- SMEP/SMAP are not enabled yet; user pointers are validated in software.
- No GPU driver: compositing is done by the CPU into the UEFI framebuffer.
- Windows `.exe` programs can't run: that needs a PE loader plus a Win32
  compatibility layer (what Wine is), which is a separate multi-year project.

## Coding standards

- Safe Rust by default; `unsafe` is confined to hardware/MMIO/boundary code and
  carries a `# Safety` note explaining the invariants it relies on.
- One concept, one module. Hardware interfaces are typed, not magic numbers.
- No `std`, no allocation in the kernel until the heap exists (Phase 5); the
  bootloader may allocate through firmware before exit.
