# Roadmap

The long game: a fast, secure, beautiful OS with a native desktop. Each phase
ends in something that runs and can be tested, not just code.

Legend: ✅ done · 🚧 in progress · ⬜ not started

---

## ✅ Phase 1 — Boot and "Hello World"

- ✅ Our own UEFI bootloader (no Limine/GRUB).
- ✅ Load the kernel ELF, build page tables, hand off a boot-info struct.
- ✅ Higher-half kernel entry, stack, CPU state.
- ✅ Serial logging (COM1).
- ✅ Print kernel boot information (memory map, framebuffer, ACPI RSDP).
- ✅ Framebuffer: set the GOP mode, map it write-combining (PAT), paint pixels.
- ✅ QuartzOS boot splash: gem logo on white, wordmark, loading bar.

**Deliverable met:** it boots, prints to serial and screen, shows the branded
splash, and reports the firmware memory map.

## ✅ Phase 2 — CPU and interrupt management

- ✅ GDT (and TSS with an IST stack for double faults).
- ✅ IDT.
- ✅ Exception handling (breakpoint recovers; serious faults report and halt).
- ✅ Deliberate crash caught cleanly (`int3` self-test continues past the fault).
- ✅ Hardware interrupt handlers: APIC timer (100 Hz) and PS/2 keyboard (IRQ 1).
- ✅ CPU feature detection (CPUID: vendor, APIC, x2APIC, TSC, SSE2).
- ✅ APIC support: Local APIC + I/O APIC, PIT-calibrated TSC clock + timer.
- ✅ Multicore (SMP) initialization: APs brought up via INIT-SIPI-SIPI (3/3
  online under `-smp 4`).

**Deliverable met:** faults are handled, the timer and keyboard deliver
interrupts, and all cores come online.

> The APIC timer gives the boot splash a real wall-clock timeline, so the
> animation runs for a fixed duration regardless of host speed.

## ✅ Phase 3 — Physical memory manager

- ✅ Parse the firmware memory map from `BootInfo`.
- ✅ Physical page allocation: bitmap allocator (single + contiguous frames).
- ✅ Memory reservation (low 1 MiB, bitmap region, kernel/bootloader memory).
- ✅ Allocation tracking + stress test (2,000,000 alloc/free, no leak).
- ⬜ Buddy allocator (planned enhancement over the bitmap).

**Deliverable met:** robust physical frame allocation, verified by a stress test.

## ✅ Phase 4 — Virtual memory manager

- ✅ Page-table management (adopts the bootloader tables via an offset mapper).
- ✅ Kernel memory mapping: map/unmap/translate, plus uncached MMIO mapping.
- ✅ Memory protection (W^X, per-page flag updates), verified by a self-test.
- ✅ Page-fault handler (reports faulting address + error code).
- ⬜ Per-process user address spaces and isolation (arrive with processes,
  Phase 7).

**Deliverable met:** full control over kernel virtual memory.

## ✅ Phase 5 — Kernel heap and allocation

- ✅ Kernel heap allocator (`linked_list_allocator` as the `#[global_allocator]`).
- ✅ Heap region mapped from PMM frames; `Box`/`Vec`/`String`/`format!` work.
- ✅ Freeing/reuse exercised at boot.
- ⬜ Dedicated leak detection and OOM strategy (basic OOM aborts for now).

**Deliverable met:** the kernel can allocate dynamically; verified at boot.

## 🚧 Phase 6 — Scheduler and multitasking

- ✅ Threads with guard-paged kernel stacks and per-thread FPU/SSE state.
- ✅ Context switching (callee-saved regs, RFLAGS, RSP, CR3; FXSAVE/FXRSTOR).
- ✅ Preemptive round-robin at 250 Hz over kernel and user threads; wake-up
  boost for threads returning from a block or sleep.
- ✅ Blocking, sleeping, an idle thread that halts, per-thread CPU accounting.
- ✅ Interrupt-safe locks (`IrqMutex`) for everything shared with interrupt
  context; IPC wait queues.
- ⬜ General-purpose mutex/condvar/semaphore for user programs (needs threads).
- ⬜ Multicore scheduling (APs are online but idle; needs per-CPU data,
  per-core run queues, TLB shootdown IPIs).

**Deliverable (core) met:** stable preemptive multitasking on the BSP.

## 🚧 Phase 7 — Processes and system calls

Implemented and tested (see [TESTING.md](TESTING.md)):

