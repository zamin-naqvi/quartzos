//! Calculator: a multi-mode calculator (a user-space GUI app).
//!
//! Modes (tabs along the top, or `[` / `]` on the keyboard):
//!   Basic  four functions, 1/x, x^2, sqrt, %, memory, history
//!   Sci    expression calculator: parentheses, trig (Deg/Rad, Inv), ln, log,
//!          powers, roots, factorial, mod, constants, Ans, live preview
//!   Conv   unit converter (length, mass, temperature, volume, area, speed,
//!          time, data, energy, pressure, power, angle)
//!   Prog   HEX / DEC / OCT / BIN, 8-64 bit words, bitwise ops, shifts
//!   Money  tip splitter, loan payment, sale price + tax, savings growth
//!   Date   difference between dates, add / subtract years, months, days
//!
//! Keyboard: digits, `.`, `+ - * /`, Enter or `=`, Backspace, Esc clears.
//! Basic: `c` clear, `n` negate, `x` multiply, `%`, `r` = 1/x, `q` = sqrt.
//! Prog: `a`-`f`, `& | ^ ~ < >`, `%` = mod.  Forms: Tab/Enter = next field.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use libquartz::abi::win;
use libquartz::gui::{self, rgb, theme, Canvas, Event, Icon, Rect, Rgb, Ui, Window};
use libquartz::prelude::*;

libquartz::entry!(main);

// ───────────────────────────── layout constants ─────────────────────────────

const W: i32 = 360;
const H: i32 = 600;
const PAD: i32 = 12;
const GAP: i32 = 8;
const FN_BG: Rgb = rgb(234, 235, 240);
const RED: Rgb = rgb(196, 43, 28);

const TAB_Y: i32 = 8;
const TAB_H: i32 = 30;
const MEM_Y: i32 = 206;
const MEM_H: i32 = 30;

// Basic: 4 columns x 6 rows
const BKW: i32 = (W - 2 * PAD - 3 * GAP) / 4;
const BKH: i32 = 50;
const BKEYS_Y: i32 = H - PAD - 6 * BKH - 5 * GAP;

// Sci / Prog: 6 columns
const SG: i32 = 6;
const SKW: i32 = (W - 2 * PAD - 5 * SG) / 6;
const SKH: i32 = 44;
const SKEYS_Y: i32 = H - PAD - 7 * SKH - 6 * SG;
const PKH: i32 = 50;
const PEQ_H: i32 = 44;
const PKEYS_Y: i32 = H - PAD - 5 * PKH - 5 * SG - PEQ_H;

// Form keypad (Conv / Money / Date): 4 columns x 4 rows
const FKH: i32 = 46;
const FKEYS_Y: i32 = H - PAD - 4 * FKH - 3 * GAP;

const DIGITS: [&str; 16] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "A", "B", "C", "D", "E", "F"];

fn grid_rect(row: usize, col: usize, y0: i32, kw: i32, kh: i32, gap: i32) -> Rect {
    Rect::new(PAD + col as i32 * (kw + gap), y0 + row as i32 * (kh + gap), kw, kh)
}

// ───────────────────────────────── math ─────────────────────────────────────
// `core` has no sqrt/exp/sin/..., so these are implemented here.

mod fm {
    pub const PI: f64 = 3.141592653589793;
    pub const E: f64 = 2.718281828459045;
    pub const LN2: f64 = 0.6931471805599453;
    pub const LN10: f64 = 2.302585092994046;

    pub fn abs(x: f64) -> f64 {
        if x < 0.0 {
            -x
        } else {
            x
        }
    }

    pub fn floor(x: f64) -> f64 {
        if !x.is_finite() || abs(x) >= 4.5e15 {
            return x;
        }
        let i = x as i64 as f64;
        if i > x {
            i - 1.0
        } else {
            i
        }
    }

    pub fn is_int(x: f64) -> bool {
        x.is_finite() && floor(x) == x
    }

    pub fn sqrt(x: f64) -> f64 {
        if x.is_nan() || x < 0.0 {
            return f64::NAN;
        }
        if x == 0.0 || x == f64::INFINITY {
            return x;
        }
        let mut g = f64::from_bits((x.to_bits() >> 1) + (1023u64 << 51));
        for _ in 0..8 {
            g = 0.5 * (g + x / g);
        }
        g
    }

    pub fn exp(x: f64) -> f64 {
        if x.is_nan() {
            return x;
        }
        if x > 709.0 {
            return f64::INFINITY;
        }
        if x < -708.0 {
            return 0.0;
        }
        let k = floor(x / LN2 + 0.5);
        let r = x - k * LN2;
        let mut term = 1.0;
        let mut sum = 1.0;
        for i in 1..18 {
            term *= r / (i as f64);
            sum += term;
        }
        sum * f64::from_bits(((k as i64 + 1023) as u64) << 52)
    }

    pub fn ln(x: f64) -> f64 {
        if x.is_nan() || x < 0.0 {
            return f64::NAN;
        }
        if x == 0.0 {
            return f64::NEG_INFINITY;
        }
        if x == f64::INFINITY {
            return x;
        }
        let bits = x.to_bits();
        let mut e = ((bits >> 52) & 0x7ff) as i64;
        if e == 0 {
            // subnormal: scale up by 2^52
            return ln(x * 4503599627370496.0) - 52.0 * LN2;
        }
        e -= 1023;
        let mut m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | (1023u64 << 52));
        if m > 1.4142135623730951 {
            m *= 0.5;
            e += 1;
        }
        let s = (m - 1.0) / (m + 1.0);
        let s2 = s * s;
        let mut term = s;
        let mut sum = 0.0;
        let mut i = 1.0;
        for _ in 0..14 {
            sum += term / i;
            term *= s2;
            i += 2.0;
        }
        2.0 * sum + (e as f64) * LN2
    }

    pub fn sin(x: f64) -> f64 {
        if !x.is_finite() || abs(x) > 1.0e12 {
            return f64::NAN;
        }
        let k = floor(x / (2.0 * PI) + 0.5);
        let mut r = x - k * 2.0 * PI;
        if r > PI / 2.0 {
            r = PI - r;
        } else if r < -PI / 2.0 {
            r = -PI - r;
        }
        let r2 = r * r;
        let mut term = r;
        let mut sum = r;
        let mut n = 1.0;
        for _ in 0..12 {
            term *= -r2 / ((n + 1.0) * (n + 2.0));
            sum += term;
            n += 2.0;
        }
        sum
    }

    pub fn cos(x: f64) -> f64 {
        sin(x + PI / 2.0)
    }

    pub fn atan(x: f64) -> f64 {
        if x.is_nan() {
            return x;
        }
        let neg = x < 0.0;
        let mut a = abs(x);
        if a == f64::INFINITY {
            return if neg { -PI / 2.0 } else { PI / 2.0 };
        }
        let mut inv = false;
        if a > 1.0 {
            a = 1.0 / a;
            inv = true;
        }
        let mut add = 0.0;
        if a > 0.2679491924311227 {
            let s3 = 1.7320508075688772;
            a = (a * s3 - 1.0) / (a + s3);
            add = PI / 6.0;
        }
        let a2 = a * a;
        let mut term = a;
        let mut sum = 0.0;
        let mut i = 1.0;
        for _ in 0..16 {
            sum += term / i;
            term = -term * a2;
            i += 2.0;
        }
        let mut r = add + sum;
        if inv {
            r = PI / 2.0 - r;
        }
        if neg {
            -r
        } else {
            r
        }
    }

    pub fn asin(x: f64) -> Option<f64> {
        if x.is_nan() || x > 1.0 || x < -1.0 {
            return None;
        }
        if x == 1.0 {
            return Some(PI / 2.0);
        }
        if x == -1.0 {
            return Some(-PI / 2.0);
        }
        Some(atan(x / sqrt(1.0 - x * x)))
    }

    pub fn acos(x: f64) -> Option<f64> {
        asin(x).map(|a| PI / 2.0 - a)
    }

    pub fn powi(x: f64, n: i64) -> f64 {
        let mut e = n.unsigned_abs();
        let mut b = x;
        let mut r = 1.0;
        while e > 0 {
            if e & 1 == 1 {
                r *= b;
            }
            b *= b;
            e >>= 1;
        }
        if n < 0 {
            1.0 / r
        } else {
            r
        }
    }

    pub fn pow(x: f64, y: f64) -> Option<f64> {
        if y == 0.0 {
            return Some(1.0);
        }
        if x == 0.0 {
            return if y > 0.0 { Some(0.0) } else { None };
        }
        if is_int(y) && abs(y) <= 1.0e9 {
            let r = powi(x, y as i64);
            return if r.is_finite() { Some(r) } else { None };
        }
        if x < 0.0 {
            return None;
        }
        let r = exp(y * ln(x));
        if r.is_finite() {
            Some(r)
        } else {
            None
        }
    }

    pub fn cbrt(x: f64) -> f64 {
        if x == 0.0 || !x.is_finite() {
            return x;
        }
        let a = abs(x);
        let mut g = exp(ln(a) / 3.0);
        g -= (g * g * g - a) / (3.0 * g * g);
        if x < 0.0 {
            -g
        } else {
            g
        }
    }

    pub fn factorial(x: f64) -> Option<f64> {
        if x < 0.0 || !is_int(x) || x > 170.0 {
            return None;
        }
        let mut r = 1.0;
        let mut i = 2.0;
        while i <= x {
            r *= i;
            i += 1.0;
        }
        Some(r)
    }
}

// ─────────────────────────── number formatting ──────────────────────────────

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

/// A result in the form the expression parser reads back ("1E-7").
fn sci_num(v: f64) -> String {
    plain(v).replace('e', "E")
}

fn pretty_expr(s: &str) -> String {
    let mut o = String::new();
    for ch in s.chars() {
        match ch {
            '*' => o.push('\u{00d7}'),
            '/' => o.push('\u{00f7}'),
            '-' => o.push('\u{2212}'),
            other => o.push(other),
        }
    }
    o
}

