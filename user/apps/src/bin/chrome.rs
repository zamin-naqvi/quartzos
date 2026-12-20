//! Chrome: Google Chrome in a QuartzOS window.
//!
//!   chrome [address]
//!
//! Google's Chrome (the official headless build, run through QuartzOS's Linux
//! layer) loads and renders the pages; this app is its window. It talks to
//! Chrome over the DevTools protocol on a pipe (like Puppeteer does): the
//! page arrives as a live JPEG screencast, and clicks, scrolling and typing
//! are sent back as input events. Downloads go to home/Downloads.
//!
//! Keys: Ctrl+L address bar, Ctrl+R reload, Esc stop/leave the address bar.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};

use libquartz::abi::{win, MAX_MESSAGE};
use libquartz::gui::{self, rgb, theme, Event, Icon, Rect, Rgb, Ui, Window};
use libquartz::ipc::Channel;
use libquartz::prelude::*;
use libquartz::sync::Mutex;
use libquartz::fs;

#[path = "../imgcodec.rs"]
mod imgcodec;

libquartz::entry!(main);

const CHROME: &str = "linux/opt/chrome/chrome-headless-shell";
const HOME_PAGE: &str = "https://www.google.com/";
const BAR_H: i32 = 52;

// ------------------------------------------------------------------ JSON

#[derive(Clone, Debug)]
enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    fn get(&self, k: &str) -> Option<&J> {
        match self {
            J::Obj(v) => v.iter().find(|(a, _)| a == k).map(|(_, b)| b),
            _ => None,
        }
    }
    fn s(&self, k: &str) -> Option<&str> {
        match self.get(k)? {
            J::Str(s) => Some(s),
            _ => None,
        }
    }
    fn n(&self, k: &str) -> Option<f64> {
        match self.get(k)? {
            J::Num(n) => Some(*n),
            _ => None,
        }
    }
}

struct P<'a> {
    b: &'a [u8],
    i: usize,
}

impl P<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }
    fn val(&mut self, depth: u32) -> Option<J> {
        if depth > 64 {
            return None;
        }
        self.ws();
        match *self.b.get(self.i)? {
            b'{' => {
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    self.ws();
                    if self.b.get(self.i) == Some(&b'}') {
                        self.i += 1;
                        return Some(J::Obj(v));
                    }
                    let J::Str(k) = self.val(depth + 1)? else { return None };
                    self.ws();
                    if self.b.get(self.i) != Some(&b':') {
                        return None;
                    }
                    self.i += 1;
                    let x = self.val(depth + 1)?;
                    v.push((k, x));
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {}
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    self.ws();
                    if self.b.get(self.i) == Some(&b']') {
                        self.i += 1;
                        return Some(J::Arr(v));
                    }
                    v.push(self.val(depth + 1)?);
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {}
                        _ => return None,
                    }
                }
            }
            b'"' => {
                self.i += 1;
                let mut s = Vec::new();
                while let Some(&c) = self.b.get(self.i) {
                    self.i += 1;
                    match c {
                        b'"' => return Some(J::Str(String::from_utf8_lossy(&s).into_owned())),
                        b'\\' => {
                            let e = *self.b.get(self.i)?;
                            self.i += 1;
                            match e {
                                b'n' => s.push(b'\n'),
                                b't' => s.push(b'\t'),
                                b'r' => s.push(b'\r'),
                                b'b' | b'f' => {}
                                b'u' => {
                                    let h = core::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
                                    self.i += 4;
                                    let cp = u32::from_str_radix(h, 16).ok()?;
                                    let ch = char::from_u32(cp).unwrap_or('\u{fffd}');
                                    let mut tmp = [0u8; 4];
                                    s.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
                                }
                                x => s.push(x),
                            }
                        }
                        x => s.push(x),
                    }
                }
                None
            }
            b't' => {
                self.i += 4;
                Some(J::Bool(true))
            }
            b'f' => {
                self.i += 5;
                Some(J::Bool(false))
            }
            b'n' => {
                self.i += 4;
                Some(J::Null)
            }
            _ => {
                let st = self.i;
                while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    self.i += 1;
                }
                let t = core::str::from_utf8(&self.b[st..self.i]).ok()?;
                Some(J::Num(parse_num(t)))
            }
        }
    }
}

