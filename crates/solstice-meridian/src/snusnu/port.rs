//! A line's port onto the concentrator: to the converter it is the other station's end of the
//! logical link, as a LAN would carry it; to the concentrator it is one circuit in the native
//! DLC/PIU profile.
//!
//! The converter's link is ended here, as a snusnu router's LLC2 adapter ends its station's:
//! - the converter's identification (XID), command or response, crosses as a DLC type 1 event,
//!   and the far end's comes back as one; the first one opens the circuit (it waits for it);
//! - TESTs are answered here, at the SNA SAP and at the null SAP alike, while the concentrator
//!   is connected;
//! - the converter's SABME is answered here (UA) and the far end is told the link is ready;
//! - information crosses both ways within the circuit's byte credit: what the far end may
//!   send is granted again as the converter's link takes it;
//! - the sessions other routers start toward the machine share this link, each on a circuit of
//!   its own in the session profile ([`super::session`]): their units go into the link's queue
//!   with the native circuit's, in the order they come, and what the machine sends on such a
//!   session's identifier is taken off the link for that session's circuit;
//! - the link's end (DISC, or the converter gone silent) closes the circuit; the circuit's end
//!   from the far side, or the connection's loss, ends the converter's link (DISC).

use super::msg::{Event, SnaName};
use super::session::Mux;
use super::{FromCircuit, LineState, ToClient, ToPort, RECEIVE_WINDOW};
use super::{LINK_COMING, LINK_IDLE, LINK_UP};
use solstice_host::net::EthernetPort;
use solstice_lan_iop::llc2::{self, ethernet, from_ethernet, Kind, Link, SNA_SAP};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

/// The concentrator CP that serves end nodes as their APPN network node server.
const NETWORK_NODE_SERVER: &str = "SNUSNU.SVC";
use std::time::{Duration, Instant};

const TEST: u8 = 0xE3;
const XID: u8 = 0xAF;
const POLL: u8 = 0x10;
const DISC: u8 = 0x43;
/// How long an open waits for its answer, and how long after a refusal the next is asked.
const OPEN_WAIT: Duration = Duration::from_secs(15);
const AFTER_REFUSAL: Duration = Duration::from_secs(5);
/// Units from the station waiting for the far end's credit before the station is told it is
/// busy (RNR).
const STATION_QUEUE: usize = 64;
/// How long the converter's identification may wait for the far end's answer before the far
/// end's last answer is given it from here.
const XID_ANSWER: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Opening(Instant),
    Open,
}

pub struct SnusnuPort {
    tag: String,
    start: Instant,
    line: usize,
    own: [u8; 6],
    other: [u8; 6],
    target: SnaName,
    rx: Receiver<ToPort>,
    tx: Sender<(usize, ToClient)>,
    /// Connected to the concentrator, and the largest information field it takes.
    up: bool,
    largest: usize,
    link: Link,
    to_converter: VecDeque<Vec<u8>>,
    state: State,
    refused: Option<Instant>,
    /// The converter's identification that waits for the circuit: response, poll, information.
    held_xid: Option<(bool, bool, Vec<u8>)>,
    /// The far end's last identification response and how many it has given on this circuit;
    /// the converter's command still unanswered (since, poll).  A far end that has settled (a
    /// router's LLC2 adapter once activated, snusnu's printer after one more) leaves further
    /// commands unanswered, so the station's retries are answered here with its last response.
    far_xid: Option<Vec<u8>>,
    far_answers: u32,
    xid_owed: Option<(Instant, bool)>,
    /// Sending: the absolute allowance the far end gave, the bytes sent, what waits for credit.
    allowance: u64,
    sent: u64,
    waiting: VecDeque<Vec<u8>>,
    /// Receiving: the bytes come, the allowance given.
    received: u64,
    granted: u64,
    /// The sessions other routers started toward the machine, the line's state as the client
    /// and the converter share it, and the largest unit the machine said it takes.
    mux: Mux,
    shared: Arc<LineState>,
    machine_takes: usize,
}

/// The largest unit a machine is sent when its identification does not say.
const SMALLEST_LARGEST: usize = 265;

/// The largest unit the sender of a format 3 identification takes (bytes 21-22).
fn largest_taken(info: &[u8]) -> Option<usize> {
    (info.len() > 22 && info[0] >> 4 == 3)
        .then(|| usize::from(u16::from_be_bytes([info[21], info[22]]) & 0x7FFF))
        .filter(|n| *n >= 64)
}

