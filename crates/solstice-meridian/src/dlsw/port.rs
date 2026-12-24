//! A line's port onto the switch: to the converter it is the other station's end of the logical
//! link, as a LAN would carry it; to the other switch it is one circuit (RFC 1795 section 5).
//!
//! The converter's link is ended here, as a data link switch ends its stations' links: what the
//! converter sends is acknowledged here, and the circuit carries what the link says:
//! - the first identification (XID) the converter sends finds the switch that reaches the other
//!   station (CANUREACH_ex, answered ICANREACH_ex) and starts the circuit with it
//!   (CANUREACH_cs, ICANREACH_cs, REACH_ACK); identifications then cross as XIDFRAMEs.  One
//!   that comes while the converter waits for the answer to its own is given it as that
//!   answer, any other as a command;
//! - the converter's SABME goes as CONTACT and is answered (UA) only when the other switch says
//!   CONTACTED, its station having taken the mode; a CONTACT from the other switch is a SABME
//!   to the converter, and its UA goes back as CONTACTED;
//! - information crosses as INFOFRAMEs, paced by the receiver's grants (section 8: fixed
//!   windows, the size each switch gave in its capabilities);
//! - the link's end (DISC, or the converter gone silent) is HALT_DL, answered DL_HALTED; a
//!   HALT_DL from the other switch, or the peer's connection lost, ends the converter's link.
//!
//! Two switches that start the same circuit at once keep the one whose origin address is the
//! higher (RFC 1795 5.2.3).

use super::ssp::{self, Control, End, Message};
use super::{ToLine, ToSwitch};
use solstice_host::net::EthernetPort;
use solstice_lan_iop::llc2::{self, ethernet, from_ethernet, Event, Kind, Link, SNA_SAP};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

const SABME: u8 = 0x6F;
const TEST: u8 = 0xE3;
const XID: u8 = 0xAF;
/// A station heard from this recently is there: a CANUREACH for it is answered without a TEST.
const SEEN: Duration = Duration::from_secs(30);
const DM: u8 = 0x0F;
const POLL: u8 = 0x10;
/// How long an explorer or a circuit start waits for its answer, and a HALT_DL for DL_HALTED.
const ANSWER: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// CANUREACH_cs sent (the origin).
    Start,
    /// ICANREACH_cs sent (the target), REACH_ACK awaited.
    Pending,
    Established,
    Halting,
}

struct Circuit {
    peer: usize,
    origin: bool,
    ours: End,
    theirs: End,
    phase: Phase,
    since: Instant,
    /// The data link: the origin station's address and the target's (non-canonical), as the
    /// origin sees them.
    origin_mac: [u8; 6],
    target_mac: [u8; 6],
    /// The mode set end to end.
    connected: bool,
    /// The other switch asked for the mode (CONTACT): CONTACTED when the converter answers.
    contact_in: bool,
    contact_sent: bool,
    /// Sending: the window, the units granted, an FCACK owed.
    window: u16,
    granted: u32,
    ack_owed: bool,
    waiting: VecDeque<Vec<u8>>,
    /// Receiving: units granted the other switch and not yet used, a grant not yet
    /// acknowledged.
    given: u32,
    grant_out: bool,
}

/// Information from the station the circuit may hold waiting for the other switch's grants before
/// the station is told it is busy (RNR).  Generous on purpose: what the station sends is bounded by
/// SNA's own pacing, and held here an expedited unit (a pacing response) goes ahead of it
/// ([`solstice_lan_iop::sdlc::ahead`]); held back in the station it would wait behind it all.
const STATION_QUEUE: usize = 256;

pub struct DlswPort {
    tag: String,
    start: Instant,
    port: u32,
    own: [u8; 6],
    other: [u8; 6],
    window: u16,
    rx: Receiver<ToLine>,
    tx: Sender<ToSwitch>,
    /// Peers up, with the window each gave.
    peers: HashMap<usize, u16>,
    /// The peer that answered for the other station.
    reaches: Option<usize>,
    exploring: Option<Instant>,
    link: Link,
    to_converter: VecDeque<Vec<u8>>,
    circuit: Option<Circuit>,
    next_correlator: u32,
    /// The converter's identification that waits for a circuit; its SABME that waits for the
    /// other station (its poll bit); its identification command not yet answered (its poll
    /// bit).
    pending_xid: Option<Vec<u8>>,
    held_sabme: Option<bool>,
    owed: Option<bool>,
    /// A LAN station's port: a CANUREACH is answered only once the station has shown it is there
    /// (a frame of its within SEEN, or its answer to a TEST: RFC 1795's RESOLVE_PENDING).
    resolve: bool,
    seen: Option<Instant>,
    testing: Option<Instant>,
    resolving: Vec<(usize, Message)>,
}

