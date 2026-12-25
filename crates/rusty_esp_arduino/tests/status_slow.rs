//! A client that sends its request a byte at a time does not hold the
//! status-only server past its request timeout: one thread answers every
//! hub. A request in pieces that arrives in time is answered like any other.
//! Its own binary: the facade keeps one server per process.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use rusty_esp_arduino::prelude::*;

const POLL: &[u8] = b"GET /v1/status HTTP/1.1\r\nHost: board\r\n\r\n";

fn reply(mut s: TcpStream) -> String {
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn a_dripping_client_is_let_go_and_a_split_request_is_answered() {
    stream::on_status(|_| r#"{"pair":"ready"}"#.to_owned());
    assert!(stream::listen_status(0), "{:?}", last_error());
    let target = format!("127.0.0.1:{}", stream::listen_addr().unwrap().port());

    // in pieces, in time
    let mut split = TcpStream::connect(&target).unwrap();
    split.set_nodelay(true).unwrap();
    for piece in POLL.chunks(5) {
        split.write_all(piece).unwrap();
        std::thread::sleep(Duration::from_millis(2));
    }
    let whole = reply(split);
    assert!(whole.starts_with("HTTP/1.1 200"), "{whole}");
    assert!(whole.ends_with(r#"{"pair":"ready"}"#), "{whole}");

    // a byte every 200 ms, well inside the timeout of any one read, for ten
    // seconds
    let mut drip = TcpStream::connect(&target).unwrap();
    drip.set_nodelay(true).unwrap();
    drip.write_all(b"GET /").unwrap();
    let dripper = std::thread::spawn(move || {
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(200));
            if drip.write_all(b"x").is_err() {
                break;
            }
        }
    });
    std::thread::sleep(Duration::from_millis(100));
    let asked = Instant::now();
    let mut hub = TcpStream::connect(&target).unwrap();
    hub.write_all(POLL).unwrap();
    let answer = reply(hub);
    let waited = asked.elapsed();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(
        waited < Duration::from_secs(5),
        "the hub waited {waited:?} behind a dripping client"
    );
    dripper.join().unwrap();
}
