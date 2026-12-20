//! TLS 1.3 client (RFC 8446), written for QuartzOS.
//!
//! Key exchange X25519 or P-256; ciphers ChaCha20-Poly1305, AES-128-GCM (SHA-256)
//! and AES-256-GCM (SHA-384); server authentication with ECDSA (P-256, P-384) and RSA
//! (PSS, PKCS #1 v1.5) certificates checked against the root certificates
//! shipped in the boot image, plus the host name and validity dates.
//! Not supported: TLS 1.2-only servers, HelloRetryRequest, session
//! resumption, client certificates.

pub mod aes;
pub mod bignum;
pub mod chacha;
pub mod ecc;
pub mod rsa;
pub mod sha2;
pub mod x25519;
pub mod x509;

use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

use sha2::Hash;
use x509::{Cert, Key, Roots, SigAlg};

/// A byte pipe underneath TLS (a TCP connection).
pub trait Transport {
    fn send(&mut self, data: &[u8]) -> Result<(), String>;
    /// Bytes received; 0 = closed.
    fn recv(&mut self, buf: &mut [u8]) -> Result<usize, String>;
}

#[derive(Clone, Copy, PartialEq)]
enum Suite {
    Chacha,
    Aes128,
    Aes256,
}

impl Suite {
    fn hash(self) -> Hash {
        if self == Suite::Aes256 { Hash::Sha384 } else { Hash::Sha256 }
    }
}

enum Cipher {
    Chacha([u8; 32]),
    Aes(aes::Gcm),
}

struct Dir {
    cipher: Cipher,
    iv: [u8; 12],
    seq: u64,
}

impl Dir {
    fn new(suite: Suite, secret: &[u8]) -> Dir {
        let h = suite.hash();
        let klen = if suite == Suite::Aes128 { 16 } else { 32 };
        let key = h.expand_label(secret, "key", &[], klen);
        let iv: [u8; 12] = h.expand_label(secret, "iv", &[], 12).try_into().unwrap();
        let cipher = match suite {
            Suite::Chacha => Cipher::Chacha(key.try_into().unwrap()),
            Suite::Aes128 | Suite::Aes256 => Cipher::Aes(aes::Gcm::new(&key)),
        };
        Dir { cipher, iv, seq: 0 }
    }
    fn nonce(&mut self) -> [u8; 12] {
        let mut n = self.iv;
        for (i, b) in self.seq.to_be_bytes().iter().enumerate() {
            n[4 + i] ^= b;
        }
        self.seq += 1;
        n
    }
    fn seal(&mut self, aad: &[u8], plain: &[u8]) -> Vec<u8> {
        let n = self.nonce();
        match &self.cipher {
            Cipher::Chacha(k) => chacha::seal(k, &n, aad, plain),
            Cipher::Aes(g) => g.seal(&n, aad, plain),
        }
    }
    fn open(&mut self, aad: &[u8], data: &[u8]) -> Option<Vec<u8>> {
        let n = self.nonce();
        match &self.cipher {
            Cipher::Chacha(k) => chacha::open(k, &n, aad, data),
            Cipher::Aes(g) => g.open(&n, aad, data),
        }
    }
}

pub struct TlsStream<T: Transport> {
    t: T,
    rx: Vec<u8>,
    read: Option<Dir>,
    write: Option<Dir>,
    plain: Vec<u8>,
    closed: bool,
}

/// Options for [`connect`].
pub struct Config<'a> {
    pub roots: &'a Roots,
    /// Unix time for certificate validity checks.
    pub now: i64,
    /// Skip certificate checks (testing only).
    pub insecure: bool,
}

fn u16b(v: usize) -> [u8; 2] {
    (v as u16).to_be_bytes()
}

fn ext(out: &mut Vec<u8>, ty: u16, body: &[u8]) {
    out.extend_from_slice(&ty.to_be_bytes());
    out.extend_from_slice(&u16b(body.len()));
    out.extend_from_slice(body);
}

