//! Terminal emulator window backed by a user-space program.
//!
//! The terminal owns one end of a channel; the program it runs (normally
//! `bin/shell`) gets the other end as its bootstrap handle and speaks console
//! protocol v1 over it (`quartz_abi::console`): keystrokes go out, UTF-8 text
//! with a small ANSI subset comes back. The terminal never interprets
//! commands itself — that is the shell's job, in its own isolated process.
//!
//! If the shell cannot be started (missing from the boot image, out of
//! memory), the window falls back to a minimal built-in kernel console and
//! says so on screen, so the desktop keeps a working terminal.

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use alloc::{format, vec};
use core::cell::Cell as StdCell;

use quartz_abi::{exit_kind, MAX_MESSAGE};

use crate::gfx::{Canvas, Size, Weight};
use crate::ipc::{self, Endpoint, Object, RecvError};
use crate::{apic, bootfs, cpu, pmm, process, sched};

type Rgb = (u8, u8, u8);

const LINE_H: usize = 21;
const FONT: Size = Size::Size16;
const SCROLLBACK: usize = 1000;
const DEFAULT_FG: u8 = 16;
const DIM_FG: u8 = 17;

/// ANSI palette tuned for the dark terminal card.
const PALETTE: [Rgb; 18] = [
    (88, 91, 102),    // 0 black (lifted so it stays readable)
    (255, 107, 107),  // 1 red
    (98, 214, 140),   // 2 green
    (240, 196, 98),   // 3 yellow
    (110, 168, 255),  // 4 blue
    (196, 142, 250),  // 5 magenta
    (94, 206, 226),   // 6 cyan
    (222, 224, 230),  // 7 white
    (124, 128, 140),  // 8 bright black
    (255, 138, 138),  // 9
    (130, 232, 166),  // 10
    (255, 214, 128),  // 11
    (146, 192, 255),  // 12
    (214, 172, 255),  // 13
    (130, 226, 240),  // 14
    (250, 250, 252),  // 15 bright white
    (222, 224, 230),  // 16 default foreground
    (140, 144, 156),  // 17 dim
];

/// Info the desktop passes around (kept here for compatibility).
#[derive(Clone, Copy)]
pub struct Sys {
    pub cores: usize,
    pub total_mib: u64,
}

#[derive(Clone, Copy, PartialEq)]
struct Cell {
    ch: char,
    fg: u8,
    bold: bool,
}

const BLANK: Cell = Cell { ch: ' ', fg: DEFAULT_FG, bold: false };

enum Esc {
    None,
    Esc,
    Csi(Vec<u16>, u16, bool), // params, current, have-digit
}

enum Mode {
    /// Talking to a user-space program.
    Process { pid: u64, ep: Arc<Endpoint> },
    /// The program exited; Enter starts a new one.
    Exited,
    /// No user-space shell available: built-in kernel console.
    Fallback { line: String },
}

pub struct Terminal {
    rows: Vec<Vec<Cell>>,
    row: usize,
    col: usize,
    fg: u8,
    bold: bool,
    esc: Esc,
    utf8: Vec<u8>,
    mode: Mode,
    pending_input: Vec<u8>,
    cols: StdCell<usize>,
}

impl Terminal {
    pub fn new() -> Self {
        let mut t = Self {
            rows: vec![Vec::new()],
            row: 0,
            col: 0,
            fg: DEFAULT_FG,
            bold: false,
            esc: Esc::None,
            utf8: Vec::new(),
            mode: Mode::Exited,
            pending_input: Vec::new(),
            cols: StdCell::new(80),
        };
        t.start_shell();
        t
    }

