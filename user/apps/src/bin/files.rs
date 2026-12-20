//! Files: the QuartzOS file manager.
//!
//! * Tabs (Ctrl+T, Ctrl+W) and a split view (two panes side by side).
//! * Sidebar: favourites, locations (home/, the system image, wallpapers)
//!   and how full home/ is.
//! * Toolbar: back, forward, up, a clickable breadcrumb path, search
//!   (Ctrl+F; this folder and everything under it), grid/list views,
//!   hidden files (Ctrl+H), the preview pane and the split view.
//! * Grid with picture thumbnails, or a sortable list (name, size, kind).
//! * New folder / text file, rename (F2), duplicate, delete (Del, with
//!   confirmation), copy / cut / paste (Ctrl+C / X / V, also between panes and
//!   tabs; folders copy recursively), properties, open with.
//! * Preview pane and a viewer for every file: pictures, text with line
//!   numbers, WAV details, and a hex view for anything else.
//! * Opening hands files to the right app: Notes for text, Photos for
//!   pictures, Music for audio, programs in bin/ run.
//!
//! Everything under home/ is writable; the system image is read-only.

#![no_std]
#![no_main]

extern crate alloc;

#[path = "../imgcodec.rs"]
#[allow(dead_code)]
mod imgcodec;

use libquartz::abi::win;
use libquartz::fs::{self, DirEntry};
use libquartz::gui::{self, rgb, theme, Canvas, ContextMenu, Event, Icon, Rect, Rgb, Ui, Window};
use libquartz::prelude::*;

use imgcodec::Image;

libquartz::entry!(main);

const INIT_W: i32 = 980;
const INIT_H: i32 = 620;
const SIDE: i32 = 210;
const TABS_H: i32 = 38;
const BAR_H: i32 = 48;
const STATUS_H: i32 = 28;
const PREVIEW_W: i32 = 280;
const CONTENT_BG: Rgb = rgb(250, 250, 252);
const SEP: Rgb = rgb(234, 235, 239);
const FOLDER: Rgb = rgb(88, 156, 246);

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Grid,
    List,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Name,
    Size,
    Kind,
}

/// One tab: a folder with its history, selection and scroll.
struct Tab {
    dir: String,
    back: Vec<String>,
    fwd: Vec<String>,
    entries: Vec<DirEntry>,
    sel: Option<usize>,
    scroll: i32,
}

impl Tab {
    fn new(dir: &str) -> Tab {
        let mut t = Tab { dir: String::from(dir), back: Vec::new(), fwd: Vec::new(), entries: Vec::new(), sel: None, scroll: 0 };
        t.reload(false, SortBy::Name, false);
        t
    }

    fn reload(&mut self, hidden: bool, sort: SortBy, desc: bool) {
        let mut e: Vec<DirEntry> = fs::read_dir(&self.dir).into_iter().filter(|e| hidden || !e.name.starts_with('.')).collect();
        e.sort_by(|a, b| {
            let o = match sort {
                SortBy::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortBy::Size => a.size.cmp(&b.size),
                SortBy::Kind => kind_of(a).cmp(kind_of(b)).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            };
            b.is_dir.cmp(&a.is_dir).then(if desc { o.reverse() } else { o })
        });
        self.entries = e;
        if self.sel.is_some_and(|s| s >= self.entries.len()) {
            self.sel = None;
        }
    }

    fn title(&self) -> String {
        let d = self.dir.trim_end_matches('/');
        match d {
            "" => String::from("System"),
            "home" => String::from("Home"),
            _ => String::from(d.rsplit('/').next().unwrap_or(d)),
        }
    }
}

/// What a pane shows: its tabs.
struct Pane {
    tabs: Vec<Tab>,
    cur: usize,
}

impl Pane {
    fn tab(&mut self) -> &mut Tab {
        &mut self.tabs[self.cur]
    }
    fn tab_ref(&self) -> &Tab {
        &self.tabs[self.cur]
    }
}

enum Clip {
    Copy(Vec<String>),
    Cut(Vec<String>),
}

enum Modal {
    None,
    /// Typing a name: (prompt, text, what to do)
    Name(&'static str, String, NameFor),
    Confirm(String, Vec<String>),
    Viewer(Viewer),
    Props(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NameFor {
    Folder,
    TextFile,
    Rename,
}

struct Viewer {
    path: String,
    kind: ViewKind,
    scroll: i32,
}

enum ViewKind {
    Picture(Image),
    Text(Vec<String>),
    Hex(Vec<u8>, usize),
    Info(Vec<(String, String)>),
}

struct App {
    win: Window,
    s: St,
}

/// An item being dragged: where the press started, and whether it has
/// moved far enough to be a drag (not a click).
struct FileDrag {
    path: String,
    name: String,
    is_dir: bool,
    from: (i32, i32),
    active: bool,
}

struct St {
    ui: Ui,
    drag: Option<FileDrag>,
    /// The folder the dragged item would land in this frame.
    drop_to: Option<String>,
    panes: Vec<Pane>,
    active: usize,
    split: bool,
    view: View,
    sort: SortBy,
    desc: bool,
    hidden: bool,
    preview: bool,
    query: String,
    searching: bool,
    results: Vec<DirEntry>,
    search_focus: bool,
    clip: Option<Clip>,
    modal: Modal,
    menu: ContextMenu,
    menu_target: Option<usize>,
    status: String,
    status_at: u64,
    thumbs: Vec<(String, Option<Image>)>,
    key: Option<u8>,
    to_open: Option<String>,
    /// Last frame's window size and pane width (for layout helpers).
    last_size: Cell<(i32, i32)>,
    last_pane_w: Cell<i32>,
}

fn main(args: Args) -> i32 {
    let start = args.get(1).unwrap_or("home").trim_end_matches('/').to_string();
    let win = match Window::open("Files", INIT_W as u32, INIT_H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("files: no window service: {}\n", e.name()));
            return 1;
        }
    };
    win.set_resizable(620, 400);
    let st = St {
        ui: Ui::default(),
        drag: None,
        drop_to: None,
        panes: vec![Pane { tabs: vec![Tab::new(&start)], cur: 0 }],
        active: 0,
        split: false,
        view: View::Grid,
        sort: SortBy::Name,
        desc: false,
        hidden: false,
        preview: true,
        query: String::new(),
        searching: false,
        results: Vec::new(),
        search_focus: false,
        clip: None,
        modal: Modal::None,
        menu: ContextMenu::default(),
        menu_target: None,
        status: String::new(),
        status_at: 0,
        thumbs: Vec::new(),
        key: None,
        to_open: None,
        last_size: Cell::new((INIT_W, INIT_H)),
        last_pane_w: Cell::new(INIT_W - SIDE - PREVIEW_W),
    };
    let mut app = App { win, s: st };
    app.run()
}

// ------------------------------------------------------------ file kinds

fn ext(name: &str) -> String {
    name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_lowercase())
}

fn kind_of(e: &DirEntry) -> &'static str {
    if e.is_dir {
        return "Folder";
    }
    if e.path.starts_with("bin/") {
        return "Program";
    }
    match ext(&e.name).as_str() {
        "txt" | "md" | "log" | "conf" | "cfg" | "ini" | "csv" | "json" | "toml" | "rs" | "c" | "h" | "cpp" | "py" | "sh" | "html" | "css" | "js" => "Text",
        "jpg" | "jpeg" | "bmp" | "png" | "gif" | "webp" => "Picture",
        "wav" | "mp3" | "flac" | "ogg" => "Audio",
        "mp4" | "m4v" | "mkv" | "webm" | "avi" | "mov" | "flv" | "wmv" | "mpg" | "mpeg" | "ts" | "3gp" | "ogv" => "Video",
        "qpaint" => "Drawing",
        "pdf" => "PDF document",
        "zip" | "tar" | "gz" | "7z" => "Archive",
        "qwp" => "Wallpaper data",
        "" => "File",
        _ => "Document",
    }
}

fn icon_of(e: &DirEntry) -> (Icon, Rgb) {
    match kind_of(e) {
        "Folder" => (Icon::Folder, FOLDER),
        "Program" => (Icon::App, rgb(60, 64, 76)),
        "Text" => (Icon::FileText, rgb(96, 110, 130)),
        "Picture" => (Icon::Image, rgb(46, 166, 124)),
        "Audio" => (Icon::MusicNotes, rgb(232, 78, 96)),
        "Video" => (Icon::Play, rgb(255, 69, 58)),
        "Drawing" => (Icon::Brush, rgb(255, 149, 10)),
        "Archive" => (Icon::Archive, rgb(150, 120, 90)),
        _ => (Icon::File, rgb(120, 126, 140)),
    }
}

