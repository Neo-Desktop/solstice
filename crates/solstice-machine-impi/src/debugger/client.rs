//! The debugger's command line over TCP. A client (any line-oriented TCP client) sends one
//! command per line; every reply ends with a line holding a single `.`.

use solstice_host::fs::Duplicate;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

/// How long a wait for a client or a line sleeps between looks at the operator's stop signal.
const LOOK: Duration = Duration::from_millis(200);

/// A line from the client, or why there is none.
pub(super) enum Line {
    Got(String),
    /// The client went away.
    Gone,
    /// The operator's stop signal came while waiting.
    Abandon,
}

pub(super) struct Client {
    listener: TcpListener,
    addr: String,
    conn: Option<(BufReader<TcpStream>, TcpStream)>,
    /// The part of a command line read before a read timed out.
    partial: String,
    /// Asked while waiting: true gives up the wait (the operator's stop signal).
    abandon: Option<Box<dyn Fn() -> bool>>,
}

impl Client {
    /// Listen on `addr` (`host:port`).
    pub(super) fn listen(addr: &str) -> std::io::Result<Client> {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        // the address bound: port 0 asks for any free port, and this names the one taken
        let addr = listener.local_addr()?.to_string();
        Ok(Client { listener, addr, conn: None, partial: String::new(), abandon: None })
    }

    /// The address the listener is bound to (the port taken, when port 0 was asked).
    pub(super) fn addr(&self) -> std::net::SocketAddr {
        self.listener.local_addr().expect("a bound listener has an address")
    }

    pub(super) fn abandon_when(&mut self, f: Box<dyn Fn() -> bool>) {
        self.abandon = Some(f);
    }

    fn abandoned(&self) -> bool {
        self.abandon.as_ref().is_some_and(|f| f())
    }

    /// `text` and the closing `.` to the client, if one is connected.
    pub(super) fn send(&mut self, text: &str) {
        let Some((_, w)) = self.conn.as_mut() else { return };
        let mut s = text.to_string();
        if !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str(".\n");
        if w.write_all(s.as_bytes()).and_then(|_| w.flush()).is_err() {
            self.conn = None;
        }
    }

    /// Close the session's connection; the listener stays for the next client.
    pub(super) fn close(&mut self) {
        if let Some((_, s)) = self.conn.take() {
            solstice_host::net::end_connection(&s);
        }
        self.partial.clear();
    }

    /// While the machine runs: a client that connects waits for the next pause; one that sends a
    /// line asks for one (true).
    pub(super) fn interrupted(&mut self) -> bool {
        let Some((r, s)) = self.conn.as_mut() else {
            if let Ok((s, _)) = self.listener.accept() {
                let _ = s.set_nonblocking(false);
                if let Ok(c) = s.duplicate() {
                    self.partial.clear();
                    self.conn = Some((BufReader::new(c), s));
                }
            }
            return false;
        };
        if !r.buffer().is_empty() {
            return true;
        }
        let _ = s.set_nonblocking(true);
        let mut b = [0u8; 1];
        let got = s.peek(&mut b);
        let _ = s.set_nonblocking(false);
        match got {
            Ok(0) => {
                self.conn = None;
                false
            }
            Ok(_) => true,
            Err(_) => false,
        }
    }

    /// A client connected, waiting for one if none is (`banner`'s first line said meanwhile;
    /// `held`: the pause is at a halt the run ends in, and the line says how to let it go).
    pub(super) fn connected(&mut self, banner: &str, held: bool) -> bool {
        if self.conn.is_some() {
            return true;
        }
        let first = banner.lines().next().unwrap_or("");
        if held {
            let (host, port) = self.addr.rsplit_once(':').unwrap_or((self.addr.as_str(), ""));
            eprintln!(
                "IMPI debugger: {first} -- the machine is held, waiting for a client on {} (`nc {host} {port}`; `help` lists the commands, `q` lets it go, `kill` ends the run)",
                self.addr
            );
        } else {
            eprintln!("IMPI debugger: {first} -- waiting for a client on {}", self.addr);
        }
        loop {
            match self.listener.accept() {
                Ok((s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(LOOK));
                    let Ok(c) = s.duplicate() else { continue };
                    self.conn = Some((BufReader::new(c), s));
                    self.partial.clear();
                    return true;
                }
                Err(_) if self.abandoned() => return false,
                Err(_) => std::thread::sleep(LOOK / 2),
            }
        }
    }

    pub(super) fn read_line(&mut self) -> Line {
        loop {
            let Some((r, s)) = self.conn.as_mut() else { return Line::Gone };
            let _ = s.set_read_timeout(Some(LOOK));
            match r.read_line(&mut self.partial) {
                Ok(0) => {
                    self.conn = None;
                    self.partial.clear();
                    return Line::Gone;
                }
                Ok(_) if self.partial.ends_with('\n') => {
                    let line = self.partial.trim().to_string();
                    self.partial.clear();
                    return Line::Got(line);
                }
                Ok(_) => {}
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    if self.abandoned() {
                        return Line::Abandon;
                    }
                }
                Err(_) => {
                    self.conn = None;
                    self.partial.clear();
                    return Line::Gone;
                }
            }
        }
    }
}