fn parse_num(t: &str) -> f64 {
    let (m, e) = match t.find(['e', 'E']) {
        Some(k) => (&t[..k], t[k + 1..].parse::<i32>().unwrap_or(0)),
        None => (t, 0),
    };
    let neg = m.starts_with('-');
    let m = m.trim_start_matches(['-', '+']);
    let (a, b) = m.split_once('.').unwrap_or((m, ""));
    let mut v = a.parse::<u64>().unwrap_or(0) as f64;
    let mut sc = 0.1;
    for c in b.bytes() {
        v += (c - b'0') as f64 * sc;
        sc /= 10.0;
    }
    let mut p = 1.0;
    for _ in 0..e.unsigned_abs() {
        p *= 10.0;
    }
    let v = if e < 0 { v / p } else { v * p };
    if neg {
        -v
    } else {
        v
    }
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn b64(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        } as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

// --------------------------------------------------------- DevTools link

struct Link {
    pid: u64,
    out: Channel,
    inbox: Arc<Mutex<Vec<u8>>>,
    alive: Arc<AtomicBool>,
    next_id: u64,
    session: Option<String>,
}

impl Link {
    fn start(w: i32, h: i32) -> Option<Link> {
        let (mine, theirs) = Channel::pair().ok()?;
        let size = format!("--window-size={},{}", w.max(320), h.max(200));
        let args = [
            "--no-sandbox",
            "--single-process",
            "--no-zygote",
            "--disable-gpu",
            "--disable-dev-shm-usage",
            "--no-first-run",
            "--mute-audio",
            "--remote-debugging-pipe",
            "--user-data-dir=/tmp/chrome-profile",
            size.as_str(),
            "about:blank",
        ];
        let pid = process::spawn(CHROME, &args, Some(theirs.0)).ok()?;
        let reader = mine.0.dup().ok().map(Channel)?;
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let (ib, al) = (inbox.clone(), alive.clone());
        let _ = libquartz::thread::spawn(move || {
            let mut buf = vec![0u8; MAX_MESSAGE];
            while let Ok(r) = reader.recv(&mut buf) {
                ib.lock().extend_from_slice(&buf[..r.len]);
            }
            al.store(false, Ordering::Relaxed);
        });
        Some(Link { pid, out: mine, inbox, alive, next_id: 1, session: None })
    }

    /// Send one command; returns its id.
    fn send(&mut self, method: &str, params: &str, on_page: bool) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let mut m = format!("{{\"id\":{id},\"method\":\"{method}\",\"params\":{params}");
        if on_page {
            if let Some(s) = &self.session {
                m.push_str(&format!(",\"sessionId\":{}", esc(s)));
            }
        }
        m.push('}');
        let mut bytes = m.into_bytes();
        bytes.push(0);
        for chunk in bytes.chunks(MAX_MESSAGE) {
            let mut tries = 0;
            while self.out.send(chunk).is_err() && tries < 500 {
                tries += 1;
                process::sleep_ms(2);
            }
        }
        id
    }

    /// Complete messages received so far.
    fn take(&mut self) -> Vec<J> {
        let mut ib = self.inbox.lock();
        let mut out = Vec::new();
        let mut start = 0;
        for i in 0..ib.len() {
            if ib[i] == 0 {
                if let Some(j) = (P { b: &ib[start..i], i: 0 }).val(0) {
                    out.push(j);
                }
                start = i + 1;
            }
        }
        ib.drain(..start);
        out
    }

    fn stop(&self) {
        let _ = process::kill(self.pid);
        let _ = process::try_wait(self.pid);
    }
}

// ------------------------------------------------------------------- app

#[derive(PartialEq)]
enum Phase {
    Starting,
    Creating(u64),
    Attaching(u64),
    Ready,
    Failed(String),
}

struct App {
    win: Window,
    ui: Ui,
    link: Option<Link>,
    phase: Phase,
    started: u64,
    frame: Option<imgcodec::Image>,
    frames: u64,
    url: String,
    title: String,
    loading: bool,
    addr: String,
    addr_focus: bool,
    pending_nav: Option<String>,
    view: (i32, i32),
    last_move: (i32, i32, u64),
    toast: Option<(String, u64)>,
    nav_hist: (bool, bool),
}

