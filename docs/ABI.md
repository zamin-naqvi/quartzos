# QuartzOS Application Binary Interface — version 3

This is the contract between the kernel and user programs. The Rust
definitions live in [`abi/src/lib.rs`](../abi/src/lib.rs) (crate `quartz_abi`),
which both the kernel and the SDKs compile against. If this document and that
crate ever disagree, the crate is the truth and this document has a bug.

## Stability rules

1. Syscall numbers, error codes, flag bits, and struct layouts in a released
   ABI version are **frozen**. They are never renumbered, repurposed, or reused.
2. New functionality gets **new syscall numbers**. Structs only ever grow by
   **appending** fields; the kernel never writes more bytes than the documented
   size of the version a program was built for.
3. `ABI_VERSION` (currently **3**) increases with every addition. v2 added
   `OBJECT_WAIT`, the writable `home/` filesystem calls, and the window
   protocol. v3 added threads (`THREAD_CREATE`, `THREAD_EXIT`), futexes
   (`FUTEX_WAIT`, `FUTEX_WAKE`), `TIME_NOW`, `CPU_TIMES`, `POWER`, the window protocol's
   `NOTIFY`, and the thread count in `ProcInfo` (the field
   that was `_reserved`, always 0 before). Every earlier call is unchanged.
   Programs can read the version from `SYS_INFO` and refuse to run on an
   older kernel.
4. Every program runs under the same rules; there is no private syscall that
   only "system" programs may use. Privilege comes from **handles** (see IPC).

## Executable format

- ELF64, little-endian, `EM_X86_64`, type `ET_EXEC` (statically linked,
  non-PIE). No dynamic linking or relocations in v1.
- Loadable segments must lie in `[0x10000, 0x80_0000_0000)`, must not overlap
  at page granularity, and must satisfy `vaddr % 4096 == offset % 4096`.
- **W^X is mandatory**: a segment flagged both writable and executable is
  rejected. Pages are mapped R, RW (non-executable) or RX.
- The entry point must lie inside an executable segment.
- The SDK links programs at `0x400000` with [`user/linker.ld`](../user/linker.ld).

Anything that fails these checks makes `SPAWN` return `NotExecutable`; nothing
is mapped.

## Process entry

The kernel starts the program at its ELF entry point in ring 3 with:

| register | value |
|----------|-------|
| `rdi` | `argc` |
| `rsi` | `argv`: array of `argc` pointers to NUL-terminated UTF-8 strings, then a null pointer. `argv[0]` is the resolved program path (e.g. `bin/hello`). |
| `rdx` | bootstrap handle, or `0` |
| `rsp` | 16-byte aligned, inside a 256 KiB stack below `0x7fff_fff0_0000` |
| `rflags` | `IF=1`, everything else clear |
| others | zero |

