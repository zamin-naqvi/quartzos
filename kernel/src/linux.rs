//! Linux binary compatibility: runs x86-64 Linux programs unmodified.
//!
//! A Linux process is an ordinary QuartzOS process whose threads are marked
//! `linux` in the scheduler; their `syscall` instructions arrive here with
//! Linux numbers and Linux argument rules instead of the QuartzOS ABI. This
//! module keeps the Linux-only state per process (file descriptors, working
//! directory, program break, process group) and translates:
//!
//! - files: a Linux directory tree over QuartzOS storage (`/home` is the
//!   writable home, `/bin` holds the BusyBox tools, `/etc` and `/lib` come
//!   from `linux/` in the boot image, `/tmp` is `home/.tmp`, `/dev/null`,
//!   `/dev/tty`, `/dev/urandom` ...);
//! - the terminal: fds 0-2 are the QuartzOS console with a small line
//!   discipline (canonical mode with echo, or raw mode for line editors);
//! - memory: `brk`, anonymous and file-backed `mmap`, `mprotect`;
//! - processes: `fork`/`vfork`/`clone` (copying the address space; threads
//!   share it), `execve` (also `#!` scripts), `wait4`, `exit_group`;
//! - TLS (`arch_prctl`), futexes, time, `uname`, `getrandom`, `poll`/`select`.
//!
//! Programs may be statically or dynamically linked (the ELF interpreter
//! named in `PT_INTERP` is loaded from `/lib`, like Linux does). Not done
//! yet: signal handlers (accepted, never run), sockets, shared file
//! mappings, `/proc` beyond `/proc/self/exe`.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use quartz_abi::{exit_kind, layout, Error, ExitStatus, MAX_MESSAGE};
use spin::Mutex;

use crate::aspace::AddressSpace;
use crate::ipc::{Endpoint, Object, RecvError};
use crate::syscall::{copy_in, copy_out, Frame};
use crate::{bootfs, memfs, process, sched, serial_println};

const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const ESRCH: i64 = 3;
const EINTR: i64 = 4;
const EIO: i64 = 5;
const ENOEXEC: i64 = 8;
const EBADF: i64 = 9;
const ECHILD: i64 = 10;
const EAGAIN: i64 = 11;
const ENOMEM: i64 = 12;
const EACCES: i64 = 13;
const EFAULT: i64 = 14;
const EEXIST: i64 = 17;
const ENOTDIR: i64 = 20;
const EISDIR: i64 = 21;
const EINVAL: i64 = 22;
const EMFILE: i64 = 24;
const ENOTTY: i64 = 25;
const ENOSPC: i64 = 28;
const ESPIPE: i64 = 29;
const EROFS: i64 = 30;
const EPIPE: i64 = 32;
const ERANGE: i64 = 34;
const ENAMETOOLONG: i64 = 36;
const ENOSYS: i64 = 38;
const ENOTEMPTY: i64 = 39;
const EAFNOSUPPORT: i64 = 97;
const ETIMEDOUT: i64 = 110;

type R = Result<u64, i64>;

fn errno(e: Error) -> i64 {
    match e {
        Error::NotFound => ENOENT,
        Error::NoMemory | Error::LimitReached => ENOMEM,
        Error::BadAddress => EFAULT,
        Error::AlreadyExists => EEXIST,
        Error::PermissionDenied => EACCES,
        Error::InvalidArgument => EINVAL,
        Error::WouldBlock => EAGAIN,
        Error::Interrupted => EINTR,
        Error::NoSuchProcess => ESRCH,
        Error::TooLarge => ENOSPC,
        Error::NotExecutable => ENOEXEC,
        _ => EIO,
    }
}

/// Load address of position-independent programs.
const PIE_BASE: u64 = 0x0000_0055_5555_4000;
/// Load address of the ELF interpreter (`ld-linux-x86-64.so.2`).
const INTERP_BASE: u64 = 0x0000_007f_0000_0000;
/// Stack mapped for the main thread.
const STACK_BYTES: u64 = 1024 * 1024;
/// Linux thread ids of threads other than the main one: tid + this.
const TID_OFFSET: u64 = 100_000;
const UID: u32 = 1000;

// ------------------------------------------------------------------ state

/// The terminal a Linux program reads from: line discipline state shared by
/// every process on the same console.
struct Tty {
    ready: VecDeque<u8>,
    edit: Vec<u8>,
    eof: bool,
    /// Kernel `struct termios` (36 bytes): iflag oflag cflag lflag line cc[19].
    termios: [u8; 36],
    pgrp: u64,
}

impl Tty {
    fn new() -> Self {
        let mut t = [0u8; 36];
        t[0..4].copy_from_slice(&0x0500u32.to_le_bytes()); // ICRNL | IXON
        t[4..8].copy_from_slice(&0x0005u32.to_le_bytes()); // OPOST | ONLCR
        t[8..12].copy_from_slice(&0x00bfu32.to_le_bytes()); // B38400 CS8 CREAD
        t[12..16].copy_from_slice(&0x8a3bu32.to_le_bytes()); // ISIG ICANON ECHO ECHOE ECHOK IEXTEN ECHOCTL ECHOKE
        let cc = [3u8, 0x1c, 0x7f, 0x15, 4, 0, 1, 0, 0x11, 0x13, 0x1a, 0, 0x12, 0x0f, 0x17, 0x16, 0];
        t[17..17 + cc.len()].copy_from_slice(&cc);
        Tty { ready: VecDeque::new(), edit: Vec::new(), eof: false, termios: t, pgrp: 0 }
    }
    fn lflag(&self) -> u32 {
        u32::from_le_bytes(self.termios[12..16].try_into().unwrap())
    }
    fn canon(&self) -> bool {
        self.lflag() & 2 != 0
    }
    fn echo(&self) -> bool {
        self.lflag() & 8 != 0
    }
    fn isig(&self) -> bool {
        self.lflag() & 1 != 0
    }
}

static TTYS: Mutex<BTreeMap<usize, Arc<Mutex<Tty>>>> = Mutex::new(BTreeMap::new());

fn tty_for(ep: &Arc<Endpoint>) -> Arc<Mutex<Tty>> {
    let key = Arc::as_ptr(ep) as usize;
    TTYS.lock().entry(key).or_insert_with(|| Arc::new(Mutex::new(Tty::new()))).clone()
}

struct Pipe {
    buf: Mutex<VecDeque<u8>>,
    readers: AtomicUsize,
    writers: AtomicUsize,
}

const PIPE_CAP: usize = 64 * 1024;

struct PipeEnd {
    p: Arc<Pipe>,
    write: bool,
}

impl PipeEnd {
    fn new(p: &Arc<Pipe>, write: bool) -> Self {
        if write {
            p.writers.fetch_add(1, Ordering::SeqCst);
        } else {
            p.readers.fetch_add(1, Ordering::SeqCst);
        }
        PipeEnd { p: p.clone(), write }
    }
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        if self.write {
            self.p.writers.fetch_sub(1, Ordering::SeqCst);
        } else {
            self.p.readers.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

struct FileOpen {
    /// QuartzOS path (`home/...`, or a boot-image path).
    path: String,
    /// Boot-image contents (read-only files are not copied).
    stat: Option<&'static [u8]>,
    data: Vec<u8>,
    pos: usize,
    flags: u32,
    dirty: bool,
}

impl FileOpen {
    fn bytes(&self) -> &[u8] {
        self.stat.unwrap_or(&self.data)
    }
    fn flush(&mut self) {
        if self.dirty {
            self.dirty = false;
            if let Err(e) = memfs::write(&self.path, &self.data, false) {
                serial_println!("linux: could not save {}: {}", self.path, e.name());
            }
        }
    }
}

impl Drop for FileOpen {
    fn drop(&mut self) {
        self.flush();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Dev {
    Null,
    Zero,
    Tty,
    Random,
}

enum Open {
    Tty(Option<Arc<Endpoint>>),
    Dev(Dev),
    File(FileOpen),
    Dir { path: String, ents: Vec<(String, u8)>, pos: usize },
    Pipe(PipeEnd),
}

type Desc = Arc<Mutex<Open>>;

#[derive(Clone)]
struct Fd {
    d: Desc,
    cloexec: bool,
}

#[derive(Clone)]
struct Lx {
    fds: Vec<Option<Fd>>,
    cwd: String,
    brk_base: u64,
    brk: u64,
    console: Option<Arc<Endpoint>>,
    exe: String,
    pgid: u64,
    umask: u32,
}

static PROCS: Mutex<BTreeMap<u64, Arc<Mutex<Lx>>>> = Mutex::new(BTreeMap::new());
/// CLONE_CHILD_CLEARTID / set_tid_address: thread -> address to clear on exit.
static CLEAR_TID: Mutex<BTreeMap<u64, u64>> = Mutex::new(BTreeMap::new());

fn me() -> Arc<Mutex<Lx>> {
    let pid = sched::current_pid();
    let l = PROCS.lock().get(&pid).cloned();
    match l {
        Some(l) => l,
        None => process::exit_current(process::Exit::Killed),
    }
}

/// The process ended: drop its descriptors (saving written files, closing
/// pipes) and release the terminal's foreground group if it held it.
pub fn forget(pid: u64) {
    let lx = PROCS.lock().remove(&pid);
    if let Some(lx) = lx {
        let (fds, console, pgid) = {
            let mut l = lx.lock();
            (core::mem::take(&mut l.fds), l.console.clone(), l.pgid)
        };
        drop(fds);
        if let Some(ep) = console {
            let t = tty_for(&ep);
            let mut t = t.lock();
            if t.pgrp == pgid && pgid == pid {
                t.pgrp = 0;
            }
        }
    }
}

fn get_fd(fd: u64) -> Result<Desc, i64> {
    let lx = me();
    let l = lx.lock();
    l.fds.get(fd as usize).and_then(|f| f.as_ref()).map(|f| f.d.clone()).ok_or(EBADF)
}

fn add_fd(l: &mut Lx, d: Desc, cloexec: bool, min: usize) -> R {
    let mut i = min;
    while i < l.fds.len() && l.fds[i].is_some() {
        i += 1;
    }
    if i >= 1024 {
        return Err(EMFILE);
    }
    if i >= l.fds.len() {
        l.fds.resize(i + 1, None);
    }
    l.fds[i] = Some(Fd { d, cloexec });
    Ok(i as u64)
}

// ------------------------------------------------------------ user memory

fn rd(ptr: u64, len: usize) -> Result<Vec<u8>, i64> {
    copy_in(ptr, len as u64, 1 << 26).map_err(|_| EFAULT)
}

fn wr(ptr: u64, data: &[u8]) -> Result<(), i64> {
    copy_out(ptr, data).map_err(|_| EFAULT)
}

fn rd_u64(ptr: u64) -> Result<u64, i64> {
    Ok(u64::from_le_bytes(rd(ptr, 8)?.try_into().unwrap()))
}

fn cstr(ptr: u64) -> Result<String, i64> {
    if ptr == 0 {
        return Err(EFAULT);
    }
    let mut out = Vec::new();
    let mut p = ptr;
    while out.len() < 4096 {
        let n = (4096 - (p & 0xfff)) as usize;
        let chunk = rd(p, n)?;
        if let Some(i) = chunk.iter().position(|&b| b == 0) {
            out.extend_from_slice(&chunk[..i]);
            return Ok(String::from_utf8_lossy(&out).into_owned());
        }
        out.extend_from_slice(&chunk);
        p += n as u64;
    }
    Err(ENAMETOOLONG)
}

fn str_array(ptr: u64) -> Result<Vec<String>, i64> {
    let mut v = Vec::new();
    if ptr == 0 {
        return Ok(v);
    }
    for i in 0..4096u64 {
        let p = rd_u64(ptr + i * 8)?;
        if p == 0 {
            return Ok(v);
        }
        v.push(cstr(p)?);
    }
    Err(EINVAL)
}

// ---------------------------------------------------------------- random

fn random_u64() -> u64 {
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut r: u64 = 0;
    let mut ok: u8 = 0;
    if crate::cpu::has_rdrand() {
        unsafe {
            core::arch::asm!("rdrand {r}", "setc {ok}", r = out(reg) r, ok = out(reg_byte) ok, options(nomem, nostack));
        }
    }
    if ok != 0 {
        return r;
    }
    // splitmix64 over the TSC
    let tsc = unsafe { core::arch::x86_64::_rdtsc() };
    let mut z = STATE.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed).wrapping_add(tsc);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

pub(crate) fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(n + 8);
    while v.len() < n {
        v.extend_from_slice(&random_u64().to_le_bytes());
    }
    v.truncate(n);
    v
}

// ------------------------------------------------------------------ time

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Unix time in milliseconds (the real-time clock read once, then the
/// monotonic clock).
fn unix_ms() -> u64 {
    static BASE: AtomicU64 = AtomicU64::new(0);
    let mut b = BASE.load(Ordering::Relaxed);
    if b == 0 {
        let t = crate::rtc::now();
        let days = days_from_civil(t.year as i64, t.month as i64, t.day as i64);
        let secs = days * 86_400 + t.hour as i64 * 3600 + t.min as i64 * 60 + t.sec as i64;
        b = (secs as u64 * 1000).saturating_sub(crate::apic::now_ms()).max(1);
        BASE.store(b, Ordering::Relaxed);
    }
    b + crate::apic::now_ms()
}

fn timespec_ms(ptr: u64) -> Result<u64, i64> {
    let b = rd(ptr, 16)?;
    let sec = i64::from_le_bytes(b[0..8].try_into().unwrap());
    let nsec = i64::from_le_bytes(b[8..16].try_into().unwrap());
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(EINVAL);
    }
    Ok((sec as u64).saturating_mul(1000).saturating_add((nsec as u64).div_ceil(1_000_000)))
}

fn put_timespec(ptr: u64, ms: u64) -> Result<(), i64> {
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&(ms / 1000).to_le_bytes());
    b[8..16].copy_from_slice(&((ms % 1000) * 1_000_000).to_le_bytes());
    wr(ptr, &b)
}

// ----------------------------------------------------------------- paths

fn applets() -> &'static BTreeSet<String> {
    static A: spin::Once<BTreeSet<String>> = spin::Once::new();
    A.call_once(|| {
        let text = bootfs::get("linux/applets").unwrap_or(b"");
        String::from_utf8_lossy(text).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
    })
}

/// Is `name` a tool BusyBox provides?
pub fn is_applet(name: &str) -> bool {
    name == "busybox" || applets().contains(name)
}

fn normalize(cwd: &str, p: &str) -> String {
    let full = if p.starts_with('/') { p.to_string() } else { format!("{cwd}/{p}") };
    let mut parts: Vec<&str> = Vec::new();
    for c in full.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            x => parts.push(x),
        }
    }
    let mut s = String::from("/");
    s.push_str(&parts.join("/"));
    s
}