impl SnusnuPort {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        name: Option<String>,
        line: usize,
        own: [u8; 6],
        other: [u8; 6],
        target: SnaName,
        rx: Receiver<ToPort>,
        tx: Sender<(usize, ToClient)>,
        shared: Arc<LineState>,
    ) -> SnusnuPort {
        SnusnuPort {
            tag: name.map(|n| format!("[{n}] ")).unwrap_or_default(),
            start: Instant::now(),
            line,
            own,
            other,
            target,
            rx,
            tx,
            up: false,
            largest: 16384,
            link: Link::new(SNA_SAP, SNA_SAP),
            to_converter: VecDeque::new(),
            state: State::Idle,
            refused: None,
            held_xid: None,
            far_xid: None,
            far_answers: 0,
            xid_owed: None,
            allowance: 0,
            sent: 0,
            waiting: VecDeque::new(),
            received: 0,
            granted: 0,
            mux: Mux::new(),
            shared,
            machine_takes: SMALLEST_LARGEST,
        }
    }

    /// Where the converter says which end of the machine's line it is: `true` while it is the
    /// primary.
    pub fn polls(&self) -> Arc<AtomicBool> {
        self.shared.polls.clone()
    }

    /// What the sessions' table has for the log, the machine's link and the client; and how
    /// far the link is, for the client.
    fn sessions(&mut self) {
        for note in std::mem::take(&mut self.mux.notes) {
            self.say(note);
        }
        if !self.mux.to_machine.is_empty() {
            for unit in std::mem::take(&mut self.mux.to_machine) {
                self.link.send(unit);
            }
            let now = self.now();
            for u in self.link.tick(now) {
                self.give(u);
            }
        }
        for (id, what) in std::mem::take(&mut self.mux.out) {
            self.ask(ToClient::Session { id, what });
        }
        let link = if self.link.up {
            LINK_UP
        } else if self.up && (self.state != State::Idle || self.held_xid.is_some()) {
            LINK_COMING
        } else {
            LINK_IDLE
        };
        self.shared.link.store(link, Ordering::Relaxed);
    }

    fn say(&self, what: String) {
        crate::ctx::say(&format!(
            "{:>9.3} {}snusnu: {what}",
            self.start.elapsed().as_secs_f64(),
            self.tag
        ));
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    fn ask(&self, a: ToClient) {
        let _ = self.tx.send((self.line, a));
    }

    /// A unit for the converter, from the other station.
    fn give(&mut self, pdu: Vec<u8>) {
        self.to_converter
            .push_back(ethernet(self.own, self.other, &pdu));
    }

    /// The circuit wanted: the converter has identified itself to the other station.
    fn want_open(&mut self) {
        if self.state != State::Idle
            || !self.up
            || self.refused.is_some_and(|t| t.elapsed() < AFTER_REFUSAL)
        {
            return;
        }
        self.state = State::Opening(Instant::now());
        self.say(format!(
            "the converter calls {}: the circuit is opened",
            self.target
        ));
        self.ask(ToClient::Open {
            allowance: RECEIVE_WINDOW,
        });
    }

    /// The converter's link ended from here (DISC), and what waited for the circuit dropped.
    fn local_down(&mut self) {
        if self.link.up {
            let disc = self.link.disconnect();
            self.give(disc);
        }
        self.link.events.clear();
        self.held_xid = None;
        (self.far_xid, self.far_answers, self.xid_owed) = (None, 0, None);
        self.waiting.clear();
        let _ = self.link.set_busy(false);
        self.state = State::Idle;
        self.mux.link_down(self.up);
    }

    /// What the converter's link tells.
    fn events(&mut self) {
        while let Some(e) = self.link.events.pop_front() {
            match e {
                llc2::Event::Identification {
                    response,
                    poll,
                    info,
                } => {
                    if let Some(n) = largest_taken(&info) {
                        self.machine_takes = n;
                    }
                    if self.state == State::Open {
                        if !response && self.far_answers >= 2 {
                            self.answer_xid(poll);
                            continue;
                        }
                        if !response && self.xid_owed.is_none() {
                            self.xid_owed = Some((Instant::now(), poll));
                        }
                        self.ask(ToClient::Event(Event::Type1 {
                            xid: true,
                            response,
                            poll,
                            info,
                        }));
                    } else {
                        self.held_xid = Some((response, poll, info));
                        self.want_open();
                    }
                }
                llc2::Event::Up => {
                    let polls = self.shared.polls.load(Ordering::Relaxed);
                    self.mux.link_up(polls, self.machine_takes, Instant::now());
                    if self.state == State::Open {
                        self.say("the link is up (SABME, UA): the far end is told".into());
                        self.ask(ToClient::Event(Event::LinkReady));
                    }
                }
                llc2::Event::Down => {
                    if self.state != State::Idle {
                        self.say("the converter's link ended: the circuit is closed".into());
                        self.ask(ToClient::Close);
                    }
                    self.held_xid = None;
                    (self.far_xid, self.far_answers, self.xid_owed) = (None, 0, None);
                    self.waiting.clear();
                    self.state = State::Idle;
                    self.mux.link_down(self.up);
                }
                llc2::Event::Information(info) => {
                    // a session's from another router: its own circuit's
                    if self.mux.machine_unit(&info, Instant::now()) {
                        continue;
                    }
                    if self.state == State::Open {
                        if info.len() > self.largest {
                            self.say(format!(
                                "a unit of {} bytes is larger than the concentrator takes: dropped",
                                info.len()
                            ));
                        } else {
                            solstice_lan_iop::sdlc::ahead(&mut self.waiting, info);
                        }
                    }
                }
            }
        }
        self.drain();
    }

    /// The converter's identification command answered here with the far end's last response.
    fn answer_xid(&mut self, poll: bool) {
        if let Some(info) = self.far_xid.clone() {
            let u = self.link.identify(true, poll, &info);
            self.give(u);
            self.xid_owed = None;
        }
    }

    /// Information waiting goes as the far end's credit allows.
    fn drain(&mut self) {
        while self.state == State::Open {
            let Some(len) = self.waiting.front().map(|i| i.len() as u64) else {
                break;
            };
            if self.sent + len > self.allowance {
                break;
            }
            let info = self.waiting.pop_front().expect("a unit");
            self.sent += len;
            self.ask(ToClient::Event(Event::Information(info)));
        }
        let busy = match self.waiting.len() + self.mux.waiting() {
            n if n > STATION_QUEUE => true,
            n if n <= STATION_QUEUE / 2 => false,
            _ => return,
        };
        if let Some(u) = self.link.set_busy(busy) {
            self.say(if busy {
                "the far end's credit is used up: the station is told RNR".into()
            } else {
                "credit again: RR".into()
            });
            self.give(u);
        }
    }

    /// The far end is granted another window once the converter's link has taken most of what
    /// came (so what waits here for the station stays within one window).
    fn regrant(&mut self) {
        if self.state != State::Open || self.link.outstanding() > self.link.window {
            return;
        }
        let want = self.received + RECEIVE_WINDOW;
        if want >= self.granted + RECEIVE_WINDOW / 2 {
            self.granted = want;
            self.ask(ToClient::Credit(want));
        }
    }

    fn client_says(&mut self, m: ToPort) {
        match m {
            ToPort::Up { max_information } => {
                self.up = true;
                self.largest = max_information;
                self.say(format!(
                    "the concentrator is connected: {} can be called",
                    self.target
                ));
            }
            ToPort::Down => {
                if self.up {
                    self.say("the concentrator is not connected".into());
                }
                self.up = false;
                self.local_down();
            }
            ToPort::Opened { allowance } => {
                if !matches!(self.state, State::Opening(_)) {
                    // the converter gave up meanwhile
                    self.ask(ToClient::Close);
                    return;
                }
                self.say(format!(
                    "the circuit is open (the far end takes {allowance} bytes)"
                ));
                self.state = State::Open;
                (self.allowance, self.sent) = (allowance, 0);
                (self.received, self.granted) = (0, RECEIVE_WINDOW);
                (self.far_xid, self.far_answers) = (None, 0);
                if let Some((response, poll, info)) = self.held_xid.take() {
                    if !response {
                        self.xid_owed = Some((Instant::now(), poll));
                    }
                    self.ask(ToClient::Event(Event::Type1 {
                        xid: true,
                        response,
                        poll,
                        info,
                    }));
                }
                if self.link.up {
                    self.ask(ToClient::Event(Event::LinkReady));
                }
            }
            ToPort::Refused(why) => {
                self.say(format!(
                    "the circuit to {} is not opened: {why}",
                    self.target
                ));
                self.refused = Some(Instant::now());
                self.held_xid = None;
                self.state = State::Idle;
            }
            ToPort::Event(e) => self.far_event(e),
            ToPort::Credit(a) => {
                if a > self.allowance {
                    self.allowance = a;
                    self.drain();
                }
            }
            ToPort::Ended(why) => {
                self.say(format!("the circuit ended: {why}"));
                self.local_down();
            }
            ToPort::Session { id, what } => {
                let now = Instant::now();
                match what {
                    FromCircuit::Opened { allowance, from } => {
                        self.mux.open(id, allowance, &from, now)
                    }
                    FromCircuit::Event(e) => self.mux.event(id, e, now),
                    FromCircuit::Credit(a) => self.mux.credit(id, a),
                    FromCircuit::Ended(why) => {
                        self.say(format!("session {id}: the circuit ended: {why}"));
                        self.mux.ended(id, now);
                    }
                }
            }
        }
    }

    fn far_event(&mut self, e: Event) {
        if self.state != State::Open {
            return;
        }
        match e {
            Event::Type1 {
                xid: true,
                response,
                poll,
                info,
            } => {
                // the concentrator's own CP is the guests' APPN network node server: its
                // identification says so, as the concentrator's own router presents it
                let info = if self.target.to_string() == NETWORK_NODE_SERVER {
                    crate::xid::as_network_node(&info)
                } else {
                    info
                };
                // an empty answer (a station not yet ready to identify) is not one to repeat
                if response && !info.is_empty() {
                    self.far_xid = Some(info.clone());
                    self.far_answers += 1;
                    self.xid_owed = None;
                }
                let u = self.link.identify(response, poll, &info);
                self.give(u);
            }
            Event::Type1 {
                xid: false,
                response: false,
                poll,
                info,
            } => self.ask(ToClient::Event(Event::Type1 {
                xid: false,
                response: true,
                poll,
                info,
            })),
            Event::Information(info) => {
                self.received += info.len() as u64;
                self.mux.native_to_machine(&info);
                self.link.send(info);
                let now = self.now();
                for u in self.link.tick(now) {
                    self.give(u);
                }
            }
            Event::Type1 { .. } | Event::LinkReady | Event::Session(_) | Event::Other => {}
        }
    }

    /// The client's news and the timers: done whenever the converter looks at its port.
    fn work(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            self.client_says(m);
        }
        if let State::Opening(t) = self.state {
            if t.elapsed() > OPEN_WAIT {
                // the client is told, so that it asks again at the next identification
                self.say("the open is not answered: given up".into());
                self.ask(ToClient::Close);
                self.state = State::Idle;
            }
        }
        if let Some((since, poll)) = self.xid_owed {
            if since.elapsed() > XID_ANSWER && self.far_xid.is_some() {
                self.answer_xid(poll);
            }
        }
        let now = self.now();
        for u in self.link.tick(now) {
            self.give(u);
        }
        self.events();
        self.regrant();
        self.mux.tick(Instant::now());
        self.mux
            .regrant(self.link.up && self.link.outstanding() <= self.link.window);
        self.sessions();
    }

    /// A unit from the converter.
    fn converter_unit(&mut self, frame: &[u8]) {
        let Some((to, from, pdu)) = from_ethernet(frame) else {
            return;
        };
        if from != self.own || to != self.other {
            return;
        }
        let Some(u) = llc2::unit(pdu) else { return };
        // TEST, and the station looking for the far one at the null SAP: answered here
        if let Kind::Unnumbered(c @ (TEST | XID), _) = u.kind {
            if (u.dsap == 0 || c == TEST) && !u.response {
                if self.up {
                    let ssap = if u.dsap == 0 { 0 } else { SNA_SAP };
                    self.give([&[u.ssap, ssap | 1, c | (pdu[2] & POLL)][..], u.info].concat());
                }
                return;
            }
        }
        if u.dsap != SNA_SAP {
            return;
        }
        // the converter ends its link (its line held down, or gone) with no link up: the
        // circuit, open or opening, ends too, or the next identification would cross a stale
        // one (the far end settled on it, silent)
        if matches!(u.kind, Kind::Unnumbered(DISC, _))
            && !u.response
            && !self.link.up
            && self.state != State::Idle
        {
            self.say("the converter ends its link: the circuit is closed".into());
            self.ask(ToClient::Close);
            self.held_xid = None;
            (self.far_xid, self.far_answers, self.xid_owed) = (None, 0, None);
            self.waiting.clear();
            self.state = State::Idle;
        }
        let now = self.now();
        for out in self.link.unit(pdu, now) {
            self.give(out);
        }
        self.events();
        self.sessions();
    }
}

