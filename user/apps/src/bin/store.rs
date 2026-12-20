//! App Store: find, add and remove QuartzOS apps.
//!
//! Every app here ships with QuartzOS; "Get" puts it in the dock and the
//! app library, "Remove" takes it out (the desktop's `S_APPS_REMOVED`
//! setting, kept with your other preferences). System apps (Terminal,
//! Files, Settings, About, the App Store) can't be removed. Downloading new
//! apps from the internet comes with networking.

#![no_std]
#![no_main]

extern crate alloc;

use libquartz::abi::win;
use libquartz::fs;
use libquartz::gui::{self, rgb, theme, Canvas, Event, Icon, Rect, Rgb, Tween, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const W: i32 = 960;
const H: i32 = 640;
const SIDE: i32 = 210;
const BG: Rgb = rgb(247, 247, 249);

struct AppInfo {
    id: u32,
    name: &'static str,
    bin: &'static str,
    cat: &'static str,
    tagline: &'static str,
    about: &'static str,
    features: [&'static str; 3],
    icon: Icon,
    c1: Rgb,
    c2: Rgb,
}

const CATALOG: [AppInfo; 17] = [
    AppInfo { id: 17, name: "Chrome", bin: "bin/chrome", cat: "Utilities", tagline: "Google Chrome on QuartzOS", about: "The real Google Chrome engine (through the Linux layer) in a QuartzOS window: browse, sign in, download.", features: ["Chrome's engine", "Downloads to Downloads", "Address bar search"], icon: Icon::Globe, c1: rgb(66, 133, 244), c2: rgb(15, 157, 88) },
    AppInfo { id: 15, name: "Videos", bin: "bin/videos", cat: "Create", tagline: "Every video, beautifully", about: "Plays MP4, MKV, WebM, AVI, MOV and more (H.264, H.265, VP9, AV1) from Downloads, Movies and Videos.", features: ["All common formats", "Seek and resize", "Sound in sync"], icon: Icon::Play, c1: rgb(40, 40, 46), c2: rgb(255, 69, 58) },
    AppInfo { id: 16, name: "Downloads", bin: "bin/downloads", cat: "Utilities", tagline: "Save anything from the web", about: "A download manager: HTTP and HTTPS, several at once, progress, speed and time left.", features: ["HTTPS", "Parallel downloads", "Open in the right app"], icon: Icon::Download, c1: rgb(48, 199, 136), c2: rgb(24, 156, 186) },
    AppInfo { id: 11, name: "Photos", bin: "bin/photos", cat: "Create", tagline: "Your pictures, beautifully", about: "Browse the pictures in home/ and the wallpapers, open them full screen, rotate and edit.", features: ["Grid and full-screen views", "Edit and save copies", "JPEG and BMP"], icon: Icon::Image, c1: rgb(255, 149, 10), c2: rgb(255, 69, 120) },
    AppInfo { id: 10, name: "Camera", bin: "bin/camera", cat: "Create", tagline: "Photos from your webcam", about: "Take pictures with a USB webcam, with live filters. Pictures go to home/Pictures.", features: ["Live preview", "Filters", "Saves JPEG"], icon: Icon::Camera, c1: rgb(90, 96, 110), c2: rgb(40, 44, 54) },
    AppInfo { id: 9, name: "Paint", bin: "bin/paint", cat: "Create", tagline: "Sketch, fill and shape", about: "Brush, eraser, lines, rectangles, ellipses and fill, with undo. Saves BMP pictures.", features: ["Six tools", "Twelve colours", "Undo"], icon: Icon::Brush, c1: rgb(175, 82, 222), c2: rgb(255, 55, 95) },
    AppInfo { id: 12, name: "Music", bin: "bin/music", cat: "Create", tagline: "Play and record", about: "Play WAV files from home/ and record new ones with the microphone.", features: ["Playback queue", "Recording", "WAV files"], icon: Icon::MusicNotes, c1: rgb(255, 45, 85), c2: rgb(255, 110, 70) },
    AppInfo { id: 7, name: "Notes", bin: "bin/notes", cat: "Work", tagline: "Write it down", about: "Notes with checklists, bold and italic, pins and search, saved in home/Documents.", features: ["Checklists", "Pinned notes", "Search"], icon: Icon::Note, c1: rgb(255, 204, 0), c2: rgb(255, 149, 10) },
    AppInfo { id: 8, name: "Calendar", bin: "bin/calendar", cat: "Work", tagline: "Days, weeks and plans", about: "Month and week views, events that repeat, and the next events on the desktop widget.", features: ["Repeating events", "Month and week views", "Desktop widget"], icon: Icon::Calendar, c1: rgb(255, 69, 58), c2: rgb(255, 120, 90) },
    AppInfo { id: 5, name: "Calculator", bin: "bin/calculator", cat: "Work", tagline: "Quick sums and more", about: "A calculator with history and scientific functions.", features: ["History", "Scientific mode", "Keyboard input"], icon: Icon::Calculator, c1: rgb(255, 149, 10), c2: rgb(255, 94, 58) },
    AppInfo { id: 6, name: "Clock", bin: "bin/clock", cat: "Work", tagline: "Time, alarms, timers", about: "World clock, alarms, a stopwatch and timers.", features: ["Alarms", "Stopwatch with laps", "Timers"], icon: Icon::Clock, c1: rgb(44, 44, 52), c2: rgb(90, 92, 104) },
    AppInfo { id: 2, name: "Task Manager", bin: "bin/monitor", cat: "Utilities", tagline: "What your computer is doing", about: "Processes, CPU load per core, memory, disks and the hardware inside.", features: ["Per-core graphs", "End tasks", "Hardware details"], icon: Icon::Pulse, c1: rgb(48, 199, 136), c2: rgb(24, 156, 186) },
    AppInfo { id: 0, name: "Terminal", bin: "", cat: "Utilities", tagline: "The command line", about: "The QuartzOS shell: files, processes, disks, and `fetch` for a quick look at this computer.", features: ["History", "Background jobs", "fetch, disks, install"], icon: Icon::App, c1: rgb(30, 32, 40), c2: rgb(60, 64, 78) },
    AppInfo { id: 1, name: "Files", bin: "bin/files", cat: "Utilities", tagline: "Everything in home/", about: "Tabs, split view, previews, search, and drag and drop.", features: ["Tabs and split view", "Drag and drop", "Previews"], icon: Icon::Folder, c1: rgb(10, 132, 255), c2: rgb(90, 200, 250) },
    AppInfo { id: 3, name: "Settings", bin: "bin/settings", cat: "Utilities", tagline: "Make it yours", about: "Wallpaper, accent colour, glass, the dock, sound, display, keyboard and more.", features: ["Wallpapers", "Dock and top bar", "Accessibility"], icon: Icon::Gear, c1: rgb(142, 142, 147), c2: rgb(99, 99, 102) },
    AppInfo { id: 4, name: "About", bin: "", cat: "Utilities", tagline: "This computer", about: "The processor, memory, graphics, disks and firmware of this computer.", features: ["Hardware summary", "Storage", "Uptime"], icon: Icon::Info, c1: rgb(108, 116, 130), c2: rgb(70, 76, 90) },
    AppInfo { id: 14, name: "App Store", bin: "bin/store", cat: "Utilities", tagline: "Get more from QuartzOS", about: "Add and remove apps.", features: ["Add apps", "Remove apps", "See what's installed"], icon: Icon::Grid, c1: rgb(24, 122, 250), c2: rgb(90, 160, 255) },
];

const SYSTEM: u32 = 1 << 0 | 1 << 1 | 1 << 3 | 1 << 4 | 1 << 13 | 1 << 14;

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Discover,
    Cat(&'static str),
    Installed,
    Detail(usize),
}

struct App {
    win: Window,
    st: St,
}

struct St {
    /// copy of the desktop's removed-apps setting for this frame
    removed: u32,
    ui: Ui,
    view: View,
    back: View,
    scroll: i32,
    page_in: Tween,
    /// (catalog index, start ms) of an install/removal animation
    busy: Option<(usize, u64, bool)>,
}

fn main(_args: Args) -> i32 {
    let win = match Window::open("App Store", W as u32, H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("store: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(760, 500);
    let removed = win.settings.apps_removed;
    let mut app = App { win, st: St { removed, ui: Ui::default(), view: View::Discover, back: View::Discover, scroll: 0, page_in: Tween::new(1000), busy: None } };
    app.run()
}

fn installed(removed: u32, a: &AppInfo) -> bool {
    removed & (1 << a.id) == 0
}

/// A gradient app tile with the app's symbol.
fn tile(c: &mut Canvas, r: Rect, a: &AppInfo) {
    let rad = r.w * 23 / 100;
    for k in 0..r.h {
        let col = gui::blend(a.c1, a.c2, k * 1000 / r.h.max(1));
        let row = Rect::new(r.x, r.y + k, r.w, 1);
        let saved = c.clip;
        c.clip = row;
        c.round(r, rad, col);
        c.clip = saved;
    }
    let ic = r.w * 56 / 100;
    c.icon(a.icon, r.x + (r.w - ic) / 2, r.y + (r.h - ic) / 2, ic, theme::WHITE);
}

fn bin_size(a: &AppInfo) -> String {
    if a.bin.is_empty() {
        return String::from("Built into the desktop");
    }
    match fs::size(a.bin) {
        Ok(n) => format!("{:.1} MB", n as f32 / (1024.0 * 1024.0)),
        Err(_) => String::from("Unknown size"),
    }
}

impl App {
    fn run(&mut self) -> i32 {
        loop {
            let moving = self.st.page_in.moving() || self.st.busy.is_some();
            let ev = match self.win.wait(Some(if moving { 16 } else { 1000 })) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Wheel(d) => self.st.scroll = (self.st.scroll + d * 48).max(0),
                Event::Key(0x1b) | Event::Key(0x08) => {
                    if matches!(self.st.view, View::Detail(_)) {
                        let b = self.st.back;
                        self.st.go(b);
                    }
                }
                Event::Tick | Event::Settings(_) | Event::Resized { .. } | Event::Arrow(_) | Event::Key(_) => {}
                e => self.st.ui.event(&e),
            }
            self.st.page_in.step();
            self.finish_busy();
            self.frame();
        }
    }

}

impl St {
    fn go(&mut self, v: View) {
        if !matches!(v, View::Detail(_)) {
            self.back = v;
        }
        self.view = v;
        self.scroll = 0;
        self.page_in.jump(0);
        self.page_in.to(1000);
    }


}

impl App {

    /// Get or remove after the short animation.
    fn finish_busy(&mut self) {
        let Some((i, t0, add)) = self.st.busy else { return };
        if process::clock_ms().saturating_sub(t0) < 650 {
            return;
        }
        self.st.busy = None;
        let bit = 1u32 << CATALOG[i].id;
        let r = self.win.settings.apps_removed;
        let new = if add { r & !bit } else { r | bit };
        self.win.set_setting(win::S_APPS_REMOVED, new);
        self.win.settings.apps_removed = new;
        let a = &CATALOG[i];
        if add {
            self.win.notify(a.name, "Added to your dock and apps");
        }
    }

}

impl St {
    fn open(&self, a: &AppInfo) {
        if !a.bin.is_empty() && a.id != 14 {
            let _ = process::spawn(a.bin, &[], None);
        }
    }

    /// The Get / Open / Remove button for app `i` at `r`. Returns nothing;
    /// starts the action.
    fn action_button(&mut self, c: &mut Canvas, r: Rect, i: usize, accent: Rgb, wide: bool) {
        let a = &CATALOG[i];
        let inst = installed(self.removed, a);
        if let Some((bi, t0, _)) = self.busy {
            if bi == i {
                // progress ring while it is added or removed
                let p = ((process::clock_ms().saturating_sub(t0)) as i32 * 1000 / 650).min(1000);
                let (cx, cy, rad) = (r.x + r.w / 2, r.y + r.h / 2, r.h / 2 - 3);
                c.ring(cx, cy, rad, theme::TRACK);
                let steps = 60 * p / 1000;
                for k in 0..steps {
                    let (dx, dy) = gui::dial(k);
                    let (ex, ey) = gui::dial(k + 1);
                    c.line16((cx * 16) + dx * rad * 16 / 10000, (cy * 16) + dy * rad * 16 / 10000, (cx * 16) + ex * rad * 16 / 10000, (cy * 16) + ey * rad * 16 / 10000, 40, accent);
                }
                return;
            }
        }
        let label = if inst { "Open" } else { "Get" };
        let hov = self.ui.hovered(r);
        c.round(r, r.h / 2, if inst { gui::blend(theme::CARD, accent, if hov { 60 } else { 35 }) } else { accent });
        c.text_centered(label, r, 13, true, if inst { accent } else { theme::WHITE });
        if self.ui.clicked(r) {
            if inst {
                self.open(a);
            } else {
                self.busy = Some((i, process::clock_ms(), true));
            }
        }
        if wide && inst && SYSTEM & (1 << a.id) == 0 {
            let rr = Rect::new(r.x + r.w + 10, r.y, 100, r.h);
            let hov = self.ui.hovered(rr);
            c.round(rr, r.h / 2, if hov { rgb(255, 235, 233) } else { rgb(244, 245, 248) });
            c.text_centered("Remove", rr, 13, true, rgb(214, 48, 40));
            if self.ui.clicked(rr) {
                self.busy = Some((i, process::clock_ms(), false));
            }
        }
    }

}

impl App {
    fn frame(&mut self) {
        let accent = self.win.accent();
        {
            let mut c = self.win.canvas();
            let (w, h) = (c.w, c.h);
            c.clear(BG);
            // sidebar
            c.fill(Rect::new(0, 0, SIDE, h), theme::SIDEBAR);
            c.fill(Rect::new(SIDE, 0, 1, h), theme::BORDER);
            c.text("App Store", 22, 22, 22, true, theme::INK);
            let items: [(&str, Icon, View); 5] = [
                ("Discover", Icon::Star, View::Discover),
                ("Create", Icon::Brush, View::Cat("Create")),
                ("Work", Icon::Note, View::Cat("Work")),
                ("Utilities", Icon::Gear, View::Cat("Utilities")),
                ("Installed", Icon::CheckCircle, View::Installed),
            ];
            let mut go = None;
            for (k, (name, ic, v)) in items.iter().enumerate() {
                let r = Rect::new(10, 70 + k as i32 * 38, SIDE - 20, 34);
                let sel = self.st.back == *v;
                if sel {
                    c.round(r, 9, gui::blend(theme::SIDEBAR, accent, 170));
                } else if self.st.ui.hovered(r) {
                    c.round_a(r, 9, 0, 12);
                }
                c.icon(*ic, r.x + 10, r.y + 8, 18, if sel { theme::WHITE } else { accent });
                c.text(name, r.x + 38, r.y + 9, 14, sel, if sel { theme::WHITE } else { theme::INK });
                if self.st.ui.clicked(r) {
                    go = Some(*v);
                }
            }
            c.text("New apps from the internet", 16, h - 58, 11, true, theme::DIM);
            c.text("arrive with networking.", 16, h - 42, 11, false, theme::DIM);
            // page
            let ox = (1000 - self.st.page_in.cur) * 24 / 1000;
            let area = Rect::new(SIDE + 32 + ox, 24 - self.st.scroll, w - SIDE - 64, h);
            let view_r = Rect::new(SIDE + 1, 0, w - SIDE - 1, h);
            c.clip = view_r;
            self.st.ui.region = Some(view_r);
            let mut detail = None;
            let content_h = match self.st.view {
                View::Discover => self.st.page_discover(&mut c, area, accent, &mut detail),
                View::Cat(cat) => self.st.page_list(&mut c, area, accent, cat, false, &mut detail),
                View::Installed => self.st.page_list(&mut c, area, accent, "", true, &mut detail),
                View::Detail(i) => self.st.page_detail(&mut c, area, accent, i),
            };
            let max = (content_h - h + 40).max(0);
            self.st.scroll = self.st.scroll.min(max);
            self.st.ui.region = None;
            c.clip = Rect::new(0, 0, w, h);
            if let Some(i) = detail {
                go = Some(View::Detail(i));
            }
            drop(c);
            if let Some(v) = go {
                self.st.go(v);
            }
        }
        let hand = self.st.ui.hover_hand;
        self.st.ui.end_frame();
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.present();
    }

}

impl St {

    /// A row card: tile, name, tagline, button. Returns the card rect.
    fn card(&mut self, c: &mut Canvas, r: Rect, i: usize, accent: Rgb, detail: &mut Option<usize>) {
        let a = &CATALOG[i];
        let hov = self.ui.hovered(r);
        c.round(r, 16, theme::CARD);
        c.stroke(r, 16, if hov { rgb(208, 212, 220) } else { theme::BORDER });
        tile(c, Rect::new(r.x + 14, r.y + 14, 56, 56), a);
        c.text(a.name, r.x + 84, r.y + 18, 15, true, theme::INK);
        c.text(&gui::ellipsize(a.tagline, 12, false, r.w - 84 - 96), r.x + 84, r.y + 40, 12, false, theme::DIM);
        let b = Rect::new(r.x + r.w - 82, r.y + 28, 68, 28);
        let over_button = self.ui.hovered(b);
        self.action_button(c, b, i, accent, false);
        if self.ui.clicked(r) && !over_button {
            *detail = Some(i);
        }
    }

    fn page_discover(&mut self, c: &mut Canvas, a: Rect, accent: Rgb, detail: &mut Option<usize>) -> i32 {
        c.text("Discover", a.x, a.y, 28, true, theme::INK);
        // featured: Photos
        let f = Rect::new(a.x, a.y + 50, a.w, 190);
        let fa = &CATALOG[0];
        for k in 0..f.h {
            let col = gui::blend(fa.c1, fa.c2, k * 1000 / f.h);
            let saved = c.clip;
            c.clip = Rect::new(f.x, f.y + k, f.w, 1);
            c.round(f, 22, col);
            c.clip = saved;
        }
        c.text("FEATURED", f.x + 28, f.y + 28, 12, true, rgb(255, 236, 220));
        c.text(fa.name, f.x + 28, f.y + 50, 28, true, theme::WHITE);
        c.text(fa.tagline, f.x + 28, f.y + 90, 16, false, rgb(255, 244, 236));
        tile(c, Rect::new(f.x + f.w - 150, f.y + 40, 110, 110), fa);
        let b = Rect::new(f.x + 28, f.y + 130, 96, 34);
        if self.ui.clicked(f) && !self.ui.hovered(b) {
            *detail = Some(0);
        }
        self.action_button(c, b, 0, theme::INK, false);
        // everything, two columns
        let mut y = f.y + f.h + 34;
        c.text("All apps", a.x, y, 18, true, theme::INK);
        y += 34;
        let cw = (a.w - 16) / 2;
        for i in 0..CATALOG.len() {
            let r = Rect::new(a.x + (i as i32 % 2) * (cw + 16), y + (i as i32 / 2) * 96, cw, 84);
            self.card(c, r, i, accent, detail);
        }
        y + ((CATALOG.len() as i32 + 1) / 2) * 96 - a.y + self.scroll
    }

    fn page_list(&mut self, c: &mut Canvas, a: Rect, accent: Rgb, cat: &str, only_installed: bool, detail: &mut Option<usize>) -> i32 {
        let removed = self.removed;
        let title = if only_installed { "Installed" } else { cat };
        c.text(title, a.x, a.y, 28, true, theme::INK);
        let list: Vec<usize> = (0..CATALOG.len()).filter(|&i| if only_installed { installed(removed, &CATALOG[i]) } else { CATALOG[i].cat == cat }).collect();
        let mut y = a.y + 56;
        if only_installed {
            let n = list.len();
            c.text(&format!("{n} apps in your dock and app library"), a.x, a.y + 40, 13, false, theme::DIM);
            y += 16;
        }
        let cw = (a.w - 16) / 2;
        for (k, &i) in list.iter().enumerate() {
            let r = Rect::new(a.x + (k as i32 % 2) * (cw + 16), y + (k as i32 / 2) * 96, cw, 84);
            self.card(c, r, i, accent, detail);
        }
        y + ((list.len() as i32 + 1) / 2) * 96 - a.y + self.scroll
    }

    fn page_detail(&mut self, c: &mut Canvas, a: Rect, accent: Rgb, i: usize) -> i32 {
        let back = Rect::new(a.x - 6, a.y - 4, 90, 28);
        c.icon(Icon::CaretLeft, back.x + 4, back.y + 6, 16, accent);
        c.text("Back", back.x + 24, back.y + 6, 14, false, accent);
        if self.ui.clicked(back) {
            let b = self.back;
            self.view = b;
            return 0;
        }
        let app = &CATALOG[i];
        let y = a.y + 40;
        tile(c, Rect::new(a.x, y, 120, 120), app);
        c.text(app.name, a.x + 144, y + 10, 28, true, theme::INK);
        c.text(app.tagline, a.x + 144, y + 50, 15, false, theme::SUBINK);
        self.action_button(c, Rect::new(a.x + 144, y + 82, 96, 32), i, accent, true);
        // facts row
        let fy = y + 150;
        c.fill(Rect::new(a.x, fy, a.w, 1), theme::BORDER);
        let facts = [("Category", String::from(app.cat)), ("Size", bin_size(app)), ("Made by", String::from("QuartzOS")), ("Price", String::from("Free"))];
        let fw = a.w / 4;
        for (k, (t, v)) in facts.iter().enumerate() {
            let x = a.x + k as i32 * fw;
            c.text(t, x, fy + 14, 11, true, theme::DIM);
            c.text(&gui::ellipsize(v, 14, true, fw - 10), x, fy + 32, 14, true, theme::INK);
        }
        c.fill(Rect::new(a.x, fy + 62, a.w, 1), theme::BORDER);
        // about + features
        let mut ty = fy + 84;
        c.text("About", a.x, ty, 18, true, theme::INK);
        ty += 30;
        // wrap the description
        let mut line = String::new();
        for word in app.about.split(' ') {
            let cand = if line.is_empty() { String::from(word) } else { format!("{line} {word}") };
            if gui::text_width(&cand, 14, false) > a.w - 20 {
                c.text(&line, a.x, ty, 14, false, theme::SUBINK);
                ty += 22;
                line = String::from(word);
            } else {
                line = cand;
            }
        }
        if !line.is_empty() {
            c.text(&line, a.x, ty, 14, false, theme::SUBINK);
            ty += 22;
        }
        ty += 18;
        c.text("Highlights", a.x, ty, 18, true, theme::INK);
        ty += 32;
        for f in app.features {
            c.circle(a.x + 8, ty + 9, 9, gui::blend(BG, accent, 60));
            c.icon(Icon::Check, a.x + 1, ty + 2, 14, accent);
            c.text(f, a.x + 28, ty + 1, 14, false, theme::INK);
            ty += 28;
        }
        if SYSTEM & (1 << app.id) != 0 {
            ty += 8;
            c.text("Part of QuartzOS: it can't be removed.", a.x, ty, 12, false, theme::DIM);
            ty += 20;
        }
        ty - a.y + self.scroll + 20
    }
}
