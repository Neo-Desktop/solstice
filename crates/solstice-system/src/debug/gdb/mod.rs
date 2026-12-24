//! The GDB remote serial protocol's server (`[debug] gdb_listen`): GDB and LLDB attach to the
//! machine as to a remote stub (GDB manual, "Remote Protocol").  The server binds the
//! validated address, names it in the session (`gdb.port`), and serves each connection on a
//! thread of its own as the debugger's controlling client; a second connection while one
//! controls the machine is answered with the backend's `busy` refusal; at most
//! [`CONNECTIONS_MAX`] are served at once, and one more is sent an error packet and closed.  The protocol has no
//! authentication: beyond the loopback address it is reached only through a trusted tunnel.
//!
//! A target description carries no byte order: GDB is told `set architecture
//! powerpc:common64` and `set endian big` before `target remote ADDR`; LLDB takes both from
//! `qHostInfo` (`gdb-remote ADDR`; monitor commands as `process plugin packet monitor ...`).
//!
//! * [`packet`] -- framing, checksums, escapes, run-length decoding
//! * [`target`] -- the register layout and the target description
//! * [`conn`] -- one connection: packets to backend commands, stop replies
//! * [`monitor`] -- the `monitor` commands; [`families`] -- the families' mapping points

pub mod conn;
pub mod families;
pub mod monitor;
pub mod packet;
mod screen;
pub mod target;
#[cfg(test)]
mod tests;

use solstice_host::fs::Duplicate;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::discovery::{self, Endpoint};
use super::{DebugHandle, Frontend};
use conn::{Conn, Input};

/// The connections served at once (the native API's limit too).
pub const CONNECTIONS_MAX: usize = 8;
/// The decoded events the reader thread holds for its connection; past it the reader waits.
const READ_QUEUE_MAX: usize = 256;

/// The connections served, by number.
type Open = Arc<Mutex<Vec<(u64, TcpStream)>>>;

/// The running server: what `shutdown` stops.
pub struct GdbServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    open: Open,
}

impl Frontend for GdbServer {
    fn name(&self) -> &str {
        "gdb"
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // the reading side closes: each connection tells its client the run ended, then goes
        for (_, s) in super::handle::lock(&self.open).drain(..) {
            solstice_host::net::end_reading(&s);
        }
    }
}

impl GdbServer {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }
}

/// Bind `addr`, name it in `session`, and serve.
pub fn start(addr: SocketAddr, handle: &DebugHandle, session: &Path, say: &mut dyn FnMut(&str)) -> Result<GdbServer, String> {
    let listener = TcpListener::bind(addr).map_err(|e| format!("[debug] gdb_listen {addr}: {e}{}", crate::link::bind_refusal(&e)))?;
    let local = listener.local_addr().map_err(|e| format!("[debug] gdb_listen {addr}: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| format!("[debug] gdb_listen {addr}: {e}"))?;
    discovery::publish(session, Endpoint::Gdb, local).map_err(|e| format!("{}: {e}", session.join(discovery::GDB_PORT_FILE).display()))?;
    say(&format!(
        "DEBUG| gdb endpoint {local} (the GDB remote protocol has no authentication; reach it from another host only through a trusted tunnel)"
    ));
    let stop = Arc::new(AtomicBool::new(false));
    let open = Arc::new(Mutex::new(Vec::new()));
    let (h, s, o) = (handle.clone(), stop.clone(), open.clone());
    std::thread::Builder::new()
        .name("gdb-listen".into())
        .spawn(move || listen(listener, h, s, o))
        .map_err(|e| format!("[debug] gdb_listen {addr}: {e}"))?;
    Ok(GdbServer { addr: local, stop, open })
}

fn listen(listener: TcpListener, handle: DebugHandle, stop: Arc<AtomicBool>, open: Open) {
    let next = AtomicU64::new(1);
    while !stop.load(Ordering::Relaxed) && !handle.gone() {
        match listener.accept() {
            Ok((stream, _)) => {
                let id = next.fetch_add(1, Ordering::Relaxed);
                {
                    let mut list = super::handle::lock(&open);
                    if list.len() >= CONNECTIONS_MAX {
                        drop(list);
                        let _ = stream.set_nonblocking(false);
                        let why = format!("E.refused: too many connections ({CONNECTIONS_MAX} are served at once)");
                        let _ = (&stream).write_all(&packet::frame(why.as_bytes()));
                        solstice_host::net::end_connection(&stream);
                        continue;
                    }
                    match stream.duplicate() {
                        Ok(s) => list.push((id, s)),
                        Err(_) => continue,
                    }
                }
                let (h, o) = (handle.clone(), open.clone());
                let spawned = std::thread::Builder::new().name("gdb-conn".into()).spawn(move || {
                    connection(stream, h);
                    super::handle::lock(&o).retain(|(i, _)| *i != id);
                });
                if spawned.is_err() {
                    super::handle::lock(&open).retain(|(i, _)| *i != id);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// One connection: a reader thread decoding the client's bytes, this thread answering.
fn connection(stream: TcpStream, handle: DebugHandle) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let Ok(mut reader) = stream.duplicate() else { return };
    let (tx, rx) = std::sync::mpsc::sync_channel(READ_QUEUE_MAX);
    let spawned = std::thread::Builder::new().name("gdb-read".into()).spawn(move || {
        let mut decoder = packet::Decoder::default();
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    for e in decoder.feed(&buf[..n]) {
                        if tx.send(Input::Event(e)).is_err() {
                            return;
                        }
                    }
                }
            }
        }
        let _ = tx.send(Input::Closed);
    });
    if spawned.is_err() {
        return;
    }
    Conn::new(stream, rx, handle).serve();
}