fn client_hello(host: &str, random: &[u8], session: &[u8], public: &[u8; 32], p256: &[u8]) -> Vec<u8> {
    let mut exts = Vec::new();
    // server_name
    let mut sni = Vec::new();
    sni.extend_from_slice(&u16b(host.len() + 3));
    sni.push(0);
    sni.extend_from_slice(&u16b(host.len()));
    sni.extend_from_slice(host.as_bytes());
    ext(&mut exts, 0, &sni);
    ext(&mut exts, 10, &[0, 4, 0x00, 0x1d, 0x00, 0x17]); // supported_groups: x25519, secp256r1
    let sigs: [u16; 8] = [0x0403, 0x0503, 0x0804, 0x0805, 0x0806, 0x0401, 0x0501, 0x0601];
    let mut sa = u16b(sigs.len() * 2).to_vec();
    for s in sigs {
        sa.extend_from_slice(&s.to_be_bytes());
    }
    ext(&mut exts, 13, &sa); // signature_algorithms
    ext(&mut exts, 16, &[0, 9, 8, b'h', b't', b't', b'p', b'/', b'1', b'.', b'1']); // ALPN
    ext(&mut exts, 43, &[2, 0x03, 0x04]); // supported_versions: TLS 1.3
    ext(&mut exts, 45, &[1, 1]); // psk_key_exchange_modes
    let mut ks = Vec::new();
    ks.extend_from_slice(&u16b(36 + 4 + p256.len()));
    ks.extend_from_slice(&[0x00, 0x1d, 0x00, 0x20]);
    ks.extend_from_slice(public);
    ks.extend_from_slice(&[0x00, 0x17]);
    ks.extend_from_slice(&u16b(p256.len()));
    ks.extend_from_slice(p256);
    ext(&mut exts, 51, &ks); // key_share
    let mut body = vec![0x03, 0x03];
    body.extend_from_slice(random);
    body.push(session.len() as u8);
    body.extend_from_slice(session);
    body.extend_from_slice(&[0, 6, 0x13, 0x03, 0x13, 0x01, 0x13, 0x02]);
    body.extend_from_slice(&[1, 0]);
    body.extend_from_slice(&u16b(exts.len()));
    body.extend_from_slice(&exts);
    let mut msg = vec![1, 0, 0, 0];
    msg[1..4].copy_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    msg.extend_from_slice(&body);
    msg
}


impl<T: Transport> TlsStream<T> {
    fn raw_record(&mut self) -> Result<(u8, Vec<u8>), String> {
        loop {
            if self.rx.len() >= 5 {
                let len = u16::from_be_bytes([self.rx[3], self.rx[4]]) as usize;
                if len > 16384 + 256 {
                    return Err("record too large".into());
                }
                if self.rx.len() >= 5 + len {
                    let ty = self.rx[0];
                    let rec: Vec<u8> = self.rx.drain(..5 + len).collect();
                    return Ok((ty, rec));
                }
            }
            let mut buf = vec![0u8; 16 * 1024];
            let n = self.t.recv(&mut buf)?;
            if n == 0 {
                return Err("the connection closed".into());
            }
            self.rx.extend_from_slice(&buf[..n]);
        }
    }

    /// Next decrypted record: (content type, data).
    fn record(&mut self) -> Result<(u8, Vec<u8>), String> {
        loop {
            let (ty, rec) = self.raw_record()?;
            if ty == 20 {
                continue; // compatibility ChangeCipherSpec
            }
            let Some(dir) = self.read.as_mut() else {
                return Ok((ty, rec[5..].to_vec()));
            };
            if ty != 23 {
                if ty == 21 {
                    return Err(alert_text(&rec[5..]));
                }
                return Err(format!("unexpected record type {ty}"));
            }
            let mut inner = dir.open(&rec[..5], &rec[5..]).ok_or("a record failed to decrypt")?;
            while inner.last() == Some(&0) {
                inner.pop();
            }
            let ty = inner.pop().ok_or("empty record")?;
            if ty == 21 {
                if inner.get(1) == Some(&0) {
                    self.closed = true;
                    return Ok((21, Vec::new()));
                }
                return Err(alert_text(&inner));
            }
            return Ok((ty, inner));
        }
    }