There is no return address: the entry point must end with `EXIT`. (The SDK's
`entry!` macro handles alignment and calls `EXIT` with `main`'s return value.)

## Address-space layout (user half)

| range | use |
|-------|-----|
| `0x0 – 0xffff` | never mapped (null-pointer guard) |
| `0x40_0000 –` | program image |
| `0x100_0000_0000 – 0x1000_0000_0000` | heap region (SDK maps it with `VM_MAP` + address hint) |
| `0x2000_0000_0000 – 0x7000_0000_0000` | kernel-placed `VM_MAP` / `SHM_MAP` mappings |
| `0x7fff_ffec_0000 – 0x7fff_fff0_0000` | initial stack, 256 KiB; the page below it (`0x7fff_ffeb_f000`) stays unmapped as a guard |
| `≥ 0x7fff_ffff_f000` | never mapped |

The upper half of every address space holds the kernel, mapped without the
user bit: any access from ring 3 faults.

## Calling convention

- Instruction: `syscall`.
- `rax` = syscall number. Arguments in `rdi, rsi, rdx, r10, r8, r9` (note
  `r10`, not `rcx`, which the CPU overwrites).
- Result in `rax`. Values in `-4095..=-1` are errors (`-code`, see below);
  everything else is success.
- `rcx` and `r11` are clobbered by the CPU. All other registers, including the
  stack pointer, are preserved.
- Pointers must point into the caller's own mapped user memory; output buffers
  must be writable. Otherwise the call fails with `BadAddress` — the kernel
  never faults on a bad user pointer. The kernel copies arguments in before
  acting on them, so changing a buffer during a call cannot affect its result.

## Error codes

| code | name | meaning |
|-----:|------|---------|
| 1 | `InvalidArgument` | malformed or out-of-range argument |
| 2 | `BadAddress` | pointer not valid user memory (or not writable for outputs) |
| 3 | `NoMemory` | out of physical memory or address space |
| 4 | `NotFound` | no such file, program, or service |
| 5 | `BadHandle` | handle not open in this process |
| 6 | `WouldBlock` | non-blocking call found nothing to do |
| 7 | `PeerClosed` | the other end of a channel is closed (and its queue drained) |
| 8 | `QueueFull` | receiver's queue holds `CHANNEL_QUEUE_DEPTH` messages |
| 9 | `BufferTooSmall` | message longer than the buffer; it stays queued |
| 10 | `AlreadyExists` | name taken, or address already mapped |
| 11 | `NotExecutable` | file is not a valid ABI v1 executable |
| 12 | `NoSuchProcess` | no live process with that pid |
| 13 | `PermissionDenied` | e.g. killing a process that is not your descendant |
| 14 | `UnknownSyscall` | syscall number not defined |
| 15 | `LimitReached` | per-process limit (handles, memory, processes) |
| 16 | `WrongHandleType` | handle refers to a different kind of object |
| 17 | `Interrupted` | a blocking call was cut short because the process is being killed |
| 18 | `TooLarge` | message or argument above its maximum size |

## System calls

`NONBLOCK = 1` is the only flag bit for the calls that take `flags`.

### Process and time

| nr | name | arguments | returns |
|---:|------|-----------|---------|
| 0 | `DEBUG_LOG` | `ptr, len` (≤ 64 KiB) | 0. Writes to the kernel log (serial port), prefixed with the pid. |
| 1 | `EXIT` | `code: i32` | does not return. Ends the whole process, every thread included. |
| 2 | `YIELD` | — | 0 |
| 3 | `SLEEP_MS` | `ms` | 0. Sleeps at least `ms`, rounded up to timer ticks (4 ms). |
| 4 | `CLOCK_MS` | — | monotonic milliseconds since boot |
| 5 | `GETPID` | — | pid |
| 6 | `SPAWN` | `path_ptr, path_len, args_ptr, args_len, handle` | child pid. `path` is a boot-image path or a bare name looked up in `bin/`. `args` are NUL-separated (argv[1..]). `handle` (0 = none) is **moved** into the child as its bootstrap handle: closed in the caller on success, untouched on failure. |
| 7 | `WAIT` | `pid, status_ptr (0 = ignore), flags` | 0 and fills `ExitStatus`; reaps the child. Only the parent may wait. `NONBLOCK` returns `WouldBlock` while it runs. |
| 8 | `KILL` | `pid` | 0. Only for descendants, never yourself. Every thread of the target ends at its next safe point (return to user mode); blocked calls return `Interrupted`. |
| 9 | `PROC_LIST` | `buf_ptr, cap` | total process count; fills up to `cap` `ProcInfo` records |
| 10 | `SYS_INFO` | `info_ptr` | 0 and fills `SysInfo` |

### Memory

| nr | name | arguments | returns |
|---:|------|-----------|---------|
| 11 | `VM_MAP` | `addr_hint, size, flags` | address of zeroed memory, size rounded up to 4 KiB. `flags`: bit 0 `VM_WRITE`. Never executable. With a non-zero hint the mapping is placed exactly there (`AlreadyExists` if occupied; hints must be ≥ the heap base). Max 256 MiB per call. |
| 12 | `VM_UNMAP` | `addr, size` | pages removed. Only regions from `VM_MAP`/`SHM_MAP`; a shared-memory mapping must be removed whole. |

A process may hold at most 32768 user pages (128 MiB) including image and stack.

### Threads and futexes (v3)

| nr | name | arguments | returns |
|---:|------|-----------|---------|
| 13 | `THREAD_CREATE` | `entry, stack_top, arg` | thread id. Starts a thread of the calling process in ring 3 at `entry` with `rdi = arg`, `rsp = stack_top` (16-byte aligned, no return address) and every other register zero. The caller provides the stack (e.g. from `VM_MAP`). At most `MAX_THREADS` (32) live threads per process, the first one included; more is `LimitReached`. |
| 14 | `THREAD_EXIT` | `code: i32` | does not return. Ends the calling thread. When the last thread of a process ends this way, the process exits with `code`. |
| 15 | `FUTEX_WAIT` | `addr, expected: u32, timeout_ms` | If the `u32` at `addr` still equals `expected`, sleeps until a `FUTEX_WAKE` on `addr` (returns 0) or the timeout (returns 1); `u64::MAX` waits forever. If the value differs, returns `WouldBlock` at once. The compare and the sleep are atomic with respect to `FUTEX_WAKE`. `addr` must be 4-byte aligned (`InvalidArgument`) and mapped (`BadAddress`). Wakeups may be spurious: re-check the condition. |
| 16 | `FUTEX_WAKE` | `addr, count` | number of threads woken (at most `count`). |
| 17 | `TIME_NOW` | `out_ptr` | 0 and fills `DateTime` from the real-time clock, as the firmware keeps it (no time zones yet). |
| 18 | `CPU_TIMES` | `out_ptr` | 0 and fills `CpuTimes`: ticks since boot in total, in the idle thread, and in kernel threads. CPU use over an interval is `1 - Δidle / Δtotal`; a process's share is `ΔProcInfo::cpu_ticks / Δtotal`. |
| 50 | `AUDIO_WRITE` | `ptr, count` | samples taken. Queues interleaved stereo `i16` at 48 kHz for playback (mixed with other programs, scaled by the system volume); at most 0.5 s is queued per process. `NotFound` without a sound device. |
| 51 | `AUDIO_READ` | `ptr, cap` | samples copied (48 kHz stereo `i16`) from the microphone. The first call starts recording; it stops when nobody has read for 1.5 s. |
| 52 | `AUDIO_INFO` | `out_ptr` | 0 and fills `AudioInfo`. |
| 53 | `CAMERA_INFO` | `out_ptr` | 0 and fills `CameraInfo`. |
| 54 | `CAMERA_START` | `width, height` | 0. Streams at the closest supported size up to 1280x720, MJPEG preferred over YUY2. `NotFound` without a camera. |
| 55 | `CAMERA_STOP` | — | 0. (Streaming also stops 3 s after the last `CAMERA_FRAME`.) |
| 56 | `CAMERA_FRAME` | `buf, cap, info_ptr, after_seq` | length of the newest frame, copied if its sequence number isn't `after_seq`; `WouldBlock` otherwise; `BufferTooSmall` (with `FrameInfo` filled) if `cap` is too small. Frames are whole JPEG images (MJPEG; Huffman tables may be omitted, as in the UVC MJPEG format) or packed YUY2. |
| 19 | `POWER` | `action` | `1` save `home/` and power off, `2` save and restart. Does not return on success; `NotFound` if no power-off method worked. Any process may call it (there are no users yet). |

All threads of a process share its address space, handles and heap. Futex
waiters are keyed by (process, address), so futexes never match across
processes, even inside shared memory. A fault in any thread kills the whole
process, like `EXIT` from any thread. User threads are scheduled on one CPU
today; the ABI does not promise that, so programs must use atomics and locks
as on any multi-processor system.

### Handles and IPC

| nr | name | arguments | returns |
|---:|------|-----------|---------|
| 20 | `CHANNEL_CREATE` | `out_ptr: *mut [u64; 2]` | 0; both ends' handles written to `out` |
| 21 | `CHANNEL_SEND` | `h, ptr, len, handle` | 0. `len ≤ MAX_MESSAGE` (4096). `handle` (0 = none) is moved with the message: closed in the sender on success, untouched on failure. An end cannot be sent through its own channel. |
| 22 | `CHANNEL_RECV` | `h, buf, cap, info_ptr (0 = ignore), flags` | message length; fills `RecvInfo` (`len`, received `handle` or 0). Blocks unless `NONBLOCK`. Queued messages remain readable after the peer closes; then `PeerClosed`. |
| 23 | `HANDLE_CLOSE` | `h` | 0 |
| 24 | `HANDLE_DUP` | `h` | new handle to the same object |
| 25 | `PORT_CREATE` | `name_ptr, name_len` | port handle. Names: 1–64 chars of `[A-Za-z0-9._-]`, unique system-wide while the port is open. |
| 26 | `PORT_CONNECT` | `name_ptr, name_len` | handle to the client end of a new channel |
| 27 | `PORT_ACCEPT` | `port_h, flags` | handle to the server end of the next pending connection |
| 28 | `SHM_CREATE` | `size` (≤ 64 MiB) | shared-memory handle |
| 29 | `SHM_MAP` | `h, size_out_ptr (0 = ignore)` | address of the whole object, mapped read/write |

Handles are small integers ≥ 1 (`0` is never valid), private to a process; at
most 256 open at once. A channel end closes when the **last** handle to it
closes (duplicates share it). Messages queued for a closed end are dropped,
including any handles they carry.

### Waiting (v2)

| nr | name | arguments | returns |
|---:|------|-----------|---------|
| 30 | `OBJECT_WAIT` | `handles_ptr, count (1..=32), timeout_ms` | index of a ready handle. A channel is ready when a message is queued or its peer closed; a port when a connection is pending. `timeout_ms = u64::MAX` waits forever, `0` polls; on timeout returns `WouldBlock`. Shared-memory handles are `WrongHandleType`. |

### Files

There is no general VFS yet (Phase 9). Two stores are visible:

- the **boot image** (read-only): programs in `bin/` and a few text files;
- **`home/`** (read/write, v2): held in memory. If the machine has a data
  disk (an empty SATA disk, or one QuartzOS already uses), the whole tree is
  saved to it about a second after changes stop (at most 5 s while changes
  keep coming), and before `POWER`; it is loaded back at boot. Without a data
  disk it lasts until reboot. It starts with `Documents`, `Downloads`, `Pictures` and `Desktop`. Paths are
  case-sensitive, at most 255 bytes, with no empty, `.` or `..` components.
  Files are at most 4 MiB; all of `home/` at most 64 MiB.

| nr | name | arguments | returns |
|---:|------|-----------|---------|
| 40 | `FS_LIST` (v1: `BOOTFS_LIST`) | `buf, cap` | total length of a newline-separated list of every path; copies up to `cap` bytes. `home/` directories end with `/`. |
| 41 | `FS_READ` (v1: `BOOTFS_READ`) | `path_ptr, path_len, buf, cap, offset` | bytes read (≤ 1 MiB per call); with `cap == 0`, the file size |
| 42 | `FS_WRITE` (v2) | `path_ptr, path_len, data_ptr, data_len, flags` | 0. Create or replace a file under `home/` (`flags` bit 0 `FS_APPEND`). Outside `home/`: `PermissionDenied`; missing parent folder: `NotFound`. |
| 43 | `FS_DELETE` (v2) | `path_ptr, path_len` | 0. Deletes a file, or a folder with everything in it. `home/` itself can't be deleted. |
| 44 | `FS_MKDIR` (v2) | `path_ptr, path_len` | 0. Parent must exist. |

## Window protocol (v2)

Graphical programs talk to the desktop over a channel connected to the port
`quartz.window`. Every message starts with a little-endian `u32` opcode; all
fields are `u32` (coordinates are `i32` stored in the same bits). Right after
connecting, the desktop sends `SETTINGS`, and again on every change.

| opcode | direction | fields | meaning |
|-------:|-----------|--------|---------|
| 1 `CREATE` | app → desktop | `w, h, flags(0), title…` + attached shared-memory handle | Open a window whose content is the `w`×`h` pixel buffer in the shared memory (`u32` per pixel, `0x00RRGGBB`, row-major). `w, h ≤ 1600`; a buffer smaller than `w*h*4` is refused (no reply). |
| 2 `PRESENT` | app → desktop | `id` | The buffer changed; redraw. |
| 3 `TITLE` | app → desktop | `id, title…` | |
| 4 `CURSOR` | app → desktop | `id, shape` | Pointer over the content: 0 arrow, 1 hand, 2 text. |
| 5 `CLOSE` | app → desktop | `id` | Close (animated). |
| 6 `GET_SETTINGS` | app → desktop | — | Reply: `SETTINGS`. |
| 8 `NOTIFY` | app → desktop | `title` NUL `body` (UTF-8, after the opcode) | Show a notification banner (also kept in the notification centre). Title ≤ 40, body ≤ 160 characters; longer text is cut. Clicking the notification opens the app that posted it. |
| 9 `BUFFER` | app → desktop | `id, w, h` + attached shared memory | Replace the window's pixel buffer (the answer to `RESIZED`). Same size rules as `CREATE`. |
| 10 `LIMITS` | app → desktop | `id, min_w, min_h` | The window may be resized (edges and corners) and maximized, down to this content size. Without it a window keeps its size and its maximize button is disabled. |
| 7 `SET_SETTING` | app → desktop | `key, value` | Change a desktop setting (the Settings app): 1 accent (`0xRRGGBB`), 2 animations, 3 shared-element transitions, 4 cursor theme (0–2), 5 brightness (30–100), 6 volume (0–100), 7 wallpaper (0 built-in, 1 the picture in `home/.config/wallpaper.qwp`: `"QWP1"`, `w`, `h`, then RGB bytes; setting it reloads the file), 8 text size (0 small, 1 default, 2 large, 3 larger), 9 bold text, 10 Do Not Disturb, 11 banners, 12 night light, 13 night-light warmth (0–100), 14 dock size (0–2), 15 24-hour clock, 16 auto-lock minutes (0 = never), 17 reduce transparency, 18 pointer speed (40–250 %), 19 mute. Actions: 100 lock the screen now, 101 open the widget editor. The desktop saves settings in `home/.config/desktop.conf`. |
| 100 `CREATED` | desktop → app | `id` | |
| 101 `MOUSE` | desktop → app | `id, kind, x, y, extra` | Content coordinates. `kind`: 0 move (`extra` = button held), 1 down, 2 up, 3 leave, 4 wheel (`extra` = notches, positive towards the user), 5 right button pressed (open a context menu). After a press, moves and the release go to the same window even outside it. |
| 102 `KEY` | desktop → app | `id, byte` | Console-protocol bytes (see below) for the focused window. |
| 104 `CLOSE_REQUESTED` | desktop → app | `id` | The user clicked the close button; the app decides (e.g. ask to save). |
| 106 `RESIZED` | desktop → app | `id, w, h` | The content area is now `w`x`h`: draw at that size and send `BUFFER`. Until the new buffer arrives the desktop shows the last frame unscaled. |
| 105 `SETTINGS` | desktop → app | `accent, animations, transitions, cursor_theme, brightness, volume, wallpaper, text_size, bold_text, dnd, banners, night, night_warmth, dock_size, clock_24h, auto_lock, reduce_transparency, pointer_speed, mute` (80 bytes) | Readers accept the older 8-word form and use defaults for the missing fields. `libquartz` applies text size and bold text to every app's text. |

Windows of a disconnected client close automatically. Window ids are only
meaningful on the channel that created them.

## Structures

All `#[repr(C)]`, little-endian.

```rust
struct SysInfo {            // 80 bytes in v1
    abi_version: u32, cores: u32, tick_hz: u32, process_count: u32,
    uptime_ms: u64, mem_total: u64, mem_free: u64,
    kernel_heap_used: u64, kernel_heap_total: u64,
    cpu_vendor: [u8; 12],
    display: u32,           // screen width << 16 | height (was reserved, 0 before the desktop starts)
    cpu_features: u64,      // bit0 APIC, bit1 x2APIC, bit2 TSC, bit3 SSE2
}

struct ProcInfo {           // 72 bytes
    pid: u64, ppid: u64,
    state: u32,             // 0 running, 1 ready, 2 blocked, 3 sleeping, 4 exited
    threads: u32,           // live threads (v3; 0 in v1/v2)
    cpu_ticks: u64,         // timer ticks consumed (SysInfo::tick_hz per second)
    mem_pages: u64,         // user pages mapped
    name: [u8; 32],         // NUL-padded
}

struct ExitStatus {         // 16 bytes
    kind: u32,              // 0 exited, 1 killed by CPU exception, 2 killed by KILL
    code: i32,              // exit code, or exception vector
    fault_addr: u64,        // faulting address (page faults) or instruction pointer
}

struct RecvInfo { len: u64, handle: u64 }

struct DateTime {           // 8 bytes (v3)
    year: u16, month: u8 /* 1-12 */, day: u8 /* 1-31 */,
    hour: u8, min: u8, sec: u8, weekday: u8 /* 0 = Sunday */,
}

struct CpuTimes { total: u64, idle: u64, kernel: u64 }   // 24 bytes (v3)

struct AudioInfo {          // 24 bytes (v3)
    flags: u32,             // bit0 playback, bit1 recording available, bit2 recording now
    rate: u32, channels: u32, volume: u32 /* 0-100 */,
    queued: u32,            // this process's samples not yet played
    level: u32,             // microphone peak 0-1000
}

struct CameraInfo {         // 136 bytes (v3)
    flags: u32,             // bit0 camera attached, bit1 streaming
    format: u32,            // 1 MJPEG, 2 YUY2
    width: u32, height: u32,
    seq: u64, dropped: u64,
    name: [u8; 48], error: [u8; 64],   // NUL-padded
}

struct FrameInfo { seq: u64, format: u32, width: u32, height: u32, len: u32 }   // 24 bytes
```

## Console protocol v1

A terminal gives the program it runs a channel as its bootstrap handle. Both
directions carry UTF-8 text in messages of up to 4096 bytes.

- **Terminal → program (keystrokes):** printable characters, `\n` (Enter),
  `0x08` (Backspace), `\t`, `0x03` (Ctrl-C), `0x0C` (Ctrl-L), other Ctrl+letter
  as `0x01–0x1A`, and `ESC [ A/B/C/D` for the arrow keys. The program does its
  own echo and line editing.
- **Program → terminal (output):** text plus `\n`, `\r`, `\t`, `0x08` (cursor
  left), and the ANSI sequences `ESC[<n>m` (SGR 0, 1, 2, 22, 30–37, 39, 90–97),
  `ESC[2J` (clear), `ESC[H` (home), `ESC[K` (erase to end of line).

The shell gives each foreground program its own channel and relays between it
and the terminal, so programs see the same protocol whether they were started
by the terminal or by the shell.

## SDKs

- **Rust:** [`user/libquartz`](../user/libquartz) — entry macro, a
  thread-safe heap, typed wrappers for every call above, `Channel`/`Port`/`Shm`,
  `ipc::wait`, files (`fs::read_dir`, `write`, `mkdir`, …), console I/O,
  `print!`/`println!`, threads (`thread::spawn`/`Builder`, `JoinHandle::join`)
  and futex-based `sync::Mutex`/`Condvar`, and
  `gui`: windows over the window protocol, a canvas (anti-aliased rounded
  rects, Inter text, Phosphor icons), tweens, and widgets (buttons, toggles,
  sliders, list rows, text fields).
- **C/C++:** [`sdk/c`](../sdk/c) — `quartz.h` (every syscall as an inline
  function), `crt0`, and a small libc (`printf`/`snprintf` to the console,
  `malloc`/`free`/`realloc`, string functions, `read_file`/`write_file`,
  `exit`), plus a freestanding C++ runtime (`new`/`delete`, global
  constructors; no exceptions or RTTI). Build with clang:

  ```
  clang --target=x86_64-unknown-none-elf -ffreestanding -nostdlib -fno-pic \
        -mno-red-zone -O2 -Isdk/c/include -c app.c -o app.o
  ld.lld -static -nostdlib --no-pie -T user/linker.ld \
        sdk/c/out/lib/crt0.o app.o sdk/c/out/lib/libquartz-c.a -o app
  ```

  `sdk/c/examples/chello.c` and `cxxdemo.cpp` ship in the boot image.
