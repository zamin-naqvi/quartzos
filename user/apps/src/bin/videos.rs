//! Videos: a video player for every common format.
//!
//!   videos [file]
//!
//! The picture and sound are decoded by FFmpeg (linux/bin/ffmpeg, run
//! through QuartzOS's Linux layer: MP4, MKV, WebM, AVI, MOV, FLV, WMV, MPEG,
//! TS, 3GP, OGV with H.264, H.265, VP8, VP9, AV1, MPEG-4, AAC, MP3, Opus,
//! FLAC and the rest). This app is the player: the library, the controls,
//! the clock that keeps picture and sound together, seeking and resizing.
//!
//! Keys: Space play/pause, Left/Right 5 s back/forward, Up/Down volume,
//! F fit/fill, Esc back to the library.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use libquartz::abi::{win, Error, MAX_MESSAGE};
use libquartz::gui::{self, rgb, theme, Event, Icon, Rect, Rgb, Ui, Window};
use libquartz::ipc::Channel;
use libquartz::prelude::*;
use libquartz::sync::Mutex;
use libquartz::{audio, fs};

libquartz::entry!(main);

const FFMPEG: &str = "linux/bin/ffmpeg";
const FFPROBE: &str = "linux/bin/ffprobe";
const FPS: u32 = 30;
const EXTS: &[&str] = &["mp4", "m4v", "mkv", "webm", "avi", "mov", "flv", "wmv", "mpg", "mpeg", "ts", "m2ts", "3gp", "ogv", "vob", "mts", "divx", "asf"];
const DIRS: &[&str] = &["home/Movies", "home/Videos", "home/Downloads", "home/Desktop", "home"];

const BG: Rgb = rgb(14, 14, 16);
const PANEL: Rgb = rgb(28, 28, 31);
const TXT: Rgb = rgb(242, 242, 245);
const SUB: Rgb = rgb(150, 150, 158);

#[derive(Clone)]
struct Item {
    path: String,
    name: String,
    size: usize,
}

#[derive(Clone, Default)]
struct Info {
    w: u32,
    h: u32,
    duration: f64,
    audio: bool,
    video: bool,
}

/// One decoder process and what it produced so far.
struct Stream {
    pid: u64,
    frames: Mutex<VecDeque<Vec<u32>>>,
    pcm: Mutex<VecDeque<i16>>,
    done: AtomicBool,
    taken: AtomicU32,
}

fn linux_path(p: &str) -> String {
    format!("/{}", p.trim_start_matches('/'))
}

fn engine_present() -> bool {
    fs::size(FFMPEG).is_ok() && fs::size(FFPROBE).is_ok()
}

