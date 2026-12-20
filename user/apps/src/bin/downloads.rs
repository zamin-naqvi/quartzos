//! Downloads: a download manager.
//!
//!   downloads [link]
//!
//! Type or drop in a web address (http:// or https://, QuartzOS's own TLS 1.3)
//! and it is saved to home/Downloads with live progress, speed and time
//! left. Several downloads run at once; each can be cancelled, retried,
//! opened in the right app or shown in Files. The list is kept in
//! home/.config/downloads.list.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};

use libquartz::abi::win;
use libquartz::gui::{self, rgb, theme, Event, Icon, Rect, Rgb, Ui, Window};
use libquartz::prelude::*;
use libquartz::sync::Mutex;
use libquartz::{fs, net};

libquartz::entry!(main);

const LIST: &str = "home/.config/downloads.list";
const DIR: &str = "home/Downloads";

#[derive(Clone, PartialEq)]
enum State {
    Running,
    Done,
    Failed(String),
    Cancelled,
}

struct Job {
    url: String,
    name: String,
    path: String,
    got: usize,
    total: Option<usize>,
    state: State,
    started: u64,
    /// (time, bytes) samples for the speed
    marks: Vec<(u64, usize)>,
    cancel: Arc<AtomicBool>,
}

type Jobs = Arc<Mutex<Vec<Job>>>;

fn name_from(url: &str) -> String {
    let path = net::parse_url(url).map(|u| u.path).unwrap_or_default();
    let last = path.split('?').next().unwrap_or("").rsplit('/').next().unwrap_or("");
    let last = if last.is_empty() { "index.html" } else { last };
    let clean: String = last.chars().map(|c| if c.is_ascii_alphanumeric() || ".-_ ()".contains(c) { c } else { '_' }).collect();
    if clean.len() > 80 {
        String::from(&clean[clean.len() - 80..])
    } else {
        clean
    }
}

/// A free file name in home/Downloads ("name (2).ext" if taken).
fn free_path(name: &str) -> String {
    let p = format!("{DIR}/{name}");
    if fs::size(&p).is_err() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((a, b)) => (a, format!(".{b}")),
        None => (name, String::new()),
    };
    for k in 2..1000 {
        let p = format!("{DIR}/{stem} ({k}){ext}");
        if fs::size(&p).is_err() {
            return p;
        }
    }
    p
}

fn start(jobs: &Jobs, url: String) {
    let url = if url.contains("://") { url } else { format!("https://{url}") };
    let _ = fs::mkdir(DIR);
    let name = name_from(&url);
    let cancel = Arc::new(AtomicBool::new(false));
    let idx = {
        let mut j = jobs.lock();
        j.insert(0, Job { url: url.clone(), name: name.clone(), path: String::new(), got: 0, total: None, state: State::Running, started: process::clock_ms(), marks: Vec::new(), cancel: cancel.clone() });
        0
    };
    let _ = idx;
    let jobs2 = jobs.clone();
    let c2 = cancel.clone();
    let r = libquartz::thread::spawn(move || {
        let find = |j: &mut Vec<Job>| j.iter().position(|x| Arc::ptr_eq(&x.cancel, &c2));
        let res = net::fetch(&url, |got, total| {
            let mut j = jobs2.lock();
            if let Some(i) = find(&mut j) {
                let job = &mut j[i];
                job.got = got;
                job.total = total;
                let now = process::clock_ms();
                if job.marks.last().is_none_or(|m| now - m.0 >= 250) {
                    job.marks.push((now, got));
                    if job.marks.len() > 12 {
                        job.marks.remove(0);
                    }
                }
            }
            !c2.load(Ordering::Relaxed)
        });
        let outcome = match res {
            Ok((status, _, body)) if status < 400 => {
                let mut nm = name.clone();
                if !nm.contains('.') && body.starts_with(b"<") {
                    nm.push_str(".html");
                }
                let path = free_path(&nm);
                match fs::write(&path, &body) {
                    Ok(()) => (State::Done, path, body.len()),
                    Err(e) => (State::Failed(format!("could not save ({})", e.name())), String::new(), body.len()),
                }
            }
            Ok((status, _, body)) => (State::Failed(format!("the server answered {status}")), String::new(), body.len()),
            Err(e) if c2.load(Ordering::Relaxed) => {
                let _ = e;
                (State::Cancelled, String::new(), 0)
            }
            Err(e) => (State::Failed(e), String::new(), 0),
        };
        let mut j = jobs2.lock();
        if let Some(i) = find(&mut j) {
            let job = &mut j[i];
            job.state = outcome.0;
            job.path = outcome.1;
            if outcome.2 > 0 {
                job.got = outcome.2;
                job.total = Some(outcome.2);
            }
        }
        drop(j);
        save(&jobs2);
    });
    if r.is_err() {
        if let Some(j) = jobs.lock().first_mut() {
            j.state = State::Failed(String::from("could not start a worker"));
        }
    }
}