impl EthernetPort for SnusnuPort {
    fn send(&mut self, frame: &[u8]) -> Result<(), String> {
        self.converter_unit(frame);
        Ok(())
    }

    fn recv(&mut self) -> Option<Vec<u8>> {
        if self.to_converter.is_empty() {
            self.work();
        }
        self.to_converter.pop_front()
    }

    fn describe(&self) -> String {
        format!("snusnu (circuit to {})", self.target)
    }
}

#[cfg(test)]
mod tests {
    use super::super::msg::{SessionEvent, SnaName};
    use super::super::session::Out;
    use super::*;
    use std::sync::mpsc;

    const OWN: [u8; 6] = [2, 0, 0, 0, 0x0b, 0x10];
    const OTHER: [u8; 6] = [2, 0x53, 0x4e, 0xff, 0xff, 0xff];

    struct Bench {
        port: SnusnuPort,
        to_port: Sender<ToPort>,
        from_port: Receiver<(usize, ToClient)>,
    }

    impl Bench {
        fn new() -> Bench {
            let (to_port, rx) = mpsc::channel();
            let (tx, from_port) = mpsc::channel();
            let port = SnusnuPort::new(
                None,
                0,
                OWN,
                OTHER,
                SnaName::parse("SNUSNU.SVC").unwrap(),
                rx,
                tx,
                Arc::new(LineState::default()),
            );
            Bench {
                port,
                to_port,
                from_port,
            }
        }

