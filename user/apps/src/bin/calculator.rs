//! Calculator: a four-function calculator (a user-space GUI app).
//!
//! Mouse or keyboard: digits, `.`, `+ - * x /`, `%`, Enter or `=`,
//! Backspace deletes the last digit, `c` clears. Operations chain left to
//! right like a pocket calculator; pressing `=` again repeats the last
//! operation. The line above the result shows what is being calculated.

#![no_std]
#![no_main]

use libquartz::abi::win;
use libquartz::gui::{self, rgb, theme, Canvas, Event, Icon, Rect, Rgb, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

const W: i32 = 320;
const H: i32 = 492;
const PAD: i32 = 16;
const GAP: i32 = 10;
const KW: i32 = (W - 2 * PAD - 3 * GAP) / 4;
const KH: i32 = 58;
const KEYS_Y: i32 = H - PAD - 5 * KH - 4 * GAP;
const FN_BG: Rgb = rgb(234, 235, 240);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
}

impl Op {
    fn sym(self) -> &'static str {
        match self {
            Op::Add => "+",
            Op::Sub => "\u{2212}",
            Op::Mul => "\u{00d7}",
            Op::Div => "\u{00f7}",
        }
    }
    fn icon(self) -> Icon {
        match self {
            Op::Add => Icon::Plus,
            Op::Sub => Icon::Minus,
            Op::Mul => Icon::X,
            Op::Div => Icon::Divide,
        }
    }
    fn apply(self, a: f64, b: f64) -> Option<f64> {
        let r = match self {
            Op::Add => a + b,
            Op::Sub => a - b,
            Op::Mul => a * b,
            Op::Div => {
                if b == 0.0 {
                    return None;
                }
                a / b
            }
        };
        r.is_finite().then_some(r)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Key {
    Digit(u8),
    Point,
    Op(Op),
    Equals,
    Percent,
    Negate,
    Clear,
    Back,
}

const LAYOUT: [[Key; 4]; 5] = [
    [Key::Clear, Key::Negate, Key::Percent, Key::Op(Op::Div)],
    [Key::Digit(7), Key::Digit(8), Key::Digit(9), Key::Op(Op::Mul)],
    [Key::Digit(4), Key::Digit(5), Key::Digit(6), Key::Op(Op::Sub)],
    [Key::Digit(1), Key::Digit(2), Key::Digit(3), Key::Op(Op::Add)],
    [Key::Digit(0), Key::Digit(0), Key::Point, Key::Equals],
];

struct Calc {
    /// What the display shows / the number being typed.
    entry: String,
    /// The entry was produced by a calculation; the next digit starts over.
    fresh: bool,
    acc: Option<f64>,
    op: Option<Op>,
    /// For repeated `=`.
    last: Option<(Op, f64)>,
    expr: String,
    error: Option<&'static str>,
}

impl Calc {
    fn new() -> Self {
        Calc { entry: String::from("0"), fresh: true, acc: None, op: None, last: None, expr: String::new(), error: None }
    }

    fn value(&self) -> f64 {
        self.entry.parse::<f64>().unwrap_or(0.0)
    }

    fn set_result(&mut self, v: Option<f64>) {
        match v {
            Some(v) => {
                self.entry = plain(v);
                self.fresh = true;
            }
            None => {
                self.error = Some("Cannot divide by zero");
                self.acc = None;
                self.op = None;
                self.last = None;
                self.entry = String::from("0");
                self.fresh = true;
            }
        }
    }

    fn press(&mut self, k: Key) {
        if self.error.is_some() {
            self.error = None;
            self.expr.clear();
            if !matches!(k, Key::Digit(_) | Key::Point) {
                return;
            }
        }
        match k {
            Key::Digit(d) => {
                if self.fresh {
                    self.entry = String::new();
                    self.fresh = false;
                    if self.op.is_none() {
                        self.expr.clear();
                        self.last = None;
                    }
                }
                if self.entry == "0" {
                    self.entry.clear();
                }
                if self.entry.chars().filter(|c| c.is_ascii_digit()).count() < 15 {
                    self.entry.push((b'0' + d) as char);
                }
            }
            Key::Point => {
                if self.fresh {
                    self.entry = String::from("0.");
                    self.fresh = false;
                    if self.op.is_none() {
                        self.expr.clear();
                    }
                } else if !self.entry.contains('.') {
                    self.entry.push('.');
                }
            }
            Key::Back => {
                if !self.fresh {
                    self.entry.pop();
                    if self.entry.is_empty() || self.entry == "-" {
                        self.entry = String::from("0");
                    }
                }
            }
            Key::Negate => {
                if self.entry != "0" {
                    if let Some(rest) = self.entry.strip_prefix('-') {
                        self.entry = String::from(rest);
                    } else {
                        self.entry.insert(0, '-');
                    }
                }
            }
            Key::Percent => {
                let v = self.value();
                // "200 + 10 %" means 10 % of 200, like a pocket calculator.
                let p = match (self.acc, self.op) {
                    (Some(a), Some(Op::Add | Op::Sub)) => a * v / 100.0,
                    _ => v / 100.0,
                };
                self.entry = plain(p);
                self.fresh = true;
            }
            Key::Op(o) => {
                match (self.acc, self.op) {
                    // "2 + 3 x": finish "2 + 3" first.
                    (Some(a), Some(prev)) if !self.fresh => {
                        let r = prev.apply(a, self.value());
                        self.set_result(r);
                        if self.error.is_some() {
                            return;
                        }
                        self.acc = Some(self.value());
                    }
                    // Operator pressed twice in a row: just replace it.
                    (Some(_), Some(_)) => {}
                    _ => self.acc = Some(self.value()),
                }
                self.op = Some(o);
                self.fresh = true;
                self.expr = format!("{} {}", pretty(&plain(self.acc.unwrap_or(0.0))), o.sym());
            }
            Key::Equals => {
                if let (Some(a), Some(o)) = (self.acc, self.op) {
                    let b = self.value();
                    self.expr = format!("{} {} {} =", pretty(&plain(a)), o.sym(), pretty(&plain(b)));
                    self.last = Some((o, b));
                    self.acc = None;
                    self.op = None;
                    let r = o.apply(a, b);
                    self.set_result(r);
                } else if let Some((o, b)) = self.last {
                    let a = self.value();
                    self.expr = format!("{} {} {} =", pretty(&plain(a)), o.sym(), pretty(&plain(b)));
                    let r = o.apply(a, b);
                    self.set_result(r);
                }
            }
            Key::Clear => {
                if !self.fresh && self.entry != "0" {
                    self.entry = String::from("0"); // C: clear the entry only
                } else {
                    *self = Calc::new(); // AC
                }
            }
        }
    }

    fn clear_label(&self) -> &'static str {
        if !self.fresh && self.entry != "0" {
            "C"
        } else {
            "AC"
        }
    }
}

