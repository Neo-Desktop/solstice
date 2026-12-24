//! A station that is not modelled here: its end of the twinax cable is another program, reached
//! over TCP.  The line device hands it each message whole and waits for its answer, as it does
//! with a station of its own.
//!
//! The protocol is TWX1.  This side listens; the station's program connects.  Each side first
//! sends `TWX1\n`.  Then, strictly alternating:
//!
//! | direction | record |
//! |---|---|
//! | controller -> station | `M`, the frame count (2 bytes, big-endian), then for each frame the station address and the byte |
//! | station -> controller | `R`, the frame count (2 bytes, big-endian), then for each frame the address and the byte |
//!
//! An `R` of no frames says the station did not answer.  Decided here: a station whose program
//! is not connected does not answer; one that takes longer than [`ANSWER_WAIT`] to answer is
//! taken off the cable (its connection closed), so that a late answer is never read as the next
//! message's.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

/// How long the line device waits for a station's program to answer a message.
pub const ANSWER_WAIT: Duration = Duration::from_millis(500);

const GREETING: &[u8; 5] = b"TWX1\n";

/// The cable's end at the station's TCP listeners, one for each address.
pub struct RemoteStation {
    /// The addresses, as the trace names the link.
    at: String,
    listeners: Vec<TcpListener>,
    link: Option<TcpStream>,
    /// What happened on the link since the last look, for the trace.
    pub news: Vec<String>,
    pub messages: u64,
    pub answers: u64,
    /// The station's last poll response said busy.  Never set without a connected program: a
    /// station whose program is gone has nothing left to finish.
    pub busy: bool,
}

impl RemoteStation {
    /// The station whose program connects at any of `addresses`.  The listeners are opened here;
    /// an address that cannot be bound is told in [`RemoteStation::news`], and a station with
    /// none that can never answers.
    pub fn listen(addresses: &[SocketAddr]) -> RemoteStation {
        let mut news = Vec::new();
        let mut listeners = Vec::new();
        for at in addresses {
            match TcpListener::bind(at).and_then(|l| l.set_nonblocking(true).map(|()| l)) {
                Ok(l) => {
                    news.push(format!("twinax link listening on {at} (TWX1)"));
                    listeners.push(l);
                }
                Err(e) => news.push(format!("twinax link {at}: cannot listen: {e}")),
            }
        }
        let at = addresses.iter().map(SocketAddr::to_string).collect::<Vec<_>>().join(", ");
        RemoteStation { at, listeners, link: None, news, messages: 0, answers: 0, busy: false }
    }

    pub fn connected(&self) -> bool {
        self.link.is_some()
    }

    /// A program that has connected since the last message, greeted.  One connection is looked at
    /// for each message.
    ///
    /// The greeting is read here, on the thread that runs the line device: a connection that does
    /// not send it (a port scan, a stray telnet) holds the whole card for up to [`ANSWER_WAIT`],
    /// once for each such connection.  Accepted for a link meant for a program on this host or a
    /// trusted network.
    fn accept(&mut self) {
        let Some((mut s, peer)) = self.listeners.iter().find_map(|l| l.accept().ok()) else { return };
        let greeted = s
            .set_nonblocking(false)
            .and_then(|()| s.set_nodelay(true))
            .and_then(|()| s.set_read_timeout(Some(ANSWER_WAIT)))
            .and_then(|()| s.set_write_timeout(Some(ANSWER_WAIT)))
            .and_then(|()| s.write_all(GREETING))
            .and_then(|()| {
                let mut g = [0u8; 5];
                s.read_exact(&mut g).map(|()| g)
            });
        match greeted {
            Ok(g) if &g == GREETING => {
                self.news.push(format!("twinax link {}: station program connected from {peer}", self.at));
                self.link = Some(s);
            }
            Ok(_) => self.news.push(format!("twinax link {}: {peer} is not a TWX1 station", self.at)),
            Err(e) => self.news.push(format!("twinax link {}: {peer}: {e}", self.at)),
        }
    }