        /// The converter sends an LLC PDU; what the port gives back.
        fn converter(&mut self, pdu: &[u8]) -> Vec<Vec<u8>> {
            self.port.send(&ethernet(OTHER, OWN, pdu)).unwrap();
            self.collect()
        }

        fn collect(&mut self) -> Vec<Vec<u8>> {
            let mut out = Vec::new();
            while let Some(f) = self.port.recv() {
                let (to, from, pdu) = from_ethernet(&f).unwrap();
                assert_eq!((to, from), (OWN, OTHER));
                out.push(pdu.to_vec());
            }
            out
        }

        fn asked(&mut self) -> Vec<ToClient> {
            self.from_port.try_iter().map(|(_, a)| a).collect()
        }

        fn client(&mut self, m: ToPort) -> Vec<Vec<u8>> {
            self.to_port.send(m).unwrap();
            self.collect()
        }
    }

    #[test]
    fn the_first_identification_opens_the_circuit_and_crosses_when_it_is_open() {
        let mut b = Bench::new();
        // not connected: no answer to a TEST, and an XID waits
        assert!(b.converter(&[0, 4, TEST | POLL]).is_empty());
        b.client(ToPort::Up {
            max_information: 16384,
        });
        assert_eq!(
            b.converter(&[0, 4, TEST | POLL, 9]),
            vec![vec![4, 1, TEST | POLL, 9]]
        );
        assert_eq!(
            b.converter(&[4, 4, TEST | POLL]),
            vec![vec![4, 5, TEST | POLL]]
        );
        b.converter(&[4, 4, XID | POLL, 0x32, 0x02]);
        let a = b.asked();
        assert!(
            matches!(
                a.as_slice(),
                [ToClient::Open {
                    allowance: RECEIVE_WINDOW
                }]
            ),
            "{a:?}"
        );
        // a retry while it opens asks nothing more
        b.converter(&[4, 4, XID | POLL, 0x32, 0x02]);
        assert!(b.asked().is_empty());
        b.client(ToPort::Opened { allowance: 4 });
        let a = b.asked();
        assert!(
            matches!(&a[..], [ToClient::Event(Event::Type1 { xid: true, response: false, poll: true, info })] if info == &[0x32, 0x02]),
            "{a:?}"
        );
        // the far end's answer reaches the converter as the response
        let out = b.client(ToPort::Event(Event::Type1 {
            xid: true,
            response: true,
            poll: true,
            info: vec![0x32, 0x03],
        }));
        assert_eq!(out, vec![vec![4, 5, XID | POLL, 0x32, 0x03]]);
        // the converter's SABME is answered here and the far end told
        let out = b.converter(&[4, 4, 0x6F | POLL]);
        assert_eq!(out, vec![vec![4, 5, 0x63 | POLL]]);
        assert!(matches!(
            b.asked().as_slice(),
            [ToClient::Event(Event::LinkReady)]
        ));
        // information goes within the credit: four bytes now, the rest when granted
        b.converter(&[4, 4, 0x00, 0x00, 1, 2, 3, 4]);
        b.converter(&[4, 4, 0x02, 0x00, 5, 6]);
        let a = b.asked();
        assert!(
            matches!(&a[..], [ToClient::Event(Event::Information(i))] if i == &[1, 2, 3, 4]),
            "{a:?}"
        );
        b.client(ToPort::Credit(6));
        let a = b.asked();
        assert!(
            matches!(&a[..], [ToClient::Event(Event::Information(i))] if i == &[5, 6]),
            "{a:?}"
        );
        // information from the far end is an I-frame to the converter
        let out = b.client(ToPort::Event(Event::Information(vec![7, 8])));
        assert!(
            out.iter()
                .any(|p| p.len() == 6 && p[2] & 1 == 0 && p[4..] == [7, 8]),
            "{out:?}"
        );
        // the circuit's end from the far side ends the converter's link
        let out = b.client(ToPort::Ended("reset: remote link".into()));
        assert!(out.iter().any(|p| p[2] & !POLL == 0x43), "a DISC: {out:?}");
        assert_eq!(b.port.state, State::Idle);
    }

