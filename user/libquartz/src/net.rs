//! Networking: interfaces, DNS, ping and TCP connections.

use alloc::string::String;
use alloc::vec::Vec;

use crate::sys::{self, nr, Result};

/// Interfaces as `if=name|mac|ip|mask|gateway|dns|state|rx|tx` lines.
pub fn info() -> String {
    let mut buf = alloc::vec![0u8; 4096];
    let n = unsafe { sys::syscall2(nr::NET_INFO, buf.as_mut_ptr() as u64, buf.len() as u64) };
    let n = sys::check(n).unwrap_or(0) as usize;
    buf.truncate(n.min(buf.len()));
    String::from_utf8_lossy(&buf).into_owned()
}

/// Is any interface connected (has an address)?
pub fn online() -> bool {
    info().lines().any(|l| l.contains("|connected|"))
}

pub fn ip_str(ip: u32) -> String {
    alloc::format!("{}.{}.{}.{}", ip >> 24, (ip >> 16) & 255, (ip >> 8) & 255, ip & 255)
}

/// Look up a host name (or parse a dotted address).
pub fn resolve(name: &str) -> Result<u32> {
    let r = unsafe { sys::syscall2(nr::NET_RESOLVE, name.as_ptr() as u64, name.len() as u64) };
    sys::check(r).map(|v| v as u32)
}

/// Ping: the round trip in ms.
pub fn ping(ip: u32, timeout_ms: u64) -> Result<u64> {
    let r = unsafe { sys::syscall2(nr::NET_PING, ip as u64, timeout_ms) };
    sys::check(r)
}

/// A TCP connection.
pub struct TcpStream {
    sock: u64,
}

impl TcpStream {
    pub fn connect(ip: u32, port: u16) -> Result<TcpStream> {
        let r = unsafe { sys::syscall2(nr::TCP_CONNECT, ip as u64, port as u64) };
        sys::check(r).map(|sock| TcpStream { sock })
    }

    /// Send everything in `data`.
    pub fn write_all(&self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let n = data.len().min(32 * 1024);
            let r = unsafe { sys::syscall3(nr::TCP_SEND, self.sock, data.as_ptr() as u64, n as u64) };
            let sent = sys::check(r)? as usize;
            data = &data[sent..];
        }
        Ok(())
    }

    /// Receive into `buf`; Ok(0) = the other side closed.
    pub fn read(&self, buf: &mut [u8], timeout_ms: u64) -> Result<usize> {
        let r = unsafe { sys::syscall4(nr::TCP_RECV, self.sock, buf.as_mut_ptr() as u64, buf.len() as u64, timeout_ms) };
        sys::check(r).map(|n| n as usize)
    }

    /// Read until the other side closes (at most `limit` bytes).
    pub fn read_to_end(&self, limit: usize, mut progress: impl FnMut(usize)) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = alloc::vec![0u8; 16 * 1024];
        loop {
            let n = self.read(&mut buf, 20_000)?;
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&buf[..n]);
            progress(out.len());
            if out.len() >= limit {
                return Ok(out);
            }
        }
    }
}

impl Drop for TcpStream {
    fn drop(&mut self) {
        unsafe { sys::syscall1(nr::TCP_CLOSE, self.sock) };
    }
}

/// A parsed `http://host[:port]/path` address.
pub struct Url {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

pub fn parse_url(u: &str) -> Option<Url> {
    let (https, rest) = if let Some(r) = u.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = u.strip_prefix("http://") {
        (false, r)
    } else {
        (false, u)
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (hostport, if https { 443 } else { 80 }),
    };
    if host.is_empty() {
        return None;
    }
    Some(Url { https, host: String::from(host), port, path: String::from(path) })
}

/// Random bytes from the kernel.
pub fn random(buf: &mut [u8]) {
    for chunk in buf.chunks_mut(64 * 1024) {
        unsafe { sys::syscall2(nr::RANDOM, chunk.as_mut_ptr() as u64, chunk.len() as u64) };
    }
}

impl crate::tls::Transport for TcpStream {
    fn send(&mut self, data: &[u8]) -> core::result::Result<(), String> {
        self.write_all(data).map_err(|_| String::from("sending failed"))
    }
    fn recv(&mut self, buf: &mut [u8]) -> core::result::Result<usize, String> {
        self.read(buf, 20_000).map_err(|e| if e == crate::sys::Error::WouldBlock { String::from("the server stopped answering") } else { String::from("the connection closed") })
    }
}

/// Root certificates for HTTPS (the Mozilla set in the boot image).
pub fn roots() -> &'static crate::tls::x509::Roots {
    static ROOTS: crate::sync::Mutex<Option<&'static crate::tls::x509::Roots>> = crate::sync::Mutex::new(None);
    let mut r = ROOTS.lock();
    *r.get_or_insert_with(|| {
        let pem = crate::fs::read("linux/etc/ssl/certs/ca-certificates.crt").unwrap_or_default();
        alloc::boxed::Box::leak(alloc::boxed::Box::new(crate::tls::x509::Roots::from_pem(&pem)))
    })
}

