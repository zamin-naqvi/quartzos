//! The QuartzOS application binary interface, version 1.
//!
//! This crate is the single source of truth shared by the kernel and every
//! userspace SDK. `docs/ABI.md` is the human-readable specification; the two
//! must agree.
//!
//! # Stability rules
//! * Syscall numbers, error codes, flag bits and struct layouts below are
//!   frozen once released in an ABI version. They are never renumbered or
//!   reused.
//! * New syscalls get new numbers. New struct fields are only ever appended,
//!   and the kernel never writes past the size the caller passed.
//! * [`ABI_VERSION`] increases when anything is added. Apps can read it via
//!   `SYS_INFO`.
//!
//! # Calling convention
//! `syscall` instruction. `rax` = number; arguments in `rdi, rsi, rdx, r10, r8,
//! r9`; result in `rax`. `rcx` and `r11` are clobbered by the CPU; every other
//! register is preserved. A result in `-4095..=-1` is an [`Error`] code
//! (negated); anything else is success.

#![no_std]

/// v1: processes, memory, IPC, boot filesystem.
/// v2: OBJECT_WAIT, writable `home/` filesystem (FS_WRITE/FS_DELETE/FS_MKDIR),
///     window protocol (see [`win`]).
/// v3: threads (THREAD_CREATE, THREAD_EXIT) and futexes (FUTEX_WAIT/WAKE).
pub const ABI_VERSION: u32 = 3;