    #[test]
    fn a_far_end_granted_again_as_the_converter_takes_what_came() {
        let mut b = Bench::new();
        b.client(ToPort::Up {
            max_information: 16384,
        });
        b.converter(&[4, 4, XID | POLL]);
        b.client(ToPort::Opened { allowance: 100 });
        b.converter(&[4, 4, 0x6F | POLL]);
        b.asked();
        let unit = vec![0u8; 1000];
        for _ in 0..9 {
            b.client(ToPort::Event(Event::Information(unit.clone())));
        }
        // 9000 bytes came: not yet half a window past the first grant
        assert!(!b.asked().iter().any(|a| matches!(a, ToClient::Credit(_))));
        b.client(ToPort::Event(Event::Information(unit.clone())));
        // the converter acknowledges what it has (RR, N(R) = 7: the link's window)
        b.converter(&[4, 5, 0x01, 7 << 1]);
        let a = b.asked();
        assert!(
            a.iter()
                .any(|a| matches!(a, ToClient::Credit(c) if *c == 10000 + RECEIVE_WINDOW)),
            "{a:?}"
        );
    }

    #[test]
    fn a_settled_far_end_leaves_the_stations_retries_to_be_answered_here() {
        let mut b = Bench::new();
        b.client(ToPort::Up {
            max_information: 16384,
        });
        b.converter(&[4, 4, XID | POLL, 1]);
        b.client(ToPort::Opened { allowance: 100 });
        let answer = ToPort::Event(Event::Type1 {
            xid: true,
            response: true,
            poll: true,
            info: vec![9],
        });
        b.client(answer);
        b.converter(&[4, 4, XID | POLL, 1]);
        b.asked();
        // the far end has answered once: a retry crosses, and its answer comes
        b.client(ToPort::Event(Event::Type1 {
            xid: true,
            response: true,
            poll: true,
            info: vec![9],
        }));
        // answered twice: the next is answered here, nothing crosses
        let out = b.converter(&[4, 4, XID | POLL, 1]);
        assert_eq!(out, vec![vec![4, 5, XID | POLL, 9]]);
        assert!(b.asked().is_empty());
    }

