//! The serial pseudowire: a communications line carried between two processes as datagrams over
//! UDP ([`Datagrams`]).  Its user writes whole records (a frame, a change of the leads) and reads
//! them back as a stream.
//!
//! The two ends are peers: neither listens nor dials, either may start first or start
//! again.  A datagram carries whole records, so one that is lost loses whole records only -- a
//! frame lost on the line, which the line's own protocol (SDLC) recovers from as it does from a
//! frame with a bad frame check.  What a byte stream would give for nothing is made here:
//! - order: each datagram has a number, and one no newer than the last taken (a duplicate, or one
//!   overtaken) is dropped, as a line never repeats or reorders a frame;
//! - the leads: the sender's last word on its leads ([`Datagrams::write_state`]) rides in every
//!   datagram and is handed on, ahead of the datagram's records, only when it differs from the
//!   last handed on; a lost change is mended by the next datagram;
//! - a far end there or gone: a datagram goes at least every [`KEEPALIVE`], and an end that has
//!   heard nothing for [`GONE`] reads as not connected, as a stream whose connection is lost;
//!   a far end that started again (another session) reads as not connected once.
//!
//! A datagram is `SPW1`, the sender's session (4 bytes), its number (4 bytes), the length of the
//! leads' state (1 byte), the state, then the records.  Integers are big-endian.

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

/// A datagram is sent at least this often while the far end is known, records or none.
pub const KEEPALIVE: Duration = Duration::from_secs(1);
/// Nothing heard for this long: the far end is gone.
pub const GONE: Duration = Duration::from_secs(5);

const MAGIC: &[u8; 4] = b"SPW1";
const HEADER: usize = 4 + 4 + 4 + 1;
/// The most a UDP datagram carries over IPv4.
const LARGEST: usize = 65_507;

/// One datagram, taken apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Datagram<'a> {
    pub session: u32,
    pub number: u32,
    pub state: &'a [u8],
    pub records: &'a [u8],
}

impl Datagram<'_> {
    /// The datagram's bytes; `None` if it would not fit in one (a state past 255 bytes, or too
    /// many records).
    pub fn bytes(&self) -> Option<Vec<u8>> {
        let state = u8::try_from(self.state.len()).ok()?;
        if HEADER + self.state.len() + self.records.len() > LARGEST {
            return None;
        }
        let mut b = Vec::with_capacity(HEADER + self.state.len() + self.records.len());
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&self.session.to_be_bytes());
        b.extend_from_slice(&self.number.to_be_bytes());
        b.push(state);
        b.extend_from_slice(self.state);
        b.extend_from_slice(self.records);
        Some(b)
    }

    /// A datagram out of `b`; `None` if it is not one.
    pub fn parse(b: &[u8]) -> Option<Datagram<'_>> {
        if b.len() < HEADER || &b[..4] != MAGIC {
            return None;
        }
        let session = u32::from_be_bytes(b[4..8].try_into().ok()?);
        let number = u32::from_be_bytes(b[8..12].try_into().ok()?);
        let n = usize::from(b[12]);
        let state = b.get(HEADER..HEADER + n)?;
        Some(Datagram { session, number, state, records: &b[HEADER + n..] })
    }
}

/// What a receiver does with a datagram: the order and the far end's sessions kept.
#[derive(Clone, Debug, Default)]
pub struct Receiver {
    /// The far end's session and the number of the last datagram taken from it.
    last: Option<(u32, u32)>,
    /// The far end's state as last handed on.
    state: Option<Vec<u8>>,
    /// Datagrams taken, missed (gaps in the numbers), dropped (old or repeated).
    pub taken: u64,
    pub missed: u64,
    pub dropped: u64,
}

/// What became of a datagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Its bytes for the stream: the state if it changed, then the records.
    Bytes(Vec<u8>),
    /// No newer than the last taken: dropped.
    Old,
    /// From a session other than the one there was: the far end started again.  Nothing is
    /// taken; the datagram is taken in the new session when offered again.
    NewSession,
}

