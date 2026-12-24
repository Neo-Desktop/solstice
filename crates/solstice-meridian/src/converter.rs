//! A converter between a machine's SDLC line and an Ethernet: to the machine it is the
//! secondary station at the far end of its line; on the LAN it is a station with a logical
//! link (IEEE 802.2 type 2, SAP 04) to one other station, and what the machine says on its
//! line that other station hears on the link.
//!
//! One machine line: [`run`] takes its [`LineConfig`] (see the crate's documentation for the
//! configuration file and the command line).
//!
//! The machine's line is the first argument ([`machine_line`]: the serial pseudowire over UDP, on
//! an address or on a socket the converter was started with); the second is the station address
//! the machine polls.
//! TAP is a TAP interface of the host that exists, the addresses the converter's own on the LAN
//! and the other station's.  With `--status FILE` the converter writes its status screen to
//! FILE once a second (both links, their counts, the rate each way, the last events with the
//! SNA units they carried, and the response times of both links and of the sessions'
//! pacing), for a viewer to show.  With `--commands FILE` it takes commands written to FILE, a
//! line each: `stop` holds the link down (the LAN station is sent DISC, the machine's polls are
//! answered with disconnected mode and its identification goes unanswered) until `start`.
//! The converter's end of the machine's line is found from the machine (`--role auto`, the
//! default, below), or set: `--role secondary` (the machine the primary) or `--role primary`
//! (the machine the secondary).  A set role is told the LAN as a fixed one; a far end whose
//! role is the same fixed one is answered with an XID negotiation error (X'22', sense
//! 1016000F), and the converter changes ends once if its machine's node gives way.  An XID
//! negotiation error from the LAN is reported and does not go to the machine.
//!
//! What is carried how:
//! - an exchange of identification: the machine's goes to the LAN as a command, the LAN
//!   station's response answers the machine's poll.  The link's part of a format 3
//!   identification is rewritten on the way: to the LAN it says the station takes the balanced
//!   mode, to the machine that it does not and is the secondary;
//! - the machine's SNRM sets the link's mode (SABME), and is acknowledged when the LAN station
//!   acknowledges; its DISC ends it;
//! - information goes both ways, each side acknowledged on its own;
//! - the link's mode ended from the LAN: the machine's polls are answered with disconnected
//!   mode.
//!
//! As the primary (`--role primary`) the converter polls the machine, which speaks only then:
//! - the LAN station's identification goes to the machine as the primary's (the link's part
//!   says primary, not balanced); the machine's answer answers the LAN station, at once if the
//!   machine has answered before;
//! - the link's mode set from the LAN (SABME) is set on the line (SNRM); ended from the LAN
//!   (DISC), it is ended on the line; the machine's leaving the mode, or its silence, ends the
//!   link's;
//! - with `--role primary`, a machine whose line is up (its DTR raised) and has said nothing
//!   for [`QUIET`] is asked for its identification (a null XID), again every [`PROBE`]; with
//!   `--role auto` it is not asked until a LAN station has identified itself (see below);
//! - a machine that has answered is asked again every [`KEEP`] (with the LAN station's
//!   identification when there is one) until the mode is set: a V1R1 line, *SEC or *NEG, that
//!   has answered an XID and hears nothing for about 1.5 s gives itself up, and one that has
//!   answered eight without a SNRM stops ("XID retry limit reached") -- so the converter asks
//!   only when the LAN station is there to follow;
//! - while no LAN station has identified itself, the machine's identification goes to it as a
//!   command, every [`BOOT`]; the LAN station's answer goes to the machine, and when the
//!   machine has taken it the converter sets the link's mode (SABME).  Two machines whose
//!   lines are both secondaries find each other this way.
//!
//! With `--role auto` (the default) the converter starts as the secondary and listens, and starts again each
//! time the machine raises DTR (its line varied on).  A machine that speaks first (an XID of
//! its own, a SNRM) is a primary, or one that may be: the converter stays the secondary.  A
//! silent one is not asked (its line is a secondary's): a LAN station that identifies itself
//! while the machine's line has been up and silent for [`QUIET`] makes the converter the
//! primary, its identification going to the machine; a machine that answers has taken the
//! answering side -- unless its answer says its line is the primary's (role 01).  A machine
//! that later speaks first after all makes the converter the secondary again.
//!
//! Of the two machines one must be the primary of its line and the other the secondary: their
//! sessions' local addresses are divided by those roles (a BIND between two secondaries was
//! refused, sense 20110001).  So a machine whose line is negotiable (11) is not always made the
//! primary: when the far machine's identification, answering its own, says the far line is
//! the primary's (01), or is negotiable too and this converter's LAN address is the higher of
//! the two, the far identification is given the machine as a primary's (01), the machine
//! takes the secondary's side, and the converter becomes its primary.  Two lines that are both
//! the primary's (01), or both the secondary's, cannot be put together, as on a direct line.

use crate::board;
use crate::config::{Lan, LineConfig, Role};
use crate::{sna, wire, xid};

use solstice_host::net::pseudowire::{Datagrams, Line};
use solstice_host::net::EthernetPort;
use solstice_lan_iop::line::{Reader, Record, Signals};
use solstice_lan_iop::llc2::{self, ethernet, from_ethernet, Event, Kind, Link, SNA_SAP};
use solstice_lan_iop::sdlc::{self, Primary, Station, Told, POLL};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime};

const XID: u8 = 0xAF;
/// The leads this end holds up to the machine: DTR, clear to send given, and RTS -- the
/// machine's carrier across the cable's crossing -- as [`Carrier`] says.
fn our_leads(rts: bool) -> Signals {
    Signals {
        dtr: true,
        rts,
        cts_down: false,
    }
}

/// How many of this end's transmissions the machine's request to send stays up through before its
/// line is taken to be full duplex: a half-duplex machine drops it to listen.
const THROUGH: u32 = 4;

/// The machine's line as its own request to send shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Duplex {
    /// Not yet shown: the carrier only while this end sends, which either kind takes.
    Unknown,
    /// It drops its request to send between its transmissions: a half-duplex modem's carrier,
    /// up only while this end sends.
    Half,
    /// It holds it up with nothing to send: a full-duplex modem's carrier, up all the time.
    Full,
}

/// The carrier this end gives the machine, as the modem a real line would have: held up on a
/// full-duplex line, raised for each transmission on a half-duplex one.
#[derive(Debug)]
struct Carrier {
    duplex: Duplex,
    /// The machine's request to send, and how many of this end's transmissions it has stayed up
    /// through.
    rts: bool,
    through: u32,
}

impl Carrier {
    fn new() -> Self {
        Carrier {
            duplex: Duplex::Unknown,
            rts: false,
            through: 0,
        }
    }

    /// Held up between transmissions?
    fn held(&self) -> bool {
        self.duplex == Duplex::Full
    }

    /// The machine's leads changed: the carrier to show it now, if that changed.
    fn leads(&mut self, l: Signals) -> Option<bool> {
        let was = self.held();
        if !l.dtr {
            // its line gone: what it is is found again
            self.duplex = Duplex::Unknown;
        } else if self.rts && !l.rts {
            self.duplex = Duplex::Half;
        }
        let rts = l.dtr && l.rts;
        if rts != self.rts {
            (self.rts, self.through) = (rts, 0);
        }
        (self.held() != was).then_some(self.held())
    }

    /// This end is about to send: a request to send that stays up through its transmissions is a
    /// full-duplex line -- the carrier to raise for good, once.
    fn sending(&mut self) -> Option<bool> {
        if self.duplex != Duplex::Unknown || !self.rts {
            return None;
        }
        self.through += 1;
        (self.through > THROUGH).then(|| {
            self.duplex = Duplex::Full;
            true
        })
    }
}
const SNRM: u8 = 0x83;
const SNRME: u8 = sdlc::SNRME;
const DISC: u8 = 0x43;

/// How long the machine's poll waits for the LAN station's answer before it goes unanswered
/// (the machine asks again).
const WAIT: Duration = Duration::from_millis(400);

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// A format 3 identification's link section, as the other medium has it: `balanced` says the
/// station takes the asynchronous balanced mode (a LAN's), else that it does not and, if it
/// left the roles open, that it is the secondary (the machine's line has one primary: itself).
fn rewritten(info: &[u8], balanced: bool) -> Vec<u8> {
    let mut out = info.to_vec();
    if out.len() > 19 && out[0] >> 4 == 3 && out[18] >= 2 {
        if balanced {
            out[19] |= 0x40;
        } else {
            out[19] &= !0x40;
            if out[19] & 0x30 == 0x30 {
                out[19] &= !0x30;
            }
            // the frames the station takes unacknowledged (byte 27, MAXIN): the converter's own
            // station, which takes any number -- 127, the most the field holds.  A machine whose
            // line is set modulo 128 sets extended mode (SNRME) only for a station that takes
            // more than 7 (MEASURED on V1R1: MODULUS(128), MAXOUT(28), the LAN station's 7: SNRM)
            if out[18] >= 10 && out.len() > 27 {
                out[27] = out[27] & 0x80 | 0x7F;
            }
        }
    }
    out
}

/// `info` (an identification for the machine, [`rewritten`]) with the frames its station takes
/// unacknowledged no more than 7 when the machine's own identification `machine` says it takes
/// no more than 7 itself: a line set modulo 8 refuses a station that says it takes more
/// (MEASURED on CPF R8: byte 27 X'7F' -> "XID response with invalid data", X'07' contacted).
fn capped(mut info: Vec<u8>, machine: Option<&[u8]>) -> Vec<u8> {
    if machine.and_then(maxin).is_some_and(|m| m <= 7) && maxin(&info).is_some_and(|m| m > 7) {
        info[27] = info[27] & 0x80 | 7;
    }
    info
}