/// Syscall numbers.
pub mod nr {
    /// `(ptr, len) -> 0` — write bytes to the kernel log (serial).
    pub const DEBUG_LOG: u64 = 0;
    /// `(code) -> !` — terminate the calling process.
    pub const EXIT: u64 = 1;
    /// `() -> 0` — give up the rest of the time slice.
    pub const YIELD: u64 = 2;
    /// `(ms) -> 0` — sleep at least `ms` milliseconds.
    pub const SLEEP_MS: u64 = 3;
    /// `() -> ms` — monotonic milliseconds since boot.
    pub const CLOCK_MS: u64 = 4;
    /// `() -> pid`
    pub const GETPID: u64 = 5;
    /// `(path_ptr, path_len, args_ptr, args_len, handle) -> pid` — start a
    /// program from the boot image. `args` is NUL-separated. `handle` (0 =
    /// none) is moved into the child as its bootstrap handle.
    pub const SPAWN: u64 = 6;
    /// `(pid, status_ptr, flags) -> 0` — wait for a child to exit and reap it.
    pub const WAIT: u64 = 7;
    /// `(pid) -> 0` — terminate a descendant process.
    pub const KILL: u64 = 8;
    /// `(buf_ptr, cap) -> count` — fill up to `cap` [`ProcInfo`] records.
    pub const PROC_LIST: u64 = 9;
    /// `(info_ptr) -> 0` — fill a [`SysInfo`].
    pub const SYS_INFO: u64 = 10;
    /// `(addr_hint, size, flags) -> addr` — map zeroed anonymous memory.
    pub const VM_MAP: u64 = 11;
    /// `(addr, size) -> 0` — unmap memory previously mapped by `VM_MAP` or
    /// `SHM_MAP`.
    pub const VM_UNMAP: u64 = 12;
    /// `(entry, stack_top, arg) -> tid` — start a thread in this process at
    /// `entry` with `rdi = arg` and `rsp = stack_top` (16-byte aligned, no
    /// return address). At most [`MAX_THREADS`] per process. (v3)
    pub const THREAD_CREATE: u64 = 13;
    /// `(code) -> !` — end the calling thread. The last thread ending ends
    /// the process with `code`. (`EXIT` ends the whole process.) (v3)
    pub const THREAD_EXIT: u64 = 14;
    /// `(addr, expected, timeout_ms) -> 0 | 1` — if the `u32` at `addr`
    /// equals `expected`, sleep until `FUTEX_WAKE` on `addr` (returns 0) or
    /// the timeout (returns 1). Otherwise returns `WouldBlock` at once. (v3)
    pub const FUTEX_WAIT: u64 = 15;
    /// `(addr, count) -> woken` — wake up to `count` threads waiting on
    /// `addr`. (v3)
    pub const FUTEX_WAKE: u64 = 16;
    /// `(out_ptr: *mut DateTime) -> 0` — wall-clock date and time from the
    /// real-time clock, as the firmware keeps it (no time zones yet). (v3)
    pub const TIME_NOW: u64 = 17;
    /// `(in_ptr: *const DateTime) -> 0` - set the real-time clock (only its
    /// time and date registers are written).
    pub const TIME_SET: u64 = 63;
    /// `(buf, len) -> total` - network interfaces as `key=value` lines:
    /// `if=name|mac|ip|mask|gateway|dns|state|rx|tx`.
    pub const NET_INFO: u64 = 64;
    /// `(name_ptr, name_len) -> ipv4` - look up a host name (DNS).
    pub const NET_RESOLVE: u64 = 65;
    /// `(ipv4, timeout_ms) -> round trip ms` - ping.
    pub const NET_PING: u64 = 66;
    /// `(ipv4, port) -> socket` - open a TCP connection.
    pub const TCP_CONNECT: u64 = 67;
    /// `(socket, ptr, len) -> sent`.
    pub const TCP_SEND: u64 = 68;
    /// `(socket, ptr, cap, timeout_ms) -> received` (0 = closed by the peer).
    pub const TCP_RECV: u64 = 69;
    /// `(socket) -> 0`.
    pub const TCP_CLOSE: u64 = 70;
    /// `(buf, len) -> len` - random bytes from the CPU's generator (RDRAND).
    pub const RANDOM: u64 = 71;
    /// `(op, ptr, len, ptr2, len2)` - Wi-Fi: op 0 status text (like
    /// NET_INFO's wifi lines) into ptr/len, 1 scan, 2 connect (ssid in
    /// ptr/len, password in ptr2/len2), 3 disconnect, 4 driver log text.
    pub const WIFI: u64 = 72;
    /// `(out_ptr: *mut CpuTimes) -> 0` — scheduler tick counters since boot,
    /// for CPU-usage displays. (v3)
    pub const CPU_TIMES: u64 = 18;
    /// `(action) -> !` — save `home/` and power off (`POWER_OFF`) or
    /// restart (`POWER_RESTART`). Returns `Error` only if powering off
    /// failed. (v3)
    pub const POWER: u64 = 19;
    /// `HW_INFO(buf, len)`: hardware report as UTF-8 `key=value` lines
    /// (computer, CPU and per-core load, memory modules, GPU, disks, PCI,
    /// drivers). Returns the full length; copies at most `len` bytes.
    pub const HW_INFO: u64 = 57;
    /// `(buf, len) -> total` - disks and partitions for the installer, as
    /// `key=value` lines (see kernel/src/install.rs).
    pub const DISK_REPORT: u64 = 60;
    /// `(disk, first_lba, sectors, flags) -> 0` - start installing QuartzOS
    /// (flags: 1 erase the disk, 2 make it the default, 4 copy home/).
    pub const INSTALL: u64 = 61;
    /// `(buf, len) -> total` - the install's progress as `key=value` lines.
    pub const INSTALL_STATUS: u64 = 62;
    /// `(ptr, count) -> taken` — queue `count` interleaved stereo `i16`
    /// samples (48 kHz) for playback; takes fewer when 0.5 s is already
    /// queued for this process. (v3)
    pub const AUDIO_WRITE: u64 = 50;
    /// `(ptr, cap) -> count` — take recorded samples (48 kHz stereo `i16`);
    /// the microphone starts with the first call and stops when nobody has
    /// read for 1.5 s. (v3)
    pub const AUDIO_READ: u64 = 51;
    /// `(out_ptr: *mut AudioInfo) -> 0` — audio device state. (v3)
    pub const AUDIO_INFO: u64 = 52;
    /// `(out_ptr: *mut CameraInfo) -> 0` — camera state. (v3)
    pub const CAMERA_INFO: u64 = 53;
    /// `(width, height) -> 0` — start streaming at the closest supported
    /// size (MJPEG preferred). Streaming stops 3 s after the last
    /// `CAMERA_FRAME` call, or with `CAMERA_STOP`. (v3)
    pub const CAMERA_START: u64 = 54;
    pub const CAMERA_STOP: u64 = 55;
    /// `(buf, cap, info_ptr: *mut FrameInfo, after_seq) -> len` — copy the
    /// newest frame if its sequence number is not `after_seq`; otherwise
    /// `WouldBlock`. `BufferTooSmall` (with `info` filled) if `cap` is too
    /// small. Frames are JPEG (MJPEG) or packed YUY2. (v3)
    pub const CAMERA_FRAME: u64 = 56;
    /// `(out_ptr: *mut [u64; 2]) -> 0` — create a channel; both ends returned.
    pub const CHANNEL_CREATE: u64 = 20;
    /// `(h, ptr, len, handle) -> 0` — send a message, optionally moving a
    /// handle with it.
    pub const CHANNEL_SEND: u64 = 21;
    /// `(h, buf, cap, info_ptr, flags) -> len` — receive a message.
    pub const CHANNEL_RECV: u64 = 22;
    /// `(h) -> 0`
    pub const HANDLE_CLOSE: u64 = 23;
    /// `(h) -> new_h` — a second handle to the same object.
    pub const HANDLE_DUP: u64 = 24;
    /// `(name_ptr, name_len) -> h` — register a named service port.
    pub const PORT_CREATE: u64 = 25;
    /// `(name_ptr, name_len) -> h` — connect to a named port; returns the
    /// client end of a new channel.
    pub const PORT_CONNECT: u64 = 26;
    /// `(port_h, flags) -> h` — accept a pending connection (server end).
    pub const PORT_ACCEPT: u64 = 27;
    /// `(size) -> h` — create a shared-memory object.
    pub const SHM_CREATE: u64 = 28;
    /// `(h, size_out_ptr) -> addr` — map a shared-memory object.
    pub const SHM_MAP: u64 = 29;
    /// `(handles_ptr, count, timeout_ms) -> index` — block until one of up to
    /// [`MAX_WAIT`] channel/port handles is ready (a message or connection is
    /// pending, or a channel's peer closed). `timeout_ms` = [`WAIT_FOREVER`]
    /// never times out; 0 polls. Timeout returns `WouldBlock`. (v2)
    pub const OBJECT_WAIT: u64 = 30;
    /// `(buf, cap) -> total_len` — newline-separated list of every file path
    /// (boot image + `home/`). Directories in `home/` end with `/`.
    pub const FS_LIST: u64 = 40;
    pub const BOOTFS_LIST: u64 = FS_LIST; // v1 name
    /// `(path_ptr, path_len, buf, cap, offset) -> n` — read a file. With
    /// `cap == 0`, returns the file size.
    pub const FS_READ: u64 = 41;
    pub const BOOTFS_READ: u64 = FS_READ; // v1 name
    /// `(path_ptr, path_len, data_ptr, data_len, flags) -> 0` — create or
    /// replace a file under `home/` (flags: [`FS_APPEND`]). (v2)
    pub const FS_WRITE: u64 = 42;
    /// `(path_ptr, path_len) -> 0` — delete a file or directory (recursively)
    /// under `home/`. (v2)
    pub const FS_DELETE: u64 = 43;
    /// `(path_ptr, path_len) -> 0` — create a directory under `home/`. (v2)
    pub const FS_MKDIR: u64 = 44;
}