impl Receiver {
    /// The far end gone: what came from it is forgotten.
    pub fn forget(&mut self) {
        (self.last, self.state) = (None, None);
    }

    pub fn take(&mut self, d: &Datagram) -> Taken {
        match self.last {
            Some((session, _)) if session != d.session => {
                self.forget();
                return Taken::NewSession;
            }
            Some((_, last)) => {
                let ahead = d.number.wrapping_sub(last);
                if ahead == 0 || ahead > u32::MAX / 2 {
                    self.dropped += 1;
                    return Taken::Old;
                }
                self.missed += u64::from(ahead - 1);
            }
            None => {}
        }
        self.last = Some((d.session, d.number));
        self.taken += 1;
        let mut out = Vec::new();
        if !d.state.is_empty() && self.state.as_deref() != Some(d.state) {
            out.extend_from_slice(d.state);
            self.state = Some(d.state.to_vec());
        }
        out.extend_from_slice(d.records);
        Taken::Bytes(out)
    }
}

/// A session number for this end: the time and the process, so two starts differ.
fn session() -> u32 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mixed = (t as u64) ^ ((t >> 64) as u64) ^ u64::from(std::process::id()).rotate_left(32);
    let mut x = mixed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 29;
    (x ^ (x >> 32)) as u32 | 1
}

/// One end of a line, as both its users take it: a machine's communications port and the far
/// end's program (Meridian, another machine).  What crosses is records: whole ones, in order, and
/// the leads' state as a record of its own.  Each call says whether the far end is there.
///
/// Two ends: [`Datagrams`] (the line carried between two processes over UDP) and [`PairEnd`]
/// (both ends in one process, [`pair`]).
pub trait Line: Send {
    /// What has arrived, appended to `into`; `false` when the far end is not there, or started
    /// again since the last read (what came before is in `into`).
    fn read(&mut self, into: &mut Vec<u8>) -> bool;
    /// Whole records to the far end: all of them or, with no far end, none (`false`).
    fn write(&mut self, records: &[u8]) -> bool;
    /// This end's leads (a whole record): sent now, and handed on again whenever the far end
    /// comes back.
    fn write_state(&mut self, state: &[u8]) -> bool;
}

impl Line for Datagrams {
    fn read(&mut self, into: &mut Vec<u8>) -> bool {
        Datagrams::read(self, into)
    }
    fn write(&mut self, records: &[u8]) -> bool {
        Datagrams::write(self, records)
    }
    fn write_state(&mut self, state: &[u8]) -> bool {
        Datagrams::write_state(self, state)
    }
}

/// The two ends of a line inside one process: what [`Datagrams`] carries between processes,
/// without the loss.  An end is there while it exists and its user keeps calling it: one whose
/// user has made no call for [`GONE`] (a machine stopped in the debugger, say) reads to the
/// other end as not there, as over UDP, where its keepalives would have stopped.
pub fn pair() -> (PairEnd, PairEnd) {
    let now = Instant::now();
    let end = || End { live: true, touched: now, state: Vec::new(), inbox: Vec::new(), handed: None, there: false };
    let shared = std::sync::Arc::new(std::sync::Mutex::new([end(), end()]));
    (PairEnd { shared: shared.clone(), me: 0 }, PairEnd { shared, me: 1 })
}

/// One end of a [`pair`].
pub struct PairEnd {
    shared: std::sync::Arc<std::sync::Mutex<[End; 2]>>,
    me: usize,
}

struct End {
    /// The end exists (not dropped).
    live: bool,
    /// Its user's last call.
    touched: Instant,
    /// Its leads, as last written.
    state: Vec<u8>,
    /// What has come to it and not been read.
    inbox: Vec<u8>,
    /// The far end's leads as last handed on to it.
    handed: Option<Vec<u8>>,
    /// The far end was there at its last call.
    there: bool,
}