/// The frames the sender of a format 3 identification takes unacknowledged (byte 27, MAXIN),
/// when its link section says.
fn maxin(info: &[u8]) -> Option<usize> {
    (info.first().is_some_and(|b| b >> 4 == 3) && info.get(18).is_some_and(|&l| l >= 10))
        .then(|| info.get(27).map(|&m| usize::from(m & 0x7F)))
        .flatten()
}

/// An identification from the LAN as the machine has it from a primary: not balanced, and the
/// primary's role.
fn as_primary(info: &[u8]) -> Vec<u8> {
    let mut out = rewritten(info, false);
    if out.len() > 19 && out[0] >> 4 == 3 && out[18] >= 2 {
        out[19] = out[19] & !0x30 | 0x10;
    }
    out
}

/// How long a machine's line, its DTR up, may say nothing before it is taken for a secondary's
/// and asked for its identification: a primary's speaks within a tenth of a second (MEASURED
/// on V1R1: XID 0.11 s after DTR).
const QUIET: Duration = Duration::from_millis(1500);
/// How often a silent machine is asked again.
const PROBE: Duration = Duration::from_secs(3);
/// How often a primary converter whose machine has answered asks it again until the mode is
/// set: a machine left waiting after an exchange of identification gives its line up within
/// about 1.5 s (MEASURED on V1R1: DTR dropped, the line "failed", recovery pending).
const KEEP: Duration = Duration::from_millis(1000);
/// How long a primary converter whose machine has answered waits between asking the LAN
/// station itself, while no LAN station has identified itself.
const BOOT: Duration = Duration::from_secs(1);
/// How long the machine's last identification may answer the LAN station for it after the
/// machine was last heard: a line that has stopped polling (its controller failed after a DISC,
/// MEASURED on V1R1: DTR stays up, polls stop) is not there to be identified for.
const STALE: Duration = Duration::from_secs(3);

/// The machine's identification as the LAN has it: balanced, and a role the machine left open
/// made the fixed one its end of the line is (the primary's when the converter is the
/// secondary), so that a negotiable station there takes the complement.
fn toward_lan(info: &[u8], role: Role) -> Vec<u8> {
    let id = rewritten(info, true);
    match machine_role(role) {
        Some(fixed) if xid::role(&id) == Some(xid::NEGOTIABLE) => xid::with_role(&id, fixed),
        _ => id,
    }
}

/// The machine's end of the line, as an identification's role: the other end from the
/// converter's.
fn machine_role(role: Role) -> Option<u8> {
    match role {
        Role::Auto => None,
        Role::Secondary => Some(xid::PRIMARY),
        Role::Primary => Some(xid::SECONDARY),
    }
}

fn role_named(role: u8) -> &'static str {
    match role {
        xid::PRIMARY => "primary",
        xid::SECONDARY => "secondary",
        xid::NEGOTIABLE => "negotiable",
        _ => "reserved",
    }
}

/// One link's counts, each way.
#[derive(Default)]
struct Counts {
    i_in: u64,
    i_out: u64,
    bytes_in: u64,
    bytes_out: u64,
    rej_in: u64,
    rej_out: u64,
    rnr_in: u64,
    rnr_out: u64,
    frmr_in: u64,
    frmr_out: u64,
    dm_in: u64,
    dm_out: u64,
}

impl Counts {
    /// A frame's control field (SDLC, modulo 128 if `extended`) or an LLC unit's kind, `inward`
    /// from the far side.
    fn sdlc(&mut self, frame: &[u8], inward: bool, extended: bool) {
        let Some(f) = sdlc::fields(frame, extended) else {
            return;
        };
        if f.information() {
            self.info(f.info.len(), inward);
        } else if f.supervisory() {
            self.supervisory(f.control, inward);
        } else {
            self.unnumbered(f.control, inward);
        }
    }

    fn llc(&mut self, pdu: &[u8], inward: bool) {
        match llc2::unit(pdu).map(|u| (u.kind, u.info.len())) {
            Some((Kind::Information(..), n)) => self.info(n, inward),
            Some((Kind::Supervisory(c, ..), _)) => self.supervisory(c, inward),
            Some((Kind::Unnumbered(c, _), _)) => self.unnumbered(c, inward),
            None => {}
        }
    }

    fn info(&mut self, n: usize, inward: bool) {
        if inward {
            (self.i_in, self.bytes_in) = (self.i_in + 1, self.bytes_in + n as u64);
        } else {
            (self.i_out, self.bytes_out) = (self.i_out + 1, self.bytes_out + n as u64);
        }
    }

    fn supervisory(&mut self, c: u8, inward: bool) {
        let n = match (c, inward) {
            (0x05, true) => &mut self.rnr_in,
            (0x05, false) => &mut self.rnr_out,
            (0x09, true) => &mut self.rej_in,
            (0x09, false) => &mut self.rej_out,
            _ => return,
        };
        *n += 1;
    }

    fn unnumbered(&mut self, c: u8, inward: bool) {
        let n = match (c, inward) {
            (0x87, true) => &mut self.frmr_in,
            (0x87, false) => &mut self.frmr_out,
            (0x0F, true) => &mut self.dm_in,
            (0x0F, false) => &mut self.dm_out,
            _ => return,
        };
        *n += 1;
    }
}

/// A response time measured again and again: the last 200 of it, in milliseconds.
#[derive(Default)]
struct Timing {
    samples: VecDeque<f64>,
}

impl Timing {
    fn add(&mut self, since: Instant) {
        self.samples
            .push_back(since.elapsed().as_secs_f64() * 1000.0);
        if self.samples.len() > 200 {
            self.samples.pop_front();
        }
    }

    fn last(&self) -> Option<f64> {
        self.samples.back().copied()
    }

    fn shown(&self, what: &str) -> String {
        let Some(&last) = self.samples.back() else {
            return format!("{what:<40}--");
        };
        let n = self.samples.len() as f64;
        let avg = self.samples.iter().sum::<f64>() / n;
        let min = self.samples.iter().copied().fold(f64::MAX, f64::min);
        let max = self.samples.iter().copied().fold(0.0, f64::max);
        format!(
            "{what:<40}{last:>8.1}{avg:>8.1}{min:>8.1}{max:>8.1}{:>6}",
            self.samples.len()
        )
    }
}

/// The times measured, and what they wait on.
#[derive(Default)]
struct Timings {
    /// The machine's polls: from one to the next.
    poll_gap: Timing,
    last_poll: Option<Instant>,
    /// The machine's identification and SNRM, from the line to the LAN station and back.
    xid: Timing,
    snrm: Timing,
    /// Information given the machine, to its acknowledgement (N(R) past it): modulo 8.
    b10_ack: Timing,
    line_out: VecDeque<(u8, Instant)>,
    /// Information sent on the LAN, to its acknowledgement: modulo 128.
    lan_ack: Timing,
    lan_out: VecDeque<(u8, Instant)>,
    /// This station's polls on the LAN (T1's and the inactivity timer's), to the final answer.
    lan_poll: Timing,
    polled: Option<Instant>,
    lan_polls: u64,
    /// A request with PI, to the pacing message from the other side of its session: the LAN
    /// station's turnaround (the machine asked) and the machine's.
    pacing_station: Timing,
    pacing_b10: Timing,
    asked: HashMap<(bool, (u8, u8)), Instant>,
    /// BIND to its positive response.
    bind: Timing,
    binds: HashMap<(u8, u8), Instant>,
}

/// Acknowledged up to `nr`: the sends before it measured and taken off.
fn acknowledged(out: &mut VecDeque<(u8, Instant)>, nr: u8, timing: &mut Timing) {
    if !out.iter().any(|&(ns, _)| ns == nr) && !out.is_empty() {
        // nr past all of them
        for (_, t) in out.drain(..) {
            timing.add(t);
        }
        return;
    }
    while out.front().is_some_and(|&(ns, _)| ns != nr) {
        let (_, t) = out.pop_front().unwrap();
        timing.add(t);
    }
}

/// What the status screen shows, kept as the converter goes.
struct Status {
    file: Option<String>,
    started: SystemTime,
    /// The host's offset from UTC, for the times shown.
    offset: i64,
    line_since: Option<SystemTime>,
    mode_since: Option<SystemTime>,
    last_xid: Option<SystemTime>,
    last_snrm: Option<SystemTime>,
    lan_heard: Option<Instant>,
    line: Counts,
    lan: Counts,
    polls: u64,
    polls_then: u64,
    poll_rate: u64,
    /// I-frames sent again on the LAN: their N(S) behind the next one.
    again: u64,
    next_ns: Option<u8>,
    /// Bytes of information each way in the second under way, and the last minute's seconds.
    to_lan_now: u64,
    to_line_now: u64,
    to_lan: VecDeque<u64>,
    to_line: VecDeque<u64>,
    /// A chain of data under way each way: its bytes so far.
    chain_to_lan: Option<u64>,
    chain_to_line: Option<u64>,
    events: VecDeque<(SystemTime, String)>,
    written: Instant,
    times: Timings,
    /// The link held down from the panel.
    held: bool,
    /// The leads the machine holds up (its DTR and RTS), as its line last said, and how often
    /// it has raised RTS (once a transmission, on a half-duplex line).
    b10_leads: Option<Signals>,
    /// The carrier given the machine: what its line has shown itself to be.
    carrier: Duplex,
    rts_raised: u64,
    /// With `--role auto`: what the converter has made of the machine's line.
    role: String,
    /// The line's place on the summary board, and what the board says of it beside the state.
    place: Option<board::Place>,
    name: String,
    machine: String,
    partner: String,
}

