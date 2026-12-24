//! A logical link of IEEE 802.2's connection-mode service (type 2), as SNA uses it on a LAN:
//! the link's unnumbered commands and responses (SABME, UA, DM, DISC, FRMR, XID, TEST) and its
//! information transfer with sequence numbers modulo 128 (I, RR, RNR, REJ), for one pair of
//! service access points.  The frames here are the LLC's protocol data units -- destination
//! SAP, source SAP, control, information -- without the medium's header ([`ethernet`] and
//! [`from_ethernet`] put an IEEE 802.3 header on one and take it off).
//!
//! The stations of a link are equals: either may set the mode, and each acknowledges the
//! other's information on its own.  A station that hears nothing for its information within
//! [`Link::T1`] asks with a poll and sends again what the answer does not acknowledge.

use std::collections::VecDeque;

/// The SAP SNA's path control uses.
pub const SNA_SAP: u8 = 0x04;
/// In the source SAP: the unit is a response.
const RESPONSE: u8 = 0x01;
/// The poll (in a command) or final (in a response) bit of an unnumbered control field.
pub const POLL: u8 = 0x10;

const SABME: u8 = 0x6F;
const DISC: u8 = 0x43;
const UA: u8 = 0x63;
const DM: u8 = 0x0F;
const FRMR: u8 = 0x87;
/// An exchange of identification.
pub const XID: u8 = 0xAF;
const TEST: u8 = 0xE3;

const RR: u8 = 0x01;
const RNR: u8 = 0x05;
const REJ: u8 = 0x09;

/// One LLC unit read: who it is for and from, whether it is a response, its control field's
/// kind, and its information.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit<'a> {
    pub dsap: u8,
    pub ssap: u8,
    pub response: bool,
    pub kind: Kind,
    pub info: &'a [u8],
}

/// A control field's kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Unnumbered: the control byte without its poll/final bit, and that bit.
    Unnumbered(u8, bool),
    /// Information: N(S), N(R), poll/final.
    Information(u8, u8, bool),
    /// Supervisory: RR, RNR or REJ, N(R), poll/final.
    Supervisory(u8, u8, bool),
}

/// Read an LLC unit; `None` if it is too short for its control field.
pub fn unit(pdu: &[u8]) -> Option<Unit<'_>> {
    let [dsap, ssap, c, rest @ ..] = pdu else { return None };
    let (kind, info) = if c & 3 == 3 {
        (Kind::Unnumbered(c & !POLL, c & POLL != 0), rest)
    } else {
        let [c2, info @ ..] = rest else { return None };
        if c & 1 == 0 {
            (Kind::Information(c >> 1, c2 >> 1, c2 & 1 != 0), info)
        } else {
            (Kind::Supervisory(*c, c2 >> 1, c2 & 1 != 0), info)
        }
    };
    Some(Unit { dsap: *dsap, ssap: ssap & !RESPONSE, response: ssap & RESPONSE != 0, kind, info })
}

/// A unit in words, for a log.
pub fn describe(pdu: &[u8]) -> String {
    let Some(u) = unit(pdu) else { return format!("{} bytes, not an LLC unit", pdu.len()) };
    let (way, bit) = if u.response { ("response", "F") } else { ("command", "P") };
    let what = match u.kind {
        Kind::Unnumbered(c, p) => {
            let name = match c {
                SABME => "SABME",
                DISC => "DISC",
                UA => "UA",
                DM => "DM",
                FRMR => "FRMR",
                XID => "XID",
                TEST => "TEST",
                _ => "unnumbered?",
            };
            format!("{name}{}", if p { format!(" {bit}") } else { String::new() })
        }
        Kind::Information(ns, nr, p) => format!("I ns={ns} nr={nr}{}", if p { format!(" {bit}") } else { String::new() }),
        Kind::Supervisory(c, nr, p) => {
            let name = match c {
                RR => "RR",
                RNR => "RNR",
                REJ => "REJ",
                _ => "supervisory?",
            };
            format!("{name} nr={nr}{}", if p { format!(" {bit}") } else { String::new() })
        }
    };
    if u.info.is_empty() {
        format!("{what} ({way})")
    } else {
        format!("{what} ({way}) {} bytes", u.info.len())
    }
}