impl PairEnd {
    /// This end's call: touched, the far end's leads handed on again if it came back; whether
    /// the far end is there.  `f` is done with both ends held.
    fn call<T>(&mut self, f: impl FnOnce(&mut End, &mut End, bool) -> T) -> T {
        let mut ends = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let [a, b] = &mut *ends;
        let (me, far) = if self.me == 0 { (a, b) } else { (b, a) };
        me.touched = Instant::now();
        let there = far.live && far.touched.elapsed() < GONE;
        if !there {
            // the far end gone: its leads are forgotten, and come again when it does
            me.handed = None;
        } else if !me.there {
            hand_on(&far.state, me);
        }
        me.there = there;
        f(me, far, there)
    }
}

/// `state` (an end's leads) into `to`'s inbox, if it is not what `to` was last handed.
fn hand_on(state: &[u8], to: &mut End) {
    if !state.is_empty() && to.handed.as_deref() != Some(state) {
        to.inbox.extend_from_slice(state);
        to.handed = Some(state.to_vec());
    }
}

impl Line for PairEnd {
    fn read(&mut self, into: &mut Vec<u8>) -> bool {
        self.call(|me, _, there| {
            into.append(&mut me.inbox);
            there
        })
    }

    fn write(&mut self, records: &[u8]) -> bool {
        self.call(|me, far, there| {
            if there {
                // this end's leads ride ahead of the records, handed on when they changed
                hand_on(&me.state, far);
                far.inbox.extend_from_slice(records);
            }
            there
        })
    }

    fn write_state(&mut self, state: &[u8]) -> bool {
        self.call(|me, _, _| me.state = state.to_vec());
        self.write(&[])
    }
}

impl Drop for PairEnd {
    fn drop(&mut self) {
        let mut ends = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        ends[self.me].live = false;
    }
}

/// One end of the pseudowire over UDP.
pub struct Datagrams {
    socket: UdpSocket,
    /// The far end: given, or the sender of the last good datagram.
    peer: Option<SocketAddr>,
    /// Given: only the far end's datagrams are taken.
    fixed: bool,
    session: u32,
    number: u32,
    state: Vec<u8>,
    sent: Option<Instant>,
    heard: Option<Instant>,
    receiver: Receiver,
    /// A datagram of a new session, held to be taken at the next read.
    held: Option<Vec<u8>>,
    /// What has arrived and not been read.
    inbox: Vec<u8>,
    /// The far end started again since the last read: the read says so once.
    restarted: bool,
    buf: Vec<u8>,
}

impl Datagrams {
    /// The end on `local`, its far end at `peer` or, without one, whoever sends first.
    pub fn bind(local: SocketAddr, peer: Option<SocketAddr>) -> std::io::Result<Datagrams> {
        Datagrams::on(UdpSocket::bind(local)?, peer)
    }

    /// The end on a UDP socket this process was started with, as descriptor `fd` (a parent bound
    /// it and handed it on: a process in another network namespace reaches the far end through
    /// it).  Unix only: elsewhere it is refused.
    pub fn inherited(fd: i32, peer: Option<SocketAddr>) -> std::io::Result<Datagrams> {
        #[cfg(unix)]
        {
            use std::os::fd::FromRawFd;
            // SAFETY: the caller names a UDP socket handed to this process, which nothing else
            // in it owns
            Datagrams::on(unsafe { UdpSocket::from_raw_fd(fd) }, peer)
        }
        #[cfg(not(unix))]
        {
            let _ = (fd, peer);
            Err(std::io::Error::new(ErrorKind::Unsupported, "an inherited socket is a Unix descriptor"))
        }
    }

    fn on(socket: UdpSocket, peer: Option<SocketAddr>) -> std::io::Result<Datagrams> {
        socket.set_nonblocking(true)?;
        Ok(Datagrams { socket, peer, fixed: peer.is_some(), session: session(), number: 0, state: Vec::new(), sent: None, heard: None, receiver: Receiver::default(), held: None, inbox: Vec::new(), restarted: false, buf: vec![0; LARGEST + 1] })
    }