/// What a Linux path refers to.
#[derive(Clone)]
enum Node {
    /// QuartzOS directory ("" = root; `@bin`, `@dev`, `@proc`, `@usr` are
    /// synthetic).
    Dir(String),
    File(String),
    Dev(Dev),
    /// Does not exist; `Some` = could be created at that QuartzOS path.
    Missing(Option<String>),
}

fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(a, _)| a)
}

fn is_dir(p: &str) -> bool {
    if p.is_empty() || p == "home" {
        return true;
    }
    let pre = format!("{p}/");
    memfs::list().iter().any(|e| *e == pre) || bootfs::entries().iter().any(|e| e.path.starts_with(&pre))
}

fn file_exists(p: &str) -> bool {
    memfs::size(p).is_some() || bootfs::get(p).is_some()
}

fn node_for(p: String) -> Node {
    if file_exists(&p) {
        return Node::File(p);
    }
    if is_dir(&p) {
        return Node::Dir(p);
    }
    let creatable = p.starts_with("home/") && is_dir(parent(&p));
    Node::Missing(if creatable { Some(p) } else { None })
}

fn ensure_tmp() {
    if !is_dir("home/.tmp") {
        let _ = memfs::mkdir("home/.tmp");
    }
}

fn map_path(lp: &str, exe: &str) -> Node {
    match lp {
        "/" => return Node::Dir(String::new()),
        "/dev/null" => return Node::Dev(Dev::Null),
        "/dev/zero" => return Node::Dev(Dev::Zero),
        "/dev/tty" | "/dev/console" | "/dev/stdin" | "/dev/stdout" | "/dev/stderr" | "/dev/pts/0" => return Node::Dev(Dev::Tty),
        "/dev/urandom" | "/dev/random" => return Node::Dev(Dev::Random),
        "/dev" => return Node::Dir("@dev".into()),
        "/proc" | "/proc/self" => return Node::Dir("@proc".into()),
        "/usr" => return Node::Dir("@usr".into()),
        "/bin" | "/usr/bin" | "/sbin" | "/usr/sbin" | "/usr/local/bin" => return Node::Dir("@bin".into()),
        "/proc/self/exe" => {
            return if exe.is_empty() || exe == "/proc/self/exe" { Node::Missing(None) } else { map_path(exe, "") };
        }
        "/tmp" => {
            ensure_tmp();
            return Node::Dir("home/.tmp".into());
        }
        _ => {}
    }
    if let Some(t) = lp.strip_prefix("/tmp/") {
        ensure_tmp();
        return node_for(format!("home/.tmp/{t}"));
    }
    for pre in ["/bin/", "/usr/bin/", "/sbin/", "/usr/sbin/", "/usr/local/bin/"] {
        if let Some(name) = lp.strip_prefix(pre) {
            if !name.contains('/') {
                let own = format!("linux/bin/{name}");
                if bootfs::get(&own).is_some() {
                    return Node::File(own);
                }
                if is_applet(name) {
                    return Node::File("linux/busybox".into());
                }
                return Node::Missing(None);
            }
        }
    }
    if lp == "/etc" {
        return Node::Dir("linux/etc".into());
    }
    if let Some(t) = lp.strip_prefix("/etc/") {
        return node_for(format!("linux/etc/{t}"));
    }
    for lib in ["/usr/lib64", "/usr/lib", "/lib64", "/lib"] {
        if lp == lib {
            return Node::Dir("linux/lib".into());
        }
        if let Some(t) = lp.strip_prefix(lib).and_then(|t| t.strip_prefix('/')) {
            return node_for(format!("linux/lib/{t}"));
        }
    }
    node_for(lp[1..].to_string())
}

fn resolve(path: &str) -> (String, Node) {
    let lx = me();
    let (cwd, exe) = {
        let l = lx.lock();
        (l.cwd.clone(), l.exe.clone())
    };
    let abs = normalize(&cwd, path);
    let n = map_path(&abs, &exe);
    (abs, n)
}

/// Resolve `path` relative to directory fd `dirfd` (AT_FDCWD = -100).
fn resolve_at(dirfd: u64, path: &str) -> Result<(String, Node), i64> {
    if path.starts_with('/') || dirfd as i32 == -100 {
        return Ok(resolve(path));
    }
    let d = get_fd(dirfd)?;
    let base = match &*d.lock() {
        Open::Dir { path, .. } => linux_path_of(path),
        _ => return Err(ENOTDIR),
    };
    Ok(resolve(&format!("{base}/{path}")))
}

/// Linux path of a QuartzOS directory (for `fchdir` and `*at`).
fn linux_path_of(p: &str) -> String {
    match p {
        "" => "/".into(),
        "@bin" => "/bin".into(),
        "@dev" => "/dev".into(),
        "@proc" => "/proc".into(),
        "@usr" => "/usr".into(),
        "linux/etc" => "/etc".into(),
        "linux/lib" => "/lib".into(),
        "home/.tmp" => "/tmp".into(),
        _ => {
            if let Some(t) = p.strip_prefix("home/.tmp/") {
                format!("/tmp/{t}")
            } else if let Some(t) = p.strip_prefix("linux/etc/") {
                format!("/etc/{t}")
            } else if let Some(t) = p.strip_prefix("linux/lib/") {
                format!("/lib/{t}")
            } else {
                format!("/{p}")
            }
        }
    }
}

fn list_dir(d: &str) -> Vec<(String, u8)> {
    const DT_DIR: u8 = 4;
    const DT_REG: u8 = 8;
    const DT_CHR: u8 = 2;
    let mut out: Vec<(String, u8)> = vec![(".".into(), DT_DIR), ("..".into(), DT_DIR)];
    match d {
        "@bin" => {
            out.push(("busybox".into(), DT_REG));
            for a in applets() {
                out.push((a.clone(), DT_REG));
            }
            return out;
        }
        "@dev" => {
            for n in ["null", "zero", "tty", "console", "urandom", "random"] {
                out.push((n.into(), DT_CHR));
            }
            return out;
        }
        "@proc" => {
            out.push(("self".into(), DT_DIR));
            return out;
        }
        "@usr" => {
            out.push(("bin".into(), DT_DIR));
            out.push(("lib".into(), DT_DIR));
            return out;
        }
        _ => {}
    }
    let pre = if d.is_empty() { String::new() } else { format!("{d}/") };
    let mut seen: BTreeMap<String, u8> = BTreeMap::new();
    let mut add = |path: &str| {
        if let Some(rest) = path.strip_prefix(pre.as_str()) {
            if rest.is_empty() {
                return;
            }
            match rest.split_once('/') {
                Some((first, _)) => {
                    seen.insert(first.to_string(), DT_DIR);
                }
                None => {
                    seen.entry(rest.to_string()).or_insert(DT_REG);
                }
            }
        }
    };
    for e in bootfs::entries() {
        add(&e.path);
    }
    for e in memfs::list() {
        add(&e);
    }
    if d.is_empty() {
        for n in ["home", "dev", "tmp", "bin", "usr", "etc", "proc", "lib"] {
            seen.insert(n.into(), DT_DIR);
        }
        seen.remove("linux");
    }
    if d == "home" {
        seen.remove(".tmp");
    }
    out.extend(seen);
    out
}

fn file_bytes(p: &str) -> Option<(Option<&'static [u8]>, Vec<u8>)> {
    if let Some(d) = memfs::read(p) {
        return Some((None, d));
    }
    bootfs::get(p).map(|s| (Some(s), Vec::new()))
}

fn is_exec_file(p: &str) -> bool {
    if p.starts_with("linux/busybox") || p.starts_with("linux/bin/") || p.starts_with("bin/") {
        return true;
    }
    match file_bytes(p) {
        Some((Some(s), _)) => s.starts_with(b"\x7fELF") || s.starts_with(b"#!"),
        Some((None, d)) => d.starts_with(b"\x7fELF") || d.starts_with(b"#!"),
        None => false,
    }
}

// ------------------------------------------------------------------ stat

fn ino(p: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in p.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    h | 1
}