    #[test]
    fn a_far_end_silent_to_a_retry_has_it_answered_here_after_a_while() {
        let mut b = Bench::new();
        b.client(ToPort::Up {
            max_information: 16384,
        });
        b.converter(&[4, 4, XID | POLL, 1]);
        b.client(ToPort::Opened { allowance: 100 });
        b.client(ToPort::Event(Event::Type1 {
            xid: true,
            response: true,
            poll: true,
            info: vec![9],
        }));
        assert!(b.converter(&[4, 4, XID | POLL, 1]).is_empty());
        std::thread::sleep(XID_ANSWER + Duration::from_millis(50));
        assert_eq!(b.collect(), vec![vec![4, 5, XID | POLL, 9]]);
    }

    #[test]
    fn a_disc_with_no_link_up_closes_the_circuit_and_an_empty_answer_is_not_repeated() {
        let mut b = Bench::new();
        b.client(ToPort::Up {
            max_information: 16384,
        });
        b.converter(&[4, 4, XID | POLL, 0x32, 0x02]);
        b.client(ToPort::Opened { allowance: 64 });
        b.asked();
        // the far end answers empty, twice: nothing kept to answer with here
        for _ in 0..2 {
            b.client(ToPort::Event(Event::Type1 {
                xid: true,
                response: true,
                poll: true,
                info: vec![],
            }));
        }
        assert_eq!((b.port.far_xid.clone(), b.port.far_answers), (None, 0));
        // the converter's line held down: a DISC with no link up ends the circuit
        b.converter(&[4, 4, DISC | POLL]);
        let a = b.asked();
        assert!(matches!(a.as_slice(), [ToClient::Close]), "{a:?}");
        assert_eq!(b.port.state, State::Idle);
        // the next identification opens a fresh one
        b.converter(&[4, 4, XID | POLL, 0x32, 0x02]);
        let a = b.asked();
        assert!(matches!(a.as_slice(), [ToClient::Open { .. }]), "{a:?}");
    }

