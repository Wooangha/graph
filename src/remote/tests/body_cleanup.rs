//! Rejected bodies must not allocate their declared length or become another request.
use super::*;
use std::io::{BufRead, BufReader, ErrorKind};

struct Wire(BufReader<TcpStream>);

impl Wire {
    fn new(f: &Fixture) -> Self {
        let socket = TcpStream::connect(("127.0.0.1", f.server.port())).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        socket.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
        Self(BufReader::new(socket))
    }

    fn send(&mut self, bytes: &[u8]) {
        self.0.get_mut().write_all(bytes).unwrap();
    }

    fn headers(&mut self, method: &str, path: &str, framing: &str, token: Option<&str>) {
        let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
        self.send(format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}{framing}\r\n").as_bytes());
    }

    fn response(&mut self) -> (u16, Value) {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        let status = line.split_whitespace().nth(1).unwrap().parse().unwrap();
        let mut length = None;
        loop {
            line.clear();
            assert!(self.0.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("Content-Length")
            {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let mut body = vec![0; length.expect("known-size JSON response")];
        self.0.read_exact(&mut body).unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    fn closed(&mut self) {
        let mut byte = [0];
        match self.0.read(&mut byte) {
            Ok(0) => (),
            Err(e) if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted) => (),
            other => panic!("incomplete body connection was reused or left waiting: {other:?}"),
        }
    }
}

fn ping(f: &Fixture) {
    assert_eq!(client(f).call("GET", "/api/ping", None).unwrap()["ok"], true);
}

#[test]
fn rejected_huge_lengths_close_without_waiting_and_other_connections_keep_working() {
    let f = fixture();
    for path in ["/api/graphs", "/api/attachments", "/api/attachments/raw"] {
        let mut wire = Wire::new(&f);
        // A pipelined-looking body must never be parsed as another HTTP request.
        wire.send(format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 100000000000\r\n\r\nGET /api/ping HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes());
        assert_eq!(wire.response().0, 401);
        wire.closed();
        ping(&f);
    }
}

#[test]
fn authenticated_oversized_bodies_and_chunks_close_after_the_error() {
    let f = fixture();
    let data = vec![b' '; MAX_BODY_BYTES as usize + 1];
    for path in ["/api/graphs", "/api/attachments"] {
        for chunked in [false, true] {
            let mut wire = Wire::new(&f);
            let framing = if chunked { "Transfer-Encoding: chunked\r\n" } else { "Content-Length: 100000000000\r\n" };
            wire.headers("POST", path, framing, Some(f.server.token()));
            if chunked {
                wire.send(format!("{:x}\r\n", data.len() + 128).as_bytes());
            }
            wire.send(&data);
            assert_eq!(wire.response().0, 413);
            wire.closed();
            ping(&f);
        }
    }
}

#[test]
fn unread_chunks_close_and_a_slow_body_does_not_hold_up_other_connections() {
    let f = fixture();
    let mut chunked = Wire::new(&f);
    chunked.headers("POST", "/api/graphs", "Transfer-Encoding: chunked\r\n", None);
    assert_eq!(chunked.response().0, 401);
    chunked.closed();
    // Within the discard budget cleanup still waits for the body, as upstream did.
    // Only that connection's worker waits; another connection can make progress.
    let mut slow = Wire::new(&f);
    slow.headers("POST", "/api/graphs", "Content-Length: 2000000\r\n", None);
    assert_eq!(slow.response().0, 401);
    let start = Instant::now();
    for _ in 0..3 {
        slow.send(b"x");
        ping(&f);
    }
    eprintln!("three independent pings during a slow body: {:?}", start.elapsed());
    drop(slow);
    ping(&f);
}

#[test]
fn normal_keep_alive_large_json_and_complete_chunks_still_work() {
    let f = fixture();
    let mut wire = Wire::new(&f);
    let body = format!("{{\"unused\":\"{}\"}}", "x".repeat(MAX_BODY_BYTES as usize - 128));
    for chunked in [false, true, false] {
        let framing = if chunked {
            "Transfer-Encoding: chunked\r\n".to_string()
        } else {
            format!("Content-Length: {}\r\n", body.len())
        };
        // The store operation accepts a JSON body, including unknown fields.
        wire.headers("POST", "/api/store/set_active", &framing, Some(f.server.token()));
        if chunked {
            wire.send(format!("{:x}\r\n", body.len()).as_bytes());
        }
        wire.send(body.as_bytes());
        if chunked {
            wire.send(b"\r\n0\r\n\r\n");
        }
        assert_eq!(wire.response().0, 200);
        wire.headers("GET", "/api/ping", "", Some(f.server.token()));
        assert_eq!(wire.response().0, 200);
    }
    // A rejected but completely supplied fixed-length body can be drained and reused.
    wire.headers("POST", "/api/graphs", "Content-Length: 32768\r\n", None);
    wire.send(&vec![b'x'; 32768]);
    assert_eq!(wire.response().0, 401);
    wire.headers("GET", "/api/ping", "", Some(f.server.token()));
    assert_eq!(wire.response().0, 200);
}

#[test]
fn attachment_uploads_with_fixed_and_chunked_bodies_keep_the_connection_usable() {
    let f = fixture();
    // Unit-test attachment storage is temporary (attachments_dir uses test_store_root).
    let body = br#"{"ext":"png","data_base64":"aGVsbG8="}"#;
    let mut wire = Wire::new(&f);
    for chunked in [false, true] {
        let framing = if chunked {
            "Transfer-Encoding: chunked\r\n".to_string()
        } else {
            format!("Content-Length: {}\r\n", body.len())
        };
        wire.headers("POST", "/api/attachments", &framing, Some(f.server.token()));
        if chunked {
            wire.send(format!("{:x}\r\n", body.len()).as_bytes());
        }
        wire.send(body);
        if chunked {
            wire.send(b"\r\n0\r\n\r\n");
        }
        let (status, result) = wire.response();
        assert_eq!(status, 200);
        let path = result["path"].as_str().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"hello");
        std::fs::remove_file(path).unwrap();
        wire.headers("GET", "/api/ping", "", Some(f.server.token()));
        assert_eq!(wire.response().0, 200);
    }
}