/// Linux `struct stat` (144 bytes).
fn stat_bytes(mode: u32, size: u64, ino: u64, rdev: u64) -> [u8; 144] {
    let mut b = [0u8; 144];
    let now = unix_ms() / 1000;
    b[0..8].copy_from_slice(&0x2au64.to_le_bytes());
    b[8..16].copy_from_slice(&ino.to_le_bytes());
    b[16..24].copy_from_slice(&1u64.to_le_bytes());
    b[24..28].copy_from_slice(&mode.to_le_bytes());
    b[28..32].copy_from_slice(&UID.to_le_bytes());
    b[32..36].copy_from_slice(&UID.to_le_bytes());
    b[40..48].copy_from_slice(&rdev.to_le_bytes());
    b[48..56].copy_from_slice(&size.to_le_bytes());
    b[56..64].copy_from_slice(&4096u64.to_le_bytes());
    b[64..72].copy_from_slice(&size.div_ceil(512).to_le_bytes());
    for o in [72usize, 88, 104] {
        b[o..o + 8].copy_from_slice(&now.to_le_bytes());
    }
    b
}

fn stat_node(n: &Node) -> Result<[u8; 144], i64> {
    Ok(match n {
        Node::Dir(p) => stat_bytes(0o040755, 4096, ino(p), 0),
        Node::File(p) => {
            let size = memfs::size(p).or_else(|| bootfs::get(p).map(|d| d.len())).unwrap_or(0);
            let mode = if is_exec_file(p) { 0o100755 } else { 0o100644 };
            stat_bytes(mode, size as u64, ino(p), 0)
        }
        Node::Dev(d) => {
            let rdev = match d {
                Dev::Null => 1 << 8 | 3,
                Dev::Zero => 1 << 8 | 5,
                Dev::Random => 1 << 8 | 9,
                Dev::Tty => 136 << 8,
            };
            stat_bytes(0o020666, 0, rdev + 7, rdev)
        }
        Node::Missing(_) => return Err(ENOENT),
    })
}

fn stat_open(o: &Open) -> [u8; 144] {
    match o {
        Open::Tty(_) => stat_bytes(0o020620, 0, 99, 136 << 8),
        Open::Dev(d) => stat_node(&Node::Dev(*d)).unwrap_or([0; 144]),
        Open::File(f) => {
            let mode = if f.bytes().starts_with(b"\x7fELF") { 0o100755 } else { 0o100644 };
            stat_bytes(mode, f.bytes().len() as u64, ino(&f.path), 0)
        }
        Open::Dir { path, .. } => stat_bytes(0o040755, 4096, ino(path), 0),
        Open::Pipe(_) => stat_bytes(0o010600, 0, 77, 0),
    }
}

// ------------------------------------------------------------------ open

const O_ACCMODE: u32 = 3;
const O_CREAT: u32 = 0x40;
const O_EXCL: u32 = 0x80;
const O_TRUNC: u32 = 0x200;
const O_APPEND: u32 = 0x400;
const O_DIRECTORY: u32 = 0x1_0000;
const O_CLOEXEC: u32 = 0x8_0000;

fn open_node(n: Node, flags: u32, console: &Option<Arc<Endpoint>>) -> Result<Open, i64> {
    let write = flags & O_ACCMODE != 0;
    match n {
        Node::Dir(p) => {
            if write {
                return Err(EISDIR);
            }
            let ents = list_dir(&p);
            Ok(Open::Dir { path: p, ents, pos: 0 })
        }
        Node::Dev(Dev::Tty) => Ok(Open::Tty(console.clone())),
        Node::Dev(d) => Ok(Open::Dev(d)),
        Node::File(p) => {
            if flags & O_DIRECTORY != 0 {
                return Err(ENOTDIR);
            }
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return Err(EEXIST);
            }
            if write && !p.starts_with("home/") {
                return Err(EROFS);
            }
            let (stat, mut data) = file_bytes(&p).ok_or(ENOENT)?;
            let mut dirty = false;
            if write && flags & O_TRUNC != 0 && !data.is_empty() {
                data.clear();
                dirty = true;
            }
            let pos = if flags & O_APPEND != 0 { data.len() } else { 0 };
            Ok(Open::File(FileOpen { path: p, stat: if write { None } else { stat }, data, pos, flags, dirty }))
        }
        Node::Missing(Some(p)) if flags & O_CREAT != 0 => {
            memfs::write(&p, &[], false).map_err(errno)?;
            Ok(Open::File(FileOpen { path: p, stat: None, data: Vec::new(), pos: 0, flags, dirty: false }))
        }
        Node::Missing(_) if flags & O_CREAT != 0 => Err(EACCES),
        Node::Missing(_) => Err(ENOENT),
    }
}

fn sys_open(dirfd: u64, path: u64, flags: u64) -> R {
    let path = cstr(path)?;
    let (_, n) = resolve_at(dirfd, &path)?;
    let lx = me();
    let console = lx.lock().console.clone();
    let o = open_node(n, flags as u32, &console)?;
    let mut l = lx.lock();
    add_fd(&mut l, Arc::new(Mutex::new(o)), flags as u32 & O_CLOEXEC != 0, 0)
}

// ------------------------------------------------------------ terminal

/// Terminal size the desktop's Terminal window reports.
pub static TERM_COLS: AtomicUsize = AtomicUsize::new(80);
pub static TERM_ROWS: AtomicUsize = AtomicUsize::new(30);

fn tty_write(ep: &Option<Arc<Endpoint>>, data: &[u8]) -> R {
    let Some(ep) = ep else {
        crate::serial_print!("{}", String::from_utf8_lossy(data));
        return Ok(data.len() as u64);
    };
    for chunk in data.chunks(MAX_MESSAGE) {
        let mut tries = 0;
        loop {
            match ep.send(chunk.to_vec(), None) {
                Ok(()) => break,
                Err((Error::QueueFull, _)) if tries < 10_000 => {
                    tries += 1;
                    if sched::kill_pending() {
                        return Err(EINTR);
                    }
                    sched::sleep_ms(1);
                }
                Err(_) => return Err(EIO),
            }
        }
    }
    Ok(data.len() as u64)
}

fn tty_read(ep: &Option<Arc<Endpoint>>, cap: usize) -> Result<Vec<u8>, i64> {
    let Some(ep) = ep else { return Ok(Vec::new()) };
    let tty = tty_for(ep);
    loop {
        {
            let mut t = tty.lock();
            if !t.ready.is_empty() {
                let n = cap.min(t.ready.len());
                if t.canon() {
                    // one line at a time
                    let end = t.ready.iter().position(|&b| b == b'\n').map_or(n, |i| (i + 1).min(n));
                    return Ok(t.ready.drain(..end).collect());
                }
                return Ok(t.ready.drain(..n).collect());
            }
            if t.eof {
                t.eof = false;
                return Ok(Vec::new());
            }
        }
        let msg = match ep.recv(MAX_MESSAGE, true) {
            Ok(m) => m,
            Err(RecvError::PeerClosed) => return Ok(Vec::new()),
            Err(RecvError::Interrupted) => return Err(EINTR),
            Err(_) => return Err(EIO),
        };
        let mut echo: Vec<u8> = Vec::new();
        let mut interrupt = false;
        {
            let mut t = tty.lock();
            let (canon, do_echo, isig) = (t.canon(), t.echo(), t.isig());
            for &b in &msg.data {
                if isig && b == 0x03 {
                    t.edit.clear();
                    t.ready.clear();
                    echo.extend_from_slice(b"^C\n");
                    interrupt = true;
                    break;
                }
                if !canon {
                    t.ready.push_back(b);
                    if do_echo {
                        echo.push(b);
                    }
                    continue;
                }
                match b {
                    0x04 => {
                        if t.edit.is_empty() {
                            t.eof = true;
                        } else {
                            let e = core::mem::take(&mut t.edit);
                            t.ready.extend(e);
                        }
                    }
                    0x08 | 0x7f => {
                        if t.edit.pop().is_some() && do_echo {
                            echo.extend_from_slice(b"\x08 \x08");
                        }
                    }
                    0x15 => {
                        while t.edit.pop().is_some() {
                            if do_echo {
                                echo.extend_from_slice(b"\x08 \x08");
                            }
                        }
                    }
                    b'\r' | b'\n' => {
                        let mut e = core::mem::take(&mut t.edit);
                        e.push(b'\n');
                        t.ready.extend(e);
                        if do_echo {
                            echo.push(b'\n');
                        }
                    }
                    _ => {
                        t.edit.push(b);
                        if do_echo {
                            echo.push(b);
                        }
                    }
                }
            }
        }
        if !echo.is_empty() {
            let _ = tty_write(&Some(ep.clone()), &echo);
        }
        if interrupt {
            // SIGINT's default action
            process::exit_current(process::Exit::Killed);
        }
    }
}

fn tty_readable(ep: &Option<Arc<Endpoint>>) -> bool {
    let Some(ep) = ep else { return true };
    let t = tty_for(ep);
    let t = t.lock();
    !t.ready.is_empty() || t.eof || ep.pending() > 0 || ep.peer_closed()
}

// -------------------------------------------------------------- read/write

fn do_read(d: &Desc, cap: usize) -> Result<Vec<u8>, i64> {
    // Terminal and pipe reads block: do not hold the descriptor lock then.
    let (tty, pipe) = {
        let o = d.lock();
        match &*o {
            Open::Tty(ep) => (Some(ep.clone()), None),
            Open::Pipe(p) if !p.write => (None, Some(p.p.clone())),
            _ => (None, None),
        }
    };
    if let Some(ep) = tty {
        return tty_read(&ep, cap);
    }
    if let Some(p) = pipe {
        loop {
            {
                let mut b = p.buf.lock();
                if !b.is_empty() {
                    let n = cap.min(b.len());
                    return Ok(b.drain(..n).collect());
                }
            }
            if p.writers.load(Ordering::SeqCst) == 0 {
                return Ok(Vec::new());
            }
            if sched::kill_pending() {
                return Err(EINTR);
            }
            sched::sleep_ms(1);
        }
    }
    let mut o = d.lock();
    match &mut *o {
        Open::Dev(Dev::Null) => Ok(Vec::new()),
        Open::Dev(Dev::Zero) => Ok(vec![0; cap]),
        Open::Dev(Dev::Random) => Ok(random_bytes(cap.min(1 << 20))),
        Open::File(f) => {
            if f.flags & O_ACCMODE == 1 {
                return Err(EBADF);
            }
            let data = f.bytes();
            let start = f.pos.min(data.len());
            let n = (data.len() - start).min(cap);
            let v = data[start..start + n].to_vec();
            f.pos += n;
            Ok(v)
        }
        Open::Dir { .. } => Err(EISDIR),
        _ => Err(EBADF),
    }
}

fn do_write(d: &Desc, data: &[u8]) -> R {
    let (tty, pipe) = {
        let o = d.lock();
        match &*o {
            Open::Tty(ep) => (Some(ep.clone()), None),
            Open::Pipe(p) if p.write => (None, Some(p.p.clone())),
            _ => (None, None),
        }
    };
    if let Some(ep) = tty {
        return tty_write(&ep, data);
    }
    if let Some(p) = pipe {
        let mut done = 0;
        while done < data.len() {
            if p.readers.load(Ordering::SeqCst) == 0 {
                return if done > 0 { Ok(done as u64) } else { Err(EPIPE) };
            }
            {
                let mut b = p.buf.lock();
                let room = PIPE_CAP.saturating_sub(b.len());
                let n = room.min(data.len() - done);
                b.extend(&data[done..done + n]);
                done += n;
            }
            if done < data.len() {
                if sched::kill_pending() {
                    return Err(EINTR);
                }
                sched::sleep_ms(1);
            }
        }
        return Ok(done as u64);
    }
    let mut o = d.lock();
    match &mut *o {
        Open::Dev(_) => Ok(data.len() as u64),
        Open::File(f) => {
            if f.flags & O_ACCMODE == 0 {
                return Err(EBADF);
            }
            if f.flags & O_APPEND != 0 {
                f.pos = f.data.len();
            }
            let end = f.pos + data.len();
            if end > quartz_abi::MAX_FILE {
                return Err(ENOSPC);
            }
            if f.data.len() < end {
                f.data.resize(end, 0);
            }
            let p = f.pos;
            f.data[p..end].copy_from_slice(data);
            f.pos = end;
            f.dirty = true;
            Ok(data.len() as u64)
        }
        Open::Dir { .. } => Err(EISDIR),
        _ => Err(EBADF),
    }
}