    #[test]
    fn a_refused_open_is_not_asked_again_at_once() {
        let mut b = Bench::new();
        b.client(ToPort::Up {
            max_information: 16384,
        });
        b.converter(&[4, 4, XID | POLL]);
        assert_eq!(b.asked().len(), 1);
        b.client(ToPort::Refused("no route".into()));
        b.converter(&[4, 4, XID | POLL]);
        assert!(b.asked().is_empty());
    }

    #[test]
    fn an_open_not_answered_is_given_up_and_the_client_told() {
        let mut b = Bench::new();
        b.client(ToPort::Up {
            max_information: 16384,
        });
        b.converter(&[4, 4, XID | POLL]);
        assert_eq!(b.asked().len(), 1);
        b.port.state = State::Opening(Instant::now() - OPEN_WAIT - Duration::from_secs(1));
        b.collect();
        let a = b.asked();
        assert!(matches!(a.as_slice(), [ToClient::Close]), "{a:?}");
        assert_eq!(b.port.state, State::Idle);
        // the next identification asks again
        b.converter(&[4, 4, XID | POLL]);
        let a = b.asked();
        assert!(matches!(a.as_slice(), [ToClient::Open { .. }]), "{a:?}");
    }

    /// A bench whose link is up, the native circuit open.
    fn linked() -> Bench {
        let mut b = Bench::new();
        b.client(ToPort::Up {
            max_information: 16384,
        });
        // the machine takes units of 521 bytes (bytes 21-22 of its identification)
        let mut xid = vec![0x32, 29];
        xid.resize(29, 0);
        (xid[21], xid[22]) = (0x02, 0x09);
        b.converter(&[&[4, 4, XID | POLL][..], &xid].concat());
        assert_eq!(b.port.shared.link.load(Ordering::Relaxed), LINK_COMING);
        b.client(ToPort::Opened { allowance: 1 << 16 });
        b.converter(&[4, 4, 0x6F | POLL]);
        b.asked();
        assert_eq!(b.port.shared.link.load(Ordering::Relaxed), LINK_UP);
        b
    }

    fn session(id: u64, what: FromCircuit) -> ToPort {
        ToPort::Session { id, what }
    }

    /// The information fields of the I-frames among `out`.
    fn information(out: &[Vec<u8>]) -> Vec<Vec<u8>> {
        out.iter()
            .filter(|p| p.len() > 4 && p[2] & 1 == 0)
            .map(|p| p[4..].to_vec())
            .collect()
    }

    const BIND: [u8; 28] = [
        0, 0, 0x6B, 0x80, 0, 0x31, 0, 0x13, 7, 0xB0, 0xB0, 0x51, 0x33, 7, 0x87, 0x86, 0x86, 0x87,
        7, 6, 2, 0, 0, 0, 0, 0, 0, 0,
    ];