/// Group digits with spaces every `n` characters from the right (ASCII only).
fn group(s: &str, n: usize) -> String {
    let len = s.len();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (len - i) % n == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

fn money(v: f64) -> String {
    if !v.is_finite() {
        return String::from("-");
    }
    let a = fm::abs(v);
    if a >= 1.0e15 {
        return pretty(&plain(v));
    }
    let cents = fm::floor(a * 100.0 + 0.5) as u64;
    let int = cents / 100;
    let frac = cents % 100;
    let digits = format!("{}", int);
    let n = digits.len();
    let mut out = String::new();
    if v < 0.0 && cents != 0 {
        out.push('\u{2212}');
    }
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (n - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.push_str(&format!(".{:02}", frac));
    out
}

fn plural(n: i64, word: &str) -> String {
    if n == 1 || n == -1 {
        format!("{} {}", n, word)
    } else {
        format!("{} {}s", n, word)
    }
}

/// Keep the right-hand end of `s`, with ".." in front, so it fits `max` px.
fn fit_left(s: &str, size: i32, bold: bool, max: i32) -> String {
    if gui::text_width(s, size, bold) <= max {
        return String::from(s);
    }
    for (i, _) in s.char_indices() {
        let cand = format!("..{}", &s[i..]);
        if gui::text_width(&cand, size, bold) <= max {
            return cand;
        }
    }
    String::from("..")
}

/// Right-aligned at `right`; uses the first size in `sizes` that fits `max`.
fn right_text(c: &mut Canvas, s: &str, right: i32, y: i32, max: i32, sizes: &[i32], bold: bool, col: Rgb) {
    let top = sizes[0];
    let mut chosen = sizes[sizes.len() - 1];
    for &sz in sizes {
        if gui::text_width(s, sz, bold) <= max {
            chosen = sz;
            break;
        }
    }
    let txt = if gui::text_width(s, chosen, bold) > max {
        fit_left(s, chosen, bold, max)
    } else {
        String::from(s)
    };
    let w = gui::text_width(&txt, chosen, bold);
    c.text(&txt, right - w, y + (top - chosen) * 2 / 3, chosen, bold, col);
}

// ───────────────────────────── Basic calculator ─────────────────────────────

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
    fn apply(self, a: f64, b: f64) -> Result<f64, &'static str> {
        let r = match self {
            Op::Add => a + b,
            Op::Sub => a - b,
            Op::Mul => a * b,
            Op::Div => {
                if b == 0.0 {
                    return Err("Cannot divide by zero");
                }
                a / b
            }
        };
        if r.is_finite() {
            Ok(r)
        } else {
            Err("Overflow")
        }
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
    Recip,
    Square,
    Root,
}

const LAYOUT: [[Key; 4]; 6] = [
    [Key::Recip, Key::Square, Key::Root, Key::Back],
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
    /// The entry is a usable operand (percent, MR, 1/x ...) but a digit replaces it.
    overwrite: bool,
    acc: Option<f64>,
    op: Option<Op>,
    /// For repeated `=`.
    last: Option<(Op, f64)>,
    expr: String,
    error: Option<&'static str>,
    /// A finished calculation, picked up by the app for the history list.
    done: Option<(String, String)>,
}

impl Calc {
    fn new() -> Self {
        Calc {
            entry: String::from("0"),
            fresh: true,
            overwrite: false,
            acc: None,
            op: None,
            last: None,
            expr: String::new(),
            error: None,
            done: None,
        }
    }

    fn value(&self) -> f64 {
        self.entry.parse::<f64>().unwrap_or(0.0)
    }

    fn fail(&mut self, msg: &'static str) {
        self.error = Some(msg);
        self.acc = None;
        self.op = None;
        self.last = None;
        self.entry = String::from("0");
        self.fresh = true;
        self.overwrite = false;
    }

    fn set_result(&mut self, v: Result<f64, &'static str>) {
        match v {
            Ok(v) => {
                self.entry = plain(v);
                self.fresh = true;
                self.overwrite = false;
            }
            Err(e) => self.fail(e),
        }
    }

    /// Put a value in the entry (memory recall, history).
    fn load(&mut self, v: f64) {
        self.error = None;
        self.entry = plain(v);
        self.fresh = false;
        self.overwrite = true;
    }

    fn begin_number(&mut self) {
        if self.fresh || self.overwrite {
            self.entry.clear();
            if self.op.is_none() {
                self.expr.clear();
                self.last = None;
            }
            self.fresh = false;
            self.overwrite = false;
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
                self.begin_number();
                if self.entry == "0" {
                    self.entry.clear();
                }
                if self.entry.chars().filter(|c| c.is_ascii_digit()).count() < 15 {
                    self.entry.push((b'0' + d) as char);
                }
            }
            Key::Point => {
                if self.fresh || self.overwrite {
                    self.begin_number();
                    self.entry = String::from("0.");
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
                self.fresh = false;
                self.overwrite = true;
            }
            Key::Recip | Key::Square | Key::Root => {
                let v = self.value();
                let res = match k {
                    Key::Recip => {
                        if v == 0.0 {
                            Err("Cannot divide by zero")
                        } else {
                            Ok(1.0 / v)
                        }
                    }
                    Key::Square => Ok(v * v),
                    _ => {
                        if v < 0.0 {
                            Err("Invalid input")
                        } else {
                            Ok(fm::sqrt(v))
                        }
                    }
                };
                match res {
                    Ok(r) if r.is_finite() => {
                        if self.op.is_none() {
                            let a = pretty(&plain(v));
                            self.expr = match k {
                                Key::Recip => format!("1/({a})"),
                                Key::Square => format!("sqr({a})"),
                                _ => format!("sqrt({a})"),
                            };
                        }
                        self.entry = plain(r);
                        self.fresh = false;
                        self.overwrite = true;
                    }
                    Ok(_) => self.fail("Overflow"),
                    Err(e) => self.fail(e),
                }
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
                self.overwrite = false;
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
                } else {
                    return;
                }
                if self.error.is_none() {
                    self.done = Some((self.expr.clone(), pretty(&self.entry)));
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

// ─────────────────────────── Scientific calculator ──────────────────────────

type Res = Result<f64, &'static str>;

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    deg: bool,
    ans: f64,
}

fn to_rad(x: f64, deg: bool) -> f64 {
    if deg {
        (x - 360.0 * fm::floor(x / 360.0)) * fm::PI / 180.0
    } else {
        x
    }
}
fn snap(x: f64) -> f64 {
    if fm::abs(x) < 1e-15 {
        0.0
    } else {
        x
    }
}
fn f_sin(x: f64, deg: bool) -> Option<f64> {
    let r = fm::sin(to_rad(x, deg));
    if r.is_nan() {
        None
    } else {
        Some(snap(r))
    }
}
fn f_cos(x: f64, deg: bool) -> Option<f64> {
    let r = fm::cos(to_rad(x, deg));
    if r.is_nan() {
        None
    } else {
        Some(snap(r))
    }
}
fn f_tan(x: f64, deg: bool) -> Option<f64> {
    let a = to_rad(x, deg);
    let c = snap(fm::cos(a));
    let s = fm::sin(a);
    if c.is_nan() || s.is_nan() || c == 0.0 {
        None
    } else {
        Some(snap(s / c))
    }
}
fn f_asin(x: f64, deg: bool) -> Option<f64> {
    let r = fm::asin(x)?;
    Some(if deg { r * 180.0 / fm::PI } else { r })
}
fn f_acos(x: f64, deg: bool) -> Option<f64> {
    let r = fm::acos(x)?;
    Some(if deg { r * 180.0 / fm::PI } else { r })
}
fn f_atan(x: f64, deg: bool) -> Option<f64> {
    let r = fm::atan(x);
    Some(if deg { r * 180.0 / fm::PI } else { r })
}
fn f_ln(x: f64, _d: bool) -> Option<f64> {
    if x > 0.0 {
        Some(fm::ln(x))
    } else {
        None
    }
}
fn f_log(x: f64, _d: bool) -> Option<f64> {
    if x > 0.0 {
        Some(fm::ln(x) / fm::LN10)
    } else {
        None
    }
}
fn f_sqrt(x: f64, _d: bool) -> Option<f64> {
    if x >= 0.0 {
        Some(fm::sqrt(x))
    } else {
        None
    }
}
fn f_cbrt(x: f64, _d: bool) -> Option<f64> {
    Some(fm::cbrt(x))
}
fn f_abs(x: f64, _d: bool) -> Option<f64> {
    Some(fm::abs(x))
}
fn f_exp(x: f64, _d: bool) -> Option<f64> {
    let r = fm::exp(x);
    if r.is_finite() {
        Some(r)
    } else {
        None
    }
}

impl<'a> Parser<'a> {
    fn peek(&mut self) -> Option<u8> {
        while self.i < self.s.len() && self.s[self.i] == b' ' {
            self.i += 1;
        }
        self.s.get(self.i).copied()
    }

    fn at_word(&self, w: &[u8]) -> bool {
        self.s[self.i..].starts_with(w)
    }

    fn expr(&mut self) -> Res {
        let mut v = self.term()?;
        loop {
            match self.peek() {
                Some(b'+') => {
                    self.i += 1;
                    v += self.term()?;
                }
                Some(b'-') => {
                    self.i += 1;
                    v -= self.term()?;
                }
                _ => return Ok(v),
            }
        }
    }

    fn term(&mut self) -> Res {
        let mut v = self.unary()?;
        loop {
            match self.peek() {
                Some(b'*') => {
                    self.i += 1;
                    v *= self.unary()?;
                }
                Some(b'/') => {
                    self.i += 1;
                    let d = self.unary()?;
                    if d == 0.0 {
                        return Err("Cannot divide by zero");
                    }
                    v /= d;
                }
                Some(b'm') if self.at_word(b"mod") => {
                    self.i += 3;
                    let d = self.unary()?;
                    if d == 0.0 {
                        return Err("Cannot divide by zero");
                    }
                    v -= d * fm::floor(v / d);
                }
                // implicit multiplication: 2pi, 3(4+1), 2sin(30)
                Some(c) if c.is_ascii_digit() || c == b'.' || c == b'(' || c.is_ascii_alphabetic() => {
                    v *= self.unary()?;
                }
                _ => return Ok(v),
            }
        }
    }

    fn unary(&mut self) -> Res {
        match self.peek() {
            Some(b'-') => {
                self.i += 1;
                Ok(-self.unary()?)
            }
            Some(b'+') => {
                self.i += 1;
                self.unary()
            }
            _ => self.power(),
        }
    }

    fn power(&mut self) -> Res {
        let base = self.postfix()?;
        if self.peek() == Some(b'^') {
            self.i += 1;
            let e = self.unary()?;
            return fm::pow(base, e).ok_or("Invalid input");
        }
        Ok(base)
    }

    fn postfix(&mut self) -> Res {
        let mut v = self.primary()?;
        loop {
            match self.peek() {
                Some(b'!') => {
                    self.i += 1;
                    v = fm::factorial(v).ok_or("Invalid input")?;
                }
                Some(b'%') => {
                    self.i += 1;
                    v /= 100.0;
                }
                _ => return Ok(v),
            }
        }
    }

    fn primary(&mut self) -> Res {
        match self.peek() {
            Some(b'(') => {
                self.i += 1;
                let v = self.expr()?;
                if self.peek() == Some(b')') {
                    self.i += 1; // a missing ")" at the very end is closed for you
                }
                Ok(v)
            }
            Some(c) if c.is_ascii_digit() || c == b'.' => self.number(),
            Some(c) if c.is_ascii_alphabetic() => self.ident(),
            _ => Err("Invalid expression"),
        }
    }

    fn number(&mut self) -> Res {
        let st = self.i;
        let len = self.s.len();
        let mut dot = false;
        while self.i < len {
            let c = self.s[self.i];
            if c.is_ascii_digit() {
                self.i += 1;
            } else if c == b'.' && !dot {
                dot = true;
                self.i += 1;
            } else {
                break;
            }
        }
        // exponent written with a capital E (results are fed back this way)
        if self.i < len && self.s[self.i] == b'E' {
            let mut j = self.i + 1;
            if j < len && (self.s[j] == b'+' || self.s[j] == b'-') {
                j += 1;
            }
            if j < len && self.s[j].is_ascii_digit() {
                while j < len && self.s[j].is_ascii_digit() {
                    j += 1;
                }
                self.i = j;
            }
        }
        let t = core::str::from_utf8(&self.s[st..self.i]).map_err(|_| "Invalid expression")?;
        t.parse::<f64>().map_err(|_| "Invalid expression")
    }

    fn ident(&mut self) -> Res {
        let st = self.i;
        while self.i < self.s.len() && self.s[self.i].is_ascii_alphabetic() {
            self.i += 1;
        }
        let name = &self.s[st..self.i];
        match name {
            b"pi" => return Ok(fm::PI),
            b"e" => return Ok(fm::E),
            b"ans" => return Ok(self.ans),
            _ => {}
        }
        let f: fn(f64, bool) -> Option<f64> = match name {
            b"sin" => f_sin,
            b"cos" => f_cos,
            b"tan" => f_tan,
            b"asin" => f_asin,
            b"acos" => f_acos,
            b"atan" => f_atan,
            b"ln" => f_ln,
            b"log" => f_log,
            b"sqrt" => f_sqrt,
            b"cbrt" => f_cbrt,
            b"abs" => f_abs,
            b"exp" => f_exp,
            _ => return Err("Unknown function"),
        };
        // sin(30)^2 is (sin 30)^2; "sin 30" with no brackets takes what follows.
        let arg = if self.peek() == Some(b'(') { self.primary()? } else { self.unary()? };
        f(arg, self.deg).ok_or("Invalid input")
    }
}

fn evaluate(s: &str, deg: bool, ans: f64) -> Res {
    let mut p = Parser { s: s.as_bytes(), i: 0, deg, ans };
    if p.peek().is_none() {
        return Err("Empty");
    }
    let v = p.expr()?;
    if p.peek().is_some() {
        return Err("Invalid expression");
    }
    if v.is_finite() {
        Ok(v)
    } else {
        Err("Overflow")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SKey {
    /// label, text inserted into the expression
    Ins(&'static str, &'static str),
    /// label, text, inverse label, inverse text
    Dual(&'static str, &'static str, &'static str, &'static str),
    Inv,
    Deg,
    Back,
    Clear,
    Equals,
}

const fn k(l: &'static str, t: &'static str) -> SKey {
    SKey::Ins(l, t)
}
const fn dual(a: &'static str, at: &'static str, b: &'static str, bt: &'static str) -> SKey {
    SKey::Dual(a, at, b, bt)
}

const SLAYOUT: [[SKey; 6]; 7] = [
    [SKey::Inv, SKey::Deg, k("(", "("), k(")", ")"), SKey::Back, SKey::Clear],
    [
        dual("sin", "sin(", "asin", "asin("),
        dual("cos", "cos(", "acos", "acos("),
        dual("tan", "tan(", "atan", "atan("),
        dual("ln", "ln(", "e^x", "e^"),
        dual("log", "log(", "10^x", "10^"),
        k("n!", "!"),
    ],
    [k("x^2", "^2"), k("sqrt", "sqrt("), k("x^y", "^"), k("1/x", "1/("), k("abs", "abs("), k("mod", " mod ")],
    [k("pi", "pi"), k("7", "7"), k("8", "8"), k("9", "9"), k("\u{00f7}", "/"), k("Ans", "ans")],
    [k("e", "e"), k("4", "4"), k("5", "5"), k("6", "6"), k("\u{00d7}", "*"), k("%", "%")],
    [k("cbrt", "cbrt("), k("1", "1"), k("2", "2"), k("3", "3"), k("\u{2212}", "-"), k("EE", "*10^")],
    [k("x^3", "^3"), k("0", "0"), k(".", "."), k("(-)", "-"), k("+", "+"), SKey::Equals],
];

struct Sci {
    expr: String,
    deg: bool,
    inv: bool,
    ans: f64,
    /// Showing the result of the expression.
    done: Option<f64>,
    error: Option<&'static str>,
    completed: Option<(String, String)>,
}

impl Sci {
    fn new() -> Self {
        Sci { expr: String::new(), deg: true, inv: false, ans: 0.0, done: None, error: None, completed: None }
    }

    fn insert(&mut self, t: &str) {
        self.error = None;
        if let Some(v) = self.done.take() {
            let tt = t.trim_start();
            let cont = ["+", "-", "*", "/", "^", "!", "%", "mod"].iter().any(|p| tt.starts_with(*p));
            if cont {
                self.expr = sci_num(v);
            } else {
                self.expr.clear();
            }
        }
        if self.expr.len() < 120 {
            self.expr.push_str(t);
        }
    }

    fn back(&mut self) {
        self.error = None;
        if self.done.take().is_some() {
            return;
        }
        if let Some(ch) = self.expr.pop() {
            if ch == '(' || ch.is_ascii_alphabetic() {
                while self.expr.chars().last().is_some_and(|c| c.is_ascii_alphabetic()) {
                    self.expr.pop();
                }
            }
            while self.expr.ends_with(' ') {
                self.expr.pop();
            }
        }
    }

    fn clear(&mut self) {
        self.expr.clear();
        self.done = None;
        self.error = None;
        self.inv = false;
    }

    fn equals(&mut self) {
        if self.done.is_some() || self.expr.trim().is_empty() {
            return;
        }
        match evaluate(&self.expr, self.deg, self.ans) {
            Ok(v) => {
                self.ans = v;
                self.done = Some(v);
                self.completed = Some((format!("{} =", pretty_expr(&self.expr)), pretty(&plain(v))));
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn current(&self) -> Option<f64> {
        if let Some(v) = self.done {
            Some(v)
        } else if self.expr.trim().is_empty() {
            None
        } else {
            evaluate(&self.expr, self.deg, self.ans).ok()
        }
    }
}

fn sci_style(k: SKey, inv: bool) -> Style {
    match k {
        SKey::Equals => Style::Accent,
        SKey::Inv => {
            if inv {
                Style::Outline
            } else {
                Style::Func
            }
        }
        SKey::Deg | SKey::Back | SKey::Clear | SKey::Dual(..) => Style::Func,
        SKey::Ins(l, _) => {
            if matches!(l, "\u{00f7}" | "\u{00d7}" | "\u{2212}" | "+") {
                Style::Accent
            } else if l == "." || (l.len() == 1 && l.as_bytes()[0].is_ascii_digit()) {
                Style::Num
            } else {
                Style::Func
            }
        }
    }
}

fn sci_face(k: SKey, inv: bool, deg: bool) -> Face<'static> {
    match k {
        SKey::Ins(l, _) => {
            let big = l.len() == 1 || matches!(l, "\u{00f7}" | "\u{00d7}" | "\u{2212}");
            Face::Text(l, if big { 20 } else { 14 }, !big)
        }
        SKey::Dual(a, _, b, _) => Face::Text(if inv { b } else { a }, 14, true),
        SKey::Inv => Face::Text("Inv", 14, true),
        SKey::Deg => Face::Text(if deg { "Deg" } else { "Rad" }, 14, true),
        SKey::Back => Face::Text("DEL", 13, true),
        SKey::Clear => Face::Text("AC", 15, true),
        SKey::Equals => Face::Icon(Icon::Equals),
    }
}

fn sci_cell(t: &str) -> Option<(usize, usize)> {
    for (r, row) in SLAYOUT.iter().enumerate() {
        for (c, key) in row.iter().enumerate() {
            if let SKey::Ins(_, x) = key {
                if *x == t {
                    return Some((r, c));
                }
            }
        }
    }
    None
}

// ─────────────────────────── Programmer calculator ──────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum POp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    And,
    Or,
    Xor,
    Shl,
    Shr,
}

impl POp {
    fn sym(self) -> &'static str {
        match self {
            POp::Add => "+",
            POp::Sub => "\u{2212}",
            POp::Mul => "\u{00d7}",
            POp::Div => "\u{00f7}",
            POp::Mod => "mod",
            POp::And => "AND",
            POp::Or => "OR",
            POp::Xor => "XOR",
            POp::Shl => "<<",
            POp::Shr => ">>",
        }
    }
    fn apply(self, a: i64, b: i64, bits: u32) -> Result<i64, &'static str> {
        let r = match self {
            POp::Add => a.wrapping_add(b),
            POp::Sub => a.wrapping_sub(b),
            POp::Mul => a.wrapping_mul(b),
            POp::Div => {
                if b == 0 {
                    return Err("Cannot divide by zero");
                }
                a.wrapping_div(b)
            }
            POp::Mod => {
                if b == 0 {
                    return Err("Cannot divide by zero");
                }
                a.wrapping_rem(b)
            }
            POp::And => a & b,
            POp::Or => a | b,
            POp::Xor => a ^ b,
            POp::Shl => {
                if b < 0 || b >= bits as i64 {
                    0
                } else {
                    ((a as u64) << b as u32) as i64
                }
            }
            POp::Shr => {
                if b < 0 || b >= bits as i64 {
                    if a < 0 {
                        -1
                    } else {
                        0
                    }
                } else {
                    a >> b
                }
            }
        };
        Ok(wrap(r, bits))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PKey {
    Digit(u8),
    Op(POp),
    Not,
    Neg,
    Equals,
    Clear,
    Back,
}

const fn po(o: POp) -> PKey {
    PKey::Op(o)
}
const fn pd(d: u8) -> PKey {
    PKey::Digit(d)
}

const PLAYOUT: [[PKey; 6]; 5] = [
    [po(POp::And), po(POp::Or), po(POp::Xor), PKey::Not, po(POp::Shl), po(POp::Shr)],
    [pd(10), pd(11), pd(7), pd(8), pd(9), po(POp::Div)],
    [pd(12), pd(13), pd(4), pd(5), pd(6), po(POp::Mul)],
    [pd(14), pd(15), pd(1), pd(2), pd(3), po(POp::Sub)],
    [po(POp::Mod), PKey::Neg, pd(0), PKey::Back, PKey::Clear, po(POp::Add)],
];

/// Sign-extend `v` from a word of `bits` bits.
fn wrap(v: i64, bits: u32) -> i64 {
    if bits >= 64 {
        v
    } else {
        let s = 64 - bits;
        (v << s) >> s
    }
}

fn fmt_val(v: i64, bits: u32, base: u32) -> String {
    let mask = if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 };
    let u = (v as u64) & mask;
    match base {
        16 => format!("{:X}", u),
        8 => format!("{:o}", u),
        2 => format!("{:b}", u),
        _ => format!("{}", v),
    }
}

fn prog_text(v: i64, bits: u32, base: u32) -> String {
    let s = fmt_val(v, bits, base);
    match base {
        16 => group(&s, 4),
        8 => group(&s, 3),
        2 => group(&s, 4),
        _ => pretty(&s),
    }
}

struct Prog {
    cur: i64,
    /// The next digit starts a new number.
    new_entry: bool,
    /// An operand has been supplied since the last operator.
    entered: bool,
    acc: Option<i64>,
    op: Option<POp>,
    base: u32,
    bits: u32,
    expr: String,
    error: Option<&'static str>,
    done: Option<(String, String)>,
}

impl Prog {
    fn new() -> Self {
        Prog {
            cur: 0,
            new_entry: true,
            entered: false,
            acc: None,
            op: None,
            base: 10,
            bits: 64,
            expr: String::new(),
            error: None,
            done: None,
        }
    }

    fn fmt(&self, v: i64) -> String {
        let s = fmt_val(v, self.bits, self.base);
        match self.base {
            16 => format!("0x{s}"),
            8 => format!("0o{s}"),
            2 => format!("0b{s}"),
            _ => s,
        }
    }

    fn fail(&mut self, e: &'static str) {
        self.error = Some(e);
        self.acc = None;
        self.op = None;
        self.cur = 0;
        self.new_entry = true;
        self.entered = false;
    }

    fn cycle_bits(&mut self) {
        self.bits = match self.bits {
            64 => 32,
            32 => 16,
            16 => 8,
            _ => 64,
        };
        self.cur = wrap(self.cur, self.bits);
        if let Some(a) = self.acc {
            self.acc = Some(wrap(a, self.bits));
        }
    }

    fn press(&mut self, key: PKey) {
        if self.error.is_some() {
            self.error = None;
            self.expr.clear();
            if !matches!(key, PKey::Digit(_)) {
                return;
            }
        }
        match key {
            PKey::Digit(d) => {
                if (d as u32) >= self.base {
                    return;
                }
                if self.new_entry {
                    self.cur = 0;
                    self.new_entry = false;
                    if self.op.is_none() {
                        self.expr.clear();
                    }
                }
                self.cur = wrap(self.cur.wrapping_mul(self.base as i64).wrapping_add(d as i64), self.bits);
                self.entered = true;
            }
            PKey::Back => {
                if !self.new_entry {
                    self.cur /= self.base as i64;
                }
            }
            PKey::Neg => {
                self.cur = wrap(self.cur.wrapping_neg(), self.bits);
                self.new_entry = true;
                self.entered = true;
            }
            PKey::Not => {
                self.cur = wrap(!self.cur, self.bits);
                self.new_entry = true;
                self.entered = true;
            }
            PKey::Op(o) => {
                if let (Some(a), Some(prev)) = (self.acc, self.op) {
                    if self.entered {
                        match prev.apply(a, self.cur, self.bits) {
                            Ok(r) => {
                                self.cur = r;
                                self.acc = Some(r);
                            }
                            Err(e) => {
                                self.fail(e);
                                return;
                            }
                        }
                    }
                } else {
                    self.acc = Some(self.cur);
                }
                self.op = Some(o);
                self.entered = false;
                self.new_entry = true;
                self.expr = format!("{} {}", self.fmt(self.acc.unwrap_or(0)), o.sym());
            }
            PKey::Equals => {
                if let (Some(a), Some(o)) = (self.acc, self.op) {
                    let b = self.cur;
                    let text = format!("{} {} {} =", self.fmt(a), o.sym(), self.fmt(b));
                    self.acc = None;
                    self.op = None;
                    self.entered = false;
                    self.new_entry = true;
                    match o.apply(a, b, self.bits) {
                        Ok(r) => {
                            self.cur = r;
                            self.done = Some((text.clone(), self.fmt(r)));
                            self.expr = text;
                        }
                        Err(e) => self.fail(e),
                    }
                }
            }
            PKey::Clear => {
                self.cur = 0;
                self.new_entry = true;
                self.entered = false;
                self.acc = None;
                self.op = None;
                self.expr.clear();
            }
        }
    }
}

// ───────────────────────────── form entries ─────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum FKey {
    Digit(u8),
    Point,
    Neg,
    Back,
    Clear,
    Next,
}

const FLAYOUT: [[FKey; 4]; 4] = [
    [FKey::Digit(7), FKey::Digit(8), FKey::Digit(9), FKey::Back],
    [FKey::Digit(4), FKey::Digit(5), FKey::Digit(6), FKey::Clear],
    [FKey::Digit(1), FKey::Digit(2), FKey::Digit(3), FKey::Next],
    [FKey::Digit(0), FKey::Digit(0), FKey::Point, FKey::Neg],
];

struct NumEntry {
    s: String,
    /// The next digit replaces the whole value.
    fresh: bool,
}

impl NumEntry {
    fn new(s: &str) -> Self {
        NumEntry { s: String::from(s), fresh: true }
    }

    fn value(&self) -> f64 {
        self.s.parse::<f64>().unwrap_or(0.0)
    }

    fn press(&mut self, key: FKey, point: bool, neg: bool) {
        match key {
            FKey::Digit(d) => {
                if self.fresh {
                    let negative = self.s.starts_with('-');
                    self.s.clear();
                    if negative {
                        self.s.push('-');
                    }
                    self.fresh = false;
                }
                if self.s == "0" {
                    self.s.clear();
                } else if self.s == "-0" {
                    self.s = String::from("-");
                }
                if self.s.chars().filter(|c| c.is_ascii_digit()).count() < 15 {
                    self.s.push((b'0' + d) as char);
                }
            }
            FKey::Point => {
                if point {
                    if self.fresh {
                        self.s = String::from("0.");
                        self.fresh = false;
                    } else if !self.s.contains('.') {
                        if self.s.is_empty() || self.s == "-" {
                            self.s.push('0');
                        }
                        self.s.push('.');
                    }
                }
            }
            FKey::Neg => {
                if neg {
                    let t = if let Some(r) = self.s.strip_prefix('-') {
                        String::from(r)
                    } else {
                        format!("-{}", self.s)
                    };
                    self.s = t;
                }
            }
            FKey::Back => {
                self.fresh = false;
                self.s.pop();
                if self.s.is_empty() || self.s == "-" {
                    self.s = String::from("0");
                }
            }
            FKey::Clear => {
                self.s = String::from("0");
                self.fresh = false;
            }
            FKey::Next => {}
        }
    }
}

struct Form {
    e: Vec<NumEntry>,
    focus: usize,
}

impl Form {
    fn new(defaults: &[&str]) -> Self {
        let mut e = Vec::new();
        for d in defaults {
            e.push(NumEntry::new(d));
        }
        Form { e, focus: 0 }
    }

    fn press(&mut self, key: FKey, point: bool, neg: bool) {
        if key == FKey::Next {
            self.focus = (self.focus + 1) % self.e.len();
            self.e[self.focus].fresh = true;
        } else {
            self.e[self.focus].press(key, point, neg);
        }
    }

    fn vals(&self) -> Vec<f64> {
        self.e.iter().map(|x| x.value()).collect()
    }
}

// ──────────────────────────────── converter ─────────────────────────────────

struct Unit {
    name: &'static str,
    /// value in the category's base unit = value * f
    f: f64,
}

struct Cat {
    name: &'static str,
    temp: bool,
    units: &'static [Unit],
}

macro_rules! unit {
    ($n:expr, $f:expr) => {
        Unit { name: $n, f: $f }
    };
}

static CATS: [Cat; 12] = [
    Cat {
        name: "Length",
        temp: false,
        units: &[
            unit!("mm", 0.001),
            unit!("cm", 0.01),
            unit!("m", 1.0),
            unit!("km", 1000.0),
            unit!("in", 0.0254),
            unit!("ft", 0.3048),
            unit!("yd", 0.9144),
            unit!("mi", 1609.344),
            unit!("nmi", 1852.0),
        ],
    },
    Cat {
        name: "Mass",
        temp: false,
        units: &[
            unit!("mg", 0.000001),
            unit!("g", 0.001),
            unit!("kg", 1.0),
            unit!("t", 1000.0),
            unit!("oz", 0.028349523125),
            unit!("lb", 0.45359237),
            unit!("st", 6.35029318),
        ],
    },
    Cat { name: "Temperature", temp: true, units: &[unit!("\u{00b0}C", 1.0), unit!("\u{00b0}F", 1.0), unit!("K", 1.0)] },
    Cat {
        name: "Volume",
        temp: false,
        units: &[
            unit!("ml", 0.001),
            unit!("l", 1.0),
            unit!("m3", 1000.0),
            unit!("tsp", 0.00492892159375),
            unit!("tbsp", 0.01478676478125),
            unit!("fl oz", 0.0295735295625),
            unit!("cup", 0.2365882365),
            unit!("pt", 0.473176473),
            unit!("qt", 0.946352946),
            unit!("gal", 3.785411784),
        ],
    },
    Cat {
        name: "Area",
        temp: false,
        units: &[
            unit!("mm2", 0.000001),
            unit!("cm2", 0.0001),
            unit!("m2", 1.0),
            unit!("ha", 10000.0),
            unit!("km2", 1000000.0),
            unit!("in2", 0.00064516),
            unit!("ft2", 0.09290304),
            unit!("yd2", 0.83612736),
            unit!("acre", 4046.8564224),
            unit!("mi2", 2589988.110336),
        ],
    },
    Cat {
        name: "Speed",
        temp: false,
        units: &[
            unit!("m/s", 1.0),
            unit!("km/h", 0.2777777777777778),
            unit!("mph", 0.44704),
            unit!("knot", 0.5144444444444445),
            unit!("ft/s", 0.3048),
            unit!("Mach", 340.29),
        ],
    },
    Cat {
        name: "Time",
        temp: false,
        units: &[
            unit!("ms", 0.001),
            unit!("s", 1.0),
            unit!("min", 60.0),
            unit!("h", 3600.0),
            unit!("day", 86400.0),
            unit!("week", 604800.0),
            unit!("month", 2629746.0),
            unit!("year", 31556952.0),
        ],
    },
    Cat {
        name: "Data",
        temp: false,
        units: &[
            unit!("bit", 0.125),
            unit!("B", 1.0),
            unit!("KB", 1000.0),
            unit!("MB", 1000000.0),
            unit!("GB", 1000000000.0),
            unit!("TB", 1000000000000.0),
            unit!("KiB", 1024.0),
            unit!("MiB", 1048576.0),
            unit!("GiB", 1073741824.0),
            unit!("TiB", 1099511627776.0),
        ],
    },
    Cat {
        name: "Energy",
        temp: false,
        units: &[
            unit!("J", 1.0),
            unit!("kJ", 1000.0),
            unit!("cal", 4.184),
            unit!("kcal", 4184.0),
            unit!("Wh", 3600.0),
            unit!("kWh", 3600000.0),
            unit!("BTU", 1055.05585262),
            unit!("ft-lb", 1.3558179483314),
        ],
    },
    Cat {
        name: "Pressure",
        temp: false,
        units: &[
            unit!("Pa", 1.0),
            unit!("kPa", 1000.0),
            unit!("bar", 100000.0),
            unit!("psi", 6894.757293168),
            unit!("atm", 101325.0),
            unit!("mmHg", 133.322387415),
            unit!("inHg", 3386.389),
        ],
    },
    Cat {
        name: "Power",
        temp: false,
        units: &[unit!("W", 1.0), unit!("kW", 1000.0), unit!("MW", 1000000.0), unit!("hp", 745.69987158227), unit!("BTU/h", 0.29307107017)],
    },
    Cat {
        name: "Angle",
        temp: false,
        units: &[
            unit!("deg", 1.0),
            unit!("rad", 57.29577951308232),
            unit!("grad", 0.9),
            unit!("turn", 360.0),
            unit!("arcmin", 0.016666666666666666),
            unit!("arcsec", 0.0002777777777777778),
        ],
    },
];

fn conv_value(cat: &Cat, from: usize, to: usize, v: f64) -> f64 {
    if cat.temp {
        let c = match from {
            0 => v,
            1 => (v - 32.0) * 5.0 / 9.0,
            _ => v - 273.15,
        };
        match to {
            0 => c,
            1 => c * 9.0 / 5.0 + 32.0,
            _ => c + 273.15,
        }
    } else {
        v * cat.units[from].f / cat.units[to].f
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    None,
    Cat,
    From,
    To,
}

struct Conv {
    cat: usize,
    from: usize,
    to: usize,
    form: Form,
    picker: Picker,
}

// ───────────────────────────── money and dates ──────────────────────────────

struct CalcSpec {
    name: &'static str,
    fields: &'static [(&'static str, &'static str)],
}

static FIN: [CalcSpec; 4] = [
    CalcSpec { name: "Tip", fields: &[("Bill", "50"), ("Tip %", "15"), ("People", "1")] },
    CalcSpec { name: "Loan", fields: &[("Amount", "250000"), ("Rate % / year", "6.5"), ("Years", "30")] },
    CalcSpec { name: "Sale", fields: &[("Price", "80"), ("Discount %", "25"), ("Tax %", "8")] },
    CalcSpec { name: "Growth", fields: &[("Deposit", "10000"), ("Rate % / year", "7"), ("Years", "10"), ("Add monthly", "200")] },
];

type Lines = Result<Vec<(&'static str, String)>, &'static str>;

fn fin_results(sub: usize, v: &[f64]) -> Lines {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    match sub {
        0 => {
            let ppl = if v[2] < 1.0 { 1.0 } else { fm::floor(v[2]) };
            let tip = v[0] * v[1] / 100.0;
            let total = v[0] + tip;
            out.push(("Tip", money(tip)));
            out.push(("Total", money(total)));
            out.push(("Each pays", money(total / ppl)));
            out.push(("Tip each", money(tip / ppl)));
        }
        1 => {
            let p = v[0];
            let n = v[2] * 12.0;
            let r = v[1] / 1200.0;
            if n < 1.0 || p <= 0.0 {
                return Err("Enter an amount and a term");
            }
            let pay = if r == 0.0 {
                p / n
            } else {
                let g = fm::pow(1.0 + r, -n).ok_or("Out of range")?;
                p * r / (1.0 - g)
            };
            let total = pay * n;
            out.push(("Monthly payment", money(pay)));
            out.push(("Total paid", money(total)));
            out.push(("Total interest", money(total - p)));
            out.push(("Payments", format!("{}", fm::floor(n + 0.5) as i64)));
        }
        2 => {
            let save = v[0] * v[1] / 100.0;
            let sale = v[0] - save;
            let tax = sale * v[2] / 100.0;
            out.push(("You save", money(save)));
            out.push(("Sale price", money(sale)));
            out.push(("Tax", money(tax)));
            out.push(("Final price", money(sale + tax)));
        }
        _ => {
            let n = v[2] * 12.0;
            let r = v[1] / 1200.0;
            if n < 0.0 {
                return Err("Years can't be negative");
            }
            let end = if r == 0.0 {
                v[0] + v[3] * n
            } else {
                let g = fm::pow(1.0 + r, n).ok_or("Out of range")?;
                v[0] * g + v[3] * (g - 1.0) / r
            };
            let put = v[0] + v[3] * n;
            out.push(("Final balance", money(end)));
            out.push(("You deposited", money(put)));
            out.push(("Interest earned", money(end - put)));
        }
    }
    Ok(out)
}

const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn dim(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
    }
}

fn valid_date(y: i64, m: i64, d: i64) -> bool {
    (1..=9999).contains(&y) && (1..=12).contains(&m) && d >= 1 && d <= dim(y, m)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = (if z >= 0 { z } else { z - 146096 }) / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn weekday(days: i64) -> usize {
    (days + 4).rem_euclid(7) as usize
}

fn date_results(sub: usize, v: &[f64]) -> Lines {
    let g = |i: usize| -> i64 { v[i].max(-1.0e7).min(1.0e7) as i64 };
    let (y, m, d) = (g(0), g(1), g(2));
    if !valid_date(y, m, d) {
        return Err("Invalid start date");
    }
    let d1 = days_from_civil(y, m, d);
    let mut out: Vec<(&'static str, String)> = Vec::new();
    if sub == 0 {
        let (y2, m2, d2) = (g(3), g(4), g(5));
        if !valid_date(y2, m2, d2) {
            return Err("Invalid end date");
        }
        let d2n = days_from_civil(y2, m2, d2);
        let diff = d2n - d1;
        let a = if diff < 0 { -diff } else { diff };
        let ((ay, am, ad), (by, bm, bd)) = if diff >= 0 { ((y, m, d), (y2, m2, d2)) } else { ((y2, m2, d2), (y, m, d)) };
        let mut yy = by - ay;
        let mut mm = bm - am;
        let mut dd = bd - ad;
        if dd < 0 {
            mm -= 1;
            let (py, pm) = if bm == 1 { (by - 1, 12) } else { (by, bm - 1) };
            dd += dim(py, pm);
        }
        if mm < 0 {
            yy -= 1;
            mm += 12;
        }
        out.push(("Difference", plural(a, "day")));
        out.push(("In weeks", format!("{}, {}", plural(a / 7, "week"), plural(a % 7, "day"))));
        out.push(("Breakdown", format!("{}, {}, {}", plural(yy, "year"), plural(mm, "month"), plural(dd, "day"))));
        out.push(("Weekdays", format!("{} to {}", WEEKDAYS[weekday(d1)], WEEKDAYS[weekday(d2n)])));
    } else {
        let (ay, am, ad) = (g(3), g(4), g(5));
        let m0 = (m - 1) + am;
        let yy = y + ay + m0.div_euclid(12);
        let mm = m0.rem_euclid(12) + 1;
        if !(1..=9999).contains(&yy) {
            return Err("Result out of range");
        }
        let dd = if d > dim(yy, mm) { dim(yy, mm) } else { d };
        let n = days_from_civil(yy, mm, dd) + ad;
        let (ry, rm, rd) = civil_from_days(n);
        if !(1..=9999).contains(&ry) {
            return Err("Result out of range");
        }
        out.push(("Date", format!("{} {} {}", rd, MONTHS[(rm - 1) as usize], ry)));
        out.push(("Weekday", String::from(WEEKDAYS[weekday(n)])));
        out.push(("Days from start", plural(n - d1, "day")));
    }
    Ok(out)
}

// ─────────────────────────────── UI primitives ──────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Num,
    Func,
    Accent,
    Outline,
    Off,
}

enum Face<'a> {
    Text(&'a str, i32, bool),
    Icon(Icon),
}

fn button(ui: &mut Ui, c: &mut Canvas, r: Rect, face: Face, style: Style, accent: Rgb, flash: bool) -> bool {
    let clicked = ui.clicked(r);
    let hov = ui.hovered(r);
    let live = style != Style::Off;
    let down = (hov && ui.down && live) || flash;
    let (bg, fg, border) = match style {
        Style::Num => (theme::CARD, theme::INK, Some(theme::BORDER)),
        Style::Func => (FN_BG, theme::INK, None),
        Style::Accent => (accent, theme::WHITE, None),
        Style::Outline => (theme::WHITE, accent, Some(accent)),
        Style::Off => (FN_BG, theme::DIM, None),
    };
    let shade = if down {
        gui::blend(bg, 0x000000, 90)
    } else if hov && live {
        gui::blend(bg, if bg == accent { 0xffffff } else { 0x000000 }, 35)
    } else {
        bg
    };
    let rad = if r.h < 40 { 8 } else { 12 };
    c.round(r, rad, shade);
    if let Some(bc) = border {
        c.stroke(r, rad, bc);
    }
    match face {
        Face::Text(s, size, bold) => c.text_centered(s, r, size, bold, fg),
        Face::Icon(i) => c.icon(i, r.x + (r.w - 24) / 2, r.y + (r.h - 24) / 2, 24, fg),
    }
    clicked && live
}

fn field_box(ui: &mut Ui, c: &mut Canvas, r: Rect, text: &str, focused: bool, accent: Rgb) -> bool {
    let clicked = ui.clicked(r);
    let _ = ui.hovered(r);
    c.round(r, 10, theme::CARD);
    c.stroke(r, 10, if focused { accent } else { theme::BORDER });
    if focused {
        c.stroke(Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2), 9, accent);
    }
    right_text(c, text, r.x + r.w - 12, r.y + 8, r.w - 24, &[20, 16, 13], false, theme::INK);
    clicked
}

fn tabs(ui: &mut Ui, c: &mut Canvas, mode: Mode, accent: Rgb) -> Option<Mode> {
    let tw = (W - 2 * PAD - 5 * 4) / 6;
    let mut out = None;
    for (i, &(m, name)) in MODES.iter().enumerate() {
        let r = Rect::new(PAD + i as i32 * (tw + 4), TAB_Y, tw, TAB_H);
        let on = m == mode;
        if button(ui, c, r, Face::Text(name, 13, on), if on { Style::Accent } else { Style::Func }, accent, false) {
            out = Some(m);
        }
    }
    out
}

fn mem_row(ui: &mut Ui, c: &mut Canvas, accent: Rgb, has_mem: bool) -> Option<Act> {
    let w = (W - 2 * PAD - 5 * 6) / 6;
    let items = ["MC", "MR", "M+", "M-", "MS", "Hist"];
    let mut out = None;
    for (i, label) in items.iter().enumerate() {
        let r = Rect::new(PAD + i as i32 * (w + 6), MEM_Y, w, MEM_H);
        let off = !has_mem && i < 2;
        let style = if off { Style::Off } else { Style::Func };
        if button(ui, c, r, Face::Text(label, 13, true), style, accent, false) {
            out = Some(match i {
                0 => Act::Mem(MemOp::Clear),
                1 => Act::Mem(MemOp::Recall),
                2 => Act::Mem(MemOp::Add),
                3 => Act::Mem(MemOp::Sub),
                4 => Act::Mem(MemOp::Store),
                _ => Act::HistToggle,
            });
        }
    }
    out
}

fn panel(c: &mut Canvas, title: &str) -> Rect {
    let p = Rect::new(PAD, 48, W - 2 * PAD, H - 48 - PAD);
    c.round(p, 14, theme::CARD);
    c.stroke(p, 14, theme::BORDER);
    c.text(title, p.x + 16, p.y + 15, 17, true, theme::INK);
    p
}

fn draw_hist(ui: &mut Ui, c: &mut Canvas, accent: Rgb, hist: &[(String, String)]) -> Option<Act> {
    let mut act = None;
    let p = panel(c, "History");
    if button(ui, c, Rect::new(p.x + p.w - 80, p.y + 10, 70, 30), Face::Text("Close", 14, true), Style::Func, accent, false) {
        act = Some(Act::HistToggle);
    }
    if button(ui, c, Rect::new(p.x + p.w - 158, p.y + 10, 70, 30), Face::Text("Clear", 14, true), Style::Func, accent, false) {
        act = Some(Act::HistClear);
    }
    if hist.is_empty() {
        c.text("No calculations yet", p.x + 16, p.y + 70, 15, false, theme::DIM);
    }
    for (i, (e, r)) in hist.iter().take(8).enumerate() {
        let row = Rect::new(p.x + 10, p.y + 54 + i as i32 * 58, p.w - 20, 52);
        let clicked = ui.clicked(row);
        if ui.hovered(row) {
            c.round(row, 10, FN_BG);
        }
        right_text(c, e, row.x + row.w - 10, row.y + 5, row.w - 20, &[13], false, theme::DIM);
        right_text(c, r, row.x + row.w - 10, row.y + 22, row.w - 20, &[24, 20, 16], false, theme::INK);
        if clicked {
            act = Some(Act::HistPick(i));
        }
    }
    act
}

fn picker_panel(ui: &mut Ui, c: &mut Canvas, accent: Rgb, title: &str, items: &[&str], cur: usize) -> Option<Act> {
    let mut act = None;
    let p = panel(c, title);
    if button(ui, c, Rect::new(p.x + p.w - 80, p.y + 10, 70, 30), Face::Text("Close", 14, true), Style::Func, accent, false) {
        act = Some(Act::PickClose);
    }
    let w = (p.w - 20 - 2 * 8) / 3;
    for (i, name) in items.iter().enumerate() {
        let col = (i % 3) as i32;
        let row = (i / 3) as i32;
        let r = Rect::new(p.x + 10 + col * (w + 8), p.y + 64 + row * 54, w, 46);
        let style = if i == cur { Style::Accent } else { Style::Func };
        if button(ui, c, r, Face::Text(name, 15, true), style, accent, false) {
            act = Some(Act::PickChoose(i));
        }
    }
    act
}

fn form_keys(
    ui: &mut Ui,
    c: &mut Canvas,
    accent: Rgb,
    flash: Option<(usize, usize, u64)>,
    now: u64,
    next: &str,
    point: bool,
) -> Option<FKey> {
    let mut out = None;
    for (ri, row) in FLAYOUT.iter().enumerate() {
        for (ci, &key) in row.iter().enumerate() {
            if ri == 3 && ci == 1 {
                continue; // second half of the wide 0 key
            }
            let mut r = grid_rect(ri, ci, FKEYS_Y, BKW, FKH, GAP);
            if ri == 3 && ci == 0 {
                r.w = BKW * 2 + GAP;
            }
            let fl = matches!(flash, Some((fr, fc, t)) if fr == ri && fc == ci && now - t < 140);
            let (face, style) = match key {
                FKey::Digit(d) => (Face::Text(DIGITS[d as usize], 20, false), Style::Num),
                FKey::Point => (Face::Text(".", 20, true), if point { Style::Num } else { Style::Off }),
                FKey::Neg => (Face::Icon(Icon::PlusMinus), Style::Func),
                FKey::Back => (Face::Text("DEL", 14, true), Style::Func),
                FKey::Clear => (Face::Text("AC", 16, true), Style::Func),
                FKey::Next => (Face::Text(next, 14, true), Style::Accent),
            };
            if button(ui, c, r, face, style, accent, fl) {
                out = Some(key);
            }
        }
    }
    out
}

fn find<T: PartialEq + Copy, const R: usize, const C: usize>(l: &[[T; C]; R], key: T) -> Option<(usize, usize)> {
    for (r, row) in l.iter().enumerate() {
        for (c, &x) in row.iter().enumerate() {
            if x == key {
                return Some((r, c));
            }
        }
    }
    None
}

// ───────────────────────────────── app state ────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Basic,
    Sci,
    Conv,
    Prog,
    Money,
    Date,
}

const MODES: [(Mode, &str); 6] =
    [(Mode::Basic, "Basic"), (Mode::Sci, "Sci"), (Mode::Conv, "Conv"), (Mode::Prog, "Prog"), (Mode::Money, "Money"), (Mode::Date, "Date")];

#[derive(Clone, Copy, PartialEq, Eq)]
enum MemOp {
    Clear,
    Recall,
    Add,
    Sub,
    Store,
}

enum Act {
    Mode(Mode),
    Basic(Key),
    Sci(SKey),
    Prog(PKey),
    Form(FKey),
    Mem(MemOp),
    HistToggle,
    HistPick(usize),
    HistClear,
    ConvOpen(Picker),
    PickChoose(usize),
    PickClose,
    FinSub(usize),
    DateSub(usize),
    Focus(usize),
    ProgBase(u32),
    ProgBits,
}

struct State {
    ui: Ui,
    mode: Mode,
    basic: Calc,
    sci: Sci,
    prog: Prog,
    conv: Conv,
    fin_sub: usize,
    fin: Vec<Form>,
    date_sub: usize,
    date: Vec<Form>,
    memory: f64,
    has_mem: bool,
    history: Vec<(String, String)>,
    show_hist: bool,
    /// Key last pressed from the keyboard: (row, col, time) for visual feedback.
    flash: Option<(usize, usize, u64)>,
}

impl State {
    fn new() -> Self {
        let mut fin = Vec::new();
        for s in FIN.iter() {
            let d: Vec<&str> = s.fields.iter().map(|f| f.1).collect();
            fin.push(Form::new(&d));
        }
        let mut date = Vec::new();
        date.push(Form::new(&["2025", "1", "1", "2026", "12", "17"]));
        date.push(Form::new(&["2026", "12", "17", "0", "0", "30"]));
        State {
            ui: Ui::default(),
            mode: Mode::Basic,
            basic: Calc::new(),
            sci: Sci::new(),
            prog: Prog::new(),
            conv: Conv { cat: 0, from: 3, to: 7, form: Form::new(&["1"]), picker: Picker::None },
            fin_sub: 0,
            fin,
            date_sub: 0,
            date,
            memory: 0.0,
            has_mem: false,
            history: Vec::new(),
            show_hist: false,
            flash: None,
        }
    }

    // ── actions ──

    fn push_hist(&mut self, h: (String, String)) {
        self.history.insert(0, h);
        self.history.truncate(20);
    }

    fn apply(&mut self, a: Act) {
        match a {
            Act::Mode(m) => {
                self.mode = m;
                self.show_hist = false;
                self.conv.picker = Picker::None;
                self.flash = None;
            }
            Act::Basic(key) => {
                self.basic.press(key);
                if let Some(h) = self.basic.done.take() {
                    self.push_hist(h);
                }
            }
            Act::Sci(key) => self.sci_press(key),
            Act::Prog(key) => {
                self.prog.press(key);
                if let Some(h) = self.prog.done.take() {
                    self.push_hist(h);
                }
            }
            Act::Form(key) => self.form_press(key),
            Act::Mem(m) => self.mem_op(m),
            Act::HistToggle => self.show_hist = !self.show_hist,
            Act::HistPick(i) => self.hist_pick(i),
            Act::HistClear => self.history.clear(),
            Act::ConvOpen(p) => self.conv.picker = p,
            Act::PickChoose(i) => {
                match self.conv.picker {
                    Picker::Cat => {
                        self.conv.cat = i;
                        self.conv.from = 0;
                        self.conv.to = if CATS[i].units.len() > 1 { 1 } else { 0 };
                    }
                    Picker::From => self.conv.from = i,
                    Picker::To => self.conv.to = i,
                    Picker::None => {}
                }
                self.conv.picker = Picker::None;
            }
            Act::PickClose => self.conv.picker = Picker::None,
            Act::FinSub(i) => self.fin_sub = i,
            Act::DateSub(i) => self.date_sub = i,
            Act::Focus(i) => {
                let f = match self.mode {
                    Mode::Conv => Some(&mut self.conv.form),
                    Mode::Money => Some(&mut self.fin[self.fin_sub]),
                    Mode::Date => Some(&mut self.date[self.date_sub]),
                    _ => None,
                };
                if let Some(f) = f {
                    if i < f.e.len() {
                        f.focus = i;
                        f.e[i].fresh = true;
                    }
                }
            }
            Act::ProgBase(b) => self.prog.base = b,
            Act::ProgBits => self.prog.cycle_bits(),
        }
    }

    fn sci_press(&mut self, key: SKey) {
        match key {
            SKey::Ins(_, t) => self.sci.insert(t),
            SKey::Dual(_, a, _, b) => {
                let t = if self.sci.inv { b } else { a };
                self.sci.inv = false;
                self.sci.insert(t);
            }
            SKey::Inv => self.sci.inv = !self.sci.inv,
            SKey::Deg => self.sci.deg = !self.sci.deg,
            SKey::Back => self.sci.back(),
            SKey::Clear => self.sci.clear(),
            SKey::Equals => {
                self.sci.equals();
                if let Some(h) = self.sci.completed.take() {
                    self.push_hist(h);
                }
            }
        }
    }

    fn form_press(&mut self, key: FKey) {
        match self.mode {
            Mode::Conv => {
                if key == FKey::Next {
                    let cv = &mut self.conv;
                    core::mem::swap(&mut cv.from, &mut cv.to);
                } else {
                    self.conv.form.press(key, true, true);
                }
            }
            Mode::Money => self.fin[self.fin_sub].press(key, true, false),
            Mode::Date => self.date[self.date_sub].press(key, false, true),
            _ => {}
        }
    }

    fn mem_op(&mut self, m: MemOp) {
        let cur = match self.mode {
            Mode::Basic => Some(self.basic.value()),
            Mode::Sci => self.sci.current(),
            _ => None,
        };
        match m {
            MemOp::Clear => {
                self.has_mem = false;
                self.memory = 0.0;
            }
            MemOp::Recall => {
                if self.has_mem {
                    match self.mode {
                        Mode::Basic => self.basic.load(self.memory),
                        Mode::Sci => {
                            let t = format!("({})", sci_num(self.memory));
                            self.sci.insert(&t);
                        }
                        _ => {}
                    }
                }
            }
            MemOp::Add | MemOp::Sub | MemOp::Store => {
                if let Some(v) = cur {
                    match m {
                        MemOp::Add => self.memory += v,
                        MemOp::Sub => self.memory -= v,
                        _ => self.memory = v,
                    }
                    self.has_mem = true;
                    if self.mode == Mode::Basic {
                        self.basic.overwrite = true;
                    }
                }
            }
        }
    }

    fn hist_pick(&mut self, i: usize) {
        self.show_hist = false;
        let Some((_, res)) = self.history.get(i).cloned() else { return };
        let txt = res.replace(',', "").replace('\u{2212}', "-");
        let Ok(v) = txt.parse::<f64>() else { return };
        match self.mode {
            Mode::Basic => self.basic.load(v),
            Mode::Sci => {
                let t = format!("({})", sci_num(v));
                self.sci.insert(&t);
            }
            _ => {}
        }
    }

    fn cycle(&mut self, d: i32) {
        let i = MODES.iter().position(|&(m, _)| m == self.mode).unwrap_or(0) as i32;
        let n = (i + d).rem_euclid(6) as usize;
        self.apply(Act::Mode(MODES[n].0));
    }

    // ── keyboard ──

    fn flash_cell(&mut self, cell: Option<(usize, usize)>, now: u64) {
        if let Some((r, c)) = cell {
            self.flash = Some((r, c, now));
        }
    }

    fn key(&mut self, kb: u8, now: u64) {
        match kb {
            b'[' => return self.cycle(-1),
            b']' => return self.cycle(1),
            _ => {}
        }
        if kb == 0x1b {
            if self.show_hist {
                self.show_hist = false;
                return;
            }
            if self.conv.picker != Picker::None {
                self.conv.picker = Picker::None;
                return;
            }
        }
        match self.mode {
            Mode::Basic => {
                let key = match kb {
                    b'0'..=b'9' => Some(Key::Digit(kb - b'0')),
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
                    b'r' | b'R' => Some(Key::Recip),
                    b'q' | b'Q' => Some(Key::Root),
                    0x1b => {
                        self.basic = Calc::new();
                        None
                    }
                    _ => None,
                };
                if let Some(k) = key {
                    self.flash_cell(find(&LAYOUT, k), now);
                    self.apply(Act::Basic(k));
                }
            }
            Mode::Sci => match kb {
                b'=' | b'\n' => {
                    self.flash_cell(Some((6, 5)), now);
                    self.sci_press(SKey::Equals);
                }
                0x08 => {
                    self.flash_cell(Some((0, 4)), now);
                    self.sci_press(SKey::Back);
                }
                0x1b => {
                    self.flash_cell(Some((0, 5)), now);
                    self.sci_press(SKey::Clear);
                }
                b'0'..=b'9' | b'.' | b'+' | b'-' | b'*' | b'/' | b'^' | b'!' | b'%' | b'(' | b')' => {
                    let s = [kb];
                    let t = core::str::from_utf8(&s).unwrap_or("");
                    self.flash_cell(sci_cell(t), now);
                    self.sci.insert(t);
                }
                _ => {}
            },
            Mode::Prog => {
                let key = match kb {
                    b'0'..=b'9' => Some(PKey::Digit(kb - b'0')),
                    b'a'..=b'f' => Some(PKey::Digit(kb - b'a' + 10)),
                    b'A'..=b'F' => Some(PKey::Digit(kb - b'A' + 10)),
                    b'+' => Some(PKey::Op(POp::Add)),
                    b'-' => Some(PKey::Op(POp::Sub)),
                    b'*' => Some(PKey::Op(POp::Mul)),
                    b'/' => Some(PKey::Op(POp::Div)),
                    b'%' => Some(PKey::Op(POp::Mod)),
                    b'&' => Some(PKey::Op(POp::And)),
                    b'|' => Some(PKey::Op(POp::Or)),
                    b'^' => Some(PKey::Op(POp::Xor)),
                    b'<' => Some(PKey::Op(POp::Shl)),
                    b'>' => Some(PKey::Op(POp::Shr)),
                    b'~' => Some(PKey::Not),
                    b'=' | b'\n' => Some(PKey::Equals),
                    0x08 => Some(PKey::Back),
                    0x1b => Some(PKey::Clear),
                    _ => None,
                };
                if let Some(k) = key {
                    self.flash_cell(find(&PLAYOUT, k), now);
                    self.apply(Act::Prog(k));
                }
            }
            Mode::Conv | Mode::Money | Mode::Date => {
                let key = match kb {
                    b'0'..=b'9' => Some(FKey::Digit(kb - b'0')),
                    b'.' | b',' => Some(FKey::Point),
                    b'-' => Some(FKey::Neg),
                    0x08 => Some(FKey::Back),
                    b'\t' | b'\n' => Some(FKey::Next),
                    0x1b => Some(FKey::Clear),
                    _ => None,
                };
                if let Some(k) = key {
                    self.flash_cell(find(&FLAYOUT, k), now);
                    self.apply(Act::Form(k));
                }
            }
        }
    }

    // ── drawing ──

    fn flashing(&self, r: usize, c: usize, now: u64) -> bool {
        matches!(self.flash, Some((fr, fc, t)) if fr == r && fc == c && now.wrapping_sub(t) < 140)
    }

    fn draw(&mut self, c: &mut Canvas, accent: Rgb, now: u64) -> Option<Act> {
        c.clear(theme::BG);
        let mut act = tabs(&mut self.ui, c, self.mode, accent).map(Act::Mode);
        if self.show_hist {
            return draw_hist(&mut self.ui, c, accent, &self.history).or(act);
        }
        if self.conv.picker != Picker::None {
            let cat = &CATS[self.conv.cat];
            let (title, items, cur): (&str, Vec<&str>, usize) = match self.conv.picker {
                Picker::Cat => ("Category", CATS.iter().map(|c| c.name).collect(), self.conv.cat),
                Picker::From => ("Convert from", cat.units.iter().map(|u| u.name).collect(), self.conv.from),
                _ => ("Convert to", cat.units.iter().map(|u| u.name).collect(), self.conv.to),
            };
            return picker_panel(&mut self.ui, c, accent, title, &items, cur).or(act);
        }
        let a = match self.mode {
            Mode::Basic => self.draw_basic(c, accent, now),
            Mode::Sci => self.draw_sci(c, accent, now),
            Mode::Prog => self.draw_prog(c, accent, now),
            Mode::Conv => self.draw_conv(c, accent, now),
            Mode::Money => self.draw_money(c, accent, now),
            Mode::Date => self.draw_date(c, accent, now),
        };
        if a.is_some() {
            act = a;
        }
        act
    }

    fn display_card(c: &mut Canvas, bottom: i32) -> Rect {
        let r = Rect::new(PAD, 46, W - 2 * PAD, bottom - 46);
        c.round(r, 14, theme::CARD);
        c.stroke(r, 14, theme::BORDER);
        r
    }

    fn draw_basic(&mut self, c: &mut Canvas, accent: Rgb, now: u64) -> Option<Act> {
        let mut act = None;
        let d = Self::display_card(c, MEM_Y - 8);
        let b = &self.basic;
        if self.has_mem {
            c.text("M", d.x + 14, d.y + 12, 13, true, accent);
        }
        right_text(c, &pretty_expr(&b.expr), d.x + d.w - 14, d.y + 14, d.w - 50, &[14], false, theme::DIM);
        match b.error {
            Some(e) => right_text(c, e, d.x + d.w - 14, d.y + 84, d.w - 28, &[22, 16], false, RED),
            None => right_text(c, &pretty(&b.entry), d.x + d.w - 14, d.y + 50, d.w - 28, &[56, 40, 28, 22], false, theme::INK),
        }
        if let Some(a) = mem_row(&mut self.ui, c, accent, self.has_mem) {
            act = Some(a);
        }
        for (ri, row) in LAYOUT.iter().enumerate() {
            for (ci, &key) in row.iter().enumerate() {
                if ri == 5 && ci == 1 {
                    continue; // second half of the wide 0 key
                }
                let mut r = grid_rect(ri, ci, BKEYS_Y, BKW, BKH, GAP);
                if ri == 5 && ci == 0 {
                    r.w = BKW * 2 + GAP;
                }
                let selected = matches!(key, Key::Op(o) if self.basic.op == Some(o) && self.basic.fresh);
                let (face, style) = match key {
                    Key::Digit(n) => (Face::Text(DIGITS[n as usize], 22, false), Style::Num),
                    Key::Point => (Face::Text(".", 22, true), Style::Num),
                    Key::Op(o) => (Face::Icon(o.icon()), if selected { Style::Outline } else { Style::Accent }),
                    Key::Equals => (Face::Icon(Icon::Equals), Style::Accent),
                    Key::Percent => (Face::Icon(Icon::Percent), Style::Func),
                    Key::Negate => (Face::Icon(Icon::PlusMinus), Style::Func),
                    Key::Clear => (Face::Text(self.basic.clear_label(), 18, true), Style::Func),
                    Key::Back => (Face::Icon(Icon::Backspace), Style::Func),
                    Key::Recip => (Face::Text("1/x", 15, true), Style::Func),
                    Key::Square => (Face::Text("x^2", 15, true), Style::Func),
                    Key::Root => (Face::Text("sqrt", 15, true), Style::Func),
                };
                let fl = self.flashing(ri, ci, now);
                if button(&mut self.ui, c, r, face, style, accent, fl) {
                    act = Some(Act::Basic(key));
                }
            }
        }
        act
    }

    fn draw_sci(&mut self, c: &mut Canvas, accent: Rgb, now: u64) -> Option<Act> {
        let mut act = None;
        let d = Self::display_card(c, MEM_Y - 8);
        let s = &self.sci;
        let mode = if s.deg { "DEG" } else { "RAD" };
        c.text(mode, d.x + 14, d.y + 12, 12, true, theme::DIM);
        if s.inv {
            c.text("INV", d.x + 48, d.y + 12, 12, true, accent);
        }
        if self.has_mem {
            c.text("M", d.x + 82, d.y + 12, 12, true, accent);
        }
        let expr = if s.expr.is_empty() { String::from("0") } else { pretty_expr(&s.expr) };
        let expr_col = if s.done.is_some() { theme::DIM } else { theme::INK };
        right_text(c, &expr, d.x + d.w - 14, d.y + 34, d.w - 28, &[22, 18, 14], false, expr_col);
        if let Some(e) = s.error {
            right_text(c, e, d.x + d.w - 14, d.y + 96, d.w - 28, &[22, 16], false, RED);
        } else if let Some(v) = s.done {
            right_text(c, &pretty(&plain(v)), d.x + d.w - 14, d.y + 76, d.w - 28, &[56, 40, 28, 22], false, theme::INK);
        } else if let Some(v) = s.current() {
            // live preview while typing
            right_text(c, &format!("= {}", pretty(&plain(v))), d.x + d.w - 14, d.y + 100, d.w - 28, &[22, 16], false, theme::DIM);
        }
        if let Some(a) = mem_row(&mut self.ui, c, accent, self.has_mem) {
            act = Some(a);
        }
        for (ri, row) in SLAYOUT.iter().enumerate() {
            for (ci, &key) in row.iter().enumerate() {
                let r = grid_rect(ri, ci, SKEYS_Y, SKW, SKH, SG);
                let fl = self.flashing(ri, ci, now);
                if button(&mut self.ui, c, r, sci_face(key, self.sci.inv, self.sci.deg), sci_style(key, self.sci.inv), accent, fl) {
                    act = Some(Act::Sci(key));
                }
            }
        }
        act
    }

    fn draw_prog(&mut self, c: &mut Canvas, accent: Rgb, now: u64) -> Option<Act> {
        let mut act = None;
        let d = Self::display_card(c, PKEYS_Y - 8);
        let bits_label = format!("{}-bit", self.prog.bits);
        if button(&mut self.ui, c, Rect::new(d.x + 10, d.y + 10, 66, 26), Face::Text(&bits_label, 12, true), Style::Func, accent, false) {
            act = Some(Act::ProgBits);
        }
        let p = &self.prog;
        right_text(c, &p.expr, d.x + d.w - 14, d.y + 16, d.w - 100, &[13], false, theme::DIM);
        match p.error {
            Some(e) => right_text(c, e, d.x + d.w - 14, d.y + 48, d.w - 28, &[22, 16], false, RED),
            None => right_text(c, &prog_text(p.cur, p.bits, p.base), d.x + d.w - 14, d.y + 42, d.w - 28, &[28, 22, 16, 13], true, theme::INK),
        }
        let (cur, bits, base) = (p.cur, p.bits, p.base);
        for (i, (name, b)) in [("HEX", 16u32), ("DEC", 10), ("OCT", 8), ("BIN", 2)].iter().enumerate() {
            let r = Rect::new(d.x + 6, d.y + 84 + i as i32 * 30, d.w - 12, 28);
            let on = base == *b;
            if self.ui.clicked(r) {
                act = Some(Act::ProgBase(*b));
            }
            if on {
                c.round(r, 7, gui::blend(theme::CARD, accent, 40));
            } else if self.ui.hovered(r) {
                c.round(r, 7, FN_BG);
            }
            c.text(name, r.x + 10, r.y + 7, 12, true, if on { accent } else { theme::SUBINK });
            right_text(c, &prog_text(cur, bits, *b), r.x + r.w - 10, r.y + 7, r.w - 70, &[13, 12], false, theme::INK);
        }
        for (ri, row) in PLAYOUT.iter().enumerate() {
            for (ci, &key) in row.iter().enumerate() {
                let r = grid_rect(ri, ci, PKEYS_Y, SKW, PKH, SG);
                let (face, style) = match key {
                    PKey::Digit(n) => (Face::Text(DIGITS[n as usize], 20, false), if (n as u32) < base { Style::Num } else { Style::Off }),
                    PKey::Op(o) => match o {
                        POp::Add | POp::Sub | POp::Mul | POp::Div => (Face::Text(o.sym(), 20, false), Style::Accent),
                        _ => (Face::Text(o.sym(), 13, true), Style::Func),
                    },
                    PKey::Not => (Face::Text("NOT", 13, true), Style::Func),
                    PKey::Neg => (Face::Icon(Icon::PlusMinus), Style::Func),
                    PKey::Back => (Face::Text("DEL", 13, true), Style::Func),
                    PKey::Clear => (Face::Text("AC", 15, true), Style::Func),
                    PKey::Equals => (Face::Icon(Icon::Equals), Style::Accent),
                };
                let fl = self.flashing(ri, ci, now);
                if button(&mut self.ui, c, r, face, style, accent, fl) {
                    act = Some(Act::Prog(key));
                }
            }
        }
        let eq = Rect::new(PAD, PKEYS_Y + 5 * (PKH + SG), W - 2 * PAD, PEQ_H);
        if button(&mut self.ui, c, eq, Face::Icon(Icon::Equals), Style::Accent, accent, false) {
            act = Some(Act::Prog(PKey::Equals));
        }
        act
    }

    fn draw_conv(&mut self, c: &mut Canvas, accent: Rgb, now: u64) -> Option<Act> {
        let mut act = None;
        let cat = &CATS[self.conv.cat];
        let label = format!("{}   \u{2022}   change", cat.name);
        if button(&mut self.ui, c, Rect::new(PAD, 46, W - 2 * PAD, 34), Face::Text(&label, 14, true), Style::Func, accent, false) {
            act = Some(Act::ConvOpen(Picker::Cat));
        }
        let v = self.conv.form.e[0].value();
        let out = conv_value(cat, self.conv.from, self.conv.to, v);
        let uw = 96;
        let fx = PAD + uw + 8;
        let fw = W - PAD - fx;
        // from
        if button(&mut self.ui, c, Rect::new(PAD, 90, uw, 52), Face::Text(cat.units[self.conv.from].name, 15, true), Style::Func, accent, false) {
            act = Some(Act::ConvOpen(Picker::From));
        }
        let entry = pretty(&self.conv.form.e[0].s);
        if field_box(&mut self.ui, c, Rect::new(fx, 90, fw, 52), &entry, true, accent) {
            act = Some(Act::Focus(0));
        }
        // to
        if button(&mut self.ui, c, Rect::new(PAD, 150, uw, 52), Face::Text(cat.units[self.conv.to].name, 15, true), Style::Func, accent, false) {
            act = Some(Act::ConvOpen(Picker::To));
        }
        let res = Rect::new(fx, 150, fw, 52);
        c.round(res, 10, gui::blend(theme::BG, accent, 30));
        right_text(c, &pretty(&plain(out)), res.x + res.w - 12, res.y + 8, res.w - 24, &[22, 16, 13], true, theme::INK);
        // the value in every other unit of the category
        let mut y = 214;
        for (i, u) in cat.units.iter().enumerate() {
            if i == self.conv.from || i == self.conv.to || y > FKEYS_Y - 26 {
                continue;
            }
            let val = pretty(&plain(conv_value(cat, self.conv.from, i, v)));
            c.text(u.name, PAD + 8, y, 13, false, theme::SUBINK);
            right_text(c, &val, W - PAD - 8, y, W - 2 * PAD - 90, &[13], false, theme::INK);
            y += 20;
        }
        if let Some(k) = form_keys(&mut self.ui, c, accent, self.flash, now, "Swap", true) {
            act = Some(Act::Form(k));
        }
        act
    }

    fn sub_tabs(&mut self, c: &mut Canvas, accent: Rgb, names: &[&str], cur: usize) -> Option<usize> {
        let n = names.len() as i32;
        let w = (W - 2 * PAD - (n - 1) * 6) / n;
        let mut out = None;
        for (i, name) in names.iter().enumerate() {
            let r = Rect::new(PAD + i as i32 * (w + 6), 46, w, 30);
            let style = if i == cur { Style::Outline } else { Style::Func };
            if button(&mut self.ui, c, r, Face::Text(name, 13, true), style, accent, false) {
                out = Some(i);
            }
        }
        out
    }

    fn results(c: &mut Canvas, r: Rect, lines: &Lines) {
        c.round(r, 12, theme::CARD);
        c.stroke(r, 12, theme::BORDER);
        match lines {
            Ok(ls) => {
                for (i, (k, v)) in ls.iter().enumerate() {
                    let y = r.y + 10 + i as i32 * 28;
                    c.text(k, r.x + 12, y + 2, 13, false, theme::SUBINK);
                    right_text(c, v, r.x + r.w - 12, y, r.w - 130, &[16, 13], i == 0, theme::INK);
                }
            }
            Err(e) => {
                c.text(e, r.x + 12, r.y + 12, 14, false, RED);
            }
        }
    }

    fn draw_money(&mut self, c: &mut Canvas, accent: Rgb, now: u64) -> Option<Act> {
        let mut act = None;
        let names: Vec<&str> = FIN.iter().map(|f| f.name).collect();
        if let Some(i) = self.sub_tabs(c, accent, &names, self.fin_sub) {
            act = Some(Act::FinSub(i));
        }
        let spec = &FIN[self.fin_sub];
        let mut y = 86;
        for (i, (label, _)) in spec.fields.iter().enumerate() {
            c.text(label, PAD + 4, y + 10, 13, false, theme::SUBINK);
            let f = &self.fin[self.fin_sub];
            let text = pretty(&f.e[i].s);
            let focused = f.focus == i;
            if field_box(&mut self.ui, c, Rect::new(PAD + 130, y, W - 2 * PAD - 130, 34), &text, focused, accent) {
                act = Some(Act::Focus(i));
            }
            y += 40;
        }
        let lines = fin_results(self.fin_sub, &self.fin[self.fin_sub].vals());
        let n = lines.as_ref().map_or(1, |l| l.len()) as i32;
        let r = Rect::new(PAD, y + 2, W - 2 * PAD, (n * 28 + 14).min(FKEYS_Y - 8 - (y + 2)));
        Self::results(c, r, &lines);
        if let Some(k) = form_keys(&mut self.ui, c, accent, self.flash, now, "Next", true) {
            act = Some(Act::Form(k));
        }
        act
    }

    fn draw_date(&mut self, c: &mut Canvas, accent: Rgb, now: u64) -> Option<Act> {
        let mut act = None;
        if let Some(i) = self.sub_tabs(c, accent, &["Between dates", "Add to a date"], self.date_sub) {
            act = Some(Act::DateSub(i));
        }
        let (row1, row2, cols2) = if self.date_sub == 0 {
            ("Start date", "End date", ["Year", "Month", "Day"])
        } else {
            ("Start date", "Add (use - to subtract)", ["Years", "Months", "Days"])
        };
        let bw = (W - 2 * PAD - 2 * 6) / 3;
        for (ri, (title, cols)) in [(row1, ["Year", "Month", "Day"]), (row2, cols2)].iter().enumerate() {
            let y = 86 + ri as i32 * 66;
            c.text(title, PAD + 4, y, 13, true, theme::SUBINK);
            for (ci, col) in cols.iter().enumerate() {
                let i = ri * 3 + ci;
                let x = PAD + ci as i32 * (bw + 6);
                c.text(col, x + 4, y + 18, 11, false, theme::DIM);
                let f = &self.date[self.date_sub];
                let text = f.e[i].s.clone();
                let focused = f.focus == i;
                if field_box(&mut self.ui, c, Rect::new(x, y + 32, bw, 30), &text, focused, accent) {
                    act = Some(Act::Focus(i));
                }
            }
        }
        let lines = date_results(self.date_sub, &self.date[self.date_sub].vals());
        let top = 86 + 2 * 66 + 4;
        let n = lines.as_ref().map_or(1, |l| l.len()) as i32;
        let r = Rect::new(PAD, top, W - 2 * PAD, (n * 28 + 14).min(FKEYS_Y - 8 - top));
        Self::results(c, r, &lines);
        if let Some(k) = form_keys(&mut self.ui, c, accent, self.flash, now, "Next", false) {
            act = Some(Act::Form(k));
        }
        act
    }
}

fn main(_args: Args) -> i32 {
    let mut win = match Window::open("Calculator", W as u32, H as u32) {
        Ok(w) => w,
        Err(e) => {
            process::debug_log(&format!("calculator: no window service: {}\n", e.name()));
            return 1;
        }
    };
    let mut st = State::new();
    loop {
        let now = process::clock_ms();
        let accent = win.accent();
        let act = {
            let mut c = win.canvas();
            st.draw(&mut c, accent, now)
        };
        let hand = st.ui.hover_hand;
        st.ui.end_frame();
        win.set_cursor(if hand { win::CURSOR_HAND } else { win::CURSOR_ARROW });
        win.present();
        if let Some(a) = act {
            st.apply(a);
            continue; // show the result at once
        }
        let flashing = st.flash.is_some_and(|(_, _, t)| process::clock_ms().wrapping_sub(t) < 140);
        let ev = match win.wait(if flashing { Some(40) } else { None }) {
            Ok(e) => e,
            Err(_) => return 0,
        };
        match ev {
            Event::CloseRequested => {
                win.close();
                return 0;
            }
            Event::Key(k) => st.key(k, process::clock_ms()),
            Event::Arrow(b'C') => st.cycle(1),
            Event::Arrow(b'D') => st.cycle(-1),
            Event::Tick | Event::Settings(_) | Event::Arrow(_) | Event::Wheel(_) => {}
            e => st.ui.event(&e),
        }
    }
}
