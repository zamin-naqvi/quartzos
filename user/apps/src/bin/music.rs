//! Music: play audio files and record from the microphone (a user-space GUI
//! app).
//!
//!   music [file.wav]
//!
//! Library: every `.wav` under `home/Music` (recordings land there too),
//! with play/pause, previous/next, a seekable progress bar with the track's
//! waveform, repeat (off / all / one) and shuffle. WAV files may be 8-, 16-
//! or 24-bit PCM, mono or stereo, any sample rate; they are resampled to the
//! system's 48 kHz.
//!
//! Recorder: the microphone with a live level meter and a scrolling
//! waveform; recordings are saved as 16 kHz mono WAV (32 KB per second, so
//! up to 2 minutes fit the 4 MB file limit).
//!
//! Keys: Space play/pause, Left/Right previous/next, R record/stop.

#![no_std]
#![no_main]

extern crate alloc;

use libquartz::abi::win;
use libquartz::gui::{self, rgb, theme, ContextMenu, Event, Icon, Rect, Rgb, Ui, Window};
use libquartz::prelude::*;
use libquartz::{audio, fs};

libquartz::entry!(main);

const INIT_W: i32 = 820;
const INIT_H: i32 = 560;
const SIDE: i32 = 300;
const DIR: &str = "home/Music";
const REC_RATE: u32 = 16_000;
const MAX_REC_S: u64 = 120;

struct Track {
    path: String,
    name: String,
    size: usize,
    secs: Option<u32>,
}

