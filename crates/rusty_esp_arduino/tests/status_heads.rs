//! A status request of any length the server takes, in one piece or many, is
//! answered the same: the lengths around the short buffer and around the
//! full one, split at every kind of place. Its own binary: the facade keeps
//! one server per process.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use rusty_esp_arduino::prelude::*;
use rusty_esp_video_esp::net::MAX_REQUEST_BYTES;

/// A poll padded to exactly `len` bytes.
fn poll(len: usize) -> Vec<u8> {
    let (head, tail) = ("GET /v1/status HTTP/1.1\r\nX-Pad: ", "\r\n\r\n");
    let pad = len - head.len() - tail.len();
    format!("{head}{}{tail}", "p".repeat(pad)).into_bytes()
}

fn ask(target: &str, request: &[u8], piece: usize) -> String {
    let mut s = TcpStream::connect(target).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.set_nodelay(true).unwrap();
    for p in request.chunks(piece) {
        s.write_all(p).unwrap();
        if piece < request.len() {
            std::thread::sleep(Duration::from_micros(500));
        }
    }
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn a_head_of_any_length_and_split_is_answered_the_same() {
    stream::on_status(|_| r#"{"pair":"ready"}"#.to_owned());
    assert!(stream::listen_status(0), "{:?}", last_error());
    let target = format!("127.0.0.1:{}", stream::listen_addr().unwrap().port());
    let expect = ask(&target, &poll(60), 60);
    assert!(expect.starts_with("HTTP/1.1 200 OK\r\n"), "{expect}");
    assert!(expect.ends_with(r#"{"pair":"ready"}"#), "{expect}");

    let max = MAX_REQUEST_BYTES;
    for len in [
        100,
        253,
        254,
        255,
        256,
        257,
        258,
        259,
        260,
        511,
        513,
        max - 1,
        max,
    ] {
        let request = poll(len);
        // whole, in halves, and with the blank line cut at each of its bytes
        for piece in [len, len.div_ceil(2), len - 1, len - 2, len - 3, len - 4, 97] {
            assert_eq!(ask(&target, &request, piece), expect, "{len} by {piece}");
        }
    }
}