fn is_text(data: &[u8]) -> bool {
    let n = data.len().min(4096);
    let bad = data[..n].iter().filter(|&&b| b == 0 || (b < 9) || (b > 13 && b < 32 && b != 27)).count();
    n == 0 || bad * 100 / n.max(1) < 2
}

fn human(n: usize) -> String {
    if n >= 1 << 30 {
        format!("{}.{} GB", n >> 30, ((n & ((1 << 30) - 1)) * 10) >> 30)
    } else if n >= 1 << 20 {
        format!("{}.{} MB", n >> 20, ((n & 0xfffff) * 10) >> 20)
    } else if n >= 1024 {
        format!("{} KB", n.div_ceil(1024))
    } else {
        format!("{n} B")
    }
}

fn parent(p: &str) -> String {
    match p.trim_end_matches('/').rsplit_once('/') {
        Some((a, _)) => String::from(a),
        None => String::new(),
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        String::from(name)
    } else {
        format!("{}/{}", dir.trim_end_matches('/'), name)
    }
}

/// Every file under `dir` (recursively), as full paths.
fn walk(dir: &str, out: &mut Vec<DirEntry>, depth: u32) {
    if depth > 12 {
        return;
    }
    for e in fs::read_dir(dir) {
        if e.is_dir {
            walk(&e.path, out, depth + 1);
        }
        out.push(e);
    }
}

/// Copy a file or a whole folder into `dest_dir`; returns the new path.
fn copy_into(src: &str, dest_dir: &str) -> Result<String, String> {
    let name = src.trim_end_matches('/').rsplit('/').next().unwrap_or(src);
    let mut dst = join(dest_dir, name);
    if dst == src || fs::size(&dst).is_ok() || fs::read_dir(&dst).first().is_some() {
        // never overwrite: "name copy", "name copy 2", ...
        let (stem, e) = match name.rsplit_once('.') {
            Some((s, e)) if !e.is_empty() && !s.is_empty() => (String::from(s), format!(".{e}")),
            _ => (String::from(name), String::new()),
        };
        let mut k = 1;
        loop {
            let cand = join(dest_dir, &if k == 1 { format!("{stem} copy{e}") } else { format!("{stem} copy {k}{e}") });
            if fs::size(&cand).is_err() && fs::read_dir(&cand).is_empty() {
                dst = cand;
                break;
            }
            k += 1;
        }
    }
    if dst.starts_with(&format!("{}/", src.trim_end_matches('/'))) {
        return Err(String::from("can't copy a folder into itself"));
    }
    copy_rec(src, &dst)?;
    Ok(dst)
}

fn copy_rec(src: &str, dst: &str) -> Result<(), String> {
    let is_dir = fs::size(src).is_err();
    if is_dir {
        fs::mkdir(dst).map_err(|e| format!("{dst}: {}", e.name()))?;
        for e in fs::read_dir(src) {
            copy_rec(&e.path, &join(dst, &e.name))?;
        }
        Ok(())
    } else {
        let data = fs::read(src).map_err(|e| format!("{src}: {}", e.name()))?;
        fs::write(dst, &data).map_err(|e| format!("{dst}: {}", e.name()))
    }
}

/// Size and item count of a path (folders recursively).
fn measure(path: &str) -> (usize, usize) {
    match fs::size(path) {
        Ok(n) => (n, 1),
        Err(_) => {
            let mut all = Vec::new();
            walk(path, &mut all, 0);
            (all.iter().filter(|e| !e.is_dir).map(|e| e.size).sum(), all.len())
        }
    }
}

// --------------------------------------------------------------- the app

impl App {
    fn run(&mut self) -> i32 {
        loop {
            let busy = self.s.status_at != 0 || self.s.search_focus;
            let ev = match self.win.wait(Some(if busy { 400 } else { 60_000 })) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Key(k) => self.s.key = Some(k),
                Event::Arrow(a) => self.s.arrow(a),
                Event::Wheel(d) => self.s.wheel(d),
                Event::RightClick { x, y } => self.s.right_click(x, y),
                Event::Tick | Event::Settings(_) | Event::Resized { .. } => {}
                e => self.s.ui.event(&e),
            }
            if self.s.status_at != 0 && process::clock_ms().wrapping_sub(self.s.status_at) > 4000 {
                self.s.status.clear();
                self.s.status_at = 0;
            }
            self.frame();
            if let Some(p) = self.s.to_open.take() {
                self.s.launch(&p);
            }
        }
    }

    fn frame(&mut self) {
        let accent = self.win.settings.accent;
        let title = self.s.panes[self.s.active].tab_ref().title();
        {
            let mut c = self.win.canvas();
            self.s.draw(&mut c, accent);
        }
        let hand = self.s.ui.hover_hand;
        self.s.ui.end_frame();
        self.s.key = None;
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.set_title(&format!("{title} - Files"));
        self.win.present();
    }
}

impl St {
    fn say(&mut self, s: String) {
        self.status = s;
        self.status_at = process::clock_ms().max(1);
    }

    fn pane(&mut self) -> &mut Pane {
        &mut self.panes[self.active]
    }

    fn tab(&mut self) -> &mut Tab {
        let a = self.active;
        self.panes[a].tab()
    }

    fn cur_dir(&self) -> String {
        self.panes[self.active].tab_ref().dir.clone()
    }

    fn reload_all(&mut self) {
        let (h, s, d) = (self.hidden, self.sort, self.desc);
        for p in self.panes.iter_mut() {
            for t in p.tabs.iter_mut() {
                t.reload(h, s, d);
            }
        }
        if self.searching {
            self.run_search();
        }
    }

    fn navigate(&mut self, dir: &str) {
        let (h, s, d) = (self.hidden, self.sort, self.desc);
        let t = self.tab();
        if t.dir != dir {
            let old = core::mem::replace(&mut t.dir, String::from(dir.trim_end_matches('/')));
            t.back.push(old);
            t.fwd.clear();
        }
        t.sel = None;
        t.scroll = 0;
        t.reload(h, s, d);
        self.searching = false;
        self.query.clear();
    }

    fn go_back(&mut self) {
        let (h, s, d) = (self.hidden, self.sort, self.desc);
        let t = self.tab();
        if let Some(p) = t.back.pop() {
            let cur = core::mem::replace(&mut t.dir, p);
            t.fwd.push(cur);
            t.sel = None;
            t.scroll = 0;
            t.reload(h, s, d);
        }
    }

    fn go_fwd(&mut self) {
        let (h, s, d) = (self.hidden, self.sort, self.desc);
        let t = self.tab();
        if let Some(p) = t.fwd.pop() {
            let cur = core::mem::replace(&mut t.dir, p);
            t.back.push(cur);
            t.sel = None;
            t.scroll = 0;
            t.reload(h, s, d);
        }
    }

    fn go_up(&mut self) {
        let d = self.cur_dir();
        if !d.is_empty() {
            let p = parent(&d);
            self.navigate(&p);
        }
    }

    /// The entries shown in the active pane (search results or the folder).
    fn shown(&self) -> &[DirEntry] {
        if self.searching {
            &self.results
        } else {
            &self.panes[self.active].tab_ref().entries
        }
    }

    fn selected(&self) -> Option<DirEntry> {
        let t = self.panes[self.active].tab_ref();
        t.sel.and_then(|i| self.shown().get(i)).cloned()
    }

    fn run_search(&mut self) {
        let q = self.query.to_lowercase();
        let mut all = Vec::new();
        walk(&self.cur_dir(), &mut all, 0);
        self.results = all.into_iter().filter(|e| (self.hidden || !e.name.starts_with('.')) && e.name.to_lowercase().contains(&q)).collect();
        self.results.truncate(500);
        self.tab().sel = None;
        self.tab().scroll = 0;
    }

    fn writable_here(&self) -> bool {
        fs::writable(&format!("{}/x", self.cur_dir()))
    }