    #[test]
    fn a_session_from_another_router_shares_the_link_with_the_native_circuit() {
        let mut b = linked();
        // the converter is the secondary of the machine's line: its BINDs carry ODAI 1
        b.client(session(
            7,
            FromCircuit::Opened {
                allowance: 1 << 16,
                from: "NETB.FAR".into(),
            },
        ));
        let out = b.client(session(
            7,
            FromCircuit::Event(SessionEvent::BindRequest(BIND.to_vec())),
        ));
        let sent = information(&out);
        assert_eq!(sent.len(), 1, "{out:?}");
        assert_eq!(sent[0][..4], [0x2F, 0, 0xFE, 0xFE]);
        assert_eq!(sent[0][4..], BIND);
        // the native circuit's information follows it on the same link, in order
        let out = b.client(ToPort::Event(Event::Information(vec![
            0x2C, 0, 2, 1, 0, 1, 3, 0x80, 0, 9,
        ])));
        assert_eq!(information(&out).len(), 1);
        assert_eq!(out[0][2] >> 1, 1, "the link's second I-frame");
        // the machine answers the BIND: to the session's circuit, not the native one
        let mut rsp = vec![4, 4, 0x00, 2 << 1, 0x2F, 0, 0xFE, 0xFE];
        rsp.extend([0, 0, 0xEB, 0x80, 0, 0x31]);
        b.converter(&rsp);
        let a = b.asked();
        assert!(
            matches!(&a[..], [ToClient::Session { id: 7, what: Out::Event(SessionEvent::BindResult { accepted: true, unit }) }] if unit == &[0, 0, 0xEB, 0x80, 0, 0x31]),
            "{a:?}"
        );
        // the machine's own session's unit is the native circuit's still
        b.converter(&[4, 4, 0x02, 2 << 1, 0x2C, 0, 1, 2, 0, 1, 3, 0x80, 0, 9]);
        let a = b.asked();
        assert!(
            matches!(&a[..], [ToClient::Event(Event::Information(i))] if i[..4] == [0x2C, 0, 1, 2]),
            "{a:?}"
        );
        // the session's circuit ends with the session up: a cleanup UNBIND to the machine
        let out = b.client(session(7, FromCircuit::Ended("reset: remote link".into())));
        assert_eq!(
            information(&out),
            [vec![0x2F, 0, 0xFE, 0xFE, 0, 0, 0x6B, 0x80, 0, 0x32, 0x0F]]
        );
    }

    #[test]
    fn a_primary_converters_sessions_carry_odai_0_and_long_units_go_in_segments() {
        let mut b = Bench::new();
        b.port.polls().store(true, Ordering::Relaxed);
        b.client(ToPort::Up {
            max_information: 16384,
        });
        b.converter(&[4, 4, XID | POLL]);
        b.client(ToPort::Opened { allowance: 100 });
        b.converter(&[4, 4, 0x6F | POLL]);
        b.client(session(
            1,
            FromCircuit::Opened {
                allowance: 100,
                from: "NETB.FAR".into(),
            },
        ));
        let out = b.client(session(
            1,
            FromCircuit::Event(SessionEvent::BindRequest(BIND.to_vec())),
        ));
        assert_eq!(information(&out)[0][..4], [0x2D, 0, 0xFE, 0xFE]);
        // the machine's identification said nothing of what it takes: 265 bytes a unit
        let out = b.client(session(
            1,
            FromCircuit::Event(SessionEvent::Information {
                expedited: false,
                unit: [&[0, 1, 3, 0x80, 0][..], &[5; 400]].concat(),
            }),
        ));
        let sent = information(&out);
        assert_eq!(
            sent.iter().map(|s| (s.len(), s[0])).collect::<Vec<_>>(),
            [(265, 0x28), (150, 0x24)]
        );
    }

    #[test]
    fn the_links_end_resets_the_sessions_circuits() {
        let mut b = linked();
        b.client(session(
            3,
            FromCircuit::Opened {
                allowance: 100,
                from: "NETB.FAR".into(),
            },
        ));
        b.asked();
        // the machine's line goes: the converter ends its link
        b.converter(&[4, 4, DISC | POLL]);
        let a = b.asked();
        assert!(
            a.iter().any(|a| matches!(
                a,
                ToClient::Session {
                    id: 3,
                    what: Out::Reset(_)
                }
            )) && a.iter().any(|a| matches!(a, ToClient::Close)),
            "{a:?}"
        );
        assert_eq!(b.port.shared.link.load(Ordering::Relaxed), LINK_IDLE);
    }

    #[test]
    fn a_session_accepted_while_the_link_comes_up_waits_for_it() {
        let mut b = Bench::new();
        b.client(ToPort::Up {
            max_information: 16384,
        });
        b.converter(&[4, 4, XID | POLL]);
        b.client(ToPort::Opened { allowance: 100 });
        b.client(session(
            1,
            FromCircuit::Opened {
                allowance: 100,
                from: "NETB.FAR".into(),
            },
        ));
        let out = b.client(session(
            1,
            FromCircuit::Event(SessionEvent::BindRequest(BIND.to_vec())),
        ));
        assert!(information(&out).is_empty());
        // the link's mode is set: the BIND goes
        let out = b.converter(&[4, 4, 0x6F | POLL]);
        assert_eq!(information(&out).len(), 1, "{out:?}");
    }
}