/// Decoded audio, already 48 kHz interleaved stereo.
struct Pcm {
    samples: Vec<i16>,
    /// per-pixel peaks for the waveform (computed once)
    peaks: Vec<u16>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Repeat {
    Off,
    All,
    One,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Library,
    Record,
}

struct App {
    win: Window,
    ui: Ui,
    menu: ContextMenu,
    tab: Tab,
    tracks: Vec<Track>,
    cur: Option<usize>,
    pcm: Option<Pcm>,
    /// next sample (index into pcm.samples) to hand to the driver
    feed: usize,
    playing: bool,
    repeat: Repeat,
    shuffle: bool,
    rng: u32,
    seeking: bool,
    // recorder
    recording: bool,
    rec: Vec<i16>, // 16 kHz mono
    rec_started: u64,
    meter: Vec<u16>, // recent levels for the live waveform
    level: u32,
    status: String,
    status_at: u64,
    scroll: i32,
}

fn main(args: Args) -> i32 {
    let win = match Window::open("Music", INIT_W as u32, INIT_H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("music: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(680, 460);
    let mut app = App {
        win,
        ui: Ui::default(),
        menu: ContextMenu::default(),
        tab: Tab::Library,
        tracks: Vec::new(),
        cur: None,
        pcm: None,
        feed: 0,
        playing: false,
        repeat: Repeat::Off,
        shuffle: false,
        rng: process::clock_ms() as u32 | 1,
        seeking: false,
        recording: false,
        rec: Vec::new(),
        rec_started: 0,
        meter: Vec::new(),
        level: 0,
        status: String::new(),
        status_at: 0,
        scroll: 0,
    };
    let _ = fs::mkdir(DIR);
    app.reload();
    if let Some(p) = args.get(1) {
        if let Some(i) = app.tracks.iter().position(|t| t.path == p) {
            app.play(i);
        }
    }
    app.run()
}

// ------------------------------------------------------------------- WAV

struct WavInfo {
    rate: u32,
    channels: u16,
    bits: u16,
    data: (usize, usize),
}

fn parse_wav(d: &[u8]) -> Result<WavInfo, &'static str> {
    if d.len() < 44 || &d[..4] != b"RIFF" || &d[8..12] != b"WAVE" {
        return Err("not a WAV file");
    }
    let (mut fmt, mut data) = (None, None);
    let mut i = 12;
    while i + 8 <= d.len() {
        let id = &d[i..i + 4];
        let len = u32::from_le_bytes([d[i + 4], d[i + 5], d[i + 6], d[i + 7]]) as usize;
        let body = i + 8;
        if id == b"fmt " && body + 16 <= d.len() {
            let tag = u16::from_le_bytes([d[body], d[body + 1]]);
            let ch = u16::from_le_bytes([d[body + 2], d[body + 3]]);
            let rate = u32::from_le_bytes([d[body + 4], d[body + 5], d[body + 6], d[body + 7]]);
            let bits = u16::from_le_bytes([d[body + 14], d[body + 15]]);
            // 1 = PCM, 0xFFFE = extensible (PCM inside for our purposes)
            if tag != 1 && tag != 0xfffe {
                return Err("only PCM WAV files are supported");
            }
            fmt = Some((rate, ch, bits));
        } else if id == b"data" {
            data = Some((body, len.min(d.len() - body)));
            break;
        }
        i = body + len + (len & 1);
    }
    let (rate, channels, bits) = fmt.ok_or("no format chunk")?;
    if !(1..=2).contains(&channels) || !matches!(bits, 8 | 16 | 24) || !(4000..=192_000).contains(&rate) {
        return Err("unsupported WAV format");
    }
    Ok(WavInfo { rate, channels, bits, data: data.ok_or("no audio data")? })
}

/// Decode to 48 kHz stereo with linear interpolation.
fn decode_wav(d: &[u8]) -> Result<Vec<i16>, &'static str> {
    let w = parse_wav(d)?;
    let bytes = (w.bits / 8) as usize;
    let frame = bytes * w.channels as usize;
    let raw = &d[w.data.0..w.data.0 + w.data.1];
    let n = raw.len() / frame;
    let sample = |i: usize, ch: usize| -> i32 {
        let o = i * frame + ch.min(w.channels as usize - 1) * bytes;
        match w.bits {
            8 => (raw[o] as i32 - 128) << 8,
            16 => i16::from_le_bytes([raw[o], raw[o + 1]]) as i32,
            _ => (i32::from_le_bytes([0, raw[o], raw[o + 1], raw[o + 2]])) >> 16,
        }
    };
    let out_n = (n as u64 * audio::RATE as u64 / w.rate as u64) as usize;
    if out_n > 48_000 * 60 * 20 {
        return Err("file too long");
    }
    let mut out = Vec::with_capacity(out_n * 2);
    for k in 0..out_n {
        // source position in 16.16
        let pos = (k as u64 * w.rate as u64 * 65536 / audio::RATE as u64) as usize;
        let (i, f) = (pos >> 16, (pos & 0xffff) as i32);
        let j = (i + 1).min(n.saturating_sub(1));
        for ch in 0..2 {
            let a = sample(i.min(n - 1), ch);
            let b = sample(j, ch);
            out.push((a + ((b - a) * f >> 16)) as i16);
        }
    }
    Ok(out)
}

fn encode_wav_mono(samples: &[i16], rate: u32) -> Vec<u8> {
    let data_len = samples.len() * 2;
    let mut b = Vec::with_capacity(44 + data_len);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(data_len as u32).to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

fn wav_secs(path: &str) -> Option<u32> {
    // read only the header part
    let d = fs::read(path).ok()?;
    let w = parse_wav(&d).ok()?;
    let frame = (w.bits / 8) as u32 * w.channels as u32;
    Some(w.data.1 as u32 / frame.max(1) / w.rate.max(1))
}

fn mmss(s: u64) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}

fn peaks(samples: &[i16], buckets: usize) -> Vec<u16> {
    let frames = samples.len() / 2;
    let per = (frames / buckets.max(1)).max(1);
    (0..buckets)
        .map(|b| {
            let s = b * per;
            let e = ((b + 1) * per).min(frames);
            let mut m = 0i32;
            for i in s..e {
                m = m.max((samples[i * 2] as i32).abs()).max((samples[i * 2 + 1] as i32).abs());
            }
            (m.min(32767) as u32 * 1000 / 32767) as u16
        })
        .collect()
}

// ------------------------------------------------------------------- app

impl App {
    fn note(&mut self, s: String) {
        self.status = s;
        self.status_at = process::clock_ms();
    }