pub const WAIT_FOREVER: u64 = u64::MAX;
pub const MAX_WAIT: usize = 32;
/// `FS_WRITE` flag: append instead of replacing.
pub const FS_APPEND: u64 = 1;
/// Writable files live under this prefix. They are kept in memory (no disk
/// driver yet) and are lost at reboot.
pub const HOME: &str = "home/";
/// Largest single file under `home/` (a 4K wallpaper is ~25 MB of RGB).
pub const MAX_FILE: usize = 128 * 1024 * 1024;
/// Total bytes all files under `home/` may take.
pub const HOME_CAPACITY: usize = 384 * 1024 * 1024;

/// Window protocol (v2), spoken over a channel connected to the port
/// [`win::PORT`]. Every message starts with a little-endian `u32` opcode.
/// Right after connecting, the desktop sends `SETTINGS`, and again whenever a
/// setting changes.
///
/// App -> desktop:
/// * `CREATE  {w: u32, h: u32, flags: u32, title: utf8...}` with a shared-memory
///   handle attached holding `w*h` pixels (`u32`, 0x00RRGGBB, row-major).
///   Replied with `CREATED {id: u32}`.
/// * `PRESENT {id}` — the buffer changed; redraw.
/// * `TITLE   {id, title: utf8...}`
/// * `CURSOR  {id, shape: u32}` — pointer shape over this window's content.
/// * `CLOSE   {id}`
/// * `GET_SETTINGS {}` — replied with `SETTINGS`.
/// * `SET_SETTING  {key: u32, value: u32}` — change a desktop setting (the
///   Settings app). The desktop broadcasts `SETTINGS` to every client.
///
/// Desktop -> app:
/// * `CREATED {id}`
/// * `MOUSE   {id, kind: u32, x: i32, y: i32, buttons: u32}` (content coords)
/// * `KEY     {id, byte: u32}` (console protocol bytes: ASCII, 0x08, \n, ESC [ A..D)
/// * `FOCUS   {id, focused: u32}`
/// * `CLOSE_REQUESTED {id}` — the user clicked the close button.
/// * `SETTINGS {accent: u32 (0xRRGGBB), animations: u32, transitions: u32,
///   cursor_theme: u32, brightness: u32 (30..100), volume: u32, wallpaper: u32,
///   text_size, bold_text, dnd, banners, night, night_warmth, dock_size,
///   clock_24h, auto_lock, reduce_transparency, pointer_speed, mute, window_glass, blur, cursor_size,
///   launcher, open_anim}` (all `u32`;
///   see [`win::Settings`]). Readers accept the older 8-word form.
pub mod win {
    pub const PORT: &str = "quartz.window";