/// Unix time from the real-time clock.
pub fn unix_time() -> i64 {
    let t = crate::process::time_now();
    let days = crate::tls::x509::days_from_civil(t.year as i64, t.month as i64, t.day as i64);
    days * 86_400 + t.hour as i64 * 3600 + t.min as i64 * 60 + t.sec as i64
}

/// An open HTTPS (TLS 1.3) connection.
pub type TlsStream = crate::tls::TlsStream<TcpStream>;

/// Open a TLS connection to `host:port` with certificate checks.
pub fn tls_connect(host: &str, port: u16) -> core::result::Result<TlsStream, String> {
    let ip = resolve(host).map_err(|_| alloc::format!("could not find {host}"))?;
    let s = TcpStream::connect(ip, port).map_err(|_| alloc::format!("could not connect to {host}"))?;
    let roots = roots();
    if roots.certs.is_empty() {
        return Err(String::from("no root certificates installed"));
    }
    let cfg = crate::tls::Config { roots, now: unix_time(), insecure: false };
    crate::tls::connect(s, host, &cfg, &mut |b: &mut [u8]| random(b)).map_err(|e| alloc::format!("secure connection to {host} failed: {e}"))
}

fn read_all(s: &mut TlsStream, limit: usize, progress: &mut impl FnMut(usize)) -> core::result::Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = alloc::vec![0u8; 16 * 1024];
    loop {
        let n = s.read(&mut buf)?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
        progress(out.len());
        if out.len() >= limit {
            return Ok(out);
        }
    }
}

enum Conn {
    Plain(TcpStream),
    Tls(TlsStream),
}

impl Conn {
    fn read(&mut self, buf: &mut [u8]) -> core::result::Result<usize, String> {
        match self {
            Conn::Plain(s) => s.read(buf, 30_000).map_err(|_| String::from("the download stopped")),
            Conn::Tls(s) => s.read(buf),
        }
    }
}

/// HTTP or HTTPS GET with progress: `progress(body bytes so far, total if
/// the server said)` returns false to cancel. Follows up to 5 redirects.
/// Returns (status, headers, body).
pub fn fetch(url: &str, mut progress: impl FnMut(usize, Option<usize>) -> bool) -> core::result::Result<(u32, String, Vec<u8>), String> {
    let mut url = String::from(url.trim());
    for _ in 0..6 {
        let u = parse_url(&url).ok_or_else(|| String::from("that is not a web address"))?;
        let req = alloc::format!("GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: QuartzOS/0.1\r\nAccept: */*\r\nConnection: close\r\n\r\n", u.path, u.host);
        let mut conn = if u.https {
            let mut s = tls_connect(&u.host, u.port)?;
            s.write_all(req.as_bytes())?;
            Conn::Tls(s)
        } else {
            let ip = resolve(&u.host).map_err(|_| alloc::format!("could not find {}", u.host))?;
            let s = TcpStream::connect(ip, u.port).map_err(|_| alloc::format!("could not connect to {}", u.host))?;
            s.write_all(req.as_bytes()).map_err(|_| String::from("sending the request failed"))?;
            Conn::Plain(s)
        };
        let mut all: Vec<u8> = Vec::new();
        let mut head: Option<usize> = None;
        let mut total: Option<usize> = None;
        let mut buf = alloc::vec![0u8; 32 * 1024];
        loop {
            let n = conn.read(&mut buf)?;
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buf[..n]);
            if head.is_none() {
                if let Some(p) = all.windows(4).position(|w| w == b"\r\n\r\n") {
                    head = Some(p);
                    let h = String::from_utf8_lossy(&all[..p]).to_lowercase();
                    total = h.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok());
                    if let Some(t) = total {
                        all.reserve(t);
                    }
                }
            }
            let body = head.map_or(0, |h| all.len() - h - 4);
            if !progress(body, total) {
                return Err(String::from("cancelled"));
            }
            if body > quartz_abi::MAX_FILE {
                return Err(alloc::format!("the file is larger than {} MB", quartz_abi::MAX_FILE >> 20));
            }
            if total.is_some_and(|t| body >= t) {
                break;
            }
        }
        let split = head.ok_or_else(|| String::from("the server's answer was not HTTP"))?;
        let headers = String::from_utf8_lossy(&all[..split]).into_owned();
        let status: u32 = headers.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        if (300..400).contains(&status) {
            if let Some(loc) = headers.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.eq_ignore_ascii_case("location") { Some(v.trim()) } else { None }
            }) {
                let scheme = if u.https { "https" } else { "http" };
                url = if loc.starts_with("//") {
                    alloc::format!("{scheme}:{loc}")
                } else if loc.starts_with('/') {
                    alloc::format!("{scheme}://{}{}", u.host, loc)
                } else {
                    String::from(loc)
                };
                continue;
            }
        }
        all.drain(..split + 4);
        return Ok((status, headers, all));
    }
    Err(String::from("too many redirects"))
}