    fn open(&mut self, e: &DirEntry) {
        if e.is_dir {
            self.navigate(&e.path.clone());
        } else if e.path.starts_with("bin/") {
            match process::spawn(&e.path, &[], None) {
                Ok(_) => self.say(format!("Started {}", e.name)),
                Err(er) => self.say(format!("Could not start {}: {}", e.name, er.name())),
            }
        } else {
            match kind_of(e) {
                "Text" => self.to_open = Some(format!("notes {}", e.path)),
                "Picture" => self.to_open = Some(format!("photos {}", e.path)),
                "Audio" => self.to_open = Some(format!("music {}", e.path)),
                "Video" => self.to_open = Some(format!("videos {}", e.path)),
                "Drawing" => self.to_open = Some(format!("paint {}", e.path)),
                _ => self.view(&e.path.clone()),
            }
        }
    }

    /// Run "app path".
    fn launch(&mut self, cmd: &str) {
        let (app, path) = cmd.split_once(' ').unwrap_or((cmd, ""));
        match process::spawn(&format!("bin/{app}"), &[path], None) {
            Ok(_) => {}
            Err(e) => self.say(format!("Could not open with {app}: {}", e.name())),
        }
    }

    /// Open the built-in viewer for any file.
    fn view(&mut self, path: &str) {
        let data = match fs::read(path) {
            Ok(d) => d,
            Err(e) => return self.say(format!("Could not read: {}", e.name())),
        };
        let name = path.rsplit('/').next().unwrap_or(path);
        let kind = if imgcodec::is_image_name(name) {
            match imgcodec::decode(&data) {
                Ok(img) => ViewKind::Picture(img),
                Err(e) => ViewKind::Info(vec![(String::from("Picture"), String::from(e))]),
            }
        } else if ext(name) == "wav" {
            ViewKind::Info(wav_info(&data))
        } else if is_text(&data) {
            let text = String::from_utf8_lossy(&data);
            ViewKind::Text(text.lines().take(20_000).map(String::from).collect())
        } else {
            let n = data.len();
            ViewKind::Hex(data.into_iter().take(64 * 1024).collect(), n)
        };
        self.modal = Modal::Viewer(Viewer { path: String::from(path), kind, scroll: 0 });
    }

    fn copy_sel(&mut self, cut: bool) {
        let Some(e) = self.selected() else { return };
        if cut && !fs::writable(&e.path) {
            return self.say(String::from("That item is read-only; use Copy"));
        }
        let v = vec![e.path.clone()];
        self.clip = Some(if cut { Clip::Cut(v) } else { Clip::Copy(v) });
        self.say(format!("{} {}", if cut { "Cut" } else { "Copied" }, e.name));
    }

    fn paste(&mut self) {
        let dest = self.cur_dir();
        if !self.writable_here() {
            return self.say(String::from("You can only paste inside home/"));
        }
        let Some(clip) = self.clip.take() else { return };
        let (paths, cut) = match &clip {
            Clip::Copy(p) => (p.clone(), false),
            Clip::Cut(p) => (p.clone(), true),
        };
        let mut done = 0;
        for p in &paths {
            if cut && parent(p) == dest {
                continue; // moving to the same folder: nothing to do
            }
            match copy_into(p, &dest) {
                Ok(_) => {
                    done += 1;
                    if cut {
                        let _ = fs::delete(p);
                    }
                }
                Err(e) => {
                    self.say(format!("Paste failed: {e}"));
                    break;
                }
            }
        }
        if !cut {
            self.clip = Some(clip);
        }
        if done > 0 {
            self.say(format!("{} {done} item(s)", if cut { "Moved" } else { "Pasted" }));
        }
        self.reload_all();
    }

    fn delete_sel(&mut self) {
        let Some(e) = self.selected() else { return };
        if !fs::writable(&e.path) {
            return self.say(String::from("System files can't be deleted"));
        }
        self.modal = Modal::Confirm(format!("Delete \"{}\"{}?", e.name, if e.is_dir { " and everything in it" } else { "" }), vec![e.path]);
    }

    fn arrow(&mut self, a: u8) {
        if !matches!(self.modal, Modal::None) {
            if let Modal::Viewer(v) = &mut self.modal {
                v.scroll = (v.scroll + if a == b'B' { 40 } else if a == b'A' { -40 } else { 0 }).max(0);
            }
            return;
        }
        let n = self.shown().len();
        if n == 0 {
            return;
        }
        let cols = if self.view == View::Grid { self.grid_cols() } else { 1 };
        let t = self.tab();
        let cur = t.sel.unwrap_or(0) as i32;
        let next = match a {
            b'A' => cur - cols,
            b'B' => cur + cols,
            b'C' => cur + 1,
            b'D' => cur - 1,
            _ => cur,
        };
        t.sel = Some(next.clamp(0, n as i32 - 1) as usize);
    }

    fn wheel(&mut self, d: i32) {
        if let Modal::Viewer(v) = &mut self.modal {
            v.scroll = (v.scroll + d * 48).max(0);
            return;
        }
        let t = self.tab();
        t.scroll = (t.scroll + d * 48).max(0);
    }

    fn right_click(&mut self, x: i32, y: i32) {
        // pick the item under the pointer, if any
        self.menu_target = self.hit_item(x, y);
        if let Some(i) = self.menu_target {
            self.tab().sel = Some(i);
        }
        let can_write = self.writable_here();
        let mut items: Vec<(&str, u32, bool)> = Vec::new();
        if self.menu_target.is_some() {
            items.extend([("Open", 1, true), ("Open in viewer", 2, true), ("Copy", 3, true), ("Cut", 4, can_write), ("Duplicate", 5, can_write), ("Rename", 6, can_write), ("Delete", 7, can_write), ("Properties", 8, true)]);
        } else {
            items.extend([("New folder", 10, can_write), ("New text file", 11, can_write), ("Paste", 12, can_write && self.clip.is_some()), ("Refresh", 13, true)]);
        }
        self.menu.show(x, y, &items);
    }

    fn do_menu(&mut self, id: u32) {
        let sel = self.selected();
        match id {
            1 => {
                if let Some(e) = sel {
                    self.open(&e);
                }
            }
            2 => {
                if let Some(e) = sel.filter(|e| !e.is_dir) {
                    self.view(&e.path);
                }
            }
            3 => self.copy_sel(false),
            4 => self.copy_sel(true),
            5 => {
                if let Some(e) = sel {
                    match copy_into(&e.path, &parent(&e.path)) {
                        Ok(p) => self.say(format!("Duplicated as {}", p.rsplit('/').next().unwrap_or(""))),
                        Err(er) => self.say(er),
                    }
                    self.reload_all();
                }
            }
            6 => {
                if let Some(e) = sel {
                    self.modal = Modal::Name("Rename", e.name.clone(), NameFor::Rename);
                }
            }
            7 => self.delete_sel(),
            8 => {
                if let Some(e) = sel {
                    self.modal = Modal::Props(e.path.clone());
                }
            }
            10 => self.modal = Modal::Name("New folder", String::from("New folder"), NameFor::Folder),
            11 => self.modal = Modal::Name("New text file", String::from("Untitled.txt"), NameFor::TextFile),
            12 => self.paste(),
            13 => self.reload_all(),
            _ => {}
        }
    }

    fn finish_name(&mut self, text: String, what: NameFor) {
        let name = text.trim();
        if name.is_empty() || name.contains('/') {
            return self.say(String::from("Names can't be empty or contain /"));
        }
        let dir = self.cur_dir();
        let path = join(&dir, name);
        let res = match what {
            NameFor::Folder => fs::mkdir(&path).map_err(|e| String::from(e.name())),
            NameFor::TextFile => fs::write(&path, b"").map_err(|e| String::from(e.name())),
            NameFor::Rename => match self.selected() {
                Some(e) if e.path != path => {
                    if fs::size(&path).is_ok() {
                        Err(String::from("an item with that name exists"))
                    } else {
                        copy_rec(&e.path, &path).and_then(|_| fs::delete(&e.path).map_err(|er| String::from(er.name())))
                    }
                }
                _ => Ok(()),
            },
        };
        match res {
            Ok(()) => self.say(format!("Done: {name}")),
            Err(e) => self.say(format!("Could not do that: {e}")),
        }
        self.reload_all();
    }

