//! The switch: Meridian's TCP connections to other data link switches, each opened with the
//! capabilities exchange, and the messages between them and the lines.
//!
//! A peer is another switch, known by its IP address: one given to dial (`peers`), or one that
//! dialled the listening port.  RFC 1795 has each switch dial the other, so that two switches
//! have two connections, and each writes on the one it dialled.  Meridian says in its
//! capabilities that one connection will do: when both switches say so and both connections
//! are there, the one with the higher address drops the connection it accepted (RFC 1795
//! 7.6.7), and one connection carries both ways.  A switch that cannot be dialled (behind NAT)
//! dials out, and that one connection is all there is.

use super::ssp::{self, Capabilities, Exchange, Message};
use super::{DlswConfig, ToLine, ToSwitch};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

/// The least time between two dials of one peer.
const REDIAL: Duration = Duration::from_secs(2);
/// How long a dial waits for the peer to answer.
const DIAL: Duration = Duration::from_secs(2);
/// A keepalive each way this often, while the peer is up.
const KEEPALIVE: Duration = Duration::from_secs(30);
/// After a negative capabilities response, the peer is left alone this long.
const REFUSED: Duration = Duration::from_secs(30);

struct Conn {
    stream: TcpStream,
    out: Vec<u8>,
    reader: ssp::Reader,
}

impl Conn {
    fn new(stream: TcpStream) -> std::io::Result<Conn> {
        stream.set_nonblocking(true)?;
        let _ = stream.set_nodelay(true);
        Ok(Conn {
            stream,
            out: Vec::new(),
            reader: ssp::Reader::default(),
        })
    }