/// An IEEE 802.3 frame for an LLC unit: destination, source, the unit's length, the unit.
pub fn ethernet(to: [u8; 6], from: [u8; 6], pdu: &[u8]) -> Vec<u8> {
    [&to[..], &from[..], &(pdu.len() as u16).to_be_bytes(), pdu].concat()
}

/// The LLC unit of an IEEE 802.3 frame, with the stations it is to and from; `None` if the
/// frame carries a protocol type instead of a length, or is shorter than its length says.
pub fn from_ethernet(frame: &[u8]) -> Option<([u8; 6], [u8; 6], &[u8])> {
    let to: [u8; 6] = frame.get(..6)?.try_into().ok()?;
    let from: [u8; 6] = frame.get(6..12)?.try_into().ok()?;
    let length = usize::from(u16::from_be_bytes(frame.get(12..14)?.try_into().ok()?));
    (length <= 1500).then_some(())?;
    Some((to, from, frame.get(14..14 + length)?))
}

/// What a link tells the station's user of, in the order it happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The other station's identification: a command (to be answered with [`Link::identify`])
    /// or the response to this station's, with its poll/final bit and its information.
    Identification { response: bool, poll: bool, info: Vec<u8> },
    /// The mode is set: information can be sent.
    Up,
    /// The mode is ended, by the other station or because it stopped answering.
    Down,
    /// Information from the other station, in order.
    Information(Vec<u8>),
}

/// One end of a logical link.
#[derive(Clone, Debug)]
pub struct Link {
    /// This station's SAP and the other's.
    own: u8,
    other: u8,
    /// The mode is set.
    pub up: bool,
    /// A SABME is out and unanswered since this time.
    setting: Option<u64>,
    /// The other station said it is busy.
    other_busy: bool,
    /// This station is busy (local busy): its acknowledgements say RNR, not RR.
    busy: bool,
    vs: u8,
    vr: u8,
    /// Sent and not acknowledged, oldest first; the first one's number is `va`.
    unacknowledged: VecDeque<Vec<u8>>,
    va: u8,
    waiting: VecDeque<Vec<u8>>,
    /// The most information frames out and unacknowledged at once.
    pub window: usize,
    /// When the oldest unacknowledged frame, or the poll that asked for it, was sent.
    since: Option<u64>,
    /// A poll is out; the times it has gone unanswered.
    polled: bool,
    retries: u32,
    /// When the other station was last heard from.
    heard: u64,
    /// How long a link with nothing to acknowledge may stay silent before this station asks,
    /// with a poll, whether the other is still there ([`Link::TI`] unless changed).
    pub inactivity: u64,
    pub events: VecDeque<Event>,
}

impl Link {
    /// How long a station waits for an acknowledgement or an answer before it polls or sends
    /// again, in nanoseconds: one second.
    pub const T1: u64 = 1_000_000_000;
    /// How many times it asks before it takes the other station for gone.
    pub const N2: u32 = 8;
    /// How long a quiet link goes before the station polls the other: ten seconds (an AS/400's
    /// LAN inactivity timer's default, FROM SC21-9601-02 14.1.1.4).
    pub const TI: u64 = 10_000_000_000;

    pub fn new(own: u8, other: u8) -> Link {
        Link { own, other, up: false, setting: None, other_busy: false, busy: false, vs: 0, vr: 0, unacknowledged: VecDeque::new(), va: 0, waiting: VecDeque::new(), window: 7, since: None, polled: false, retries: 0, heard: 0, inactivity: Self::TI, events: VecDeque::new() }
    }