    /// One message (address, byte for each frame) to the station; the bytes of its answer, none
    /// when it does not answer.
    pub fn exchange(&mut self, frames: &[(u8, u8)]) -> Vec<u8> {
        if frames.is_empty() {
            return Vec::new();
        }
        // a new connection replaces a dead one the next message would only then find
        if self.link.is_none() {
            self.accept();
        }
        let Some(s) = &mut self.link else { return Vec::new() };
        self.messages += 1;
        let mut rec = vec![b'M', (frames.len() >> 8) as u8, frames.len() as u8];
        for &(a, b) in frames {
            rec.extend_from_slice(&[a, b]);
        }
        let answer = s.write_all(&rec).and_then(|()| {
            let mut head = [0u8; 3];
            s.read_exact(&mut head)?;
            if head[0] != b'R' {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not an R record"));
            }
            let mut body = vec![0u8; 2 * usize::from(u16::from_be_bytes([head[1], head[2]]))];
            s.read_exact(&mut body)?;
            Ok(body.chunks(2).map(|f| f[1]).collect::<Vec<u8>>())
        });
        match answer {
            Ok(a) => {
                if !a.is_empty() {
                    self.answers += 1;
                }
                // every exchange that is not a poll with nothing to tell (no exception, no key;
                // busy or not: a busy station is polled over and over), for the trace
                let poll = frames.len() == 1 && frames[0].1 & 0x1F == 0x10;
                if poll {
                    self.busy = a.first().is_some_and(|s| s & 0x80 != 0);
                }
                let quiet = poll && a.len() <= 2 && a.first().map_or(true, |s| s & 0x4E == 0) && a.get(1).map_or(true, |k| *k == 0);
                if !quiet {
                    let hex = |b: &mut dyn Iterator<Item = u8>| b.map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ");
                    let shown = frames.len().min(24);
                    self.news.push(format!(
                        "twinax link {}: #{} {}{} -> {}",
                        self.at,
                        self.messages,
                        hex(&mut frames[..shown].iter().map(|f| f.1)),
                        if frames.len() > shown { format!(" ... ({} frames)", frames.len()) } else { String::new() },
                        if a.is_empty() { "no answer".to_string() } else { hex(&mut a.iter().take(24).copied()) }
                    ));
                }
                a
            }
            Err(e) => {
                self.news.push(format!("twinax link {}: station program gone ({e})", self.at));
                self.link = None;
                // what it said last no longer holds: left busy, every later command would wait
                // for a station that is not there
                self.busy = false;
                Vec::new()
            }
        }
    }
}