    fn send_record(&mut self, ty: u8, data: &[u8]) -> Result<(), String> {
        let mut out = Vec::new();
        for chunk in data.chunks(16000) {
            match self.write.as_mut() {
                None => {
                    out.extend_from_slice(&[ty, 3, 1]);
                    out.extend_from_slice(&u16b(chunk.len()));
                    out.extend_from_slice(chunk);
                }
                Some(dir) => {
                    let mut inner = chunk.to_vec();
                    inner.push(ty);
                    let len = inner.len() + 16;
                    let hdr = [23, 3, 3, (len >> 8) as u8, len as u8];
                    let ct = dir.seal(&hdr, &inner);
                    out.extend_from_slice(&hdr);
                    out.extend_from_slice(&ct);
                }
            }
        }
        self.t.send(&out)
    }

    /// Write application data.
    pub fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        self.send_record(23, data)
    }

    /// Read application data; 0 = the server closed the connection.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        while self.plain.is_empty() {
            if self.closed {
                return Ok(0);
            }
            let (ty, data) = match self.record() {
                Ok(r) => r,
                Err(e) if e == "the connection closed" => return Ok(0),
                Err(e) => return Err(e),
            };
            match ty {
                23 => self.plain.extend_from_slice(&data),
                21 => return Ok(0),
                22 => {} // NewSessionTicket and other post-handshake messages
                _ => {}
            }
        }
        let n = buf.len().min(self.plain.len());
        buf[..n].copy_from_slice(&self.plain[..n]);
        self.plain.drain(..n);
        Ok(n)
    }

    pub fn into_inner(self) -> T {
        self.t
    }
}

fn alert_text(a: &[u8]) -> String {
    let code = a.get(1).copied().unwrap_or(0);
    let what = match code {
        40 => "handshake failure (the server supports none of our ciphers)",
        42 | 43 | 44 | 45 | 46 => "certificate problem",
        47 => "illegal parameter",
        70 => "protocol version (the server needs an older TLS version)",
        80 => "internal error on the server",
        112 => "unrecognised host name",
        _ => "alert",
    };
    format!("the server sent an alert {code}: {what}")
}