    pub const CREATE: u32 = 1;
    pub const PRESENT: u32 = 2;
    pub const TITLE: u32 = 3;
    pub const CURSOR: u32 = 4;
    pub const CLOSE: u32 = 5;
    pub const GET_SETTINGS: u32 = 6;
    pub const SET_SETTING: u32 = 7;
    /// `NOTIFY` app → desktop: `title` NUL `body` (UTF-8) after the opcode.
    /// Shows a notification banner and adds it to the notification centre.
    pub const NOTIFY: u32 = 8;
    /// `BUFFER` app → desktop: `id, w, h` + attached shared memory: replace
    /// the window's pixel buffer (the answer to `RESIZED`).
    pub const BUFFER: u32 = 9;
    /// `LIMITS` app → desktop: `id, min_w, min_h`: the window may be resized
    /// and maximized, down to this content size.
    pub const LIMITS: u32 = 10;

    pub const CREATED: u32 = 100;
    pub const MOUSE: u32 = 101;
    pub const KEY: u32 = 102;
    pub const FOCUS: u32 = 103;
    pub const CLOSE_REQUESTED: u32 = 104;
    pub const SETTINGS: u32 = 105;
    /// `RESIZED` desktop → app: `id, w, h`: the content area is now `w`x`h`;
    /// draw at that size and send `BUFFER`.
    pub const RESIZED: u32 = 106;

    pub const MOUSE_MOVE: u32 = 0;
    pub const MOUSE_DOWN: u32 = 1;
    pub const MOUSE_UP: u32 = 2;
    pub const MOUSE_LEAVE: u32 = 3;
    pub const MOUSE_WHEEL: u32 = 4;
    /// Right button pressed (context menus).
    pub const MOUSE_RDOWN: u32 = 5;

    pub const CURSOR_ARROW: u32 = 0;
    pub const CURSOR_HAND: u32 = 1;
    pub const CURSOR_TEXT: u32 = 2;
    /// A paint brush (drawing apps); the tip is the hot spot.
    pub const CURSOR_BRUSH: u32 = 3;

    /// Setting keys for `SET_SETTING`.
    pub const S_ACCENT: u32 = 1;
    pub const S_ANIMATIONS: u32 = 2;
    pub const S_TRANSITIONS: u32 = 3;
    pub const S_CURSOR_THEME: u32 = 4;
    pub const S_BRIGHTNESS: u32 = 5;
    pub const S_VOLUME: u32 = 6;
    /// `0` = the built-in wallpaper, `1` = the picture in [`WALLPAPER_FILE`].
    /// Setting it (even to the same value) makes the desktop reload the file.
    pub const S_WALLPAPER: u32 = 7;
    /// Text size step: 0 small, 1 default, 2 large, 3 larger.
    pub const S_TEXT_SIZE: u32 = 8;
    /// Draw all text bold.
    pub const S_BOLD_TEXT: u32 = 9;
    pub const S_DND: u32 = 10;
    /// Show notification banners (they always go to the notification centre).
    pub const S_BANNERS: u32 = 11;
    /// Night light on/off, and its warmth 0..100.
    pub const S_NIGHT: u32 = 12;
    pub const S_NIGHT_WARMTH: u32 = 13;
    /// Dock icon size: 0 small, 1 medium, 2 large.
    pub const S_DOCK_SIZE: u32 = 14;
    pub const S_CLOCK_24H: u32 = 15;
    /// Lock the screen after this many idle minutes (0 = never).
    pub const S_AUTO_LOCK: u32 = 16;
    /// Solid panels instead of frosted glass.
    pub const S_REDUCE_TRANSPARENCY: u32 = 17;
    /// Pointer speed in percent (40..250) for mice and touchpads.
    pub const S_POINTER_SPEED: u32 = 18;
    /// Output muted.
    pub const S_MUTE: u32 = 19;
    /// Window glass: how see-through app window backgrounds are, 0..100.
    pub const S_WINDOW_GLASS: u32 = 20;
    /// Blur strength of glass and panels (blur radius in px, 0..24).
    pub const S_BLUR: u32 = 21;
    /// Pointer size in percent (100..300).
    pub const S_CURSOR_SIZE: u32 = 22;
    /// Launcher: 0 dock (bottom), 1 edge rail (left), 2 edge rail (right),
    /// 3 dock (top), 4 workbench (bottom strip), 5 app shelf (button).
    pub const S_LAUNCHER: u32 = 23;
    /// Window open animation: 0 shape morph, 1 spatial expansion, 2 fluid unfold.
    pub const S_OPEN_ANIM: u32 = 24;
    /// Top bar: 0 full-width bar, 1 floating pills.
    pub const S_TOPBAR: u32 = 25;
    /// Minimize effect: 0 genie, 1 scale.
    pub const S_MIN_EFFECT: u32 = 26;
    /// Dock hover effect: 0 magnify, 1 lift, 2 wave, 3 spotlight, 4 none.
    pub const S_DOCK_HOVER: u32 = 27;
    /// Top bar hover animation: 0 off, 1 on.
    pub const S_BAR_HOVER: u32 = 28;
    /// Touchpad scrolling: 1 content follows the fingers, 0 reversed.
    pub const S_NATURAL_SCROLL: u32 = 29;
    /// Touchpad: 1 a tap clicks, 0 only the button clicks.
    pub const S_TAP_CLICK: u32 = 30;
    /// Key repeat: 0 slow, 1 normal, 2 fast.
    pub const S_KEY_REPEAT: u32 = 31;
    /// Top bar clock shows seconds: 0/1.
    pub const S_SHOW_SECONDS: u32 = 32;
    /// Lock screen shows waiting notifications: 0/1.
    pub const S_LOCK_NOTIFS: u32 = 33;
    /// Top bar shows the date next to the time: 0/1.
    pub const S_BAR_DATE: u32 = 34;
    /// Apps removed with the App Store: bit n = launcher app n is not in
    /// the dock or the app library.
    pub const S_APPS_REMOVED: u32 = 35;
    /// Not a setting: lock the screen now.
    pub const S_LOCK_NOW: u32 = 100;
    /// Not a setting: open the desktop's widget editor.
    pub const S_EDIT_WIDGETS: u32 = 101;
    /// Not a setting: show the first-start welcome again.
    pub const S_ONBOARD: u32 = 102;