/// (readable, writable) right now.
fn ready(d: &Desc) -> (bool, bool) {
    let o = d.lock();
    match &*o {
        Open::Tty(ep) => {
            let ep = ep.clone();
            drop(o);
            (tty_readable(&ep), true)
        }
        Open::Pipe(p) => {
            let n = p.p.buf.lock().len();
            if p.write {
                (false, p.p.readers.load(Ordering::SeqCst) == 0 || n < PIPE_CAP)
            } else {
                (n > 0 || p.p.writers.load(Ordering::SeqCst) == 0, false)
            }
        }
        _ => (true, true),
    }
}

// ------------------------------------------------------------- loading

struct Loaded {
    entry: u64,
    phdr: u64,
    phent: u64,
    phnum: u64,
    end: u64,
    interp: Option<String>,
}

fn u16_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?) as u64)
}
fn u32_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?) as u64)
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?).into()
}

/// Map an ELF executable or shared object (`ET_DYN` at `dyn_base`).
fn load_elf(a: &mut AddressSpace, f: &[u8], dyn_base: u64) -> Result<Loaded, i64> {
    if f.len() < 64 || &f[0..4] != b"\x7fELF" || f[4] != 2 || f[5] != 1 {
        return Err(ENOEXEC);
    }
    let ty = u16_at(f, 16).ok_or(ENOEXEC)?;
    if u16_at(f, 18) != Some(0x3e) || !(ty == 2 || ty == 3) {
        return Err(ENOEXEC);
    }
    let bias = if ty == 3 { dyn_base } else { 0 };
    let entry = u64_at(f, 24).ok_or(ENOEXEC)? + bias;
    let phoff = u64_at(f, 32).ok_or(ENOEXEC)? as usize;
    let phent = u16_at(f, 54).ok_or(ENOEXEC)? as usize;
    let phnum = u16_at(f, 56).ok_or(ENOEXEC)? as usize;
    if phent < 56 || phnum == 0 || phnum > 128 || phoff + phent * phnum > f.len() {
        return Err(ENOEXEC);
    }
    let mut pages: BTreeMap<u64, (bool, bool)> = BTreeMap::new();
    let mut segs = Vec::new();
    let (mut phdr, mut interp, mut end) = (0u64, None, 0u64);
    for i in 0..phnum {
        let p = phoff + i * phent;
        let kind = u32_at(f, p).unwrap_or(0);
        let flags = u32_at(f, p + 4).unwrap_or(0);
        let off = u64_at(f, p + 8).unwrap_or(0);
        let va = u64_at(f, p + 16).unwrap_or(0) + bias;
        let filesz = u64_at(f, p + 32).unwrap_or(0);
        let memsz = u64_at(f, p + 40).unwrap_or(0);
        match kind {
            1 if memsz > 0 => {
                if filesz > memsz || off + filesz > f.len() as u64 || va < 0x1000 || va + memsz > layout::STACK_TOP - STACK_BYTES - 0x10_0000 {
                    return Err(ENOEXEC);
                }
                let (w, x) = (flags & 2 != 0, flags & 1 != 0);
                let mut pg = va & !0xfff;
                while pg < va + memsz {
                    let e = pages.entry(pg).or_insert((false, false));
                    e.0 |= w;
                    e.1 |= x;
                    pg += 4096;
                }
                segs.push((va, off, filesz));
                if off <= phoff as u64 && (phoff as u64) < off + filesz {
                    phdr = va + (phoff as u64 - off);
                }
                end = end.max(va + memsz);
            }
            3 => {
                let s = f.get(off as usize..(off + filesz) as usize).ok_or(ENOEXEC)?;
                let s = s.split(|&b| b == 0).next().unwrap_or(b"");
                interp = Some(String::from_utf8_lossy(s).into_owned());
            }
            6 => phdr = va,
            _ => {}
        }
    }
    if segs.is_empty() {
        return Err(ENOEXEC);
    }
    for (&pg, &(w, x)) in &pages {
        // W^X: a page that is both keeps W (code is never written at load time)
        a.map_new(pg, w, x && !w).map_err(errno)?;
    }
    for (va, off, filesz) in segs {
        a.write_bytes(va, &f[off as usize..(off + filesz) as usize]).map_err(errno)?;
    }
    Ok(Loaded { entry, phdr, phent: phent as u64, phnum: phnum as u64, end, interp })
}

/// Build the Linux initial stack (argc, argv, envp, auxv, strings).
fn build_stack(a: &mut AddressSpace, argv: &[String], envp: &[String], m: &Loaded, base: u64, execfn: &str) -> Result<u64, i64> {
    let top = layout::STACK_TOP;
    let mut va = top - STACK_BYTES;
    while va < top {
        a.map_new(va, true, false).map_err(errno)?;
        va += 4096;
    }
    let mut sp = top;
    let mut push_str = |a: &mut AddressSpace, s: &[u8]| -> Result<u64, i64> {
        sp -= s.len() as u64 + 1;
        let mut v = s.to_vec();
        v.push(0);
        a.write_bytes(sp, &v).map_err(errno)?;
        Ok(sp)
    };
    let execfn_p = push_str(a, execfn.as_bytes())?;
    let platform = push_str(a, b"x86_64")?;
    let mut envs = Vec::new();
    for e in envp.iter().rev() {
        envs.push(push_str(a, e.as_bytes())?);
    }
    envs.reverse();
    let mut args = Vec::new();
    for s in argv.iter().rev() {
        args.push(push_str(a, s.as_bytes())?);
    }
    args.reverse();
    let rnd = push_str(a, &random_bytes(16))? ;
    if top - sp > 256 * 1024 {
        return Err(E2BIG);
    }
    let hwcap = unsafe { core::arch::x86_64::__cpuid(1) }.edx as u64;
    let aux: [(u64, u64); 18] = [
        (3, m.phdr),
        (4, m.phent),
        (5, m.phnum),
        (6, 4096),
        (7, base),
        (8, 0),
        (9, m.entry),
        (11, UID as u64),
        (12, UID as u64),
        (13, UID as u64),
        (14, UID as u64),
        (15, platform),
        (16, hwcap),
        (17, 100),
        (23, 0),
        (25, rnd),
        (31, execfn_p),
        (0, 0),
    ];
    let mut words: Vec<u64> = Vec::new();
    words.push(argv.len() as u64);
    words.extend(&args);
    words.push(0);
    words.extend(&envs);
    words.push(0);
    for (k, v) in aux {
        words.push(k);
        words.push(v);
    }
    let mut sp = (sp - 64 - words.len() as u64 * 8) & !0xf;
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    a.write_bytes(sp, &bytes).map_err(errno)?;
    sp &= !0xf;
    Ok(sp)
}

const E2BIG: i64 = 7;

/// A file's contents by Linux path (for the interpreter and `execve`).
fn read_linux_file(lp: &str, exe: &str) -> Result<(String, Vec<u8>), i64> {
    match map_path(lp, exe) {
        Node::File(p) => match file_bytes(&p) {
            Some((Some(s), _)) => Ok((p, s.to_vec())),
            Some((None, d)) => Ok((p, d)),
            None => Err(ENOENT),
        },
        Node::Dir(_) => Err(EACCES),
        _ => Err(ENOENT),
    }
}

/// New address space with `file` loaded: (aspace, entry, stack, brk base).
fn build_image(file: &[u8], argv: &[String], envp: &[String], execfn: &str) -> Result<(AddressSpace, u64, u64, u64), i64> {
    let mut a = AddressSpace::new().map_err(errno)?;
    let main = load_elf(&mut a, file, PIE_BASE)?;
    let (entry, base) = match &main.interp {
        Some(ip) => {
            let (_, data) = read_linux_file(ip, "").map_err(|e| {
                serial_println!("linux: {execfn} needs {ip}, which is not installed");
                e
            })?;
            let il = load_elf(&mut a, &data, INTERP_BASE)?;
            (il.entry, INTERP_BASE)
        }
        None => (main.entry, 0),
    };
    let sp = build_stack(&mut a, argv, envp, &main, base, execfn)?;
    let brk = (main.end + 0xfff) & !0xfff;
    Ok((a, entry, sp, brk))
}