    fn head(&self, response: bool) -> [u8; 2] {
        [self.other, self.own | if response { RESPONSE } else { 0 }]
    }

    fn unnumbered(&self, response: bool, control: u8, poll: bool, info: &[u8]) -> Vec<u8> {
        [&self.head(response)[..], &[control | if poll { POLL } else { 0 }], info].concat()
    }

    fn supervisory(&self, response: bool, control: u8, poll: bool) -> Vec<u8> {
        [&self.head(response)[..], &[control, self.vr << 1 | u8::from(poll)]].concat()
    }

    /// An identification to send: a command with the poll bit, or the response to the other's
    /// command (`final_` as that command's poll bit was).
    pub fn identify(&self, response: bool, final_: bool, info: &[u8]) -> Vec<u8> {
        self.unnumbered(response, XID, if response { final_ } else { true }, info)
    }

    /// Ask for the mode: the SABME to send.  The link is up when the other station says UA.
    pub fn connect(&mut self, now: u64) -> Vec<u8> {
        self.reset();
        self.setting = Some(now);
        self.retries = 0;
        self.unnumbered(false, SABME, true, &[])
    }

    /// End the mode: the DISC to send.
    pub fn disconnect(&mut self) -> Vec<u8> {
        self.down();
        self.unnumbered(false, DISC, true, &[])
    }

    /// Information to send when the window allows.
    pub fn send(&mut self, info: Vec<u8>) {
        self.waiting.push_back(info);
    }

    /// Information to send, an expedited unit ahead of the normal flow waiting
    /// ([`crate::sdlc::ahead`]).
    pub fn send_expedited(&mut self, info: Vec<u8>) {
        crate::sdlc::ahead(&mut self.waiting, info);
    }

    /// This station busy, or no longer: the other station is told at once (RNR, or RR when it
    /// may send again); `None` when nothing changes or the mode is not set.
    pub fn set_busy(&mut self, busy: bool) -> Option<Vec<u8>> {
        if std::mem::replace(&mut self.busy, busy) == busy || !self.up {
            return None;
        }
        Some(self.supervisory(true, self.ack(), false))
    }

    /// The acknowledgement this station gives: RNR while busy.
    fn ack(&self) -> u8 {
        if self.busy {
            RNR
        } else {
            RR
        }
    }

    /// Information not yet acknowledged by the other station.
    pub fn outstanding(&self) -> usize {
        self.unacknowledged.len() + self.waiting.len()
    }

    fn reset(&mut self) {
        self.busy = false;
        (self.vs, self.vr, self.va) = (0, 0, 0);
        self.unacknowledged.clear();
        (self.since, self.polled, self.other_busy) = (None, false, false);
    }

    fn down(&mut self) {
        if std::mem::take(&mut self.up) {
            self.events.push_back(Event::Down);
        }
        self.setting = None;
        self.reset();
    }

    /// The other station acknowledges up to `nr`; `false` if `nr` is no number it could.
    fn acknowledged(&mut self, nr: u8, now: u64) -> bool {
        let n = usize::from(nr.wrapping_sub(self.va) & 0x7F);
        if n > self.unacknowledged.len() {
            return false;
        }
        if n > 0 {
            self.unacknowledged.drain(..n);
            self.va = nr;
            self.retries = 0;
            self.since = (!self.unacknowledged.is_empty()).then_some(now);
        }
        true
    }