    /// Custom wallpaper written by the Settings app: `b"QWP1"`, `w: u32`,
    /// `h: u32` (little-endian), then `w*h` RGB bytes.
    pub const WALLPAPER_FILE: &str = "home/.config/wallpaper.qwp";

    /// Largest window buffer (pixels per side).
    pub const MAX_DIM: u32 = 1600;

    /// Desktop settings as broadcast in `SETTINGS`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Settings {
        pub accent: u32,
        pub animations: bool,
        pub transitions: bool,
        pub cursor_theme: u32,
        pub brightness: u32,
        pub volume: u32,
        pub wallpaper: u32,
        pub text_size: u32,
        pub bold_text: bool,
        pub dnd: bool,
        pub banners: bool,
        pub night: bool,
        pub night_warmth: u32,
        pub dock_size: u32,
        pub clock_24h: bool,
        pub auto_lock: u32,
        pub reduce_transparency: bool,
        pub pointer_speed: u32,
        pub mute: bool,
        pub window_glass: u32,
        pub blur: u32,
        pub cursor_size: u32,
        pub launcher: u32,
        pub open_anim: u32,
        pub topbar: u32,
        pub min_effect: u32,
        pub dock_hover: u32,
        pub bar_hover: u32,
        pub natural_scroll: u32,
        pub tap_click: u32,
        pub key_repeat: u32,
        pub show_seconds: u32,
        pub lock_notifs: u32,
        pub bar_date: u32,
        pub apps_removed: u32,
    }

    impl Default for Settings {
        fn default() -> Self {
            Settings {
                accent: 0x0A84FF,
                animations: true,
                transitions: true,
                cursor_theme: 0,
                brightness: 100,
                volume: 70,
                wallpaper: 0,
                text_size: 1,
                bold_text: false,
                dnd: false,
                banners: true,
                night: false,
                night_warmth: 50,
                dock_size: 1,
                clock_24h: true,
                auto_lock: 0,
                reduce_transparency: false,
                pointer_speed: 100,
                mute: false,
                window_glass: 35,
                blur: 20,
                cursor_size: 100,
                launcher: 0,
                open_anim: 0,
                topbar: 0,
                min_effect: 0,
                dock_hover: 0,
                bar_hover: 1,
                natural_scroll: 1,
                tap_click: 1,
                key_repeat: 1,
                show_seconds: 0,
                lock_notifs: 1,
                bar_date: 1,
                apps_removed: 0,
            }
        }
    }

    /// Size of an encoded `SETTINGS` message.
    pub const SETTINGS_LEN: usize = 36 * 4;

    impl Settings {
        pub fn encode(&self) -> [u8; SETTINGS_LEN] {
            let mut b = [0u8; SETTINGS_LEN];
            let v = [
                SETTINGS,
                self.accent,
                self.animations as u32,
                self.transitions as u32,
                self.cursor_theme,
                self.brightness,
                self.volume,
                self.wallpaper,
                self.text_size,
                self.bold_text as u32,
                self.dnd as u32,
                self.banners as u32,
                self.night as u32,
                self.night_warmth,
                self.dock_size,
                self.clock_24h as u32,
                self.auto_lock,
                self.reduce_transparency as u32,
                self.pointer_speed,
                self.mute as u32,
                self.window_glass,
                self.blur,
                self.cursor_size,
                self.launcher,
                self.open_anim,
                self.topbar,
                self.min_effect,
                self.dock_hover,
                self.bar_hover,
                self.natural_scroll,
                self.tap_click,
                self.key_repeat,
                self.show_seconds,
                self.lock_notifs,
                self.bar_date,
                self.apps_removed,
            ];
            for (i, x) in v.iter().enumerate() {
                b[i * 4..i * 4 + 4].copy_from_slice(&x.to_le_bytes());
            }
            b
        }
        /// Decode a `SETTINGS` message. Fields after `wallpaper` were added
        /// later; a shorter message leaves them at their defaults.
        pub fn decode(m: &[u8]) -> Option<Settings> {
            let r = |i: usize| m.get(i * 4..i * 4 + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()));
            if r(0)? != SETTINGS {
                return None;
            }
            let d = Settings::default();
            let o = |i: usize, def: u32| r(i).unwrap_or(def);
            Some(Settings {
                accent: r(1)?,
                animations: r(2)? != 0,
                transitions: r(3)? != 0,
                cursor_theme: r(4)?,
                brightness: r(5)?,
                volume: r(6)?,
                wallpaper: r(7)?,
                text_size: o(8, d.text_size),
                bold_text: o(9, 0) != 0,
                dnd: o(10, 0) != 0,
                banners: o(11, 1) != 0,
                night: o(12, 0) != 0,
                night_warmth: o(13, d.night_warmth),
                dock_size: o(14, d.dock_size),
                clock_24h: o(15, 1) != 0,
                auto_lock: o(16, 0),
                reduce_transparency: o(17, 0) != 0,
                pointer_speed: o(18, d.pointer_speed),
                mute: o(19, 0) != 0,
                window_glass: o(20, d.window_glass),
                blur: o(21, d.blur),
                cursor_size: o(22, d.cursor_size),
                launcher: o(23, d.launcher),
                open_anim: o(24, d.open_anim),
                topbar: o(25, 0),
                min_effect: o(26, 0),
                dock_hover: o(27, d.dock_hover),
                bar_hover: o(28, d.bar_hover),
                natural_scroll: o(29, d.natural_scroll),
                tap_click: o(30, d.tap_click),
                key_repeat: o(31, d.key_repeat),
                show_seconds: o(32, d.show_seconds),
                lock_notifs: o(33, d.lock_notifs),
                bar_date: o(34, d.bar_date),
                apps_removed: o(35, 0),
            })
        }
    }

    /// Read the little-endian u32 at word index `i`.
    pub fn word(m: &[u8], i: usize) -> Option<u32> {
        m.get(i * 4..i * 4 + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
    }
}