    fn handle_key(&mut self, k: u8) {
        // modal input first
        match &mut self.modal {
            Modal::Name(_, text, what) => {
                let what = *what;
                match k {
                    b'\n' => {
                        let t = core::mem::take(text);
                        self.modal = Modal::None;
                        self.finish_name(t, what);
                    }
                    0x1b => self.modal = Modal::None,
                    0x08 => {
                        text.pop();
                    }
                    k if (0x20..0x7f).contains(&k) && text.len() < 64 => text.push(k as char),
                    _ => {}
                }
                return;
            }
            Modal::Confirm(_, paths) => {
                if k == b'\n' || k == b'y' {
                    let paths = core::mem::take(paths);
                    self.modal = Modal::None;
                    for p in paths {
                        let _ = fs::delete(&p);
                    }
                    self.say(String::from("Deleted"));
                    self.reload_all();
                } else if k == 0x1b || k == b'n' {
                    self.modal = Modal::None;
                }
                return;
            }
            Modal::Viewer(_) | Modal::Props(_) => {
                if k == 0x1b || k == b'\n' || k == b' ' {
                    self.modal = Modal::None;
                }
                return;
            }
            Modal::None => {}
        }
        if self.search_focus {
            match k {
                0x1b => {
                    self.search_focus = false;
                    self.searching = false;
                    self.query.clear();
                }
                b'\n' => self.search_focus = false,
                0x08 => {
                    self.query.pop();
                    self.searching = !self.query.is_empty();
                    if self.searching {
                        self.run_search();
                    }
                }
                k if (0x20..0x7f).contains(&k) && self.query.len() < 60 => {
                    self.query.push(k as char);
                    self.searching = true;
                    self.run_search();
                }
                _ => {}
            }
            return;
        }
        match k {
            b'\n' => {
                if let Some(e) = self.selected() {
                    self.open(&e);
                }
            }
            0x08 => self.go_up(),
            0x1b => {
                if self.searching {
                    self.searching = false;
                    self.query.clear();
                } else {
                    self.tab().sel = None;
                }
            }
            0x7f | 0x04 => self.delete_sel(), // Del, Ctrl+D
            0x03 => self.copy_sel(false),     // Ctrl+C
            0x18 => self.copy_sel(true),      // Ctrl+X
            0x16 => self.paste(),             // Ctrl+V
            0x06 => self.search_focus = true, // Ctrl+F
            0x08 if false => {}
            0x0e => self.modal = Modal::Name("New folder", String::from("New folder"), NameFor::Folder), // Ctrl+N
            0x12 => {
                // Ctrl+R: rename
                if let Some(e) = self.selected() {
                    self.modal = Modal::Name("Rename", e.name.clone(), NameFor::Rename);
                }
            }
            0x14 => {
                // Ctrl+T: new tab here
                let d = self.cur_dir();
                let p = self.pane();
                p.tabs.push(Tab::new(&d));
                p.cur = p.tabs.len() - 1;
            }
            0x17 => self.close_tab(self.panes[self.active].cur), // Ctrl+W
            0x15 => {
                // Ctrl+U: split view
                self.toggle_split();
            }
            k if k == 0x08 + 0 => {}
            b' ' => {
                if let Some(e) = self.selected().filter(|e| !e.is_dir) {
                    self.view(&e.path);
                }
            }
            _ => {
                if k == 0x08 {
                    return;
                }
                if (0x20..0x7f).contains(&k) {
                    // type to jump to a name
                    let c = (k as char).to_ascii_lowercase();
                    if let Some(i) = self.shown().iter().position(|e| e.name.to_lowercase().starts_with(c)) {
                        self.tab().sel = Some(i);
                    }
                }
            }
        }
        if k == 0x0b {
            // Ctrl+K: hidden files (Ctrl+H is Backspace on the console)
            self.hidden = !self.hidden;
            self.reload_all();
        }
    }

    fn toggle_split(&mut self) {
        self.split = !self.split;
        if self.split && self.panes.len() < 2 {
            let d = self.cur_dir();
            self.panes.push(Pane { tabs: vec![Tab::new(&d)], cur: 0 });
        }
        if !self.split {
            self.active = 0;
        }
    }

    fn close_tab(&mut self, i: usize) {
        let p = self.pane();
        if p.tabs.len() > 1 {
            p.tabs.remove(i);
            p.cur = p.cur.min(p.tabs.len() - 1);
        }
    }

    // ------------------------------------------------------------ layout

    fn pane_rect(&self, k: usize, w: i32, h: i32) -> Rect {
        let x0 = SIDE + 1;
        let right = if self.preview { w - PREVIEW_W } else { w };
        let top = TABS_H + BAR_H;
        let full = Rect::new(x0, top, right - x0, h - top - STATUS_H);
        if !self.split {
            return full;
        }
        let half = full.w / 2;
        if k == 0 {
            Rect::new(full.x, full.y, half, full.h)
        } else {
            Rect::new(full.x + half + 1, full.y, full.w - half - 1, full.h)
        }
    }

    fn grid_cols(&self) -> i32 {
        ((self.pane_w() - 24) / 112).max(1)
    }

    fn pane_w(&self) -> i32 {
        self.last_pane_w.get()
    }

    fn item_rect(&self, pane: Rect, i: usize, scroll: i32) -> Rect {
        match self.view {
            View::Grid => {
                let cols = ((pane.w - 24) / 112).max(1);
                Rect::new(pane.x + 12 + (i as i32 % cols) * 112, pane.y + 12 + (i as i32 / cols) * 120 - scroll, 104, 112)
            }
            View::List => Rect::new(pane.x + 8, pane.y + 34 + i as i32 * 34 - scroll, pane.w - 16, 32),
        }
    }

    fn hit_item(&self, x: i32, y: i32) -> Option<usize> {
        let (w, h) = self.last_size.get();
        let pane = self.pane_rect(self.active, w, h);
        if !pane.contains(x, y) {
            return None;
        }
        let scroll = self.panes[self.active].tab_ref().scroll;
        (0..self.shown().len()).find(|&i| self.item_rect(pane, i, scroll).contains(x, y))
    }

    fn thumb(&mut self, path: &str) -> Option<&Image> {
        if !self.thumbs.iter().any(|(p, _)| p == path) {
            let img = fs::read(path).ok().and_then(|d| imgcodec::decode(&d).ok()).map(|i| imgcodec::thumbnail(&i, 160));
            self.thumbs.push((String::from(path), img));
            if self.thumbs.len() > 80 {
                self.thumbs.remove(0);
            }
        }
        self.thumbs.iter().find(|(p, _)| p == path).and_then(|(_, i)| i.as_ref())
    }
}

fn wav_info(d: &[u8]) -> Vec<(String, String)> {
    let mut v = vec![(String::from("Format"), String::from("WAV audio"))];
    if d.len() >= 44 && &d[0..4] == b"RIFF" && &d[8..12] == b"WAVE" {
        let ch = u16::from_le_bytes([d[22], d[23]]);
        let rate = u32::from_le_bytes([d[24], d[25], d[26], d[27]]);
        let bits = u16::from_le_bytes([d[34], d[35]]);
        let bytes_per_s = rate as usize * ch as usize * (bits as usize / 8).max(1);
        v.push((String::from("Channels"), format!("{ch}")));
        v.push((String::from("Sample rate"), format!("{rate} Hz")));
        v.push((String::from("Bits"), format!("{bits}")));
        v.push((String::from("Length"), format!("{} s", d.len().saturating_sub(44) / bytes_per_s.max(1))));
    } else {
        v.push((String::from("Note"), String::from("not a standard RIFF/WAVE file")));
    }
    v
}

// The drawing and the pane width live on St through cells so layout
// helpers can read the last frame's geometry.
use core::cell::Cell;

impl St {
    #[allow(clippy::needless_return)]
    fn draw(&mut self, c: &mut Canvas, accent: Rgb) {
        let (w, h) = (c.w, c.h);
        self.last_size.set((w, h));
        if let Some(k) = self.key {
            self.handle_key(k);
        }
        c.clear(CONTENT_BG);
        self.drop_to = None;
        if let Some(d) = &mut self.drag {
            if !d.active && ((self.ui.mx - d.from.0).abs() > 6 || (self.ui.my - d.from.1).abs() > 6) && self.ui.down {
                d.active = true;
            }
        }
        self.menu.begin(&mut self.ui);
        let modal = !matches!(self.modal, Modal::None);
        if modal {
            self.ui.region = Some(Rect::new(0, 0, 0, 0));
        }
        self.sidebar(c, accent);
        self.tabs_bar(c, accent);
        self.toolbar(c, accent);
        for k in 0..if self.split { 2 } else { 1 } {
            self.pane_view(c, k, accent);
        }
        if self.preview {
            self.preview_pane(c, accent);
        }
        self.status_bar(c);
        self.ui.region = None;
        self.drag_ghost(c, accent);
        if modal {
            self.draw_modal(c, accent);
        }
        if let Some(id) = self.menu.draw(c, &mut self.ui, accent) {
            self.do_menu(id);
        }
    }