impl DlswPort {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        name: Option<String>,
        port: u32,
        own: [u8; 6],
        other: [u8; 6],
        window: u16,
        rx: Receiver<ToLine>,
        tx: Sender<ToSwitch>,
        resolve: bool,
    ) -> DlswPort {
        DlswPort {
            tag: name.map(|n| format!("[{n}] ")).unwrap_or_default(),
            start: Instant::now(),
            port,
            own,
            other,
            window,
            rx,
            tx,
            peers: HashMap::new(),
            reaches: None,
            exploring: None,
            link: Link::new(SNA_SAP, SNA_SAP),
            to_converter: VecDeque::new(),
            circuit: None,
            next_correlator: 1,
            pending_xid: None,
            held_sabme: None,
            owed: None,
            resolve,
            seen: None,
            testing: None,
            resolving: Vec::new(),
        }
    }

    /// The station this port stands for on its LAN, and the far station it is that LAN's end of.
    pub(super) fn stations(&self) -> ([u8; 6], [u8; 6]) {
        (self.own, self.other)
    }

    /// Too much waiting for the other switch's grants: the station is told it is busy (RNR) until
    /// the queue has gone down.
    fn pressure(&mut self) {
        let Some(c) = self.circuit.as_ref() else {
            return;
        };
        let busy = match c.waiting.len() {
            n if n > STATION_QUEUE => true,
            n if n <= STATION_QUEUE / 2 => false,
            _ => return,
        };
        if let Some(u) = self.link.set_busy(busy) {
            self.say(if busy {
                "the far switch grants too little: the station is told RNR".into()
            } else {
                "the queue has gone down: RR".into()
            });
            self.give(u);
        }
    }

    fn say(&self, what: String) {
        crate::ctx::say(&format!(
            "{:>9.3} {}dlsw: {what}",
            self.start.elapsed().as_secs_f64(),
            self.tag
        ));
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    /// A unit for the converter, from the other station.
    fn give(&mut self, pdu: Vec<u8>) {
        self.to_converter
            .push_back(ethernet(self.own, self.other, &pdu));
    }

    fn data_link(&self, explorer: bool) -> Control {
        Control {
            largest_frame: ssp::LF_1500,
            explorer,
            target_mac: ssp::bit_swapped(self.other),
            origin_mac: ssp::bit_swapped(self.own),
            origin_sap: SNA_SAP,
            target_sap: SNA_SAP,
            direction: ssp::FROM_ORIGIN,
            origin: End {
                port: self.port,
                ..End::default()
            },
            ..Control::default()
        }
    }

    /// A control message on the circuit, carrying an FCACK if one is owed and FCI if given.
    fn send(&mut self, kind: u8, data: Vec<u8>, fci: Option<u8>) {
        let Some(c) = self.circuit.as_mut() else {
            return;
        };
        let (origin, target) = if c.origin {
            (c.ours, c.theirs)
        } else {
            (c.theirs, c.ours)
        };
        let control = Control {
            largest_frame: ssp::LF_1500,
            target_mac: c.target_mac,
            origin_mac: c.origin_mac,
            origin_sap: SNA_SAP,
            target_sap: SNA_SAP,
            direction: if c.origin {
                ssp::FROM_ORIGIN
            } else {
                ssp::FROM_TARGET
            },
            origin,
            target,
            ..Control::default()
        };
        let mut m = if kind == ssp::INFOFRAME || kind == ssp::IFCM {
            Message::info(kind, c.theirs, data)
        } else {
            Message::control(kind, control, data)
        };
        let may_ack = !matches!(
            kind,
            ssp::CANUREACH | ssp::ICANREACH | ssp::HALT_DL | ssp::DL_HALTED | ssp::HALT_DL_NOACK
        );
        if may_ack && std::mem::take(&mut c.ack_owed) {
            m.flow |= ssp::FCA;
        }
        if let Some(op) = fci {
            m.flow |= ssp::FCI | op;
        }
        let peer = c.peer;
        if kind != ssp::INFOFRAME && kind != ssp::IFCM {
            self.say(format!("out {}{}", m.describe(), flow_text(m.flow)));
        }
        let _ = self.tx.send(ToSwitch::Send { peer, message: m });
    }

    /// The receiver's first grant, made with ICANREACH_cs or REACH_ACK.
    fn first_grant(&mut self) -> Option<u8> {
        let w = u32::from(self.window);
        let c = self.circuit.as_mut()?;
        c.given += w;
        c.grant_out = true;
        Some(ssp::REPEAT_WINDOW)
    }

    /// A circuit wanted (the converter has something for the other station): started with the
    /// peer known to reach it, or that peer found first.
    fn want_circuit(&mut self) {
        if self.circuit.is_some() {
            return;
        }
        match self.reaches.filter(|p| self.peers.contains_key(p)) {
            Some(peer) => {
                let ours = End {
                    port: self.port,
                    correlator: self.next_correlator,
                    transport: 0,
                };
                self.next_correlator = self.next_correlator.wrapping_add(1).max(1);
                let dl = self.data_link(false);
                self.circuit = Some(Circuit {
                    peer,
                    origin: true,
                    ours,
                    theirs: End::default(),
                    phase: Phase::Start,
                    since: Instant::now(),
                    origin_mac: dl.origin_mac,
                    target_mac: dl.target_mac,
                    connected: false,
                    contact_in: false,
                    contact_sent: false,
                    window: self.peers[&peer],
                    granted: 0,
                    ack_owed: false,
                    waiting: VecDeque::new(),
                    given: 0,
                    grant_out: false,
                });
                self.send(ssp::CANUREACH, Vec::new(), None);
            }
            None if self.peers.is_empty() => {}
            None => {
                if self.exploring.is_none() {
                    self.exploring = Some(Instant::now());
                    let m = Message::control(ssp::CANUREACH, self.data_link(true), Vec::new());
                    self.say(format!(
                        "out {} to every peer: who reaches {}?",
                        m.describe(),
                        crate::wire::written(&self.other)
                    ));
                    let _ = self.tx.send(ToSwitch::Explore(m));
                }
            }
        }
    }

    /// The circuit established: what waited for it goes.
    fn established(&mut self) {
        if let Some(xid) = self.pending_xid.take() {
            self.send(ssp::XIDFRAME, xid, None);
        }
        if self.held_sabme.is_some() {
            self.contact();
        }
    }

    fn contact(&mut self) {
        let Some(c) = self.circuit.as_mut() else {
            return;
        };
        if c.phase != Phase::Established || c.contact_sent {
            return;
        }
        c.contact_sent = true;
        self.send(ssp::CONTACT, Vec::new(), None);
    }

    /// The converter's SABME, held, taken now: answered UA.
    fn release(&mut self) {
        if let Some(poll) = self.held_sabme.take() {
            let now = self.now();
            let sabme = [SNA_SAP, SNA_SAP, SABME | if poll { POLL } else { 0 }];
            for pdu in self.link.unit(&sabme, now) {
                self.give(pdu);
            }
        }
    }

    /// The converter's link ended from here: DISC, or DM to a SABME that waited.
    fn local_down(&mut self) {
        if self.link.up {
            let disc = self.link.disconnect();
            self.give(disc);
        }
        if let Some(poll) = self.held_sabme.take() {
            self.give(vec![SNA_SAP, SNA_SAP | 1, DM | if poll { POLL } else { 0 }]);
        }
        self.link.events.clear();
        self.pending_xid = None;
    }

    fn flow(&mut self, flow: u8) {
        let Some(c) = self.circuit.as_mut() else {
            return;
        };
        if flow & ssp::FCA != 0 {
            c.grant_out = false;
        }
        if flow & ssp::FCI == 0 {
            return;
        }
        match flow & 7 {
            ssp::INCREMENT_WINDOW => c.window = c.window.saturating_add(1),
            ssp::DECREMENT_WINDOW => c.window = c.window.saturating_sub(1).max(1),
            ssp::HALVE_WINDOW => c.window = (c.window / 2).max(1),
            ssp::RESET_WINDOW => {
                (c.window, c.granted) = (0, 0);
                // acknowledged at once, on its own (8.4.1)
                c.ack_owed = true;
                self.send(ssp::IFCM, Vec::new(), None);
                return;
            }
            _ => {}
        }
        c.granted += u32::from(c.window);
        c.ack_owed = true;
    }

    /// Information waiting goes as the grants allow.
    fn drain(&mut self) {
        while let Some(c) = self
            .circuit
            .as_mut()
            .filter(|c| c.connected && c.granted > 0)
        {
            let Some(info) = c.waiting.pop_front() else {
                break;
            };
            c.granted -= 1;
            self.send(ssp::INFOFRAME, info, None);
        }
        self.pressure();
    }

    fn message(&mut self, peer: usize, m: Message) {
        let control = m.control.clone().unwrap_or_default();
        if m.kind != ssp::INFOFRAME && m.kind != ssp::IFCM {
            self.say(format!("in  {}{}", m.describe(), flow_text(m.flow)));
        }
        if m.kind == ssp::CANUREACH
            && self.resolve
            && !self.seen.is_some_and(|t| t.elapsed() < SEEN)
        {
            if self.testing.is_none() {
                self.testing = Some(Instant::now());
                self.say("asked for the station: is it there? (TEST)".into());
                self.give(vec![SNA_SAP, SNA_SAP, TEST | POLL]);
            }
            self.resolving.push((peer, m));
            return;
        }
        match m.kind {
            ssp::CANUREACH if control.explorer => {
                // the station asked for is this line's: answered for
                let answer = Control {
                    direction: ssp::FROM_TARGET,
                    target: End {
                        port: self.port,
                        ..End::default()
                    },
                    ..control
                };
                let m = Message::control(ssp::ICANREACH, answer, Vec::new());
                self.say(format!("out {}", m.describe()));
                let _ = self.tx.send(ToSwitch::Send { peer, message: m });
            }
            ssp::ICANREACH if control.explorer => {
                if self.exploring.take().is_some() || self.reaches.is_none() {
                    self.reaches = Some(peer);
                    if self.pending_xid.is_some() || self.held_sabme.is_some() {
                        self.want_circuit();
                    }
                }
            }
            ssp::CANUREACH => {
                if let Some(c) = &self.circuit {
                    if c.origin && c.phase == Phase::Start && control.origin_mac <= c.origin_mac {
                        self.say("the other switch starts the same circuit; its origin address is the lower: ours stands".into());
                        return;
                    }
                    self.say(
                        "the other switch starts the circuit again: the one there was is dropped"
                            .into(),
                    );
                    if c.connected || self.link.up {
                        self.local_down();
                    }
                }
                self.reaches = Some(peer);
                let ours = End {
                    port: self.port,
                    correlator: self.next_correlator,
                    transport: 0,
                };
                self.next_correlator = self.next_correlator.wrapping_add(1).max(1);
                self.circuit = Some(Circuit {
                    peer,
                    origin: false,
                    ours,
                    theirs: control.origin,
                    phase: Phase::Pending,
                    since: Instant::now(),
                    origin_mac: control.origin_mac,
                    target_mac: control.target_mac,
                    connected: false,
                    contact_in: false,
                    contact_sent: false,
                    window: self.peers.get(&peer).copied().unwrap_or(1),
                    granted: 0,
                    ack_owed: false,
                    waiting: VecDeque::new(),
                    given: 0,
                    grant_out: false,
                });
                let grant = self.first_grant();
                self.send(ssp::ICANREACH, Vec::new(), grant);
            }
            _ => {
                // the rest belong to the circuit there is
                let ours = self
                    .circuit
                    .as_ref()
                    .filter(|c| c.peer == peer && m.remote == (c.ours.correlator, c.ours.port));
                if ours.is_none() {
                    if m.kind != ssp::HALT_DL_NOACK && m.kind != ssp::DL_HALTED {
                        self.say(format!(
                            "{} for no circuit of this line's: dropped",
                            m.describe()
                        ));
                    }
                    return;
                }
                self.flow(m.flow);
                self.circuit_message(m, control);
            }
        }
    }

    fn circuit_message(&mut self, m: Message, control: Control) {
        let c = self.circuit.as_mut().unwrap();
        match m.kind {
            ssp::ICANREACH if c.origin && c.phase == Phase::Start => {
                c.theirs = control.target;
                c.phase = Phase::Established;
                let grant = self.first_grant();
                self.send(ssp::REACH_ACK, Vec::new(), grant);
                self.established();
            }
            ssp::REACH_ACK if !c.origin && c.phase == Phase::Pending => {
                c.theirs = control.origin;
                c.phase = Phase::Established;
                self.established();
            }
            ssp::XIDFRAME => {
                let pdu = match self.owed.take() {
                    Some(poll) => self.link.identify(true, poll, &m.data),
                    None => self.link.identify(false, true, &m.data),
                };
                self.give(pdu);
            }
            ssp::CONTACT => {
                if self.held_sabme.is_some() {
                    // both stations asked for the mode: the converter's is taken
                    c.contact_in = true;
                    self.release();
                } else {
                    c.contact_in = true;
                    let now = self.now();
                    let sabme = self.link.connect(now);
                    self.give(sabme);
                }
            }
            ssp::CONTACTED => self.release(),
            ssp::INFOFRAME => {
                c.given = c.given.saturating_sub(1);
                self.link.send_expedited(m.data);
                self.regrant();
            }
            ssp::IFCM => {}
            ssp::HALT_DL => {
                self.local_down();
                self.send(ssp::DL_HALTED, Vec::new(), None);
                self.circuit = None;
            }
            ssp::HALT_DL_NOACK => {
                self.local_down();
                self.circuit = None;
            }
            ssp::DL_HALTED => self.circuit = None,
            ssp::RESTART_DL => {
                c.connected = false;
                (c.contact_in, c.contact_sent) = (false, false);
                self.local_down();
                self.send(ssp::DL_RESTARTED, Vec::new(), None);
            }
            ssp::TEST_CIRCUIT_REQ => self.send(ssp::TEST_CIRCUIT_RSP, m.data, None),
            _ => {}
        }
        self.drain();
    }

    /// What the converter's link tells.
    fn events(&mut self) {
        while let Some(e) = self.link.events.pop_front() {
            match e {
                Event::Identification {
                    response,
                    poll,
                    info,
                } => {
                    if !response {
                        self.owed = Some(poll);
                    }
                    match &self.circuit {
                        Some(c) if c.phase == Phase::Established => {
                            self.send(ssp::XIDFRAME, info, None)
                        }
                        Some(_) => self.pending_xid = Some(info),
                        None => {
                            self.pending_xid = Some(info);
                            self.want_circuit();
                        }
                    }
                }
                Event::Up => {
                    if let Some(c) = self.circuit.as_mut() {
                        c.connected = true;
                        if std::mem::take(&mut c.contact_in) {
                            self.send(ssp::CONTACTED, Vec::new(), None);
                        }
                    }
                    self.drain();
                }
                Event::Down => {
                    if let Some(c) = self.circuit.as_mut() {
                        c.connected = false;
                        (c.contact_in, c.contact_sent) = (false, false);
                        c.waiting.clear();
                        if c.phase == Phase::Established {
                            c.phase = Phase::Halting;
                            c.since = Instant::now();
                            self.send(ssp::HALT_DL, Vec::new(), None);
                        }
                    }
                }
                Event::Information(info) => {
                    if let Some(c) = self.circuit.as_mut().filter(|c| c.connected) {
                        solstice_lan_iop::sdlc::ahead(&mut c.waiting, info);
                    }
                    self.drain();
                }
            }
        }
    }

    /// The switch's news and the timers: done whenever the converter looks at its port.
    /// The other switch is granted another window when most of the last is used and the link to
    /// the station has taken what came (it has at most a window of the circuit's outstanding):
    /// a station slow to take what comes (busy) holds the other switch's sending back.
    fn regrant(&mut self) {
        let window = u32::from(self.window);
        let behind = self.link.outstanding();
        let Some(c) = self.circuit.as_mut() else {
            return;
        };
        if c.connected && !c.grant_out && c.given <= window && behind <= self.window as usize {
            c.given += window;
            c.grant_out = true;
            self.send(ssp::IFCM, Vec::new(), Some(ssp::REPEAT_WINDOW));
        }
    }

    fn work(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(ToLine::PeerUp { peer, window }) => {
                    self.peers.insert(peer, window);
                }
                Ok(ToLine::PeerDown(peer)) => {
                    self.peers.remove(&peer);
                    if self.reaches == Some(peer) {
                        self.reaches = None;
                    }
                    if self.circuit.as_ref().is_some_and(|c| c.peer == peer) {
                        self.say("the peer's connection is lost: the circuit ends".into());
                        self.local_down();
                        self.circuit = None;
                    }
                }
                Ok(ToLine::Message { peer, message }) => self.message(peer, message),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        let now = self.now();
        for pdu in self.link.tick(now) {
            self.give(pdu);
        }
        self.regrant();
        self.events();
        if self.testing.is_some_and(|t| t.elapsed() > ANSWER) {
            self.say("the station does not answer the TEST: not reachable".into());
            (self.testing, self.resolving) = (None, Vec::new());
        }
        if self.exploring.is_some_and(|t| t.elapsed() > ANSWER) {
            self.say("no switch answers for the other station".into());
            self.exploring = None;
        }
        if let Some(c) = &self.circuit {
            let late = c.since.elapsed() > ANSWER;
            match c.phase {
                Phase::Start | Phase::Pending if late => {
                    self.say("the circuit's start is not answered: given up".into());
                    if c.phase == Phase::Start {
                        self.reaches = None;
                    }
                    self.circuit = None;
                }
                Phase::Halting if late => self.circuit = None,
                _ => {}
            }
        }
    }

    /// A unit from the converter.
    fn converter_unit(&mut self, frame: &[u8]) {
        let Some((to, from, pdu)) = from_ethernet(frame) else {
            return;
        };
        if from != self.own || to != self.other {
            return;
        }
        self.seen = Some(Instant::now());
        let Some(u) = llc2::unit(pdu) else { return };
        // the station looks for the far one at the null SAP: answered here while a switch is up
        if u.dsap == 0 {
            if let Kind::Unnumbered(c @ (TEST | XID), _) = u.kind {
                if !u.response && !self.peers.is_empty() {
                    self.give([&[u.ssap, 0x01, c | (pdu[2] & POLL)][..], u.info].concat());
                }
            }
            return;
        }
        if u.dsap != SNA_SAP {
            return;
        }
        // the station's answer to the TEST: the CANUREACHes that waited are answered
        if let Kind::Unnumbered(TEST, _) = u.kind {
            if u.response {
                if self.testing.take().is_some() {
                    self.say("the station answers the TEST".into());
                    for (peer, m) in std::mem::take(&mut self.resolving) {
                        self.message(peer, m);
                    }
                }
                return;
            }
        }
        if let Kind::Unnumbered(c, poll) = u.kind {
            if c == SABME && !u.response && !self.circuit.as_ref().is_some_and(|c| c.connected) {
                // the mode waits for the other station's: CONTACT
                if self.held_sabme.replace(poll).is_none() {
                    self.say(
                        "the converter asks for the mode: held for the other station's".into(),
                    );
                }
                match &self.circuit {
                    Some(c) if c.phase == Phase::Established => self.contact(),
                    Some(_) => {}
                    None => self.want_circuit(),
                }
                return;
            }
        }
        let now = self.now();
        for out in self.link.unit(pdu, now) {
            self.give(out);
        }
        self.events();
    }
}

fn flow_text(flow: u8) -> String {
    let mut s = String::new();
    if flow & ssp::FCI != 0 {
        s += &format!(" FCI{}", flow & 7);
    }
    if flow & ssp::FCA != 0 {
        s += " FCA";
    }
    s
}

impl EthernetPort for DlswPort {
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
        format!("DLSw (DLC port {})", self.port)
    }
}

#[cfg(test)]
impl DlswPort {
    /// The peers up, as this line knows them.
    pub fn peers_up(&mut self) -> Vec<usize> {
        self.work();
        self.peers.keys().copied().collect()
    }
}
