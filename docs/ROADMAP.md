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
- ✅ Futex-based mutex and condition variable for user programs (Rust
  `libquartz::sync`, C `q_mutex`/`q_cond`), ABI v3.
- ✅ Multicore scheduling: every CPU runs the scheduler from its own timer,
  with its own TSS, SYSCALL entry and run queue. Each process is placed on
  one CPU (the least busy, APs first) and stays there, so no TLB shootdowns
  are needed; wakeups for an idle CPU send it a reschedule IPI. Kernel
  threads (desktop, drivers) stay on the BSP. No load balancing yet.
- ✅ Real-PC boot fixes: on-screen boot log (and panics) before the splash,
  PIT calibration with a timeout and a CPUID TSC fallback, x2APIC mode,
  RAM above 4 GiB mapped, heap sized to the screen.
- ✅ Big screens: drawn at native resolution (sharp); from 1000 rows the
  desktop defaults to larger text and dock, a 96 px lock clock, and 1.25x
  window sizes. Only 4K-class screens are scaled (exact 2x).
- ✅ Task Manager (processes with End task, per-core CPU, memory modules via
  SMBIOS, disks, display, PCI list; `HW_INFO` syscall), all RAM used (was 4 GiB),
  lock screen redesign (Urbanist clock, swipe up), six launcher styles (dock
  bottom/top, Edge Rail left/right, Workbench, App Shelf), three window-open
  animations, frosted app windows with transparency and blur settings,
  pointer size, Windows-key shortcuts, eight built-in wallpapers, Files rebuilt
  (tabs, split view, search, previews, viewer, copy/move).
- ⬜ Not done yet, honestly: Wi-Fi (Intel AX201 needs a firmware-loading
  driver), Bluetooth, NVMe, networking/TCP-IP, a browser, PDF/Office viewers,
  .exe support, a real on-disk filesystem, user accounts, laptop digital
  microphones (need the Smart Sound DSP firmware), GPU acceleration.

- ✅ I2C touch input (polled): Intel LPSS DesignWare I2C + HID over I2C;
  Precision Touchpads in multi-touch mode with tap, two-finger tap, two-finger
  scroll, click and drag; touch screens and pens. Probes the usual addresses
  (no AML interpreter yet). PS/2 bytes are routed by the status AUX bit and
  also polled. Diagnostics in home/input.log. Not yet confirmed on hardware.
- ✅ Lock screen is a frosted sheet that lifts off on unlock (dock rises) and
  drops back when locking.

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

Added in ABI v2:

- ✅ `OBJECT_WAIT`: block on up to 32 channels/ports with a timeout. The
  shell, `echod` and every GUI app block instead of polling.
- ✅ Writable `home/` filesystem (in RAM until there is a disk driver):
  mkdir, write, append, delete; shell `mkdir/touch/write/rm`.
- ✅ Window protocol: GUI programs are separate processes that draw into
  shared memory; the desktop composites them and routes input to them.
- ✅ Rust GUI SDK (`libquartz::gui`) and real apps as processes:
  **Files**, **Notes**, **Settings**, and (v3) **Calculator** (six modes:
  basic with memory and history, scientific expressions, unit converter,
  programmer HEX/DEC/OCT/BIN, money, dates), **Calendar** (month view, events
  saved in `home/.config/calendar.txt`), **Paint** (brush, eraser, shapes,
  fill, undo; saves 24-bit BMP files to `home/Pictures`), **Clock** (analog and
  digital clock, stopwatch with laps, countdown timer with a notification)
  and **Monitor** (CPU graph, memory, sortable process table).
- ✅ **Camera** (live viewfinder, shutter sound, timer, filters, zoom, mirror,
  grid, 480p/720p), **Photos** (library, viewer, editor), **Music** (WAV
  player and voice recorder).
- ✅ Desktop widgets (Clock, Calendar, System, Notes, Storage): edit mode,
  drag, resize, saved layout.
- ✅ Resizable and maximizable windows, right-click menus everywhere, the
  QuartzOS icon set.
