//! A minimal HTTP/1.1 client over standard-library TCP (no proxy, no client crate), used by the
//! CLI to reach the daemon.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    /// Header names in lowercase.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == &name.to_ascii_lowercase()).map(|(_, v)| v.as_str())
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

/// One request to `127.0.0.1:port`; `timeout` is the total for the whole exchange. `Host` is
/// `127.0.0.1:<port>` unless `headers` has one. The body is read by length, so the client closes
/// the connection first.
pub fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8], timeout: Duration) -> io::Result<Response> {
    request_until(port, method, path, headers, body, Instant::now() + timeout)
}

fn left(until: Instant) -> io::Result<Duration> {
    until
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .map(|d| d.max(Duration::from_millis(1)))
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "deadline reached"))
}

/// A stream with per-call timeouts: a `TcpStream` (tests inject a slow writer).
#[doc(hidden)]
pub trait Timeouts {
    fn read_timeout(&self, d: Duration) -> io::Result<()>;
    fn write_timeout(&self, d: Duration) -> io::Result<()>;
}

impl Timeouts for &TcpStream {
    fn read_timeout(&self, d: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(d))
    }
    fn write_timeout(&self, d: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(d))
    }
}

/// A stream whose every read and write gets the time left until one total deadline; none starts past it.
#[doc(hidden)]
pub struct Limited<S> {
    pub s: S,
    pub until: Instant,
}

impl<S: Read + Timeouts> Read for Limited<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.s.read_timeout(left(self.until)?)?;
        self.s.read(buf)
    }
}

impl<S: Write + Timeouts> Write for Limited<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.s.write_timeout(left(self.until)?)?;
        self.s.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.s.flush()
    }
}

/// `request` with one total deadline: the time left is recomputed before the connect, every write and
/// every read.
pub fn request_until(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8], until: Instant) -> io::Result<Response> {
    exchange(&connect(port, until)?, port, method, path, headers, body, until)
}

/// A connection to `127.0.0.1:port` before the deadline `until`.
pub fn connect(port: u16, until: Instant) -> io::Result<TcpStream> {
    TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), left(until)?)
}

/// One request on an open connection before the deadline `until`. The answer is read by its length or chunks,
/// so a keep-alive connection can carry the next request.
pub fn exchange(s: &TcpStream, port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8], until: Instant) -> io::Result<Response> {
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    if !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("host")) {
        head += &format!("Host: 127.0.0.1:{port}\r\n");
    }
    for (n, v) in headers {
        head += &format!("{n}: {v}\r\n");
    }
    head += &format!("Content-Length: {}\r\n\r\n", body.len());
    // the head and the body share the deadline: each write gets the time left, none starts past it
    let mut w = Limited { s, until };
    w.write_all(head.as_bytes())?;
    w.write_all(body)?;
    read_response(BufReader::new(Limited { s, until }))
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// A peer is trusted only after its proof checks out, so every size it sends is capped: an over-size
/// answer is `InvalidData` (a wrong proof to `probe`), never an allocation the process cannot survive.
const MAX_LINE: u64 = 8 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_BODY: usize = 4 * 1024 * 1024;

fn read_line(r: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    if r.take(MAX_LINE).read_line(&mut line)? == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed early"));
    }
    if !line.ends_with('\n') && line.len() as u64 >= MAX_LINE {
        return Err(bad("line too long"));
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn read_response(mut r: impl BufRead) -> io::Result<Response> {
    let status_line = read_line(&mut r)?;
    let status = status_line.split(' ').nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| bad("bad status line"))?;
    let mut headers = Vec::new();
    loop {
        let line = read_line(&mut r)?;
        if line.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADERS {
            return Err(bad("too many headers"));
        }
        let (n, v) = line.split_once(':').ok_or_else(|| bad("bad header"))?;
        headers.push((n.trim().to_ascii_lowercase(), v.trim().to_string()));
    }
    let resp = Response { status, headers, body: Vec::new() };
    let mut body = Vec::new();
    if resp.header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        loop {
            let size_line = read_line(&mut r)?;
            let size = usize::from_str_radix(size_line.split(';').next().unwrap_or("").trim(), 16).map_err(|_| bad("bad chunk size"))?;
            if size == 0 {
                while !read_line(&mut r)?.is_empty() {}
                break;
            }
            let at = body.len();
            if size > MAX_BODY - at {
                return Err(bad("body too large"));
            }
            body.resize(at + size, 0);
            r.read_exact(&mut body[at..])?;
            read_line(&mut r)?;
        }
    } else if let Some(len) = resp.header("content-length") {
        let len: usize = len.parse().map_err(|_| bad("bad content-length"))?;
        if len > MAX_BODY {
            return Err(bad("body too large"));
        }
        body.resize(len, 0);
        r.read_exact(&mut body)?;
    } else {
        r.take(MAX_BODY as u64 + 1).read_to_end(&mut body)?;
        if body.len() > MAX_BODY {
            return Err(bad("body too large"));
        }
    }
    Ok(Response { body, ..resp })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    pub version: String,
    pub api: u64,
    /// `"elevated": true` (0010 section 10); absent means false.
    pub elevated: bool,
}

/// What a `/health` request found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// Nothing usable answered: no listener, a timeout, or a connection that closed without an answer.
    NoAnswer(String),
    /// Something answered, but not with a proof under our token (or there is no token to check it with).
    WrongProof(String),
    Ok(Health),
}

/// `/health` with a fresh random `c` before the deadline `until`. `Probe::Ok` only when the proof matches
/// `token`, so the caller may send the token afterwards; with no token any answer is a wrong proof.
pub fn probe(port: u16, token: Option<&str>, until: Instant) -> Probe {
    match connect(port, until) {
        Ok(s) => prove(&s, port, token, until),
        Err(e) => Probe::NoAnswer(format!("no answer on port {port}: {e}")),
    }
}

/// `probe` on an open connection, which a caller may then use for the token (the MCP relay, 0003 spec section 4).
pub fn prove(s: &TcpStream, port: u16, token: Option<&str>, until: Instant) -> Probe {
    let c = crate::auth::hex(&crate::auth::random_bytes(16));
    let r = match exchange(s, port, "GET", &format!("/health?c={c}"), &[], b"", until) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::InvalidData => return Probe::WrongProof(format!("the answer on port {port} is not valid HTTP: {e}")),
        Err(e) => return Probe::NoAnswer(format!("no answer on port {port}: {e}")),
    };
    let v = r.json();
    match token {
        Some(t) if r.status == 200 && v["proof"].as_str() == Some(crate::auth::health_proof(t, &c).as_str()) => {
            Probe::Ok(Health { version: v["version"].as_str().unwrap_or("").to_string(), api: v["api"].as_u64().unwrap_or(0), elevated: v["elevated"].as_bool().unwrap_or(false) })
        }
        Some(_) => Probe::WrongProof(format!("the answer on port {port} has no valid proof (HTTP {})", r.status)),
        None => Probe::WrongProof(format!("something answers on port {port}, but there is no token file to check its proof")),
    }
}

/// `probe` as a Result within 3 seconds in total.
pub fn health(port: u16, token: &str) -> Result<Health, String> {
    match probe(port, Some(token), Instant::now() + Duration::from_secs(3)) {
        Probe::Ok(h) => Ok(h),
        Probe::NoAnswer(e) | Probe::WrongProof(e) => Err(e),
    }
}
