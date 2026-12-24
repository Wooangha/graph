use crate::connection::Connection;
use crate::util::MessagesQueue;
use crate::{HTTPVersion, Header, Message, Response};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// Whole-phase deadlines and budgets for one plain HTTP server.
/// Servers built without these retain their original behavior.
#[derive(Clone, Debug)]
pub struct Limits {
    pub head: Duration,
    pub body: Duration,
    pub write: Duration,
    pub idle: Duration,
    pub max_connections: usize,
    pub max_head_bytes: usize,
    pub max_discard: usize,
}

/// How long, and for how much more input, a connection stays after its last answer (see
/// [`linger`]).
const LINGER: Duration = Duration::from_secs(1);
const LINGER_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub(crate) struct Connections {
    inner: Mutex<ConnectionsInner>,
}

#[derive(Default)]
struct ConnectionsInner {
    closed: bool,
    next: u64,
    sockets: HashMap<u64, Connection>,
}

impl Connections {
    pub(crate) fn register(
        self: &Arc<Self>,
        socket: &Connection,
        max: usize,
    ) -> io::Result<Option<Arc<SocketGuard>>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.closed || inner.sockets.len() >= max {
            let _ = socket.shutdown(Shutdown::Both);
            return Ok(None);
        }
        let id = inner.next;
        inner.next = inner.next.wrapping_add(1);
        let control = socket.try_clone()?;
        let registered = socket.try_clone()?;
        let guard = Arc::new(SocketGuard {
            socket: control,
            registry: Arc::downgrade(self),
            id,
        });
        inner.sockets.insert(id, registered);
        Ok(Some(guard))
    }

    pub(crate) fn close(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.closed = true;
        for (_, socket) in inner.sockets.drain() {
            socket.abort();
        }
    }

    fn is_closed(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).closed
    }
}

pub(crate) struct SocketGuard {
    socket: Connection,
    registry: Weak<Connections>,
    id: u64,
}

impl SocketGuard {
    pub(crate) fn shutdown(&self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            registry
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .sockets
                .remove(&self.id);
        }
    }
}

fn timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "HTTP deadline elapsed")
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(timeout)
}

fn normalize(error: io::Error) -> io::Error {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ) {
        timeout()
    } else {
        error
    }
}

struct Input {
    reader: BufReader<Connection>,
    buffered_at: Instant,
}

impl Input {
    fn read_until(&mut self, buf: &mut [u8], deadline: Instant) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.reader.buffer().is_empty() {
            self.reader
                .get_ref()
                .set_read_timeout(Some(remaining(deadline)?))?;
            match self.reader.fill_buf() {
                Ok([]) => return Ok(0),
                Ok(_) => self.buffered_at = Instant::now(),
                // A read with a timeout is also interrupted when the PC wakes from sleep.
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => return Err(normalize(e)),
            }
        }
        remaining(deadline)?;
        let n = buf.len().min(self.reader.buffer().len());
        buf[..n].copy_from_slice(&self.reader.buffer()[..n]);
        self.reader.consume(n);
        Ok(n)
    }
}

struct Body {
    input: Arc<Mutex<Input>>,
    deadline: Instant,
    closed: Arc<AtomicBool>,
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let result = self
            .input
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .read_until(buf, self.deadline);
        if result.is_err() {
            self.closed.store(true, Ordering::Release);
        }
        result
    }
}

struct Output {
    socket: Connection,
    guard: Arc<SocketGuard>,
    started: Option<Instant>,
    budget: Duration,
}

impl Output {
    fn prepare(&mut self) -> io::Result<()> {
        let started = *self.started.get_or_insert_with(Instant::now);
        let deadline = started.checked_add(self.budget).ok_or_else(timeout)?;
        self.socket.set_write_timeout(Some(remaining(deadline)?))
    }

    fn finish<T>(&self, result: io::Result<T>) -> io::Result<T> {
        result.map_err(|error| {
            self.guard.shutdown();
            normalize(error)
        })
    }
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let result = self.prepare().and_then(|_| self.socket.write(buf));
        self.finish(result)
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = self.prepare().and_then(|_| self.socket.flush());
        self.finish(result)
    }
}