    /// The address this end has (the port the host chose, if it was asked for port 0).
    pub fn local(&self) -> Option<SocketAddr> {
        self.socket.local_addr().ok()
    }

    /// The far end, if known.
    pub fn peer(&self) -> Option<SocketAddr> {
        self.peer
    }

    /// Datagrams taken, missed and dropped so far.
    pub fn counts(&self) -> (u64, u64, u64) {
        (self.receiver.taken, self.receiver.missed, self.receiver.dropped)
    }

    /// Whether the far end has been heard within [`GONE`].
    pub fn connected(&mut self) -> bool {
        self.pump()
    }

    fn there(&self) -> bool {
        self.heard.is_some_and(|t| t.elapsed() < GONE)
    }

    fn send(&mut self, records: &[u8]) {
        let Some(peer) = self.peer else { return };
        self.number = self.number.wrapping_add(1);
        let d = Datagram { session: self.session, number: self.number, state: &self.state, records };
        if let Some(b) = d.bytes() {
            // a datagram the host will not take now is lost, as on a line
            let _ = self.socket.send_to(&b, peer);
        }
        self.sent = Some(Instant::now());
    }

    /// Take what has arrived into the inbox, and keep the far end awake; whether it is there.
    fn pump(&mut self) -> bool {
        let was = self.there();
        // errors in a row: one the host keeps giving (the descriptor is not a UDP socket, say)
        // ends the pass, not the process's progress
        let mut errors = 0;
        loop {
            let (b, from) = match self.held.take() {
                Some(b) => (b, self.peer),
                None => match self.socket.recv_from(&mut self.buf) {
                    Ok((n, from)) => (self.buf[..n].to_vec(), Some(from)),
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    // nothing more now; an error the host reports for an earlier send (the far
                    // port closed) is a datagram lost
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) if errors >= 16 => break,
                    Err(_) => {
                        errors += 1;
                        continue;
                    }
                },
            };
            if self.fixed && from != self.peer {
                continue;
            }
            let Some(d) = Datagram::parse(&b) else { continue };
            if !was && self.receiver.last.is_some() {
                // heard again after the far end was taken for gone: a fresh start
                self.receiver.forget();
            }
            match self.receiver.take(&d) {
                Taken::Bytes(bytes) => {
                    self.inbox.extend_from_slice(&bytes);
                    self.peer = from.or(self.peer);
                    self.heard = Some(Instant::now());
                }
                Taken::Old => self.heard = Some(Instant::now()),
                Taken::NewSession => {
                    self.held = Some(b);
                    self.heard = None;
                    self.restarted = true;
                    break;
                }
            }
        }
        if !self.there() && was {
            self.receiver.forget();
        }
        if self.sent.map_or(true, |t| t.elapsed() >= KEEPALIVE) {
            self.send(&[]);
        }
        self.there()
    }

    /// What has arrived, appended to `into`; `false` when the far end is not there, or started
    /// again since the last read (what came before is in `into`).
    pub fn read(&mut self, into: &mut Vec<u8>) -> bool {
        let there = self.pump();
        into.append(&mut self.inbox);
        !std::mem::take(&mut self.restarted) && there
    }

    /// Send whole records: all of them or, with no far end, none (`false`).
    pub fn write(&mut self, records: &[u8]) -> bool {
        if !self.pump() {
            return false;
        }
        self.send(records);
        true
    }

    /// The leads' state (a whole record): sent now, and in every datagram after.
    pub fn write_state(&mut self, state: &[u8]) -> bool {
        self.state = state.to_vec();
        self.write(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(session: u32, number: u32, state: &'static [u8], records: &'static [u8]) -> Datagram<'static> {
        Datagram { session, number, state, records }
    }

    #[test]
    fn a_datagram_goes_and_comes_back() {
        let x = d(7, 0xFFFF_FFFE, &[2, 0, 1, 3], &[1, 0, 2, 0xC1, 0x13]);
        let b = x.bytes().unwrap();
        assert_eq!(&b[..4], b"SPW1");
        assert_eq!(Datagram::parse(&b), Some(x));
        assert_eq!(Datagram::parse(b"SPW2\0\0\0\0\0\0\0\0\0"), None);
        assert_eq!(Datagram::parse(b"SPW1\0\0\0\0\0\0\0\0\x05\x01"), None, "a state longer than the datagram");
        assert!(Datagram { session: 1, number: 1, state: &[0; 256], records: &[] }.bytes().is_none());
    }

    #[test]
    fn old_and_repeated_datagrams_are_dropped_and_gaps_counted() {
        let mut r = Receiver::default();
        assert_eq!(r.take(&d(1, 5, &[], b"a")), Taken::Bytes(b"a".to_vec()));
        assert_eq!(r.take(&d(1, 5, &[], b"a")), Taken::Old, "a duplicate");
        assert_eq!(r.take(&d(1, 8, &[], b"b")), Taken::Bytes(b"b".to_vec()));
        assert_eq!(r.take(&d(1, 7, &[], b"c")), Taken::Old, "overtaken");
        assert_eq!((r.taken, r.missed, r.dropped), (2, 2, 2));
        // the numbers wrap
        let mut r = Receiver::default();
        r.take(&d(1, u32::MAX, &[], b""));
        assert_eq!(r.take(&d(1, 0, &[], b"x")), Taken::Bytes(b"x".to_vec()));
    }

    #[test]
    fn the_state_is_handed_on_when_it_changes_and_a_lost_change_is_mended() {
        let mut r = Receiver::default();
        assert_eq!(r.take(&d(1, 1, b"S1", b"")), Taken::Bytes(b"S1".to_vec()));
        assert_eq!(r.take(&d(1, 2, b"S1", b"F")), Taken::Bytes(b"F".to_vec()), "the same state is not handed on again");
        // number 3 (the change to S2) is lost; 4 carries S2 ahead of its frame
        assert_eq!(r.take(&d(1, 4, b"S2", b"G")), Taken::Bytes(b"S2G".to_vec()));
    }

    #[test]
    fn a_new_session_is_a_fresh_start() {
        let mut r = Receiver::default();
        r.take(&d(1, 100, b"S", b""));
        assert_eq!(r.take(&d(2, 1, b"S", b"x")), Taken::NewSession);
        assert_eq!(r.take(&d(2, 1, b"S", b"x")), Taken::Bytes(b"Sx".to_vec()), "the state handed on afresh");
    }

    fn until(mut f: impl FnMut() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(10), "not within ten seconds");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn two_peers_carry_records_and_leads_either_starting_first() {
        let local = "127.0.0.1:0".parse().unwrap();
        // b knows nobody: it answers whoever sends
        let mut b = Datagrams::bind(local, None).unwrap();
        let mut a = Datagrams::bind(local, b.local()).unwrap();
        assert!(!b.connected());
        until(|| { let (x, y) = (a.connected(), b.connected()); x && y });
        assert!(a.write_state(&[2, 0, 1, 1]) && a.write(&[1, 0, 1, 0xAA]));
        assert!(b.write(&[1, 0, 1, 0xBB]));
        let (mut at_a, mut at_b) = (Vec::new(), Vec::new());
        until(|| {
            a.read(&mut at_a);
            b.read(&mut at_b);
            at_b == [2, 0, 1, 1, 1, 0, 1, 0xAA] && at_a == [1, 0, 1, 0xBB]
        });
        // a's keepalives repeat its state; b does not hand it on again
        std::thread::sleep(KEEPALIVE + Duration::from_millis(100));
        a.read(&mut Vec::new());
        std::thread::sleep(Duration::from_millis(50));
        let mut more = Vec::new();
        b.read(&mut more);
        assert!(more.is_empty(), "{more:?}");
    }

    #[cfg(unix)]
    #[test]
    fn an_end_on_a_socket_handed_on_carries_records() {
        use std::os::fd::IntoRawFd;
        let local = "127.0.0.1:0".parse().unwrap();
        let socket = UdpSocket::bind(local).unwrap();
        let at = socket.local_addr().ok();
        let mut b = Datagrams::inherited(socket.into_raw_fd(), None).unwrap();
        assert_eq!(b.local(), at);
        let mut a = Datagrams::bind(local, at).unwrap();
        until(|| { let (x, y) = (a.connected(), b.connected()); x && y });
        assert!(a.write(&[1, 0, 1, 0xCC]));
        let mut got = Vec::new();
        until(|| {
            b.read(&mut got);
            got == [1, 0, 1, 0xCC]
        });
    }

    #[test]
    fn a_pair_carries_records_in_order_with_the_leads_ahead() {
        let (mut a, mut b) = pair();
        assert!(a.write_state(b"S1") && a.write(b"F1") && a.write(b"F2"));
        assert!(b.write(b"G"));
        let (mut at_a, mut at_b) = (Vec::new(), Vec::new());
        assert!(b.read(&mut at_b) && a.read(&mut at_a));
        assert_eq!(at_b, b"S1F1F2");
        assert_eq!(at_a, b"G");
        // the same leads are not handed on again; changed ones are, ahead of what follows
        assert!(a.write_state(b"S1") && a.write_state(b"S2") && a.write(b"F3"));
        let mut more = Vec::new();
        b.read(&mut more);
        assert_eq!(more, b"S2F3");
    }

    #[test]
    fn a_pair_end_dropped_is_gone_and_nothing_is_written_to_it() {
        let (mut a, b) = pair();
        assert!(a.write(b"x"));
        drop(b);
        assert!(!a.read(&mut Vec::new()));
        assert!(!a.write(b"y"));
    }

    #[test]
    fn a_pair_end_left_silent_reads_as_gone_and_hands_its_leads_on_again_when_back() {
        let (mut a, mut b) = pair();
        assert!(a.write_state(b"S"));
        let mut v = Vec::new();
        assert!(b.read(&mut v));
        assert_eq!(v, b"S");
        // a makes no call for GONE: b takes it for gone
        if let Ok(mut ends) = a.shared.lock() {
            ends[0].touched = Instant::now() - GONE - Duration::from_millis(1);
        }
        assert!(!b.read(&mut Vec::new()), "a silent end is not there");
        assert!(!b.write(b"lost"), "nothing is written to it");
        // a calls again: b is handed a's leads afresh, as a new start over UDP would hand them
        assert!(a.read(&mut Vec::new()));
        let mut v = Vec::new();
        assert!(b.read(&mut v));
        assert_eq!(v, b"S");
    }

    #[test]
    fn a_pair_end_is_a_line() {
        let (a, b) = pair();
        let (mut a, mut b): (Box<dyn Line>, Box<dyn Line>) = (Box::new(a), Box::new(b));
        assert!(a.write(b"r"));
        let mut v = Vec::new();
        assert!(b.read(&mut v));
        assert_eq!(v, b"r");
    }

    #[test]
    fn a_far_end_started_again_reads_as_a_lost_connection_once() {
        let local = "127.0.0.1:0".parse().unwrap();
        let mut b = Datagrams::bind(local, None).unwrap();
        let addr = b.local();
        let mut a = Datagrams::bind(local, addr).unwrap();
        until(|| { let (x, y) = (a.connected(), b.connected()); x && y });
        assert!(a.write_state(b"S"));
        until(|| {
            let mut v = Vec::new();
            b.read(&mut v);
            v == b"S"
        });
        drop(a);
        let mut a = Datagrams::bind(local, addr).unwrap();
        assert!(!a.write_state(b"S"), "not there until heard");
        let mut lost = false;
        let mut got = Vec::new();
        until(|| {
            a.connected();
            let is = b.read(&mut got);
            lost |= !is;
            lost && is && got == b"S"
        });
    }
}
