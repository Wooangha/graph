use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tiny_http::{Request, Response, Server, StatusCode};

fn short_limits() -> tiny_http::Limits {
    tiny_http::Limits {
        head: Duration::from_millis(700),
        body: Duration::from_millis(700),
        write: Duration::from_millis(700),
        idle: Duration::from_secs(2),
        max_connections: 4,
        ..super::limits::limits()
    }
}

struct Harness {
    server: Arc<Server>,
    done: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Harness {
    fn limited(limits: tiny_http::Limits, handle: impl Fn(Request) + Send + Sync + 'static) -> Self {
        Self::new(Server::http_with_limits("127.0.0.1:0", limits).unwrap(), handle)
    }

    fn new(server: Server, handle: impl Fn(Request) + Send + Sync + 'static) -> Self {
        let server = Arc::new(server);
        let done = Arc::new(AtomicBool::new(false));
        let (s, d, handle) = (server.clone(), done.clone(), Arc::new(handle));
        let worker = thread::spawn(move || {
            let mut workers = Vec::new();
            while !d.load(Ordering::Acquire) {
                if let Some(request) = s.recv_timeout(Duration::from_millis(20)).unwrap() {
                    let handle = handle.clone();
                    workers.push(thread::spawn(move || handle(request)));
                }
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        Self { server, done, worker: Some(worker) }
    }

    fn address(&self) -> SocketAddr {
        self.server.server_addr().to_ip().unwrap()
    }

    fn wire(&self) -> Wire {
        Wire::connect(self.address())
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        self.server.close();
        self.worker.take().unwrap().join().unwrap();
    }
}

/// macOS refuses both for a socket the server has already reset, which ends every call at once anyway.
fn never_wait_long(socket: &TcpStream) {
    let limit = Some(Duration::from_secs(5));
    for set in [socket.set_read_timeout(limit), socket.set_write_timeout(limit)] {
        assert!(set.as_ref().err().is_none_or(|e| e.kind() == io::ErrorKind::InvalidInput), "{set:?}");
    }
}

struct Wire(BufReader<TcpStream>);

impl Wire {
    fn connect(address: SocketAddr) -> Self {
        let socket = TcpStream::connect(address).unwrap();
        never_wait_long(&socket);
        Self(BufReader::new(socket))
    }

    fn send(&mut self, data: &[u8]) {
        self.0.get_mut().write_all(data).unwrap();
    }

    fn response(&mut self) -> (u16, Vec<u8>) {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        let status = line.split_whitespace().nth(1).expect("HTTP status").parse().unwrap();
        let mut length = None;
        loop {
            line.clear();
            assert!(self.0.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let mut body = vec![0; length.expect("content length")];
        self.0.read_exact(&mut body).unwrap();
        (status, body)
    }

    fn closed(&mut self) {
        let mut byte = [0];
        match self.0.read(&mut byte) {
            Ok(0) => (),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe
                ) => {}
            other => panic!("connection remained open or sent unexpected data: {other:?}"),
        }
    }
}

fn echo(mut request: Request) {
    let mut body = Vec::new();
    match request.as_reader().read_to_end(&mut body) {
        Ok(_) => request.respond(Response::from_data(body)).unwrap(),
        Err(e) => {
            assert_eq!(e.kind(), io::ErrorKind::TimedOut);
            request.respond(Response::empty(408)).unwrap();
        }
    }
}

fn drip(socket: &TcpStream, bytes: Vec<u8>) -> JoinHandle<()> {
    let mut socket = socket.try_clone().unwrap();
    thread::spawn(move || {
        for byte in bytes {
            thread::sleep(Duration::from_millis(100));
            if socket.write_all(&[byte]).is_err() {
                break;
            }
        }
    })
}

#[test]
fn phone_http_limits_match_the_port_contract() {
    let limits = super::limits::limits();
    assert_eq!(
        (limits.head, limits.body, limits.write, limits.idle),
        (Duration::from_secs(10), Duration::from_secs(10), Duration::from_secs(60), Duration::from_secs(120))
    );
    assert_eq!((limits.max_connections, limits.max_head_bytes, limits.max_discard), (64, 32 * 1024, 64 * 1024));
}

#[test]
fn head_deadlines_are_total_and_oversized_heads_get_431() {
    let server = Harness::limited(short_limits(), echo);
    let mut wire = server.wire();
    wire.send(b"G");
    let dripper = drip(wire.0.get_ref(), b"ET / HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec());
    let start = Instant::now();
    assert_eq!(wire.response().0, 408);
    wire.closed();
    assert!(start.elapsed() < Duration::from_secs(4));
    drop(wire);
    dripper.join().unwrap();
    let server = Harness::limited(tiny_http::Limits { max_head_bytes: 512, ..short_limits() }, echo);
    let mut wire = server.wire();
    wire.send(format!("GET / HTTP/1.1\r\nHost: localhost\r\nLong: {}\r\n\r\n", "x".repeat(2048)).as_bytes());
    assert_eq!(wire.response().0, 431);
    wire.closed();
}

#[test]
fn body_deadlines_cover_eager_large_and_chunked_bodies() {
    let server = Harness::limited(short_limits(), echo);
    for framing in ["Content-Length: 100", "Content-Length: 4096", "Transfer-Encoding: chunked"] {
        let mut wire = server.wire();
        wire.send(format!("POST / HTTP/1.1\r\nHost: localhost\r\n{framing}\r\n\r\n").as_bytes());
        if framing.starts_with("Transfer") {
            wire.send(b"1000\r\n");
        }
        let dripper = drip(wire.0.get_ref(), vec![b'x'; 40]);
        let start = Instant::now();
        assert_eq!(wire.response().0, 408, "{framing}");
        wire.closed();
        assert!(start.elapsed() < Duration::from_secs(4));
        drop(wire);
        dripper.join().unwrap();
    }
}

#[test]
fn idle_expiry_is_silent_and_a_post_after_a_short_idle_works() {
    let server = Harness::limited(tiny_http::Limits { idle: Duration::from_millis(600), ..short_limits() }, echo);
    let mut idle = server.wire();
    idle.closed();
    let mut wire = server.wire();
    wire.send(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert_eq!(wire.response().0, 200);
    thread::sleep(Duration::from_millis(100));
    wire.send(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\n\r\nyes");
    assert_eq!(wire.response(), (200, b"yes".to_vec()));
    wire.closed();
}

#[test]
fn already_buffered_next_head_keeps_its_first_byte_deadline() {
    let server = Harness::limited(short_limits(), |request| {
        if request.url() == "/wait" {
            thread::sleep(Duration::from_millis(1100));
        }
        request.respond(Response::empty(200)).unwrap();
    });
    let mut wire = server.wire();
    wire.send(b"GET /wait HTTP/1.1\r\nHost: localhost\r\n\r\nGET /next");
    assert_eq!(wire.response().0, 200);
    assert_eq!(wire.response().0, 408);
    wire.closed();
}

#[test]
fn connection_slots_are_released_and_an_unlimited_server_is_independent() {
    let server = Harness::limited(
        tiny_http::Limits { head: Duration::from_secs(10), idle: Duration::from_secs(10), ..short_limits() },
        echo,
    );
    let mut held: Vec<_> = (0..4).map(|_| server.wire()).collect();
    for wire in &mut held {
        wire.send(b"G");
    }
    let mut excess = server.wire();
    excess.closed();
    let unlimited = Harness::new(Server::http("127.0.0.1:0").unwrap(), echo);
    let start = Instant::now();
    let mut other = unlimited.wire();
    other.send(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert_eq!(other.response().0, 200);
    assert!(start.elapsed() < Duration::from_secs(1));
    drop(held.pop());
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let mut next = server.wire();
        next.0.get_mut().write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").ok();
        let mut bytes = Vec::new();
        next.0.read_to_end(&mut bytes).ok();
        if bytes.starts_with(b"HTTP/1.1 200") {
            break;
        }
        assert!(Instant::now() < deadline, "slot was not released");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn rejected_bodies_are_bounded_and_never_become_another_request() {
    let server = Harness::limited(tiny_http::Limits { body: Duration::from_secs(5), ..short_limits() }, |request| {
        assert_eq!(request.url(), "/reject", "body became another request");
        request.reject(Response::from_data(vec![b'd'; 8192]).with_status_code(401)).unwrap();
    });
    for size in [2048, 64 * 1024, 64 * 1024 + 1, 100_000_000] {
        let mut wire = server.wire();
        wire.send(format!("POST /reject HTTP/1.1\r\nHost: localhost\r\nContent-Length: {size}\r\n\r\n").as_bytes());
        if size <= 64 * 1024 {
            let mut body = vec![b'x'; size];
            let fake = b"GET /wrong HTTP/1.1\r\nHost: localhost\r\n\r\n";
            body[..fake.len()].copy_from_slice(fake);
            wire.send(&body);
        }
        let start = Instant::now();
        assert_eq!(wire.response(), (401, vec![b'd'; 8192]));
        wire.closed();
        assert!(start.elapsed() < Duration::from_secs(3), "oversized cleanup waited for the body");
    }
    let mut wire = server.wire();
    wire.send(b"POST /reject HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nyes\r\n0\r\n\r\n");
    assert_eq!(wire.response(), (401, vec![b'd'; 8192]));
    wire.closed();
}

#[test]
fn ordinary_unread_bodies_use_the_same_cleanup_budget_and_body_deadline() {
    let server = Harness::limited(short_limits(), |request| {
        request.respond(Response::empty(403)).unwrap();
    });
    for framing in ["Content-Length: 65537", "Content-Length: 2048", "Transfer-Encoding: chunked"] {
        let mut wire = server.wire();
        wire.send(format!("POST / HTTP/1.1\r\nHost: localhost\r\n{framing}\r\n\r\n").as_bytes());
        if framing.starts_with("Transfer") {
            wire.send(b"1000\r\n");
        }
        assert_eq!(wire.response().0, 403);
        wire.closed();
    }
}

#[test]
fn a_client_that_does_not_read_releases_the_writer_at_its_deadline() {
    let (tx, rx) = mpsc::channel();
    let server = Harness::limited(short_limits(), move |request| {
        let response = Response::new(
            StatusCode(200),
            vec![],
            io::repeat(b'x').take(64 * 1024 * 1024),
            Some(64 * 1024 * 1024),
            None,
        );
        tx.send(request.respond(response).map_err(|e| e.kind())).unwrap();
    });
    let mut wire = server.wire();
    wire.send(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    let result = rx.recv_timeout(Duration::from_secs(6)).expect("writer stayed blocked");
    assert_eq!(result, Err(io::ErrorKind::TimedOut));
    // No large response is allocated or written to a file.
}

#[test]
fn close_shuts_idle_partial_body_and_writing_sockets_and_allows_rebinding() {
    let (tx, rx) = mpsc::channel();
    let server = Harness::limited(short_limits(), move |request| {
        tx.send(request).unwrap();
    });
    let mut idle = server.wire();
    let mut partial = server.wire();
    partial.send(b"GET / ");
    let mut active = server.wire();
    active.send(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2048\r\n\r\n");
    let mut request = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let address = server.address();
    let start = Instant::now();
    server.server.close();
    server.server.close();
    assert!(start.elapsed() < Duration::from_secs(1));
    idle.closed();
    partial.closed();
    active.closed();
    let mut bytes = Vec::new();
    // At its end or an error (macOS lets nothing be set on a socket that was shut down), but no body.
    request.as_reader().read_to_end(&mut bytes).ok();
    assert!(bytes.is_empty());
    drop(request);
    let deadline = Instant::now() + Duration::from_secs(3);
    let listener = loop {
        if let Ok(listener) = TcpListener::bind(address) {
            break listener;
        }
        assert!(Instant::now() < deadline, "port stayed open");
        thread::sleep(Duration::from_millis(10));
    };
    let replacement = Harness::new(Server::from_listener_with_limits(listener, None, short_limits()).unwrap(), echo);
    active.0.get_mut().write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").ok();
    active.closed();
    let mut fresh = replacement.wire();
    fresh.send(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert_eq!(fresh.response().0, 200);
}

#[test]
fn dropping_a_limited_server_closes_held_requests_but_legacy_drop_does_not() {
    for limited in [false, true] {
        let server = if limited {
            Server::http_with_limits("127.0.0.1:0", short_limits()).unwrap()
        } else {
            Server::http("127.0.0.1:0").unwrap()
        };
        let mut wire = Wire::connect(server.server_addr().to_ip().unwrap());
        wire.send(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let request = server.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
        drop(server);
        if limited {
            wire.closed();
        } else {
            request.respond(Response::from_string("legacy")).unwrap();
            assert_eq!(wire.response(), (200, b"legacy".to_vec()));
            continue;
        }
        drop(request);
    }
}

#[test]
fn close_interrupts_a_body_read_and_a_blocked_response_write() {
    for writing in [false, true] {
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let server = Harness::limited(
            tiny_http::Limits { body: Duration::from_secs(20), write: Duration::from_secs(20), ..short_limits() },
            move |mut request| {
                started_tx.send(()).unwrap();
                if writing {
                    let response = Response::new(
                        StatusCode(200),
                        vec![],
                        io::repeat(b'x').take(64 * 1024 * 1024),
                        Some(64 * 1024 * 1024),
                        None,
                    );
                    request.respond(response).ok();
                } else {
                    io::copy(request.as_reader(), &mut io::sink()).ok();
                    request.respond(Response::empty(200)).ok();
                }
                done_tx.send(()).unwrap();
            },
        );
        let mut wire = server.wire();
        if writing {
            wire.send(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        } else {
            wire.send(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4096\r\n\r\n");
        }
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        thread::sleep(Duration::from_millis(50));
        server.server.close();
        let done = done_rx.recv_timeout(Duration::from_secs(3));
        assert!(done.is_ok(), "closing did not interrupt a blocked {}", if writing { "write" } else { "read" });
        let read = io::copy(&mut wire.0, &mut io::sink());
        match read {
            Ok(n) => assert!(n < 64 * 1024 * 1024),
            Err(e) => assert!(matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted)),
        }
    }
}

#[test]
fn all_sixty_four_slots_expire_and_completed_or_panicking_requests_release_them() {
    let server = Harness::limited(
        tiny_http::Limits { max_connections: 64, idle: Duration::from_millis(900), ..short_limits() },
        echo,
    );
    let mut connections: Vec<_> = (0..64).map(|_| server.wire()).collect();
    let mut excess = server.wire();
    excess.closed();
    for wire in &mut connections {
        wire.closed();
    }
    let mut wire = server.wire();
    wire.send(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert_eq!(wire.response().0, 200);
    let server = Harness::limited(tiny_http::Limits { max_connections: 1, ..short_limits() }, |request| {
        if request.url() == "/panic" {
            panic!("handler failure");
        }
        request.respond(Response::empty(200)).unwrap();
    });
    for index in 0..12 {
        let mut wire = server.wire();
        wire.send(
            format!(
                "GET /{} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                if index % 2 == 0 { "panic" } else { "ok" }
            )
            .as_bytes(),
        );
        assert_eq!(wire.response().0, if index % 2 == 0 { 500 } else { 200 });
        wire.closed();
        // EOF precedes the worker's final guard drop by a few instructions.
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn closing_while_accept_is_busy_leaves_no_accepted_socket_waiting() {
    for _ in 0..8 {
        let server = Server::http_with_limits("127.0.0.1:0", short_limits()).unwrap();
        let address = server.server_addr().to_ip().unwrap();
        let (tx, rx) = mpsc::channel();
        let connector = thread::spawn(move || {
            for _ in 0..12 {
                if let Ok(socket) = TcpStream::connect_timeout(&address, Duration::from_millis(200)) {
                    never_wait_long(&socket);
                    tx.send(socket).unwrap();
                }
            }
        });
        let first = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        server.close();
        connector.join().unwrap();
        for mut socket in std::iter::once(first).chain(rx.try_iter()) {
            // A handshake can race listener closure before the socket is accepted.
            socket.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").ok();
            Wire(BufReader::new(socket)).closed();
        }
    }
}

#[test]
fn upgrade_headers_and_chunk_framing_do_not_bypass_bounded_rejection() {
    let server = Harness::limited(tiny_http::Limits { body: Duration::from_secs(5), ..short_limits() }, |request| {
        request.reject(Response::from_string("denied").with_status_code(401)).unwrap();
    });
    let mut wire = server.wire();
    wire.send(b"POST / HTTP/1.1\r\nHost: localhost\r\nConnection: upgrade\r\nUpgrade: unknown\r\nContent-Length: 2048\r\n\r\n");
    wire.send(&[b'x'; 2048]);
    assert_eq!(wire.response(), (401, b"denied".to_vec()));
    wire.closed();
    let mut wire = server.wire();
    wire.send(b"POST / HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n");
    wire.send(&[b'0'; 64 * 1024]);
    let start = Instant::now();
    assert_eq!(wire.response(), (401, b"denied".to_vec()));
    wire.closed();
    assert!(start.elapsed() < Duration::from_secs(3), "framing escaped the discard limit");
}
