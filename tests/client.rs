//! The HTTP client never trusts sizes from a peer whose proof it has not checked (spec section 2):
//! an over-size answer is an error, not a crash, so a helper still prints `Bearer invalid`.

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
