//! shell: the QuartzOS command shell, an ordinary user process.
//!
//! The desktop terminal starts it with a console channel as its bootstrap
//! handle. Everything it shows comes from system calls; it has no access to
//! kernel memory.
//!
//! Running programs: a foreground program gets a fresh channel as its console.
//! The shell relays the program's output to the terminal and the terminal's
//! keystrokes to the program, except Ctrl-C, which kills it. `cmd &` starts a
//! background job that shares the terminal for output (it must not read
//! input); `jobs` lists them and finished jobs are reported at the next prompt.

#![no_std]
#![no_main]

use alloc::collections::VecDeque;
use libquartz::abi::{pstate, Error, MAX_MESSAGE};
use libquartz::io::ConsoleRef;
use libquartz::prelude::*;
use libquartz::{fs, io};

extern crate alloc;

libquartz::entry!(main);

const HISTORY_MAX: usize = 50;

struct Shell {
    con: ConsoleRef,
    history: Vec<String>,
    jobs: Vec<(u64, String)>,
    last_status: i32,
    /// Keystrokes received but not yet consumed (type-ahead). One console
    /// message can hold the end of one line and the start of the next.
    pending: VecDeque<u8>,
}

fn main(_args: Args) -> i32 {
    let Some(con) = io::console() else {
        process::debug_log("shell: no console handle; nothing to do\n");
        return 1;
    };
    let mut sh = Shell { con, history: Vec::new(), jobs: Vec::new(), last_status: 0, pending: VecDeque::new() };
    sh.banner();
    loop {
        sh.reap_jobs();
        sh.prompt();
        let Some(line) = sh.read_line() else {
            return 0; // terminal closed
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if sh.history.last().map(String::as_str) != Some(line) {
            sh.history.push(line.to_string());
            if sh.history.len() > HISTORY_MAX {
                sh.history.remove(0);
            }
        }
        if let Some(code) = sh.execute(line) {
            return code;
        }
    }
}

/// The name given in the first-start welcome (lower case, no spaces).
fn user_name() -> String {
    let n = fs::read("home/.config/user.name").map(|b| String::from_utf8_lossy(&b).trim().to_lowercase()).unwrap_or_default();
    let n: String = n.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(16).collect();
    if n.is_empty() {
        String::from("you")
    } else {
        n
    }
}

fn split_args(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(core::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

impl Shell {
    fn out(&self, s: &str) {
        let _ = self.con.write(s.as_bytes());
    }

    /// First start (per home/): the big QuartzOS banner and the system
    /// card; later starts just say hello.
    fn banner(&self) {
        const SEEN: &str = "home/.config/shell.welcomed";
        let first = fs::size(SEEN).is_err();
        if first {
            let _ = fs::mkdir("home/.config");
            let _ = fs::write(SEEN, b"1\n");
            self.logo();
            self.fetch();
        } else {
            let info = process::sys_info();
            self.out(&format!("\x1b[1;36mQuartzOS\x1b[0m \x1b[2mshell - pid {}, ABI v{}\x1b[0m\n", process::getpid(), info.abi_version));
        }
        self.out("\x1b[2mtype \x1b[0mhelp\x1b[2m for commands, \x1b[0mfetch\x1b[2m for this computer, \x1b[0mls bin\x1b[2m for programs\x1b[0m\n\n");
    }

    /// "QuartzOS" in big letters ("Quartz" cyan, "OS" violet).
    fn logo(&self) {
        // figlet "standard", one column per letter: Q u a r t z O S
        const ROWS: [[&str; 8]; 5] = [
            ["  ___  ", "       ", "       ", "      ", " _   ", "     ", "  ___  ", " ____  "],
            [" / _ \\ ", " _   _ ", "  __ _ ", " _ __ ", "| |_ ", " ____", " / _ \\ ", "/ ___| "],
            ["| | | |", "| | | |", " / _` |", "| '__|", "| __|", "|_  /", "| | | |", "\\___ \\ "],
            ["| |_| |", "| |_| |", "| (_| |", "| |   ", "| |_ ", " / / ", "| |_| |", " ___) |"],
            [" \\__\\_\\", " \\__,_|", " \\__,_|", "|_|   ", " \\__|", "/___|", " \\___/ ", "|____/ "],
        ];
        self.out("\n");
        for row in ROWS {
            let mut line = String::from("  \x1b[1;36m");
            for (k, part) in row.iter().enumerate() {
                if k == 6 {
                    line.push_str("\x1b[1;35m");
                }
                line.push_str(part);
            }
            line.push_str("\x1b[0m\n");
            self.out(&line);
        }
        self.out("\n");
    }

    /// A short card about this computer (like neofetch).
    fn fetch(&self) {
        let hw = process::hw_info();
        let get = |k: &str| hw.lines().find_map(|l| l.strip_prefix(k).map(String::from)).unwrap_or_default();
        let host = format!("{} {}", get("vendor="), get("product=")).trim().to_string();
        let cpu = get("cpu_brand=");
        let cores = hw.lines().filter(|l| l.starts_with("core=")).count();
        let total: u64 = get("mem_total=").parse().unwrap_or(0);
        let free: u64 = get("mem_free=").parse().unwrap_or(0);
        let gib = |b: u64| format!("{}.{} GiB", b >> 30, ((b & ((1 << 30) - 1)) * 10) >> 30);
        let disp = get("display=");
        let audio = get("audio=");
        let up = process::sys_info().uptime_ms / 1000;
        let rows: [(&str, String); 8] = [
            ("OS", String::from("QuartzOS 0.1 (x86-64)")),
            ("Kernel", String::from("Rust, preemptive SMP")),
            ("Host", if host.is_empty() { String::from("unknown") } else { host }),
            ("CPU", format!("{} ({cores} cores)", cpu.trim())),
            ("Memory", format!("{} / {}", gib(total.saturating_sub(free)), gib(total))),
            ("Display", disp),
            ("Audio", if audio.is_empty() { String::from("none") } else { audio }),
            ("Uptime", format!("{}h {:02}m {:02}s", up / 3600, (up / 60) % 60, up % 60)),
        ];
        self.out(&format!("  \x1b[1m{}\x1b[0m\x1b[2m@\x1b[0m\x1b[1;36mquartz\x1b[0m\n  \x1b[2m-------------\x1b[0m\n", user_name()));
        for (k, v) in rows {
            self.out(&format!("  \x1b[1;36m{k:<8}\x1b[0m {v}\n"));
        }
        // a colour strip, like every good fetch
        let mut strip = String::from("\n  ");
        for c in [31, 33, 32, 36, 34, 35, 37] {
            strip.push_str(&format!("\x1b[{c}m### \x1b[0m"));
        }
        strip.push_str("\n\n");
        self.out(&strip);
    }

    fn prompt(&self) {
        let mark = if self.last_status == 0 { "\x1b[32m" } else { "\x1b[31m" };
        self.out(&format!("\x1b[1;36m{}\x1b[0m\x1b[2m@\x1b[0m\x1b[1;35mquartz\x1b[0m \x1b[1;34m~\x1b[0m {mark}>\x1b[0m ", user_name()));
    }

    /// Line editor: printable input, Backspace, Ctrl-C (cancel), Ctrl-L
    /// (clear), Up/Down (history).
    /// Next keystroke, blocking for more input when none is buffered.
    fn next_byte(&mut self) -> Option<u8> {
        if self.pending.is_empty() {
            let mut buf = [0u8; 256];
            let n = self.con.read(&mut buf).ok()?;
            self.pending.extend(&buf[..n]);
        }
        self.pending.pop_front()
    }

    fn read_line(&mut self) -> Option<String> {
        let mut line = String::new();
        let mut hist = self.history.len();
        let mut esc = 0u8; // 0 none, 1 saw ESC, 2 saw ESC [
        loop {
            let b = self.next_byte()?;
            {
                if esc == 1 {
                    esc = if b == b'[' { 2 } else { 0 };
                    continue;
                }
                if esc == 2 {
                    esc = 0;
                    let target = match b {
                        b'A' if hist > 0 => Some(hist - 1),
                        b'B' if hist < self.history.len() => Some(hist + 1),
                        _ => None,
                    };
                    if let Some(t) = target {
                        hist = t;
                        let new = self.history.get(hist).cloned().unwrap_or_default();
                        let mut s = String::new();
                        for _ in 0..line.chars().count() {
                            s.push_str("\x08 \x08");
                        }
                        s.push_str(&new);
                        self.out(&s);
                        line = new;
                    }
                    continue;
                }
                match b {
                    0x1b => esc = 1,
                    b'\n' => {
                        self.out("\n");
                        return Some(line);
                    }
                    0x08 | 0x7f => {
                        if line.pop().is_some() {
                            self.out("\x08 \x08");
                        }
                    }
                    0x03 => {
                        self.out("^C\n");
                        self.last_status = 130;
                        return Some(String::new());
                    }
                    0x0c => {
                        self.out("\x1b[2J\x1b[H");
                        self.prompt();
                        self.out(&line);
                    }
                    0x20..=0x7e => {
                        line.push(b as char);
                        let _ = self.con.write(&[b]);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Run one command line. `Some(code)` means the shell should exit.
    fn execute(&mut self, line: &str) -> Option<i32> {
        let mut argv = split_args(line);
        let background = argv.last().is_some_and(|a| a == "&")
            || argv.last().is_some_and(|a| a.ends_with('&') && a.len() > 1);
        if background {
            if argv.last().unwrap() == "&" {
                argv.pop();
            } else if let Some(last) = argv.last_mut() {
                last.pop();
            }
        }
        if argv.is_empty() {
            return None;
        }
        let cmd = argv[0].as_str();
        let rest: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
        self.last_status = 0;
        match cmd {
            "help" => self.help(),
            "clear" => self.out("\x1b[2J\x1b[H"),
            "echo" => self.out(&format!("{}\n", rest.join(" "))),
            "ver" | "about" => self.about(),
            "fetch" | "neofetch" | "sysinfo" => {
                self.logo();
                self.fetch();
            }
            "logo" => self.logo(),
            "net" | "ifconfig" | "ip" => self.net_info(),
            "ping" => self.ping(&rest),
            "host" | "nslookup" => match rest.first() {
                Some(h) => match libquartz::net::resolve(h) {
                    Ok(ip) => self.out(&format!("{h} has address {}\n", libquartz::net::ip_str(ip))),
                    Err(e) => {
                        self.last_status = 1;
                        self.out(&format!("host: {h}: {}\n", e.name()));
                    }
                },
                None => self.out("usage: host <name>\n"),
            },
            "get" | "wget" | "curl" => self.get(&rest),
            "disks" => {
                for l in process::disk_report().lines() {
                    if let Some(v) = l.strip_prefix("disk=") {
                        let f: Vec<&str> = v.split('|').collect();
                        if f.len() >= 6 {
                            let gb = f[3].parse::<u64>().unwrap_or(0) * 512 / (1 << 20);
                            self.out(&format!("\x1b[1m{:>4}\x1b[0m  {:<5} {:<28} {:>8} MiB  {}\n", f[0], f[1], f[2], gb, f[5]));
                        }
                    } else if let Some(v) = l.strip_prefix("part=") {
                        let f: Vec<&str> = v.split('|').collect();
                        if f.len() >= 6 {
                            let mib = (f[3].parse::<u64>().unwrap_or(0) + 1).saturating_sub(f[2].parse::<u64>().unwrap_or(0)) * 512 / (1 << 20);
                            self.out(&format!("\x1b[2m        #{} {:<20} {:>8} MiB  {}\x1b[0m\n", f[1], f[4], mib, f[5]));
                        }
                    }
                }
            }
            "install" => self.install_cmd(&rest),
            "mem" => self.mem(),
            "cpu" => self.cpu(),
            "uptime" => {
                let s = process::sys_info().uptime_ms / 1000;
                self.out(&format!("up {:02}:{:02}:{:02}\n", s / 3600, (s / 60) % 60, s % 60));
            }
            "ps" | "threads" => self.ps(),
            "kill" => self.kill(&rest),
            "ls" => self.ls(rest.first().copied()),
            "cat" => self.cat(&rest),
            "mkdir" | "touch" | "rm" | "write" => self.file_cmd(cmd, &rest),
            "jobs" => self.list_jobs(),
            "shutdown" | "poweroff" => {
                self.out("saving home/ and shutting down...\n");
                if let Err(e) = process::power_off() {
                    self.out(&format!("shutdown failed: {}\n", e.name()));
                }
            }
            "restart" | "reboot" => {
                self.out("saving home/ and restarting...\n");
                if let Err(e) = process::restart() {
                    self.out(&format!("restart failed: {}\n", e.name()));
                }
            }
            "history" => {
                for (i, h) in self.history.iter().enumerate() {
                    self.out(&format!("{:4}  {h}\n", i + 1));
                }
            }
            "test" => {
                let args: Vec<&str> = rest.clone();
                self.run("selftest", &args, false);
            }
            "exit" => return Some(rest.first().and_then(|s| s.parse().ok()).unwrap_or(0)),
            "wifi" => self.wifi(&rest),
            "chrome" => {
                let _ = process::spawn("bin/chrome", &rest, None);
                self.out("opening Chrome\n");
            }
            "chromeshot" => {
                // Google Chrome (headless) through the Linux layer: renders a
                // page into home/Pictures/chrome.jpg (open it in Photos)
                let url = rest.first().copied().unwrap_or("file:///usr/share/quartz/hello.html");
                let url = if url.contains("://") { String::from(url) } else { format!("https://{url}") };
                let _ = fs::mkdir("home/Pictures");
                let args = ["--no-sandbox", "--single-process", "--no-zygote", "--disable-gpu", "--disable-dev-shm-usage", "--headless", "--hide-scrollbars", "--window-size=1280,800", "--screenshot=/home/Pictures/chrome.jpeg", url.as_str()];
                self.out(&format!("Chrome: opening {url} (takes a while the first time)\n"));
                self.run("linux/opt/chrome/chrome-headless-shell", &args, background);
                if fs::size("home/Pictures/chrome.jpeg").is_ok() {
                    self.out("saved home/Pictures/chrome.jpeg (open Photos to see it)\n");
                }
            }
            "linux" | "busybox" | "sh" | "bash" => {
                // Linux tools (BusyBox): `linux` alone opens a Linux shell
                let mut args: Vec<&str> = Vec::new();
                if cmd == "busybox" {
                    args.extend(rest.iter().copied());
                } else if rest.is_empty() || cmd != "linux" {
                    args.push("sh");
                    args.extend(rest.iter().copied());
                } else {
                    args.extend(rest.iter().copied());
                }
                self.run("linux/busybox", &args, background);
            }
            _ if !cmd.contains('/') && fs::size(&format!("bin/{cmd}")).is_err() && fs::size(&format!("linux/bin/{cmd}")).is_ok() => {
                // a Linux program from the apps archive (ffmpeg, ffprobe ...)
                self.run(&format!("linux/bin/{cmd}"), &rest, background);
            }
            _ if !cmd.contains('/') && fs::size(&format!("bin/{cmd}")).is_err() && linux_applet(cmd) => {
                let mut args: Vec<&str> = vec![cmd];
                args.extend(rest.iter().copied());
                self.run("linux/busybox", &args, background);
            }
            _ => self.run(cmd, &rest, background),
        }
        None
    }

    /// `install <disk> erase|free <n>`: the Installer app without the app.
    fn install_cmd(&mut self, rest: &[&str]) {
        let usage = "usage: install <disk id> erase       (erases the whole disk)\n       install <disk id> free <n>    (into free space n, see disks)\nthe Installer app does the same with a guide\n";
        let Some(id) = rest.first().and_then(|s| s.parse::<u32>().ok()) else {
            return self.out(usage);
        };
        let (first, sectors, flags) = match rest.get(1).copied() {
            Some("erase") => (0, 0, 1 | 2 | 4),
            Some("free") => {
                let n: usize = rest.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
                let report = process::disk_report();
                let frees: Vec<(u64, u64)> = report
                    .lines()
                    .filter_map(|l| l.strip_prefix("free="))
                    .filter_map(|v| {
                        let f: Vec<&str> = v.split('|').collect();
                        (f.first().and_then(|x| x.parse::<u32>().ok()) == Some(id)).then(|| (f[1].parse().unwrap_or(0), f[2].parse().unwrap_or(0)))
                    })
                    .collect();
                match frees.get(n) {
                    Some(&(a, s)) => (a, s, 2 | 4),
                    None => return self.out("no such free space on that disk\n"),
                }
            }
            _ => return self.out(usage),
        };
        if let Err(e) = process::install(id, first, sectors, flags) {
            return self.out(&format!("install: {}\n", e.name()));
        }
        let mut last = String::new();
        loop {
            process::sleep_ms(250);
            let st = process::install_status();
            let get = |k: &str| st.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("").to_string();
            let line = format!("{}% {}", get("pct="), get("step="));
            if line != last {
                self.out(&format!("{line}\n"));
                last = line;
            }
            match get("state=").as_str() {
                "done" => return self.out(&format!("\x1b[32m{}\x1b[0m\n", get("msg="))),
                "failed" => {
                    self.last_status = 1;
                    return self.out(&format!("\x1b[31minstall failed: {}\x1b[0m\n", get("msg=")));
                }
                _ => {}
            }
        }
    }

    fn net_info(&self) {
        let info = libquartz::net::info();
        if info.trim().is_empty() {
            return self.out("no network interfaces. Connect a phone with USB tethering on, or an Ethernet cable.\n");
        }
        for l in info.lines() {
            let Some(v) = l.strip_prefix("if=") else { continue };
            let f: Vec<&str> = v.split('|').collect();
            if f.len() < 9 {
                continue;
            }
            self.out(&format!("\x1b[1m{}\x1b[0m  {}  \x1b[2m{}\x1b[0m\n", f[0], f[6], f[1]));
            self.out(&format!("  address {}  mask {}\n  gateway {}  dns {}\n  frames in {}, out {}\n", f[2], f[3], f[4], f[5], f[7], f[8]));
        }
    }

    fn ping(&mut self, rest: &[&str]) {
        let Some(h) = rest.first() else { return self.out("usage: ping <host> [count]\n") };
        let count: u32 = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(4);
        let ip = match libquartz::net::resolve(h) {
            Ok(ip) => ip,
            Err(e) => {
                self.last_status = 1;
                return self.out(&format!("ping: {h}: {}\n", e.name()));
            }
        };
        self.out(&format!("PING {h} ({})\n", libquartz::net::ip_str(ip)));
        let mut ok = 0;
        for _ in 0..count {
            match libquartz::net::ping(ip, 2000) {
                Ok(ms) => {
                    ok += 1;
                    self.out(&format!("reply from {}: time {ms} ms\n", libquartz::net::ip_str(ip)));
                }
                Err(_) => self.out("no reply\n"),
            }
            process::sleep_ms(700);
        }
        self.out(&format!("{count} sent, {ok} received\n"));
        if ok == 0 {
            self.last_status = 1;
        }
    }

    /// `wifi [scan | connect <name> [password] | off | log]`.
    fn wifi(&mut self, rest: &[&str]) {
        use libquartz::net;
        let Some((state, card, ssid, detail)) = net::wifi_state() else {
            return self.out("no Wi-Fi card found\n");
        };
        match rest.first().copied() {
            None | Some("status") => {
                self.out(&format!("{card}: {state}"));
                if !ssid.is_empty() && (state == "connected" || state == "connecting") {
                    self.out(&format!(" to {ssid}"));
                }
                if !detail.is_empty() {
                    self.out(&format!(" ({detail})"));
                }
                self.out("\n");
                let nets = net::wifi_networks();
                for n in nets.iter().take(25) {
                    let bars = "####"[..net::wifi_bars(n.signal) as usize].to_string() + &"....."[..4 - net::wifi_bars(n.signal) as usize];
                    self.out(&format!("  {bars} {:<32} ch {:<3} {:>4} dBm  {}\n", n.ssid, n.channel, n.signal, n.security));
                }
                if nets.is_empty() {
                    self.out("  no networks yet: wifi scan\n");
                }
                self.out("join one with: wifi connect <name> <password>\n");
            }
            Some("scan") => {
                net::wifi_scan();
                self.out("scanning (about 6 seconds)...\n");
                process::sleep_ms(500);
                for _ in 0..40 {
                    if net::wifi_state().is_some_and(|s| s.0 != "scanning") {
                        break;
                    }
                    process::sleep_ms(250);
                }
                self.wifi(&[]);
            }
            Some("connect") | Some("join") => {
                let args = &rest[1..];
                if args.is_empty() {
                    return self.out("usage: wifi connect <name> <password>\n");
                }
                let nets = net::wifi_networks();
                let whole = args.join(" ");
                let (name, pass) = if nets.iter().any(|n| n.ssid == whole && n.security == "open") || args.len() == 1 {
                    (whole, String::new())
                } else {
                    (args[..args.len() - 1].join(" "), String::from(args[args.len() - 1]))
                };
                net::wifi_connect(&name, &pass);
                self.out(&format!("joining {name}...\n"));
                let mut last = String::new();
                for _ in 0..100 {
                    process::sleep_ms(250);
                    let Some((st, _, _, d)) = net::wifi_state() else { break };
                    if d != last && !d.is_empty() {
                        self.out(&format!("  {d}\n"));
                        last = d.clone();
                    }
                    if st == "connected" {
                        self.out("connected. Addresses: run net\n");
                        return;
                    }
                    if st == "error" {
                        self.last_status = 1;
                        self.out("could not connect (wifi log shows the details)\n");
                        return;
                    }
                }
                self.out("still joining in the background (check with wifi)\n");
            }
            Some("off") | Some("disconnect") => {
                net::wifi_disconnect();
                self.out("Wi-Fi disconnected and the saved network forgotten\n");
            }
            Some("log") => {
                let l = net::wifi_log();
                self.out(if l.is_empty() { "(empty)\n" } else { &l });
            }
            Some(x) => self.out(&format!("wifi: unknown command {x} (scan, connect, off, log)\n")),
        }
    }

    /// `get <url> [file]`: download over HTTP into home/Downloads.
    fn get(&mut self, rest: &[&str]) {
        let Some(url) = rest.first() else { return self.out("usage: get <https://address> [file name]\n") };
        let name = match rest.get(1) {
            Some(n) => String::from(*n),
            None => {
                let p = libquartz::net::parse_url(url).map(|u| u.path).unwrap_or_default();
                let last = p.rsplit('/').next().unwrap_or("").split('?').next().unwrap_or("");
                if last.is_empty() { String::from("index.html") } else { String::from(last) }
            }
        };
        self.out(&format!("downloading {url}\n"));
        let mut shown = 0usize;
        let con = &self.con;
        let r = libquartz::net::http_get(url, |n| {
            if n >= shown + 256 * 1024 {
                shown = n;
                let _ = con.write(format!("  {} KB\n", n / 1024).as_bytes());
            }
        });
        match r {
            Ok((status, _, body)) => {
                let _ = fs::mkdir("home/Downloads");
                let path = format!("home/Downloads/{name}");
                match fs::write(&path, &body) {
                    Ok(()) => self.out(&format!("HTTP {status}: saved {} bytes to {path}\n", body.len())),
                    Err(e) => self.out(&format!("could not save: {}\n", e.name())),
                }
                if status >= 400 {
                    self.last_status = 1;
                }
            }
            Err(e) => {
                self.last_status = 1;
                self.out(&format!("get: {e}\n"));
            }
        }
    }

    fn help(&self) {
        self.out(
            "\x1b[1mbuilt-in commands\x1b[0m\n\
             \x20 help              this list\n\
             \x20 clear             clear the screen (also Ctrl-L)\n\
             \x20 echo <text>       print text\n\
             \x20 ver | about       version and ABI\n\
             \x20 fetch             this computer at a glance (also neofetch)\n\
             \x20 disks             disks and partitions\n\
             \x20 net               network interfaces and addresses\n\
             \x20 ping <host>       check a connection\n\
             \x20 host <name>       look up a name (DNS)\n\
             \x20 get <url> [file]  download (http:// or https://) to home/Downloads\n\
             \x20 wifi [scan]       Wi-Fi networks; wifi connect <name> <password>, wifi off\n\
             \x20 linux             Linux shell (BusyBox: ls, grep, sed, awk, vi, tar ...)\n\
             \x20 <linux tool>      run a BusyBox tool directly, e.g. grep, wc, sort\n\
             \x20 home/...          run a Linux program you downloaded\n\
             \x20 install           install QuartzOS on a disk (see the Installer app)\n\
             \x20 mem               physical memory and kernel heap\n\
             \x20 cpu               processor information\n\
             \x20 uptime            time since boot\n\
             \x20 ps                running processes\n\
             \x20 kill <pid>        terminate a process you started\n\
             \x20 ls [prefix]       list boot-image files (ls bin = programs)\n\
             \x20 cat <file>        print a file\n\
             \x20 mkdir <dir>       create a folder in home/\n\
             \x20 touch <file>      create an empty file in home/\n\
             \x20 write <file> text replace a home/ file's contents\n\
             \x20 rm <path>         delete a home/ file or folder\n\
             \x20 jobs              background jobs\n\
             \x20 shutdown          save home/ and power off\n\
             \x20 restart           save home/ and restart\n\
             \x20 history           previous commands (Up/Down to recall)\n\
             \x20 test              run the system self-tests\n\
             \x20 exit [code]       quit the shell\n\
             \x1b[1mprograms\x1b[0m (run by name, add & for background, Ctrl-C to stop)\n\
             \x20 hello [args]      print pid and arguments\n\
             \x20 spin [ms]         burn CPU (scheduling demo)\n\
             \x20 echod & / ping N  IPC service and client\n\
             \x20 fault <mode>      trigger a crash to see isolation (fault without args lists modes)\n\
             \x20 selftest          the full test suite\n",
        );
    }

    fn about(&self) {
        let i = process::sys_info();
        self.out(&format!(
            "QuartzOS 0.2 - x86-64, kernel in Rust\n\
             ABI v{}  |  {} core(s), processes run on the boot CPU  |  timer {} Hz\n\
             this shell runs in ring 3 in its own address space\n",
            i.abi_version, i.cores, i.tick_hz
        ));
    }

    fn mem(&self) {
        let i = process::sys_info();
        let mib = |b: u64| b / (1024 * 1024);
        self.out(&format!(
            "memory: {} MiB used / {} MiB total ({} MiB free)\nkernel heap: {} / {} KiB used\n",
            mib(i.mem_total - i.mem_free),
            mib(i.mem_total),
            mib(i.mem_free),
            i.kernel_heap_used / 1024,
            i.kernel_heap_total / 1024
        ));
    }

    fn cpu(&self) {
        let i = process::sys_info();
        let vendor = core::str::from_utf8(&i.cpu_vendor).unwrap_or("?");
        let f = i.cpu_features;
        self.out(&format!(
            "vendor: {vendor}\ncores : {}\nfeatures: apic={} x2apic={} tsc={} sse2={}\n",
            i.cores,
            f & 1 != 0,
            f & 2 != 0,
            f & 4 != 0,
            f & 8 != 0
        ));
    }

    fn ps(&self) {
        let hz = process::sys_info().tick_hz.max(1) as u64;
        let list = process::proc_list();
        self.out("\x1b[1m  PID  PPID  STATE     CPU(ms)   MEM(KiB)  NAME\x1b[0m\n");
        for p in &list {
            let st = match p.state {
                pstate::RUNNING => "running",
                pstate::READY => "ready",
                pstate::BLOCKED => "waiting",
                pstate::SLEEPING => "sleeping",
                _ => "exited",
            };
            self.out(&format!(
                "{:5} {:5}  {:8} {:8} {:10}  {}\n",
                p.pid,
                p.ppid,
                st,
                p.cpu_ticks * 1000 / hz,
                p.mem_pages * 4,
                p.name_str()
            ));
        }
    }

    fn kill(&mut self, rest: &[&str]) {
        let Some(pid) = rest.first().and_then(|s| s.parse::<u64>().ok()) else {
            self.out("usage: kill <pid>\n");
            self.last_status = 2;
            return;
        };
        match process::kill(pid) {
            Ok(()) => self.out(&format!("sent kill to {pid}\n")),
            Err(e) => {
                self.out(&format!("kill: {pid}: {}\n", e.name()));
                self.last_status = 1;
            }
        }
    }

    fn ls(&self, prefix: Option<&str>) {
        let p = prefix.map(|s| s.trim_start_matches('/').trim_end_matches('/')).unwrap_or("");
        for name in fs::list() {
            if p.is_empty() || name == p || name.starts_with(&format!("{p}/")) {
                let size = fs::size(&name).unwrap_or(0);
                let colored = if name.starts_with("bin/") { format!("\x1b[32m{name}\x1b[0m") } else { name.clone() };
                self.out(&format!("{:>8}  {colored}\n", size));
            }
        }
    }

    fn cat(&mut self, rest: &[&str]) {
        let Some(path) = rest.first() else {
            self.out("usage: cat <file>\n");
            self.last_status = 2;
            return;
        };
        match fs::read(path) {
            Ok(data) if path.starts_with("bin/") || data.contains(&0) => {
                self.out(&format!("cat: {path}: binary file ({} bytes)\n", data.len()));
            }
            Ok(data) => {
                let _ = self.con.write(&data);
                if !data.ends_with(b"\n") {
                    self.out("\n");
                }
            }
            Err(e) => {
                self.out(&format!("cat: {path}: {}\n", e.name()));
                self.last_status = 1;
            }
        }
    }

    fn file_cmd(&mut self, cmd: &str, rest: &[&str]) {
        let Some(path) = rest.first() else {
            self.out(&format!("usage: {cmd} <path>\n"));
            self.last_status = 2;
            return;
        };
        let r = match cmd {
            "mkdir" => fs::mkdir(path),
            "touch" => if fs::size(path).is_ok() { Ok(()) } else { fs::write(path, b"") },
            "rm" => fs::delete(path),
            _ => {
                let mut text = rest[1..].join(" ");
                text.push('\n');
                fs::write(path, text.as_bytes())
            }
        };
        if let Err(e) = r {
            let hint = if e == Error::PermissionDenied { " (only home/ is writable)" } else { "" };
            self.out(&format!("{cmd}: {path}: {}{hint}\n", e.name()));
            self.last_status = 1;
        }
    }

    fn list_jobs(&self) {
        if self.jobs.is_empty() {
            self.out("no background jobs\n");
        }
        for (pid, name) in &self.jobs {
            self.out(&format!("[{pid}] running  {name}\n"));
        }
    }

    fn reap_jobs(&mut self) {
        let mut i = 0;
        while i < self.jobs.len() {
            let (pid, ref name) = self.jobs[i];
            match process::try_wait(pid) {
                Ok(st) => {
                    self.out(&format!("[{pid}] {name}: {}\n", process::describe(&st)));
                    self.jobs.remove(i);
                }
                Err(Error::WouldBlock) => i += 1,
                Err(_) => {
                    self.jobs.remove(i);
                }
            }
        }
    }

    fn run(&mut self, cmd: &str, args: &[&str], background: bool) {
        if background {
            let console = match self.con.dup() {
                Ok(h) => h,
                Err(e) => {
                    self.out(&format!("{cmd}: {}\n", e.name()));
                    return;
                }
            };
            match process::spawn(cmd, args, Some(console)) {
                Ok(pid) => {
                    self.out(&format!("[{pid}] started {cmd}\n"));
                    self.jobs.push((pid, cmd.to_string()));
                }
                Err(e) => self.spawn_error(cmd, e),
            }
            return;
        }

        let (mine, theirs) = match Channel::pair() {
            Ok(p) => p,
            Err(e) => {
                self.out(&format!("{cmd}: {}\n", e.name()));
                return;
            }
        };
        let pid = match process::spawn(cmd, args, Some(theirs.0)) {
            Ok(pid) => pid,
            Err(e) => return self.spawn_error(cmd, e),
        };

        let mut obuf = vec![0u8; MAX_MESSAGE];
        let mut ibuf = [0u8; 256];
        // Linux programs get Ctrl-C as input (their terminal turns it into
        // SIGINT, or a shell handles it); a second Ctrl-C ends them.
        let linux = cmd.starts_with("linux/") || cmd.starts_with("home/");
        let mut interrupts = 0;
        // Type-ahead belongs to the program now, like a TTY's input queue.
        let ahead: Vec<u8> = self.pending.drain(..).collect();
        if ahead.contains(&0x03) {
            let _ = process::kill(pid);
        } else if !ahead.is_empty() {
            let _ = mine.send(&ahead);
        }
        let status = loop {
            let mut idle = true;
            while let Ok(r) = mine.try_recv(&mut obuf) {
                let _ = self.con.write(&obuf[..r.len]);
                idle = false;
            }
            if let Ok(n) = self.con.try_read(&mut ibuf) {
                idle = false;
                if ibuf[..n].contains(&0x03) && linux && interrupts == 0 {
                    interrupts += 1;
                    let _ = mine.send(&ibuf[..n]);
                } else if ibuf[..n].contains(&0x03) {
                    self.out("^C\n");
                    let _ = process::kill(pid);
                } else {
                    interrupts = 0;
                    let _ = mine.send(&ibuf[..n]);
                }
            }
            match process::try_wait(pid) {
                Ok(st) => break st,
                Err(Error::WouldBlock) => {}
                Err(e) => {
                    self.out(&format!("{cmd}: wait failed: {}\n", e.name()));
                    return;
                }
            }
            if idle {
                // Block until the program prints, the user types, or the
                // program's console closes (it exited). The timeout covers a
                // program that handed its console away and keeps running.
                if let Some(con) = io::console_handle() {
                    let _ = libquartz::ipc::wait(&[mine.0.raw(), con], 200);
                } else {
                    process::sleep_ms(2);
                }
            }
        };
        // Output written just before exit is still queued.
        while let Ok(r) = mine.try_recv(&mut obuf) {
            let _ = self.con.write(&obuf[..r.len]);
        }
        use libquartz::abi::exit_kind;
        match status.kind {
            exit_kind::EXITED => {
                self.last_status = status.code;
                if status.code != 0 {
                    self.out(&format!("\x1b[2m[{cmd} exited with code {}]\x1b[0m\n", status.code));
                }
            }
            exit_kind::FAULT => {
                self.last_status = 128 + status.code;
                self.out(&format!("\x1b[31m[{cmd}: {}]\x1b[0m\n", process::describe(&status)));
            }
            _ => {
                self.last_status = 130;
                self.out(&format!("\x1b[2m[{cmd} killed]\x1b[0m\n"));
            }
        }
    }

    fn spawn_error(&mut self, cmd: &str, e: Error) {
        let cmd = cmd.strip_prefix("linux/").unwrap_or(cmd);
        self.last_status = 127;
        match e {
            Error::NotFound => self.out(&format!("{cmd}: command not found (try 'help' or 'ls bin')\n")),
            Error::NotExecutable => self.out(&format!("{cmd}: not an executable\n")),
            e => self.out(&format!("{cmd}: cannot start: {}\n", e.name())),
        }
    }
}

/// Is `name` a Linux tool shipped with BusyBox (`linux/applets`)?
fn linux_applet(name: &str) -> bool {
    static LIST: libquartz::sync::Mutex<Option<Vec<String>>> = libquartz::sync::Mutex::new(None);
    let mut l = LIST.lock();
    let list = l.get_or_insert_with(|| {
        fs::read("linux/applets").map(|d| String::from_utf8_lossy(&d).lines().map(|s| s.trim().to_string()).collect()).unwrap_or_default()
    });
    list.iter().any(|a| a == name)
}