- ✅ Ring 3 user mode; `SYSCALL`/`SYSRET` with a GDT laid out for them.
- ✅ One address space per process; shared kernel half without the USER bit;
  W^X on every user page; per-process memory cap; full tear-down on exit.
- ✅ Exceptions in user mode kill only that process (11 fault kinds tested).
- ✅ Stable, versioned syscall ABI v1 (23 calls) in the `quartz_abi` crate,
  specified in [ABI.md](ABI.md). All user pointers validated and copied.
- ✅ Validating ELF64 loader (W^X, bounds, overlap and entry checks).
- ✅ Process lifecycle: spawn with argv + bootstrap handle, exit codes, fault
  reports, wait/reap, ancestor-only kill at safe points, orphan re-parenting.
- ✅ IPC: channels with handle transfer, named service ports, shared memory.
- ✅ Read-only boot filesystem (ustar initrd) holding the programs.
- ✅ Rust SDK (`user/libquartz`): entry macro, growable heap, typed syscalls,
  IPC types, console I/O.
- ✅ First applications: `shell` (line editing, history, background jobs,
  Ctrl-C, foreground relay), `hello`, `spin`, `echod`/`ping`, `fault`,
  `selftest` (56 checks). The desktop Terminal runs the shell as a process.
- ✅ Desktop Monitor shows real processes and measured CPU share; Files browses
  the boot image.

Not done yet:

- ⬜ Threads inside a process (one thread per process today).
- ⬜ Processes on more than one core.
- ⬜ Demand paging, copy-on-write, memory-mapped files.
- ⬜ Waiting on several objects at once (the shell polls its jobs).
- ⬜ C/C++ SDK and libc.
- ⬜ SMEP/SMAP hardware enforcement of the user/kernel boundary.
- ⬜ User accounts and per-service permissions on ports.

**Deliverable met:** independent, isolated user processes that communicate.

### Next, in order

1. **Wait on multiple objects** (`object_wait` over channels, ports, process
   exit), so servers and the shell block instead of polling.
2. **Threads** within a process, plus futex-style user synchronization.
3. **Userspace compositor service**: a `compositor` port; apps send a
   shared-memory window buffer and damage rectangles; move the desktop out of
   the kernel piece by piece, starting with the Terminal.
4. **Multicore scheduling** (per-CPU data via `swapgs`, run queues, IPIs).
5. **C SDK**: header generated from `quartz_abi`, syscall stubs, a small libc.
6. Then Phase 8 drivers (PCI, xHCI/USB HID for real hardware, AHCI/NVMe) and
   Phase 9 storage/VFS.

## ⬜ Phase 8 — Hardware abstraction and drivers

- PCI/PCIe discovery, USB.
- Keyboard and mouse, storage controllers.
- Display framebuffer, ACPI.
- Audio and network foundations.

**Deliverable:** initial hardware support.

## ⬜ Phase 9 — Storage and filesystem

- Block-device interface and filesystem abstraction (VFS).
- File permissions, directories, persistent storage.

**Deliverable:** a working filesystem.

## ⬜ Phase 10 — Networking

- Network device abstraction, Ethernet.
- IPv4/IPv6, TCP/UDP, DNS, socket API.

**Deliverable:** internet connectivity.

## ⬜ Phase 11 — Userspace ecosystem

- C/Rust ABI compatibility, standard library, dynamic linker.
- Shell, process utilities, package management, application runtime.

**Deliverable:** native applications can run.

## ⬜ Phase 12 — Graphics subsystem

- Framebuffer and graphics abstraction, 2D rendering engine.
- Window management, input event system, compositor.
- GPU driver architecture.

**Deliverable:** a graphical desktop.

## ⬜ Phase 13 — Desktop experience

- Desktop shell, window manager, launcher, file manager.
- Settings, notifications, system monitor.
- Themes and animations.

**Deliverable:** a complete desktop environment.

## ⬜ Phase 14 — Security and reliability

- Capability-based permissions, secure process isolation, sandboxing.
- Secure boot integration, cryptographic services.
- Security auditing and recovery mechanisms.

**Deliverable:** a security-reviewed OS.

## ⬜ Phase 15 — Production engineering

- Installer, update system, recovery environment.
- Hardware compatibility testing, performance optimization.
- Accessibility, documentation, release engineering.

**Deliverable:** a shippable OS.

---

### Guiding targets

Smoothness and polish are features, not afterthoughts. The bar is the feel of
iOS/macOS/Windows: predictable low-latency input, buttery animations, strong
isolation, and a consistent native design system. Those goals shape the
scheduler (Phase 6), the compositor (Phase 12), and the desktop (Phase 13).