/// HTTP or HTTPS GET: (status, headers, body). Follows up to 5 redirects.
pub fn http_get(url: &str, mut progress: impl FnMut(usize)) -> core::result::Result<(u32, String, Vec<u8>), String> {
    fetch(url, |n, _| {
        progress(n);
        true
    })
}

/// A Wi-Fi network seen in the last scan.
#[derive(Clone)]
pub struct WifiNet {
    pub ssid: String,
    pub bssid: String,
    pub channel: u32,
    /// dBm (negative; closer to 0 is stronger)
    pub signal: i32,
    /// "open", "WPA2", "WPA3" or "other"
    pub security: String,
}

fn wifi_call(op: u64, a: &[u8], b: &[u8]) -> u64 {
    unsafe { sys::syscall5(nr::WIFI, op, a.as_ptr() as u64, a.len() as u64, b.as_ptr() as u64, b.len() as u64) }
}

fn wifi_text(op: u64) -> String {
    let mut buf = alloc::vec![0u8; 16 * 1024];
    let n = unsafe { sys::syscall5(nr::WIFI, op, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0) };
    let n = sys::check(n).unwrap_or(0) as usize;
    buf.truncate(n.min(buf.len()));
    String::from_utf8_lossy(&buf).into_owned()
}

/// (state, card, network, detail) - state is off, starting, error, ready,
/// scanning, connecting or connected. `None` without a Wi-Fi card.
pub fn wifi_state() -> Option<(String, String, String, String)> {
    let t = wifi_text(0);
    let l = t.lines().find_map(|l| l.strip_prefix("wifi="))?;
    let f: Vec<&str> = l.split('|').collect();
    let g = |i: usize| String::from(*f.get(i).unwrap_or(&""));
    Some((g(0), g(1), g(2), g(3)))
}

pub fn wifi_networks() -> Vec<WifiNet> {
    wifi_text(0)
        .lines()
        .filter_map(|l| l.strip_prefix("wifiap="))
        .filter_map(|l| {
            let f: Vec<&str> = l.split('|').collect();
            if f.len() < 5 {
                return None;
            }
            Some(WifiNet { ssid: f[0].into(), bssid: f[1].into(), channel: f[2].parse().unwrap_or(0), signal: f[3].parse().unwrap_or(-100), security: f[4].into() })
        })
        .collect()
}

pub fn wifi_log() -> String {
    wifi_text(4)
}

pub fn wifi_scan() {
    wifi_call(1, &[], &[]);
}

/// Join a network (the password is ignored for open networks). The kernel
/// remembers it and joins it again at the next start.
pub fn wifi_connect(ssid: &str, password: &str) {
    wifi_call(2, ssid.as_bytes(), password.as_bytes());
}

pub fn wifi_disconnect() {
    wifi_call(3, &[], &[]);
}

/// Signal as 0..=4 bars.
pub fn wifi_bars(dbm: i32) -> u32 {
    match dbm {
        d if d >= -55 => 4,
        d if d >= -65 => 3,
        d if d >= -75 => 2,
        d if d >= -85 => 1,
        _ => 0,
    }
}
