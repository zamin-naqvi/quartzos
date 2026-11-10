//! A small but real terminal: on-screen typing, a command interpreter, and a
//! scrollback buffer. Commands read live system state (memory, cpu, uptime,
//! threads) and a tiny in-memory file set.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};

use crate::gfx::{Canvas, Size, Weight};
use crate::{apic, cpu, pmm, sched};

const TEXT: (u8, u8, u8) = (222, 224, 230);
const MUTED: (u8, u8, u8) = (140, 144, 156);

const LINE_H: usize = 20;
const FONT: Size = Size::Size16;

/// A couple of files to browse with `ls` / `cat`.
const FILES: &[(&str, &str)] = &[
    ("readme.txt", "QuartzOS\nA 64-bit OS built from scratch in Rust.\nType 'help' for commands."),
    ("about.txt", "QuartzOS 0.1\nOwn UEFI bootloader, kernel, memory managers,\nheap, preemptive scheduler, and this desktop."),
    ("hello.txt", "hello from the QuartzOS ramfs!"),
];

/// Info the shell needs that is cheaper to pass than to rediscover.
#[derive(Clone, Copy)]
pub struct Sys {
    pub cores: usize,
    pub total_mib: u64,
}

pub struct Terminal {
    lines: Vec<String>,
    input: String,
}

impl Terminal {
    pub fn new() -> Self {
        let mut t = Self { lines: Vec::new(), input: String::new() };
        t.lines.push("QuartzOS terminal".to_string());
        t.lines.push("type 'help' and press Enter".to_string());
        t.lines.push(String::new());
        t
    }

    fn println(&mut self, s: &str) {
        for part in s.split('\n') {
            self.lines.push(part.to_string());
        }
        if self.lines.len() > 500 {
            let drop = self.lines.len() - 500;
            self.lines.drain(0..drop);
        }
    }

    /// Feed one decoded key.
    pub fn feed(&mut self, ch: u8, sys: Sys) {
        match ch {
            b'\n' => {
                let line = core::mem::take(&mut self.input);
                let trimmed = line.trim();
                if trimmed == "clear" {
                    self.lines.clear();
                    return;
                }
                self.println(&format!("$ {line}"));
                for l in execute(trimmed, sys) {
                    self.println(&l);
                }
            }
            0x08 => {
                self.input.pop();
            }
            0x20..=0x7e => self.input.push(ch as char),
            _ => {}
        }
    }

    pub fn render(&self, cv: &mut Canvas, x: usize, y: usize, w: usize, h: usize, now_ms: u64, accent: (u8, u8, u8)) {
        let _ = w;
        let cw = cv.text_width("M", FONT, Weight::Regular);
        let rows = (h / LINE_H).max(1);
        let total = self.lines.len() + 1; // + prompt
        let start = total.saturating_sub(rows);

        let mut yy = y;
        for i in start..self.lines.len() {
            let line = &self.lines[i];
            if let Some(rest) = line.strip_prefix("$ ") {
                cv.text("$", x, yy, accent, FONT, Weight::Regular);
                cv.text(rest, x + cw * 2, yy, TEXT, FONT, Weight::Bold);
            } else {
                cv.text(line, x, yy, MUTED, FONT, Weight::Regular);
            }
            yy += LINE_H;
        }
        // Prompt line: accent "$", then the current input, then a blinking block.
        cv.text("$", x, yy, accent, FONT, Weight::Regular);
        let ix = x + cw * 2;
        cv.text(&self.input, ix, yy, TEXT, FONT, Weight::Regular);
        let cursor_x = ix + self.input.chars().count() * cw;
        if (now_ms / 500) % 2 == 0 {
            cv.fill_rect(cursor_x, yy, cw.max(8), 16, accent);
        }
    }
}

fn execute(line: &str, sys: Sys) -> Vec<String> {
    let mut it = line.split_whitespace();
    let cmd = it.next().unwrap_or("");
    let rest: Vec<&str> = it.collect();

    match cmd {
        "" => vec![],
        "help" => vec![
            "commands:".into(),
            "  help            this list".into(),
            "  clear           clear the screen".into(),
            "  echo <text>     print text".into(),
            "  ver | about     version info".into(),
            "  mem             memory usage".into(),
            "  cpu             processor info".into(),
            "  uptime          time since boot".into(),
            "  threads         scheduler counters".into(),
            "  ls              list files".into(),
            "  cat <file>      print a file".into(),
        ],
        "clear" => vec![], // handled in feed()
        "echo" => vec![rest.join(" ")],
        "ver" | "about" => vec![
            "QuartzOS 0.1".into(),
            "a from-scratch x86-64 OS in Rust".into(),
            "own bootloader, kernel, scheduler, desktop".into(),
        ],
        "mem" => {
            let (free, _used, total) = pmm::stats();
            let used = total - free;
            vec![format!(
                "memory: {} MiB used / {} MiB total ({} MiB free)",
                used as u64 * 4096 / (1024 * 1024),
                sys.total_mib,
                free as u64 * 4096 / (1024 * 1024)
            )]
        }
        "cpu" => {
            let f = cpu::detect();
            vec![
                format!("vendor: {}", f.vendor_str()),
                format!("cores : {}", sys.cores),
                format!("features: apic={} x2apic={} tsc={} sse2={}", f.apic, f.x2apic, f.tsc, f.sse2),
            ]
        }
        "uptime" => {
            let s = apic::now_ms() / 1000;
            vec![format!("up {:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)]
        }
        "threads" => {
            use core::sync::atomic::Ordering;
            vec![format!(
                "worker counters: t1={} t2={} t3={}",
                sched::WORKER_COUNTERS[0].load(Ordering::Relaxed),
                sched::WORKER_COUNTERS[1].load(Ordering::Relaxed),
                sched::WORKER_COUNTERS[2].load(Ordering::Relaxed),
            )]
        }
        "ls" => FILES.iter().map(|(n, _)| (*n).to_string()).collect(),
        "cat" => {
            if let Some(name) = rest.first() {
                match FILES.iter().find(|(n, _)| n == name) {
                    Some((_, c)) => c.split('\n').map(|s| s.to_string()).collect(),
                    None => vec![format!("cat: {name}: no such file")],
                }
            } else {
                vec!["usage: cat <file>".into()]
            }
        }
        other => vec![format!("{other}: command not found")],
    }
}
