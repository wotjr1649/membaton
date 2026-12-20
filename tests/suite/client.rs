//! The HTTP client never trusts sizes from a peer whose proof it has not checked (spec section 2):
//! an over-size answer is an error, not a crash, so a caller can report it.

use membaton::client::{self, Probe};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

/// A listener on a free port that answers one request with `answer`.
fn answer_once(answer: Vec<u8>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = s.write_all(&answer);
        }
    });
    port
}

fn wrong_proof(answer: &[u8]) {
    let port = answer_once(answer.to_vec());
    match client::probe(port, Some(&"a".repeat(64)), Instant::now() + Duration::from_secs(3)) {
        Probe::WrongProof(_) => {}
        other => panic!("expected a wrong proof, got {other:?}"),
    }
}

#[test]
fn a_huge_content_length_is_a_wrong_proof() {
    wrong_proof(b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999999\r\n\r\n");
    wrong_proof(b"HTTP/1.1 200 OK\r\nContent-Length: 18446744073709551615\r\n\r\n");
}

#[test]
fn a_huge_chunk_is_a_wrong_proof() {
    wrong_proof(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n");
}

#[test]
fn an_endless_header_line_or_too_many_headers_is_a_wrong_proof() {
    let mut long = b"HTTP/1.1 200 OK\r\nX: ".to_vec();
    long.extend(std::iter::repeat_n(b'a', 20_000));
    wrong_proof(&long);
    let mut many = b"HTTP/1.1 200 OK\r\n".to_vec();
    for i in 0..100 {
        many.extend(format!("X-{i}: v\r\n").as_bytes());
    }
    many.extend(b"\r\n");
    wrong_proof(&many);
}

/// A peer that takes the whole head in one write, then 4 body bytes per write; its third body write returns only once the
/// deadline has passed. It records each write's timeout and whether it was set before the write.
struct Peer {
    until: Instant,
    timeouts: std::cell::RefCell<Vec<Duration>>,
    writes: Vec<(usize, usize)>,
}

impl Write for Peer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = if self.writes.is_empty() { buf.len() } else { buf.len().min(4) };
        self.writes.push((self.timeouts.borrow().len(), n));
        if self.writes.len() == 4 {
            while Instant::now() <= self.until {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl client::Timeouts for Peer {
    fn read_timeout(&self, _: Duration) -> std::io::Result<()> {
        Ok(())
    }
    fn write_timeout(&self, d: Duration) -> std::io::Result<()> {
        self.timeouts.borrow_mut().push(d);
        Ok(())
    }
}

/// One deadline covers the whole request: the head, then each partial body write, gets only the time left until it, and
/// once it has passed no write starts (as `client::exchange` writes them).
#[test]
fn every_write_of_a_request_gets_the_time_left_and_none_starts_past_it() {
    let until = Instant::now() + Duration::from_secs(5);
    let head = b"POST /mcp HTTP/1.1\r\nContent-Length: 64\r\n\r\n";
    let mut w = client::Limited { s: Peer { until, timeouts: Default::default(), writes: Vec::new() }, until };
    w.write_all(head).unwrap();
    let e = w.write_all(&[b'x'; 64]).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::TimedOut, "{e}");
    let p = &w.s;
    // the head whole, three body writes, the fourth refused before it started
    assert_eq!(p.writes, [(1, head.len()), (2, 4), (3, 4), (4, 4)], "each write after its own timeout");
    let t = p.timeouts.borrow();
    assert!(t.windows(2).all(|d| d[1] <= d[0]) && t[0] <= Duration::from_secs(5), "the time left, never reset: {t:?}");
}