fn head(
    input: &mut Input,
    limits: &Limits,
) -> Result<Option<(crate::Method, String, HTTPVersion, Vec<Header>)>, u16> {
    let mut byte = [0];
    let idle = Instant::now().checked_add(limits.idle).ok_or(400u16)?;
    match input.read_until(&mut byte, idle) {
        Ok(0) | Err(_) => return Ok(None), // Idle expiry is silent, including before the first request.
        Ok(_) => (),
    }
    // Pipelined bytes can already have arrived with the previous request.
    let deadline = input.buffered_at.checked_add(limits.head).ok_or(408u16)?;
    let mut line = Vec::new();
    let mut total = 0usize;
    let mut first = None;
    let mut headers = Vec::new();
    loop {
        remaining(deadline).map_err(|_| 408u16)?;
        total += 1;
        if total > limits.max_head_bytes {
            return Err(431);
        }
        line.push(byte[0]);
        if line.ends_with(b"\r\n") {
            line.truncate(line.len() - 2);
            if !line.is_ascii() {
                return Err(400);
            }
            let text = std::str::from_utf8(&line).map_err(|_| 400u16)?;
            if first.is_none() {
                first = Some(crate::client::parse_request_line(text.trim()).map_err(|_| 400u16)?);
            } else if text.is_empty() {
                let (method, path, version) = first.unwrap();
                if version > HTTPVersion(1, 1) {
                    return Err(505);
                }
                return Ok(Some((method, path, version, headers)));
            } else {
                headers.push(text.trim().parse().map_err(|_| 400u16)?);
            }
            line.clear();
        }
        match input.read_until(&mut byte, deadline) {
            Ok(0) => return Ok(None),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(408),
            Err(_) => return Ok(None),
        }
    }
}

/// Ends a connection so that its last answer arrives. Closing a socket over input nobody read
/// resets the connection, and Windows then throws away what the client has received but not read
/// yet. So only our side ends here, and what still comes is dropped until the client ends too.
fn linger(input: &mut Input, socket: &Connection, registry: &Connections) {
    if socket.shutdown(Shutdown::Write).is_err() {
        return;
    }
    let deadline = Instant::now() + LINGER;
    let mut dropped = [0; 4096];
    let mut left = LINGER_BYTES;
    while left > 0 && !registry.is_closed() {
        match input.read_until(&mut dropped, deadline) {
            Ok(0) | Err(_) => return,
            Ok(n) => left = left.saturating_sub(n),
        }
    }
}

pub(crate) fn serve(
    socket: Connection,
    guard: Arc<SocketGuard>,
    registry: Arc<Connections>,
    limits: Limits,
    messages: Arc<MessagesQueue<Message>>,
) {
    let remote = match socket.try_clone().and_then(|mut socket| socket.peer_addr()) {
        Ok(remote) => remote,
        Err(_) => return,
    };
    let input = Arc::new(Mutex::new(Input {
        reader: BufReader::with_capacity(1024, socket),
        buffered_at: Instant::now(),
    }));
    // Whether the last thing on the connection was an answer.
    let mut answered = false;
    while !registry.is_closed() {
        let parsed = head(
            &mut input.lock().unwrap_or_else(|e| e.into_inner()),
            &limits,
        );
        let writer = match guard.socket.try_clone() {
            Ok(socket) => Output {
                socket,
                guard: guard.clone(),
                started: None,
                budget: limits.write,
            },
            Err(_) => break,
        };
        let (method, path, version, headers) = match parsed {
            Ok(Some(head)) => head,
            Ok(None) => {
                answered = false;
                break;
            }
            Err(status) => {
                answered = true;
                let _ =
                    Response::empty(status).raw_print(writer, HTTPVersion(1, 1), &[], false, None);
                break;
            }
        };
        let body_deadline = match Instant::now().checked_add(limits.body) {
            Some(at) => at,
            None => break,
        };
        let close_after = version == HTTPVersion(1, 0)
            || headers.iter().any(|header| {
                header.field.equiv("Connection")
                    && header
                        .value
                        .as_str()
                        .to_ascii_lowercase()
                        .split(',')
                        .any(|value| matches!(value.trim(), "close" | "upgrade"))
            });
        let closed = Arc::new(AtomicBool::new(false));
        let body = Body {
            input: input.clone(),
            deadline: body_deadline,
            closed: closed.clone(),
        };
        let request = crate::request::new_request_with_limit(
            false,
            method,
            path,
            version,
            headers,
            remote,
            body,
            writer,
            closed.clone(),
            Some(limits.max_discard),
        );
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                let status = match error {
                    crate::request::RequestCreationError::ExpectationFailed => 417,
                    crate::request::RequestCreationError::CreationIoError(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        408
                    }
                    _ => 400,
                };
                answered = true;
                if let Ok(socket) = guard.socket.try_clone() {
                    let writer = Output {
                        socket,
                        guard: guard.clone(),
                        started: None,
                        budget: limits.write,
                    };
                    let _ = Response::empty(status).raw_print(
                        writer,
                        HTTPVersion(1, 1),
                        &[],
                        false,
                        None,
                    );
                }
                break;
            }
        };
        let (tx, rx) = mpsc::channel();
        messages.push(request.with_notify_sender(tx).into());
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) if registry.is_closed() => break,
                Err(_) => (),
            }
        }
        answered = true;
        if close_after || closed.load(Ordering::Acquire) {
            break;
        }
    }
    // Not after `close`: a request still handed out may hold the input.
    if answered && !registry.is_closed() {
        linger(
            &mut input.lock().unwrap_or_else(|e| e.into_inner()),
            &guard.socket,
            &registry,
        );
    }
    guard.shutdown();
}