/// Error codes. Syscalls return `-(code as i64)`.
#[repr(i64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidArgument = 1,
    BadAddress = 2,
    NoMemory = 3,
    NotFound = 4,
    BadHandle = 5,
    WouldBlock = 6,
    PeerClosed = 7,
    QueueFull = 8,
    BufferTooSmall = 9,
    AlreadyExists = 10,
    NotExecutable = 11,
    NoSuchProcess = 12,
    PermissionDenied = 13,
    UnknownSyscall = 14,
    LimitReached = 15,
    WrongHandleType = 16,
    Interrupted = 17,
    TooLarge = 18,
}

impl Error {
    pub const fn as_raw(self) -> u64 {
        (-(self as i64)) as u64
    }

    pub fn from_code(code: i64) -> Option<Error> {
        use Error::*;
        Some(match code {
            1 => InvalidArgument,
            2 => BadAddress,
            3 => NoMemory,
            4 => NotFound,
            5 => BadHandle,
            6 => WouldBlock,
            7 => PeerClosed,
            8 => QueueFull,
            9 => BufferTooSmall,
            10 => AlreadyExists,
            11 => NotExecutable,
            12 => NoSuchProcess,
            13 => PermissionDenied,
            14 => UnknownSyscall,
            15 => LimitReached,
            16 => WrongHandleType,
            17 => Interrupted,
            18 => TooLarge,
            _ => return None,
        })
    }

