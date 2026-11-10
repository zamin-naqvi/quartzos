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
- ✅ Paint the framebuffer.
- ⬜ GDT / IDT / deliberate-crash handling — moved into Phase 2.

**Deliverable met:** it boots, prints to serial and screen, and reports the
firmware memory map.

## 🚧 Phase 2 — CPU and interrupt management

- GDT (and TSS).
- IDT.
- Exception handling (and a deliberate crash that is caught cleanly).
- Hardware interrupt handlers.
- CPU feature detection (CPUID).
- APIC (local + I/O) support.
- Multicore (SMP) initialization.

**Deliverable:** faults are handled, interrupts are routed, all cores are up.

## ⬜ Phase 3 — Physical memory manager

- Parse the firmware memory map from `BootInfo`.
- Physical page allocation (bitmap first, then a buddy allocator).
- Page reclamation and memory reservation.
- Allocation tracking and fragmentation testing.

**Deliverable:** robust physical frame allocation.

## ⬜ Phase 4 — Virtual memory manager

- Page tables and per-address-space management.
- Kernel and user memory mapping.
- Page-fault handling and memory protection.
- Address-space isolation.

**Deliverable:** full control over virtual memory.

## ⬜ Phase 5 — Kernel heap and allocation

- Kernel heap allocator (`GlobalAlloc`).
- Allocation strategies, freeing/reuse, alignment.
- Leak detection and out-of-memory handling.

**Deliverable:** stable kernel allocation system (allocate/free millions of
times with no leaks or corruption).

## ⬜ Phase 6 — Scheduler and multitasking

- Thread representation and context switching.
- Scheduling algorithms and preemption.
- Thread synchronization and timers.
- Multicore scheduling.

**Deliverable:** stable concurrent execution.

## ⬜ Phase 7 — Processes and system calls

- Process management and user mode.
- System-call interface and process isolation.
- Executable loading and IPC.

**Deliverable:** independent user processes.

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