    fn reload(&mut self) {
        let cur_path = self.cur.and_then(|i| self.tracks.get(i)).map(|t| t.path.clone());
        let mut files: Vec<String> = fs::list().into_iter().filter(|p| p.starts_with(DIR) && p.to_lowercase().ends_with(".wav")).collect();
        files.sort();
        self.tracks = files
            .into_iter()
            .map(|p| {
                let name = String::from(p.rsplit('/').next().unwrap_or(&p).trim_end_matches(".wav").trim_end_matches(".WAV"));
                let size = fs::size(&p).unwrap_or(0);
                Track { secs: wav_secs(&p), path: p, name, size }
            })
            .collect();
        self.cur = cur_path.and_then(|p| self.tracks.iter().position(|t| t.path == p));
    }

    fn play(&mut self, i: usize) {
        let Some(t) = self.tracks.get(i) else { return };
        match fs::read(&t.path).map_err(|_| "cannot read the file").and_then(|d| decode_wav(&d)) {
            Ok(s) => {
                let pk = peaks(&s, 400);
                self.pcm = Some(Pcm { samples: s, peaks: pk });
                self.cur = Some(i);
                self.feed = 0;
                self.playing = true;
                let name = t.name.clone();
                self.win.set_title(&format!("Music - {name}"));
            }
            Err(e) => self.note(format!("{}: {e}", t.name)),
        }
    }

    fn toggle(&mut self) {
        if self.pcm.is_none() {
            if !self.tracks.is_empty() {
                self.play(self.cur.unwrap_or(0));
            }
            return;
        }
        self.playing = !self.playing;
    }

    fn next(&mut self, d: i32) {
        let n = self.tracks.len();
        if n == 0 {
            return;
        }
        let i = if self.shuffle && d > 0 && n > 1 {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 17;
            self.rng ^= self.rng << 5;
            let mut k = self.rng as usize % n;
            if Some(k) == self.cur {
                k = (k + 1) % n;
            }
            k
        } else {
            (self.cur.unwrap_or(0) as i32 + d).rem_euclid(n as i32) as usize
        };
        self.play(i);
    }

    /// Ended: follow the repeat setting.
    fn finished(&mut self) {
        match self.repeat {
            Repeat::One => self.feed = 0,
            Repeat::All => self.next(1),
            Repeat::Off => {
                let last = self.cur.is_some_and(|c| c + 1 >= self.tracks.len());
                if last && !self.shuffle {
                    self.playing = false;
                    self.feed = 0;
                } else {
                    self.next(1);
                }
            }
        }
    }

    /// Keep ~250 ms queued in the driver.
    fn pump(&mut self) {
        if !self.playing {
            return;
        }
        let Some(p) = &self.pcm else { return };
        let queued = audio::info().queued as usize;
        let want = 48_000 / 4 * 2; // 250 ms stereo
        if queued >= want {
            return;
        }
        let end = (self.feed + want - queued).min(p.samples.len()) & !1;
        if self.feed < end {
            match audio::write(&p.samples[self.feed..end]) {
                Ok(n) => self.feed += n,
                Err(_) => {
                    self.playing = false;
                    self.note(String::from("no sound device"));
                    return;
                }
            }
        }
        if self.feed >= p.samples.len() && queued == 0 {
            self.finished();
        }
    }

    /// Position actually heard (fed minus what's still queued), in frames.
    fn heard(&self) -> usize {
        let q = audio::info().queued as usize;
        self.feed.saturating_sub(q) / 2
    }

    fn seek(&mut self, frac: i32) {
        if let Some(p) = &self.pcm {
            let frames = p.samples.len() / 2;
            self.feed = (frames as i64 * frac.clamp(0, 1000) as i64 / 1000) as usize * 2;
        }
    }

    fn record_toggle(&mut self) {
        if self.recording {
            self.recording = false;
            self.save_recording();
            return;
        }
        if !audio::can_record() {
            self.note(String::from("no microphone (in VirtualBox: Settings > Audio > Enable input)"));
            return;
        }
        self.playing = false;
        self.rec.clear();
        self.meter.clear();
        // drain anything recorded before we started
        let mut junk = vec![0i16; 48_000];
        let _ = audio::record(&mut junk);
        self.recording = true;
        self.rec_started = process::clock_ms();
    }