    /// Start `bin/shell` as a child of the kernel, connected to this window.
    pub fn start_shell(&mut self) {
        let (mine, theirs) = ipc::channel_pair();
        match process::spawn("bin/shell", &[], Some(Object::Channel(theirs)), 0) {
            Ok(pid) => self.mode = Mode::Process { pid, ep: mine },
            Err(e) => {
                self.write_str(&format!(
                    "\x1b[33mcould not start bin/shell: {}\x1b[0m\nbuilt-in kernel console (limited). type 'help'.\n",
                    e.name()
                ));
                self.mode = Mode::Fallback { line: String::new() };
                self.fallback_prompt();
            }
        }
    }

    /// Feed one key from the keyboard.
    pub fn feed(&mut self, ch: u8) {
        match &mut self.mode {
            Mode::Process { .. } => self.pending_input.push(ch),
            Mode::Exited => {
                if ch == b'\n' {
                    self.start_shell();
                }
            }
            Mode::Fallback { line } => match ch {
                b'\n' => {
                    let cmd = core::mem::take(line);
                    self.write_str("\n");
                    let out = fallback_exec(cmd.trim());
                    if out == "\x0c" {
                        self.clear();
                    } else {
                        self.write_str(&out);
                    }
                    self.fallback_prompt();
                }
                0x08 => {
                    if line.pop().is_some() {
                        self.write_str("\x08 \x08");
                    }
                }
                0x20..=0x7e => {
                    line.push(ch as char);
                    let s = [ch];
                    self.write_bytes(&s);
                }
                _ => {}
            },
        }
    }

    fn fallback_prompt(&mut self) {
        self.write_str("\x1b[33mkernel\x1b[0m> ");
    }

    /// Exchange data with the program. Returns true if the screen changed.
    pub fn poll(&mut self) -> bool {
        let Mode::Process { pid, ep } = &self.mode else { return false };
        let (pid, ep) = (*pid, ep.clone());
        let mut changed = false;

        while !self.pending_input.is_empty() {
            let n = self.pending_input.len().min(MAX_MESSAGE);
            let chunk: Vec<u8> = self.pending_input[..n].to_vec();
            match ep.send(chunk, None) {
                Ok(()) => {
                    self.pending_input.drain(..n);
                }
                Err(_) => break, // queue full or closed: retry next frame
            }
        }

        // Bounded per frame so a chatty program can't stall the desktop.
        for _ in 0..32 {
            match ep.recv(MAX_MESSAGE, false) {
                Ok(m) => {
                    self.write_bytes(&m.data);
                    changed = true;
                }
                Err(RecvError::PeerClosed) => break,
                Err(_) => break,
            }
        }

        if ep.peer_closed() && ep.pending() == 0 {
            if let Some(st) = process::kernel_child_exited(pid) {
                let how = match st.kind {
                    exit_kind::EXITED => format!("exited with code {}", st.code),
                    exit_kind::FAULT => format!("crashed (exception {} at {:#x})", st.code, st.fault_addr),
                    _ => "was killed".to_string(),
                };
                self.write_str(&format!("\n\x1b[2m[shell {how}. Press Enter to start a new one.]\x1b[0m\n"));
                self.mode = Mode::Exited;
                self.pending_input.clear();
                changed = true;
            }
        }
        changed
    }

    // ------------------------------------------------------ output parsing

