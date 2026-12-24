//! The connection: telnet (RFC 854) with TERMINAL-TYPE (RFC 1091), BINARY (RFC 856) and END-OF-RECORD (RFC 885),
//! carrying the native console protocol's records ([`crate::native`]).  A reader thread turns the stream into
//! records; the session sends records with [`Sender`].

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use solstice_host::fs::Duplicate;

use crate::native;

// The telnet option bytes this client speaks (RFC 854/856/885/1091).
pub const IAC: u8 = 255;
pub const DONT: u8 = 254;
pub const DO: u8 = 253;
pub const WONT: u8 = 252;
pub const WILL: u8 = 251;
pub const SB: u8 = 250;
pub const SE: u8 = 240;
pub const EOR: u8 = 239;
pub const BINARY: u8 = 0;
pub const EOR_OPT: u8 = 25;
pub const TTYPE: u8 = 24;
pub const TTYPE_IS: u8 = 0;
pub const TTYPE_SEND: u8 = 1;

/// What the reader thread hands the session.
#[derive(Debug, PartialEq, Eq)]
pub enum Net {
    Record(Vec<u8>),
    Closed(String),
}

/// A record framed for the wire: X'FF' doubled, IAC EOR after.
pub fn frame(rec: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rec.len() + 4);
    for &b in rec {
        out.push(b);
        if b == IAC {
            out.push(IAC);
        }
    }
    out.extend_from_slice(&[IAC, EOR]);
    out
}

/// The telnet side of the stream, fed as it arrives: records out, and the answers the options need.
pub struct Telnet {
    /// 0 data, 1 after IAC, 2 after a verb, 3 in SB, 4 IAC in SB
    st: u8,
    verb: u8,
    sb: Vec<u8>,
    cur: Vec<u8>,
    /// Options already answered, so a repeated request is not answered again (RFC 854's loop rule).
    will: Vec<bool>,
    doo: Vec<bool>,
}

impl Default for Telnet {
    fn default() -> Self {
        Telnet { st: 0, verb: 0, sb: Vec::new(), cur: Vec::new(), will: vec![false; 256], doo: vec![false; 256] }
    }
}

impl Telnet {
    /// Feed received bytes: the records they complete, and the bytes to send back.
    pub fn feed(&mut self, data: &[u8]) -> (Vec<Vec<u8>>, Vec<u8>) {
        let (mut records, mut reply) = (Vec::new(), Vec::new());
        for &c in data {
            match self.st {
                0 => {
                    if c == IAC {
                        self.st = 1;
                    } else {
                        self.cur.push(c);
                    }
                }
                1 => {
                    self.st = 0;
                    match c {
                        IAC => self.cur.push(IAC),
                        EOR => records.push(std::mem::take(&mut self.cur)),
                        WILL | WONT | DO | DONT => {
                            self.verb = c;
                            self.st = 2;
                        }
                        SB => {
                            self.sb.clear();
                            self.st = 3;
                        }
                        _ => {} // NOP, GA and the rest: nothing to do
                    }
                }
                2 => {
                    self.st = 0;
                    let ours = matches!(c, BINARY | EOR_OPT | TTYPE);
                    match self.verb {
                        DO if !self.will[c as usize] => {
                            self.will[c as usize] = true;
                            reply.extend_from_slice(&[IAC, if ours { WILL } else { WONT }, c]);
                        }
                        WILL if !self.doo[c as usize] => {
                            self.doo[c as usize] = true;
                            reply.extend_from_slice(&[IAC, if ours && c != TTYPE { DO } else { DONT }, c]);
                        }
                        _ => {}
                    }
                }
                3 => {
                    if c == IAC {
                        self.st = 4;
                    } else {
                        self.sb.push(c);
                    }
                }
                _ => {
                    if c == SE {
                        self.st = 0;
                        if self.sb == [TTYPE, TTYPE_SEND] {
                            reply.extend_from_slice(&[IAC, SB, TTYPE, TTYPE_IS]);
                            reply.extend_from_slice(native::TERMINAL_TYPE.as_bytes());
                            reply.extend_from_slice(&[IAC, SE]);
                        }
                    } else {
                        self.sb.push(c); // IAC IAC in a subnegotiation is one X'FF'
                        self.st = 3;
                    }
                }
            }
        }
        (records, reply)
    }
}

/// How long the connection may take to open before the client gives up on the address.
pub const CONNECT_WAIT: Duration = Duration::from_secs(10);