/// Run a Linux tool and collect what it prints (up to `ms`).
fn run_text(prog: &str, args: &[&str], ms: u64) -> String {
    let Ok((mine, theirs)) = Channel::pair() else { return String::new() };
    let Ok(pid) = process::spawn(prog, args, Some(theirs.0)) else { return String::new() };
    let mut out = Vec::new();
    let mut buf = vec![0u8; MAX_MESSAGE];
    let t0 = process::clock_ms();
    loop {
        match mine.try_recv(&mut buf) {
            Ok(r) => out.extend_from_slice(&buf[..r.len]),
            Err(Error::WouldBlock) => {
                if process::try_wait(pid).is_ok() {
                    while let Ok(r) = mine.try_recv(&mut buf) {
                        out.extend_from_slice(&buf[..r.len]);
                    }
                    break;
                }
                if process::clock_ms() - t0 > ms {
                    let _ = process::kill(pid);
                    break;
                }
                process::sleep_ms(5);
            }
            Err(_) => {
                let _ = process::try_wait(pid);
                break;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn probe(path: &str) -> Info {
    let lp = linux_path(path);
    let t = run_text(FFPROBE, &["-v", "quiet", "-show_entries", "stream=codec_type,width,height:format=duration", "-of", "default=nw=1", &lp], 20_000);
    let mut i = Info::default();
    for l in t.lines() {
        let (k, v) = l.split_once('=').unwrap_or((l, ""));
        match k {
            "codec_type" if v == "audio" => i.audio = true,
            "codec_type" if v == "video" => i.video = true,
            "width" if i.w == 0 => i.w = v.parse().unwrap_or(0),
            "height" if i.h == 0 => i.h = v.parse().unwrap_or(0),
            "duration" => i.duration = parse_f(v),
            _ => {}
        }
    }
    i
}

fn parse_f(s: &str) -> f64 {
    let (a, b) = s.split_once('.').unwrap_or((s, ""));
    let mut v = a.parse::<i64>().unwrap_or(0) as f64;
    let mut scale = 0.1;
    for c in b.bytes().take(6) {
        if c.is_ascii_digit() {
            v += (c - b'0') as f64 * scale;
            scale /= 10.0;
        }
    }
    v
}

/// Start a decoder; a reader thread fills the stream's queue.
fn start_stream(path: &str, at: f64, video: Option<(u32, u32)>) -> Option<Arc<Stream>> {
    let lp = linux_path(path);
    let ss = format!("{:.3}", at);
    let mut args: Vec<String> = ["-nostdin", "-loglevel", "quiet", "-ss", &ss, "-i", &lp].iter().map(|s| String::from(*s)).collect();
    match video {
        Some((w, h)) => {
            for a in ["-an", "-sn", "-vf"] {
                args.push(a.into());
            }
            args.push(format!("scale={w}:{h}:flags=bilinear,fps={FPS}"));
            for a in ["-pix_fmt", "bgr0", "-f", "rawvideo", "-"] {
                args.push(a.into());
            }
        }
        None => {
            for a in ["-vn", "-sn", "-ac", "2", "-ar", "48000", "-f", "s16le", "-"] {
                args.push(a.into());
            }
        }
    }
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let (mine, theirs) = Channel::pair().ok()?;
    let pid = process::spawn(FFMPEG, &refs, Some(theirs.0)).ok()?;
    let st = Arc::new(Stream { pid, frames: Mutex::new(VecDeque::new()), pcm: Mutex::new(VecDeque::new()), done: AtomicBool::new(false), taken: AtomicU32::new(0) });
    let s2 = st.clone();
    let frame_bytes = video.map(|(w, h)| (w * h * 4) as usize).unwrap_or(0);
    let spawned = libquartz::thread::spawn(move || {
        let mut buf = vec![0u8; MAX_MESSAGE];
        let mut cur: Vec<u8> = Vec::with_capacity(frame_bytes.max(4096));
        loop {
            // keep a few frames / two seconds of sound ahead, no more
            loop {
                let full = if frame_bytes > 0 { s2.frames.lock().len() >= 6 } else { s2.pcm.lock().len() >= 48_000 * 2 * 2 };
                if !full || s2.done.load(Ordering::Relaxed) {
                    break;
                }
                process::sleep_ms(4);
            }
            if s2.done.load(Ordering::Relaxed) {
                break;
            }
            match mine.recv(&mut buf) {
                Ok(r) => {
                    let d = &buf[..r.len];
                    if frame_bytes > 0 {
                        let mut d = d;
                        while !d.is_empty() {
                            let take = (frame_bytes - cur.len()).min(d.len());
                            cur.extend_from_slice(&d[..take]);
                            d = &d[take..];
                            if cur.len() == frame_bytes {
                                let px: Vec<u32> = cur.chunks_exact(4).map(|p| u32::from_le_bytes([p[0], p[1], p[2], 0])).collect();
                                s2.frames.lock().push_back(px);
                                cur.clear();
                            }
                        }
                    } else {
                        let mut q = s2.pcm.lock();
                        for c in d.chunks_exact(2) {
                            q.push_back(i16::from_le_bytes([c[0], c[1]]));
                        }
                    }
                }
                Err(_) => break,
            }
        }
        s2.done.store(true, Ordering::Relaxed);
        let _ = process::try_wait(s2.pid);
    });
    if spawned.is_err() {
        let _ = process::kill(pid);
        return None;
    }
    Some(st)
}

fn stop_stream(s: &Option<Arc<Stream>>) {
    if let Some(s) = s {
        s.done.store(true, Ordering::Relaxed);
        let _ = process::kill(s.pid);
        let _ = process::try_wait(s.pid);
    }
}

fn fmt_time(t: f64) -> String {
    let s = t.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn fmt_size(n: usize) -> String {
    if n >= 1 << 30 {
        format!("{:.1} GB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else {
        format!("{} KB", n / 1024)
    }
}

fn library() -> Vec<Item> {
    let mut v: Vec<Item> = Vec::new();
    for d in DIRS {
        for e in fs::read_dir(d) {
            if e.is_dir {
                continue;
            }
            let ext = e.name.rsplit('.').next().unwrap_or("").to_lowercase();
            if EXTS.contains(&ext.as_str()) && !v.iter().any(|x| x.path == e.path) {
                v.push(Item { path: e.path.clone(), name: e.name.clone(), size: e.size });
            }
        }
    }
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    v
}

struct Player {
    item: Item,
    info: Info,
    /// position where the running decoders started
    base: f64,
    playing: bool,
    video: Option<Arc<Stream>>,
    audio: Option<Arc<Stream>>,
    vsize: (u32, u32),
    /// samples given to the sound card since `base`
    fed: u64,
    wall0: u64,
    frame: Vec<u32>,
    frame_size: (u32, u32),
    shown: u32,
    last_move: u64,
    dragging: bool,
    resize_at: u64,
    error: Option<String>,
}

struct App {
    win: Window,
    ui: Ui,
    items: Vec<Item>,
    player: Option<Player>,
    scroll: i32,
    fill: bool,
    vol: u32,
    /// show one picture after a seek or resize while paused, then pause
    pause_after_first: bool,
}

impl Player {
    /// Current playback position (seconds).
    fn pos(&self) -> f64 {
        if !self.playing {
            return self.base;
        }
        if self.audio.is_some() && self.info.audio {
            let queued = audio::info().queued as u64;
            let played = self.fed.saturating_sub(queued);
            return self.base + played as f64 / (48_000.0 * 2.0);
        }
        self.base + (process::clock_ms() - self.wall0) as f64 / 1000.0
    }
}

fn fit(w: u32, h: u32, bw: i32, bh: i32, fill: bool) -> (u32, u32) {
    let (w, h) = (w.max(16) as i64, h.max(16) as i64);
    let (bw, bh) = (bw.max(64) as i64, bh.max(64) as i64);
    let (mut ow, mut oh) = if (bw * h > bh * w) != fill { (bh * w / h, bh) } else { (bw, bw * h / w) };
    // decode at most 1280 wide; the picture is scaled to the window by FFmpeg
    if ow > 1280 {
        oh = oh * 1280 / ow;
        ow = 1280;
    }
    ((ow as u32 & !1).max(16), (oh as u32 & !1).max(16))
}

impl App {
    fn open(&mut self, it: Item) {
        self.stop();
        let info = probe(&it.path);
        let mut p = Player {
            item: it.clone(),
            info: info.clone(),
            base: 0.0,
            playing: false,
            video: None,
            audio: None,
            vsize: (0, 0),
            fed: 0,
            wall0: 0,
            frame: Vec::new(),
            frame_size: (0, 0),
            shown: 0,
            last_move: process::clock_ms(),
            dragging: false,
            resize_at: 0,
            error: None,
        };
        if !info.video && !info.audio {
            p.error = Some(String::from("This file could not be read (unknown format or damaged)."));
        }
        self.win.set_title(&it.name);
        self.player = Some(p);
        if self.player.as_ref().is_some_and(|p| p.error.is_none()) {
            self.play_from(0.0);
        }
    }

    fn stop(&mut self) {
        if let Some(p) = &mut self.player {
            stop_stream(&p.video);
            stop_stream(&p.audio);
            p.video = None;
            p.audio = None;
            p.playing = false;
        }
    }

    fn play_from(&mut self, t: f64) {
        let (ww, wh) = (self.win.w, self.win.h);
        let fill = self.fill;
        let Some(p) = &mut self.player else { return };
        stop_stream(&p.video);
        stop_stream(&p.audio);
        let t = if p.info.duration > 0.0 { t.clamp(0.0, (p.info.duration - 0.2).max(0.0)) } else { t.max(0.0) };
        p.base = t;
        p.fed = 0;
        p.shown = 0;
        p.vsize = fit(p.info.w, p.info.h, ww, wh, fill);
        p.video = if p.info.video { start_stream(&p.item.path, t, Some(p.vsize)) } else { None };
        p.audio = if p.info.audio { start_stream(&p.item.path, t, None) } else { None };
        p.playing = true;
        p.wall0 = process::clock_ms();
        if p.video.is_none() && p.audio.is_none() {
            p.playing = false;
            p.error = Some(String::from("The video engine could not start."));
        }
    }

    fn pause(&mut self) {
        let Some(p) = &mut self.player else { return };
        let at = p.pos();
        stop_stream(&p.video);
        stop_stream(&p.audio);
        p.video = None;
        p.audio = None;
        p.base = at;
        p.playing = false;
    }

    fn toggle(&mut self) {
        match &self.player {
            Some(p) if p.playing => self.pause(),
            Some(p) => {
                let mut at = p.base;
                if p.info.duration > 0.0 && at >= p.info.duration - 0.3 {
                    at = 0.0;
                }
                self.play_from(at);
            }
            None => {}
        }
    }

    fn seek(&mut self, t: f64) {
        let playing = self.player.as_ref().is_some_and(|p| p.playing);
        if playing {
            self.play_from(t);
        } else if let Some(p) = &mut self.player {
            p.base = t.clamp(0.0, p.info.duration.max(0.0));
            // show the new picture: decode briefly from there
            self.play_from(t);
            self.pause_after_first = true;
        }
    }

    /// Feed sound and pick the picture for "now".
    fn pump(&mut self) {
        let Some(p) = &mut self.player else { return };
        if !p.playing {
            return;
        }
        if let Some(a) = &p.audio {
            loop {
                let queued = audio::info().queued as usize;
                if queued >= 48_000 * 2 / 4 {
                    break;
                }
                let chunk: Vec<i16> = {
                    let mut q = a.pcm.lock();
                    let n = q.len().min(4800 * 2) & !1;
                    q.drain(..n).collect()
                };
                if chunk.is_empty() {
                    break;
                }
                let scaled: Vec<i16> = chunk.iter().map(|&s| (s as i32 * self.vol as i32 / 100) as i16).collect();
                let mut off = 0;
                while off < scaled.len() {
                    match audio::write(&scaled[off..]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => off += n,
                    }
                }
                p.fed += off as u64;
                if off < scaled.len() {
                    let mut q = a.pcm.lock();
                    for &s in chunk[off..].iter().rev() {
                        q.push_front(s);
                    }
                    break;
                }
            }
        }
        let now = p.pos();
        if let Some(v) = &p.video {
            let mut q = v.frames.lock();
            while let Some(f) = q.front() {
                let t = p.base + p.shown as f64 / FPS as f64;
                if t > now && !p.frame.is_empty() {
                    break;
                }
                let _ = f;
                p.frame = q.pop_front().unwrap();
                p.frame_size = p.vsize;
                p.shown += 1;
            }
        }
        // the end
        let vdone = p.video.as_ref().map_or(true, |v| v.done.load(Ordering::Relaxed) && v.frames.lock().is_empty());
        let adone = p.audio.as_ref().map_or(true, |a| a.done.load(Ordering::Relaxed) && a.pcm.lock().is_empty());
        if vdone && adone && (p.video.is_some() || p.audio.is_some()) {
            let end = if p.info.duration > 0.0 { p.info.duration } else { now };
            p.playing = false;
            p.base = end;
            p.video = None;
            p.audio = None;
        }
    }
}

fn main(args: Args) -> i32 {
    let win = match Window::open("Videos", 1040, 660) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("videos: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(640, 420);
    let mut app = App { win, ui: Ui::default(), items: library(), player: None, scroll: 0, fill: false, vol: 100, pause_after_first: false };
    if let Some(p) = args.get(1) {
        let p = String::from(p.trim_start_matches('/'));
        let name = String::from(p.rsplit('/').next().unwrap_or(&p));
        let size = fs::size(&p).unwrap_or(0);
        app.open(Item { path: p, name, size });
    }
    loop {
        let playing = app.player.as_ref().is_some_and(|p| p.playing);
        let ev = match app.win.wait(Some(if playing { 8 } else { 400 })) {
            Ok(e) => e,
            Err(_) => break,
        };
        let now = process::clock_ms();
        match ev {
            Event::CloseRequested => {
                app.stop();
                app.win.close();
                return 0;
            }
            Event::Key(b' ') if app.player.is_some() => app.toggle(),
            Event::Key(0x1b) if app.player.is_some() => {
                app.stop();
                app.player = None;
                app.items = library();
                app.win.set_title("Videos");
            }
            Event::Key(b'f') | Event::Key(b'F') => {
                app.fill = !app.fill;
                if let Some(p) = &mut app.player {
                    p.resize_at = now;
                }
            }
            Event::Arrow(a) => {
                let pos = app.player.as_ref().map(|p| p.pos());
                match (a, pos) {
                    (b'C', Some(t)) => app.seek(t + 5.0),
                    (b'D', Some(t)) => app.seek(t - 5.0),
                    (b'A', _) => app.vol = (app.vol + 10).min(100),
                    (b'B', _) => app.vol = app.vol.saturating_sub(10),
                    _ => {}
                }
            }
            Event::Resized { .. } => {
                if let Some(p) = &mut app.player {
                    p.resize_at = now;
                }
            }
            Event::Wheel(d) => app.scroll = (app.scroll + d * 48).max(0),
            Event::MouseMove { .. } => {
                if let Some(p) = &mut app.player {
                    p.last_move = now;
                }
                app.ui.event(&ev);
            }
            Event::Tick | Event::Settings(_) | Event::Key(_) => {}
            e => app.ui.event(&e),
        }
        // re-decode at the new size once the window stops changing
        let redo = app.player.as_ref().and_then(|p| if p.resize_at != 0 && now - p.resize_at > 250 { Some((p.playing, p.pos())) } else { None });
        if let Some((pl, t)) = redo {
            if let Some(p) = &mut app.player {
                p.resize_at = 0;
            }
            app.play_from(t);
            if !pl {
                app.pause_after_first = true;
            }
        }
        app.pump();
        if app.pause_after_first && app.player.as_ref().is_some_and(|p| p.shown > 0 || !p.info.video) {
            app.pause_after_first = false;
            app.pause();
        }
        draw(&mut app);
    }
    0
}

fn draw(app: &mut App) {
    let accent = app.win.settings.accent;
    let (w, h) = (app.win.w, app.win.h);
    let now = process::clock_ms();
    let mut acts: Vec<Act> = Vec::new();
    {
        let ui = &mut app.ui;
        let mut c = app.win.canvas();
        c.fill(Rect::new(0, 0, w, h), BG);
        match &app.player {
            None => draw_library(ui, &mut c, &app.items, app.scroll, accent, &mut acts),
            Some(p) => draw_player(ui, &mut c, p, accent, app.vol, now, &mut acts),
        }
    }
    let hand = app.ui.hover_hand;
    app.ui.end_frame();
    app.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
    app.win.present();
    for a in acts {
        match a {
            Act::Open(i) => {
                if let Some(it) = app.items.get(i).cloned() {
                    app.open(it);
                }
            }
            Act::Toggle => app.toggle(),
            Act::Seek(t) => app.seek(t),
            Act::Back => {
                app.stop();
                app.player = None;
                app.items = library();
                app.win.set_title("Videos");
            }
            Act::Vol(v) => app.vol = v,
            Act::Refresh => app.items = library(),
        }
    }
}

enum Act {
    Open(usize),
    Toggle,
    Seek(f64),
    Back,
    Vol(u32),
    Refresh,
}

fn draw_library(ui: &mut Ui, c: &mut gui::Canvas, items: &[Item], scroll: i32, accent: Rgb, acts: &mut Vec<Act>) {
    let (w, h) = (c.w, c.h);
    c.text("Videos", 28, 22, 26, true, TXT);
    let sub = if items.is_empty() { String::from("No videos yet") } else { format!("{} video{}", items.len(), if items.len() == 1 { "" } else { "s" }) };
    c.text(&sub, 30, 58, 13, false, SUB);
    let rr = Rect::new(w - 52, 24, 32, 32);
    if ui.hovered(rr) {
        c.round(rr, 16, PANEL);
    }
    c.icon(Icon::Refresh, rr.x + 7, rr.y + 7, 18, SUB);
    if ui.clicked(rr) {
        acts.push(Act::Refresh);
    }
    if !engine_present() {
        let r = Rect::new(28, 96, w - 56, 64);
        c.round(r, 14, PANEL);
        c.icon(Icon::Warning, r.x + 18, r.y + 20, 24, rgb(255, 179, 64));
        c.text("The video engine is not installed", r.x + 56, r.y + 14, 14, true, TXT);
        c.text("It comes with the apps archive (QUARTZOS\\APPS.TAR on the boot drive).", r.x + 56, r.y + 36, 12, false, SUB);
        return;
    }
    if items.is_empty() {
        let cy = h / 2 - 40;
        c.circle(w / 2, cy, 42, PANEL);
        c.icon(Icon::Play, w / 2 - 18, cy - 18, 36, SUB);
        let t = "Videos in Downloads, Movies and Videos show up here";
        c.text_centered(t, Rect::new(0, cy + 58, w, 24), 15, true, TXT);
        c.text_centered("Get one with the Downloads app or get <link> in the Terminal", Rect::new(0, cy + 84, w, 20), 13, false, SUB);
        return;
    }
    // grid of cards
    let top = 96;
    let gap = 18;
    let cols = ((w - 56 + gap) / (240 + gap)).max(1);
    let cw = (w - 56 - gap * (cols - 1)) / cols;
    let ch = cw * 9 / 16 + 58;
    c.clip = Rect::new(0, top - 8, w, h - top + 8);
    for (i, it) in items.iter().enumerate() {
        let (col, row) = (i as i32 % cols, i as i32 / cols);
        let r = Rect::new(28 + col * (cw + gap), top + row * (ch + gap) - scroll, cw, ch);
        if r.y > h || r.y + r.h < top - 8 {
            continue;
        }
        let thumb = Rect::new(r.x, r.y, r.w, cw * 9 / 16);
        let hov = ui.hovered(r);
        // a quiet tile with a hue from the name, so cards are easy to tell apart
        let hsh = it.name.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
        let tone = [rgb(52, 58, 72), rgb(66, 52, 62), rgb(48, 64, 60), rgb(70, 62, 48), rgb(56, 54, 76)][(hsh % 5) as usize];
        c.round(thumb, 14, if hov { gui::blend(tone, rgb(90, 90, 100), 300) } else { tone });
        let (px, py) = (thumb.x + thumb.w / 2, thumb.y + thumb.h / 2);
        c.circle(px, py, 24, rgb(255, 255, 255));
        c.icon(Icon::Play, px - 11, py - 12, 24, rgb(20, 20, 24));
        let ext = it.name.rsplit('.').next().unwrap_or("").to_uppercase();
        let tw = gui::text_width(&ext, 11, true) + 14;
        let tag = Rect::new(thumb.x + thumb.w - tw - 10, thumb.y + 10, tw, 20);
        c.round_a(tag, 6, rgb(0, 0, 0), 120);
        c.text_centered(&ext, tag, 11, true, TXT);
        let title = it.name.rsplit_once('.').map(|(a, _)| a).unwrap_or(&it.name);
        c.text(&gui::ellipsize(title, 14, true, r.w - 4), r.x + 2, thumb.y + thumb.h + 10, 14, true, TXT);
        let folder = it.path.rsplit_once('/').map(|(a, _)| a.rsplit('/').next().unwrap_or("")).unwrap_or("");
        c.text(&format!("{} \u{00b7} {}", fmt_size(it.size), folder), r.x + 2, thumb.y + thumb.h + 32, 12, false, SUB);
        if ui.clicked(r) {
            acts.push(Act::Open(i));
        }
    }
    let _ = accent;
    c.clip = Rect::new(0, 0, w, h);
}

fn draw_player(ui: &mut Ui, c: &mut gui::Canvas, p: &Player, accent: Rgb, vol: u32, now: u64, acts: &mut Vec<Act>) {
    let (w, h) = (c.w, c.h);
    // the picture
    let (fw, fh) = p.frame_size;
    if !p.frame.is_empty() && fw > 0 {
        let (fw, fh) = (fw as i32, fh as i32);
        let (ox, oy) = ((w - fw) / 2, (h - fh) / 2);
        for y in 0..fh {
            let dy = oy + y;
            if dy < 0 || dy >= h {
                continue;
            }
            let sx0 = (-ox).max(0);
            let sx1 = fw.min(w - ox);
            if sx1 <= sx0 {
                continue;
            }
            let src = &p.frame[(y * fw + sx0) as usize..(y * fw + sx1) as usize];
            let d0 = (dy * w + ox + sx0) as usize;
            c.px[d0..d0 + src.len()].copy_from_slice(src);
        }
    } else if !p.info.video && p.error.is_none() {
        // sound only
        c.circle(w / 2, h / 2 - 20, 56, PANEL);
        c.icon(Icon::MusicNotes, w / 2 - 24, h / 2 - 44, 48, SUB);
        c.text_centered(&p.item.name, Rect::new(0, h / 2 + 50, w, 24), 16, true, TXT);
    } else if p.error.is_none() {
        c.text_centered("Loading\u{2026}", Rect::new(0, h / 2 - 10, w, 20), 14, false, SUB);
    }
    if let Some(e) = &p.error {
        c.icon(Icon::Warning, w / 2 - 16, h / 2 - 50, 32, rgb(255, 179, 64));
        c.text_centered(e, Rect::new(0, h / 2, w, 22), 15, true, TXT);
    }
    // controls: shown while paused, near the mouse or for 2.5 s after it moves
    let idle = now.saturating_sub(p.last_move);
    let show = !p.playing || idle < 2500 || ui.my > h - 120 || p.dragging;
    if !show {
        return;
    }
    // top: back and title
    let back = Rect::new(16, 14, 36, 36);
    c.round_a(back, 18, rgb(30, 30, 34), 190);
    c.icon(Icon::CaretLeft, back.x + 8, back.y + 8, 20, TXT);
    if ui.clicked(back) {
        acts.push(Act::Back);
    }
    let title = gui::ellipsize(&p.item.name, 14, true, w - 120);
    let tw = gui::text_width(&title, 14, true) + 28;
    let tr = Rect::new(62, 14, tw, 36);
    c.round_a(tr, 18, rgb(30, 30, 34), 190);
    c.text(&title, tr.x + 14, tr.y + 9, 14, true, TXT);
    // bottom bar
    let bw = (w - 48).min(760);
    let bar = Rect::new((w - bw) / 2, h - 96, bw, 76);
    c.shadow(bar, 22);
    c.round_a(bar, 22, rgb(26, 26, 30), 205);
    c.stroke(bar, 22, rgb(64, 64, 72));
    let pos = p.pos();
    let dur = p.info.duration.max(pos);
    // buttons row
    let cy = bar.y + 26;
    let play = Rect::new(bar.x + bar.w / 2 - 20, cy - 20, 40, 40);
    c.circle(play.x + 20, play.y + 20, 20, rgb(255, 255, 255));
    c.icon(if p.playing { Icon::Pause } else { Icon::Play }, play.x + 9, play.y + 9, 22, rgb(20, 20, 24));
    if ui.clicked(play) {
        acts.push(Act::Toggle);
    }
    for (dx, delta, label) in [(-64, -10.0, "10"), (64, 10.0, "10")] {
        let r = Rect::new(play.x + 20 + dx - 18, cy - 18, 36, 36);
        if ui.hovered(r) {
            c.round_a(r, 18, rgb(255, 255, 255), 30);
        }
        c.icon(if delta < 0.0 { Icon::CaretLeft } else { Icon::CaretRight }, r.x + (if delta < 0.0 { 2 } else { 16 }), r.y + 9, 18, TXT);
        c.text(label, r.x + (if delta < 0.0 { 18 } else { 2 }), r.y + 11, 11, true, TXT);
        if ui.clicked(r) {
            acts.push(Act::Seek(pos + delta));
        }
    }
    // volume
    let vx = bar.x + bar.w - 150;
    c.icon(if vol == 0 { Icon::SpeakerLow } else { Icon::Speaker }, vx, cy - 9, 18, SUB);
    let mut v = vol;
    if ui.slider(c, 2, Rect::new(vx + 28, cy - 3, 104, 6), &mut v, rgb(255, 255, 255)) {
        acts.push(Act::Vol(v));
    }
    // time + scrubber
    let ty = bar.y + 50;
    let t0 = fmt_time(pos);
    let t1 = if p.info.duration > 0.0 { format!("-{}", fmt_time(dur - pos)) } else { String::from("--:--") };
    c.text(&t0, bar.x + 18, ty - 1, 12, false, SUB);
    let t1w = gui::text_width(&t1, 12, false);
    c.text(&t1, bar.x + bar.w - 18 - t1w, ty - 1, 12, false, SUB);
    let track = Rect::new(bar.x + 70, ty + 5, bar.w - 140, 5);
    let hit = Rect::new(track.x, track.y - 10, track.w, 26);
    let hov = ui.hovered(hit) || p.dragging;
    let th = if hov { 7 } else { 5 };
    let track = Rect::new(track.x, ty + 8 - th / 2, track.w, th);
    c.round(track, th / 2, rgb(80, 80, 88));
    let frac = if dur > 0.0 { (pos / dur).clamp(0.0, 1.0) } else { 0.0 };
    let fwid = (track.w as f64 * frac) as i32;
    if fwid > 0 {
        c.round(Rect::new(track.x, track.y, fwid.max(th), th), th / 2, rgb(255, 255, 255));
    }
    if hov {
        c.circle(track.x + fwid, track.y + th / 2, 7, rgb(255, 255, 255));
    }
    if ui.clicked(hit) && dur > 0.0 {
        let f = ((ui.mx - track.x) as f64 / track.w.max(1) as f64).clamp(0.0, 1.0);
        acts.push(Act::Seek(f * dur));
    }
    let _ = accent;
}