impl Status {
    fn new(file: Option<String>) -> Status {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let offset = solstice_host::time::local_offset(now);
        Status {
            file,
            started: SystemTime::now(),
            offset,
            line_since: None,
            mode_since: None,
            last_xid: None,
            last_snrm: None,
            lan_heard: None,
            line: Counts::default(),
            lan: Counts::default(),
            polls: 0,
            polls_then: 0,
            poll_rate: 0,
            again: 0,
            next_ns: None,
            to_lan_now: 0,
            to_line_now: 0,
            to_lan: VecDeque::new(),
            to_line: VecDeque::new(),
            chain_to_lan: None,
            chain_to_line: None,
            events: VecDeque::new(),
            written: Instant::now(),
            times: Timings::default(),
            held: false,
            b10_leads: None,
            carrier: Duplex::Unknown,
            rts_raised: 0,
            role: String::new(),
            place: None,
            name: String::new(),
            machine: String::new(),
            partner: String::new(),
        }
    }

    fn clock(&self, t: SystemTime) -> String {
        let s = t
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64)
            + self.offset;
        let s = s.rem_euclid(86_400);
        format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }

    fn event(&mut self, what: String) {
        self.events.push_front((SystemTime::now(), what));
        self.events.truncate(12);
    }

    /// Information carried, `to_lan` from the machine or to it: its SNA unit labelled, its chain
    /// followed.
    fn carried(&mut self, info: &[u8], to_lan: bool) {
        if to_lan {
            self.to_lan_now += info.len() as u64;
        } else {
            self.to_line_now += info.len() as u64;
        }
        let chain = if to_lan {
            &mut self.chain_to_lan
        } else {
            &mut self.chain_to_line
        };
        let mut ended = None;
        if let Some((begins, ends, n)) = sna::chain(info) {
            if begins {
                *chain = Some(0);
            }
            if let Some(c) = chain.as_mut() {
                *c += n as u64;
            }
            if ends {
                ended = chain.take().filter(|&c| c > n as u64);
            }
        }
        if let Some(h) = sna::header(info) {
            let t = &mut self.times;
            if h.pi_request {
                t.asked
                    .entry((to_lan, h.session))
                    .or_insert_with(Instant::now);
            }
            if h.ipm {
                // the pacing message answers what the other side of the session asked
                if let Some(at) = t.asked.remove(&(!to_lan, h.session)) {
                    if to_lan {
                        t.pacing_b10.add(at)
                    } else {
                        t.pacing_station.add(at)
                    }
                }
            }
            if h.bind {
                t.binds.insert(h.session, Instant::now());
            }
            if h.bind_response {
                if let Some(at) = t.binds.remove(&h.session) {
                    t.bind.add(at);
                }
            }
        }
        let (label, notable) = sna::label(info);
        let way = if to_lan { "machine → LAN" } else { "LAN → machine" };
        if notable {
            self.event(format!("{way}  {label}"));
        }
        if let Some(c) = ended {
            self.event(format!("{way}  a chain of {c} B of data ended"));
        }
    }

    /// An I-frame put on the LAN: one sent again counted.
    fn lan_sent(&mut self, pdu: &[u8]) {
        let Some(u) = llc2::unit(pdu) else { return };
        match u.kind {
            Kind::Information(ns, ..) => {
                if self.next_ns.is_some_and(|n| n != ns) {
                    self.again += 1;
                }
                self.next_ns = Some((ns + 1) & 0x7F);
                if !self.times.lan_out.iter().any(|&(n, _)| n == ns) {
                    self.times.lan_out.push_back((ns, Instant::now()));
                }
            }
            Kind::Supervisory(_, _, true) if !u.response => {
                self.times.lan_polls += 1;
                self.times.polled.get_or_insert_with(Instant::now);
            }
            _ => {}
        }
    }

    /// A unit from the LAN station: what it acknowledges and answers measured.
    fn lan_heard(&mut self, pdu: &[u8]) {
        let Some(u) = llc2::unit(pdu) else { return };
        let t = &mut self.times;
        match u.kind {
            Kind::Information(_, nr, f) | Kind::Supervisory(_, nr, f) => {
                acknowledged(&mut t.lan_out, nr, &mut t.lan_ack);
                if f && u.response {
                    if let Some(at) = t.polled.take() {
                        t.lan_poll.add(at);
                    }
                }
            }
            Kind::Unnumbered(..) => {}
        }
    }

    /// A frame from the machine: its poll timed, what it acknowledges measured.
    fn line_heard(&mut self, frame: &[u8], extended: bool) {
        let Some(f) = sdlc::fields(frame, extended) else {
            return;
        };
        let t = &mut self.times;
        if f.pf {
            if let Some(at) = t.last_poll.replace(Instant::now()) {
                t.poll_gap.add(at);
            }
        }
        if !f.unnumbered() {
            acknowledged(&mut t.line_out, f.nr, &mut t.b10_ack);
        }
    }

    /// A frame given the machine: its information waits for the acknowledgement.
    fn line_sent(&mut self, frame: &[u8], extended: bool) {
        let Some(f) = sdlc::fields(frame, extended) else {
            return;
        };
        if f.information() {
            let ns = f.ns;
            if !self.times.line_out.iter().any(|&(n, _)| n == ns) {
                self.times.line_out.push_back((ns, Instant::now()));
            }
        }
    }

    /// Once a second: the rates moved on and the screen written.
    fn tick(&mut self, station: &Station, primary: Option<&Primary>, link: &Link, line_up: bool) {
        if self.written.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.written = Instant::now();
        self.poll_rate = self.polls - self.polls_then;
        self.polls_then = self.polls;
        for (q, now) in [
            (&mut self.to_lan, &mut self.to_lan_now),
            (&mut self.to_line, &mut self.to_line_now),
        ] {
            q.push_back(std::mem::take(now));
            if q.len() > 60 {
                q.pop_front();
            }
        }
        if let Some(place) = &self.place {
            place.post(self.summary(station, primary, link));
        }
        let Some(file) = self.file.clone() else {
            return;
        };
        let screen = self.screen(station, primary, link, line_up);
        let tmp = format!("{file}.new");
        if std::fs::write(&tmp, screen).is_ok() {
            let _ = std::fs::rename(&tmp, &file);
        }
    }

    fn screen(
        &self,
        station: &Station,
        primary: Option<&Primary>,
        link: &Link,
        line_up: bool,
    ) -> String {
        let now = SystemTime::now();
        let up = now.duration_since(self.started).map_or(0, |d| d.as_secs());
        let since = |t: Option<SystemTime>| t.map_or("--".to_string(), |t| self.clock(t));
        let kb = |b: u64| {
            if b >= 10_240 {
                format!("{} KB", b / 1024)
            } else {
                format!("{b} B")
            }
        };
        let mut left = vec![
            format!(
                "line     {}, {}",
                self.line_carried(),
                if line_up {
                    format!("connected since {}", since(self.line_since))
                } else {
                    "nobody connected".into()
                }
            ),
            match primary {
                None => format!(
                    "station  {:02x}  {}{}",
                    station.address,
                    if station.connected {
                        "normal response mode"
                    } else {
                        "disconnected"
                    },
                    self.role
                ),
                Some(p) => format!(
                    "primary to {:02x}  {}{}",
                    p.address,
                    if p.connected {
                        "normal response mode"
                    } else {
                        "disconnected"
                    },
                    self.role
                ),
            },
            format!(
                "polls    {}/s   last XID {}  SNRM {}",
                self.poll_rate,
                since(self.last_xid),
                since(self.last_snrm)
            ),
            format!(
                "waiting for a poll: {} I-frames",
                primary.map_or(station.outstanding(), Primary::outstanding)
            ),
            self.leads(),
            format!("RTS raised {} times", self.rts_raised),
            format!(
                "I-frames  from machine {:>7}  ({})",
                self.line.i_in,
                kb(self.line.bytes_in)
            ),
            format!(
                "          to machine   {:>7}  ({})",
                self.line.i_out,
                kb(self.line.bytes_out)
            ),
            format!(
                "errors   REJ {}/{}  FRMR {}/{}  RNR {}/{}",
                self.line.rej_in,
                self.line.rej_out,
                self.line.frmr_in,
                self.line.frmr_out,
                self.line.rnr_in,
                self.line.rnr_out
            ),
        ];
        let heard = self.lan_heard.map_or("never".to_string(), |t| {
            format!("{:.1} s ago", t.elapsed().as_secs_f64())
        });
        let mut right = vec![
            format!(
                "link     {}",
                if self.held {
                    "HELD DOWN from the panel".to_string()
                } else if link.up {
                    format!("UP since {}", since(self.mode_since))
                } else {
                    "DOWN".into()
                }
            ),
            format!(
                "window   {} of {} unacknowledged",
                link.outstanding(),
                link.window
            ),
            format!("sent again {}   last heard {heard}", self.again),
            format!(
                "polls sent {}{}   T1 {} s  N2 {}  Ti {} s",
                self.times.lan_polls,
                match link.asking() {
                    (true, n) => format!(" (one out, asked {n} again)"),
                    _ => String::new(),
                },
                Link::T1 / 1_000_000_000,
                Link::N2,
                link.inactivity / 1_000_000_000
            ),
            String::new(),
            String::new(),
            format!(
                "I-frames  to LAN   {:>7}  ({})",
                self.lan.i_out,
                kb(self.lan.bytes_out)
            ),
            format!(
                "          from LAN {:>7}  ({})",
                self.lan.i_in,
                kb(self.lan.bytes_in)
            ),
            format!(
                "errors   REJ {}/{}  FRMR {}/{}  RNR {}/{}  DM {}/{}",
                self.lan.rej_in,
                self.lan.rej_out,
                self.lan.frmr_in,
                self.lan.frmr_out,
                self.lan.rnr_in,
                self.lan.rnr_out,
                self.lan.dm_in,
                self.lan.dm_out
            ),
        ];
        left.resize(right.len().max(left.len()), String::new());
        right.resize(left.len(), String::new());
        let rule = "─".repeat(104);
        let mut s = format!(
            " SDLC ⇄ 802.2 converter{:>58}up {:02}:{:02}:{:02}   {}\n",
            "",
            up / 3600,
            up / 60 % 60,
            up % 60,
            self.clock(now)
        );
        s += &format!(
            " {:─^50}┬{:─^53}\n",
            format!(" LINE (SDLC, {}) ", self.line_carried()),
            " LAN (802.2 LLC2, SAP 04) "
        );
        for (l, r) in left.iter().zip(&right) {
            s += &format!("  {l:<49}│ {r}\n");
        }
        s += &format!("  (errors: from/to)\n {rule}\n");
        let spark = |q: &VecDeque<u64>| {
            let top = q.iter().copied().max().unwrap_or(0).max(1);
            let bars = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
            let mut s: String = q
                .iter()
                .map(|&v| {
                    if v == 0 {
                        '·'
                    } else {
                        bars[((v * 7) / top) as usize]
                    }
                })
                .collect();
            s = format!("{s:·>60}");
            let last = q.back().copied().unwrap_or(0);
            format!("{s}  {:.1} KB/s", last as f64 / 1024.0)
        };
        s += &format!("  machine → LAN  {}\n", spark(&self.to_lan));
        s += &format!("  LAN → machine  {}\n", spark(&self.to_line));
        let chain = |c: Option<u64>| c.map_or("none".to_string(), |c| format!("{} so far", kb(c)));
        s += &format!(
            "  chains under way:  machine → LAN {}   LAN → machine {}\n {rule}\n",
            chain(self.chain_to_lan),
            chain(self.chain_to_line)
        );
        let t = &self.times;
        s += "  response times, ms                          last     avg     min     max     n\n";
        for line in [
            t.poll_gap.shown("SDLC  the machine's poll to its next"),
            t.b10_ack.shown("SDLC  I-frame to the machine's ack"),
            t.xid.shown("SDLC  XID, through the LAN and back"),
            t.snrm.shown("SDLC  SNRM to UA (SABME round trip)"),
            t.lan_ack.shown("LLC2  I-frame to the station's ack"),
            t.lan_poll.shown("LLC2  our poll to the station's final"),
            t.pacing_station.shown("SNA   station's pacing (PI to IPM)"),
            t.pacing_b10.shown("SNA   machine's pacing (PI to IPM)"),
            t.bind.shown("SNA   BIND to +RSP(BIND)"),
        ] {
            s += &format!("  {line}\n");
        }
        s += &format!(" {rule}\n");
        for (t, e) in &self.events {
            let e: String = e.chars().take(92).collect();
            s += &format!("  {}  {e}\n", self.clock(*t));
        }
        s
    }

    /// The line as the summary board shows it ([`board::Summary`]).
    fn summary(&self, station: &Station, primary: Option<&Primary>, link: &Link) -> board::Summary {
        let mut errors = Vec::new();
        for (side, c, dm) in [("SDLC", &self.line, false), ("LLC2", &self.lan, true)] {
            let mut counters = vec![
                ("REJ", c.rej_in, c.rej_out),
                ("FRMR", c.frmr_in, c.frmr_out),
                ("RNR", c.rnr_in, c.rnr_out),
            ];
            if dm {
                counters.push(("DM", c.dm_in, c.dm_out));
            }
            for (n, i, o) in counters {
                if i + o > 0 {
                    errors.push((format!("{side} {n}"), i, o));
                }
            }
        }
        board::Summary {
            name: self.name.clone(),
            machine: self.machine.clone(),
            station: primary.map_or(station.address, |p| p.address),
            partner: self.partner.clone(),
            link: if self.held {
                board::Link::Held
            } else if link.up {
                board::Link::Up(self.mode_since.unwrap_or(self.started))
            } else {
                board::Link::Down
            },
            nrm: primary.map_or(station.connected, |p| p.connected),
            polls_per_s: self.poll_rate,
            last_xid: self.last_xid,
            last_snrm: self.last_snrm,
            from_machine: (self.line.i_in, self.line.bytes_in),
            to_machine: (self.line.i_out, self.line.bytes_out),
            rate_from_machine: self.to_lan.iter().copied().collect(),
            rate_to_machine: self.to_line.iter().copied().collect(),
            errors,
            ack_ms: self.times.b10_ack.last(),
            bind_ms: self.times.bind.last(),
            events: self.events.iter().cloned().collect(),
        }
    }

    /// How the machine's line is carried, as its `machine` spells it: over UDP between two
    /// processes, or in this process (a machine's own run).
    fn line_carried(&self) -> &'static str {
        if self.machine.starts_with("udp") {
            "UDP"
        } else {
            "in this run"
        }
    }

    /// The cable's leads as the machine has them: what it holds up, and what its modem shows it
    /// (data set ready following its DTR, clear to send following its RTS, the carrier held or
    /// switched as its line shows itself -- [`Carrier`]).
    fn leads(&self) -> String {
        let o = |b: bool| if b { '●' } else { '○' };
        match self.b10_leads {
            None => "leads    --".into(),
            Some(l) => format!(
                "leads    → DTR {} RTS {}   ← DSR {} CTS {} DCD {}",
                o(l.dtr),
                o(l.rts),
                o(l.dtr),
                o(l.rts),
                match self.carrier {
                    Duplex::Full => "held (full duplex)",
                    Duplex::Half => "while sending (half duplex)",
                    Duplex::Unknown => "while sending",
                }
            ),
        }
    }

    /// The link held down, or let up: what to send at once.
    fn hold(
        &mut self,
        held: bool,
        link: &mut Link,
        station: &mut Station,
        primary: Option<&mut Primary>,
    ) -> Vec<Vec<u8>> {
        if self.held == held {
            return Vec::new();
        }
        self.held = held;
        let mut out = Vec::new();
        if held {
            self.event(
                "the link is held down from the panel: DISC to the station, DM to the machine's polls"
                    .into(),
            );
            // DISC even with no link up: a station (or a circuit) that is part way there is
            // ended too
            out.push(link.disconnect());
            station.connected = false;
            if let Some(p) = primary {
                p.disconnect();
            }
        } else {
            self.event("the link is let up from the panel: the machine's next XID goes through".into());
        }
        out
    }
}