/// The one writer on the connection: the session's records and the reader thread's option answers go through it,
/// a whole frame at a time.
type Writer = Arc<Mutex<TcpStream>>;

fn send_on(w: &Writer, bytes: &[u8]) -> std::io::Result<()> {
    w.lock().unwrap_or_else(|e| e.into_inner()).write_all(bytes)
}

/// The session's way to send.
pub struct Sender(Writer);

impl Sender {
    pub fn send(&mut self, rec: &[u8]) -> std::io::Result<()> {
        send_on(&self.0, &frame(rec))
    }
}

/// Open `addr` (each address it names in turn, [`CONNECT_WAIT`] each), the last failure if none opens.
fn open(addr: &str) -> std::io::Result<TcpStream> {
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "the name gives no address");
    for a in addr.to_socket_addrs()? {
        match solstice_host::net::connect(&a, CONNECT_WAIT) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Connect to `addr` and start the reader thread, which hands each record (and at the end, why) to `deliver`
/// until it returns false.
pub fn connect<F>(addr: &str, deliver: F) -> std::io::Result<Sender>
where
    F: Fn(Net) -> bool + Send + 'static,
{
    let stream = open(addr)?;
    let _ = stream.set_nodelay(true);
    let mut reader = stream.duplicate()?;
    let writer: Writer = Arc::new(Mutex::new(stream));
    let answer = writer.clone();
    std::thread::spawn(move || {
        let mut t = Telnet::default();
        let mut buf = [0u8; 8192];
        let why = loop {
            match reader.read(&mut buf) {
                Ok(0) => break "the host closed the connection".to_string(),
                Ok(n) => {
                    let (records, reply) = t.feed(&buf[..n]);
                    if !reply.is_empty() {
                        if let Err(e) = send_on(&answer, &reply) {
                            break format!("send failed: {e}");
                        }
                    }
                    for r in records {
                        if !deliver(Net::Record(r)) {
                            return;
                        }
                    }
                }
                Err(e) => break format!("receive failed: {e}"),
            }
        };
        deliver(Net::Closed(why));
    });
    Ok(Sender(writer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_framed_with_its_ff_doubled() {
        assert_eq!(frame(&[0x12, 0xFF, 0x01]), [0x12, 0xFF, 0xFF, 0x01, IAC, EOR]);
    }

    #[test]
    fn the_options_are_agreed_and_the_terminal_type_is_ours() {
        let mut t = Telnet::default();
        let (r, reply) = t.feed(&[IAC, DO, BINARY, IAC, WILL, BINARY, IAC, DO, EOR_OPT, IAC, WILL, EOR_OPT, IAC, DO, TTYPE, IAC, DO, 31]);
        assert!(r.is_empty());
        assert_eq!(reply, [IAC, WILL, BINARY, IAC, DO, BINARY, IAC, WILL, EOR_OPT, IAC, DO, EOR_OPT, IAC, WILL, TTYPE, IAC, WONT, 31]);
        let (_, again) = t.feed(&[IAC, DO, BINARY]);
        assert!(again.is_empty(), "an option is answered once");
        let (_, tt) = t.feed(&[IAC, SB, TTYPE, TTYPE_SEND, IAC, SE]);
        let mut want = vec![IAC, SB, TTYPE, TTYPE_IS];
        want.extend_from_slice(b"S38-CONSOLE");
        want.extend_from_slice(&[IAC, SE]);
        assert_eq!(tt, want);
    }

    #[test]
    fn records_split_across_reads_and_ff_undoubled() {
        let mut t = Telnet::default();
        let (a, _) = t.feed(&[0x01, 0x04, IAC]);
        assert!(a.is_empty());
        let (b, _) = t.feed(&[IAC, 0x40, IAC, EOR, 0x13, 0x01, IAC]);
        assert_eq!(b, [vec![0x01, 0x04, 0xFF, 0x40]]);
        let (c, _) = t.feed(&[EOR]);
        assert_eq!(c, [vec![0x13, 0x01]]);
    }

    #[test]
    fn an_option_inside_a_record_is_not_data() {
        let mut t = Telnet::default();
        let (r, reply) = t.feed(&[0x01, IAC, DO, BINARY, 0x02, IAC, EOR]);
        assert_eq!(r, [vec![0x01, 0x02]]);
        assert_eq!(reply, [IAC, WILL, BINARY]);
    }
}