/// Shortest plain representation with at most 12 significant digits.
fn plain(v: f64) -> String {
    if v == 0.0 {
        return String::from("0");
    }
    let a = if v < 0.0 { -v } else { v };
    if !(1e-9..1e15).contains(&a) {
        let s = format!("{:.8e}", v);
        let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
        let m = trim_zeros(m);
        return format!("{m}e{e}");
    }
    let mut int_digits = 1;
    let mut t = a;
    while t >= 10.0 {
        t /= 10.0;
        int_digits += 1;
    }
    let prec = (12 - int_digits).clamp(0, 10) as usize;
    trim_zeros(&format!("{:.*}", prec, v))
}

fn trim_zeros(s: &str) -> String {
    if !s.contains('.') {
        return String::from(s);
    }
    let t = s.trim_end_matches('0').trim_end_matches('.');
    let t = if t == "-0" { "0" } else { t };
    String::from(t)
}

/// Digit grouping and a real minus sign for display.
fn pretty(s: &str) -> String {
    if s.contains('e') {
        return s.replace('-', "\u{2212}");
    }
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s, None),
    };
    let mut out = String::new();
    if neg {
        out.push('\u{2212}');
    }
    for (i, ch) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    out
}

struct App {
    win: Window,
    ui: Ui,
    calc: Calc,
    /// Key last pressed from the keyboard, and when (for visual feedback).
    flash: Option<(Key, u64)>,
}

fn main(_args: Args) -> i32 {
    let win = match Window::open("Calculator", W as u32, H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("calculator: no window service: {}\n", e.name()));
            return 1;
        }
    };
    let mut app = App { win, ui: Ui::default(), calc: Calc::new(), flash: None };
    app.run()
}

fn key_rect(row: usize, col: usize) -> Rect {
    Rect::new(PAD + col as i32 * (KW + GAP), KEYS_Y + row as i32 * (KH + GAP), KW, KH)
}

impl App {
    fn run(&mut self) -> i32 {
        self.frame();
        loop {
            let flashing = self.flash.is_some_and(|(_, t)| process::clock_ms() - t < 140);
            let ev = match self.win.wait(if flashing { Some(40) } else { None }) {
                Ok(e) => e,
                Err(_) => return 0,
            };
            match ev {
                Event::CloseRequested => {
                    self.win.close();
                    return 0;
                }
                Event::Key(k) => {
                    let key = match k {
                        b'0'..=b'9' => Some(Key::Digit(k - b'0')),
                        b'.' | b',' => Some(Key::Point),
                        b'+' => Some(Key::Op(Op::Add)),
                        b'-' => Some(Key::Op(Op::Sub)),
                        b'*' | b'x' | b'X' => Some(Key::Op(Op::Mul)),
                        b'/' => Some(Key::Op(Op::Div)),
                        b'%' => Some(Key::Percent),
                        b'=' | b'\n' => Some(Key::Equals),
                        0x08 => Some(Key::Back),
                        b'c' | b'C' => Some(Key::Clear),
                        b'n' | b'N' => Some(Key::Negate),
                        _ => None,
                    };
                    if let Some(k) = key {
                        self.calc.press(k);
                        self.flash = Some((k, process::clock_ms()));
                    }
                }
                Event::Tick | Event::Settings(_) | Event::Arrow(_) | Event::Wheel(_) => {}
                e => self.ui.event(&e),
            }
            self.frame();
        }
    }