/// A station's program for tests: it connects to `r`'s first listener, then answers each message
/// (its bytes) as `answer` says until that returns none, when it disconnects.  It is connected
/// and has greeted when this returns.  The thread gives the messages it got.
#[cfg(test)]
pub(crate) fn test_program(r: &RemoteStation, mut answer: impl FnMut(&[u8]) -> Option<Vec<u8>> + Send + 'static) -> std::thread::JoinHandle<Vec<Vec<u8>>> {
    let mut s = TcpStream::connect(r.listeners[0].local_addr().unwrap()).unwrap();
    s.write_all(GREETING).unwrap();
    std::thread::spawn(move || {
        let mut g = [0u8; 5];
        s.read_exact(&mut g).unwrap();
        assert_eq!(&g, GREETING);
        let mut seen = Vec::new();
        let mut head = [0u8; 3];
        while s.read_exact(&mut head).is_ok() {
            assert_eq!(head[0], b'M');
            let mut body = vec![0u8; 2 * usize::from(u16::from_be_bytes([head[1], head[2]]))];
            s.read_exact(&mut body).unwrap();
            let message: Vec<u8> = body.chunks(2).map(|f| f[1]).collect();
            let reply = answer(&message);
            seen.push(message);
            let Some(reply) = reply else { break };
            let mut rec = vec![b'R', 0, reply.len() as u8];
            reply.iter().for_each(|&b| rec.extend_from_slice(&[2, b]));
            s.write_all(&rec).unwrap();
        }
        seen
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_goes_out_whole_and_the_answer_comes_back() {
        let mut r = RemoteStation::listen(&["127.0.0.1:0".parse().unwrap()]);
        let at = r.listeners[0].local_addr().unwrap();
        // nobody connected: no answer
        assert!(r.exchange(&[(2, 0x10)]).is_empty());
        let station = std::thread::spawn(move || {
            let mut s = TcpStream::connect(at).unwrap();
            s.write_all(GREETING).unwrap();
            let mut g = [0u8; 5];
            s.read_exact(&mut g).unwrap();
            assert_eq!(&g, GREETING);
            let mut seen = Vec::new();
            for answer in [vec![(7u8, 0x2Eu8)], vec![], vec![(2, 0xC1), (7, 0xC2)]] {
                let mut head = [0u8; 3];
                s.read_exact(&mut head).unwrap();
                let mut body = vec![0u8; 2 * usize::from(u16::from_be_bytes([head[1], head[2]]))];
                s.read_exact(&mut body).unwrap();
                seen.push((head[0], body));
                let mut rec = vec![b'R', 0, answer.len() as u8];
                answer.iter().for_each(|&(a, b)| rec.extend_from_slice(&[a, b]));
                s.write_all(&rec).unwrap();
            }
            seen
        });
        // the connection is taken at a message; wait for the program to be there
        let mut first = Vec::new();
        for _ in 0..200 {
            first = r.exchange(&[(2, 0x10)]);
            if r.connected() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(first, vec![0x2E]);
        assert!(r.exchange(&[(2, 0x01), (2, 0xAA), (7, 0xBB)]).is_empty());
        assert_eq!(r.exchange(&[(2, 0x00)]), vec![0xC1, 0xC2]);
        let seen = station.join().unwrap();
        assert_eq!(seen[0], (b'M', vec![2, 0x10]));
        assert_eq!(seen[1], (b'M', vec![2, 0x01, 2, 0xAA, 7, 0xBB]));
        assert_eq!((r.messages, r.answers), (3, 2));
    }

    #[test]
    fn a_program_that_goes_away_leaves_the_station_not_busy() {
        let mut r = RemoteStation::listen(&["127.0.0.1:0".parse().unwrap()]);
        let mut polls = 0;
        let program = test_program(&r, move |_| {
            polls += 1;
            (polls == 1).then(|| vec![0x80])
        });
        assert_eq!(r.exchange(&[(2, 0x10)]), [0x80]);
        assert!(r.busy);
        assert!(r.exchange(&[(2, 0x10)]).is_empty(), "the program is gone");
        assert!(!r.connected() && !r.busy);
        program.join().unwrap();
        // the next program finds the station as new
        let program = test_program(&r, |_| Some(vec![0x00]));
        assert_eq!(r.exchange(&[(2, 0x10)]), [0x00]);
        drop(r);
        program.join().unwrap();
    }

    #[test]
    fn a_program_may_connect_at_any_of_the_addresses() {
        let any = "127.0.0.1:0".parse().unwrap();
        let mut r = RemoteStation::listen(&[any, any]);
        assert_eq!(r.listeners.len(), 2);
        r.listeners.swap(0, 1);
        for _ in 0..2 {
            let program = test_program(&r, |m| (m == [0x10]).then(|| vec![0x2E]));
            assert_eq!(r.exchange(&[(2, 0x10)]), [0x2E]);
            assert!(r.exchange(&[(2, 0x01)]).is_empty(), "it disconnects");
            program.join().unwrap();
            r.listeners.swap(0, 1);
        }
    }
}