fn default_env() -> Vec<String> {
    [
        "PATH=/bin:/usr/bin:/sbin:/usr/sbin",
        "HOME=/home",
        "USER=you",
        "LOGNAME=you",
        "SHELL=/bin/sh",
        "TERM=vt102",
        "PWD=/home",
        "LANG=C.UTF-8",
        "HOSTNAME=quartz",
        "PS1=\\u@quartz:\\w\\$ ",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn start_regs(entry: u64, sp: u64) -> [u64; 16] {
    let mut r = [0u64; 16];
    r[13] = 0x202;
    r[14] = entry;
    r[15] = sp;
    r
}

/// Linux view of a QuartzOS program path.
fn linux_name(p: &str) -> String {
    if p == "linux/busybox" {
        return "/bin/busybox".into();
    }
    if let Some(n) = p.strip_prefix("linux/bin/") {
        return format!("/bin/{n}");
    }
    format!("/{p}")
}

/// Start a Linux program (from `process::spawn`).
pub fn spawn(path: &str, file: &[u8], args: &[&[u8]], bootstrap: Option<Object>, parent: u64) -> Result<u64, Error> {
    let exe = linux_name(path);
    let mut argv = vec![exe.clone()];
    for a in args {
        argv.push(String::from_utf8_lossy(a).into_owned());
    }
    let (aspace, entry, sp, brk) = build_image(file, &argv, &default_env(), &exe).map_err(|e| {
        serial_println!("linux: cannot start {path}: errno {e}");
        if e == ENOENT { Error::NotFound } else { Error::NotExecutable }
    })?;
    let console = match &bootstrap {
        Some(Object::Channel(ep)) => Some(ep.clone()),
        _ => None,
    };
    let pid = process::register(parent, &exe, aspace, vec![bootstrap])?;
    let tty: Desc = Arc::new(Mutex::new(Open::Tty(console.clone())));
    let fds = (0..3).map(|_| Some(Fd { d: tty.clone(), cloexec: false })).collect();
    // A shell starts in /home; a tool started from the QuartzOS shell starts
    // at / so its paths mean the same as QuartzOS paths (home/Downloads/...).
    let interactive = args.is_empty() || args.first().is_some_and(|a| *a == b"sh" || *a == b"ash");
    let cwd = if interactive { "/home" } else { "/" };
    let lx = Lx { fds, cwd: cwd.into(), brk_base: brk, brk, console, exe: exe.clone(), pgid: pid, umask: 0o022 };
    PROCS.lock().insert(pid, Arc::new(Mutex::new(lx)));
    match process::start_linux_thread(pid, start_regs(entry, sp), 0) {
        Ok(_) => {
            serial_println!("linux: started pid {pid} {exe} (entry {entry:#x})");
            Ok(pid)
        }
        Err(e) => {
            PROCS.lock().remove(&pid);
            process::unregister(pid);
            Err(e)
        }
    }
}

// ------------------------------------------------------------- dispatch

/// Entry from `syscall::dispatch` for threads of Linux processes.
pub fn syscall(f: &mut Frame) {
    let nr = f.rax;
    let a = [f.rdi, f.rsi, f.rdx, f.r10, f.r8, f.r9];
    let r = match nr {
        59 => sys_execve(f, a[0], a[1], a[2]),
        322 => match cstr(a[1]) {
            Ok(p) if p.starts_with('/') || a[0] as i32 == -100 => sys_execve_path(f, p, a[2], a[3]),
            Ok(_) => Err(ENOSYS),
            Err(e) => Err(e),
        },
        56 => sys_clone(f, a[0], a[1], a[2], a[3], a[4]),
        57 | 58 => sys_clone(f, 17, 0, 0, 0, 0),
        _ => call(nr, a),
    };
    f.rax = match r {
        Ok(v) => v,
        Err(e) => (-e) as u64,
    };
}

fn unsupported(nr: u64) -> R {
    static SEEN: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
    if SEEN.lock().insert(nr) {
        serial_println!("linux: pid {} used unsupported system call {nr}", sched::current_pid());
    }
    Err(ENOSYS)
}

fn call(nr: u64, a: [u64; 6]) -> R {
    match nr {
        0 => {
            let d = get_fd(a[0])?;
            let v = do_read(&d, (a[2] as usize).min(1 << 20))?;
            wr(a[1], &v)?;
            Ok(v.len() as u64)
        }
        1 => {
            let d = get_fd(a[0])?;
            let data = rd(a[1], (a[2] as usize).min(1 << 20))?;
            do_write(&d, &data)
        }
        2 => sys_open(-100i64 as u64, a[0], a[1]),
        257 => sys_open(a[0], a[1], a[2]),
        3 => {
            let lx = me();
            let mut l = lx.lock();
            match l.fds.get_mut(a[0] as usize) {
                Some(s @ Some(_)) => {
                    let old = s.take();
                    drop(l);
                    drop(old);
                    Ok(0)
                }
                _ => Err(EBADF),
            }
        }
        4 | 6 => {
            let p = cstr(a[0])?;
            let (_, n) = resolve(&p);
            wr(a[1], &stat_node(&n)?)?;
            Ok(0)
        }
        5 => {
            let d = get_fd(a[0])?;
            let st = stat_open(&d.lock());
            wr(a[1], &st)?;
            Ok(0)
        }
        262 => {
            let p = cstr(a[1])?;
            if p.is_empty() && a[3] & 0x1000 != 0 {
                let d = get_fd(a[0])?;
                let st = stat_open(&d.lock());
                wr(a[2], &st)?;
                return Ok(0);
            }
            let (_, n) = resolve_at(a[0], &p)?;
            wr(a[2], &stat_node(&n)?)?;
            Ok(0)
        }
        8 => sys_lseek(a[0], a[1] as i64, a[2]),
        9 => sys_mmap(a[0], a[1], a[2], a[3], a[4], a[5]),
        10 => {
            let pid = sched::current_pid();
            let (w, x) = (a[2] & 2 != 0, a[2] & 4 != 0);
            process::with_aspace(pid, |sp, _| {
                sp.protect(a[0], a[1], w, x);
                Ok(())
            })
            .map_err(errno)?;
            Ok(0)
        }
        11 => sys_munmap(a[0], a[1]),
        12 => sys_brk(a[0]),
        13 => {
            if a[2] != 0 {
                wr(a[2], &[0u8; 32])?;
            }
            Ok(0)
        }
        14 => {
            if a[2] != 0 {
                wr(a[2], &vec![0u8; (a[3] as usize).clamp(8, 128)])?;
            }
            Ok(0)
        }
        16 => sys_ioctl(a[0], a[1], a[2]),
        17 | 18 => sys_pio(nr == 18, a[0], a[1], a[2], a[3]),
        19 | 20 => sys_iov(nr == 20, a[0], a[1], a[2]),
        21 => sys_access(-100i64 as u64, a[0], a[1]),
        269 | 439 => sys_access(a[0], a[1], a[2]),
        22 | 293 => sys_pipe(a[0], if nr == 293 { a[1] } else { 0 }),
        23 => sys_select(a[0], a[1], a[2], a[3], if a[4] != 0 { Some(timeval_ms(a[4])?) } else { None }),
        270 => sys_select(a[0], a[1], a[2], a[3], if a[4] != 0 { Some(timespec_ms(a[4])?) } else { None }),
        7 => sys_poll(a[0], a[1], if (a[2] as i32) < 0 { None } else { Some(a[2] as u32 as u64) }),
        271 => sys_poll(a[0], a[1], if a[2] != 0 { Some(timespec_ms(a[2])?) } else { None }),
        24 => {
            sched::yield_now();
            Ok(0)
        }
        25 => Err(ENOMEM),
        26 | 27 | 28 | 149 | 150 | 151 | 152 => Ok(0),
        32 => sys_dup(a[0], None, 0),
        33 => sys_dup(a[0], Some(a[1]), 0),
        292 => {
            if a[0] == a[1] {
                return Err(EINVAL);
            }
            sys_dup(a[0], Some(a[1]), a[2])
        }
        34 => loop {
            if sched::kill_pending() {
                return Err(EINTR);
            }
            sched::sleep_ms(100);
        },
        35 => {
            let ms = timespec_ms(a[0])?;
            sched::sleep_ms(ms);
            if a[1] != 0 {
                wr(a[1], &[0u8; 16])?;
            }
            Ok(0)
        }
        230 => {
            let t = timespec_ms(a[2])?;
            let ms = if a[1] & 1 != 0 {
                let now = if a[0] == 0 { unix_ms() } else { crate::apic::now_ms() };
                t.saturating_sub(now)
            } else {
                t
            };
            sched::sleep_ms(ms);
            Ok(0)
        }
        37 => Ok(0),
        39 => Ok(sched::current_pid()),
        110 => Ok(process::ppid(sched::current_pid())),
        186 => Ok(linux_tid()),
        40 => sys_sendfile(a[0], a[1], a[2], a[3]),
        41 => Err(EAFNOSUPPORT),
        60 => sys_exit_thread(a[0] as i32),
        231 => process::exit_current(process::Exit::Code(a[0] as i32 & 0xff)),
        61 => sys_wait4(a[0] as i64, a[1], a[2], a[3]),
        62 => sys_kill(a[0] as i64, a[1]),
        200 | 234 => {
            let me_pid = sched::current_pid();
            let target = if nr == 234 { a[1] } else { a[0] };
            let sig = if nr == 234 { a[2] } else { a[1] };
            if sig == 0 {
                return Ok(0);
            }
            if target == me_pid || target == linux_tid() {
                process::exit_current(process::Exit::Killed);
            }
            Ok(0)
        }
        63 => sys_uname(a[0]),
        72 => sys_fcntl(a[0], a[1], a[2]),
        74 | 75 | 162 => {
            if nr != 162 {
                let d = get_fd(a[0])?;
                let mut g = d.lock();
                if let Open::File(f) = &mut *g {
                    f.flush();
                }
            }
            Ok(0)
        }
        76 => {
            let p = cstr(a[0])?;
            let (_, n) = resolve(&p);
            match n {
                Node::File(p) if p.starts_with("home/") => {
                    let mut d = memfs::read(&p).unwrap_or_default();
                    d.resize(a[1] as usize, 0);
                    memfs::write(&p, &d, false).map_err(errno)?;
                    Ok(0)
                }
                Node::File(_) => Err(EROFS),
                _ => Err(ENOENT),
            }
        }
        77 => {
            let d = get_fd(a[0])?;
            let mut g = d.lock();
            let r = match &mut *g {
                Open::File(f) if f.flags & O_ACCMODE != 0 => {
                    f.data.resize((a[1] as usize).min(quartz_abi::MAX_FILE), 0);
                    f.dirty = true;
                    Ok(0)
                }
                _ => Err(EINVAL),
            };
            r
        }
        _ => call2(nr, a),
    }
}

fn call2(nr: u64, a: [u64; 6]) -> R {
    match nr {
        // known and deliberately absent: rseq, clone3, statx, getdents,
        // io_uring, landlock (callers fall back)
        78 | 334 | 435 | 332 | 425 | 444 => Err(ENOSYS),
        217 => sys_getdents64(a[0], a[1], a[2]),
        79 => {
            let cwd = me().lock().cwd.clone();
            if cwd.len() + 1 > a[1] as usize {
                return Err(ERANGE);
            }
            let mut b = cwd.into_bytes();
            b.push(0);
            wr(a[0], &b)?;
            Ok(b.len() as u64)
        }
        80 => {
            let p = cstr(a[0])?;
            let (abs, n) = resolve(&p);
            match n {
                Node::Dir(_) => {
                    me().lock().cwd = abs;
                    Ok(0)
                }
                Node::Missing(_) => Err(ENOENT),
                _ => Err(ENOTDIR),
            }
        }
        81 => {
            let d = get_fd(a[0])?;
            let p = match &*d.lock() {
                Open::Dir { path, .. } => linux_path_of(path),
                _ => return Err(ENOTDIR),
            };
            me().lock().cwd = p;
            Ok(0)
        }
        82 => sys_rename(-100i64 as u64, a[0], -100i64 as u64, a[1]),
        264 | 316 => sys_rename(a[0], a[1], a[2], a[3]),
        83 => sys_mkdir(-100i64 as u64, a[0]),
        258 => sys_mkdir(a[0], a[1]),
        84 => sys_unlink(-100i64 as u64, a[0], true),
        87 => sys_unlink(-100i64 as u64, a[0], false),
        263 => sys_unlink(a[0], a[1], a[2] & 0x200 != 0),
        86 | 88 | 265 | 266 | 133 | 259 => Err(EPERM),
        89 => sys_readlink(-100i64 as u64, a[0], a[1], a[2]),
        267 => sys_readlink(a[0], a[1], a[2], a[3]),
        90 | 91 | 92 | 93 | 94 | 260 | 268 | 280 | 132 | 235 => Ok(0),
        95 => {
            let lx = me();
            let mut l = lx.lock();
            let old = l.umask;
            l.umask = a[0] as u32 & 0o777;
            Ok(old as u64)
        }
        96 => {
            if a[0] != 0 {
                let ms = unix_ms();
                let mut b = [0u8; 16];
                b[0..8].copy_from_slice(&(ms / 1000).to_le_bytes());
                b[8..16].copy_from_slice(&((ms % 1000) * 1000).to_le_bytes());
                wr(a[0], &b)?;
            }
            Ok(0)
        }
        201 => {
            let s = unix_ms() / 1000;
            if a[0] != 0 {
                wr(a[0], &s.to_le_bytes())?;
            }
            Ok(s)
        }
        228 => {
            let ms = if matches!(a[0], 0 | 5 | 8 | 11) { unix_ms() } else { crate::apic::now_ms() };
            put_timespec(a[1], ms)?;
            Ok(0)
        }
        229 => {
            if a[1] != 0 {
                put_timespec(a[1], 1)?;
            }
            Ok(0)
        }
        97 => sys_rlimit(a[0], a[1]),
        302 => {
            if a[3] != 0 {
                sys_rlimit(a[1], a[3])?;
            }
            Ok(0)
        }
        98 => {
            wr(a[1], &[0u8; 144])?;
            Ok(0)
        }
        99 => {
            let si = process::sys_info();
            let mut b = [0u8; 112];
            b[0..8].copy_from_slice(&(crate::apic::now_ms() / 1000).to_le_bytes());
            b[32..40].copy_from_slice(&si.mem_total.to_le_bytes());
            b[40..48].copy_from_slice(&si.mem_free.to_le_bytes());
            b[80..82].copy_from_slice(&(si.process_count as u16).to_le_bytes());
            b[104..108].copy_from_slice(&1u32.to_le_bytes());
            wr(a[0], &b)?;
            Ok(0)
        }
        100 => {
            if a[0] != 0 {
                wr(a[0], &[0u8; 32])?;
            }
            Ok(crate::apic::now_ms() / 10)
        }
        102 | 104 | 107 | 108 => Ok(UID as u64),
        105 | 106 | 113 | 114 | 116 | 117 | 119 | 122 | 123 => Ok(0),
        115 => Ok(0),
        118 | 120 => {
            for p in [a[0], a[1], a[2]] {
                if p != 0 {
                    wr(p, &UID.to_le_bytes())?;
                }
            }
            Ok(0)
        }
        109 => {
            let pid = sched::current_pid();
            let target = if a[0] == 0 { pid } else { a[0] };
            let pg = if a[1] == 0 { target } else { a[1] };
            let l = PROCS.lock().get(&target).cloned().ok_or(ESRCH)?;
            l.lock().pgid = pg;
            Ok(0)
        }
        111 => Ok(me().lock().pgid),
        121 => {
            let pid = if a[0] == 0 { sched::current_pid() } else { a[0] };
            let l = PROCS.lock().get(&pid).cloned().ok_or(ESRCH)?;
            let g = l.lock().pgid;
            Ok(g)
        }
        112 => {
            let pid = sched::current_pid();
            me().lock().pgid = pid;
            Ok(pid)
        }
        124 => Ok(me().lock().pgid),
        131 => {
            if a[1] != 0 {
                let mut b = [0u8; 24];
                b[8..12].copy_from_slice(&2u32.to_le_bytes()); // SS_DISABLE
                wr(a[1], &b)?;
            }
            Ok(0)
        }
        15 => Err(ENOSYS),
        135 => Ok(0),
        137 | 138 => {
            let mut b = [0u8; 120];
            b[0..8].copy_from_slice(&0x0102_1994u64.to_le_bytes());
            b[8..16].copy_from_slice(&4096u64.to_le_bytes());
            let (used, _) = memfs::usage();
            let total = (quartz_abi::HOME_CAPACITY / 4096) as u64;
            b[16..24].copy_from_slice(&total.to_le_bytes());
            let free = total.saturating_sub(used as u64 / 4096);
            b[24..32].copy_from_slice(&free.to_le_bytes());
            b[32..40].copy_from_slice(&free.to_le_bytes());
            b[64..72].copy_from_slice(&255u64.to_le_bytes());
            b[72..80].copy_from_slice(&4096u64.to_le_bytes());
            wr(a[1], &b)?;
            Ok(0)
        }
        157 => {
            if a[0] == 16 && a[1] != 0 {
                wr(a[1], b"linux\0")?;
            }
            Ok(0)
        }
        158 => match a[0] {
            0x1002 => {
                sched::set_fs_base(a[1]);
                Ok(0)
            }
            0x1003 => {
                wr(a[1], &sched::fs_base().to_le_bytes())?;
                Ok(0)
            }
            _ => Err(EINVAL),
        },
        202 => sys_futex(a[0], a[1], a[2], a[3], a[4]),
        204 => {
            let n = (a[1] as usize).min(128);
            let mut m = vec![0u8; n];
            if n > 0 {
                m[0] = 1;
            }
            wr(a[2], &m)?;
            Ok(n as u64)
        }
        203 => Ok(0),
        309 => {
            if a[0] != 0 {
                wr(a[0], &0u32.to_le_bytes())?;
            }
            if a[1] != 0 {
                wr(a[1], &0u32.to_le_bytes())?;
            }
            Ok(0)
        }
        218 => {
            CLEAR_TID.lock().insert(sched::current_tid(), a[0]);
            Ok(linux_tid())
        }
        273 => Ok(0),
        318 => {
            let n = (a[1] as usize).min(1 << 20);
            wr(a[0], &random_bytes(n))?;
            Ok(n as u64)
        }
        436 => {
            let lx = me();
            let mut l = lx.lock();
            let hi = (a[1] as usize).min(l.fds.len().saturating_sub(1));
            let mut taken = Vec::new();
            for i in a[0] as usize..=hi {
                if a[2] & 4 != 0 {
                    if let Some(Some(f)) = l.fds.get_mut(i) {
                        f.cloexec = true;
                    }
                } else if let Some(s) = l.fds.get_mut(i) {
                    taken.push(s.take());
                }
            }
            drop(l);
            drop(taken);
            Ok(0)
        }
        _ => unsupported(nr),
    }
}

// ---------------------------------------------------------- file calls

fn sys_lseek(fd: u64, off: i64, whence: u64) -> R {
    let d = get_fd(fd)?;
    let mut o = d.lock();
    match &mut *o {
        Open::File(f) => {
            let base = match whence {
                0 => 0,
                1 => f.pos as i64,
                2 => f.bytes().len() as i64,
                _ => return Err(EINVAL),
            };
            let n = base + off;
            if n < 0 {
                return Err(EINVAL);
            }
            f.pos = n as usize;
            Ok(n as u64)
        }
        Open::Dir { pos, .. } => {
            if whence == 0 && off >= 0 {
                *pos = off as usize;
                Ok(off as u64)
            } else {
                Err(EINVAL)
            }
        }
        Open::Dev(_) => Ok(0),
        _ => Err(ESPIPE),
    }
}

fn sys_pio(write: bool, fd: u64, buf: u64, n: u64, off: u64) -> R {
    let d = get_fd(fd)?;
    let mut o = d.lock();
    let Open::File(f) = &mut *o else { return Err(ESPIPE) };
    let off = off as usize;
    if write {
        if f.flags & O_ACCMODE == 0 {
            return Err(EBADF);
        }
        let data = rd(buf, (n as usize).min(1 << 20))?;
        let end = off + data.len();
        if end > quartz_abi::MAX_FILE {
            return Err(ENOSPC);
        }
        if f.data.len() < end {
            f.data.resize(end, 0);
        }
        f.data[off..end].copy_from_slice(&data);
        f.dirty = true;
        Ok(data.len() as u64)
    } else {
        let data = f.bytes();
        let s = off.min(data.len());
        let k = (data.len() - s).min(n as usize);
        let v = data[s..s + k].to_vec();
        drop(o);
        wr(buf, &v)?;
        Ok(k as u64)
    }
}

fn sys_iov(write: bool, fd: u64, iov: u64, cnt: u64) -> R {
    let d = get_fd(fd)?;
    let mut total = 0u64;
    for i in 0..cnt.min(1024) {
        let base = rd_u64(iov + i * 16)?;
        let len = rd_u64(iov + i * 16 + 8)? as usize;
        if len == 0 {
            continue;
        }
        if write {
            let data = rd(base, len.min(1 << 20))?;
            let n = do_write(&d, &data)?;
            total += n;
            if (n as usize) < data.len() {
                break;
            }
        } else {
            let v = do_read(&d, len.min(1 << 20))?;
            wr(base, &v)?;
            total += v.len() as u64;
            if v.len() < len {
                break;
            }
        }
    }
    Ok(total)
}

fn sys_sendfile(out: u64, inp: u64, offp: u64, count: u64) -> R {
    let src = get_fd(inp)?;
    let dst = get_fd(out)?;
    let data = if offp != 0 {
        let off = rd_u64(offp)? as usize;
        let o = src.lock();
        let Open::File(f) = &*o else { return Err(EINVAL) };
        let b = f.bytes();
        let s = off.min(b.len());
        let v = b[s..(s + count as usize).min(b.len())].to_vec();
        drop(o);
        wr(offp, &((off + v.len()) as u64).to_le_bytes())?;
        v
    } else {
        do_read(&src, (count as usize).min(1 << 20))?
    };
    do_write(&dst, &data)
}

fn sys_access(dirfd: u64, path: u64, mode: u64) -> R {
    let p = cstr(path)?;
    let (_, n) = resolve_at(dirfd, &p)?;
    match n {
        Node::Missing(_) => Err(ENOENT),
        Node::File(p) => {
            if mode & 2 != 0 && !p.starts_with("home/") {
                return Err(EROFS);
            }
            if mode & 1 != 0 && !is_exec_file(&p) {
                return Err(EACCES);
            }
            Ok(0)
        }
        Node::Dir(p) => {
            if mode & 2 != 0 && !(p == "home" || p.starts_with("home/")) {
                return Err(EROFS);
            }
            Ok(0)
        }
        Node::Dev(_) => Ok(0),
    }
}

fn sys_pipe(fds: u64, flags: u64) -> R {
    let p = Arc::new(Pipe { buf: Mutex::new(VecDeque::new()), readers: AtomicUsize::new(0), writers: AtomicUsize::new(0) });
    let r: Desc = Arc::new(Mutex::new(Open::Pipe(PipeEnd::new(&p, false))));
    let w: Desc = Arc::new(Mutex::new(Open::Pipe(PipeEnd::new(&p, true))));
    let cloexec = flags & O_CLOEXEC as u64 != 0;
    let lx = me();
    let mut l = lx.lock();
    let a = add_fd(&mut l, r, cloexec, 0)?;
    let b = match add_fd(&mut l, w, cloexec, 0) {
        Ok(b) => b,
        Err(e) => {
            l.fds[a as usize] = None;
            return Err(e);
        }
    };
    drop(l);
    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&(a as u32).to_le_bytes());
    out[4..8].copy_from_slice(&(b as u32).to_le_bytes());
    wr(fds, &out)?;
    Ok(0)
}

fn sys_dup(fd: u64, to: Option<u64>, flags: u64) -> R {
    let lx = me();
    let mut l = lx.lock();
    let d = l.fds.get(fd as usize).and_then(|f| f.as_ref()).map(|f| f.d.clone()).ok_or(EBADF)?;
    let cloexec = flags & O_CLOEXEC as u64 != 0;
    match to {
        None => add_fd(&mut l, d, false, 0),
        Some(t) => {
            if t == fd {
                return Ok(t);
            }
            if t >= 1024 {
                return Err(EBADF);
            }
            if l.fds.len() <= t as usize {
                l.fds.resize(t as usize + 1, None);
            }
            let old = l.fds[t as usize].replace(Fd { d, cloexec });
            drop(l);
            drop(old);
            Ok(t)
        }
    }
}

fn sys_fcntl(fd: u64, cmd: u64, arg: u64) -> R {
    let lx = me();
    let mut l = lx.lock();
    let ent = l.fds.get_mut(fd as usize).and_then(|f| f.as_mut()).ok_or(EBADF)?;
    match cmd {
        0 | 1030 => {
            let d = ent.d.clone();
            add_fd(&mut l, d, cmd == 1030, arg as usize)
        }
        1 => Ok(ent.cloexec as u64),
        2 => {
            ent.cloexec = arg & 1 != 0;
            Ok(0)
        }
        3 => {
            let d = ent.d.clone();
            drop(l);
            let fl = match &*d.lock() {
                Open::File(f) => f.flags as u64 & !(O_CLOEXEC as u64),
                Open::Pipe(p) => p.write as u64,
                Open::Dir { .. } => 0,
                _ => 2,
            };
            Ok(fl)
        }
        4 | 5 | 6 | 7 | 8 | 9 => Ok(0),
        1031 | 1032 => Ok(PIPE_CAP as u64),
        _ => Err(EINVAL),
    }
}

fn sys_getdents64(fd: u64, buf: u64, cap: u64) -> R {
    let d = get_fd(fd)?;
    let mut o = d.lock();
    let Open::Dir { ents, pos, .. } = &mut *o else { return Err(ENOTDIR) };
    let mut out = Vec::new();
    while *pos < ents.len() {
        let (name, ty) = &ents[*pos];
        let reclen = (19 + name.len() + 1 + 7) & !7;
        if out.len() + reclen > cap as usize {
            break;
        }
        let start = out.len();
        out.extend_from_slice(&ino(name).to_le_bytes());
        out.extend_from_slice(&((*pos + 1) as u64).to_le_bytes());
        out.extend_from_slice(&(reclen as u16).to_le_bytes());
        out.push(*ty);
        out.extend_from_slice(name.as_bytes());
        out.resize(start + reclen, 0);
        *pos += 1;
    }
    if out.is_empty() && *pos < ents.len() {
        return Err(EINVAL);
    }
    drop(o);
    wr(buf, &out)?;
    Ok(out.len() as u64)
}

fn home_path(n: &Node) -> Result<String, i64> {
    match n {
        Node::File(p) | Node::Dir(p) if p.starts_with("home/") => Ok(p.clone()),
        Node::Missing(Some(p)) => Ok(p.clone()),
        Node::Missing(None) => Err(ENOENT),
        _ => Err(EROFS),
    }
}

fn sys_mkdir(dirfd: u64, path: u64) -> R {
    let p = cstr(path)?;
    let (_, n) = resolve_at(dirfd, &p)?;
    match n {
        Node::Missing(Some(p)) => memfs::mkdir(&p).map(|_| 0).map_err(errno),
        Node::Missing(None) => Err(ENOENT),
        _ => Err(EEXIST),
    }
}

fn sys_unlink(dirfd: u64, path: u64, dir: bool) -> R {
    let p = cstr(path)?;
    let (_, n) = resolve_at(dirfd, &p)?;
    match &n {
        Node::Dir(d) if dir => {
            let q = home_path(&n)?;
            if list_dir(d).len() > 2 {
                return Err(ENOTEMPTY);
            }
            memfs::delete(&q).map(|_| 0).map_err(errno)
        }
        Node::Dir(_) => Err(EISDIR),
        Node::File(_) if dir => Err(ENOTDIR),
        Node::File(_) => {
            let q = home_path(&n)?;
            memfs::delete(&q).map(|_| 0).map_err(errno)
        }
        Node::Missing(_) => Err(ENOENT),
        Node::Dev(_) => Err(EPERM),
    }
}

fn sys_rename(odir: u64, old: u64, ndir: u64, new: u64) -> R {
    let (o, n) = (cstr(old)?, cstr(new)?);
    let (_, on) = resolve_at(odir, &o)?;
    let (_, nn) = resolve_at(ndir, &n)?;
    let src = home_path(&on)?;
    let dst = match &nn {
        Node::Dir(_) => return Err(EISDIR),
        other => home_path(other)?,
    };
    match on {
        Node::File(_) => {
            let data = memfs::read(&src).ok_or(ENOENT)?;
            memfs::write(&dst, &data, false).map_err(errno)?;
            memfs::delete(&src).map_err(errno)?;
            Ok(0)
        }
        Node::Dir(_) => {
            // move every entry below the directory
            memfs::mkdir(&dst).map_err(errno)?;
            let pre = format!("{src}/");
            let mut all = memfs::list();
            all.sort();
            for e in all {
                if let Some(rest) = e.strip_prefix(pre.as_str()) {
                    let target = format!("{dst}/{rest}");
                    if let Some(t) = target.strip_suffix('/') {
                        let _ = memfs::mkdir(t);
                    } else if let Some(d) = memfs::read(&e) {
                        memfs::write(&target, &d, false).map_err(errno)?;
                    }
                }
            }
            memfs::delete(&src).map_err(errno)?;
            Ok(0)
        }
        _ => Err(ENOENT),
    }
}

fn sys_readlink(dirfd: u64, path: u64, buf: u64, cap: u64) -> R {
    let p = cstr(path)?;
    let (abs, n) = resolve_at(dirfd, &p)?;
    if abs == "/proc/self/exe" {
        let exe = me().lock().exe.clone();
        let b = exe.as_bytes();
        let k = b.len().min(cap as usize);
        wr(buf, &b[..k])?;
        return Ok(k as u64);
    }
    match n {
        Node::Missing(_) => Err(ENOENT),
        _ => Err(EINVAL),
    }
}

fn sys_rlimit(res: u64, out: u64) -> R {
    let (cur, max) = match res {
        3 => (8u64 << 20, u64::MAX),
        7 => (1024, 4096),
        _ => (u64::MAX, u64::MAX),
    };
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&cur.to_le_bytes());
    b[8..16].copy_from_slice(&max.to_le_bytes());
    wr(out, &b)?;
    Ok(0)
}