- ✅ UI pass: QuartzOS window controls (one capsule with line glyphs, app
  icon + title on the left), floating Control Centre (Do Not Disturb, Night
  Light, Mute, Lock; brightness and volume sliders; Settings, Restart, Shut
  Down), floating notification centre (app icons, ages, dismiss, click to
  open the app), plain lock screen.
- ✅ Settings rebuilt: accent, wallpaper from your pictures, reduce
  transparency, text size and bold text (applied to every app and the
  desktop), brightness, night light, volume, mute, test sound, microphone
  level, Do Not Disturb, banners, dock size, motion, 12/24-hour clock,
  widgets, pointer speed and style, auto-lock, storage use, running apps,
  About; sidebar search.
- ✅ C/C++ SDK (`sdk/c`): header, crt0, libc subset, C++ runtime; C and C++
  example programs in the boot image.
- ✅ Mouse wheel (IntelliMouse) forwarded to apps.
- ✅ Kernel watchdog reports a kernel thread stuck for 2 s with its RIP.

Added in ABI v3:

- ✅ Threads inside a process (up to 32): `THREAD_CREATE`/`THREAD_EXIT`;
  `EXIT`, a fault or `KILL` ends every thread; the last thread tears the
  process down. `PROC_LIST` reports the thread count.
- ✅ Futexes (`FUTEX_WAIT` with timeout, `FUTEX_WAKE`) keyed per process.
- ✅ `TIME_NOW` (RTC date and time), `CPU_TIMES` (scheduler tick counters) and
  the window protocol's `NOTIFY` (apps post notifications).
- ✅ Rust `thread::spawn`/`Builder`/`join`, `sync::Mutex`/`Condvar`; the heap
  and console input are thread-safe. C: `q_thread_spawn`/`q_thread_join`,
  `q_mutex`, `q_cond`, thread-safe `malloc` and `printf`.

Not done yet:

- ⬜ Processes on more than one core.
- ⬜ Demand paging, copy-on-write, memory-mapped files.
- ⬜ Waiting on process exit directly (the shell watches the child's console
  channel and checks with a non-blocking `WAIT`).
- ⬜ Full libc (stdio `FILE*`, locale, floating-point printf) and a C++
  standard library; exceptions/RTTI.
- ⬜ SMEP/SMAP hardware enforcement of the user/kernel boundary.
- ⬜ User accounts and per-service permissions on ports.

**Deliverable met:** independent, isolated user processes that communicate,
including graphical apps.

### Next, in order

1. ~~Threads within a process, plus futex-style user synchronization~~ (done, ABI v3).
2. **Userspace compositor**: move compositing out of the desktop thread into a
   `compositor` process (the window protocol is already the boundary), then
   the Terminal emulator (the last built-in app).
3. ~~Multicore scheduling~~ (done; next: moving threads between CPUs to
   balance load, and rendering the compositor on several cores).
4. **Window resizing** in the protocol (new buffer on resize).
5. Phase 8 drivers: ~~PCI enumeration~~, ~~AHCI~~, ~~xHCI + USB HID~~, USB hubs, NVMe.
6. Phase 9: a real on-disk filesystem (today `home/` is persisted as
   whole-tree snapshots), a VFS, installing programs to disk.
7. GPU: virtio-gpu first (QEMU), then VMware SVGA (VirtualBox).

### Out of scope for now (explicitly)

- **Running Windows `.exe` programs.** That needs a PE loader and a
  reimplementation of the Win32 API (Wine is ~20 years of work). Not planned
  before QuartzOS has its own complete userspace.
- **Qt/QML.** Needs a full libc and C++ standard library (threads now exist),
  and an OpenGL/Vulkan driver for Qt Quick's GPU features. Revisit after items
  3 and 7 above and a libc port (e.g. a newlib or musl port).

## 🚧 Phase 8 — Hardware abstraction and drivers