    fn write_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
    }

    fn write_bytes(&mut self, data: &[u8]) {
        for &b in data {
            self.byte(b);
        }
    }

    fn byte(&mut self, b: u8) {
        match core::mem::replace(&mut self.esc, Esc::None) {
            Esc::Esc => {
                if b == b'[' {
                    self.esc = Esc::Csi(Vec::new(), 0, false);
                }
                return;
            }
            Esc::Csi(mut params, cur, have) => {
                match b {
                    b'0'..=b'9' => {
                        let cur = cur.saturating_mul(10).saturating_add((b - b'0') as u16);
                        self.esc = Esc::Csi(params, cur, true);
                    }
                    b';' => {
                        params.push(cur);
                        self.esc = Esc::Csi(params, 0, false);
                    }
                    0x40..=0x7e => {
                        if have || !params.is_empty() {
                            params.push(cur);
                        }
                        self.csi(b, &params);
                    }
                    _ => {} // malformed: drop the sequence
                }
                return;
            }
            Esc::None => {}
        }
        match b {
            0x1b => self.esc = Esc::Esc,
            b'\n' => self.newline(),
            b'\r' => self.col = 0,
            0x08 => self.col = self.col.saturating_sub(1),
            b'\t' => {
                let next = (self.col / 8 + 1) * 8;
                while self.col < next {
                    self.put(' ');
                }
            }
            0x00..=0x1f | 0x7f => {}
            0x20..=0x7e => self.put(b as char),
            _ => {
                // UTF-8 multibyte sequence
                self.utf8.push(b);
                if let Ok(s) = core::str::from_utf8(&self.utf8) {
                    let c = s.chars().next().unwrap_or('?');
                    self.utf8.clear();
                    self.put(c);
                } else if self.utf8.len() >= 4 {
                    self.utf8.clear();
                    self.put('?');
                }
            }
        }
    }

    fn csi(&mut self, cmd: u8, p: &[u16]) {
        match cmd {
            b'm' => {
                if p.is_empty() {
                    self.fg = DEFAULT_FG;
                    self.bold = false;
                }
                for &n in p {
                    match n {
                        0 => {
                            self.fg = DEFAULT_FG;
                            self.bold = false;
                        }
                        1 => self.bold = true,
                        2 => self.fg = DIM_FG,
                        22 => self.bold = false,
                        30..=37 => self.fg = (n - 30) as u8,
                        39 => self.fg = DEFAULT_FG,
                        90..=97 => self.fg = (n - 90 + 8) as u8,
                        _ => {}
                    }
                }
            }
            b'J' if p.first() == Some(&2) => self.clear(),
            b'J' => {
                // erase to the end of the screen
                let col = self.col;
                self.rows[self.row].truncate(col);
                self.rows.truncate(self.row + 1);
            }
            b'C' => self.col += p.first().copied().unwrap_or(1).max(1) as usize,
            b'D' => self.col = self.col.saturating_sub(p.first().copied().unwrap_or(1).max(1) as usize),
            b'A' => self.row = self.row.saturating_sub(p.first().copied().unwrap_or(1).max(1) as usize),
            b'B' => {
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                self.row += n;
                while self.rows.len() <= self.row {
                    self.rows.push(Vec::new());
                }
            }
            b'G' => self.col = p.first().copied().unwrap_or(1).max(1) as usize - 1,
            b'H' => {
                self.row = 0;
                self.col = 0;
            }
            b'K' => {
                let col = self.col;
                self.rows[self.row].truncate(col);
            }
            _ => {}
        }
    }

    fn clear(&mut self) {
        self.rows = vec![Vec::new()];
        self.row = 0;
        self.col = 0;
    }

    fn newline(&mut self) {
        // Transcript of finished lines on the serial log, so terminal content
        // can be checked from outside the VM (automated tests, bug reports).
        if let Some(r) = self.rows.get(self.row) {
            let text: String = r.iter().map(|c| c.ch).collect();
            crate::serial_println!("[tty] {}", text.trim_end());
        }
        self.row += 1;
        self.col = 0;
        if self.row >= self.rows.len() {
            self.rows.push(Vec::new());
        }
        if self.rows.len() > SCROLLBACK {
            let drop = self.rows.len() - SCROLLBACK;
            self.rows.drain(0..drop);
            self.row -= drop;
        }
    }

    fn put(&mut self, ch: char) {
        if self.col >= self.cols.get().max(1) {
            self.newline();
        }
        let cell = Cell { ch, fg: self.fg, bold: self.bold };
        let r = &mut self.rows[self.row];
        while r.len() < self.col {
            r.push(BLANK);
        }
        if self.col < r.len() {
            r[self.col] = cell;
        } else {
            r.push(cell);
        }
        self.col += 1;
    }

    // ------------------------------------------------------------- render

    pub fn render(&self, cv: &mut Canvas, x: usize, y: usize, w: usize, h: usize, now_ms: u64, accent: Rgb) {
        let cw = cv.text_width("M", FONT, Weight::Regular).max(1);
        self.cols.set((w / cw).max(10));
        crate::linux::TERM_COLS.store((w / cw).max(10), core::sync::atomic::Ordering::Relaxed);
        let rows = (h / LINE_H).max(1);
        let last = self.rows.len().max(self.row + 1);
        let start = last.saturating_sub(rows);

        let mut buf = String::new();
        for (vis, ri) in (start..last).enumerate() {
            let yy = y + vis * LINE_H;
            let Some(row) = self.rows.get(ri) else { continue };
            // Draw runs of identical style.
            let mut i = 0;
            while i < row.len() {
                let (fg, bold) = (row[i].fg, row[i].bold);
                buf.clear();
                let s = i;
                while i < row.len() && row[i].fg == fg && row[i].bold == bold {
                    buf.push(row[i].ch);
                    i += 1;
                }
                let weight = if bold { Weight::Bold } else { Weight::Regular };
                cv.text(&buf, x + s * cw, yy, PALETTE[fg as usize], FONT, weight);
            }
        }

        let show_cursor = !matches!(self.mode, Mode::Exited);
        if show_cursor && (now_ms / 500) % 2 == 0 && self.row >= start {
            let cx = x + self.col.min(self.cols.get()) * cw;
            let cy = y + (self.row - start) * LINE_H;
            cv.fill_round(cx as i32, cy as i32 + 1, cw.max(8) as i32, 18, 3, accent, 215);
        }
    }
}