fn sys_uname(buf: u64) -> R {
    let mut b = [0u8; 390];
    for (i, s) in ["Linux", "quartz", "6.8.0-quartzos", "#1 SMP QuartzOS Linux compatibility", "x86_64", "(none)"].iter().enumerate() {
        b[i * 65..i * 65 + s.len()].copy_from_slice(s.as_bytes());
    }
    wr(buf, &b)?;
    Ok(0)
}

fn sys_ioctl(fd: u64, req: u64, arg: u64) -> R {
    let d = get_fd(fd)?;
    let ep = match &*d.lock() {
        Open::Tty(ep) => ep.clone(),
        _ => return Err(ENOTTY),
    };
    let Some(ep) = ep else { return Err(ENOTTY) };
    let tty = tty_for(&ep);
    match req {
        0x5401 => {
            let t = tty.lock().termios;
            wr(arg, &t)?;
            Ok(0)
        }
        0x5402..=0x5404 => {
            let b = rd(arg, 36)?;
            tty.lock().termios.copy_from_slice(&b);
            Ok(0)
        }
        0x5413 => {
            let mut b = [0u8; 8];
            b[0..2].copy_from_slice(&(TERM_ROWS.load(Ordering::Relaxed) as u16).to_le_bytes());
            b[2..4].copy_from_slice(&(TERM_COLS.load(Ordering::Relaxed) as u16).to_le_bytes());
            wr(arg, &b)?;
            Ok(0)
        }
        0x540f => {
            let mine = me().lock().pgid;
            let g = tty.lock().pgrp;
            // a group whose leader is gone no longer owns the terminal
            let g = if g != 0 && PROCS.lock().contains_key(&g) { g } else { mine };
            wr(arg, &(g as u32).to_le_bytes())?;
            Ok(0)
        }
        0x5410 => {
            let g = u32::from_le_bytes(rd(arg, 4)?.try_into().unwrap()) as u64;
            tty.lock().pgrp = g;
            Ok(0)
        }
        0x5429 => {
            wr(arg, &(me().lock().pgid as u32).to_le_bytes())?;
            Ok(0)
        }
        0x540e | 0x5414 | 0x5421 | 0x540b | 0x5422 => Ok(0),
        0x541b => {
            let n = tty.lock().ready.len() + ep.pending();
            wr(arg, &(n as u32).to_le_bytes())?;
            Ok(0)
        }
        _ => Err(EINVAL),
    }
}