/// Runs one machine line until its machine's connection ends for good.
/// I-frames for the machine waiting for its poll beyond which the LAN station is told it is busy
/// (RNR).  The backlog belongs here, before the line, the slowest stretch: an expedited unit (a
/// pacing response) goes ahead of it ([`sdlc::ahead`]), where held further back -- behind a busy
/// link or a withheld DLSw grant -- it would wait for the backlog to drain.  SNA's own pacing
/// bounds what comes; this is the safety valve.
const LINE_BEHIND: usize = 256;

/// The machine's line as `machine` spells it: `udp ADDRESS:PORT [PEER:PORT]` or `udp fd:N
/// [PEER:PORT]` (a UDP socket this process was started with, as descriptor N: a parent in the
/// machine's network namespace bound it); the two ends peers, without a peer whoever sends first.
pub fn machine_line(spec: &str) -> Result<Datagrams, String> {
    let words: Vec<&str> = spec.split_whitespace().collect();
    let addr = |a: &str| {
        a.parse::<std::net::SocketAddr>()
            .map_err(|_| format!("{a}: not ADDRESS:PORT"))
    };
    match words.as_slice() {
        ["udp", a, rest @ ..] if rest.len() <= 1 => {
            let peer = rest.first().map(|p| addr(p)).transpose()?;
            match a.strip_prefix("fd:") {
                Some(n) => {
                    let fd = n.parse().map_err(|_| format!("{a}: fd:N"))?;
                    Datagrams::inherited(fd, peer).map_err(|e| format!("udp {a}: {e}"))
                }
                None => Datagrams::bind(addr(a)?, peer).map_err(|e| format!("udp {a}: {e}")),
            }
        }
        _ => Err("udp ADDRESS:PORT [PEER:PORT] or udp fd:N [PEER:PORT]".into()),
    }
}

