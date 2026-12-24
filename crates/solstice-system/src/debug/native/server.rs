//! The native API's endpoint: a TCP listener (`[debug] api_listen`) whose connections speak one
//! JSON object a line each way.  The endpoint speaks first (`hello`); a connection's first
//! request must carry the session's token, or it is answered `refused` and closed; after it,
//! each request `{"id": ..., "op": "family.verb", ...}` is answered `{"id": ..., "ok": true, ...}`
//! or `{"id": ..., "ok": false, "error": KIND, "message": TEXT}`, in order.

use solstice_host::fs::Duplicate;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use solstice_formats::json::{self, Object, Value};

use super::ops::Native;
use crate::debug::discovery::{self, Endpoint};
use crate::debug::handle::lock;
use crate::debug::{DebugError, DebugHandle, Frontend};

/// The protocol's version, in the hello.
pub const PROTOCOL: u64 = 1;
/// The longest request line taken (a write's bytes in hex fit).
pub const LINE_MAX: u64 = 4 << 20;
/// The connections served at once.
pub const CONNECTIONS_MAX: usize = 8;
/// The longest line taken before the token: a first request is short.
pub const AUTH_LINE_MAX: u64 = 4096;
/// How long a connection has, from its accept, to send its whole first request.
pub const AUTH_WITHIN: Duration = if cfg!(test) { Duration::from_secs(2) } else { Duration::from_secs(10) };

/// The running endpoint.
pub struct NativeServer {
    addr: SocketAddr,
    native: Arc<Native>,
    stop: Arc<AtomicBool>,
    conns: Arc<Mutex<Vec<(u64, TcpStream)>>>,
    accept: Option<JoinHandle<()>>,
}

impl NativeServer {
    /// Bind `addr`, name it in the session directory `session`, serve.  `allow_remote`: a
    /// client beyond the loopback address is served (else refused at connect).
    pub fn start(addr: SocketAddr, allow_remote: bool, handle: &DebugHandle, session: &Path) -> Result<NativeServer, String> {
        let listener = TcpListener::bind(addr).map_err(|e| format!("[debug] api_listen {addr}: {e}{}", crate::link::bind_refusal(&e)))?;
        let bound = listener.local_addr().map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        discovery::publish(session, Endpoint::Api, bound).map_err(|e| format!("{}: {e}", session.join(discovery::DEBUG_PORT_FILE).display()))?;
        let native = Arc::new(Native::new(handle.clone()));
        let stop = Arc::new(AtomicBool::new(false));
        let conns: Arc<Mutex<Vec<(u64, TcpStream)>>> = Arc::new(Mutex::new(Vec::new()));
        let (n, s, c) = (native.clone(), stop.clone(), conns.clone());
        let accept = std::thread::Builder::new()
            .name("debug-api".into())
            .spawn(move || accept_loop(listener, allow_remote, n, s, c))
            .map_err(|e| e.to_string())?;
        Ok(NativeServer { addr: bound, native, stop, conns, accept: Some(accept) })
    }

    /// The address bound.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Frontend for NativeServer {
    fn name(&self) -> &str {
        "native"
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.native.close();
        for (_, s) in lock(&self.conns).drain(..) {
            solstice_host::net::end_connection(&s);
        }
        if let Some(t) = self.accept.take() {
            let _ = t.join();
        }
    }
}

impl Drop for NativeServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn accept_loop(listener: TcpListener, allow_remote: bool, native: Arc<Native>, stop: Arc<AtomicBool>, conns: Arc<Mutex<Vec<(u64, TcpStream)>>>) {
    let next = AtomicU64::new(1);
    while !stop.load(Ordering::Relaxed) {
        let (stream, peer) = match listener.accept() {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
        };
        let _ = stream.set_nonblocking(false);
        let refuse = |why: &str| {
            let mut s = &stream;
            let _ = s.write_all(answer(&Value::Null, Err(DebugError::new("refused", why))).as_bytes());
        };
        if !allow_remote && !peer.ip().is_loopback() {
            refuse("the endpoint serves the loopback address only ([debug] allow_remote)");
            continue;
        }
        let id = next.fetch_add(1, Ordering::Relaxed);
        {
            let mut list = lock(&conns);
            if list.len() >= CONNECTIONS_MAX {
                drop(list);
                refuse("too many connections");
                continue;
            }
            match stream.duplicate() {
                Ok(c) => list.push((id, c)),
                Err(_) => continue,
            }
        }
        let guard = Leaving { id, native: native.clone(), conns: conns.clone() };
        let spawned = std::thread::Builder::new().name(format!("debug-api-{id}")).spawn(move || {
            let guard = guard;
            serve(id, stream, &guard.native);
        });
        if spawned.is_err() {
            lock(&conns).retain(|(i, _)| *i != id);
        }
    }
}

/// A connection's thread ends, or unwinds: the attachment it held waits for the next, and its
/// place in the list is free.
pub(super) struct Leaving {
    pub(super) id: u64,
    pub(super) native: Arc<Native>,
    pub(super) conns: Arc<Mutex<Vec<(u64, TcpStream)>>>,
}