- ✅ PCI bus scan (configuration space via ports 0xCF8/0xCFC).
- ✅ AHCI SATA driver: polled DMA reads/writes, cache flush; tested on QEMU's
  ICH9 AHCI and VirtualBox's IntelAhci.
- ✅ ACPI power: shutdown (S5) and restart, from the Control Center or the
  shell's `shutdown`/`restart`.
- ✅ PS/2 keyboard and mouse (with wheel), UEFI GOP framebuffer.
- ✅ USB: xHCI host controller driver (firmware handoff, root-port
  enumeration, hot-plug) with HID keyboards (boot protocol, key repeat) and
  mice/tablets (report descriptors parsed; relative and absolute). Works on
  machines with no PS/2 controller (tested in QEMU with `i8042=off`).
- ✅ USB hubs (USB 2 and 3, transaction translators), tested with a keyboard
  behind a hub.
- ✅ USB video class cameras: descriptor parsing, probe/commit, bulk and
  isochronous streaming, frame reassembly (MJPEG and YUY2). The VirtualBox
  VM passes the host webcam through (Extension Pack, `scripts/vbox-webcam.ps1`).
- ✅ Intel HD Audio: codec path discovery, speakers/headphones and microphone,
  a kernel mixer for all programs, system volume.
- ✅ USB mass storage: bulk-only transport with SCSI commands (INQUIRY,
  TEST UNIT READY, READ CAPACITY, READ/WRITE(10), SYNCHRONIZE CACHE), stall
  and reset recovery; other threads use the disks through a request queue
  (`usbstore`). Tested in QEMU with `usb-storage`.
- 🚧 Intel Smart Sound laptops (e.g. ThinkPad X1 Yoga Gen 6): the controller
  is driven in HD Audio legacy mode with every speaker and headphone pin
  enabled, but playback is not confirmed on that machine yet; its built-in
  digital microphones need the DSP firmware and do not work.
- ⬜ NVMe; Wi-Fi and Bluetooth; interrupts for disks, USB and audio (all
  polled today); network.

**Deliverable:** initial hardware support.

## 🚧 Phase 9 — Storage and filesystem