    pub const fn name(self) -> &'static str {
        use Error::*;
        match self {
            InvalidArgument => "invalid argument",
            BadAddress => "bad address",
            NoMemory => "out of memory",
            NotFound => "not found",
            BadHandle => "bad handle",
            WouldBlock => "would block",
            PeerClosed => "peer closed",
            QueueFull => "queue full",
            BufferTooSmall => "buffer too small",
            AlreadyExists => "already exists",
            NotExecutable => "not an executable",
            NoSuchProcess => "no such process",
            PermissionDenied => "permission denied",
            UnknownSyscall => "unknown syscall",
            LimitReached => "limit reached",
            WrongHandleType => "wrong handle type",
            Interrupted => "interrupted",
            TooLarge => "too large",
        }
    }
}

/// Decode a raw syscall return value.
pub fn decode(raw: u64) -> Result<u64, Error> {
    let v = raw as i64;
    if (-4095..=-1).contains(&v) {
        Err(Error::from_code(-v).unwrap_or(Error::InvalidArgument))
    } else {
        Ok(raw)
    }
}

/// Flags for `CHANNEL_RECV`, `WAIT` and `PORT_ACCEPT`.
pub const NONBLOCK: u64 = 1;

/// `VM_MAP` flags. Memory is always readable and never executable for
/// anonymous mappings in ABI v1.
pub const VM_WRITE: u64 = 1;

/// Largest message a channel carries.
pub const MAX_MESSAGE: usize = 4096;
/// Messages a channel buffers per direction before `CHANNEL_SEND` returns
/// `QueueFull`.
pub const CHANNEL_QUEUE_DEPTH: usize = 64;
/// Most threads one process may run at once.
pub const MAX_THREADS: usize = 128;
/// Most handles one process may hold.
pub const MAX_HANDLES: usize = 256;
/// Longest service-port name.
pub const MAX_PORT_NAME: usize = 64;

/// Address-space layout for ABI v1 user processes. Addresses at or above
/// [`layout::USER_TOP`] are never mapped for user code.
pub mod layout {
    /// Lowest address a program segment may occupy (everything below stays
    /// unmapped so null-pointer dereferences fault).
    pub const IMAGE_MIN: u64 = 0x0000_0000_0001_0000;
    /// Conventional link address of a program image.
    pub const IMAGE_BASE: u64 = 0x0000_0000_0040_0000;
    /// Program segments must end below this.
    pub const IMAGE_MAX: u64 = 0x0000_0080_0000_0000;
    /// Fixed region the SDK uses for its heap (via `VM_MAP` with a hint).
    pub const HEAP_BASE: u64 = 0x0000_0100_0000_0000;
    pub const HEAP_MAX: u64 = 0x0000_1000_0000_0000;
    /// Where the kernel places `VM_MAP`/`SHM_MAP` mappings without a hint.
    pub const MMAP_BASE: u64 = 0x0000_2000_0000_0000;
    pub const MMAP_MAX: u64 = 0x0000_7000_0000_0000;
    /// Initial stack: grows down from here. One unmapped guard page below.
    pub const STACK_TOP: u64 = 0x0000_7fff_fff0_0000;
    pub const STACK_SIZE: u64 = 256 * 1024;
    /// Exclusive upper bound of user mappings.
    pub const USER_TOP: u64 = 0x0000_7fff_ffff_f000;
}

/// `SYS_INFO` result.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SysInfo {
    pub abi_version: u32,
    pub cores: u32,
    pub tick_hz: u32,
    pub process_count: u32,
    pub uptime_ms: u64,
    pub mem_total: u64,
    pub mem_free: u64,
    pub kernel_heap_used: u64,
    pub kernel_heap_total: u64,
    pub cpu_vendor: [u8; 12],
    /// Screen size as `width << 16 | height` (0 before the desktop starts).
    /// This word was reserved before, so the struct layout is unchanged.
    pub display: u32,
    /// bit 0 APIC, 1 x2APIC, 2 TSC, 3 SSE2
    pub cpu_features: u64,
}

/// `AUDIO_INFO` result. 24 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioInfo {
    /// bit 0: playback available, bit 1: recording available, bit 2:
    /// recording active
    pub flags: u32,
    pub rate: u32,
    pub channels: u32,
    /// System volume 0..=100.
    pub volume: u32,
    /// Samples this process still has queued.
    pub queued: u32,
    /// Input peak level of the last block, 0..=1000.
    pub level: u32,
}

pub const CAM_FMT_MJPEG: u32 = 1;
pub const CAM_FMT_YUY2: u32 = 2;