fn save(jobs: &Jobs) {
    let j = jobs.lock();
    let mut s = String::new();
    for job in j.iter().take(200) {
        let st = match &job.state {
            State::Done => "done",
            State::Failed(_) => "failed",
            State::Cancelled => "cancelled",
            State::Running => continue,
        };
        s.push_str(&format!("{st}\t{}\t{}\t{}\t{}\n", job.url, job.name, job.path, job.got));
    }
    drop(j);
    let _ = fs::write(LIST, s.as_bytes());
}

fn load() -> Vec<Job> {
    let Ok(d) = fs::read(LIST) else { return Vec::new() };
    String::from_utf8_lossy(&d)
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() < 5 {
                return None;
            }
            let got = f[4].parse().unwrap_or(0);
            let state = match f[0] {
                "done" if fs::size(f[3]).is_ok() => State::Done,
                "done" => State::Failed(String::from("the file was deleted")),
                "cancelled" => State::Cancelled,
                _ => State::Failed(String::from("did not finish")),
            };
            Some(Job { url: f[1].into(), name: f[2].into(), path: f[3].into(), got, total: Some(got), state, started: 0, marks: Vec::new(), cancel: Arc::new(AtomicBool::new(false)) })
        })
        .collect()
}

fn fmt_size(n: usize) -> String {
    if n >= 1 << 30 {
        format!("{:.2} GB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1024 {
        format!("{} KB", n / 1024)
    } else {
        format!("{n} B")
    }
}

fn kind(name: &str) -> (Icon, Rgb, &'static str) {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" | "flv" | "wmv" | "mpg" | "mpeg" | "ts" | "3gp" | "ogv" => (Icon::Play, rgb(255, 69, 58), "videos"),
        "jpg" | "jpeg" | "bmp" | "png" | "gif" | "webp" => (Icon::Image, rgb(52, 199, 89), "photos"),
        "wav" | "mp3" | "flac" | "ogg" | "m4a" | "opus" | "aac" => (Icon::MusicNotes, rgb(255, 45, 85), "music"),
        "txt" | "md" | "json" | "csv" | "html" | "htm" | "xml" => (Icon::FileText, rgb(10, 132, 255), "notes"),
        "zip" | "tar" | "gz" | "xz" | "7z" => (Icon::Archive, rgb(142, 142, 147), ""),
        _ => (Icon::File, rgb(120, 124, 134), ""),
    }
}

enum Act {
    Start(String),
    Cancel(usize),
    Retry(usize),
    Remove(usize),
    Open(usize),
    Show,
    ClearDone,
}