fn fix_url(s: &str) -> String {
    let s = s.trim();
    if s.contains("://") || s.starts_with("about:") {
        return String::from(s);
    }
    if s.contains('.') && !s.contains(' ') {
        return format!("https://{s}");
    }
    let q: String = s.bytes().map(|b| if b.is_ascii_alphanumeric() { String::from(b as char) } else if b == b' ' { String::from("+") } else { format!("%{b:02X}") }).collect();
    format!("https://www.google.com/search?q={q}")
}

fn key_name(k: u8) -> Option<(&'static str, u32)> {
    Some(match k {
        b'\n' | b'\r' => ("Enter", 13),
        0x08 | 0x7f => ("Backspace", 8),
        b'\t' => ("Tab", 9),
        0x1b => ("Escape", 27),
        _ => return None,
    })
}

impl App {
    fn viewport(&self) -> (i32, i32) {
        (self.win.w.max(200), (self.win.h - BAR_H).max(120))
    }

    fn page_ready(&mut self) {
        let (w, h) = self.viewport();
        self.view = (w, h);
        let Some(l) = self.link.as_mut() else { return };
        l.send("Page.enable", "{}", true);
        l.send("Emulation.setDeviceMetricsOverride", &format!("{{\"width\":{w},\"height\":{h},\"deviceScaleFactor\":1,\"mobile\":false}}"), true);
        l.send("Page.startScreencast", &format!("{{\"format\":\"jpeg\",\"quality\":78,\"maxWidth\":{w},\"maxHeight\":{h},\"everyNthFrame\":1}}"), true);
        l.send("Browser.setDownloadBehavior", "{\"behavior\":\"allow\",\"downloadPath\":\"/home/Downloads\",\"eventsEnabled\":true}", false);
        let _ = fs::mkdir("home/Downloads");
        let to = self.pending_nav.take().unwrap_or_else(|| String::from(HOME_PAGE));
        self.navigate(&to);
    }

    fn navigate(&mut self, url: &str) {
        let u = fix_url(url);
        self.url = u.clone();
        self.addr = u.clone();
        self.loading = true;
        if self.phase != Phase::Ready {
            self.pending_nav = Some(u);
            return;
        }
        if let Some(l) = self.link.as_mut() {
            l.send("Page.navigate", &format!("{{\"url\":{}}}", esc(&u)), true);
        }
    }

    fn eval(&mut self, js: &str) {
        if let Some(l) = self.link.as_mut() {
            l.send("Runtime.evaluate", &format!("{{\"expression\":{}}}", esc(js)), true);
        }
    }

    fn mouse(&mut self, ty: &str, x: i32, y: i32, extra: &str) {
        if self.phase != Phase::Ready || y < BAR_H {
            return;
        }
        if let Some(l) = self.link.as_mut() {
            l.send("Input.dispatchMouseEvent", &format!("{{\"type\":\"{ty}\",\"x\":{x},\"y\":{}{extra}}}", y - BAR_H), true);
        }
    }

    fn key(&mut self, k: u8) {
        let Some(l) = self.link.as_mut() else { return };
        if let Some((name, vk)) = key_name(k) {
            let text = if vk == 13 { ",\"text\":\"\\r\"" } else { "" };
            l.send("Input.dispatchKeyEvent", &format!("{{\"type\":\"keyDown\",\"key\":\"{name}\",\"code\":\"{name}\",\"windowsVirtualKeyCode\":{vk}{text}}}"), true);
            l.send("Input.dispatchKeyEvent", &format!("{{\"type\":\"keyUp\",\"key\":\"{name}\",\"code\":\"{name}\",\"windowsVirtualKeyCode\":{vk}}}"), true);
        } else if (0x20..0x7f).contains(&k) {
            let s = esc(&String::from(k as char));
            l.send("Input.dispatchKeyEvent", &format!("{{\"type\":\"keyDown\",\"key\":{s},\"text\":{s}}}"), true);
            l.send("Input.dispatchKeyEvent", &format!("{{\"type\":\"keyUp\",\"key\":{s}}}"), true);
        }
    }

    fn arrow(&mut self, a: u8) {
        let (name, vk) = match a {
            b'A' => ("ArrowUp", 38),
            b'B' => ("ArrowDown", 40),
            b'C' => ("ArrowRight", 39),
            _ => ("ArrowLeft", 37),
        };
        if let Some(l) = self.link.as_mut() {
            for t in ["rawKeyDown", "keyUp"] {
                l.send("Input.dispatchKeyEvent", &format!("{{\"type\":\"{t}\",\"key\":\"{name}\",\"code\":\"{name}\",\"windowsVirtualKeyCode\":{vk}}}"), true);
            }
        }
    }