impl Drop for Leaving {
    fn drop(&mut self) {
        self.native.gone(self.id);
        lock(&self.conns).retain(|(i, _)| *i != self.id);
    }
}

/// An answer's line: `ok` and the reply's members, or the error's kind and message.
pub fn answer(id: &Value, r: Result<Object, DebugError>) -> String {
    let mut o = Object::new().with("id", id.clone());
    match r {
        Ok(members) => {
            o.set("ok", true);
            for (k, v) in members.iter() {
                if k != "id" && k != "ok" {
                    o.set(k, v.clone());
                }
            }
        }
        Err(e) => {
            o.set("ok", false);
            o.set("error", e.kind);
            o.set("message", e.message);
        }
    }
    let mut line = Value::Object(o).dump();
    line.push('\n');
    line
}

/// A connection's reads, each ended by the deadline while one is set (the handshake's: a
/// client trickling bytes cannot hold the connection past it).
struct Timed<'s> {
    stream: &'s TcpStream,
    deadline: Option<Instant>,
}

impl Read for Timed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(end) = self.deadline {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            self.stream.set_read_timeout(Some(left))?;
        }
        let mut s = self.stream;
        s.read(buf)
    }
}

/// A line of at most `max` bytes; `None` at the end.
fn read_line(r: &mut impl BufRead, max: u64) -> Option<Result<String, &'static str>> {
    let mut buf = Vec::new();
    match r.by_ref().take(max).read_until(b'\n', &mut buf) {
        Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => Some(Err("no request in time")),
        Ok(0) | Err(_) => None,
        Ok(_) if buf.last() != Some(&b'\n') && buf.len() as u64 >= max => Some(Err("the line is too long")),
        Ok(_) => Some(String::from_utf8(buf).map_err(|_| "the line is not UTF-8")),
    }
}

/// A request: its id, its op, the rest as arguments.
fn request(line: &str) -> Result<(Value, Object), (Value, DebugError)> {
    let bad = |id: Value, why: String| (id, DebugError::new("bad-request", why));
    let v = json::parse(line.trim()).map_err(|e| bad(Value::Null, format!("not JSON: {e}")))?;
    let Value::Object(o) = v else { return Err(bad(Value::Null, "a request is a JSON object".into())) };
    Ok((o.get("id").cloned().unwrap_or(Value::Null), o))
}

fn serve(conn: u64, stream: TcpStream, native: &Native) {
    let Ok(peek) = stream.duplicate() else { return };
    let mut out = &stream;
    let hello = Object::new()
        .with("hello", "solstice-debug")
        .with("protocol", PROTOCOL)
        .with("version", crate::version::line())
        .with("auth", "the first request carries \"token\": the session's debug.token");
    if out.write_all(format!("{}\n", Value::Object(hello).dump()).as_bytes()).is_err() {
        return;
    }
    let mut reader = BufReader::new(Timed { stream: &stream, deadline: Some(Instant::now() + AUTH_WITHIN) });
    let mut authenticated = false;
    // whether the client is still there: no bytes waiting is alive, an orderly close is not
    let alive = || {
        let _ = peek.set_nonblocking(true);
        let mut b = [0u8; 1];
        let gone = match peek.peek(&mut b) {
            Ok(n) => n == 0,
            Err(e) => e.kind() != std::io::ErrorKind::WouldBlock,
        };
        let _ = peek.set_nonblocking(false);
        !gone
    };
    while let Some(line) = read_line(&mut reader, if authenticated { LINE_MAX } else { AUTH_LINE_MAX }) {
        let reply = match line {
            Err(why) => {
                let kind = if authenticated { "bad-request" } else { "refused" };
                let _ = out.write_all(answer(&Value::Null, Err(DebugError::new(kind, why))).as_bytes());
                return;
            }
            Ok(line) if line.trim().is_empty() => continue,
            Ok(line) => match request(&line) {
                Err(_) if !authenticated => {
                    let _ = out.write_all(answer(&Value::Null, Err(DebugError::new("refused", "the first request is a JSON object carrying the session's token"))).as_bytes());
                    return;
                }
                Err((id, e)) => answer(&id, Err(e)),
                Ok((id, o)) => {
                    if !authenticated {
                        let given = o.get("token").and_then(Value::as_str).unwrap_or("");
                        if !native.handle().token_matches(given) {
                            let _ = out.write_all(answer(&id, Err(DebugError::new("refused", "the first request carries the session's token (debug.token)"))).as_bytes());
                            return;
                        }
                        authenticated = true;
                        reader.get_mut().deadline = None;
                        let _ = stream.set_read_timeout(None);
                    }
                    let op = o.get("op").and_then(Value::as_str).unwrap_or("").to_string();
                    let mut args = Object::new();
                    for (k, v) in o.iter() {
                        if !matches!(k, "id" | "op" | "token") {
                            args.set(k, v.clone());
                        }
                    }
                    let r = if op.is_empty() { Err(DebugError::new("bad-request", "op: required")) } else { native.perform(conn, &op, &args, &alive) };
                    answer(&id, r)
                }
            },
        };
        if out.write_all(reply.as_bytes()).is_err() {
            return;
        }
    }
}