    /// Write what is queued; `false` when the connection has failed.
    fn flush(&mut self) -> bool {
        while !self.out.is_empty() {
            match self.stream.write(&self.out) {
                Ok(0) => return false,
                Ok(n) => drop(self.out.drain(..n)),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }

    /// What has arrived, as messages; `Err` when the connection has ended or failed.
    fn read(&mut self) -> Result<Vec<Message>, String> {
        let mut buf = [0u8; 8192];
        loop {
            match self.stream.read(&mut buf) {
                Ok(0) => return Err("closed by the peer".into()),
                Ok(n) => self.reader.feed(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        let mut out = Vec::new();
        while let Some(m) = self.reader.message()? {
            out.push(m);
        }
        Ok(out)
    }
}

struct Peer {
    ip: IpAddr,
    /// The address to dial, if it is one of the configured peers.
    dial: Option<SocketAddr>,
    dialled: Option<Conn>,
    accepted: Option<Conn>,
    dialling: Option<Receiver<std::io::Result<TcpStream>>>,
    next_dial: Instant,
    /// The capabilities exchange: ours sent, theirs taken (and answered), ours answered.
    sent: bool,
    theirs: Option<Capabilities>,
    answered: bool,
    up: bool,
    /// Both said one connection will do.
    single: bool,
    keepalive_at: Instant,
    /// When the peer was last heard from (a keepalive counts), and whether it sends keepalives.
    heard: Instant,
    keeps: bool,
    our_address: Option<IpAddr>,
}

impl Peer {
    fn new(ip: IpAddr, dial: Option<SocketAddr>) -> Peer {
        Peer {
            ip,
            dial,
            dialled: None,
            accepted: None,
            dialling: None,
            next_dial: Instant::now(),
            sent: false,
            theirs: None,
            answered: false,
            up: false,
            single: false,
            keepalive_at: Instant::now(),
            heard: Instant::now(),
            keeps: false,
            our_address: None,
        }
    }

    /// The connection this switch writes on: the one it dialled, else the one it accepted.
    fn writer(&mut self) -> Option<&mut Conn> {
        match self.dialled {
            Some(ref mut c) => Some(c),
            None => self.accepted.as_mut(),
        }
    }

    fn send(&mut self, m: &Message) {
        if let Some(c) = self.writer() {
            c.out.extend_from_slice(&m.bytes());
        }
    }

    /// Up, sending keepalives, and silent past three of them.
    fn half_open(&self, now: Instant) -> bool {
        self.up && self.keeps && now.saturating_duration_since(self.heard) > 3 * KEEPALIVE
    }

    fn connected(&self) -> bool {
        self.dialled.is_some() || self.accepted.is_some()
    }

    /// Dial (again) only while one connection is not already all that is needed.
    fn wants_dial(&self) -> bool {
        self.dial.is_some()
            && self.dialled.is_none()
            && self.dialling.is_none()
            && !(self.single && self.accepted.is_some())
    }
}

/// The lines as the switch routes to them: DLC port (the line's index + 1), the line's own
/// address and its other station's (non-canonical), and where its messages go.
pub struct LineEntry {
    pub port: u32,
    pub own: [u8; 6],
    pub other: [u8; 6],
    pub tx: Sender<ToLine>,
}

pub fn run(
    cfg: DlswConfig,
    lines: Vec<LineEntry>,
    rx: Receiver<ToSwitch>,
    listener: Option<TcpListener>,
) {
    let start = Instant::now();
    let say = |what: String| {
        crate::ctx::say(&format!("{:>9.3} [dlsw] {what}", start.elapsed().as_secs_f64()))
    };
    let ours = Capabilities::meridian(cfg.window);
    let mut peers: Vec<Peer> = cfg
        .peers
        .iter()
        .map(|a| Peer::new(a.ip(), Some(*a)))
        .collect();
    if let Some(l) = &listener {
        say(format!(
            "listening on {}",
            l.local_addr().map_or("?".into(), |a| a.to_string())
        ));
    }
    for p in &peers {
        say(format!("peer {}: dialled", p.dial.unwrap()));
    }
    let tell_all = |m: &dyn Fn() -> ToLine| {
        for l in &lines {
            let _ = l.tx.send(m());
        }
    };
    while !crate::ctx::stopped() {
        // connections that arrive
        while let Some(Ok((stream, from))) = listener.as_ref().map(TcpListener::accept) {
            let Ok(conn) = Conn::new(stream) else {
                continue;
            };
            let i = match peers.iter().position(|p| p.ip == from.ip()) {
                Some(i) => i,
                None => {
                    peers.push(Peer::new(from.ip(), None));
                    peers.len() - 1
                }
            };
            say(format!(
                "peer {}: connection accepted from {from}",
                peers[i].ip
            ));
            let p = &mut peers[i];
            if p.up {
                // a peer that is up and connects again has lost its side of what was there
                // (it crashed, or a NAT forgot the mapping, without a FIN reaching this end):
                // what was agreed is gone, and the exchange starts again on the new connection
                say(format!(
                    "peer {}: connects again while up: its old connection is dropped and the capabilities exchanged again",
                    p.ip
                ));
                tell_all(&|| ToLine::PeerDown(i));
                (p.dialled, p.accepted) = (None, None);
                (p.sent, p.theirs, p.answered, p.up, p.single) = (false, None, false, false, false);
                p.keeps = false;
            } else if p.accepted.is_some() {
                // a second accepted connection before the exchange completed: the newer one
                (p.sent, p.theirs, p.answered) = (false, None, false);
            }
            p.heard = Instant::now();
            p.our_address = conn.stream.local_addr().ok().map(|a| a.ip());
            p.accepted = Some(conn);
        }
        // dials
        for p in peers.iter_mut() {
            if p.wants_dial() && Instant::now() >= p.next_dial {
                let addr = p.dial.unwrap();
                let (tx, rx) = mpsc::channel();
                let _ = crate::ctx::spawn("dlsw dial".into(), move || {
                    let _ = tx.send(solstice_host::net::connect(&addr, DIAL));
                });
                p.dialling = Some(rx);
                p.next_dial = Instant::now() + REDIAL;
            }
            if let Some(rx) = &p.dialling {
                match rx.try_recv() {
                    Ok(Ok(stream)) => {
                        p.dialling = None;
                        if let Ok(conn) = Conn::new(stream) {
                            say(format!("peer {}: connection dialled", p.dial.unwrap()));
                            p.our_address = conn.stream.local_addr().ok().map(|a| a.ip());
                            p.dialled = Some(conn);
                        }
                    }
                    Ok(Err(_)) | Err(TryRecvError::Disconnected) => p.dialling = None,
                    Err(TryRecvError::Empty) => {}
                }
            }
        }
        // the capabilities exchange opens each peer's first connection
        for p in peers.iter_mut().filter(|p| p.connected() && !p.sent) {
            p.send(&ssp::capabilities_message(ours.request(), true));
            p.sent = true;
        }
        // what the peers send
        for (i, p) in peers.iter_mut().enumerate() {
            let mut arrived = Vec::new();
            for (which, slot) in [("dialled", &mut p.dialled), ("accepted", &mut p.accepted)] {
                let Some(c) = slot.as_mut() else { continue };
                match c.read() {
                    Ok(ms) => {
                        if !ms.is_empty() {
                            p.heard = Instant::now();
                        }
                        arrived.extend(ms)
                    }
                    Err(why) => {
                        say(format!("peer {}: the {which} connection ends: {why}", p.ip));
                        *slot = None;
                    }
                }
            }
            for m in arrived {
                match m.kind {
                    ssp::CAP_EXCHANGE => match ssp::exchange(&m.data) {
                        Exchange::Request => {
                            let answer = Capabilities::from_request(&m.data);
                            p.send(&ssp::capabilities_message(
                                ssp::response(answer.as_ref().map(|_| ()).map_err(|e| *e)),
                                false,
                            ));
                            // a peer up here that asks again has started its exchange over (it
                            // dropped its side, on another connection): it is sent ours again
                            // too, or it waits for it for ever.  The peer stays up here, so a
                            // runtime exchange (RFC 1795 7.6) does not end its circuits.
                            if p.up {
                                say(format!(
                                    "peer {}: exchanges capabilities again: ours are sent again",
                                    p.ip
                                ));
                                p.send(&ssp::capabilities_message(ours.request(), true));
                            }
                            match answer {
                                Ok(c) => {
                                    say(format!(
                                        "peer {}: capabilities: version {}.{}, window {}, {} connection{}{}",
                                        p.ip,
                                        c.version.0,
                                        c.version.1,
                                        c.window,
                                        c.connections.unwrap_or(2),
                                        if c.connections == Some(1) { "" } else { "s" },
                                        c.text.as_deref().map(|t| format!(", {t:?}")).unwrap_or_default()
                                    ));
                                    if !c.carries(llc_sna_sap()) {
                                        say(format!("peer {}: does not carry SAP 04", p.ip));
                                    }
                                    p.theirs = Some(c);
                                }
                                Err((at, why)) => say(format!(
                                    "peer {}: capabilities refused: offset {at}, reason {why:04x}",
                                    p.ip
                                )),
                            }
                        }
                        Exchange::Positive => p.answered = true,
                        Exchange::Negative(at, why) => {
                            say(format!(
                                "peer {}: refuses our capabilities (offset {at}, reason {why:04x}): its connections are dropped",
                                p.ip
                            ));
                            (p.dialled, p.accepted) = (None, None);
                            p.next_dial = Instant::now() + REFUSED;
                        }
                        Exchange::Unknown => {}
                    },
                    ssp::KEEPALIVE => p.keeps = true,
                    _ if !p.up => say(format!(
                        "peer {}: {} before the capabilities exchange: dropped",
                        p.ip,
                        m.describe()
                    )),
                    _ => route(i, m, &lines, &say),
                }
            }
            if !p.up && p.answered {
                if let Some(theirs) = &p.theirs {
                    p.up = true;
                    p.single = ours.connections == Some(1) && theirs.connections == Some(1);
                    p.keepalive_at = Instant::now() + KEEPALIVE;
                    say(format!(
                        "peer {}: up ({})",
                        p.ip,
                        if p.single {
                            "one connection"
                        } else {
                            "two connections"
                        }
                    ));
                    let window = theirs.window;
                    tell_all(&|| ToLine::PeerUp { peer: i, window });
                }
            }
            // two connections where one will do: the higher address drops the one it accepted
            if p.single
                && p.dialled.is_some()
                && p.accepted.is_some()
                && p.our_address.is_some_and(|a| a > p.ip)
            {
                say(format!(
                    "peer {}: one connection will do: the one accepted is closed",
                    p.ip
                ));
                p.accepted = None;
            }
            for c in [&mut p.dialled, &mut p.accepted] {
                if c.as_mut().is_some_and(|c| !c.flush()) {
                    say(format!("peer {}: a connection fails on writing", p.ip));
                    *c = None;
                }
            }
            // a peer that sends keepalives, up but silent past three of ours: its connection is
            // half open (gone without a FIN); it is dropped, and dialled again if it is ours to
            // dial.  Keepalives are optional (RFC 1795): a peer that sends none is only dropped
            // when a write to it fails (ours go every KEEPALIVE)
            if p.half_open(Instant::now()) {
                say(format!(
                    "peer {}: nothing heard for {} s: its connections are dropped",
                    p.ip,
                    p.heard.elapsed().as_secs()
                ));
                (p.dialled, p.accepted) = (None, None);
            }
            if !p.connected() && (p.sent || p.up) {
                if p.up {
                    say(format!("peer {}: down", p.ip));
                    tell_all(&|| ToLine::PeerDown(i));
                }
                (p.sent, p.theirs, p.answered, p.up, p.single) = (false, None, false, false, false);
                p.keeps = false;
            }
            if p.up && Instant::now() >= p.keepalive_at {
                p.keepalive_at = Instant::now() + KEEPALIVE;
                p.send(&Message::info(
                    ssp::KEEPALIVE,
                    ssp::End::default(),
                    Vec::new(),
                ));
            }
        }
        // what the lines send
        loop {
            match rx.try_recv() {
                Ok(ToSwitch::Send { peer, message }) => {
                    if let Some(p) = peers.get_mut(peer).filter(|p| p.up) {
                        p.send(&message);
                    }
                }
                Ok(ToSwitch::Explore(message)) => {
                    for p in peers.iter_mut().filter(|p| p.up) {
                        p.send(&message);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        for p in peers.iter_mut() {
            for c in [&mut p.dialled, &mut p.accepted] {
                if c.as_mut().is_some_and(|c| !c.flush()) {
                    *c = None;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn llc_sna_sap() -> u8 {
    solstice_lan_iop::llc2::SNA_SAP
}

/// A message for a line: a CANUREACH by the station it asks for (the line whose own address is
/// its target and whose other station its origin), the rest by the DLC port of the circuit.
fn route(peer: usize, m: Message, lines: &[LineEntry], say: &dyn Fn(String)) {
    let line = match (&m.control, m.kind) {
        (Some(c), ssp::CANUREACH) => lines
            .iter()
            .find(|l| l.own == c.target_mac && l.other == c.origin_mac),
        _ => lines.iter().find(|l| l.port == m.remote.1),
    };
    match line {
        Some(l) => {
            let _ = l.tx.send(ToLine::Message { peer, message: m });
        }
        None if m.kind == ssp::CANUREACH => {}
        None => say(format!(
            "{} for DLC port {}: no such line",
            m.describe(),
            m.remote.1
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Builder, DlswConfig};
    use super::*;

    #[test]
    fn only_a_peer_that_sends_keepalives_is_dropped_for_silence() {
        let mut p = Peer::new("127.0.0.1".parse().unwrap(), None);
        p.up = true;
        let later = p.heard + 3 * KEEPALIVE + Duration::from_secs(1);
        assert!(!p.half_open(later));
        p.keeps = true;
        assert!(p.half_open(later));
        assert!(!p.half_open(p.heard + KEEPALIVE));
    }

    /// A far switch, by hand: its connection and what it has been sent.
    struct Far {
        stream: TcpStream,
        reader: ssp::Reader,
    }

    impl Far {
        fn send(&mut self, m: &Message) {
            self.stream.write_all(&m.bytes()).unwrap();
        }

        /// The next capabilities exchange message it is sent.
        fn exchange(&mut self) -> Exchange {
            let mut buf = [0u8; 4096];
            loop {
                while let Some(m) = self.reader.message().unwrap() {
                    if m.kind == ssp::CAP_EXCHANGE {
                        return ssp::exchange(&m.data);
                    }
                }
                let n = self.stream.read(&mut buf).expect("the switch says more");
                assert!(n > 0, "the switch closed");
                self.reader.feed(&buf[..n]);
            }
        }
    }

    #[test]
    fn a_peer_up_that_asks_again_is_asked_again_and_stays_up() {
        let mut one = Builder::new(DlswConfig {
            listen: Some("127.0.0.1:0".parse().unwrap()),
            peers: vec![],
            window: 3,
        });
        let mut port = one.port(None, [2, 0, 0, 0, 0, 1], [2, 0, 0, 0, 0, 2]);
        let at = one.start().unwrap().unwrap();
        let stream = TcpStream::connect(at).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut far = Far {
            stream,
            reader: ssp::Reader::default(),
        };
        let theirs = Capabilities::meridian(2).request();
        // the exchange both ways: the peer is up
        assert_eq!(far.exchange(), Exchange::Request);
        far.send(&ssp::capabilities_message(ssp::response(Ok(())), false));
        far.send(&ssp::capabilities_message(theirs.clone(), true));
        assert_eq!(far.exchange(), Exchange::Positive);
        let start = Instant::now();
        while port.peers_up().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(5), "not up");
            std::thread::sleep(Duration::from_millis(2));
        }
        // the far switch starts its exchange over: it is answered, and sent ours again
        far.send(&ssp::capabilities_message(theirs, true));
        assert_eq!(far.exchange(), Exchange::Positive);
        assert_eq!(far.exchange(), Exchange::Request);
        far.send(&ssp::capabilities_message(ssp::response(Ok(())), false));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!port.peers_up().is_empty());
    }
}