    /// Handle what Chrome sent.
    fn pump(&mut self) {
        let Some(l) = self.link.as_mut() else { return };
        let msgs = l.take();
        let dead = !l.alive.load(Ordering::Relaxed);
        let mut last_frame: Option<String> = None;
        let mut acks: Vec<u64> = Vec::new();
        for m in msgs {
            if let Some(id) = m.n("id") {
                let id = id as u64;
                let res = m.get("result");
                if let Some(e) = m.get("error") {
                    if matches!(self.phase, Phase::Creating(x) | Phase::Attaching(x) if x == id) {
                        self.phase = Phase::Failed(format!("Chrome refused: {}", e.s("message").unwrap_or("?")));
                    }
                    continue;
                }
                match self.phase {
                    Phase::Creating(x) if x == id => {
                        let tid = res.and_then(|r| r.s("targetId")).unwrap_or("").to_string();
                        let l = self.link.as_mut().unwrap();
                        let a = l.send("Target.attachToTarget", &format!("{{\"targetId\":{},\"flatten\":true}}", esc(&tid)), false);
                        self.phase = Phase::Attaching(a);
                    }
                    Phase::Attaching(x) if x == id => {
                        let sid = res.and_then(|r| r.s("sessionId")).unwrap_or("").to_string();
                        self.link.as_mut().unwrap().session = Some(sid);
                        self.phase = Phase::Ready;
                        self.page_ready();
                    }
                    _ => {}
                }
                continue;
            }
            let method = m.s("method").unwrap_or("");
            let p = m.get("params");
            match method {
                "Page.screencastFrame" => {
                    if let Some(p) = p {
                        if let Some(d) = p.s("data") {
                            last_frame = Some(String::from(d));
                        }
                        if let Some(s) = p.n("sessionId") {
                            acks.push(s as u64);
                        }
                    }
                }
                "Target.targetInfoChanged" => {
                    if let Some(ti) = p.and_then(|p| p.get("targetInfo")) {
                        if ti.s("type") == Some("page") {
                            if let Some(u) = ti.s("url") {
                                if u != "about:blank" {
                                    self.url = String::from(u);
                                    if !self.addr_focus {
                                        self.addr = String::from(u);
                                    }
                                }
                            }
                            if let Some(t) = ti.s("title") {
                                self.title = String::from(t);
                            }
                        }
                    }
                }
                "Page.frameStartedLoading" => self.loading = true,
                "Page.frameStoppedLoading" | "Page.loadEventFired" => self.loading = false,
                "Browser.downloadWillBegin" => {
                    let name = p.and_then(|p| p.s("suggestedFilename")).unwrap_or("file");
                    self.toast = Some((format!("Downloading {name} to Downloads"), process::clock_ms()));
                }
                "Browser.downloadProgress" => {
                    if p.and_then(|p| p.s("state")) == Some("completed") {
                        self.toast = Some((String::from("Download finished: open the Downloads folder"), process::clock_ms()));
                    }
                }
                _ => {}
            }
        }
        if let Some(l) = self.link.as_mut() {
            for a in acks {
                l.send("Page.screencastFrameAck", &format!("{{\"sessionId\":{a}}}"), true);
            }
        }
        if let Some(d) = last_frame {
            if let Ok(img) = imgcodec::decode_jpeg(&b64(&d)) {
                if self.frames == 0 {
                    process::debug_log(&format!("chrome: frame {}x{}\n", img.w, img.h));
                }
                self.frames += 1;
                self.frame = Some(img);
            }
        }
        if dead && !matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Failed(String::from("Chrome stopped. Press reload to start it again."));
            self.link = None;
        }
    }

    fn restart(&mut self) {
        if let Some(l) = self.link.take() {
            l.stop();
        }
        let (w, h) = self.viewport();
        self.link = Link::start(w, h);
        self.started = process::clock_ms();
        self.frame = None;
        self.phase = match self.link.as_mut() {
            Some(l) => {
                l.send("Target.setDiscoverTargets", "{\"discover\":true}", false);
                Phase::Creating(l.send("Target.createTarget", "{\"url\":\"about:blank\"}", false))
            }
            None => Phase::Failed(String::from("Chrome is not installed (it comes with the apps archive, QUARTZOS\\APPS.TAR).")),
        };
    }
}