/// `CAMERA_INFO` result. 136 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CameraInfo {
    /// bit 0: a camera is attached, bit 1: streaming
    pub flags: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    /// Sequence number of the newest frame (0 = none yet).
    pub seq: u64,
    /// Incomplete frames thrown away.
    pub dropped: u64,
    pub name: [u8; 48],
    /// Last error, NUL-padded (empty when fine).
    pub error: [u8; 64],
}

impl Default for CameraInfo {
    fn default() -> Self {
        CameraInfo { flags: 0, format: 0, width: 0, height: 0, seq: 0, dropped: 0, name: [0; 48], error: [0; 64] }
    }
}

/// `CAMERA_FRAME` result. 24 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameInfo {
    pub seq: u64,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub len: u32,
}

/// `POWER` actions.
pub const POWER_OFF: u64 = 1;
pub const POWER_RESTART: u64 = 2;

/// `TIME_NOW` result. 8 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    /// 1..=12
    pub month: u8,
    /// 1..=31
    pub day: u8,
    pub hour: u8,
    pub min: u8,
    pub sec: u8,
    /// 0 = Sunday .. 6 = Saturday
    pub weekday: u8,
}

/// `CPU_TIMES` result. 24 bytes. All counts are timer ticks
/// (`SysInfo::tick_hz` per second) on the scheduling CPU.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTimes {
    /// Every tick since the scheduler started.
    pub total: u64,
    /// Ticks spent in the idle thread.
    pub idle: u64,
    /// Ticks spent in kernel threads (desktop, terminal, drivers).
    pub kernel: u64,
}

/// Process states in [`ProcInfo::state`].
pub mod pstate {
    pub const RUNNING: u32 = 0;
    pub const READY: u32 = 1;
    pub const BLOCKED: u32 = 2;
    pub const SLEEPING: u32 = 3;
    pub const EXITED: u32 = 4;
}

/// `PROC_LIST` record.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ProcInfo {
    pub pid: u64,
    pub ppid: u64,
    pub state: u32,
    /// Live threads (v3; always 1 before).
    pub threads: u32,
    /// Timer ticks this process has run for (see `SysInfo::tick_hz`).
    pub cpu_ticks: u64,
    /// User pages mapped.
    pub mem_pages: u64,
    /// NUL-padded program name.
    pub name: [u8; 32],
}

impl ProcInfo {
    pub const fn zeroed() -> Self {
        Self { pid: 0, ppid: 0, state: 0, threads: 0, cpu_ticks: 0, mem_pages: 0, name: [0; 32] }
    }
    pub fn name_str(&self) -> &str {
        let n = self.name.iter().position(|&b| b == 0).unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..n]).unwrap_or("?")
    }
}

/// How a process ended, in [`ExitStatus::kind`].
pub mod exit_kind {
    /// Called `EXIT`; `code` is its argument.
    pub const EXITED: u32 = 0;
    /// Killed by a CPU exception; `code` is the vector, `fault_addr` the
    /// faulting address for page faults (else the instruction pointer).
    pub const FAULT: u32 = 1;
    /// Terminated with `KILL`.
    pub const KILLED: u32 = 2;
}

/// `WAIT` result.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ExitStatus {
    pub kind: u32,
    pub code: i32,
    pub fault_addr: u64,
}

/// `CHANNEL_RECV` side information.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RecvInfo {
    /// Length of the message (also the length needed on `BufferTooSmall`).
    pub len: u64,
    /// Handle that arrived with the message, or 0.
    pub handle: u64,
}

/// Process entry (ABI v1): the kernel starts the program at its ELF entry
/// point with `rdi = argc`, `rsi = argv` (array of `argc` pointers to
/// NUL-terminated strings, followed by a null pointer), `rdx = bootstrap
/// handle` (0 if none). `rsp` is 16-byte aligned. There is no return address;
/// the entry point must call `EXIT`.
pub mod entry {}

/// Console protocol v1, spoken over the bootstrap channel a terminal hands to
/// the program it runs. Both directions carry UTF-8 text.
///
/// * Terminal -> program: keystrokes. Printable characters, `\n` (Enter),
///   `0x08` (Backspace), `0x03` (Ctrl-C), `0x0C` (Ctrl-L), `\t`, and the
///   escape sequences `ESC [ A/B/C/D` for the arrow keys.
/// * Program -> terminal: output. Supports `\n`, `\r`, `\t`, `0x08` (cursor
///   left), and the ANSI sequences `ESC [ <n> m` (SGR: 0, 1, 2, 30-37, 90-97),
///   `ESC [ 2 J` (clear), `ESC [ H` (home), `ESC [ K` (erase to end of line).
pub mod console {}