    fn capture(&mut self) {
        if !self.recording {
            return;
        }
        let mut buf = vec![0i16; 9600];
        let Ok(n) = audio::record(&mut buf) else {
            self.recording = false;
            self.note(String::from("the microphone stopped"));
            return;
        };
        // 48 kHz stereo -> 16 kHz mono: average each 3 frames of both channels
        let frames = n / 2;
        let mut peak = 0i32;
        for k in 0..frames / 3 {
            let mut s = 0i32;
            for j in 0..3 {
                let f = (k * 3 + j) * 2;
                s += buf[f] as i32 + buf[f + 1] as i32;
            }
            let v = (s / 6).clamp(-32767, 32767);
            peak = peak.max(v.abs());
            self.rec.push(v as i16);
        }
        if frames > 0 {
            self.level = (peak as u32 * 1000 / 32767).min(1000);
            self.meter.push(self.level as u16);
            if self.meter.len() > 600 {
                self.meter.remove(0);
            }
        }
        if process::clock_ms() - self.rec_started >= MAX_REC_S * 1000 {
            self.recording = false;
            self.save_recording();
            self.note(String::from("stopped at the 2 minute limit"));
        }
    }

    fn save_recording(&mut self) {
        if self.rec.len() < REC_RATE as usize / 4 {
            self.note(String::from("recording too short; not saved"));
            return;
        }
        let t = process::time_now();
        let name = format!("Recording {:04}-{:02}-{:02} {:02}.{:02}.{:02}.wav", t.year, t.month, t.day, t.hour, t.min, t.sec);
        let path = format!("{DIR}/{name}");
        let data = encode_wav_mono(&self.rec, REC_RATE);
        match fs::write(&path, &data) {
            Ok(()) => {
                self.note(format!("saved {name}"));
                self.reload();
                self.tab = Tab::Library;
                if let Some(i) = self.tracks.iter().position(|t| t.path == path) {
                    self.cur = Some(i);
                }
            }
            Err(e) => self.note(format!("could not save: {}", e.name())),
        }
        self.rec.clear();
    }

    fn delete(&mut self, i: usize) {
        let Some(t) = self.tracks.get(i) else { return };
        let (path, name) = (t.path.clone(), t.name.clone());
        if self.cur == Some(i) {
            self.pcm = None;
            self.playing = false;
            self.cur = None;
        }
        match fs::delete(&path) {
            Ok(()) => self.note(format!("deleted {name}")),
            Err(e) => self.note(format!("cannot delete: {}", e.name())),
        }
        self.reload();
    }