fn main(args: Args) -> i32 {
    let mut win = match Window::open("Downloads", 760, 560) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("downloads: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(560, 400);
    let jobs: Jobs = Arc::new(Mutex::new(load()));
    let mut ui = Ui::default();
    let mut field = String::new();
    let mut focused = true;
    let mut scroll = 0i32;
    let mut message: Option<(String, u64)> = None;
    if let Some(u) = args.get(1) {
        start(&jobs, String::from(u));
    }
    loop {
        let busy = jobs.lock().iter().any(|j| j.state == State::Running);
        let ev = match win.wait(Some(if busy { 120 } else { 600 })) {
            Ok(e) => e,
            Err(_) => break,
        };
        let mut key = None;
        match ev {
            Event::CloseRequested => {
                save(&jobs);
                win.close();
                return 0;
            }
            Event::Key(k) => key = Some(if k == b'\r' { b'\n' } else { k }),
            Event::Wheel(d) => scroll = (scroll + d * 48).max(0),
            Event::Tick | Event::Settings(_) | Event::Arrow(_) | Event::Resized { .. } => {}
            e => ui.event(&e),
        }
        if key.is_some() {
            focused = true;
        }
        let accent = win.settings.accent;
        let (w, h) = (win.w, win.h);
        let now = process::clock_ms();
        let mut acts = Vec::new();
        {
            let mut c = win.canvas();
            c.fill(Rect::new(0, 0, w, h), theme::BG);
            c.text("Downloads", 28, 22, 26, true, theme::INK);
            let (n_run, n_done) = {
                let j = jobs.lock();
                (j.iter().filter(|x| x.state == State::Running).count(), j.iter().filter(|x| x.state == State::Done).count())
            };
            let sub = match (n_run, n_done) {
                (0, 0) => String::from("Save anything from the web to your Downloads folder"),
                (0, d) => format!("{d} finished"),
                (r, d) => format!("{r} downloading \u{00b7} {d} finished"),
            };
            c.text(&sub, 30, 58, 13, false, theme::DIM);
            // address field and button
            let fr = Rect::new(28, 88, w - 56 - 128, 40);
            let enter = ui.text_field(&mut c, fr, &mut field, &mut focused, key, accent, now);
            if field.is_empty() {
                c.text("Paste or type a link, e.g. https://example.com/file.mp4", fr.x + 12, fr.y + 11, 14, false, theme::DIM);
            }
            let br = Rect::new(w - 28 - 116, 88, 116, 40);
            let hov = ui.hovered(br);
            c.round(br, 10, if hov { gui::blend(accent, rgb(0, 0, 0), 120) } else { accent });
            c.icon(Icon::Download, br.x + 14, br.y + 11, 18, theme::WHITE);
            c.text("Download", br.x + 38, br.y + 11, 14, true, theme::WHITE);
            if (ui.clicked(br) || enter) && !field.trim().is_empty() {
                acts.push(Act::Start(String::from(field.trim())));
                field.clear();
            }
            // list
            let top = 150;
            let j = jobs.lock();
            if j.is_empty() {
                let cy = top + (h - top) / 2 - 40;
                c.circle(w / 2, cy, 40, theme::HOVER);
                c.icon(Icon::Download, w / 2 - 18, cy - 18, 36, theme::DIM);
                c.text_centered("No downloads yet", Rect::new(0, cy + 54, w, 22), 16, true, theme::INK);
                c.text_centered("Videos open in Videos, pictures in Photos, songs in Music", Rect::new(0, cy + 80, w, 20), 13, false, theme::DIM);
            } else {
                let row_h = 76;
                c.clip = Rect::new(0, top, w, h - top);
                // header actions
                if n_done > 0 {
                    let cr = Rect::new(w - 28 - 120, top - 4 - 0, 120, 24);
                    let _ = cr;
                }
                for (i, job) in j.iter().enumerate() {
                    let r = Rect::new(28, top + i as i32 * (row_h + 10) - scroll, w - 56, row_h);
                    if r.y > h || r.y + r.h < top {
                        continue;
                    }
                    c.round(r, 14, theme::CARD);
                    c.stroke(r, 14, theme::BORDER);
                    let (icon, col, _) = kind(&job.name);
                    let tile = Rect::new(r.x + 14, r.y + 14, 48, 48);
                    c.round(tile, 12, gui::blend(col, theme::WHITE, 820));
                    c.icon(icon, tile.x + 12, tile.y + 12, 24, col);
                    let tx = tile.x + tile.w + 14;
                    let room = r.w - (tx - r.x) - 150;
                    c.text(&gui::ellipsize(&job.name, 14, true, room), tx, r.y + 14, 14, true, theme::INK);
                    let status = match &job.state {
                        State::Running => {
                            let speed = match (job.marks.first(), job.marks.last()) {
                                (Some(a), Some(b)) if b.0 > a.0 => (b.1 - a.1) as f64 * 1000.0 / (b.0 - a.0) as f64,
                                _ => 0.0,
                            };
                            let left = match job.total {
                                Some(t) if speed > 1.0 && t > job.got => {
                                    let s = ((t - job.got) as f64 / speed) as u64;
                                    if s >= 60 { format!(" \u{00b7} {} min {} s left", s / 60, s % 60) } else { format!(" \u{00b7} {s} s left") }
                                }
                                _ => String::new(),
                            };
                            let of = job.total.map(|t| format!(" of {}", fmt_size(t))).unwrap_or_default();
                            let sp = if speed > 0.0 { format!(" \u{00b7} {}/s", fmt_size(speed as usize)) } else { String::from(" \u{00b7} connecting") };
                            format!("{}{of}{sp}{left}", fmt_size(job.got))
                        }
                        State::Done => format!("{} \u{00b7} in Downloads", fmt_size(job.got)),
                        State::Failed(e) => format!("Failed: {e}"),
                        State::Cancelled => String::from("Cancelled"),
                    };
                    let scol = match job.state {
                        State::Failed(_) => rgb(214, 64, 52),
                        _ => theme::DIM,
                    };
                    c.text(&gui::ellipsize(&status, 12, false, room), tx, r.y + 36, 12, false, scol);
                    // progress bar
                    if job.state == State::Running {
                        let bar = Rect::new(tx, r.y + 58, room.max(40), 5);
                        c.round(bar, 3, theme::TRACK);
                        match job.total {
                            Some(t) if t > 0 => {
                                let fw = (bar.w as u64 * job.got.min(t) as u64 / t as u64) as i32;
                                if fw > 0 {
                                    c.round(Rect::new(bar.x, bar.y, fw.max(5), 5), 3, accent);
                                }
                            }
                            _ => {
                                // unknown size: a moving segment
                                let seg = bar.w / 4;
                                let x = ((now / 6) as i32 % (bar.w + seg)) - seg;
                                let (a, b) = (x.max(0), (x + seg).min(bar.w));
                                if b > a {
                                    c.round(Rect::new(bar.x + a, bar.y, b - a, 5), 3, accent);
                                }
                            }
                        }
                    }
                    // buttons at the right
                    let mut bx = r.x + r.w - 14;
                    let mut btn = |c: &mut gui::Canvas, ui: &mut Ui, icon: Icon, tip_primary: bool| -> bool {
                        let b = Rect::new(bx - 34, r.y + (r.h - 34) / 2, 34, 34);
                        bx -= 40;
                        let hov = ui.hovered(b);
                        if tip_primary {
                            c.round(b, 17, if hov { gui::blend(accent, rgb(0, 0, 0), 120) } else { accent });
                            c.icon(icon, b.x + 8, b.y + 8, 18, theme::WHITE);
                        } else {
                            c.round(b, 17, if hov { theme::PRESS } else { theme::HOVER });
                            c.icon(icon, b.x + 8, b.y + 8, 18, theme::SUBINK);
                        }
                        ui.clicked(b)
                    };
                    match job.state {
                        State::Running => {
                            if btn(&mut c, &mut ui, Icon::X, false) {
                                acts.push(Act::Cancel(i));
                            }
                        }
                        State::Done => {
                            if btn(&mut c, &mut ui, Icon::Trash, false) {
                                acts.push(Act::Remove(i));
                            }
                            if btn(&mut c, &mut ui, Icon::Folder, false) {
                                acts.push(Act::Show);
                            }
                            if btn(&mut c, &mut ui, Icon::Play, true) {
                                acts.push(Act::Open(i));
                            }
                        }
                        _ => {
                            if btn(&mut c, &mut ui, Icon::Trash, false) {
                                acts.push(Act::Remove(i));
                            }
                            if btn(&mut c, &mut ui, Icon::Refresh, true) {
                                acts.push(Act::Retry(i));
                            }
                        }
                    }
                }
                c.clip = Rect::new(0, 0, w, h);
                if n_done > 1 {
                    let cr = Rect::new(w - 28 - 132, 58, 132, 20);
                    let t = "Clear finished";
                    let tw = gui::text_width(t, 12, true);
                    c.text(t, cr.x + cr.w - tw, cr.y + 2, 12, true, accent);
                    if ui.clicked(cr) {
                        acts.push(Act::ClearDone);
                    }
                }
            }
            drop(j);
            if let Some((m, t)) = &message {
                if now - t < 3000 {
                    let mw = gui::text_width(m, 13, false) + 32;
                    let mr = Rect::new((w - mw) / 2, h - 52, mw, 34);
                    c.shadow(mr, 17);
                    c.round(mr, 17, rgb(40, 40, 46));
                    c.text_centered(m, mr, 13, false, theme::WHITE);
                }
            }
        }
        let hand = ui.hover_hand;
        ui.end_frame();
        win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        win.present();
        for a in acts {
            match a {
                Act::Start(u) => start(&jobs, u),
                Act::Cancel(i) => {
                    if let Some(j) = jobs.lock().get(i) {
                        j.cancel.store(true, Ordering::Relaxed);
                    }
                }
                Act::Retry(i) => {
                    let u = jobs.lock().get(i).map(|j| j.url.clone());
                    if let Some(u) = u {
                        jobs.lock().remove(i);
                        start(&jobs, u);
                    }
                }
                Act::Remove(i) => {
                    if i < jobs.lock().len() {
                        jobs.lock().remove(i);
                    }
                    save(&jobs);
                }
                Act::ClearDone => {
                    jobs.lock().retain(|j| j.state != State::Done);
                    save(&jobs);
                }
                Act::Show => {
                    let _ = process::spawn("bin/files", &[DIR], None);
                }
                Act::Open(i) => {
                    let (path, name) = match jobs.lock().get(i) {
                        Some(j) => (j.path.clone(), j.name.clone()),
                        None => continue,
                    };
                    let app = kind(&name).2;
                    let r = if app.is_empty() { process::spawn("bin/files", &[DIR], None) } else { process::spawn(&format!("bin/{app}"), &[path.as_str()], None) };
                    if r.is_err() {
                        message = Some((String::from("No app opens this kind of file yet"), now));
                    }
                }
            }
        }
    }
    0
}