- ✅ Installer: the Installer app (and `install` in the shell) puts QuartzOS on
  a SATA, NVMe or USB disk, in unallocated space next to another system or
  over the whole disk: a 256 MiB FAT32 boot partition with the loader, a
  home partition (optionally with the live session's files), the GPT
  written last; no firmware boot entry is written (no NVRAM writes, ever),
  the firmware's F12 menu lists the disk. Tested in QEMU (NVMe and SATA, next to a Windows-style layout);
  not yet on a real laptop.
- ✅ NVMe driver (polled, one I/O queue).
- ✅ `home/` persists on a data disk (crash-safe snapshots, two slots,
  CRC32-checked, flushed before power-off): a SATA disk, or the QuartzOS
  home partition (GPT type 51A27205-3D0A-4F2E-9C62-0E5B7A1D4C33) that
  `scripts/make-usb.ps1` puts on the boot stick. Log files stay in memory.
- ⬜ Block-device interface and filesystem abstraction (VFS).
- ⬜ A real on-disk filesystem with per-file writes; file permissions.

**Deliverable:** a working filesystem.

## 🚧 Phase 10 — Networking

- ✅ Network device abstraction (`kernel/src/net.rs`): Ethernet, ARP, IPv4,
  ICMP echo, UDP, a DHCP client, a DNS resolver and a client-side TCP
  (in-order receive, retransmit on timeout).
- ✅ Drivers: Intel e1000 family (QEMU, VirtualBox, older Intel desktop
  NICs) and USB network adapters over xHCI: RNDIS (Android USB tethering),
  CDC-ECM and CDC-NCM (USB Ethernet dongles, newer phones). Tested in QEMU
  with e1000 and usb-net (RNDIS).
- ✅ Syscalls 64-70 (net info, resolve, ping, TCP connect/send/recv/close);
  `libquartz::net` with an HTTP/1.0 client; shell `net`, `ping`, `host`,
  `get`; Settings > Network shows interfaces; top bar globe when online.
- ✅ HTTPS: an own TLS 1.3 client (`user/libquartz/src/tls/`): X25519 and
  P-256 key exchange, ChaCha20-Poly1305, AES-128-GCM and AES-256-GCM,
  certificate chains checked (ECDSA P-256/P-384, RSA PSS and PKCS #1) against
  the Mozilla root certificates, host name and dates. `get https://...` works.
- ⬜ TLS 1.2-only servers, IPv6, a TCP server side, sockets for Linux and C
  programs.
- ✅ iPhone/iPad USB tethering (Apple's protocol, like Linux ipheth); not
  yet tested on a phone. The phone may first ask to trust the computer.
- 🚧 Wi-Fi, full driver written, not yet run on the laptop (QEMU has no
  Intel Wi-Fi to emulate): `iwl.rs` boots Intel's firmware through context
  info and runs the RX/command/TX queues; `wifi.rs` sends the firmware's
  setup commands (init, antennas, coexistence, power, PHY/MAC/binding/
  station contexts, TX queue, session protection), finds networks by
  listening on every channel, joins open and WPA2-Personal networks (auth,
  association, 4-way handshake, group rekeying) and carries IP traffic with
  CCMP done in software (`wpa.rs`, checked against reference crypto). The
  network is remembered and rejoined at start. Terminal `wifi`, Settings >
  Network list with password entry. Not yet: WPA3/SAE, enterprise, 802.11n/
  ac/ax rates, power saving, roaming.

**Deliverable:** internet connectivity.

## 🚧 Phase 11 — Userspace ecosystem

- C/Rust ABI compatibility, standard library, dynamic linker.
- Shell, process utilities, package management, application runtime.
- ✅ Linux compatibility (`kernel/src/linux.rs`): unmodified x86-64 Linux
  programs run, statically or dynamically linked (glibc's loader, libc and
  libm ship in the boot image). About 150 Linux system calls: files over
  QuartzOS storage (`/home`, `/tmp`, `/etc`, `/dev/null`, `/dev/tty` ...),
  a terminal line discipline, pipes, `fork`/`execve`/`wait4`, `#!` scripts,
  threads (`clone`, futexes, TLS), `mmap`/`brk`/`mprotect`, `poll`/`select`.
  BusyBox provides the Linux tools and shell (`linux` in the Terminal, or a
  tool name such as `grep`). Programs in `home/` without the QuartzOS marker
  run as Linux programs.
- ✅ Linux layer grown for big programs: memory on demand (areas filled on
  first touch, so terabyte reservations cost nothing), memfd and /dev/shm
  shared memory with seals, Unix socket pairs with descriptor passing,
  epoll, eventfd, TCP sockets over the QuartzOS stack, a DNS shim, /proc
  and /sys basics, W+X pages for JIT compilers.
- ✅ Google Chrome (official headless build) runs and renders pages to
  pictures: `chrome <link>` saves home/Pictures/chrome.jpeg. No Chrome
  window yet (needs a display server: X11/Wayland).
- ✅ FFmpeg runs (every common video/audio format); the Videos app uses it.
- ✅ Apps archive: `\\QUARTZOS\\APPS.TAR` on the boot drive (Chrome, FFmpeg,
  their libraries, fonts), loaded by the bootloader, copied by the installer.
- ⬜ Linux: signal handlers, a display server for Chrome's window, Wine.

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

- ✅ Hardware write guard (`kernel/src/hwguard.rs`): every port, MSR and PCI
  configuration write and every MMIO mapping goes through an allow list.
  Never written: UEFI variables (no runtime services are called at all),
  SPI flash / LPC / SMBus / host bridge, the embedded controller and Super
  I/O ports, CMOS outside the clock registers, MSRs other than APIC /
  syscall / PAT, I2C EEPROM addresses. Blocked writes are logged.
- ✅ Safe mode (press S at the loader): no audio, touch, camera or NVMe
  drivers. Read-only CPU temperature watchdog (shuts down at TjMax - 3).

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