    fn frame(&mut self) {
        let accent = self.win.accent();
        let now = process::clock_ms();
        let mut pressed: Option<Key> = None;
        let hand;
        {
            let ui = &mut self.ui;
            let calc = &self.calc;
            let mut c = self.win.canvas();
            c.clear(theme::BG);

            // expression line and result
            let expr = gui::ellipsize(&calc.expr, 16, false, W - 2 * PAD);
            let ew = gui::text_width(&expr, 16, false);
            c.text(&expr, W - PAD - 4 - ew, 34, 16, false, theme::DIM);
            if let Some(msg) = calc.error {
                let mw = gui::text_width(msg, 22, false);
                c.text(msg, W - PAD - 4 - mw, 92, 22, false, theme::INK);
            } else {
                draw_number(&mut c, &pretty(&calc.entry), W - PAD - 4, 70, W - 2 * PAD - 8);
            }

            for (ri, row) in LAYOUT.iter().enumerate() {
                for (ci, &k) in row.iter().enumerate() {
                    if ri == 4 && ci == 1 {
                        continue; // second half of the wide 0 key
                    }
                    let mut r = key_rect(ri, ci);
                    if ri == 4 && ci == 0 {
                        r.w = KW * 2 + GAP;
                    }
                    if ui.clicked(r) {
                        pressed = Some(k);
                    }
                    let hov = ui.hovered(r);
                    let down = (hov && ui.down) || self.flash.is_some_and(|(fk, t)| fk == k && now - t < 140);
                    let selected = matches!(k, Key::Op(o) if calc.op == Some(o) && calc.fresh);
                    let (bg, fg, border) = match k {
                        Key::Op(_) | Key::Equals if selected => (theme::WHITE, accent, true),
                        Key::Op(_) | Key::Equals => (accent, theme::WHITE, false),
                        Key::Clear | Key::Negate | Key::Percent => (FN_BG, theme::INK, false),
                        _ => (theme::CARD, theme::INK, true),
                    };
                    let bg = if down {
                        gui::blend(bg, 0x000000, 90)
                    } else if hov {
                        gui::blend(bg, if bg == accent { 0xffffff } else { 0x000000 }, 35)
                    } else {
                        bg
                    };
                    c.round(r, 12, bg);
                    if border {
                        c.stroke(r, 12, if selected { accent } else { theme::BORDER });
                    }
                    match k {
                        Key::Digit(d) => {
                            let s = [b'0' + d];
                            let s = core::str::from_utf8(&s).unwrap_or("?");
                            if ri == 4 && ci == 0 {
                                // wide key: label sits over the first column, like the others
                                c.text_centered(s, Rect::new(r.x, r.y, KW, r.h), 22, false, fg);
                            } else {
                                c.text_centered(s, r, 22, false, fg);
                            }
                        }
                        Key::Point => c.text_centered(".", r, 22, true, fg),
                        Key::Clear => c.text_centered(calc.clear_label(), r, 18, true, fg),
                        Key::Negate => c.icon(Icon::PlusMinus, r.x + (r.w - 24) / 2, r.y + (r.h - 24) / 2, 24, fg),
                        Key::Percent => c.icon(Icon::Percent, r.x + (r.w - 24) / 2, r.y + (r.h - 24) / 2, 24, fg),
                        Key::Equals => c.icon(Icon::Equals, r.x + (r.w - 24) / 2, r.y + (r.h - 24) / 2, 24, fg),
                        Key::Op(o) => c.icon(o.icon(), r.x + (r.w - 24) / 2, r.y + (r.h - 24) / 2, 24, fg),
                        Key::Back => {}
                    }
                }
            }
            hand = ui.hover_hand;
            ui.end_frame();
        }
        self.win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        self.win.present();
        if let Some(k) = pressed {
            self.calc.press(k);
            self.frame();
        }
    }
}

/// Right-aligned at `right`; shrinks from 56 to 40 px, then to 28 px, to fit.
fn draw_number(c: &mut Canvas, s: &str, right: i32, y: i32, max: i32) {
    for (size, dy) in [(56, 0), (40, 10), (28, 20)] {
        let w = gui::text_width(s, size, false);
        if w <= max || size == 28 {
            c.text(s, right - w, y + dy, size, false, theme::INK);
            return;
        }
    }
}