fn main(args: Args) -> i32 {
    let win = match Window::open("Chrome", 1180, 760) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("chrome: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(560, 400);
    let mut app = App {
        win,
        ui: Ui::default(),
        link: None,
        phase: Phase::Starting,
        started: 0,
        frame: None,
        frames: 0,
        url: String::new(),
        title: String::from("New Tab"),
        loading: true,
        addr: String::new(),
        addr_focus: false,
        pending_nav: args.get(1).map(String::from),
        view: (0, 0),
        last_move: (0, 0, 0),
        toast: None,
        nav_hist: (false, false),
    };
    let _ = &app.nav_hist;
    if fs::size(CHROME).is_err() {
        app.phase = Phase::Failed(String::from("Chrome is not installed (it comes with the apps archive, QUARTZOS\\APPS.TAR)."));
    } else {
        app.restart();
    }
    let mut resize_at = 0u64;
    loop {
        let ev = match app.win.wait(Some(16)) {
            Ok(e) => e,
            Err(_) => break,
        };
        let now = process::clock_ms();
        let mut key = None;
        match ev {
            Event::CloseRequested => {
                if let Some(l) = app.link.take() {
                    l.stop();
                }
                app.win.close();
                return 0;
            }
            Event::Key(0x0c) => {
                // Ctrl+L
                app.addr_focus = true;
                app.addr = app.url.clone();
            }
            Event::Key(0x12) => app.navigate(&app.url.clone()), // Ctrl+R
            Event::Key(k) if app.addr_focus => {
                if k == 0x1b {
                    app.addr_focus = false;
                    app.addr = app.url.clone();
                } else {
                    key = Some(if k == b'\r' { b'\n' } else { k });
                }
            }
            Event::Key(k) => app.key(k),
            Event::Arrow(a) if !app.addr_focus => app.arrow(a),
            Event::Wheel(d) => {
                let (x, y) = (app.ui.mx, app.ui.my);
                app.mouse("mouseWheel", x, y, &format!(",\"deltaX\":0,\"deltaY\":{}", d * 120));
            }
            Event::MouseMove { x, y, .. } => {
                app.ui.event(&ev);
                // throttle: Chrome needs moves for hover, not every pixel
                if now - app.last_move.2 > 40 && y >= BAR_H {
                    app.last_move = (x, y, now);
                    let btn = if app.ui.down { ",\"button\":\"left\",\"buttons\":1" } else { "" };
                    app.mouse("mouseMoved", x, y, btn);
                }
            }
            Event::MouseDown { x, y } => {
                app.ui.event(&ev);
                if y >= BAR_H {
                    app.addr_focus = false;
                    app.mouse("mousePressed", x, y, ",\"button\":\"left\",\"buttons\":1,\"clickCount\":1");
                }
            }
            Event::MouseUp { x, y } => {
                app.ui.event(&ev);
                if y >= BAR_H {
                    app.mouse("mouseReleased", x, y, ",\"button\":\"left\",\"buttons\":0,\"clickCount\":1");
                }
            }
            Event::Resized { .. } => resize_at = now,
            Event::Tick | Event::Settings(_) | Event::Arrow(_) => {}
            e => app.ui.event(&e),
        }
        // new page size once the window stops changing
        if resize_at != 0 && now - resize_at > 300 && app.phase == Phase::Ready {
            resize_at = 0;
            let (w, h) = app.viewport();
            if (w, h) != app.view {
                app.view = (w, h);
                if let Some(l) = app.link.as_mut() {
                    l.send("Emulation.setDeviceMetricsOverride", &format!("{{\"width\":{w},\"height\":{h},\"deviceScaleFactor\":1,\"mobile\":false}}"), true);
                    l.send("Page.stopScreencast", "{}", true);
                    l.send("Page.startScreencast", &format!("{{\"format\":\"jpeg\",\"quality\":78,\"maxWidth\":{w},\"maxHeight\":{h},\"everyNthFrame\":1}}"), true);
                }
            }
        }
        app.pump();
        if app.phase != Phase::Ready && matches!(app.phase, Phase::Creating(_) | Phase::Attaching(_)) && now - app.started > 90_000 {
            app.phase = Phase::Failed(String::from("Chrome did not start in time."));
        }
        let mut acts: Vec<u8> = Vec::new();
        draw(&mut app, key, now, &mut acts);
        for a in acts {
            match a {
                1 => app.eval("history.back()"),
                2 => app.eval("history.forward()"),
                3 => {
                    if app.link.is_none() || matches!(app.phase, Phase::Failed(_)) {
                        app.restart();
                    } else if app.loading {
                        if let Some(l) = app.link.as_mut() {
                            l.send("Page.stopLoading", "{}", true);
                        }
                        app.loading = false;
                    } else if let Some(l) = app.link.as_mut() {
                        l.send("Page.reload", "{}", true);
                        app.loading = true;
                    }
                }
                4 => {
                    let a2 = app.addr.clone();
                    app.addr_focus = false;
                    app.navigate(&a2);
                }
                5 => app.navigate(HOME_PAGE),
                _ => {}
            }
        }
    }
    0
}

fn draw(app: &mut App, key: Option<u8>, now: u64, acts: &mut Vec<u8>) {
    let accent = app.win.settings.accent;
    let (w, h) = (app.win.w, app.win.h);
    let title = if app.title.is_empty() { String::from("Chrome") } else { app.title.clone() };
    {
        let ui = &mut app.ui;
        let mut c = app.win.canvas();
        // the page
        let area = Rect::new(0, BAR_H, w, h - BAR_H);
        c.fill(area, theme::WHITE);
        match (&app.frame, &app.phase) {
            (Some(img), _) => {
                let (fw, fh) = (img.w.min(w), img.h.min(h - BAR_H));
                for y in 0..fh {
                    let d0 = ((BAR_H + y) * w) as usize;
                    let s0 = (y * img.w) as usize;
                    c.px[d0..d0 + fw as usize].copy_from_slice(&img.px[s0..s0 + fw as usize]);
                }
            }
            (None, Phase::Failed(e)) => {
                c.icon(Icon::Warning, w / 2 - 18, BAR_H + (h - BAR_H) / 2 - 60, 36, rgb(255, 159, 10));
                c.text_centered(e, Rect::new(0, BAR_H + (h - BAR_H) / 2 - 10, w, 24), 15, true, theme::INK);
            }
            (None, _) => {
                let cy = BAR_H + (h - BAR_H) / 2 - 30;
                draw_logo(&mut c, w / 2, cy, 34);
                let t = if now.saturating_sub(app.started) > 8000 { "Starting Chrome... (the first start takes a while)" } else { "Starting Chrome..." };
                c.text_centered(t, Rect::new(0, cy + 52, w, 22), 14, false, theme::DIM);
                // indeterminate bar
                let bw = 160;
                let br = Rect::new(w / 2 - bw / 2, cy + 84, bw, 4);
                c.round(br, 2, theme::TRACK);
                let x = ((now / 4) as i32 % (bw + 50)) - 50;
                let (a, b) = (x.max(0), (x + 50).min(bw));
                if b > a {
                    c.round(Rect::new(br.x + a, br.y, b - a, 4), 2, accent);
                }
            }
        }
        // toolbar (light, Safari-like)
        let bar = Rect::new(0, 0, w, BAR_H);
        c.fill(bar, rgb(246, 246, 248));
        c.fill(Rect::new(0, BAR_H - 1, w, 1), theme::BORDER);
        let mut x = 14;
        let btns: [(Icon, u8, bool); 4] = [(Icon::CaretLeft, 1, true), (Icon::CaretRight, 2, true), (if app.loading { Icon::X } else { Icon::Refresh }, 3, true), (Icon::House, 5, true)];
        for (icon, id, en) in btns {
            let r = Rect::new(x, 10, 32, 32);
            if ui.hovered(r) {
                c.round(r, 8, theme::HOVER);
            }
            c.icon(icon, r.x + 7, r.y + 7, 18, if en { theme::SUBINK } else { theme::DIM });
            if ui.clicked(r) {
                acts.push(id);
            }
            x += 36;
        }
        // address field
        let fx = x + 8;
        let fwid = (w - fx - 16).max(120);
        let fr = Rect::new(fx, 9, fwid, 34);
        c.round(fr, 10, if app.addr_focus { theme::WHITE } else { rgb(232, 232, 236) });
        if app.addr_focus {
            c.stroke(fr, 10, accent);
        }
        if ui.clicked(fr) && !app.addr_focus {
            app.addr_focus = true;
            app.addr = app.url.clone();
        }
        if app.addr_focus {
            match key {
                Some(b'\n') => acts.push(4),
                Some(0x08) | Some(0x7f) => {
                    app.addr.pop();
                }
                Some(k) if (0x20..0x7f).contains(&k) && app.addr.len() < 2000 => app.addr.push(k as char),
                _ => {}
            }
        }
        let secure = app.url.starts_with("https://");
        let tx = fr.x + 34;
        if secure && !app.addr_focus {
            c.icon(Icon::Lock, fr.x + 11, fr.y + 9, 15, theme::DIM);
        } else {
            c.icon(Icon::Search, fr.x + 11, fr.y + 9, 15, theme::DIM);
        }
        let shown = if app.addr_focus {
            app.addr.clone()
        } else if app.url.is_empty() {
            String::new()
        } else {
            // the host name, like Safari; the full address when focused
            let host = app.url.split("://").nth(1).unwrap_or(&app.url).split('/').next().unwrap_or("");
            String::from(host.trim_start_matches("www."))
        };
        let room = fr.w - 48;
        if app.addr_focus {
            // keep the end visible while typing
            let mut s = shown.as_str();
            while gui::text_width(s, 14, false) > room && !s.is_empty() {
                s = &s[1..];
            }
            let end = c.text(s, tx, fr.y + 8, 14, false, theme::INK);
            if (now / 500) % 2 == 0 {
                c.fill(Rect::new(end + 1, fr.y + 8, 2, 18), accent);
            }
        } else if shown.is_empty() {
            c.text("Search Google or type an address", tx, fr.y + 8, 14, false, theme::DIM);
        } else {
            let t = gui::ellipsize(&shown, 14, false, room);
            let tw = gui::text_width(&t, 14, false);
            c.text(&t, fr.x + (fr.w - tw) / 2, fr.y + 8, 14, false, theme::INK);
        }
        // loading progress line under the field
        if app.loading && app.phase == Phase::Ready {
            let seg = fr.w / 3;
            let p = ((now / 3) as i32 % (fr.w + seg)) - seg;
            let (a, b) = (p.max(0), (p + seg).min(fr.w));
            if b > a {
                c.fill(Rect::new(fr.x + a, BAR_H - 2, b - a, 2), accent);
            }
        }
        // a toast (downloads)
        if let Some((m, t)) = &app.toast {
            if now - t < 4000 {
                let mw = gui::text_width(m, 13, false) + 36;
                let mr = Rect::new((w - mw) / 2, h - 56, mw, 36);
                c.shadow(mr, 18);
                c.round(mr, 18, rgb(36, 36, 42));
                c.text_centered(m, mr, 13, false, theme::WHITE);
            }
        }
    }
    app.win.set_title(&title);
    let hand = app.ui.hover_hand;
    app.ui.end_frame();
    app.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
    app.win.present();
}

/// The Chrome mark: red, yellow and green around a blue centre.
fn draw_logo(c: &mut gui::Canvas, cx: i32, cy: i32, r: i32) {
    let cols: [Rgb; 3] = [rgb(219, 68, 55), rgb(244, 180, 0), rgb(15, 157, 88)];
    for y in -r..=r {
        for x in -r..=r {
            let d2 = x * x + y * y;
            if d2 > r * r {
                continue;
            }
            let (px, py) = (cx + x, cy + y);
            if px < 0 || py < 0 || px >= c.w || py >= c.h {
                continue;
            }
            let inner = r * 45 / 100;
            let col = if d2 <= (inner - 3) * (inner - 3) {
                rgb(66, 133, 244)
            } else if d2 <= inner * inner {
                theme::WHITE
            } else {
                // angle sector: 0 = top (red), then yellow (lower right), green (lower left)
                let (fx, fy) = (x as f32, y as f32);
                let sector = if fy < 0.0 && fx * 0.577 > fy { 0 } else if fx >= 0.0 { 1 } else if fy < 0.0 { 0 } else { 2 };
                let sector = if fy < -0.0 && fx < 0.0 && -fx * 0.577 > -fy { 2 } else { sector };
                cols[sector]
            };
            c.px[(py * c.w + px) as usize] = col;
        }
    }
}