/// One line's converter, on the machine's wire (opened by the caller: [`machine_line`], or a
/// multipoint line's share) and the LAN's port.
pub fn run(
    cfg: LineConfig,
    mut port: Box<dyn EthernetPort>,
    mut line: Box<dyn Line>,
    place: Option<board::Place>,
    primary_now: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) {
    let LineConfig {
        name,
        machine: where_,
        station: address,
        lan,
        own,
        other,
        role: role_arg,
        status: status_file,
        commands: commands_file,
    } = cfg;
    let mut commands_read = 0usize;
    let start = Instant::now();
    let tag = tag(&name);
    let say = |what: String| {
        crate::ctx::say(&format!("{:>9.3} {tag}{what}", start.elapsed().as_secs_f64()))
    };
    let mut role = role_arg;
    // the converter has taken the other end once, after a role clash: it does not again
    let mut flipped = false;
    // with a set role: the machine's line's own role, from its last identification as it gave
    // it (before the set role was put on it for the LAN), and the role clashes met since the
    // line came up
    let mut own_line: Option<u8> = None;
    let mut clashes = 0u32;
    let described = match role {
        Role::Auto => "station (its end found from the machine)",
        Role::Secondary => "station",
        Role::Primary => "the primary, to station",
    };
    say(format!(
        "the line: {described} {address:02x} on {where_}; the LAN: {} on {}, to {}",
        wire::written(&own),
        port.describe(),
        wire::written(&other)
    ));
    let mut status = Status::new(status_file);
    status.place = place;
    status.name = name.clone().unwrap_or_else(|| "line".into());
    status.machine = where_.clone();
    status.partner = match &lan {
        Lan::Snusnu { target, .. } => target.to_string(),
        Lan::Tap(_) | Lan::Dlsw => wire::written(&other),
    };
    let mut station = Station::new(address, Vec::new());
    // the primary of the machine's line, if the converter is
    let mut primary = (role == Role::Primary).then(|| Primary::new(address));
    // auto: what the converter has made of the machine's line: Some(true) its secondary's role
    // (the converter the primary), Some(false) a primary's
    let mut decided: Option<bool> = None;
    // auto: the converter made its negotiating machine the secondary (an XID of the machine's
    // own after that does not make the converter the secondary again)
    let mut steered = false;
    // the machine has identified itself since its line connected; when, as the primary's answer
    let mut machine_heard = false;
    let mut machine_known: Option<Instant> = None;
    // the next time a silent machine is asked; the converter's own identification to the LAN
    // station (a primary converter's, its machine having answered and no LAN station having
    // asked), and that the link's mode is to be set when the machine has the answer
    let mut probe_at = Instant::now() + PROBE;
    let mut lan_heard = false;
    let mut started: Option<Instant> = None;
    let mut start_link = false;
    // since when the machine's DTR is up; what the machine is given when asked again (the LAN
    // station's identification, as the primary's, or nothing), and when
    let mut dtr_since: Option<Instant> = None;
    let mut for_machine: Vec<u8> = Vec::new();
    let mut keep_at: Option<Instant> = None;
    // the LAN station's identification waiting for the machine's (as primary): its poll bit
    let mut lan_asked: Option<bool> = None;
    // the LAN station's last identification of its own (a command's), and when it came: it
    // answers a poll of the machine's that crossed it
    let mut lan_said: Option<(Vec<u8>, Instant)> = None;
    let mut link = Link::new(SNA_SAP, SNA_SAP);
    let mut reader = Reader::default();
    let mut carrier = Carrier::new();
    let mut connected = false;
    // a poll of the machine's waiting for the LAN station: an identification's, a SNRM's
    let mut identifying: Option<Instant> = None;
    let mut setting: Option<(Instant, Vec<u8>)> = None;
    // the machine's identification last heard, as the LAN hears it
    let mut machines: Option<Vec<u8>> = None;
    // when the machine last sent a frame
    let mut machine_at: Option<Instant> = None;
    let (mut polls, mut told) = (0u64, Instant::now());
    while !crate::ctx::stopped() {
        let now = start.elapsed().as_nanos() as u64;
        let mut to_lan: Vec<Vec<u8>> = Vec::new();
        let mut to_line: Vec<Vec<u8>> = Vec::new();
        // the panel's commands: the lines added to the file since last looked at
        if let Some(text) = commands_file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
        {
            if text.len() < commands_read {
                commands_read = 0;
            }
            for command in text[commands_read..].lines() {
                match command.trim() {
                    "stop" => {
                        to_lan.extend(status.hold(true, &mut link, &mut station, primary.as_mut()));
                        (identifying, setting) = (None, None);
                    }
                    "start" => {
                        to_lan.extend(status.hold(false, &mut link, &mut station, primary.as_mut()))
                    }
                    "" => {}
                    other => say(format!("not a command: {other} (stop, start)")),
                }
                say(format!("> {}", command.trim()));
            }
            commands_read = text.len();
        }
        // the line
        let mut bytes = Vec::new();
        let is = line.read(&mut bytes);
        if is != connected {
            connected = is;
            say(if connected {
                "the line is connected".into()
            } else {
                "the line is gone".into()
            });
            status.event(if connected {
                "the line is connected".into()
            } else {
                "the line is gone".into()
            });
            status.line_since = connected.then(SystemTime::now);
            status.b10_leads = None;
            status.times.line_out.clear();
            reader = Reader::default();
            station = Station::new(address, Vec::new());
            (role, flipped, decided, steered) = (role_arg, false, None, false);
            (own_line, clashes) = (None, 0);
            primary = (role == Role::Primary).then(|| Primary::new(address));
            (identifying, setting, lan_asked) = (None, None, None);
            (machine_heard, machine_known, lan_heard, started, start_link) =
                (false, None, false, None, false);
            (dtr_since, for_machine, keep_at, machine_at) = (None, Vec::new(), None, None);
            probe_at = Instant::now() + PROBE;
            status.role = if role_arg == Role::Auto {
                "  (auto: listening)".into()
            } else {
                String::new()
            };
            (carrier, status.carrier) = (Carrier::new(), Duplex::Unknown);
            if connected {
                line.write_state(&Record::Signals(our_leads(false)).bytes());
            } else if link.up {
                to_lan.push(link.disconnect());
            }
        }
        reader.feed(&bytes);
        while let Some(record) = reader.record() {
            let f = match record {
                Record::Frame(f) | Record::Followed(f) => f,
                Record::Signals(l) => {
                    if l.rts && !status.b10_leads.is_some_and(|b| b.rts) {
                        status.rts_raised += 1;
                    }
                    if status.b10_leads.map(|b| b.dtr) != Some(l.dtr) {
                        say(format!(
                            "the machine {} DTR",
                            if l.dtr { "raises" } else { "drops" }
                        ));
                        status.event(format!(
                            "the machine {} DTR",
                            if l.dtr { "raises" } else { "drops" }
                        ));
                        // the machine's line varied on (again): what it is found again; varied off or
                        // given up: nothing asked of it
                        dtr_since = l.dtr.then(Instant::now);
                        if !l.dtr {
                            // the machine's line gone: nothing is said for it, to it or to the LAN,
                            // and the LAN station's link is ended (no one is behind it; a far end
                            // left in the mode would not identify itself again)
                            (machine_known, keep_at, start_link) = (None, None, false);
                            if link.up {
                                say("the machine's line is gone: the LAN link is ended (DISC)"
                                    .into());
                                to_lan.push(link.disconnect());
                            }
                        }
                        if l.dtr {
                            if role == Role::Auto {
                                status.role = "  (auto: listening)".into();
                                (decided, primary, steered) = (None, None, false);
                            } else {
                                primary = (role == Role::Primary).then(|| Primary::new(address));
                            }
                            (lan_asked, start_link, machine_heard, machine_known) =
                                (None, false, false, None);
                            (for_machine, keep_at) = (Vec::new(), None);
                            probe_at = Instant::now() + QUIET;
                        }
                    }
                    status.b10_leads = Some(l);
                    if let Some(up) = carrier.leads(l) {
                        line.write_state(&Record::Signals(our_leads(up)).bytes());
                    }
                    status.carrier = carrier.duplex;
                    continue;
                }
            };
            let [a, c, info @ ..] = &f[..] else { continue };
            if *a != address && *a != sdlc::ALL_STATIONS {
                continue;
            }
            // the converter the secondary: the frame read in the mode the machine set
            let ext = primary.is_none() && station.extended();
            status.line.sdlc(&f, true, ext);
            status.line_heard(&f, ext);
            machine_at = Some(Instant::now());
            // auto: a machine that speaks first is a primary, or may be one
            let speaks = matches!(c & !POLL, SNRM | SNRME)
                || (c & !POLL == XID
                    && !primary.as_ref().is_some_and(Primary::asking_identification));
            if role == Role::Auto && speaks && decided != Some(false) && !steered {
                say(format!("the machine speaks first ({}): its line is a primary's or negotiable; the converter the secondary", sdlc::describe(&f)));
                status
                    .event("auto: the machine speaks first; the converter is its secondary".into());
                status.role = "  (auto: the machine primary)".into();
                (decided, primary, lan_asked, start_link) = (Some(false), None, None, false);
            }
            if c & !POLL == XID {
                machine_heard = true;
            }
            // the converter the primary: the frame answers its command or poll
            if let Some(p) = primary.as_mut() {
                if c & 3 == 3 {
                    say(format!("line in  {}: {}", sdlc::describe(&f), hex(&f)));
                } else if c & 0x0F == 0x01 {
                    polls += 1;
                    status.polls += 1;
                } else if c & 1 == 1 {
                    say(format!("line in  {}", sdlc::describe(&f)));
                }
                p.frame(&f, now);
                while let Some(info) = p.taken.pop_front() {
                    status.carried(&info, true);
                    link.send_expedited(info);
                }
                continue;
            }
            match c & !POLL {
                XID | SNRM | SNRME if status.held => {}
                XID => {
                    say(format!("line in  {}: {}", sdlc::describe(&f), hex(&f)));
                    status.last_xid = Some(SystemTime::now());
                    // what it says it takes bounds the station's window in extended mode
                    station.identified = Some(info.to_vec());
                    own_line = xid::role(info).or(own_line);
                    let id = toward_lan(info, role);
                    // a LAN station that identified itself by a command has its answer; and the
                    // machine, whose poll crossed that command (its answer reached the machine
                    // after the machine had stopped waiting: a far end a round trip away), is
                    // answered at once by it rather than by a command the station will not send
                    // until its own retry
                    let crossed = match lan_asked.take() {
                        Some(poll) => {
                            to_lan.push(link.identify(true, poll, &id));
                            lan_said
                                .as_ref()
                                .filter(|(_, at)| at.elapsed() < STALE)
                                .map(|(info, _)| info.clone())
                        }
                        None => {
                            to_lan.push(link.identify(false, true, &id));
                            None
                        }
                    };
                    machines = Some(id);
                    identifying = Some(Instant::now());
                    if let Some(info) = crossed.filter(|_| primary.is_none()) {
                        say("the machine asks again after the LAN station's identification crossed its last: that identification answers it at once".into());
                        link.events.push_back(Event::Identification {
                            response: true,
                            poll: true,
                            info,
                        });
                    }
                }
                SNRM | SNRME if !link.up => {
                    say(format!("line in  {}", sdlc::describe(&f)));
                    if c & !POLL == SNRME {
                        status.event(
                            "the machine sets extended mode (SNRME): numbers modulo 128".into(),
                        );
                    }
                    status.last_snrm = Some(SystemTime::now());
                    to_lan.push(link.connect(now));
                    setting = Some((Instant::now(), f.clone()));
                }
                DISC => {
                    say(format!("line in  {}", sdlc::describe(&f)));
                    status.event("machine → LAN  DISC: the machine ends the link".into());
                    if link.up {
                        to_lan.push(link.disconnect());
                    }
                    link.events.clear();
                    to_line.extend(station.frame(&f));
                    // a machine that has ended the link is not there to be identified for until it
                    // identifies itself again: its last identification no longer answers the LAN
                    // (MEASURED: answered for STALE after the machine's DISC, it brought the far
                    // machine's line back up to a machine whose controller had been varied off)
                    (machines, machine_at) = (None, None);
                }
                _ => {
                    if c & 0x0F != 0x01 {
                        say(format!("line in  {}", sdlc::describe_in(&f, ext)));
                    } else {
                        polls += 1;
                        status.polls += 1;
                    }
                    let out = station.frame(&f);
                    let ext = station.extended();
                    for o in out
                        .iter()
                        .filter(|o| o.len() > 2 + usize::from(ext) || o[1] & 0x0F != 0x01)
                    {
                        say(format!("line out {}", sdlc::describe_in(o, ext)));
                    }
                    to_line.extend(out);
                    while let Some(info) = station.taken.pop_front() {
                        status.carried(&info, true);
                        link.send_expedited(info);
                    }
                }
            }
        }
        // the LAN
        while let Some(frame) = port.recv() {
            let Some((to, from, pdu)) = from_ethernet(&frame) else {
                continue;
            };
            let Some(u) = llc2::unit(pdu) else { continue };
            if from != other || !(to == own || to == [0xFF; 6]) {
                continue;
            }
            // another protocol's frames from the same station (an OS/400 Ethernet line set to
            // both standards sends its IP broadcasts as SNAP, SAP AA): not this link's
            if u.dsap != SNA_SAP && u.dsap != 0 {
                continue;
            }
            status.lan_heard = Some(Instant::now());
            status.lan.llc(pdu, true);
            status.lan_heard(pdu);
            // held down: the station's SABME is refused
            if status.held && u.dsap == SNA_SAP && !u.response && pdu[2] & !POLL == 0x6F {
                to_lan.push(vec![u.ssap, SNA_SAP | 1, 0x0F | (pdu[2] & POLL)]);
                continue;
            }
            if !matches!(u.kind, Kind::Supervisory(..)) {
                say(format!(
                    "LAN  in  {}{}",
                    llc2::describe(pdu),
                    if matches!(u.kind, Kind::Unnumbered(..)) && !u.info.is_empty() {
                        format!(": {}", hex(u.info))
                    } else {
                        String::new()
                    }
                ));
            }
            // to the null SAP: answered from it
            if u.dsap == 0 {
                if !u.response && matches!(u.kind, Kind::Unnumbered(..)) {
                    to_lan.push([&[u.ssap, 0x01, pdu[2]][..], u.info].concat());
                }
                continue;
            }
            to_lan.extend(link.unit(pdu, now));
        }
        to_lan.extend(link.tick(now));
        while let Some(event) = link.events.pop_front() {
            // an identification that ends the exchange (a negotiation error), or whose fixed role
            // is the machine's own: it does not go to the machine
            if let Event::Identification {
                response,
                poll,
                ref info,
            } = event
            {
                if let Some(e) = xid::negotiation_error(info) {
                    say(format!(
                        "the LAN station ends the exchange of identifications: XID negotiation error, {}",
                        e.described()
                    ));
                    status.event(format!(
                        "LAN → machine  XID negotiation error: {}",
                        e.described()
                    ));
                    (identifying, lan_asked, start_link) = (None, None, false);
                    continue;
                }
                // a fixed role (auto leaves the machines to settle theirs)
                if let Some((mine, far)) = machine_role(role).and_then(|mine| {
                    xid::role(info)
                        .filter(|&far| xid::clash(far, mine))
                        .map(|far| (mine, far))
                }) {
                    let error = xid::NegotiationError {
                        byte: xid::ROLE_BYTE as u16,
                        bit: xid::ROLE_BIT,
                        sense: Some(xid::ROLES_NOT_COMPATIBLE),
                    };
                    say(format!(
                        "the LAN station's role is {0}, fixed, and so is the machine's: they cannot share the link (XID negotiation error, {1})",
                        role_named(far),
                        error.described()
                    ));
                    status.event(format!(
                        "role clash: both ends {}; XID negotiation error to the LAN",
                        role_named(far)
                    ));
                    if let Some(id) = &machines {
                        to_lan.push(link.identify(
                            !response,
                            response || poll,
                            &xid::with_error(id, error),
                        ));
                    }
                    (identifying, lan_asked, start_link) = (None, None, false);
                    // the one change of end, only for a machine whose own line is negotiable (one
                    // set primary or secondary cannot take the other end): as SNA settles two
                    // negotiable stations, the higher node identification is the primary -- so
                    // of two primaries the lower gives way, of two secondaries the higher.  The
                    // far machine's line may be a fixed one that cannot give way: a clash met
                    // again after this one makes a negotiable machine give way all the same.
                    clashes += 1;
                    let (own_node, far_node) =
                        (machines.as_deref().and_then(xid::node), xid::node(info));
                    let by_node = match (own_node, far_node) {
                        (Some(m), Some(f)) if m != f => (mine == xid::PRIMARY) == (m < f),
                        _ => false,
                    };
                    let negotiable = own_line == Some(xid::NEGOTIABLE);
                    let gives_way = negotiable && (by_node || clashes > 1);
                    if !negotiable {
                        say(format!(
                            "the machine's own line is {}, fixed: it cannot take the other end; the far end must",
                            own_line.map_or("unknown", role_named)
                        ));
                    } else if flipped {
                        say("the converter has changed ends once already: the link is not activated; set this line's role".into());
                    } else if gives_way {
                        flipped = true;
                        role = role.other();
                        let now_machine = role_named(mine ^ 1);
                        say(format!(
                            "the machine's node {:08X} gives way to {:08X}: the machine is now the {now_machine}, the converter the {}",
                            own_node.unwrap_or(0),
                            far_node.unwrap_or(0),
                            role_named(mine)
                        ));
                        status.event(format!("role clash: the machine is now the {now_machine}"));
                        status.role = format!(
                            "  (changed after a role clash: the machine the {now_machine})"
                        );
                        // the machine's last identification answers the LAN in its new role
                        machines = machines.map(|id| xid::with_role(&id, mine ^ 1));
                        if link.up {
                            to_lan.push(link.disconnect());
                        }
                        primary = None;
                        (for_machine, keep_at, started) = (Vec::new(), None, None);
                        if role == Role::Primary {
                            // the machine, still negotiating, is given the far identification as
                            // the primary's, and asked again until the mode is set
                            let mut p = Primary::new(address);
                            for_machine = as_primary(info);
                            p.identify(for_machine.clone());
                            primary = Some(p);
                            (lan_heard, machine_heard) = (true, true);
                            machine_known.get_or_insert_with(Instant::now);
                            keep_at = Some(Instant::now() + KEEP);
                        }
                        probe_at = Instant::now() + QUIET;
                    } else {
                        say("the far machine's node gives way, not this one's: the converter keeps its end (and gives way if the clash comes again)".into());
                    }
                    continue;
                }
            }
            match event {
                // the converter the primary, having asked the LAN station itself: its answer goes
                // to the machine, and the link's mode is set when the machine has taken it
                Event::Identification {
                    response: true,
                    info,
                    ..
                } if primary.is_some() => {
                    if let (Some(p), Some(_), Some(_)) = (primary.as_mut(), started, dtr_since) {
                        say(
                            "the LAN station answers: its identification goes to the machine"
                                .into(),
                        );
                        for_machine = capped(as_primary(&info), machines.as_deref());
                        p.identify(for_machine.clone());
                        start_link = true;
                    }
                }
                // a LAN station that answers the machine's identification with an empty one and
                // then identifies itself by its own commands (an OS/400 LAN line does): the
                // machine's poll waits for that command, which answers it
                Event::Identification {
                    response: true,
                    ref info,
                    ..
                } if info.is_empty() && primary.is_none() && identifying.is_some() => {
                    say("the LAN station answers with an empty identification: the machine's poll waits for the station's own".into());
                    identifying = Some(Instant::now());
                }
                Event::Identification {
                    response: false,
                    poll,
                    info,
                } if primary.is_none()
                    && identifying.is_some()
                    && !info.is_empty()
                    && !status.held =>
                {
                    say("the LAN station identifies itself while the machine asks: its identification answers the machine, and the machine's next answers it".into());
                    lan_heard = true;
                    lan_asked = Some(poll);
                    lan_said = Some((info.clone(), Instant::now()));
                    link.events.push_front(Event::Identification {
                        response: true,
                        poll,
                        info,
                    });
                    continue;
                }
                Event::Identification {
                    response: true,
                    info,
                    ..
                } => {
                    if let Some(at) = identifying.take() {
                        status.times.xid.add(at);
                        // auto, the machine's line negotiable (11): if the far machine's is the
                        // primary's (01), or negotiable too and this converter's address the
                        // higher, the machine is made the secondary -- the far XID answers its
                        // own as the primary's -- and the converter becomes its primary
                        let mine = machines.as_deref().and_then(xid::role);
                        let far = xid::role(&info);
                        let steer = role == Role::Auto
                            && decided != Some(true)
                            && mine == Some(xid::NEGOTIABLE)
                            && match far {
                                Some(xid::PRIMARY) => true,
                                Some(xid::NEGOTIABLE) => own > other,
                                _ => false,
                            };
                        if steer {
                            say(format!("both lines may be the primary's (far role {}): the machine is made the secondary, the converter its primary", role_named(far.unwrap_or(0))));
                            status.event("auto: the machine is made the secondary; the converter is its primary".into());
                            status.role = "  (auto: the machine made the secondary)".into();
                            for_machine = capped(as_primary(&info), machines.as_deref());
                            to_line.push([&[address, XID | POLL][..], &for_machine].concat());
                            let mut p = Primary::new(address);
                            if link.up {
                                p.connect();
                            }
                            primary = Some(p);
                            (decided, steered, lan_heard, machine_heard) =
                                (Some(true), true, true, true);
                            machine_known.get_or_insert_with(Instant::now);
                            keep_at = Some(Instant::now() + KEEP);
                        } else {
                            if role == Role::Auto
                                && mine == Some(xid::PRIMARY)
                                && far == Some(xid::PRIMARY)
                            {
                                say("both lines are the primary's (role 01): they cannot be put together".into());
                            }
                            to_line.push(
                                [&[address, XID | POLL][..], &capped(rewritten(&info, false), machines.as_deref())]
                                    .concat(),
                            );
                        }
                    }
                }
                // auto: a LAN station that identifies itself while the machine's line has been up
                // and silent for QUIET makes the converter the primary (a machine whose line has
                // only just come up may yet speak: a primary's does within 0.11 s)
                Event::Identification {
                    response: false, ..
                } if role == Role::Auto
                    && decided.is_none()
                    && primary.is_none()
                    && !machine_heard
                    && dtr_since.is_some_and(|t| t.elapsed() >= QUIET) =>
                {
                    say("the LAN station identifies itself before the machine has said anything: the converter the primary".into());
                    status.role = "  (auto: the machine silent)".into();
                    primary = Some(Primary::new(address));
                    link.events.push_front(event);
                    continue;
                }
                // the converter the primary: the LAN station's identification goes to the machine,
                // and the machine's answers it (its last one at once, if it gave one)
                Event::Identification {
                    response: false,
                    poll,
                    info,
                } if primary.is_some() => {
                    lan_heard = true;
                    if let Some(p) = primary.as_mut().filter(|_| !status.held) {
                        status.last_xid = Some(SystemTime::now());
                        for_machine = capped(as_primary(&info), machines.as_deref());
                        p.identify(for_machine.clone());
                        identifying = Some(Instant::now());
                    }
                    // the machine's last identification answers only while the machine is there;
                    // a silent one's answer, if it gives one, goes when it does
                    match &machines {
                        Some(id) if machine_at.is_some_and(|t| t.elapsed() < STALE) => {
                            to_lan.push(link.identify(true, poll, id))
                        }
                        _ => lan_asked = Some(poll),
                    }
                }
                // the LAN station asks: the machine's last identification answers, if it gave one
                Event::Identification {
                    response: false,
                    poll,
                    info,
                } => {
                    lan_heard = true;
                    let present = machine_at.is_some_and(|t| t.elapsed() < STALE);
                    match &machines {
                        Some(id) if present => to_lan.push(link.identify(true, poll, id)),
                        Some(_) => say("the LAN station asks, the machine's line silent: not answered".into()),
                        None if info.is_empty() => to_lan.push(link.identify(true, poll, &[])),
                        None => say("the LAN station identifies itself before the machine has: not answered".into()),
                    }
                }
                Event::Up => {
                    say("the link's mode is set".into());
                    status.mode_since = Some(SystemTime::now());
                    (status.times.lan_out, status.times.polled, status.next_ns) =
                        (VecDeque::new(), None, None);
                    status.event("the link is up: SNRM → SABME → UA".into());
                    if let Some((at, snrm)) = setting.take() {
                        status.times.snrm.add(at);
                        status.times.line_out.clear();
                        to_line.extend(station.frame(&snrm));
                    }
                    if let Some(p) = primary.as_mut() {
                        status.last_snrm = Some(SystemTime::now());
                        setting = Some((Instant::now(), Vec::new()));
                        p.connect();
                    }
                }
                Event::Down => {
                    say("the link's mode is ended".into());
                    status.mode_since = None;
                    // requests left unanswered by a link gone are not timed against the next one's
                    (status.times.asked, status.times.binds) = (HashMap::new(), HashMap::new());
                    status.event("the link is down".into());
                    station.connected = false;
                    setting = None;
                    // a link set again begins with identification again, from either side
                    (lan_heard, started) = (false, None);
                    if let Some(p) = primary.as_mut().filter(|p| p.connected) {
                        say("the machine's line: DISC".into());
                        p.disconnect();
                    }
                }
                Event::Information(info) => {
                    status.carried(&info, false);
                    match primary.as_mut() {
                        Some(p) => p.send_expedited(info),
                        None => station.send_expedited(info),
                    }
                }
            }
        }
        // the converter the primary: what the machine told, and what goes to it now
        if let Some(p) = primary.as_mut() {
            while let Some(told) = p.told.pop_front() {
                match told {
                    Told::Identification(info) => {
                        if let Some(at) = identifying.take() {
                            status.times.xid.add(at);
                        }
                        machine_heard = true;
                        own_line = xid::role(&info).or(own_line);
                        // a secondary that takes fewer frames than the primary's window (its
                        // MAXIN) is sent no more than that
                        if let Some(m) = maxin(&info).filter(|m| (1..sdlc::WINDOW).contains(m)) {
                            p.window = m;
                        }
                        let id = toward_lan(&info, role);
                        if role == Role::Auto && decided.is_none() {
                            match xid::role(&info) {
                                Some(xid::PRIMARY) => {
                                    say("the machine answers with role 01, its line the primary's: the converter the secondary".into());
                                    status.event("auto: the machine's line is the primary's; the converter is its secondary".into());
                                    status.role = "  (auto: the machine primary)".into();
                                    decided = Some(false);
                                }
                                Some(r) => {
                                    say(format!("the machine answers (role {r:02b}): it takes the answering side; the converter its primary"));
                                    status.event(
                                        "auto: the machine answers; the converter is its primary"
                                            .into(),
                                    );
                                    status.role = "  (auto: the machine secondary)".into();
                                    decided = Some(true);
                                }
                                None => {}
                            }
                        }
                        if let Some(poll) = lan_asked.take() {
                            to_lan.push(link.identify(true, poll, &id));
                        }
                        if !info.is_empty() {
                            machine_known.get_or_insert_with(Instant::now);
                            machines = Some(id);
                            keep_at.get_or_insert_with(|| Instant::now() + KEEP);
                        }
                        if std::mem::take(&mut start_link) && !link.up && !status.held {
                            say("the machine has the LAN station's identification: the link's mode is set (SABME)".into());
                            to_lan.push(link.connect(now));
                        }
                    }
                    Told::Up => {
                        say("the machine's line: in normal response mode".into());
                        status.event("the machine takes the mode: SABME → SNRM → UA".into());
                        if let Some((at, _)) = setting.take() {
                            status.times.snrm.add(at);
                        }
                        status.times.line_out.clear();
                        if !link.up {
                            p.disconnect();
                        }
                    }
                    Told::Down => {
                        say("the machine's line: out of the mode".into());
                        status.event(
                            "the machine leaves the mode, or is silent: DISC to the LAN".into(),
                        );
                        if link.up {
                            to_lan.push(link.disconnect());
                        }
                    }
                }
            }
            if connected {
                to_line.extend(p.tick(now));
            }
        }
        if role == Role::Auto && decided == Some(false) && primary.is_some() {
            (primary, lan_asked, start_link) = (None, None, false);
        }
        // which end of the machine's line the converter is now, for a port that asks (the
        // sessions a snusnu port adds to the link take their ODAI from it)
        if let Some(flag) = &primary_now {
            flag.store(primary.is_some(), std::sync::atomic::Ordering::Relaxed);
        }
        // a silent machine asked for its identification: a primary converter's (auto does not:
        // its silence already says the machine's line is not negotiable, and an answer would
        // start the machine's 1.5 s and its eight XIDs before the far end is there)
        let asks = role == Role::Primary;
        if asks
            && connected
            && !machine_heard
            && !status.held
            && dtr_since.is_some_and(|t| t.elapsed() >= QUIET)
            && Instant::now() >= probe_at
        {
            probe_at = Instant::now() + PROBE;
            let p = primary.get_or_insert_with(|| Primary::new(address));
            if !p.asking_identification() {
                say(
                    "the machine has said nothing: asked for its identification (a null XID)"
                        .into(),
                );
                p.identify(Vec::new());
            }
        }
        // a primary converter whose machine has identified itself, no LAN station having done so:
        // the converter asks the LAN station
        // a machine that has answered is asked again until the mode is set
        if let Some(p) = primary
            .as_mut()
            .filter(|p| !p.connected && !status.held && dtr_since.is_some())
        {
            if keep_at.is_some_and(|t| Instant::now() >= t) {
                keep_at = Some(Instant::now() + KEEP);
                if !p.asking_identification() {
                    p.identify(for_machine.clone());
                }
            }
        }
        if primary.is_some()
            && !link.up
            && !lan_heard
            && !status.held
            && dtr_since.is_some()
            && machine_known.is_some()
            && started.map_or(true, |t| t.elapsed() >= BOOT)
        {
            if let Some(id) = &machines {
                say(
                    "no LAN station has identified itself: the machine's identification goes to it"
                        .into(),
                );
                to_lan.push(link.identify(false, true, id));
                started = Some(Instant::now());
            }
        }
        if primary.is_none() && identifying.is_some_and(|t| t.elapsed() > WAIT) {
            identifying = None;
            say("the LAN station did not answer the identification: the machine's poll goes unanswered".into());
        }
        if primary.is_none()
            && setting
                .as_ref()
                .is_some_and(|(t, _)| t.elapsed() > WAIT * 4)
        {
            setting = None;
            say("the LAN station did not take the mode: the machine's poll goes unanswered".into());
        }
        // the line behind (the machine slow to poll for what the LAN sent): the LAN station is
        // told it is busy (RNR) until the line has caught up
        let behind = primary
            .as_ref()
            .map_or(station.outstanding(), Primary::outstanding);
        if behind > LINE_BEHIND {
            to_lan.extend(link.set_busy(true));
        } else if behind <= LINE_BEHIND / 2 {
            to_lan.extend(link.set_busy(false));
        }
        for pdu in to_lan {
            if !matches!(
                llc2::unit(&pdu).map(|u| u.kind),
                Some(Kind::Supervisory(..))
            ) {
                say(format!("LAN  out {}", llc2::describe(&pdu)));
            }
            status.lan.llc(&pdu, false);
            status.lan_sent(&pdu);
            if let Err(e) = port.send(&ethernet(other, own, &pdu)) {
                say(format!("not sent to the LAN: {e}"));
            }
        }
        let n = to_line.len();
        let ext = primary.is_none() && station.extended();
        // a full-duplex line's carrier is up already; else up for the transmission, down after
        // its last frame
        if let Some(up) = if n > 0 { carrier.sending() } else { None } {
            say("the machine holds its request to send while this end sends: a full-duplex line, the carrier held".into());
            status.event("full duplex: the carrier held".into());
            line.write_state(&Record::Signals(our_leads(up)).bytes());
            status.carrier = carrier.duplex;
        }
        let switched = n > 0 && !carrier.held();
        if switched {
            line.write_state(&Record::Signals(our_leads(true)).bytes());
        }
        for (i, f) in to_line.into_iter().enumerate() {
            if f[1] & !POLL == XID {
                say(format!("line out {}: {}", sdlc::describe(&f), hex(&f)));
            } else if f[1] & 3 == 3 {
                say(format!("line out {}", sdlc::describe(&f)));
            }
            status.line.sdlc(&f, false, ext);
            status.line_sent(&f, ext);
            line.write(
                &if i + 1 < n {
                    Record::Followed(f)
                } else {
                    Record::Frame(f)
                }
                .bytes(),
            );
        }
        if switched {
            line.write_state(&Record::Signals(our_leads(false)).bytes());
        }
        if polls > 0 && told.elapsed() >= Duration::from_secs(10) {
            say(format!("{polls} polls of the machine's answered"));
            (polls, told) = (0, Instant::now());
        }
        status.tick(&station, primary.as_ref(), &link, connected);
        if let Some(why) = port.ended() {
            say(format!("the wire has ended: {why}"));
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A line's log prefix: its name and a space, or nothing for an unnamed (the only) line.
fn tag(name: &Option<String>) -> String {
    name.as_ref().map(|n| format!("[{n}] ")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_board_names_how_the_line_is_carried_and_no_model() {
        for (machine, carried) in [("udp 127.0.0.1:24002", "UDP"), ("22", "in this run")] {
            let mut status = Status::new(None);
            status.machine = machine.into();
            let screen = status.screen(
                &Station::new(0xC1, Vec::new()),
                None,
                &Link::new(SNA_SAP, SNA_SAP),
                true,
            );
            assert!(screen.contains(&format!("line     {carried}, connected since")), "{screen}");
            assert!(screen.contains(&format!(" LINE (SDLC, {carried}) ")), "{screen}");
            assert!(!screen.contains("TCP") && !screen.contains("B10"), "{screen}");
        }
    }

    fn leads(dtr: bool, rts: bool) -> Signals {
        Signals {
            dtr,
            rts,
            cts_down: false,
        }
    }

    #[test]
    fn the_machine_line_is_spelled_for_udp_only() {
        assert!(
            matches!(machine_line("udp 127.0.0.1:0 127.0.0.1:9"), Ok(d) if d.peer() == Some("127.0.0.1:9".parse().unwrap()))
        );
        assert!(matches!(machine_line("udp 127.0.0.1:0"), Ok(d) if d.peer().is_none()));
        for wrong in [
            "",
            "udp",
            "udp 127.0.0.1:0 x",
            "udp 127.0.0.1:0 127.0.0.1:9 more",
            "udp fd:x",
            "fd:3",
            "127.0.0.1:0",
            "nowhere",
        ] {
            assert!(machine_line(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn a_machine_that_holds_its_request_to_send_while_this_end_sends_gets_the_carrier_held() {
        let mut c = Carrier::new();
        assert_eq!(c.leads(leads(true, false)), None);
        assert_eq!(c.sending(), None, "not asking to send: nothing shown");
        assert_eq!(c.leads(leads(true, true)), None);
        for _ in 0..THROUGH {
            assert_eq!(c.sending(), None);
            assert!(!c.held());
        }
        assert_eq!(c.sending(), Some(true));
        assert!(c.held());
        assert_eq!(c.sending(), None, "said once");
        // its line varied off: what it is is found again, the carrier down
        assert_eq!(c.leads(leads(false, false)), Some(false));
        assert_eq!(c.duplex, Duplex::Unknown);
    }

    #[test]
    fn a_machine_that_drops_its_request_to_send_gets_the_carrier_only_while_this_end_sends() {
        let mut c = Carrier::new();
        c.leads(leads(true, true));
        c.sending(); // its frames read before the fall behind them
        assert_eq!(c.leads(leads(true, false)), None);
        assert_eq!(c.duplex, Duplex::Half);
        c.leads(leads(true, true));
        for _ in 0..2 * THROUGH {
            assert_eq!(c.sending(), None);
        }
        assert!(
            !c.held(),
            "once half duplex, half duplex while its line is up"
        );
    }

    #[test]
    fn a_full_duplex_machine_that_drops_its_request_to_send_has_the_carrier_dropped() {
        let mut c = Carrier::new();
        c.leads(leads(true, true));
        for _ in 0..=THROUGH {
            c.sending();
        }
        assert!(c.held());
        assert_eq!(c.leads(leads(true, false)), Some(false));
        assert_eq!(c.duplex, Duplex::Half);
    }

    #[test]
    fn a_short_identification_is_rewritten_without_reaching_past_its_end() {
        // format 3, a link section that says it is 10 bytes long, the whole only 24
        let mut xid = vec![0x32, 24, 5, 0x62, 0xFE, 0xEC];
        xid.resize(24, 0);
        xid[18] = 10;
        xid[19] = 0x30;
        assert_eq!(rewritten(&xid, false).len(), 24);
        assert_eq!(xid::role(&as_primary(&xid)), Some(xid::PRIMARY));
    }

    #[test]
    fn a_machine_that_takes_7_is_told_the_station_takes_7_not_127() {
        // the far station's, and a System/38's own (modulo 8: it takes 7)
        let mut far = vec![0x32, 29, 0xFF, 0xF1, 0x23, 0x46];
        far.resize(29, 0);
        far[18] = 0x0B;
        let mut s38 = far.clone();
        s38[27] = 7;
        let to_machine = rewritten(&far, false);
        assert_eq!(to_machine[27], 0x7F, "the converter's own: any number");
        assert_eq!(capped(to_machine.clone(), Some(&s38))[27], 7);
        // a machine that takes more (modulo 128), or has not said: 127 as before
        s38[27] = 28;
        assert_eq!(capped(to_machine.clone(), Some(&s38))[27], 0x7F);
        assert_eq!(capped(to_machine, None)[27], 0x7F);
    }

    #[test]
    fn maxin_is_read_from_a_format_3_identification_only() {
        let mut xid = vec![0x32, 0, 5, 0x62, 0xFE, 0xEC];
        xid.resize(30, 0);
        xid[18] = 10;
        xid[27] = 0x83;
        assert_eq!(maxin(&xid), Some(3));
        // too short a link section, the field past the end, another format
        xid[18] = 9;
        assert_eq!(maxin(&xid), None);
        xid[18] = 10;
        assert_eq!(maxin(&xid[..27]), None);
        xid[0] = 0x12;
        assert_eq!(maxin(&xid), None);
        assert_eq!(maxin(&[]), None);
    }
}