/// Connect TLS over `t` to `host`. `random` supplies the randomness.
pub fn connect<T: Transport>(t: T, host: &str, cfg: &Config, random: &mut dyn FnMut(&mut [u8])) -> Result<TlsStream<T>, String> {
    let mut s = TlsStream { t, rx: Vec::new(), read: None, write: None, plain: Vec::new(), closed: false };
    let mut secret = [0u8; 32];
    random(&mut secret);
    let public = x25519::public(&secret);
    let mut ecr = [0u8; 32];
    random(&mut ecr);
    let (ec_secret, ec_public) = ecc::p256_keypair(&ecr);
    let mut rnd = [0u8; 64];
    random(&mut rnd);
    let ch = client_hello(host, &rnd[..32], &rnd[32..], &public, &ec_public);
    let mut transcript = ch.clone();
    s.send_record(22, &ch)?;

    // ServerHello (plaintext)
    let (ty, sh) = s.record()?;
    if ty == 21 {
        return Err(alert_text(&sh));
    }
    if ty != 22 || sh.first() != Some(&2) || sh.len() < 4 {
        return Err("the server did not answer with a ServerHello".into());
    }
    let shlen = u32::from_be_bytes([0, sh[1], sh[2], sh[3]]) as usize;
    let sh = sh.get(..4 + shlen).ok_or("truncated ServerHello")?.to_vec();
    let body = &sh[4..];
    const HRR: [u8; 32] = [
        0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91, 0xc2, 0xa2, 0x11, 0x16, 0x7a, 0xbb, 0x8c, 0x5e,
        0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
    ];
    if body.get(2..34) == Some(&HRR[..]) {
        return Err("the server wants a key exchange we do not offer".into());
    }
    let sid_len = *body.get(34).ok_or("bad ServerHello")? as usize;
    let p = 35 + sid_len;
    let suite = match body.get(p..p + 2) {
        Some([0x13, 0x03]) => Suite::Chacha,
        Some([0x13, 0x01]) => Suite::Aes128,
        Some([0x13, 0x02]) => Suite::Aes256,
        _ => return Err("the server chose a cipher we did not offer".into()),
    };
    let mut q = p + 3;
    let ext_len = u16::from_be_bytes([*body.get(q).ok_or("bad ServerHello")?, *body.get(q + 1).ok_or("bad ServerHello")?]) as usize;
    q += 2;
    let exts = body.get(q..q + ext_len).ok_or("bad ServerHello")?;
    let (mut tls13, mut server_pub, mut server_ec) = (false, None, None);
    let mut i = 0;
    while i + 4 <= exts.len() {
        let et = u16::from_be_bytes([exts[i], exts[i + 1]]);
        let el = u16::from_be_bytes([exts[i + 2], exts[i + 3]]) as usize;
        let ed = exts.get(i + 4..i + 4 + el).ok_or("bad extension")?;
        match et {
            43 => tls13 = ed == [3, 4],
            51 if ed.len() >= 36 && ed[0..2] == [0, 0x1d] => server_pub = Some(<[u8; 32]>::try_from(&ed[4..36]).unwrap()),
            51 if ed.len() >= 69 && ed[0..2] == [0, 0x17] => server_ec = Some(ed[4..69].to_vec()),
            _ => {}
        }
        i += 4 + el;
    }
    if !tls13 {
        return Err("the server only speaks TLS 1.2 or older (QuartzOS needs TLS 1.3)".into());
    }
    let shared: Vec<u8> = if let Some(sp) = server_pub {
        let s = x25519::x25519(&secret, &sp);
        if s == [0u8; 32] {
            return Err("bad server key".into());
        }
        s.to_vec()
    } else if let Some(ep) = server_ec {
        ecc::p256_shared(&ec_secret, &ep).ok_or("bad server key")?
    } else {
        return Err("the server sent no key share".into());
    };
    transcript.extend_from_slice(&sh);

    // key schedule
    let h = suite.hash();
    let hl = h.len();
    let transcript_hash = |t: &[u8]| h.digest(t);
    let zero = alloc::vec![0u8; hl];
    let early = h.extract(&zero, &zero);
    let empty_hash = transcript_hash(&[]);
    let derived = h.expand_label(&early, "derived", &empty_hash, hl);
    let hs = h.extract(&derived, &shared);
    let th = transcript_hash(&transcript);
    let c_hs = h.expand_label(&hs, "c hs traffic", &th, hl);
    let s_hs = h.expand_label(&hs, "s hs traffic", &th, hl);
    s.read = Some(Dir::new(suite, &s_hs));

    // EncryptedExtensions, Certificate, CertificateVerify, Finished
    let mut hbuf: Vec<u8> = Vec::new();
    let mut chain: Vec<Cert> = Vec::new();
    let mut verified_cv = false;
    loop {
        while hbuf.len() < 4 || hbuf.len() < 4 + u32::from_be_bytes([0, hbuf[1], hbuf[2], hbuf[3]]) as usize {
            let (ty, data) = s.record()?;
            if ty != 22 {
                return Err(format!("unexpected message type {ty} during the handshake"));
            }
            hbuf.extend_from_slice(&data);
        }
        let len = u32::from_be_bytes([0, hbuf[1], hbuf[2], hbuf[3]]) as usize;
        let msg: Vec<u8> = hbuf.drain(..4 + len).collect();
        let body = &msg[4..];
        match msg[0] {
            8 => {}
            11 => {
                let ctx = *body.first().ok_or("bad Certificate")? as usize;
                let mut i = 1 + ctx + 3;
                while i + 3 <= body.len() {
                    let cl = u32::from_be_bytes([0, body[i], body[i + 1], body[i + 2]]) as usize;
                    let cd = body.get(i + 3..i + 3 + cl).ok_or("bad Certificate")?;
                    chain.push(Cert::parse(cd).ok_or("a certificate could not be read")?);
                    i += 3 + cl;
                    let el = u16::from_be_bytes([*body.get(i).unwrap_or(&0), *body.get(i + 1).unwrap_or(&0)]) as usize;
                    i += 2 + el;
                }
                if !cfg.insecure {
                    x509::verify_chain(&chain, host, cfg.now, cfg.roots)?;
                }
            }
            15 => {
                let scheme = u16::from_be_bytes([*body.first().ok_or("bad CertificateVerify")?, *body.get(1).ok_or("bad CertificateVerify")?]);
                let sl = u16::from_be_bytes([*body.get(2).unwrap_or(&0), *body.get(3).unwrap_or(&0)]) as usize;
                let sig = body.get(4..4 + sl).ok_or("bad CertificateVerify")?;
                let mut content = vec![0x20u8; 64];
                content.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
                content.extend_from_slice(&transcript_hash(&transcript));
                let alg = match scheme {
                    0x0403 => SigAlg::Ecdsa(Hash::Sha256),
                    0x0503 => SigAlg::Ecdsa(Hash::Sha384),
                    0x0603 => SigAlg::Ecdsa(Hash::Sha512),
                    0x0804 => SigAlg::RsaPss(Hash::Sha256),
                    0x0805 => SigAlg::RsaPss(Hash::Sha384),
                    0x0806 => SigAlg::RsaPss(Hash::Sha512),
                    _ => return Err(format!("unsupported signature scheme {scheme:#06x}")),
                };
                let key = chain.first().map(|c| &c.key).ok_or("CertificateVerify without a certificate")?;
                if !cfg.insecure && !x509::verify(key, alg, &content, sig) {
                    return Err("the server's handshake signature is wrong".into());
                }
                if matches!(key, Key::Unknown) && !cfg.insecure {
                    return Err("unsupported server key type".into());
                }
                verified_cv = true;
            }
            20 => {
                let fk = h.expand_label(&s_hs, "finished", &[], hl);
                let want = h.hmac(&fk, &[&transcript_hash(&transcript)]);
                if body != want {
                    return Err("the server's Finished message is wrong".into());
                }
                if !verified_cv && !cfg.insecure {
                    return Err("the server did not prove its identity".into());
                }
                transcript.extend_from_slice(&msg);
                break;
            }
            13 => return Err("the server asks for a client certificate (not supported)".into()),
            t => return Err(format!("unexpected handshake message {t}")),
        }
        transcript.extend_from_slice(&msg);
    }

    // application secrets from the transcript through the server Finished
    let th = transcript_hash(&transcript);
    let derived = h.expand_label(&hs, "derived", &empty_hash, hl);
    let master = h.extract(&derived, &zero);
    let c_ap = h.expand_label(&master, "c ap traffic", &th, hl);
    let s_ap = h.expand_label(&master, "s ap traffic", &th, hl);

    // our Finished
    s.t.send(&[20, 3, 3, 0, 1, 1])?;
    s.write = Some(Dir::new(suite, &c_hs));
    let fk = h.expand_label(&c_hs, "finished", &[], hl);
    let verify = h.hmac(&fk, &[&th]);
    let mut fin = vec![20, 0, 0, hl as u8];
    fin.extend_from_slice(&verify);
    s.send_record(22, &fin)?;
    s.read = Some(Dir::new(suite, &s_ap));
    s.write = Some(Dir::new(suite, &c_ap));
    Ok(s)
}