fn timeval_ms(ptr: u64) -> Result<u64, i64> {
    let b = rd(ptr, 16)?;
    let s = i64::from_le_bytes(b[0..8].try_into().unwrap()).max(0) as u64;
    let us = i64::from_le_bytes(b[8..16].try_into().unwrap()).max(0) as u64;
    Ok(s * 1000 + us.div_ceil(1000))
}

fn sys_poll(fds: u64, n: u64, timeout: Option<u64>) -> R {
    if n > 1024 {
        return Err(EINVAL);
    }
    let raw = rd(fds, n as usize * 8)?;
    let deadline = timeout.map(|t| crate::apic::now_ms() + t);
    loop {
        let mut out = raw.clone();
        let mut count = 0;
        for i in 0..n as usize {
            let e = &mut out[i * 8..i * 8 + 8];
            let fd = i32::from_le_bytes(e[0..4].try_into().unwrap());
            let ev = u16::from_le_bytes(e[4..6].try_into().unwrap());
            let mut rev = 0u16;
            if fd >= 0 {
                match get_fd(fd as u64) {
                    Ok(d) => {
                        let (r, w) = ready(&d);
                        if r && ev & 1 != 0 {
                            rev |= 1;
                        }
                        if w && ev & 4 != 0 {
                            rev |= 4;
                        }
                    }
                    Err(_) => rev = 0x20,
                }
            }
            e[6..8].copy_from_slice(&rev.to_le_bytes());
            if rev != 0 {
                count += 1;
            }
        }
        let expired = deadline.is_some_and(|d| crate::apic::now_ms() >= d);
        if count > 0 || expired {
            wr(fds, &out)?;
            return Ok(count);
        }
        if sched::kill_pending() {
            return Err(EINTR);
        }
        sched::sleep_ms(2);
    }
}

fn sys_select(n: u64, rfds: u64, wfds: u64, efds: u64, timeout: Option<u64>) -> R {
    let n = n.min(1024) as usize;
    let bytes = n.div_ceil(64) * 8;
    let rin = if rfds != 0 { rd(rfds, bytes)? } else { vec![0; bytes] };
    let win = if wfds != 0 { rd(wfds, bytes)? } else { vec![0; bytes] };
    let deadline = timeout.map(|t| crate::apic::now_ms() + t);
    loop {
        let (mut rout, mut wout) = (vec![0u8; bytes], vec![0u8; bytes]);
        let mut count = 0;
        for fd in 0..n {
            let (wr_, ww) = (rin[fd / 8] >> (fd % 8) & 1 != 0, win[fd / 8] >> (fd % 8) & 1 != 0);
            if !wr_ && !ww {
                continue;
            }
            let d = get_fd(fd as u64)?;
            let (r, w) = ready(&d);
            if wr_ && r {
                rout[fd / 8] |= 1 << (fd % 8);
                count += 1;
            }
            if ww && w {
                wout[fd / 8] |= 1 << (fd % 8);
                count += 1;
            }
        }
        let expired = deadline.is_some_and(|d| crate::apic::now_ms() >= d);
        if count > 0 || expired {
            if rfds != 0 {
                wr(rfds, &rout)?;
            }
            if wfds != 0 {
                wr(wfds, &wout)?;
            }
            if efds != 0 {
                wr(efds, &vec![0u8; bytes])?;
            }
            return Ok(count);
        }
        if sched::kill_pending() {
            return Err(EINTR);
        }
        sched::sleep_ms(2);
    }
}

// --------------------------------------------------------------- memory

fn find_free(a: &AddressSpace, next: &mut u64, len: u64) -> Result<u64, i64> {
    let mut va = (*next).max(layout::MMAP_BASE);
    for _ in 0..4096 {
        if va + len > layout::MMAP_MAX {
            va = layout::MMAP_BASE;
        }
        if a.range_free(va, len) {
            *next = va + len;
            return Ok(va);
        }
        va += len.max(0x10_000);
    }
    Err(ENOMEM)
}