    fn run(&mut self) -> i32 {
        loop {
            self.pump();
            self.capture();
            self.draw();
            let busy = self.playing || self.recording;
            let ev = match self.win.wait(Some(if busy { 40 } else { 1000 })) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    if self.recording {
                        self.recording = false;
                        self.save_recording();
                    }
                    self.win.close();
                    return 0;
                }
                Event::Key(0x1b) if self.menu.is_open() => self.menu.close(),
                Event::Key(b' ') => self.toggle(),
                Event::Key(b'r') | Event::Key(b'R') => {
                    self.tab = Tab::Record;
                    self.record_toggle();
                }
                Event::Arrow(b'C') => self.next(1),
                Event::Arrow(b'D') => self.next(-1),
                Event::Wheel(d) => self.scroll = (self.scroll + d * 40).max(0),
                Event::RightClick { x, y } => self.right_click(x, y),
                Event::Tick | Event::Settings(_) | Event::Arrow(_) | Event::Key(_) | Event::Resized { .. } => {}
                e => self.ui.event(&e),
            }
        }
    }

    fn row_rect(&self, i: usize) -> Rect {
        Rect::new(10, 112 + i as i32 * 46 - self.scroll, SIDE - 20, 42)
    }

    fn right_click(&mut self, x: i32, y: i32) {
        if self.tab != Tab::Library {
            return;
        }
        if let Some(i) = (0..self.tracks.len()).find(|&i| self.row_rect(i).contains(x, y)) {
            self.cur = Some(i);
            self.menu.show(x, y, &[("Play", 1, true), (" ", 0, false), ("Delete", 2, true)]);
        } else {
            self.menu.show(x, y, &[("Refresh", 3, true), ("New recording", 4, true)]);
        }
    }

    fn draw(&mut self) {
        let accent = self.win.accent();
        let now = process::clock_ms();
        let (w, h) = (self.win.w, self.win.h);
        let mut act: Option<u32> = None;
        let heard = self.heard();
        let menu_pick;
        let hand;
        {
            let ui = &mut self.ui;
            self.menu.begin(ui);
            let mut c = self.win.canvas();
            c.clear(theme::BG);
            // ---- sidebar: tabs and library
            c.fill(Rect::new(0, 0, SIDE, h), theme::SIDEBAR);
            c.fill(Rect::new(SIDE, 0, 1, h), theme::BORDER);
            let seg = Rect::new(14, 16, SIDE - 28, 34);
            c.round(seg, 9, theme::TRACK);
            for (k, (t, label)) in [(Tab::Library, "Library"), (Tab::Record, "Record")].iter().enumerate() {
                let r = Rect::new(seg.x + 2 + k as i32 * (seg.w / 2), seg.y + 2, seg.w / 2 - 4, seg.h - 4);
                if *t == self.tab {
                    c.shadow(r, 7);
                    c.round(r, 7, theme::CARD);
                }
                c.text_centered(label, r, 13, *t == self.tab, theme::INK);
                if ui.clicked(r) {
                    act = Some(10 + k as u32);
                }
            }
            let total: u32 = self.tracks.iter().filter_map(|t| t.secs).sum();
            let info = format!("{} tracks, {}", self.tracks.len(), mmss(total as u64));
            c.text(&info, 18, 70, 12, false, theme::DIM);
            if ui.icon_button(&mut c, Rect::new(SIDE - 46, 62, 32, 32), Icon::Refresh, true) {
                act = Some(3);
            }
            c.clip = Rect::new(0, 104, SIDE, h - 104);
            if self.tracks.is_empty() {
                c.text("No music yet", 18, 116, 14, true, theme::INK);
                c.text("Put .wav files in home/Music,", 18, 140, 13, false, theme::DIM);
                c.text("or record something.", 18, 158, 13, false, theme::DIM);
            }
            for i in 0..self.tracks.len() {
                let r = Rect::new(10, 112 + i as i32 * 46 - self.scroll, SIDE - 20, 42);
                if r.y > h || r.y + r.h < 104 {
                    continue;
                }
                let sel = self.cur == Some(i);
                if sel {
                    c.round(r, 8, accent);
                } else if ui.hovered(r) {
                    c.round(r, 8, theme::HOVER);
                }
                let (fg, sub) = if sel { (theme::WHITE, theme::WHITE) } else { (theme::INK, theme::DIM) };
                let ic = if sel && self.playing { Icon::Waveform } else { Icon::MusicNotes };
                c.icon(ic, r.x + 10, r.y + 11, 20, if sel { theme::WHITE } else { accent });
                let t = &self.tracks[i];
                c.text(&gui::ellipsize(&t.name, 14, false, r.w - 100), r.x + 40, r.y + 6, 14, false, fg);
                let meta = format!("{}  -  {} KB", t.secs.map_or(String::from("?"), |s| mmss(s as u64)), t.size / 1024);
                c.text(&meta, r.x + 40, r.y + 24, 12, false, sub);
                if ui.clicked(r) {
                    act = Some(1000 + i as u32);
                }
            }
            c.clip = Rect::new(0, 0, w, h);

            let px = SIDE + 32;
            let pw = w - px - 32;
            match self.tab {
                Tab::Library => {
                    // ---- now playing
                    let art = Rect::new(px + (pw - 200) / 2, 36, 200, 200);
                    c.shadow(art, 22);
                    c.round(art, 22, gui::blend(theme::CARD, accent, 60));
                    c.icon(Icon::MusicNotes, art.x + 76, art.y + 76, 48, accent);
                    let (title, sub) = match self.cur.and_then(|i| self.tracks.get(i)) {
                        Some(t) => (t.name.clone(), if self.playing { String::from("Playing") } else if self.pcm.is_some() { String::from("Paused") } else { String::from("Ready") }),
                        None => (String::from("Nothing playing"), String::from("Pick a track")),
                    };
                    c.text_centered(&gui::ellipsize(&title, 18, true, pw), Rect::new(px, 254, pw, 24), 18, true, theme::INK);
                    c.text_centered(&sub, Rect::new(px, 280, pw, 20), 13, false, theme::DIM);
                    // waveform progress bar
                    let bar = Rect::new(px, 318, pw, 54);
                    let (frames, pos) = self.pcm.as_ref().map_or((0, 0), |p| (p.samples.len() / 2, heard));
                    let frac = if frames > 0 { (pos as i64 * 1000 / frames as i64) as i32 } else { 0 };
                    if let Some(p) = &self.pcm {
                        let n = p.peaks.len() as i32;
                        let bw = bar.w / n.max(1);
                        let bw = bw.max(1);
                        for (k, &pk) in p.peaks.iter().enumerate() {
                            let x = bar.x + k as i32 * bar.w / n;
                            let hh = (pk as i32 * bar.h / 1000).max(2);
                            let played = (k as i32 * 1000 / n) < frac;
                            c.fill(Rect::new(x, bar.y + (bar.h - hh) / 2, bw.max(2) - 1, hh), if played { accent } else { theme::TRACK });
                        }
                    } else {
                        c.round(Rect::new(bar.x, bar.y + bar.h / 2 - 2, bar.w, 4), 2, theme::TRACK);
                    }
                    if ui.pressed(bar) || (self.seeking && ui.down) {
                        self.seeking = true;
                        act = Some(2_000_000 + ((ui.mx - bar.x).clamp(0, bar.w) * 1000 / bar.w.max(1)) as u32);
                    }
                    if !ui.down {
                        self.seeking = false;
                    }
                    if ui.hovered(bar) {
                        ui.hover_hand = true;
                    }
                    let cur_s = (pos / 48_000) as u64;
                    let tot_s = (frames / 48_000) as u64;
                    c.text(&mmss(cur_s), bar.x, bar.y + bar.h + 6, 12, false, theme::DIM);
                    let tt = format!("-{}", mmss(tot_s.saturating_sub(cur_s)));
                    let tw = gui::text_width(&tt, 12, false);
                    c.text(&tt, bar.x + bar.w - tw, bar.y + bar.h + 6, 12, false, theme::DIM);
                    // transport
                    let cy = 430;
                    let cx = px + pw / 2;
                    for (dx, ic, id, size) in [(-80, Icon::CaretLeft, 20u32, 44), (80, Icon::CaretRight, 21, 44)] {
                        let r = Rect::new(cx + dx - size / 2, cy - size / 2, size, size);
                        if ui.hovered(r) {
                            c.round(r, size / 2, theme::HOVER);
                        }
                        c.icon(ic, r.x + 10, r.y + 10, 24, theme::INK);
                        if ui.clicked(r) {
                            act = Some(id);
                        }
                    }
                    let pr = Rect::new(cx - 32, cy - 32, 64, 64);
                    c.circle(cx, cy, 32, if ui.hovered(pr) { gui::lighten(accent, 18) } else { accent });
                    c.icon(if self.playing { Icon::Pause } else { Icon::Play }, cx - 14, cy - 14, 28, theme::WHITE);
                    if ui.clicked(pr) {
                        act = Some(22);
                    }
                    // repeat / shuffle
                    let rl = match self.repeat {
                        Repeat::Off => "Repeat off",
                        Repeat::All => "Repeat all",
                        Repeat::One => "Repeat one",
                    };
                    for (k, (label, on, id)) in [(rl, self.repeat != Repeat::Off, 23u32), (if self.shuffle { "Shuffle on" } else { "Shuffle off" }, self.shuffle, 24)].iter().enumerate() {
                        let tw = gui::text_width(label, 12, true) + 24;
                        let r = Rect::new(if k == 0 { cx - 30 - tw } else { cx + 30 }, cy + 52, tw, 26);
                        c.round(r, 13, if *on { gui::blend(theme::BG, accent, 60) } else if ui.hovered(r) { theme::HOVER } else { theme::CARD });
                        c.stroke(r, 13, if *on { accent } else { theme::BORDER });
                        c.text_centered(label, r, 12, true, if *on { accent } else { theme::SUBINK });
                        if ui.clicked(r) {
                            act = Some(*id);
                        }
                    }
                    let vol = audio::info().volume;
                    let vt = format!("Volume {vol}%  (Control Center)");
                    c.text_centered(&vt, Rect::new(px, h - 30, pw, 18), 12, false, theme::DIM);
                }
                Tab::Record => {
                    let mic = audio::can_record();
                    c.text_centered(if self.recording { "Recording" } else { "Voice recorder" }, Rect::new(px, 40, pw, 26), 22, true, theme::INK);
                    let sub = if !mic {
                        String::from("No microphone found")
                    } else if self.recording {
                        let s = (now - self.rec_started) / 1000;
                        format!("{} of {}", mmss(s), mmss(MAX_REC_S))
                    } else {
                        String::from("Saved to home/Music as WAV")
                    };
                    c.text_centered(&sub, Rect::new(px, 72, pw, 20), 13, false, if self.recording { rgb(255, 69, 58) } else { theme::DIM });
                    // live waveform
                    let wave = Rect::new(px, 120, pw, 180);
                    c.round(wave, 14, theme::CARD);
                    c.stroke(wave, 14, theme::BORDER);
                    c.fill(Rect::new(wave.x + 12, wave.y + wave.h / 2, wave.w - 24, 1), theme::BORDER);
                    let bars = ((wave.w - 24) / 4) as usize;
                    let start = self.meter.len().saturating_sub(bars);
                    for (k, &lv) in self.meter[start..].iter().enumerate() {
                        let hh = (lv as i32 * (wave.h - 30) / 1000).max(2);
                        let x = wave.x + 12 + k as i32 * 4;
                        c.round(Rect::new(x, wave.y + (wave.h - hh) / 2, 3, hh), 1, accent);
                    }
                    // level meter
                    let m = Rect::new(px, 318, pw, 10);
                    c.round(m, 5, theme::TRACK);
                    let lw = (m.w * self.level as i32 / 1000).max(if self.recording { 6 } else { 0 });
                    let lcol: Rgb = if self.level > 900 { rgb(255, 69, 58) } else if self.level > 650 { rgb(255, 159, 10) } else { theme::GREEN };
                    if lw > 0 {
                        c.round(Rect::new(m.x, m.y, lw, m.h), 5, lcol);
                    }
                    // record button
                    let (cx, cy) = (px + pw / 2, 410);
                    let r = Rect::new(cx - 40, cy - 40, 80, 80);
                    c.circle(cx, cy, 40, theme::CARD);
                    c.ring(cx, cy, 40, theme::BORDER);
                    if self.recording {
                        c.round(Rect::new(cx - 16, cy - 16, 32, 32), 6, rgb(255, 69, 58));
                    } else {
                        c.circle(cx, cy, 30, if mic { rgb(255, 69, 58) } else { theme::TRACK });
                    }
                    if mic && ui.clicked(r) {
                        act = Some(30);
                    }
                    c.text_centered(if self.recording { "Stop and save" } else { "Record (R)" }, Rect::new(px, cy + 50, pw, 20), 13, false, theme::SUBINK);
                }
            }
            if now - self.status_at < 3500 && !self.status.is_empty() {
                let tw = gui::text_width(&self.status, 13, false) + 28;
                let r = Rect::new(px + (pw - tw) / 2, h - 62, tw, 30);
                c.round(r, 15, theme::INK);
                c.text_centered(&self.status, r, 13, false, theme::WHITE);
            }
            menu_pick = self.menu.draw(&mut c, ui, accent);
            hand = ui.hover_hand;
            ui.end_frame();
        }
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.present();
        if let Some(id) = menu_pick {
            match id {
                1 => act = self.cur.map(|i| 1000 + i as u32),
                2 => {
                    if let Some(i) = self.cur {
                        self.delete(i);
                    }
                }
                3 => act = Some(3),
                4 => act = Some(11),
                _ => {}
            }
        }
        match act {
            Some(3) => self.reload(),
            Some(10) => self.tab = Tab::Library,
            Some(11) => self.tab = Tab::Record,
            Some(20) => self.next(-1),
            Some(21) => self.next(1),
            Some(22) => self.toggle(),
            Some(23) => {
                self.repeat = match self.repeat {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                }
            }
            Some(24) => self.shuffle = !self.shuffle,
            Some(30) => self.record_toggle(),
            Some(a) if a >= 2_000_000 => self.seek((a - 2_000_000) as i32),
            Some(a) if a >= 1000 => {
                let i = (a - 1000) as usize;
                if self.cur == Some(i) && self.pcm.is_some() {
                    self.toggle();
                } else {
                    self.play(i);
                }
            }
            _ => {}
        }
    }
}