    fn dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.active)
    }

    /// The dragged item under the pointer, and the drop when it is let go.
    fn drag_ghost(&mut self, c: &mut Canvas, accent: Rgb) {
        let Some(d) = &self.drag else { return };
        if !self.ui.down {
            // released: move (or copy, for read-only items) into the target
            let d = self.drag.take().unwrap();
            if d.active {
                if let Some(dest) = self.drop_to.take() {
                    self.drop_into(&d.path, &d.name, &dest);
                }
            }
            return;
        }
        if !d.active {
            return;
        }
        let (mx, my) = (self.ui.mx, self.ui.my);
        let (ic, col) = if d.is_dir { (Icon::Folder, rgb(86, 156, 240)) } else { (Icon::FileText, rgb(120, 128, 140)) };
        let name = gui::ellipsize(&d.name, 12, true, 150);
        let tw = gui::text_width(&name, 12, true);
        let r = Rect::new(mx + 10, my + 8, tw + 44, 30);
        let saved = c.clip;
        c.clip = Rect::new(0, 0, c.w, c.h);
        c.shadow(r, 9);
        c.round(r, 9, if self.drop_to.is_some() { accent } else { theme::CARD });
        c.stroke(r, 9, if self.drop_to.is_some() { accent } else { theme::BORDER });
        let fg = if self.drop_to.is_some() { theme::WHITE } else { theme::INK };
        c.icon(ic, r.x + 8, r.y + 5, 20, if self.drop_to.is_some() { theme::WHITE } else { col });
        c.text(&name, r.x + 34, r.y + 8, 12, true, fg);
        if let Some(t) = &self.drop_to {
            let label = format!("Move to {}", t.rsplit('/').next().unwrap_or(t));
            let lw = gui::text_width(&label, 11, false);
            c.round(Rect::new(r.x, r.y + r.h + 4, lw + 16, 20), 6, rgb(40, 42, 48));
            c.text(&label, r.x + 8, r.y + r.h + 7, 11, false, theme::WHITE);
        }
        c.clip = saved;
    }

    /// Drop `src` into folder `dest`: a move inside home/, a copy otherwise.
    fn drop_into(&mut self, src: &str, name: &str, dest: &str) {
        if dest == src || dest.starts_with(&format!("{src}/")) {
            return self.say(String::from("A folder can't go inside itself"));
        }
        if parent(src) == dest {
            return;
        }
        if !dest.starts_with("home") {
            return self.say(String::from("You can only drop items inside home/"));
        }
        let movable = fs::writable(src);
        match copy_into(src, dest) {
            Ok(_) => {
                if movable {
                    let _ = fs::delete(src);
                }
                let to = dest.rsplit('/').next().unwrap_or(dest);
                self.say(format!("{} {name} to {to}", if movable { "Moved" } else { "Copied" }));
            }
            Err(e) => self.say(format!("Could not move {name}: {e}")),
        }
        self.reload_all();
    }

    fn sidebar(&mut self, c: &mut Canvas, accent: Rgb) {
        let h = c.h;
        c.fill(Rect::new(0, 0, SIDE, h), theme::SIDEBAR);
        c.fill(Rect::new(SIDE, 0, 1, h), theme::BORDER);
        let cur = self.cur_dir();
        let mut y = 16;
        let mut go = None;
        for (title, items) in [
            ("Favourites", &[("Home", "home", Icon::House), ("Documents", "home/Documents", Icon::FileText), ("Pictures", "home/Pictures", Icon::Image), ("Music", "home/Music", Icon::MusicNotes), ("Downloads", "home/Downloads", Icon::Download), ("Desktop", "home/Desktop", Icon::Desktop)][..]),
            ("Locations", &[("System", "", Icon::Drives), ("Programs", "bin", Icon::App), ("Wallpapers", "wallpapers", Icon::Image)][..]),
        ] {
            c.text(title, 18, y, 12, true, theme::DIM);
            y += 22;
            for (name, path, ic) in items {
                let r = Rect::new(8, y, SIDE - 16, 32);
                let sel = cur == *path;
                if sel {
                    c.round(r, 8, gui::blend(theme::SIDEBAR, accent, 150));
                } else if self.ui.hovered(r) {
                    c.round_a(r, 8, 0, 12);
                }
                if self.dragging() && self.ui.hovered(r) && path.starts_with("home") {
                    c.stroke(r, 8, accent);
                    self.drop_to = Some(String::from(*path));
                }
                c.icon(*ic, r.x + 10, r.y + 6, 20, accent);
                c.text(name, r.x + 40, r.y + 8, 14, sel, theme::INK);
                if self.ui.clicked(r) && !self.dragging() {
                    go = Some(String::from(*path));
                }
                y += 34;
            }
            y += 10;
        }
        if let Some(p) = go {
            if p.starts_with("home/") && fs::read_dir(&p).is_empty() && fs::size(&p).is_err() {
                let _ = fs::mkdir(&p);
            }
            self.navigate(&p);
        }
        // storage
        let mut all = Vec::new();
        walk("home", &mut all, 0);
        let used: usize = all.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
        let cap = libquartz::abi::HOME_CAPACITY;
        let r = Rect::new(14, h - 66, SIDE - 28, 52);
        c.icon(Icon::Drives, r.x, r.y, 18, theme::SUBINK);
        c.text("home/ storage", r.x + 26, r.y + 2, 13, true, theme::INK);
        let bar = Rect::new(r.x, r.y + 26, r.w, 6);
        c.round(bar, 3, theme::TRACK);
        c.round(Rect::new(bar.x, bar.y, ((used as u64 * bar.w as u64) / cap as u64).max(4) as i32, 6), 3, accent);
        c.text(&format!("{} of {}", human(used), human(cap)), r.x, r.y + 38, 11, false, theme::DIM);
    }

    fn tabs_bar(&mut self, c: &mut Canvas, accent: Rgb) {
        let w = c.w;
        let bar = Rect::new(SIDE + 1, 0, w - SIDE - 1, TABS_H);
        c.fill(bar, rgb(240, 241, 245));
        c.fill(Rect::new(bar.x, TABS_H - 1, bar.w, 1), theme::BORDER);
        let a = self.active;
        let n = self.panes[a].tabs.len();
        let tw = ((bar.w - 60) / n as i32).min(220);
        let mut switch = None;
        let mut close = None;
        for i in 0..n {
            let r = Rect::new(bar.x + 8 + i as i32 * tw, 5, tw - 6, TABS_H - 5);
            let sel = i == self.panes[a].cur;
            c.round(r, 8, if sel { CONTENT_BG } else if self.ui.hovered(r) { theme::HOVER } else { rgb(240, 241, 245) });
            let t = self.panes[a].tabs[i].title();
            c.icon(Icon::Folder, r.x + 10, r.y + 7, 16, FOLDER);
            c.text(&gui::ellipsize(&t, 13, sel, r.w - 60), r.x + 32, r.y + 8, 13, sel, theme::INK);
            if n > 1 {
                let x = Rect::new(r.x + r.w - 26, r.y + 6, 20, 20);
                if self.ui.hovered(x) {
                    c.round_a(x, 6, 0, 18);
                }
                c.icon(Icon::X, x.x + 2, x.y + 2, 16, theme::DIM);
                if self.ui.clicked(x) {
                    close = Some(i);
                    continue;
                }
            }
            if self.ui.clicked(r) {
                switch = Some(i);
            }
        }
        let plus = Rect::new(bar.x + 8 + n as i32 * tw, 7, 26, 26);
        if self.ui.hovered(plus) {
            c.round_a(plus, 7, 0, 14);
        }
        c.icon(Icon::Plus, plus.x + 5, plus.y + 5, 16, theme::SUBINK);
        if self.ui.clicked(plus) {
            let d = self.cur_dir();
            let p = self.pane();
            p.tabs.push(Tab::new(&d));
            p.cur = p.tabs.len() - 1;
        }
        if let Some(i) = switch {
            self.pane().cur = i;
        }
        if let Some(i) = close {
            self.close_tab(i);
        }
        let _ = accent;
    }

    fn toolbar(&mut self, c: &mut Canvas, accent: Rgb) {
        let w = c.w;
        let y = TABS_H;
        let bar = Rect::new(SIDE + 1, y, w - SIDE - 1, BAR_H);
        c.fill(bar, CONTENT_BG);
        c.fill(Rect::new(bar.x, y + BAR_H - 1, bar.w, 1), SEP);
        let mut x = bar.x + 8;
        let t = self.panes[self.active].tab_ref();
        let (can_back, can_fwd, can_up) = (!t.back.is_empty(), !t.fwd.is_empty(), !t.dir.is_empty());
        for (ic, on, act) in [(Icon::ArrowLeft, can_back, 0), (Icon::CaretRight, can_fwd, 1), (Icon::ArrowUp, can_up, 2)] {
            let r = Rect::new(x, y + 9, 30, 30);
            if self.ui.icon_button(c, r, ic, on) {
                match act {
                    0 => self.go_back(),
                    1 => self.go_fwd(),
                    _ => self.go_up(),
                }
            }
            x += 32;
        }
        // breadcrumb
        let dir = self.cur_dir();
        let mut parts: Vec<(String, String)> = vec![(String::from("System"), String::new())];
        let mut acc = String::new();
        for seg in dir.split('/').filter(|s| !s.is_empty()) {
            acc = join(&acc, seg);
            parts.push((String::from(if acc == "home" { "Home" } else { seg }), acc.clone()));
        }
        let right_tools = 5 * 32 + 230;
        let crumb = Rect::new(x + 6, y + 9, bar.x + bar.w - right_tools - x - 12, 30);
        c.round(crumb, 8, rgb(240, 241, 245));
        let mut cx = crumb.x + 8;
        let mut go = None;
        let skip = parts.len().saturating_sub(4);
        for (k, (name, path)) in parts.iter().enumerate() {
            if k > 0 && k < skip {
                continue;
            }
            if k > 0 {
                c.icon(Icon::CaretRight, cx, crumb.y + 8, 14, theme::DIM);
                cx += 16;
            }
            if k == skip && skip > 0 {
                c.text("...", cx, crumb.y + 7, 13, false, theme::DIM);
                cx += 22;
            }
            let tw = gui::text_width(name, 13, k == parts.len() - 1);
            if cx + tw > crumb.x + crumb.w - 8 {
                break;
            }
            let r = Rect::new(cx - 4, crumb.y + 3, tw + 8, 24);
            if self.ui.hovered(r) && k != parts.len() - 1 {
                c.round_a(r, 6, 0, 14);
            }
            c.text(name, cx, crumb.y + 7, 13, k == parts.len() - 1, theme::INK);
            if self.ui.clicked(r) {
                go = Some(path.clone());
            }
            cx += tw + 8;
        }
        if let Some(p) = go {
            self.navigate(&p);
        }
        // search
        let sr = Rect::new(crumb.x + crumb.w + 8, y + 9, 200, 30);
        if self.ui.clicked(sr) {
            self.search_focus = true;
        } else if self.ui.release_outside(sr) && self.search_focus {
            self.search_focus = false;
        }
        c.round(sr, 8, if self.search_focus { theme::WHITE } else { rgb(240, 241, 245) });
        if self.search_focus {
            c.stroke(sr, 8, accent);
        }
        c.icon(Icon::Search, sr.x + 8, sr.y + 7, 16, theme::DIM);
        if self.query.is_empty() && !self.search_focus {
            c.text("Search", sr.x + 30, sr.y + 7, 13, false, theme::DIM);
        } else {
            let end = c.text(&gui::ellipsize(&self.query, 13, false, sr.w - 40), sr.x + 30, sr.y + 7, 13, false, theme::INK);
            if self.search_focus && (process::clock_ms() / 500) % 2 == 0 {
                c.fill(Rect::new(end + 1, sr.y + 7, 2, 16), accent);
            }
        }
        // view tools
        let mut tx = sr.x + sr.w + 10;
        let tools = [
            (if self.view == View::Grid { Icon::List } else { Icon::Grid }, 0),
            (if self.hidden { Icon::Eye } else { Icon::EyeSlash }, 1),
            (Icon::Info, 2),
            (Icon::Copy, 3),
            (Icon::FolderPlus, 4),
        ];
        for (ic, id) in tools {
            let r = Rect::new(tx, y + 9, 30, 30);
            let on = match id {
                2 => self.preview,
                3 => self.split,
                _ => false,
            };
            if on {
                c.round(r, 7, gui::blend(CONTENT_BG, accent, 60));
            }
            let enabled = id != 4 || self.writable_here();
            if self.ui.icon_button(c, r, ic, enabled) {
                match id {
                    0 => self.view = if self.view == View::Grid { View::List } else { View::Grid },
                    1 => {
                        self.hidden = !self.hidden;
                        self.reload_all();
                    }
                    2 => self.preview = !self.preview,
                    3 => self.toggle_split(),
                    _ => self.modal = Modal::Name("New folder", String::from("New folder"), NameFor::Folder),
                }
            }
            tx += 32;
        }
    }

    fn pane_view(&mut self, c: &mut Canvas, k: usize, accent: Rgb) {
        let (w, h) = (c.w, c.h);
        let pane = self.pane_rect(k, w, h);
        self.last_pane_w.set(pane.w);
        if self.split && k == 1 {
            c.fill(Rect::new(pane.x - 1, pane.y, 1, pane.h), theme::BORDER);
        }
        // a click anywhere in a pane makes it the active one
        if self.split && self.ui.clicked(pane) {
            self.active = k;
        }
        let active = self.active == k;
        if self.split && active {
            c.fill(Rect::new(pane.x, pane.y, pane.w, 2), accent);
        }
        let entries: Vec<DirEntry> = if active && self.searching { self.results.clone() } else { self.panes[k].tab_ref().entries.clone() };
        let (sel, scroll) = {
            let t = self.panes[k].tab_ref();
            (t.sel, t.scroll)
        };
        if entries.is_empty() {
            let msg = if active && self.searching { "No matches" } else { "This folder is empty" };
            c.icon(if active && self.searching { Icon::Search } else { Icon::FolderOpen }, pane.x + pane.w / 2 - 24, pane.y + pane.h / 2 - 50, 48, rgb(200, 204, 212));
            let tw = gui::text_width(msg, 14, false);
            c.text(msg, pane.x + (pane.w - tw) / 2, pane.y + pane.h / 2 + 8, 14, false, theme::DIM);
            return;
        }
        let clip = c.clip;
        c.clip = pane;
        let saved_region = self.ui.region;
        if saved_region.is_none() {
            self.ui.region = Some(pane);
        }
        if self.view == View::List {
            // column headers
            let hr = Rect::new(pane.x, pane.y, pane.w, 30);
            c.fill(hr, CONTENT_BG);
            for (name, sb, x) in [("Name", SortBy::Name, 40), ("Size", SortBy::Size, pane.w * 60 / 100), ("Kind", SortBy::Kind, pane.w * 76 / 100)] {
                let r = Rect::new(pane.x + x, pane.y + 4, 90, 24);
                let on = self.sort == sb;
                c.text(name, r.x, r.y + 5, 12, true, if on { accent } else { theme::DIM });
                if on {
                    c.icon(if self.desc { Icon::CaretDown } else { Icon::CaretUp }, r.x + gui::text_width(name, 12, true) + 4, r.y + 4, 14, accent);
                }
                if self.ui.clicked(r) {
                    if self.sort == sb {
                        self.desc = !self.desc;
                    } else {
                        self.sort = sb;
                        self.desc = false;
                    }
                    self.reload_all();
                }
            }
            c.fill(Rect::new(pane.x + 8, pane.y + 30, pane.w - 16, 1), SEP);
        }
        let mut open = None;
        let total = entries.len();
        let last = self.item_rect(pane, total.saturating_sub(1), 0);
        let max_scroll = (last.y + last.h - pane.y - pane.h + 16).max(0);
        if scroll > max_scroll {
            self.panes[k].tab().scroll = max_scroll;
        }
        for (i, e) in entries.iter().enumerate() {
            let r = self.item_rect(pane, i, scroll.min(max_scroll));
            if r.y + r.h < pane.y || r.y > pane.y + pane.h {
                continue;
            }
            let is_sel = sel == Some(i);
            let hov = self.ui.hovered(r);
            let (ic, col) = icon_of(e);
            match self.view {
                View::Grid => {
                    if is_sel {
                        c.round(r, 10, gui::blend(CONTENT_BG, accent, 70));
                    } else if hov {
                        c.round(r, 10, theme::HOVER);
                    }
                    let tile = Rect::new(r.x + 20, r.y + 8, 64, 64);
                    let mut drew = false;
                    if kind_of(e) == "Picture" && e.size < 3 * 1024 * 1024 {
                        let stride = c.w;
                        if let Some(img) = self.thumb(&e.path) {
                            let s = ((64 * 1000) / img.w.max(1)).min((64 * 1000) / img.h.max(1));
                            let (dw, dh) = (img.w * s / 1000, img.h * s / 1000);
                            let cl = c.clip;
                            imgcodec::blit_scaled(c.px, stride, (cl.x, cl.y, cl.w, cl.h), img, (0, 0, img.w, img.h), tile.x + (64 - dw) / 2, tile.y + (64 - dh) / 2, dw, dh, false);
                            drew = true;
                        }
                    }
                    if !drew {
                        c.icon(ic, tile.x + 4, tile.y + 4, 56, col);
                    }
                    let name = gui::ellipsize(&e.name, 12, is_sel, r.w - 8);
                    let tw = gui::text_width(&name, 12, is_sel);
                    c.text(&name, r.x + (r.w - tw) / 2, r.y + 78, 12, is_sel, theme::INK);
                    let sub = if e.is_dir { String::new() } else { human(e.size) };
                    let sw = gui::text_width(&sub, 11, false);
                    c.text(&sub, r.x + (r.w - sw) / 2, r.y + 94, 11, false, theme::DIM);
                }
                View::List => {
                    if is_sel {
                        c.round(r, 7, gui::blend(CONTENT_BG, accent, 70));
                    } else if hov {
                        c.round(r, 7, theme::HOVER);
                    }
                    c.icon(ic, r.x + 8, r.y + 6, 20, col);
                    let label = if active && self.searching { e.path.clone() } else { e.name.clone() };
                    c.text(&gui::ellipsize(&label, 13, false, pane.w * 60 / 100 - 50), r.x + 36, r.y + 8, 13, false, theme::INK);
                    if !e.is_dir {
                        c.text(&human(e.size), pane.x + pane.w * 60 / 100, r.y + 8, 13, false, theme::SUBINK);
                    }
                    c.text(kind_of(e), pane.x + pane.w * 76 / 100, r.y + 8, 13, false, theme::SUBINK);
                }
            }
            // pressing an item may start a drag; folders take drops
            if self.ui.pressed(r) && self.drag.is_none() {
                self.drag = Some(FileDrag { path: e.path.clone(), name: e.name.clone(), is_dir: e.is_dir, from: (self.ui.mx, self.ui.my), active: false });
            }
            let dragged_self = self.drag.as_ref().is_some_and(|d| d.path == e.path);
            if self.dragging() && e.is_dir && !dragged_self && self.ui.hovered(r) {
                c.stroke(r, 10, accent);
                c.stroke(r.inset(1), 9, accent);
                self.drop_to = Some(e.path.clone());
            }
            // one click (or tap) opens; right-click or the arrow keys select
            if self.ui.clicked(r) && !self.dragging() {
                self.active = k;
                self.panes[k].tab().sel = Some(i);
                open = Some(e.clone());
            }
        }
        // a drop on the empty part of a pane lands in that pane's folder
        if self.dragging() && self.drop_to.is_none() && self.ui.hovered(pane) {
            let here = self.panes[k].tab_ref().dir.clone();
            if self.drag.as_ref().is_some_and(|d| parent(&d.path) != here) {
                c.stroke(pane.inset(2), 10, accent);
                self.drop_to = Some(here);
            }
        }
        // click on empty space clears the selection
        if self.ui.clicked(pane) && !entries.iter().enumerate().any(|(i, _)| self.item_rect(pane, i, scroll).contains(self.ui.mx, self.ui.my)) {
            self.panes[k].tab().sel = None;
        }
        self.ui.region = saved_region;
        c.clip = clip;
        if let Some(e) = open {
            self.open(&e);
        }
    }

    fn preview_pane(&mut self, c: &mut Canvas, accent: Rgb) {
        let (w, h) = (c.w, c.h);
        let r = Rect::new(w - PREVIEW_W, TABS_H, PREVIEW_W, h - TABS_H - STATUS_H);
        c.fill(r, theme::SIDEBAR);
        c.fill(Rect::new(r.x, r.y, 1, r.h), theme::BORDER);
        let Some(e) = self.selected() else {
            let dir = self.cur_dir();
            let n = self.shown().len();
            c.icon(Icon::FolderOpen, r.x + (r.w - 64) / 2, r.y + 60, 64, FOLDER);
            let t = if dir.is_empty() { String::from("System") } else { String::from(dir.rsplit('/').next().unwrap_or(&dir)) };
            let tw = gui::text_width(&t, 16, true);
            c.text(&t, r.x + (r.w - tw) / 2, r.y + 140, 16, true, theme::INK);
            let s = format!("{n} items");
            let sw = gui::text_width(&s, 13, false);
            c.text(&s, r.x + (r.w - sw) / 2, r.y + 164, 13, false, theme::DIM);
            let wr = if self.writable_here() { "Writable" } else { "Read-only" };
            let ww = gui::text_width(wr, 12, false);
            c.text(wr, r.x + (r.w - ww) / 2, r.y + 184, 12, false, theme::DIM);
            return;
        };
        let box_ = Rect::new(r.x + 20, r.y + 20, r.w - 40, 180);
        c.round(box_, 12, theme::CARD);
        c.stroke(box_, 12, theme::BORDER);
        let (ic, col) = icon_of(&e);
        let mut drew = false;
        if kind_of(&e) == "Picture" && e.size < 3 * 1024 * 1024 {
            let stride = c.w;
            if let Some(img) = self.thumb(&e.path) {
                let s = (((box_.w - 16) * 1000) / img.w.max(1)).min(((box_.h - 16) * 1000) / img.h.max(1));
                let (dw, dh) = (img.w * s / 1000, img.h * s / 1000);
                imgcodec::blit_scaled(c.px, stride, (box_.x, box_.y, box_.w, box_.h), img, (0, 0, img.w, img.h), box_.x + (box_.w - dw) / 2, box_.y + (box_.h - dh) / 2, dw, dh, false);
                drew = true;
            }
        }
        if !drew && kind_of(&e) == "Text" && e.size < 512 * 1024 {
            if let Ok(d) = fs::read(&e.path) {
                let t = String::from_utf8_lossy(&d);
                for (k, line) in t.lines().take(10).enumerate() {
                    c.text(&gui::ellipsize(line, 12, false, box_.w - 20), box_.x + 10, box_.y + 10 + k as i32 * 16, 12, false, theme::SUBINK);
                }
                drew = true;
            }
        }
        if !drew {
            c.icon(ic, box_.x + (box_.w - 72) / 2, box_.y + (box_.h - 72) / 2, 72, col);
        }
        let mut y = box_.y + box_.h + 16;
        c.text(&gui::ellipsize(&e.name, 15, true, r.w - 40), r.x + 20, y, 15, true, theme::INK);
        y += 26;
        let (size, items) = if e.is_dir { measure(&e.path) } else { (e.size, 1) };
        let facts = [
            ("Kind", String::from(kind_of(&e))),
            ("Size", if e.is_dir { format!("{} in {items} items", human(size)) } else { human(size) }),
            ("Where", if parent(&e.path).is_empty() { String::from("System") } else { parent(&e.path) }),
            ("Access", String::from(if fs::writable(&e.path) { "Read and write" } else { "Read-only" })),
        ];
        for (k, v) in facts {
            c.text(k, r.x + 20, y, 12, false, theme::DIM);
            c.text(&gui::ellipsize(&v, 13, false, r.w - 110), r.x + 90, y, 13, false, theme::INK);
            y += 22;
        }
        y += 8;
        let label = if e.is_dir { "Open" } else if kind_of(&e) == "Program" { "Run" } else { "Open" };
        let b1 = Rect::new(r.x + 20, y, (r.w - 50) / 2, 32);
        let b2 = Rect::new(b1.x + b1.w + 10, y, b1.w, 32);
        if self.ui.button(c, b1, label, true, accent) {
            self.open(&e);
        }
        if !e.is_dir && self.ui.button(c, b2, "View", false, accent) {
            self.view(&e.path);
        }
    }

    fn status_bar(&mut self, c: &mut Canvas) {
        let (w, h) = (c.w, c.h);
        let r = Rect::new(SIDE + 1, h - STATUS_H, w - SIDE - 1, STATUS_H);
        c.fill(r, rgb(244, 245, 248));
        c.fill(Rect::new(r.x, r.y, r.w, 1), SEP);
        let n = self.shown().len();
        let left = if !self.status.is_empty() {
            self.status.clone()
        } else if self.searching {
            format!("{n} results for \"{}\"", self.query)
        } else {
            let sel = self.selected().map_or(String::new(), |e| format!("  -  \"{}\" selected", e.name));
            format!("{n} items{sel}")
        };
        c.text(&gui::ellipsize(&left, 12, false, r.w - 200), r.x + 12, r.y + 8, 12, false, theme::SUBINK);
        let hint = match &self.clip {
            Some(Clip::Copy(_)) => "1 item copied - Ctrl+V to paste",
            Some(Clip::Cut(_)) => "1 item cut - Ctrl+V to move",
            None => "",
        };
        let hw = gui::text_width(hint, 12, false);
        c.text(hint, r.x + r.w - hw - 12, r.y + 8, 12, false, theme::DIM);
    }

    fn draw_modal(&mut self, c: &mut Canvas, accent: Rgb) {
        let (w, h) = (c.w, c.h);
        c.fill_a(Rect::new(0, 0, w, h), 0, 70);
        let mut close = false;
        match &mut self.modal {
            Modal::Name(prompt, text, _) => {
                let r = Rect::new((w - 380) / 2, (h - 150) / 2, 380, 150);
                c.shadow(r, 14);
                c.round(r, 14, theme::CARD);
                c.text(prompt, r.x + 20, r.y + 18, 16, true, theme::INK);
                let f = Rect::new(r.x + 20, r.y + 52, r.w - 40, 34);
                c.round(f, 8, theme::WHITE);
                c.stroke(f, 8, accent);
                let end = c.text(text, f.x + 10, f.y + 9, 14, false, theme::INK);
                c.fill(Rect::new(end + 1, f.y + 8, 2, 18), accent);
                c.text("Enter to confirm, Esc to cancel", r.x + 20, r.y + 104, 12, false, theme::DIM);
            }
            Modal::Confirm(q, _) => {
                let r = Rect::new((w - 420) / 2, (h - 150) / 2, 420, 150);
                c.shadow(r, 14);
                c.round(r, 14, theme::CARD);
                c.icon(Icon::Warning, r.x + 20, r.y + 20, 28, theme::RED);
                c.text(&gui::ellipsize(q, 15, true, r.w - 80), r.x + 60, r.y + 24, 15, true, theme::INK);
                c.text("This can't be undone.", r.x + 60, r.y + 50, 13, false, theme::DIM);
                c.text("Enter: Delete    Esc: Cancel", r.x + 60, r.y + 104, 13, true, theme::SUBINK);
            }
            Modal::Props(path) => {
                let r = Rect::new((w - 440) / 2, (h - 260) / 2, 440, 260);
                c.shadow(r, 14);
                c.round(r, 14, theme::CARD);
                let name = path.rsplit('/').next().unwrap_or(path);
                c.text("Properties", r.x + 20, r.y + 18, 16, true, theme::INK);
                let (size, items) = measure(path);
                let is_dir = fs::size(path).is_err();
                let rows = [
                    ("Name", String::from(name)),
                    ("Location", if parent(path).is_empty() { String::from("System") } else { parent(path) }),
                    ("Kind", String::from(if is_dir { "Folder" } else { "File" })),
                    ("Size", format!("{} ({size} bytes)", human(size))),
                    ("Contains", if is_dir { format!("{} items", items.saturating_sub(0)) } else { String::from("-") }),
                    ("Access", String::from(if fs::writable(path) { "Read and write" } else { "Read-only (system image)" })),
                ];
                for (k, (a, b)) in rows.iter().enumerate() {
                    let y = r.y + 54 + k as i32 * 28;
                    c.text(a, r.x + 20, y, 13, false, theme::DIM);
                    c.text(&gui::ellipsize(b, 13, false, r.w - 140), r.x + 120, y, 13, false, theme::INK);
                }
                c.text("Esc to close", r.x + r.w - 100, r.y + r.h - 28, 12, false, theme::DIM);
            }
            Modal::Viewer(v) => {
                let r = Rect::new(40, 30, w - 80, h - 60);
                c.shadow(r, 14);
                c.round(r, 14, theme::CARD);
                let name = v.path.rsplit('/').next().unwrap_or(&v.path).to_string();
                c.text(&gui::ellipsize(&name, 16, true, r.w - 200), r.x + 20, r.y + 16, 16, true, theme::INK);
                let x = Rect::new(r.x + r.w - 44, r.y + 12, 30, 30);
                c.round_a(x, 8, 0, if self.ui.hovered(x) { 24 } else { 10 });
                c.icon(Icon::X, x.x + 7, x.y + 7, 16, theme::SUBINK);
                if x.contains(self.ui.mx, self.ui.my) && self.ui.double == false && self.ui.down == false && self.ui.last_click_ms != 0 {
                    // handled below via clicked
                }
                let body = Rect::new(r.x + 12, r.y + 52, r.w - 24, r.h - 64);
                let clip = c.clip;
                c.clip = body;
                match &v.kind {
                    ViewKind::Picture(img) => {
                        let s = ((body.w * 1000) / img.w.max(1)).min((body.h * 1000) / img.h.max(1)).min(1000);
                        let (dw, dh) = (img.w * s / 1000, img.h * s / 1000);
                        let stride = c.w;
                        imgcodec::blit_scaled(c.px, stride, (body.x, body.y, body.w, body.h), img, (0, 0, img.w, img.h), body.x + (body.w - dw) / 2, body.y + (body.h - dh) / 2, dw, dh, false);
                        c.clip = clip;
                        c.text(&format!("{} x {}", img.w, img.h), r.x + r.w - 160, r.y + 20, 12, false, theme::DIM);
                    }
                    ViewKind::Text(lines) => {
                        let lh = 18;
                        let max = (lines.len() as i32 * lh - body.h + 20).max(0);
                        v.scroll = v.scroll.min(max);
                        let first = (v.scroll / lh) as usize;
                        for (k, line) in lines.iter().enumerate().skip(first).take((body.h / lh) as usize + 2) {
                            let y = body.y + 8 + k as i32 * lh - v.scroll;
                            c.text(&format!("{:>5}", k + 1), body.x + 4, y, 12, false, theme::DIM);
                            c.text(&gui::ellipsize(line, 13, false, body.w - 70), body.x + 56, y, 13, false, theme::INK);
                        }
                        c.clip = clip;
                        c.text(&format!("{} lines", lines.len()), r.x + r.w - 160, r.y + 20, 12, false, theme::DIM);
                    }
                    ViewKind::Hex(data, total) => {
                        let lh = 18;
                        let rows = data.len().div_ceil(16);
                        let max = (rows as i32 * lh - body.h + 20).max(0);
                        v.scroll = v.scroll.min(max);
                        let first = (v.scroll / lh) as usize;
                        for row in first..(first + (body.h / lh) as usize + 2).min(rows) {
                            let y = body.y + 8 + row as i32 * lh - v.scroll;
                            let chunk = &data[row * 16..((row + 1) * 16).min(data.len())];
                            let mut hex = String::new();
                            let mut asc = String::new();
                            for b in chunk {
                                hex.push_str(&format!("{b:02x} "));
                                asc.push(if (0x20..0x7f).contains(b) { *b as char } else { '.' });
                            }
                            c.text(&format!("{:08x}", row * 16), body.x + 4, y, 12, false, theme::DIM);
                            c.text(&hex, body.x + 90, y, 12, false, theme::INK);
                            c.text(&asc, body.x + 90 + 16 * 22, y, 12, false, theme::SUBINK);
                        }
                        c.clip = clip;
                        c.text(&format!("{} bytes (binary)", total), r.x + r.w - 200, r.y + 20, 12, false, theme::DIM);
                    }
                    ViewKind::Info(rows) => {
                        for (k, (a, b)) in rows.iter().enumerate() {
                            let y = body.y + 20 + k as i32 * 30;
                            c.text(a, body.x + 20, y, 14, false, theme::DIM);
                            c.text(b, body.x + 160, y, 14, true, theme::INK);
                        }
                        c.clip = clip;
                    }
                }
                c.clip = clip;
                self.ui.region = None;
                if self.ui.clicked(x) {
                    close = true;
                }
            }
            Modal::None => {}
        }
        if close {
            self.modal = Modal::None;
        }
    }
}