fn sys_mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> R {
    if len == 0 || off & 0xfff != 0 {
        return Err(EINVAL);
    }
    let len = (len + 0xfff) & !0xfff;
    if len > 1 << 30 {
        return Err(ENOMEM);
    }
    let anon = flags & 0x20 != 0;
    let fixed = flags & 0x10 != 0 || flags & 0x10_0000 != 0;
    let data: Option<Vec<u8>> = if anon {
        None
    } else {
        let d = get_fd(fd)?;
        let o = d.lock();
        match &*o {
            Open::File(f) => {
                let b = f.bytes();
                let s = (off as usize).min(b.len());
                Some(b[s..(s + len as usize).min(b.len())].to_vec())
            }
            Open::Dev(Dev::Zero) => None,
            _ => return Err(ENODEV),
        }
    };
    let (w, x) = (prot & 2 != 0, prot & 4 != 0);
    let pid = sched::current_pid();
    process::with_aspace(pid, |a, next| {
        let va = if fixed {
            if addr & 0xfff != 0 || addr < 0x1000 || addr + len > layout::USER_TOP {
                return Err(Error::InvalidArgument);
            }
            let mut p = addr;
            while p < addr + len {
                a.unmap(p);
                p += 4096;
            }
            addr
        } else if addr != 0 && addr & 0xfff == 0 && addr >= 0x10_000 && addr + len < layout::STACK_TOP - STACK_BYTES && a.range_free(addr, len) {
            addr
        } else {
            find_free(a, next, len).map_err(|_| Error::NoMemory)?
        };
        let mut p = 0;
        while p < len {
            if let Err(e) = a.map_new(va + p, w, x && !w) {
                let mut q = 0;
                while q < p {
                    a.unmap(va + q);
                    q += 4096;
                }
                return Err(e);
            }
            p += 4096;
        }
        if let Some(d) = &data {
            a.write_bytes(va, d)?;
        }
        Ok(va)
    })
    .map_err(errno)
}

const ENODEV: i64 = 19;

fn sys_munmap(addr: u64, len: u64) -> R {
    if addr & 0xfff != 0 || len == 0 {
        return Err(EINVAL);
    }
    let pid = sched::current_pid();
    process::with_aspace(pid, |a, _| {
        let mut p = addr;
        while p < addr.saturating_add(len) {
            a.unmap(p);
            p += 4096;
        }
        Ok(0)
    })
    .map_err(errno)
}

fn sys_brk(want: u64) -> R {
    let lx = me();
    let mut l = lx.lock();
    if want < l.brk_base || want > l.brk_base + (1 << 30) {
        return Ok(l.brk);
    }
    let pid = sched::current_pid();
    let (old_top, new_top) = ((l.brk + 0xfff) & !0xfff, (want + 0xfff) & !0xfff);
    let ok = process::with_aspace(pid, |a, _| {
        if new_top > old_top {
            let mut p = old_top;
            while p < new_top {
                if let Err(e) = a.map_new(p, true, false) {
                    let mut q = old_top;
                    while q < p {
                        a.unmap(q);
                        q += 4096;
                    }
                    return Err(e);
                }
                p += 4096;
            }
        } else {
            let mut p = new_top;
            while p < old_top {
                a.unmap(p);
                p += 4096;
            }
        }
        Ok(())
    });
    if ok.is_ok() {
        l.brk = want;
    }
    Ok(l.brk)
}

// --------------------------------------------------------------- threads

fn linux_tid() -> u64 {
    let pid = sched::current_pid();
    let tid = sched::current_tid();
    if process::main_tid(pid) == tid {
        pid
    } else {
        tid + TID_OFFSET
    }
}

fn sys_futex(addr: u64, op: u64, val: u64, timeout: u64, _addr2: u64) -> R {
    let pid = sched::current_pid();
    if addr & 3 != 0 {
        return Err(EINVAL);
    }
    match op & 0x7f {
        0 | 9 => {
            let ms = if timeout == 0 {
                quartz_abi::WAIT_FOREVER
            } else {
                let t = timespec_ms(timeout)?;
                if op & 0x7f == 9 {
                    let now = if op & 256 != 0 { unix_ms() } else { crate::apic::now_ms() };
                    t.saturating_sub(now).max(1)
                } else {
                    t.max(1)
                }
            };
            match crate::futex::wait(pid, addr, val as u32, ms) {
                Ok(0) => Ok(0),
                Ok(_) => Err(ETIMEDOUT),
                Err(Error::WouldBlock) => Err(EAGAIN),
                Err(Error::Interrupted) => Err(EINTR),
                Err(e) => Err(errno(e)),
            }
        }
        1 | 10 => Ok(crate::futex::wake(pid, addr, val.min(i32::MAX as u64))),
        3 | 4 | 5 => Ok(crate::futex::wake(pid, addr, u32::MAX as u64)),
        _ => Err(ENOSYS),
    }
}

fn clear_tid_on_exit() {
    let tid = sched::current_tid();
    if let Some(addr) = CLEAR_TID.lock().remove(&tid) {
        if addr != 0 && wr(addr, &0u32.to_le_bytes()).is_ok() {
            crate::futex::wake(sched::current_pid(), addr, 1);
        }
    }
}

fn sys_exit_thread(code: i32) -> ! {
    clear_tid_on_exit();
    process::thread_exit(code & 0xff)
}

fn wait_status(st: &ExitStatus) -> u32 {
    match st.kind {
        exit_kind::EXITED => (st.code as u32 & 0xff) << 8,
        exit_kind::FAULT => match st.code {
            0 => 8,
            6 => 4,
            _ => 11,
        },
        _ => 9,
    }
}

fn sys_wait4(pid: i64, status: u64, options: u64, rusage: u64) -> R {
    let caller = sched::current_pid();
    let block = options & 1 == 0;
    let r = if pid <= 0 {
        process::wait_any(caller, block)
    } else {
        process::wait(caller, pid as u64, block).map(|st| (pid as u64, st))
    };
    match r {
        Ok((cpid, st)) => {
            if status != 0 {
                wr(status, &wait_status(&st).to_le_bytes())?;
            }
            if rusage != 0 {
                wr(rusage, &[0u8; 144])?;
            }
            Ok(cpid)
        }
        Err(Error::WouldBlock) => Ok(0),
        Err(Error::Interrupted) => Err(EINTR),
        Err(_) => Err(ECHILD),
    }
}

fn sys_kill(pid: i64, sig: u64) -> R {
    let me_pid = sched::current_pid();
    if pid <= 0 || sig == 0 || sig == 17 || sig == 18 || sig == 20 || sig == 21 || sig == 22 || sig == 28 {
        if pid > 0 && sig == 0 && !process::kernel_child_running(pid as u64) && !PROCS.lock().contains_key(&(pid as u64)) {
            return Err(ESRCH);
        }
        return Ok(0); // no signal delivery yet: ignorable signals and groups
    }
    if pid as u64 == me_pid {
        process::exit_current(process::Exit::Killed);
    }
    process::kill(me_pid, pid as u64).map(|_| 0).map_err(|e| if e == Error::NoSuchProcess { ESRCH } else { EPERM })
}

// ------------------------------------------------------- exec and clone

fn sys_execve(f: &mut Frame, path: u64, argv: u64, envp: u64) -> R {
    let p = cstr(path)?;
    sys_execve_path(f, p, argv, envp)
}

fn sys_execve_path(f: &mut Frame, path: String, argv: u64, envp: u64) -> R {
    let mut args = str_array(argv)?;
    let env = str_array(envp)?;
    if args.is_empty() {
        args.push(path.clone());
    }
    let (abs, _) = resolve(&path);
    let exe_now = me().lock().exe.clone();
    let (mut qpath, mut data) = read_linux_file(&abs, &exe_now)?;
    let mut exe = abs.clone();
    // `#!interpreter [arg]` scripts (one level)
    if data.starts_with(b"#!") {
        let line_end = data.iter().position(|&b| b == b'\n').unwrap_or(data.len()).min(256);
        let line = String::from_utf8_lossy(&data[2..line_end]).trim().to_string();
        let mut parts = line.splitn(2, char::is_whitespace);
        let interp = parts.next().unwrap_or("").to_string();
        if interp.is_empty() {
            return Err(ENOEXEC);
        }
        let mut na = vec![interp.clone()];
        if let Some(arg) = parts.next() {
            let arg = arg.trim();
            if !arg.is_empty() {
                na.push(arg.to_string());
            }
        }
        na.push(abs.clone());
        na.extend(args.into_iter().skip(1));
        args = na;
        let (ia, _) = resolve(&interp);
        let (q, d) = read_linux_file(&ia, &exe_now)?;
        qpath = q;
        data = d;
        exe = ia;
    }
    if !data.starts_with(b"\x7fELF") {
        return Err(ENOEXEC);
    }
    if qpath.starts_with("bin/") {
        return Err(ENOEXEC); // a QuartzOS program, not a Linux one
    }
    let (aspace, entry, sp, brk) = build_image(&data, &args, &env, &exe)?;
    let name = args.first().cloned().unwrap_or_else(|| exe.clone());
    process::replace_aspace(aspace, &name).map_err(errno)?;
    {
        let lx = me();
        let mut l = lx.lock();
        let mut closed = Vec::new();
        for s in l.fds.iter_mut() {
            if s.as_ref().is_some_and(|x| x.cloexec) {
                closed.push(s.take());
            }
        }
        l.brk_base = brk;
        l.brk = brk;
        l.exe = exe;
        drop(l);
        drop(closed);
    }
    CLEAR_TID.lock().remove(&sched::current_tid());
    sched::set_fs_base(0);
    let regs = start_regs(entry, sp);
    unsafe { core::ptr::write(f as *mut Frame as *mut [u64; 16], regs) };
    Ok(0)
}

const CLONE_VM: u64 = 0x100;
const CLONE_VFORK: u64 = 0x4000;
const CLONE_THREAD: u64 = 0x1_0000;
const CLONE_SETTLS: u64 = 0x8_0000;
const CLONE_PARENT_SETTID: u64 = 0x10_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x20_0000;
const CLONE_CHILD_SETTID: u64 = 0x100_0000;

fn sys_clone(f: &mut Frame, flags: u64, stack: u64, ptid: u64, ctid: u64, tls: u64) -> R {
    let pid = sched::current_pid();
    let mut regs: [u64; 16] = unsafe { core::ptr::read(f as *const Frame as *const [u64; 16]) };
    regs[0] = 0;
    if stack != 0 {
        regs[15] = stack;
    }
    let fs = if flags & CLONE_SETTLS != 0 { tls } else { sched::fs_base() };
    if flags & CLONE_THREAD != 0 {
        if flags & CLONE_VM == 0 {
            return Err(EINVAL);
        }
        let tid = process::start_linux_thread(pid, regs, fs).map_err(errno)?;
        let ltid = tid + TID_OFFSET;
        if flags & CLONE_CHILD_CLEARTID != 0 {
            CLEAR_TID.lock().insert(tid, ctid);
        }
        if flags & (CLONE_PARENT_SETTID | CLONE_CHILD_SETTID) != 0 {
            let t = (ltid as u32).to_le_bytes();
            if flags & CLONE_PARENT_SETTID != 0 {
                let _ = wr(ptid, &t);
            }
            if flags & CLONE_CHILD_SETTID != 0 {
                let _ = wr(ctid, &t);
            }
        }
        return Ok(ltid);
    }
    // fork / vfork: a copy of the whole process (vfork too: the child only
    // runs until it calls execve or _exit, so a copy behaves the same)
    let _ = CLONE_VFORK;
    let child = process::fork(pid, if flags & CLONE_CHILD_SETTID != 0 { Some(ctid) } else { None }).map_err(errno)?;
    let lx = me().lock().clone();
    PROCS.lock().insert(child, Arc::new(Mutex::new(lx)));
    match process::start_linux_thread(child, regs, fs) {
        Ok(tid) => {
            if flags & CLONE_CHILD_CLEARTID != 0 {
                CLEAR_TID.lock().insert(tid, ctid);
            }
            if flags & CLONE_PARENT_SETTID != 0 {
                let _ = wr(ptid, &(child as u32).to_le_bytes());
            }
            Ok(child)
        }
        Err(e) => {
            PROCS.lock().remove(&child);
            process::unregister(child);
            Err(errno(e))
        }
    }
}
