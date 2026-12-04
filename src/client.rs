//! A minimal HTTP/1.1 client over standard-library TCP (no proxy, no client crate), used by the
//! CLI to reach the daemon.

use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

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

/// One request to `127.0.0.1:port`. `Host` is `127.0.0.1:<port>` unless `headers` has one.
/// The body is read by length, so the client closes the connection first.
pub fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8], timeout: Duration) -> io::Result<Response> {
    let mut s = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), timeout)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    if !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("host")) {
        head += &format!("Host: 127.0.0.1:{port}\r\n");
    }
    for (n, v) in headers {
        head += &format!("{n}: {v}\r\n");
    }
    head += &format!("Content-Length: {}\r\n\r\n", body.len());
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    read_response(BufReader::new(s))
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn read_line(r: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Err(bad("connection closed early"));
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
            body.resize(at + size, 0);
            r.read_exact(&mut body[at..])?;
            read_line(&mut r)?;
        }
    } else if let Some(len) = resp.header("content-length") {
        body.resize(len.parse().map_err(|_| bad("bad content-length"))?, 0);
        r.read_exact(&mut body)?;
    } else {
        r.read_to_end(&mut body)?;
    }
    Ok(Response { body, ..resp })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    pub version: String,
    pub api: u64,
}

/// `/health` with a fresh random `c`; succeeds only when the proof matches `token`, so the
/// caller may send the token afterwards.
pub fn health(port: u16, token: &str) -> Result<Health, String> {
    let c = crate::auth::hex(&crate::auth::random_bytes(16));
    let r = request(port, "GET", &format!("/health?c={c}"), &[], b"", Duration::from_secs(3)).map_err(|e| format!("no answer on port {port}: {e}"))?;
    let v = r.json();
    if r.status != 200 || v["proof"].as_str() != Some(crate::auth::health_proof(token, &c).as_str()) {
        return Err(format!("the answer on port {port} has no valid proof (HTTP {})", r.status));
    }
    Ok(Health { version: v["version"].as_str().unwrap_or("").to_string(), api: v["api"].as_u64().unwrap_or(0) })
}