    /// What the window lets go now, as information commands.
    fn flow(&mut self, now: u64) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while self.up && !self.other_busy && !self.polled && self.unacknowledged.len() < self.window {
            let Some(info) = self.waiting.pop_front() else { break };
            out.push([&self.head(false)[..], &[self.vs << 1, self.vr << 1], &info].concat());
            self.vs = (self.vs + 1) & 0x7F;
            self.unacknowledged.push_back(info);
            self.since.get_or_insert(now);
        }
        out
    }

    /// Everything unacknowledged again, from the number the other station expects.
    fn again(&mut self, now: u64) -> Vec<Vec<u8>> {
        while let Some(f) = self.unacknowledged.pop_back() {
            self.waiting.push_front(f);
        }
        self.vs = self.va;
        self.since = None;
        self.flow(now)
    }

    /// A unit from the other station: the units to send in answer, in order.  A unit for
    /// another SAP is not this link's and answers nothing.
    pub fn unit(&mut self, pdu: &[u8], now: u64) -> Vec<Vec<u8>> {
        let Some(u) = unit(pdu) else { return Vec::new() };
        if u.dsap != self.own || u.ssap != self.other {
            return Vec::new();
        }
        self.heard = now;
        let mut out = Vec::new();
        match u.kind {
            Kind::Unnumbered(XID, poll) => self.events.push_back(Event::Identification { response: u.response, poll, info: u.info.to_vec() }),
            Kind::Unnumbered(TEST, poll) if !u.response => out.push(self.unnumbered(true, TEST, poll, u.info)),
            Kind::Unnumbered(SABME, poll) if !u.response => {
                self.reset();
                self.setting = None;
                out.push(self.unnumbered(true, UA, poll, &[]));
                if !std::mem::replace(&mut self.up, true) {
                    self.events.push_back(Event::Up);
                }
            }
            Kind::Unnumbered(DISC, poll) if !u.response => {
                let was = self.up;
                self.down();
                out.push(self.unnumbered(true, if was { UA } else { DM }, poll, &[]));
            }
            Kind::Unnumbered(UA, _) if u.response && self.setting.take().is_some() => {
                self.up = true;
                self.events.push_back(Event::Up);
            }
            Kind::Unnumbered(DM | FRMR, _) if u.response => self.down(),
            Kind::Unnumbered(..) => {}
            // out of the mode, a numbered unit is answered that there is none
            Kind::Information(_, _, poll) | Kind::Supervisory(_, _, poll) if !self.up => {
                if !u.response && poll {
                    out.push(self.unnumbered(true, DM, true, &[]));
                }
            }
            Kind::Information(ns, nr, poll) => {
                if !self.acknowledged(nr, now) {
                    out.push(self.unnumbered(true, FRMR, poll, &[]));
                    self.down();
                    return out;
                }
                // an information response with F set answers this station's poll as a
                // supervisory one does: what it does not acknowledge goes again
                let answered = u.response && poll && self.polled;
                if answered {
                    self.polled = false;
                    self.retries = 0;
                }
                if ns == self.vr {
                    self.vr = (self.vr + 1) & 0x7F;
                    self.events.push_back(Event::Information(u.info.to_vec()));
                    out.extend(if answered { self.again(now) } else { self.flow(now) });
                    // nothing of its own to carry the acknowledgement, or a poll to answer: a
                    // receive ready (or not ready, while local busy)
                    if out.is_empty() || (poll && !u.response) {
                        out.push(self.supervisory(true, self.ack(), poll && !u.response));
                    }
                } else {
                    if answered {
                        out.extend(self.again(now));
                    }
                    // out of sequence: rejected -- unless locally busy, when RNR says where to
                    // go on from without inviting more
                    let c = if self.busy { RNR } else { REJ };
                    out.push(self.supervisory(true, c, poll && !u.response));
                }
            }
            Kind::Supervisory(c, nr, poll) => {
                if !self.acknowledged(nr, now) {
                    out.push(self.unnumbered(true, FRMR, poll, &[]));
                    self.down();
                    return out;
                }
                self.other_busy = c == RNR;
                if u.response && poll && self.polled {
                    // the answer to this station's poll: what it does not acknowledge goes again
                    self.polled = false;
                    self.retries = 0;
                    out.extend(self.again(now));
                } else if c == REJ {
                    out.extend(self.again(now));
                } else {
                    out.extend(self.flow(now));
                }
                if !u.response && poll {
                    out.push(self.supervisory(true, self.ack(), true));
                }
            }
        }
        out
    }

    /// The link's timer, to be looked at now and then: the units to send, in order.
    pub fn tick(&mut self, now: u64) -> Vec<Vec<u8>> {
        let mut out = self.flow(now);
        if let Some(asked) = self.setting {
            if now.saturating_sub(asked) >= Self::T1 {
                self.retries += 1;
                if self.retries > Self::N2 {
                    self.setting = None;
                    self.events.push_back(Event::Down);
                } else {
                    self.setting = Some(now);
                    out.push(self.unnumbered(false, SABME, true, &[]));
                }
            }
            return out;
        }
        if let Some(since) = self.since.filter(|_| self.up) {
            if now.saturating_sub(since) >= Self::T1 {
                self.retries += 1;
                if self.retries > Self::N2 {
                    self.down();
                    return out;
                } else {
                    // ask where the other station stands; its answer says what to send again
                    self.polled = true;
                    self.since = Some(now);
                    out.push(self.supervisory(false, self.ack(), true));
                }
            }
        } else if self.up && !self.polled && now.saturating_sub(self.heard) >= self.inactivity {
            // a quiet link: is the other station still there?  Unanswered, the poll goes again
            // each T1, and after N2 the station is taken for gone, as above
            self.polled = true;
            self.retries = 0;
            self.since = Some(now);
            out.push(self.supervisory(false, self.ack(), true));
        }
        out
    }

    /// Polls this station has sent and the other has not yet answered (0 or 1), and how many
    /// times it has asked again.
    pub fn asking(&self) -> (bool, u32) {
        (self.polled, self.retries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Link, Link) {
        (Link::new(SNA_SAP, SNA_SAP), Link::new(SNA_SAP, SNA_SAP))
    }

    /// Carry units between two links until both are quiet; the units each sent, in words.
    fn carry(a: &mut Link, b: &mut Link, mut to_b: Vec<Vec<u8>>, now: u64) -> Vec<String> {
        let mut said = Vec::new();
        let mut to_a = Vec::new();
        while !to_b.is_empty() || !to_a.is_empty() {
            for u in std::mem::take(&mut to_b) {
                said.push(format!("a: {}", describe(&u)));
                to_a.extend(b.unit(&u, now));
            }
            for u in std::mem::take(&mut to_a) {
                said.push(format!("b: {}", describe(&u)));
                to_b.extend(a.unit(&u, now));
            }
        }
        said
    }

    fn up() -> (Link, Link) {
        let (mut a, mut b) = pair();
        let sabme = a.connect(0);
        carry(&mut a, &mut b, vec![sabme], 0);
        a.events.clear();
        b.events.clear();
        (a, b)
    }

    #[test]
    fn the_mode_is_set_by_either_station_and_ended() {
        let (mut a, mut b) = pair();
        let sabme = a.connect(0);
        assert_eq!(carry(&mut a, &mut b, vec![sabme], 0), ["a: SABME P (command)", "b: UA F (response)"]);
        assert!(a.up && b.up);
        assert_eq!((a.events.pop_front(), b.events.pop_front()), (Some(Event::Up), Some(Event::Up)));
        let disc = b.disconnect();
        assert_eq!(carry(&mut b, &mut a, vec![disc], 0), ["a: DISC P (command)", "b: UA F (response)"]);
        assert!(!a.up && !b.up);
    }

    #[test]
    fn identification_is_handed_up_and_a_test_is_answered() {
        let (mut a, mut b) = pair();
        let xid = a.identify(false, false, &[0x32, 0x00]);
        assert!(b.unit(&xid, 0).is_empty());
        assert_eq!(b.events.pop_front(), Some(Event::Identification { response: false, poll: true, info: vec![0x32, 0x00] }));
        let answer = b.identify(true, true, &[0x32, 0x01]);
        assert_eq!(describe(&answer), "XID F (response) 2 bytes");
        assert!(a.unit(&answer, 0).is_empty());
        assert_eq!(a.events.pop_front(), Some(Event::Identification { response: true, poll: true, info: vec![0x32, 0x01] }));
        let test = [SNA_SAP, SNA_SAP, TEST | POLL, 1, 2, 3];
        assert_eq!(b.unit(&test, 0), [vec![SNA_SAP, SNA_SAP | RESPONSE, TEST | POLL, 1, 2, 3]]);
    }

    #[test]
    fn information_goes_in_order_and_is_acknowledged() {
        let (mut a, mut b) = up();
        a.send(vec![1]);
        a.send(vec![2]);
        let first = a.tick(1);
        assert_eq!(first.len(), 2);
        let said = carry(&mut a, &mut b, first, 1);
        assert_eq!(said, ["a: I ns=0 nr=0 (command) 1 bytes", "a: I ns=1 nr=0 (command) 1 bytes", "b: RR nr=1 (response)", "b: RR nr=2 (response)"]);
        assert_eq!(b.events, [Event::Information(vec![1]), Event::Information(vec![2])]);
        assert_eq!(a.outstanding(), 0);
    }

    #[test]
    fn a_busy_station_says_rnr_and_the_other_waits_for_its_rr() {
        let (mut a, mut b) = up();
        assert_eq!(b.set_busy(true).map(|u| describe(&u)).as_deref(), Some("RNR nr=0 (response)"));
        assert_eq!(b.set_busy(true), None);
        a.send(vec![1]);
        let first = a.tick(1);
        let said = carry(&mut a, &mut b, first, 1);
        assert_eq!(said, ["a: I ns=0 nr=0 (command) 1 bytes", "b: RNR nr=1 (response)"]);
        // told busy: what a has waits
        a.send(vec![2]);
        assert!(a.tick(2).is_empty());
        let rr = b.set_busy(false).unwrap();
        assert_eq!(describe(&rr), "RR nr=1 (response)");
        let said = carry(&mut b, &mut a, vec![rr], 3);
        assert_eq!(said, ["a: RR nr=1 (response)", "b: I ns=1 nr=0 (command) 1 bytes", "a: RR nr=2 (response)"]);
        assert_eq!(b.events, [Event::Information(vec![1]), Event::Information(vec![2])]);
    }

    #[test]
    fn no_more_than_the_window_is_out_at_once() {
        let (mut a, mut b) = up();
        a.window = 2;
        for i in 0..5 {
            a.send(vec![i]);
        }
        let first = a.tick(1);
        assert_eq!(first.len(), 2);
        carry(&mut a, &mut b, first, 1);
        assert_eq!(b.events.len(), 5, "each acknowledgement lets more go");
        assert_eq!(a.outstanding(), 0);
    }

    #[test]
    fn what_is_lost_is_asked_for_and_sent_again() {
        let (mut a, mut b) = up();
        a.send(vec![7]);
        let lost = a.tick(0);
        assert_eq!(lost.len(), 1);
        assert!(a.tick(Link::T1 - 1).is_empty());
        let poll = a.tick(Link::T1);
        assert_eq!(poll.iter().map(|u| describe(u)).collect::<Vec<_>>(), ["RR nr=0 P (command)"]);
        let said = carry(&mut a, &mut b, poll, Link::T1);
        assert_eq!(said, ["a: RR nr=0 P (command)", "b: RR nr=0 F (response)", "a: I ns=0 nr=0 (command) 1 bytes", "b: RR nr=1 (response)"]);
        assert_eq!(b.events, [Event::Information(vec![7])]);
    }

    /// The other station may answer a poll with an information response carrying F: that
    /// answers it, and what it does not acknowledge goes again.
    #[test]
    fn a_poll_answered_by_information_is_answered() {
        let (mut a, _) = up();
        a.send(vec![7]);
        assert_eq!(a.tick(0).len(), 1, "sent, and lost");
        let poll = a.tick(Link::T1);
        assert_eq!(poll.iter().map(|u| describe(u)).collect::<Vec<_>>(), ["RR nr=0 P (command)"]);
        assert_eq!(a.asking(), (true, 1));
        // I ns=0 nr=0 F, a response, with one byte
        let answer = [SNA_SAP, SNA_SAP | 1, 0, 1, 9];
        assert_eq!(describe(&answer), "I ns=0 nr=0 F (response) 1 bytes");
        let out = a.unit(&answer, Link::T1);
        assert_eq!(a.asking(), (false, 0));
        assert_eq!(out.iter().map(|u| describe(u)).collect::<Vec<_>>(), ["I ns=0 nr=1 (command) 1 bytes"]);
        assert_eq!(a.events, [Event::Information(vec![9])]);
        // no poll outstanding: what is sent next goes at once
        a.send(vec![8]);
        assert_eq!(a.tick(Link::T1).iter().map(|u| describe(u)).collect::<Vec<_>>(), ["I ns=1 nr=1 (command) 1 bytes"]);
    }

    #[test]
    fn a_station_that_stops_answering_is_taken_for_gone() {
        let (mut a, _) = up();
        a.send(vec![7]);
        a.tick(0);
        let mut now = 0;
        for _ in 0..=Link::N2 {
            now += Link::T1;
            a.tick(now);
        }
        assert!(!a.up);
        assert_eq!(a.events.back(), Some(&Event::Down));
    }

    #[test]
    fn a_quiet_link_is_polled_and_a_silent_station_taken_for_gone() {
        let (mut a, mut b) = up();
        assert!(a.tick(Link::TI - 1).is_empty(), "not before the inactivity timer runs out");
        let poll = a.tick(Link::TI);
        assert_eq!(poll.iter().map(|u| describe(u)).collect::<Vec<_>>(), ["RR nr=0 P (command)"]);
        // answered: the link stays up and is quiet again until the next TI
        let said = carry(&mut a, &mut b, poll, Link::TI);
        assert_eq!(said, ["a: RR nr=0 P (command)", "b: RR nr=0 F (response)"]);
        assert!(a.tick(Link::TI + Link::T1).is_empty() && a.up);
        // the other station gone: asked again each T1, then given up
        let mut now = 2 * Link::TI;
        assert_eq!(a.tick(now).len(), 1);
        for _ in 0..=Link::N2 {
            now += Link::T1;
            a.tick(now);
        }
        assert!(!a.up);
        assert_eq!(a.events.back(), Some(&Event::Down));
    }

    #[test]
    fn an_ethernet_frame_carries_a_unit_by_its_length() {
        let frame = ethernet([2; 6], [4; 6], &[SNA_SAP, SNA_SAP, SABME | POLL]);
        assert_eq!(&frame[12..14], [0, 3]);
        let mut padded = frame.clone();
        padded.resize(60, 0);
        assert_eq!(from_ethernet(&padded), Some(([2; 6], [4; 6], &[SNA_SAP, SNA_SAP, SABME | POLL][..])));
        let typed = [&[2u8; 6][..], &[4; 6], &[0x08, 0x00], &[0; 46]].concat();
        assert_eq!(from_ethernet(&typed), None);
        // shorter than its length says, or than a header
        assert_eq!(from_ethernet(&frame[..frame.len() - 1]), None);
        assert_eq!(from_ethernet(&frame[..13]), None);
    }

    #[test]
    fn a_busy_station_polls_with_rnr_not_rr() {
        let (_a, mut b) = up();
        b.set_busy(true);
        let poll = b.tick(Link::TI + 1);
        assert_eq!(poll.iter().map(|u| describe(u)).collect::<Vec<_>>(), ["RNR nr=0 P (command)"]);
    }

}
