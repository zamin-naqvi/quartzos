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

/// A plain-HTTP GET: (status, headers, body). Follows up to 4 redirects.
/// HTTPS needs TLS, which QuartzOS does not have yet.
pub fn http_get(url: &str, mut progress: impl FnMut(usize)) -> core::result::Result<(u32, String, Vec<u8>), String> {
    let mut url = String::from(url);
    for _ in 0..5 {
        let u = parse_url(&url).ok_or_else(|| String::from("that is not a web address"))?;
        if u.https {
            return Err(String::from("https:// needs TLS encryption, which QuartzOS does not have yet (http:// works)"));
        }
        let ip = resolve(&u.host).map_err(|_| alloc::format!("could not find {}", u.host))?;
        let s = TcpStream::connect(ip, u.port).map_err(|_| alloc::format!("could not connect to {}", u.host))?;
        let req = alloc::format!("GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: QuartzOS/0.1\r\nAccept: */*\r\nConnection: close\r\n\r\n", u.path, u.host);
        s.write_all(req.as_bytes()).map_err(|_| String::from("sending the request failed"))?;
        let all = s.read_to_end(32 * 1024 * 1024, &mut progress).map_err(|_| String::from("the download stopped"))?;
        let split = all.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| String::from("the server's answer was not HTTP"))?;
        let head = String::from_utf8_lossy(&all[..split]).into_owned();
        let status: u32 = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        if (300..400).contains(&status) {
            if let Some(loc) = head.lines().find_map(|l| l.strip_prefix("Location: ").or_else(|| l.strip_prefix("location: "))) {
                url = if loc.starts_with('/') { alloc::format!("http://{}{}", u.host, loc) } else { String::from(loc.trim()) };
                continue;
            }
        }
        return Ok((status, head, all[split + 4..].to_vec()));
    }
    Err(String::from("too many redirects"))
}