/// The built-in kernel console used only when no user-space shell runs.
fn fallback_exec(line: &str) -> String {
    let mut it = line.split_whitespace();
    let cmd = it.next().unwrap_or("");
    let rest: Vec<&str> = it.collect();
    match cmd {
        "" => String::new(),
        "help" => "kernel console commands: help clear echo ver mem cpu uptime threads ls cat\n\
                   (the full shell runs as a user process when bin/shell is available)\n"
            .to_string(),
        "clear" => "\x0c".to_string(),
        "echo" => format!("{}\n", rest.join(" ")),
        "ver" | "about" => "QuartzOS 0.2 - kernel console\n".to_string(),
        "mem" => {
            let (free, _u, total) = pmm::stats();
            format!(
                "memory: {} MiB used / {} MiB total\n",
                (total - free) as u64 * 4096 / (1 << 20),
                total as u64 * 4096 / (1 << 20)
            )
        }
        "cpu" => {
            let f = cpu::detect();
            format!("vendor: {}  apic={} x2apic={} tsc={} sse2={}\n", f.vendor_str(), f.apic, f.x2apic, f.tsc, f.sse2)
        }
        "uptime" => {
            let s = apic::now_ms() / 1000;
            format!("up {:02}:{:02}:{:02}\n", s / 3600, (s / 60) % 60, s % 60)
        }
        "threads" => {
            let mut s = String::new();
            for t in sched::threads() {
                s.push_str(&format!("tid {:3}  pid {:3}  {:8}  {:?}  {} ticks\n", t.tid, t.pid, t.name, t.state, t.ticks));
            }
            s
        }
        "ls" => {
            let mut s = String::new();
            for e in bootfs::entries() {
                s.push_str(&e.path);
                s.push('\n');
            }
            s
        }
        "cat" => match rest.first().and_then(|n| bootfs::get(n)) {
            Some(d) => {
                let mut s = String::from_utf8_lossy(d).into_owned();
                if !s.ends_with('\n') {
                    s.push('\n');
                }
                s
            }
            None => "usage: cat <file>  (file must exist)\n".to_string(),
        },
        other => format!("{other}: command not found\n"),
    }
}
