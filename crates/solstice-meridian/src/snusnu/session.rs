//! The sessions other routers start toward a line's machine: each is one circuit in the
//! concentrator's session profile, and all of them share the machine's one link with the line's
//! own (native) circuit.
//!
//! A session circuit carries the units of one LU-LU session, each reduced to its sequence
//! number, RH and RU; the link carries FID2 path information units, where a session is known by
//! its local-form session identifier: the assignor indicator (ODAI) and the two address bytes of
//! the transmission header.  The [`Mux`] here is a line's table of such sessions:
//! - a circuit's BIND is given an identifier of its own -- its ODAI the converter's end of the
//!   machine's line (0 the primary's, 1 the secondary's: a machine refuses a BIND that carries
//!   its own), its addresses the highest pair no session on the link holds, the far end of the
//!   native circuit assigning from the lowest -- and goes to the machine as a FID2 unit, cut
//!   into segments no larger than the machine takes;
//! - what the machine sends with such an identifier is taken off the link (segments put
//!   together again) and goes to that session's circuit: the BIND's response as the BIND's
//!   result, UNBIND and its response, an isolated pacing response as one pacing credit,
//!   anything else as information on its flow.  Everything else on the link is the native
//!   circuit's, untouched;
//! - a pacing credit from the circuit is an isolated pacing response to the machine (with
//!   adaptive pacing, a solicited pacing message for a request that asked);
//! - units go to a circuit within the bytes its far end allows, and the far end is allowed
//!   more as the link takes what came;
//! - a circuit that ends while the machine still holds its session has the session ended there
//!   (a cleanup UNBIND), its identifier kept until the machine answers; the link's end ends
//!   every circuit;
//! - a machine older than full-duplex conversations takes the full-duplex send/receive mode
//!   (BIND byte 7, bits 0-1 B'00') for an invalid parameter and ends the session with an
//!   UNBIND, sense X'08350007', where a half-duplex LU answers with half-duplex flip-flop: the
//!   machine is given the same BIND again with half-duplex flip-flop, once, and its response
//!   is the far end's, as from a half-duplex LU.  So too a BIND of the native circuit's.

use super::msg::{self, SessionEvent};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The sessions one line carries at most.
pub const MAX_SESSIONS: usize = 32;
/// What a session's far end may send at first, and the window kept open after.
pub const WINDOW: u64 = 16384;
/// How long a session waits for its machine's link to come up.
const LINK_WAIT: Duration = Duration::from_secs(30);
/// How long a circuit may stay without its BIND, and an UNBIND without its response.
const UNANSWERED: Duration = Duration::from_secs(30);
/// How long the far end has to close a circuit whose session has ended before it is closed
/// from here.
const AFTER_END: Duration = Duration::from_secs(5);
/// How long an identifier is kept for a machine that does not answer a cleanup UNBIND.
const CLEANUP: Duration = Duration::from_secs(30);
/// The largest unit put together from a machine's segments.
const LARGEST: usize = 16384;
/// The events one session may have waiting for its circuit's credit, and how long they may
/// wait with none of them going: past either the far end is not taking what its session
/// sends, and the session is reset so the others on the link go on.
const SESSION_QUEUE: usize = 32;
const CREDIT_WAIT: Duration = Duration::from_secs(30);

/// A session's identifier on the link, as the units toward the machine carry it; the machine's
/// own units carry the two addresses the other way round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lfsid {
    pub odai: bool,
    pub daf: u8,
    pub oaf: u8,
}

impl Lfsid {
    fn fid2(btu: &[u8]) -> bool {
        btu.len() >= 6 && btu[0] >> 4 == 2
    }

    /// Of a unit going to the machine.
    pub fn toward_machine(btu: &[u8]) -> Option<Lfsid> {
        Lfsid::fid2(btu).then(|| Lfsid {
            odai: btu[0] & 2 != 0,
            daf: btu[2],
            oaf: btu[3],
        })
    }

    /// Of a unit the machine sent.
    pub fn from_machine(btu: &[u8]) -> Option<Lfsid> {
        Lfsid::fid2(btu).then(|| Lfsid {
            odai: btu[0] & 2 != 0,
            daf: btu[3],
            oaf: btu[2],
        })
    }

    /// The identifier for a new session the converter's end starts: the highest address pair
    /// not `taken` (the session identifier's high byte X'FE' down to X'02', its low byte X'FE'
    /// down to X'01'; the BIND's sender puts the high byte in the origin address).
    pub fn assign(odai: bool, taken: impl Fn(Lfsid) -> bool) -> Option<Lfsid> {
        (0x02..=0xFEu8)
            .rev()
            .flat_map(|high| {
                (0x01..=0xFEu8).rev().map(move |low| Lfsid {
                    odai,
                    daf: low,
                    oaf: high,
                })
            })
            .find(|k| !taken(*k))
    }
}

impl std::fmt::Display for Lfsid {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "ODAI {} {:02X}{:02X}",
            u8::from(self.odai),
            self.oaf,
            self.daf
        )
    }
}

/// A reduced unit as one whole FID2 unit toward the machine.
pub fn piu(key: Lfsid, expedited: bool, reduced: &[u8]) -> Vec<u8> {
    let th0 = 0x2C | u8::from(key.odai) << 1 | u8::from(expedited);
    let mut out = vec![th0, 0, key.daf, key.oaf];
    out.extend_from_slice(reduced);
    out
}

/// A whole FID2 unit cut into segments of at most `largest` bytes, each with the unit's
/// transmission header: the first, middle ones and the last.
pub fn segments(piu: Vec<u8>, largest: usize) -> Vec<Vec<u8>> {
    let largest = largest.max(16);
    if piu.len() <= largest {
        return vec![piu];
    }
    let th = [piu[0] & !0x0C, piu[1], piu[2], piu[3], piu[4], piu[5]];
    let mut out = vec![piu[..largest].to_vec()];
    out[0][0] = th[0] | 0x08;
    let mut rest = &piu[largest..];
    while !rest.is_empty() {
        let n = rest.len().min(largest - 6);
        let mut next = th.to_vec();
        next.extend_from_slice(&rest[..n]);
        rest = &rest[n..];
        if rest.is_empty() {
            next[0] |= 0x04;
        }
        out.push(next);
    }
    out
}

/// What a reduced unit is, as far as a session's circuit tells its units apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bind,
    BindResponse {
        positive: bool,
    },
    Unbind,
    UnbindResponse,
    /// An isolated pacing response: the fixed one (no RU), or a pacing message.
    Pacing(Pacing),
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pacing {
    /// A fixed isolated pacing response, or a solicited pacing message: one window more.
    Response,
    /// An unsolicited pacing message (the window is reset): its next window.
    Unsolicited(u16),
    ResetAcknowledged,
}

const BIND: u8 = 0x31;
const UNBIND: u8 = 0x32;
/// RH byte 1: the pacing indicator.
const PACING: u8 = 0x01;
/// The sense data of an UNBIND for an invalid parameter at BIND byte 7: the send/receive mode.
const MODE_REFUSED: [u8; 4] = [0x08, 0x35, 0x00, 0x07];

/// Whether a BIND's RU is an LU 6.2 one (FM profile 19, byte 2) that is negotiable (byte 1, type
/// 0) and offers full duplex (byte 7, bits 0-1 B'00'): the BIND whose partner may answer with
/// half-duplex flip-flop.  A nonnegotiable BIND is the machine's to take or refuse as it is.
fn full_duplex_lu62(ru: &[u8]) -> bool {
    ru.len() > 7 && ru[0] == BIND && ru[1] & 0x0F == 0 && ru[2] == 0x13 && ru[7] & 0xC0 == 0
}

/// What `reduced` (sequence number, RH, RU) is.  A negative response names its request after
/// its four bytes of sense data; one that carries the sense data alone is taken for the BIND's.
pub fn kind(reduced: &[u8]) -> Kind {
    if reduced.len() < 5 {
        return Kind::Other;
    }
    let (rh, ru) = (&reduced[2..5], &reduced[5..]);
    if rh == [0x83, 0x01, 0x00] {
        return match ru {
            [] => Kind::Pacing(Pacing::Response),
            [t, a, b] => match t & 0xC0 {
                0x00 => Kind::Pacing(Pacing::Response),
                0x40 => Kind::Pacing(Pacing::Unsolicited(u16::from_be_bytes([*a, *b]) & 0x7FFF)),
                0x80 => Kind::Pacing(Pacing::ResetAcknowledged),
                _ => Kind::Other,
            },
            _ => Kind::Other,
        };
    }
    // session control only
    if rh[0] & 0x60 != 0x60 {
        return Kind::Other;
    }
    let response = rh[0] & 0x80 != 0;
    let negative = response && rh[1] & 0x10 != 0;
    let code = if negative { ru.get(4) } else { ru.first() };
    match (response, code) {
        (false, Some(&BIND)) => Kind::Bind,
        (false, Some(&UNBIND)) => Kind::Unbind,
        (true, Some(&BIND)) => Kind::BindResponse {
            positive: !negative,
        },
        (true, None) if negative && ru.len() == 4 => Kind::BindResponse { positive: false },
        (true, Some(&UNBIND)) => Kind::UnbindResponse,
        _ => Kind::Other,
    }
}

/// The UNBIND that ends a session whose other end is gone (type X'0F', cleanup).
fn cleanup_unbind() -> Vec<u8> {
    vec![0, 0, 0x6B, 0x80, 0x00, UNBIND, 0x0F]
}

/// What the table has the client do with a session's circuit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    Event(SessionEvent),
    /// The far end may send up to this many bytes in all.
    Credit(u64),
    Close,
    /// With a `ResetReason`.
    Reset(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// The circuit is open; its BIND has not come.
    Open,
    /// The BIND is with the machine.
    Binding,
    Bound,
    /// An UNBIND crosses, from the machine or from the far end, since when; the machine's
    /// own sequence number, for its response.
    Unbinding {
        machines: bool,
        since: Instant,
        snf: [u8; 2],
    },
    /// The session is over; the circuit waits for the far end to close it.
    Over(Instant),
    /// The circuit is gone and the machine was sent a cleanup UNBIND.
    Cleanup(Instant),
}

struct Session {
    id: u64,
    key: Option<Lfsid>,
    state: State,
    /// Since when the session could have had its BIND: its circuit's open, or the link's
    /// coming up after it.
    opened: Instant,
    /// The BIND's RU, for the pacing its response settles, and its sequence number and RH.
    bind: Vec<u8>,
    bind_head: [u8; 5],
    /// The machine was given the BIND again with half-duplex flip-flop.
    half_duplex: bool,
    /// Adaptive pacing, the machine's send window, and its requests that asked for a pacing
    /// response and have none yet.
    adaptive: bool,
    window: u16,
    owed: u32,
    /// To the circuit: the allowance, the bytes sent, what waits for credit.
    allowance: u64,
    sent: u64,
    waiting: VecDeque<SessionEvent>,
    /// Since when what waits has waited with nothing going.
    stalled: Option<Instant>,
    /// From the circuit: the bytes come, the allowance given, what waits for the link.
    received: u64,
    granted: u64,
    held: VecDeque<SessionEvent>,
}

impl Session {
    fn live(&self) -> bool {
        !matches!(self.state, State::Cleanup(_))
    }
}

/// A line's sessions from other routers.
#[derive(Default)]
pub struct Mux {
    /// The link to the machine is up: the ODAI of the converter's end, and the largest unit
    /// the machine takes.
    link: Option<(bool, usize)>,
    sessions: Vec<Session>,
    /// The identifiers of the native circuit's sessions, as its far end's BINDs gave them.
    native: Vec<Lfsid>,
    /// The native circuit's full-duplex BINDs with the machine, whole, until it answers.
    native_binds: Vec<(Lfsid, Vec<u8>)>,
    /// The machine's segments being put together: whose, on which flow, and what has come.
    partial: Vec<(Lfsid, bool, Vec<u8>)>,
    /// Units for the machine's link, in order.
    pub to_machine: VecDeque<Vec<u8>>,
    /// What the client is to do: the session, and what.
    pub out: VecDeque<(u64, Out)>,
    /// What happened, for the line's log.
    pub notes: Vec<String>,
}

impl Mux {
    pub fn new() -> Mux {
        Mux::default()
    }

    /// The sessions that have a circuit.
    pub fn count(&self) -> usize {
        self.sessions.iter().filter(|s| s.live()).count()
    }

    /// The events waiting for their circuits' credit.
    pub fn waiting(&self) -> usize {
        self.sessions.iter().map(|s| s.waiting.len()).sum()
    }

    fn at(&self, id: u64) -> Option<usize> {
        self.sessions.iter().position(|s| s.id == id && s.live())
    }

    fn note(&mut self, id: u64, what: String) {
        self.notes.push(format!("session {id}: {what}"));
    }

    /// A circuit the client accepted is confirmed: its far end takes `allowance` bytes.
    pub fn open(&mut self, id: u64, allowance: u64, from: &str, now: Instant) {
        if self.count() >= MAX_SESSIONS {
            self.out.push_back((id, Out::Reset(msg::RESET_LOCAL_LINK)));
            return;
        }
        self.note(
            id,
            format!(
                "a circuit from {from} is open{}",
                if self.link.is_some() {
                    ""
                } else {
                    ": it waits for the machine's link"
                }
            ),
        );
        self.sessions.push(Session {
            id,
            key: None,
            state: State::Open,
            opened: now,
            bind: Vec::new(),
            bind_head: [0; 5],
            half_duplex: false,
            adaptive: false,
            window: 0,
            owed: 0,
            allowance,
            sent: 0,
            waiting: VecDeque::new(),
            stalled: None,
            received: 0,
            granted: WINDOW,
            held: VecDeque::new(),
        });
    }

    /// The machine's link is up: the converter is its primary (`polls`) or not, and the
    /// machine takes units of `largest` bytes.  What the circuits held goes.
    pub fn link_up(&mut self, polls: bool, largest: usize, now: Instant) {
        self.link = Some((!polls, largest));
        for s in &mut self.sessions {
            if s.state == State::Open {
                s.opened = s.opened.max(now);
            }
        }
        let held: Vec<(u64, SessionEvent)> = self
            .sessions
            .iter_mut()
            .flat_map(|s| {
                let id = s.id;
                s.held.drain(..).map(move |e| (id, e))
            })
            .collect();
        for (id, e) in held {
            self.process(id, e, now);
        }
    }

    /// The machine's link is gone, or the concentrator: every circuit ends (`tell` them so
    /// when the concentrator is still there) and nothing of the link is kept.
    pub fn link_down(&mut self, tell: bool) {
        for s in &self.sessions {
            if s.live() && tell {
                self.out
                    .push_back((s.id, Out::Reset(msg::RESET_LOCAL_LINK)));
            }
        }
        if self.count() > 0 {
            self.notes.push(format!(
                "the machine's link is down: {} session circuit(s) ended",
                self.count()
            ));
        }
        self.link = None;
        self.sessions.clear();
        self.native.clear();
        self.native_binds.clear();
        self.partial.clear();
        self.to_machine.clear();
    }

    fn send(&mut self, key: Lfsid, expedited: bool, reduced: &[u8]) {
        let largest = self.link.map_or(usize::MAX, |(_, l)| l);
        self.to_machine
            .extend(segments(piu(key, expedited, reduced), largest));
    }

    /// The session's circuit is ended from here for a fault of its far end, and the machine's
    /// session with it.
    fn fault(&mut self, id: u64, why: &str, now: Instant) {
        self.note(id, format!("{why}: the circuit is reset"));
        self.out.push_back((id, Out::Reset(msg::RESET_PROTOCOL)));
        self.ended(id, now);
    }

    /// An event from a session's circuit.
    pub fn event(&mut self, id: u64, e: SessionEvent, now: Instant) {
        let Some(i) = self.at(id) else { return };
        self.sessions[i].received += e.charged();
        if self.link.is_none() {
            self.sessions[i].held.push_back(e);
            return;
        }
        self.process(id, e, now);
    }

    fn process(&mut self, id: u64, e: SessionEvent, now: Instant) {
        let Some(i) = self.at(id) else { return };
        let (state, key) = (self.sessions[i].state, self.sessions[i].key);
        match e {
            SessionEvent::BindRequest(unit) => {
                if state != State::Open || kind(&unit) != Kind::Bind {
                    return self.fault(id, "a BIND out of place", now);
                }
                let (odai, _) = self.link.expect("the link is up");
                let taken = |k: Lfsid| {
                    self.native.contains(&k) || self.sessions.iter().any(|s| s.key == Some(k))
                };
                let Some(key) = Lfsid::assign(odai, taken) else {
                    return self.fault(id, "no session identifier is free", now);
                };
                self.note(
                    id,
                    format!("BIND ({} bytes) to the machine as {key}", unit.len()),
                );
                let s = &mut self.sessions[i];
                (s.key, s.state, s.bind) = (Some(key), State::Binding, unit[5..].to_vec());
                s.bind_head.copy_from_slice(&unit[..5]);
                self.send(key, true, &unit);
            }
            SessionEvent::BindResult { .. } => {
                self.fault(id, "a BIND result for a session the far end began", now)
            }
            SessionEvent::Information { expedited, unit } => match key {
                Some(key) if unit.len() >= 5 && state != State::Open => {
                    self.send(key, expedited, &unit)
                }
                _ => self.fault(id, "information out of place", now),
            },
            SessionEvent::PacingCredit { normal, .. } => {
                let Some(key) = key else {
                    return self.fault(id, "a pacing credit before the BIND", now);
                };
                for _ in 0..normal.min(64) {
                    let s = &mut self.sessions[i];
                    let owed = s.owed;
                    s.owed = owed.saturating_sub(1);
                    let (adaptive, window) = (s.adaptive, s.window);
                    if !adaptive {
                        self.send(key, false, &[0, 0, 0x83, 0x01, 0x00]);
                    } else if owed > 0 {
                        // a solicited pacing message: the window the BIND settled
                        let w = window.max(1).to_be_bytes();
                        self.send(key, false, &[0, 0, 0x83, 0x01, 0x00, 0x00, w[0], w[1]]);
                    }
                }
            }
            SessionEvent::Unbind(unit) => match (kind(&unit), key) {
                (Kind::Unbind, Some(key)) => {
                    self.note(id, "UNBIND from the far end".into());
                    if !matches!(state, State::Unbinding { .. }) {
                        self.sessions[i].state = State::Unbinding {
                            machines: false,
                            since: now,
                            snf: [0, 0],
                        };
                    }
                    self.send(key, true, &unit);
                }
                (Kind::UnbindResponse, Some(key)) => {
                    self.send(key, true, &unit);
                    if matches!(state, State::Unbinding { machines: true, .. }) {
                        self.over(i, now);
                    }
                }
                _ => self.fault(id, "an UNBIND out of place", now),
            },
            SessionEvent::Other => {}
        }
    }

    /// The session is over: its identifier is free, and its circuit is left to the far end to
    /// close for a while.
    fn over(&mut self, i: usize, now: Instant) {
        let s = &mut self.sessions[i];
        (s.key, s.state) = (None, State::Over(now));
        let id = s.id;
        self.note(id, "the session has ended".into());
    }

    /// An event for a session's circuit: it goes when the far end's credit allows.
    fn emit(&mut self, i: usize, e: SessionEvent) {
        self.sessions[i].waiting.push_back(e);
        self.drain(i);
    }

    fn drain(&mut self, i: usize) {
        let s = &mut self.sessions[i];
        while let Some(len) = s.waiting.front().map(SessionEvent::charged) {
            if s.sent + len > s.allowance {
                break;
            }
            s.sent += len;
            s.stalled = None;
            let e = s.waiting.pop_front().expect("an event");
            self.out.push_back((s.id, Out::Event(e)));
        }
    }

    /// The far end allows a session's circuit more.
    pub fn credit(&mut self, id: u64, allowance: u64) {
        if let Some(i) = self.at(id) {
            if allowance > self.sessions[i].allowance {
                self.sessions[i].allowance = allowance;
                self.drain(i);
            }
        }
    }

    /// A session's circuit is gone (closed or reset by its far end, or ended from here): a
    /// session the machine still holds is ended there, its identifier kept until it answers.
    pub fn ended(&mut self, id: u64, now: Instant) {
        let Some(i) = self.at(id) else { return };
        let s = &mut self.sessions[i];
        let holds = matches!(
            s.state,
            State::Binding | State::Bound | State::Unbinding { .. }
        );
        match s.key {
            Some(key) if holds && self.link.is_some() => {
                s.state = State::Cleanup(now);
                s.waiting.clear();
                s.held.clear();
                self.note(
                    id,
                    "the circuit ended with the session up: the machine is sent a cleanup UNBIND"
                        .into(),
                );
                self.send(key, true, &cleanup_unbind());
            }
            _ => {
                self.sessions.remove(i);
            }
        }
    }

    /// A unit of the native circuit's on its way to the machine: a BIND's identifier is the
    /// native circuit's from then on.
    pub fn native_to_machine(&mut self, btu: &[u8]) {
        let Some(key) = Lfsid::toward_machine(btu) else {
            return;
        };
        // a whole unit, or a first segment
        if btu[0] & 0x08 == 0 {
            return;
        }
        match kind(&btu[4..]) {
            Kind::Bind => {
                if let Some(s) = self.sessions.iter().find(|s| s.key == Some(key)) {
                    // the far end of the native circuit assigns without knowing this table
                    let id = s.id;
                    let live = s.live();
                    self.note(
                        id,
                        format!("the native circuit's far end has taken {key} too"),
                    );
                    if live {
                        self.out.push_back((id, Out::Reset(msg::RESET_PROTOCOL)));
                    }
                    self.sessions.retain(|s| s.id != id);
                }
                if !self.native.contains(&key) {
                    self.native.push(key);
                }
                self.native_binds.retain(|(k, _)| *k != key);
                if btu[0] & 0x0C == 0x0C && btu.get(9..).is_some_and(full_duplex_lu62) {
                    self.native_binds.push((key, btu.to_vec()));
                }
            }
            // the far end ends the session: a refusal that crosses it is not given the BIND again
            Kind::Unbind => self.native_binds.retain(|(k, _)| *k != key),
            Kind::UnbindResponse => self.native.retain(|k| *k != key),
            _ => {}
        }
    }

    /// A unit from the machine: `true` if it is a session's here (it is taken), `false` if it
    /// is the native circuit's.
    pub fn machine_unit(&mut self, btu: &[u8], now: Instant) -> bool {
        let Some(key) = Lfsid::from_machine(btu) else {
            return false;
        };
        let Some(i) = self.sessions.iter().position(|s| s.key == Some(key)) else {
            // the native circuit's: a full-duplex BIND the machine refuses goes again half-duplex
            if let Some(b) = self.native_binds.iter().position(|(k, _)| *k == key) {
                let whole = btu[0] & 0x0C == 0x0C;
                let what = kind(&btu[4..]);
                if whole && what == Kind::Unbind && btu.get(11..15) == Some(&MODE_REFUSED[..]) {
                    let (_, mut again) = self.native_binds.remove(b);
                    again[16] |= 0x80;
                    self.notes.push(format!(
                        "native session {key}: the machine refused full duplex (UNBIND, sense \
                         08350007): the BIND again with half-duplex flip-flop"
                    ));
                    self.send(key, true, &[btu[4], btu[5], 0xEB, 0x80, 0x00, UNBIND]);
                    self.to_machine.push_back(again);
                    return true;
                }
                if whole && what != Kind::Other {
                    self.native_binds.remove(b);
                }
            }
            // a session there that ends, or is refused, frees its identifier
            if btu[0] & 0x08 != 0
                && matches!(
                    kind(&btu[4..]),
                    Kind::UnbindResponse | Kind::BindResponse { positive: false }
                )
            {
                self.native.retain(|k| *k != key);
            }
            return false;
        };
        let expedited = btu[0] & 1 != 0;
        let Some(reduced) = self.whole(key, expedited, btu) else {
            return true;
        };
        let id = self.sessions[i].id;
        let what = kind(&reduced);
        let state = self.sessions[i].state;
        if let State::Cleanup(_) = state {
            if what == Kind::UnbindResponse {
                self.sessions.remove(i);
            }
            return true;
        }
        match what {
            Kind::BindResponse { positive } if state == State::Binding => {
                let s = &mut self.sessions[i];
                let ru = &reduced[5..];
                if positive {
                    s.state = State::Bound;
                    if ru.len() >= 14 && s.bind.len() >= 14 {
                        s.adaptive = s.bind[9] & 0x80 != 0 && ru[9] & 0x80 != 0;
                        // the machine is the secondary: its send window
                        s.window = u16::from(ru[8] & 0x3F);
                    }
                }
                self.note(
                    id,
                    if positive {
                        "the machine accepted the BIND".into()
                    } else {
                        format!(
                            "the machine refused the BIND (sense {})",
                            ru.get(..4).map_or("none".into(), |s| s
                                .iter()
                                .map(|b| format!("{b:02X}"))
                                .collect::<String>())
                        )
                    },
                );
                self.emit(
                    i,
                    SessionEvent::BindResult {
                        accepted: positive,
                        unit: reduced,
                    },
                );
                if !positive {
                    self.over(i, now);
                }
            }
            Kind::Unbind if state == State::Binding && self.half_duplex_again(i, &reduced) => {
                let s = &mut self.sessions[i];
                s.half_duplex = true;
                s.bind[7] |= 0x80;
                let again = [&s.bind_head[..], &s.bind].concat();
                self.note(
                    id,
                    "the machine refused full duplex (UNBIND, sense 08350007): \
                     the BIND again with half-duplex flip-flop"
                        .into(),
                );
                // its UNBIND answered, the session's identifier is free for the BIND again
                self.send(
                    key,
                    true,
                    &[reduced[0], reduced[1], 0xEB, 0x80, 0x00, UNBIND],
                );
                self.send(key, true, &again);
            }
            Kind::Unbind => {
                self.note(id, "UNBIND from the machine".into());
                if !matches!(state, State::Unbinding { .. }) {
                    self.sessions[i].state = State::Unbinding {
                        machines: true,
                        since: now,
                        snf: [reduced[0], reduced[1]],
                    };
                }
                self.emit(i, SessionEvent::Unbind(reduced));
            }
            Kind::UnbindResponse => {
                self.emit(i, SessionEvent::Unbind(reduced));
                if matches!(
                    state,
                    State::Unbinding {
                        machines: false,
                        ..
                    }
                ) {
                    self.over(i, now);
                }
            }
            Kind::Pacing(Pacing::Response) => self.emit(
                i,
                SessionEvent::PacingCredit {
                    normal: 1,
                    expedited: 0,
                },
            ),
            Kind::Pacing(Pacing::Unsolicited(next)) => {
                // the window reset is acknowledged here: the far end paces by the BIND's windows
                let w = next.to_be_bytes();
                self.send(key, true, &[0, 0, 0x83, 0x01, 0x00, 0x80, w[0], w[1]]);
            }
            Kind::Pacing(Pacing::ResetAcknowledged) => {}
            Kind::Bind | Kind::BindResponse { .. } | Kind::Other => {
                if reduced[2] & 0x80 == 0 && reduced[3] & PACING != 0 {
                    let s = &mut self.sessions[i];
                    s.owed = s.owed.saturating_add(1);
                }
                self.emit(
                    i,
                    SessionEvent::Information {
                        expedited,
                        unit: reduced,
                    },
                );
            }
        }
        true
    }

    /// The machine's UNBIND, while its session's BIND is with it, refuses the BIND's full-duplex
    /// send/receive mode, and the BIND has not been given again.
    fn half_duplex_again(&self, i: usize, unbind: &[u8]) -> bool {
        let s = &self.sessions[i];
        !s.half_duplex && full_duplex_lu62(&s.bind) && unbind.get(7..11) == Some(&MODE_REFUSED[..])
    }

    /// The machine's unit whole and reduced, once its last segment has come.
    fn whole(&mut self, key: Lfsid, expedited: bool, btu: &[u8]) -> Option<Vec<u8>> {
        let at = self
            .partial
            .iter()
            .position(|(k, e, _)| *k == key && *e == expedited);
        let (first, last) = (btu[0] & 0x08 != 0, btu[0] & 0x04 != 0);
        let mut unit = match (first, at) {
            (true, at) => {
                // a first segment ends whatever was unfinished
                if let Some(at) = at {
                    self.partial.remove(at);
                }
                btu[4..].to_vec()
            }
            (false, Some(at)) => {
                let (_, _, mut unit) = self.partial.remove(at);
                if unit[..2] != btu[4..6] || unit.len() + btu.len() - 6 > LARGEST {
                    return None;
                }
                unit.extend_from_slice(&btu[6..]);
                unit
            }
            (false, None) => return None,
        };
        if !last {
            self.partial
                .push((key, expedited, std::mem::take(&mut unit)));
            return None;
        }
        (unit.len() >= 5).then_some(unit)
    }

    /// The far ends are allowed another window each once the link has `room` (it has taken
    /// most of what came).
    pub fn regrant(&mut self, room: bool) {
        if !room {
            return;
        }
        for s in &mut self.sessions {
            let want = s.received + WINDOW;
            if s.live() && s.held.is_empty() && want >= s.granted + WINDOW / 2 {
                s.granted = want;
                self.out.push_back((s.id, Out::Credit(want)));
            }
        }
    }

    /// The timers.
    pub fn tick(&mut self, now: Instant) {
        let late = |since: Instant, limit: Duration| now.saturating_duration_since(since) > limit;
        // a session whose far end takes nothing more is reset, not left holding the link
        let mut stuck = Vec::new();
        for s in &mut self.sessions {
            if s.waiting.is_empty() {
                s.stalled = None;
                continue;
            }
            let since = *s.stalled.get_or_insert(now);
            if s.live() && (s.waiting.len() > SESSION_QUEUE || late(since, CREDIT_WAIT)) {
                stuck.push((s.id, s.waiting.len()));
            }
        }
        for (id, n) in stuck {
            self.fault(
                id,
                &format!("{n} event(s) wait for credit the far end does not give"),
                now,
            );
        }
        let mut i = 0;
        while i < self.sessions.len() {
            let (id, key, state, opened) = {
                let s = &self.sessions[i];
                (s.id, s.key, s.state, s.opened)
            };
            let gone = match state {
                State::Open if self.link.is_none() && late(opened, LINK_WAIT) => {
                    self.note(id, "the machine's link did not come up".into());
                    self.out.push_back((id, Out::Reset(msg::RESET_LOCAL_LINK)));
                    true
                }
                State::Open if self.link.is_some() && late(opened, UNANSWERED) => {
                    self.note(id, "no BIND came: the circuit is closed".into());
                    self.out.push_back((id, Out::Close));
                    true
                }
                State::Over(since) if late(since, AFTER_END) => {
                    self.out.push_back((id, Out::Close));
                    true
                }
                State::Cleanup(since) => late(since, CLEANUP),
                State::Unbinding {
                    machines,
                    since,
                    snf,
                } if late(since, UNANSWERED) => {
                    self.note(
                        id,
                        "the UNBIND was not answered: the circuit is closed".into(),
                    );
                    self.out.push_back((id, Out::Close));
                    match key {
                        // the machine's own UNBIND is answered for the far end
                        Some(key) if machines => {
                            self.send(key, true, &[snf[0], snf[1], 0xEB, 0x80, 0x00, UNBIND]);
                            true
                        }
                        // the machine did not answer: its identifier is kept a while yet
                        _ => {
                            self.sessions[i].state = State::Cleanup(now);
                            false
                        }
                    }
                }
                _ => false,
            };
            if gone {
                self.sessions.remove(i);
            } else {
                i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn h(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// A BIND with fixed pacing windows, as a reduced unit.
    const BIND_UNIT: &str = "0000 6b8000 31001307b0b05133078786868707060200000000000000";
    /// Its positive response: the secondary's send window 7.
    const BIND_OK: &str = "0000 eb8000 31001307b0b05133070186868107060200000000000000";

    fn up(polls: bool) -> (Mux, Instant) {
        let now = Instant::now();
        let mut m = Mux::new();
        m.link_up(polls, 521, now);
        m.open(1, 1 << 16, "NETB.FAR", now);
        (m, now)
    }

    fn outs(m: &mut Mux) -> Vec<(u64, Out)> {
        m.out.drain(..).collect()
    }

    fn machine(m: &mut Mux) -> Vec<Vec<u8>> {
        m.to_machine.drain(..).collect()
    }

    fn bound(polls: bool) -> (Mux, Instant) {
        let (mut m, now) = up(polls);
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        let bind = machine(&mut m).remove(0);
        let mut rsp = vec![bind[0], 0, bind[3], bind[2]];
        rsp.extend(h(BIND_OK));
        assert!(m.machine_unit(&rsp, now));
        outs(&mut m);
        (m, now)
    }

    #[test]
    fn identifiers_come_from_the_top_and_pass_over_those_taken() {
        let top = Lfsid::assign(true, |_| false).unwrap();
        assert_eq!((top.odai, top.oaf, top.daf), (true, 0xFE, 0xFE));
        assert_eq!(top.to_string(), "ODAI 1 FEFE");
        let next = Lfsid::assign(false, |k| k == Lfsid { odai: false, ..top }).unwrap();
        assert_eq!((next.odai, next.oaf, next.daf), (false, 0xFE, 0xFD));
        // a row used up: the next high byte
        let row = Lfsid::assign(false, |k| k.oaf == 0xFE).unwrap();
        assert_eq!((row.oaf, row.daf), (0xFD, 0xFE));
        assert_eq!(Lfsid::assign(false, |_| true), None);
        // the two directions name one session
        let to = piu(top, false, &[0, 1, 3, 0x80, 0]);
        let from = [0x2E, 0, top.oaf, top.daf, 0, 1, 0x83, 0x80, 0];
        assert_eq!(Lfsid::toward_machine(&to), Some(top));
        assert_eq!(Lfsid::from_machine(&from), Some(top));
        assert_eq!(Lfsid::from_machine(&[0x40, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn a_unit_is_a_fid2_unit_and_a_long_one_is_cut_into_segments() {
        let key = Lfsid {
            odai: true,
            daf: 0x01,
            oaf: 0x02,
        };
        // FID2, whole, ODAI 1, expedited; DAF, OAF; then the unit
        assert_eq!(
            piu(key, true, &h("0007 6b8000 31")),
            h("2f00 0102 0007 6b8000 31")
        );
        assert_eq!(piu(Lfsid { odai: false, ..key }, false, &[0; 5])[0], 0x2C);
        let reduced: Vec<u8> = [0, 9, 3, 0x80, 0]
            .into_iter()
            .chain((0..100u8).collect::<Vec<_>>())
            .collect();
        let whole = piu(key, false, &reduced);
        assert_eq!(segments(whole.clone(), 200), vec![whole.clone()]);
        let cut = segments(whole.clone(), 40);
        assert!(cut.iter().all(|s| s.len() <= 40));
        assert_eq!(
            cut.iter().map(|s| s[0]).collect::<Vec<_>>(),
            [0x2A, 0x22, 0x22, 0x26]
        );
        // every segment has the header, and together they are the unit
        let mut again = cut[0].clone();
        for s in &cut[1..] {
            assert_eq!(s[1..6], whole[1..6]);
            again.extend_from_slice(&s[6..]);
        }
        again[0] |= 0x0C;
        assert_eq!(again, whole);
    }

    #[test]
    fn units_are_told_apart() {
        assert_eq!(kind(&h(BIND_UNIT)), Kind::Bind);
        assert_eq!(kind(&h(BIND_OK)), Kind::BindResponse { positive: true });
        assert_eq!(
            kind(&h("0000 ef9000 80040000 31")),
            Kind::BindResponse { positive: false }
        );
        assert_eq!(
            kind(&h("0000 ef9000 08010000")),
            Kind::BindResponse { positive: false }
        );
        assert_eq!(kind(&h("0000 6b8000 3201")), Kind::Unbind);
        assert_eq!(kind(&h("0000 eb8000 32")), Kind::UnbindResponse);
        assert_eq!(kind(&h("0000 830100")), Kind::Pacing(Pacing::Response));
        assert_eq!(
            kind(&h("0000 830100 000007")),
            Kind::Pacing(Pacing::Response)
        );
        assert_eq!(
            kind(&h("0000 830100 408003")),
            Kind::Pacing(Pacing::Unsolicited(3))
        );
        assert_eq!(
            kind(&h("0000 830100 800003")),
            Kind::Pacing(Pacing::ResetAcknowledged)
        );
        // data, a data flow control request, a response with the pacing indicator
        assert_eq!(kind(&h("0001 039101 31")), Kind::Other);
        assert_eq!(kind(&h("0002 4b8000 c9")), Kind::Other);
        assert_eq!(kind(&h("0001 838100")), Kind::Other);
        assert_eq!(kind(&[0, 0, 0x6B]), Kind::Other);
    }

    #[test]
    fn a_bind_takes_the_odai_of_the_converters_end() {
        // the converter the secondary of the machine's line: ODAI 1
        let (mut m, now) = up(false);
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        let sent = machine(&mut m);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0][..4], [0x2F, 0, 0xFE, 0xFE]);
        assert_eq!(sent[0][4..], h(BIND_UNIT)[..]);
        // the converter the primary (it polls the machine): ODAI 0
        let (mut m, now) = up(true);
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        assert_eq!(machine(&mut m)[0][..4], [0x2D, 0, 0xFE, 0xFE]);
    }

    #[test]
    fn several_circuits_share_the_link_each_with_its_identifier() {
        let (mut m, now) = up(false);
        m.open(2, 1 << 16, "NETB.OTHER", now);
        // the native circuit's far end has a session at the top already
        m.native_to_machine(&h("2f00 fefe 0000 6b8000 31"));
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        m.event(2, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        let sent = machine(&mut m);
        assert_eq!(sent[0][..4], [0x2F, 0, 0xFD, 0xFE]);
        assert_eq!(sent[1][..4], [0x2F, 0, 0xFC, 0xFE]);
        // each response goes to its own circuit
        let mut rsp = h("2f00 fefc");
        rsp.extend(h(BIND_OK));
        assert!(m.machine_unit(&rsp, now));
        let out = outs(&mut m);
        assert!(
            matches!(&out[..], [(2, Out::Event(SessionEvent::BindResult { accepted: true, unit }))] if unit == &h(BIND_OK)),
            "{out:?}"
        );
        assert_eq!(m.count(), 2);
    }

    #[test]
    fn the_native_circuits_units_are_left_alone() {
        let (mut m, now) = bound(false);
        // the machine's own session (its ODAI), and the far end's native one
        for unit in ["2c00 0102 0001 039100 aa", "2e00 0201 0001 039100 aa"] {
            assert!(!m.machine_unit(&h(unit), now), "{unit}");
        }
        // a middle segment of the native circuit's too
        assert!(!m.machine_unit(&h("2200 0102 0001 aabb"), now));
        assert!(outs(&mut m).is_empty() && machine(&mut m).is_empty());
        // not SNA's format 2 at all
        assert!(!m.machine_unit(&[0x40, 0, 0xFE, 0xFE, 0, 0], now));
    }

    #[test]
    fn a_native_session_that_ends_frees_its_identifier() {
        let (mut m, now) = up(false);
        m.native_to_machine(&h("2f00 fefe 0000 6b8000 31"));
        // the machine answers the native UNBIND: the pair is free again
        assert!(!m.machine_unit(&h("2f00 fefe 0000 eb8000 32"), now));
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        assert_eq!(machine(&mut m)[0][..4], [0x2F, 0, 0xFE, 0xFE]);
    }

    #[test]
    fn the_machines_units_become_the_circuits_events() {
        let (mut m, now) = bound(false);
        let from = |unit: &str, expedited: bool| {
            let mut u = vec![0x2E | u8::from(expedited), 0, 0xFE, 0xFE];
            u.extend(h(unit));
            u
        };
        // data with the pacing indicator, a data flow control request on the expedited flow,
        // an isolated pacing response, UNBIND
        assert!(m.machine_unit(&from("0001 0b9120 0c05", false), now));
        assert!(m.machine_unit(&from("0002 4b8000 c9", true), now));
        assert!(m.machine_unit(&from("0000 830100", false), now));
        assert!(m.machine_unit(&from("0000 6b8000 3201", true), now));
        let out: Vec<_> = outs(&mut m).into_iter().map(|(_, o)| o).collect();
        assert_eq!(
            out,
            [
                Out::Event(SessionEvent::Information {
                    expedited: false,
                    unit: h("0001 0b9120 0c05")
                }),
                Out::Event(SessionEvent::Information {
                    expedited: true,
                    unit: h("0002 4b8000 c9")
                }),
                Out::Event(SessionEvent::PacingCredit {
                    normal: 1,
                    expedited: 0
                }),
                Out::Event(SessionEvent::Unbind(h("0000 6b8000 3201"))),
            ]
        );
    }

    #[test]
    fn the_machines_segments_are_put_together() {
        let (mut m, now) = bound(false);
        assert!(m.machine_unit(&h("2a00 fefe 0005 039100 0102"), now));
        // a native unit between them does not disturb
        assert!(!m.machine_unit(&h("2c00 0102 0001 039100 aa"), now));
        assert!(m.machine_unit(&h("2200 fefe 0005 0304"), now));
        assert!(outs(&mut m).is_empty());
        assert!(m.machine_unit(&h("2600 fefe 0005 05"), now));
        let out = outs(&mut m);
        assert!(
            matches!(&out[..], [(1, Out::Event(SessionEvent::Information { expedited: false, unit }))] if unit == &h("0005 039100 0102030405")),
            "{out:?}"
        );
        // a segment that continues nothing is dropped, still taken
        assert!(m.machine_unit(&h("2600 fefe 0009 05"), now));
        assert!(outs(&mut m).is_empty());
    }

    #[test]
    fn the_circuits_events_become_units_for_the_machine() {
        let (mut m, now) = bound(true);
        m.event(
            1,
            SessionEvent::Information {
                expedited: false,
                unit: h("0001 039101 aabb"),
            },
            now,
        );
        m.event(
            1,
            SessionEvent::PacingCredit {
                normal: 2,
                expedited: 0,
            },
            now,
        );
        m.event(1, SessionEvent::Unbind(h("0000 6b8000 3201")), now);
        assert_eq!(
            machine(&mut m),
            [
                h("2c00 fefe 0001 039101 aabb"),
                h("2c00 fefe 0000 830100"),
                h("2c00 fefe 0000 830100"),
                h("2d00 fefe 0000 6b8000 3201"),
            ]
        );
        // a unit longer than the machine takes goes in segments
        m.event(
            1,
            SessionEvent::Information {
                expedited: false,
                unit: [h("0002 039100"), vec![7; 600]].concat(),
            },
            now,
        );
        let sent = machine(&mut m);
        assert_eq!(sent.len(), 2);
        assert_eq!((sent[0].len(), sent[0][0], sent[1][0]), (521, 0x28, 0x24));
    }

    #[test]
    fn adaptive_pacing_answers_only_a_request_that_asked() {
        let (mut m, now) = up(false);
        let adaptive = |unit: &str| {
            let mut u = h(unit);
            u[5 + 9] |= 0x80;
            u
        };
        m.event(1, SessionEvent::BindRequest(adaptive(BIND_UNIT)), now);
        machine(&mut m);
        let mut rsp = h("2f00 fefe");
        rsp.extend(adaptive(BIND_OK));
        m.machine_unit(&rsp, now);
        let credit = SessionEvent::PacingCredit {
            normal: 1,
            expedited: 0,
        };
        // nothing asked: nothing sent
        m.event(1, credit.clone(), now);
        assert!(machine(&mut m).is_empty());
        // the machine's request asks; the credit is a solicited message with the BIND's window
        m.machine_unit(&h("2e00 fefe 0001 039101 aa"), now);
        m.event(1, credit, now);
        assert_eq!(machine(&mut m), [h("2e00 fefe 0000 830100 000007")]);
        // the machine resets its window: acknowledged here, nothing to the circuit
        outs(&mut m);
        m.machine_unit(&h("2e00 fefe 0000 830100 408002"), now);
        assert_eq!(machine(&mut m), [h("2f00 fefe 0000 830100 800002")]);
        assert!(outs(&mut m).is_empty());
    }

    #[test]
    fn a_refused_bind_is_its_result_and_frees_the_identifier() {
        let (mut m, now) = up(true);
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        machine(&mut m);
        // the machine refuses (as it does a BIND with its own ODAI: sense 8004)
        assert!(m.machine_unit(&h("2d00 fefe 0000 ef9000 80040000 31"), now));
        let out = outs(&mut m);
        assert!(
            matches!(
                &out[..],
                [(
                    1,
                    Out::Event(SessionEvent::BindResult {
                        accepted: false,
                        ..
                    })
                )]
            ),
            "{out:?}"
        );
        assert!(m.notes.iter().any(|n| n.contains("80040000")));
        // the far end closes; nothing more goes to the machine, and the pair is free
        m.ended(1, now);
        assert!(machine(&mut m).is_empty());
        assert_eq!(m.count(), 0);
        m.open(2, 100, "NETB.FAR", now);
        m.event(2, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        assert_eq!(machine(&mut m)[0][2..4], [0xFE, 0xFE]);
    }

    #[test]
    fn a_machine_that_refuses_full_duplex_is_given_the_bind_again_half_duplex() {
        let (mut m, now) = up(true);
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        assert_eq!(
            machine(&mut m)[0][4 + 5 + 7],
            0x33,
            "full duplex, as the far end sent it"
        );
        // the machine ends the session for BIND byte 7 in place of a response
        assert!(m.machine_unit(&h("2d00 fefe 0003 6b8000 320f 08350007"), now));
        assert!(outs(&mut m).is_empty(), "the far end hears nothing of it");
        let sent = machine(&mut m);
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(
            sent[0],
            h("2d00 fefe 0003 eb8000 32"),
            "its UNBIND answered"
        );
        let mut again = h(BIND_UNIT);
        again[5 + 7] = 0xB3;
        assert_eq!(sent[1][4..], again, "the BIND again, half-duplex flip-flop");
        assert!(m.notes.iter().any(|n| n.contains("half-duplex flip-flop")));
        // the machine accepts: its response is the BIND's result
        let mut ok = h(BIND_OK);
        ok[5 + 7] = 0xB3;
        assert!(m.machine_unit(&[&h("2d00 fefe")[..], &ok].concat(), now));
        let out = outs(&mut m);
        assert!(
            matches!(&out[..], [(1, Out::Event(SessionEvent::BindResult { accepted: true, unit }))] if unit[5 + 7] == 0xB3),
            "{out:?}"
        );

        // a nonnegotiable BIND, or one not LU 6.2's, refused: the machine's UNBIND as before
        for (at, byte) in [(5 + 1, 0x01), (5 + 2, 0x04)] {
            let (mut m, now) = up(true);
            let mut other = h(BIND_UNIT);
            other[at] = byte;
            m.event(1, SessionEvent::BindRequest(other), now);
            machine(&mut m);
            m.machine_unit(&h("2d00 fefe 0003 6b8000 320f 08350007"), now);
            assert!(
                machine(&mut m).is_empty(),
                "byte {} = {byte:02X}: no BIND again",
                at - 5
            );
            let out = outs(&mut m);
            assert!(
                matches!(&out[..], [(1, Out::Event(SessionEvent::Unbind(_)))]),
                "{out:?}"
            );
        }

        // a second refusal, or another sense, is the machine's UNBIND as before
        let (mut m, now) = up(true);
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        machine(&mut m);
        m.machine_unit(&h("2d00 fefe 0003 6b8000 320f 08350008"), now);
        assert!(machine(&mut m).is_empty());
        let out = outs(&mut m);
        assert!(
            matches!(&out[..], [(1, Out::Event(SessionEvent::Unbind(_)))]),
            "{out:?}"
        );
    }

    #[test]
    fn a_native_bind_the_machine_refuses_full_duplex_goes_again_half_duplex() {
        let (mut m, now) = up(false);
        let bind = [&h("2f00 0302")[..], &h(BIND_UNIT)].concat();
        m.native_to_machine(&bind);
        // the machine ends it for BIND byte 7: answered here, the BIND again, nothing to the far end
        assert!(m.machine_unit(&h("2f00 0203 0003 6b8000 320f 08350007"), now));
        let sent = machine(&mut m);
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(sent[0], h("2f00 0302 0003 eb8000 32"));
        let mut again = bind.clone();
        again[16] = 0xB3;
        assert_eq!(sent[1], again);
        assert!(m.notes.iter().any(|n| n.contains("half-duplex flip-flop")));
        // its response is the native circuit's; a second refusal would be too
        assert!(!m.machine_unit(&[&h("2f00 0203")[..], &h(BIND_OK)].concat(), now));
        assert!(!m.machine_unit(&h("2f00 0203 0003 6b8000 320f 08350007"), now));
        // a half-duplex BIND is the machine's to answer as it will
        let (mut m, now) = up(false);
        m.native_to_machine(&again);
        assert!(!m.machine_unit(&h("2f00 0203 0003 6b8000 320f 08350007"), now));
        assert!(machine(&mut m).is_empty());
        // the far end's UNBIND crossing the machine's refusal: the session is over, no BIND again
        let (mut m, now) = up(false);
        m.native_to_machine(&bind);
        m.native_to_machine(&h("2f00 0302 0004 6b8000 320f"));
        assert!(!m.machine_unit(&h("2f00 0203 0003 6b8000 320f 08350007"), now));
        assert!(
            machine(&mut m).is_empty(),
            "the ended session is not bound again"
        );
        // a nonnegotiable BIND, or one not LU 6.2's (FM profile 4), is the machine's to refuse
        for (at, byte) in [(9 + 1, 0x01), (9 + 2, 0x04)] {
            let (mut m, now) = up(false);
            let mut other = bind.clone();
            other[at] = byte;
            m.native_to_machine(&other);
            assert!(!m.machine_unit(&h("2f00 0203 0003 6b8000 320f 08350007"), now));
            assert!(
                machine(&mut m).is_empty(),
                "byte {} = {byte:02X}: left alone",
                at - 9
            );
        }
        // the link's end forgets a BIND the machine has not answered: no old BIND after it
        let (mut m, now) = up(false);
        m.native_to_machine(&bind);
        machine(&mut m);
        m.link_down(false);
        m.link_up(false, 521, now);
        assert!(!m.machine_unit(&h("2f00 0203 0003 6b8000 320f 08350007"), now));
        assert!(
            machine(&mut m).is_empty(),
            "nothing given again after the link came back"
        );
    }

    #[test]
    fn an_unbind_either_way_ends_the_session_and_the_circuit_is_closed_after_a_while() {
        // from the machine, answered by the far end
        let (mut m, now) = bound(false);
        m.machine_unit(&h("2f00 fefe 0000 6b8000 3201"), now);
        m.event(1, SessionEvent::Unbind(h("0000 eb8000 32")), now);
        assert_eq!(machine(&mut m), [h("2f00 fefe 0000 eb8000 32")]);
        outs(&mut m);
        // the far end's close: no cleanup
        m.ended(1, now);
        assert!(machine(&mut m).is_empty());
        assert_eq!(m.count(), 0);

        // from the far end, answered by the machine; the far end does not close
        let (mut m, now) = bound(false);
        m.event(1, SessionEvent::Unbind(h("0000 6b8000 3201")), now);
        m.machine_unit(&h("2f00 fefe 0000 eb8000 32"), now);
        let out = outs(&mut m);
        assert!(
            matches!(&out[..], [(1, Out::Event(SessionEvent::Unbind(_)))]),
            "{out:?}"
        );
        m.tick(now + AFTER_END / 2);
        assert!(outs(&mut m).is_empty());
        m.tick(now + AFTER_END + Duration::from_secs(1));
        assert_eq!(outs(&mut m), [(1, Out::Close)]);
        assert_eq!(m.count(), 0);
    }

    #[test]
    fn a_circuit_lost_with_its_session_up_has_the_machine_sent_a_cleanup_unbind() {
        let (mut m, now) = bound(false);
        m.ended(1, now);
        assert_eq!(machine(&mut m), [h("2f00 fefe 0000 6b8000 320f")]);
        assert_eq!(m.count(), 0);
        // the identifier is kept until the machine answers
        m.open(2, 100, "NETB.FAR", now);
        m.event(2, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        assert_eq!(machine(&mut m)[0][2..4], [0xFD, 0xFE]);
        // what the machine still sends on it goes nowhere; its answer frees it
        assert!(m.machine_unit(&h("2e00 fefe 0003 039100 aa"), now));
        assert!(m.machine_unit(&h("2f00 fefe 0000 eb8000 32"), now));
        assert!(outs(&mut m).is_empty());
        m.open(3, 100, "NETB.FAR", now);
        m.event(3, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        assert_eq!(machine(&mut m)[0][2..4], [0xFE, 0xFE]);
    }

    #[test]
    fn events_out_of_place_reset_the_circuit() {
        // information before the BIND
        let (mut m, now) = up(false);
        m.event(
            1,
            SessionEvent::Information {
                expedited: false,
                unit: h("0001 039100 aa"),
            },
            now,
        );
        assert_eq!(outs(&mut m), [(1, Out::Reset(msg::RESET_PROTOCOL))]);
        assert_eq!(m.count(), 0);
        // a second BIND: reset, and the machine's session ended
        let (mut m, now) = bound(false);
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        assert_eq!(outs(&mut m), [(1, Out::Reset(msg::RESET_PROTOCOL))]);
        assert_eq!(machine(&mut m), [h("2f00 fefe 0000 6b8000 320f")]);
        // a BIND result for a session the far end began; a bind_request that is no BIND
        for e in [
            SessionEvent::BindResult {
                accepted: true,
                unit: h(BIND_OK),
            },
            SessionEvent::BindRequest(h("0000 6b8000 3201")),
        ] {
            let (mut m, now) = up(false);
            m.event(1, e, now);
            assert_eq!(outs(&mut m), [(1, Out::Reset(msg::RESET_PROTOCOL))]);
        }
    }

    #[test]
    fn a_circuit_waits_for_the_machines_link_and_not_for_ever() {
        let now = Instant::now();
        let mut m = Mux::new();
        m.open(1, 100, "NETB.FAR", now);
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        assert!(machine(&mut m).is_empty());
        m.regrant(true);
        assert!(outs(&mut m).is_empty());
        // the link comes up: the BIND goes
        m.link_up(false, 521, now);
        assert_eq!(machine(&mut m).len(), 1);
        // another line's never does
        let mut m = Mux::new();
        m.open(1, 100, "NETB.FAR", now);
        m.tick(now + LINK_WAIT + Duration::from_secs(1));
        assert_eq!(outs(&mut m), [(1, Out::Reset(msg::RESET_LOCAL_LINK))]);
        assert_eq!(m.count(), 0);
    }

    #[test]
    fn the_links_end_ends_every_circuit() {
        let (mut m, now) = bound(false);
        m.open(2, 100, "NETB.OTHER", now);
        m.link_down(true);
        assert_eq!(
            outs(&mut m),
            [
                (1, Out::Reset(msg::RESET_LOCAL_LINK)),
                (2, Out::Reset(msg::RESET_LOCAL_LINK))
            ]
        );
        assert_eq!(m.count(), 0);
        // the concentrator gone: there is no one to tell
        let (mut m, _) = bound(false);
        m.link_down(false);
        assert!(outs(&mut m).is_empty());
    }

    #[test]
    fn events_go_within_the_far_ends_credit_and_it_is_granted_again() {
        let now = Instant::now();
        let mut m = Mux::new();
        m.link_up(false, 521, now);
        // the far end takes 30 bytes at first: the BIND's response (28) and no more
        m.open(1, 30, "NETB.FAR", now);
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        let mut rsp = h("2f00 fefe");
        rsp.extend(h(BIND_OK));
        m.machine_unit(&rsp, now);
        m.machine_unit(&h("2e00 fefe 0001 039100 aabbcc"), now);
        // a pacing credit is not counted, but keeps its place
        m.machine_unit(&h("2e00 fefe 0000 830100"), now);
        assert_eq!(outs(&mut m).len(), 1);
        assert_eq!(m.waiting(), 2);
        m.credit(1, 40);
        assert_eq!(outs(&mut m).len(), 2);
        // receiving: the BIND came (28 bytes); half a window later the far end is granted more
        m.regrant(true);
        assert!(outs(&mut m).is_empty());
        m.event(
            1,
            SessionEvent::Information {
                expedited: false,
                unit: [h("0001 039100"), vec![0; 9000]].concat(),
            },
            now,
        );
        m.regrant(false);
        assert!(outs(&mut m).is_empty());
        m.regrant(true);
        assert_eq!(outs(&mut m), [(1, Out::Credit(28 + 9005 + WINDOW))]);
    }

    #[test]
    fn a_session_accepted_before_the_link_has_its_whole_wait_for_the_bind_from_the_link() {
        let now = Instant::now();
        let mut m = Mux::new();
        m.open(1, 100, "NETB.FAR", now);
        // the link comes up just before the circuit would have given up on it
        let link = now + LINK_WAIT - Duration::from_secs(1);
        m.link_up(false, 521, link);
        m.tick(link + Duration::from_secs(2));
        assert!(outs(&mut m).is_empty());
        assert_eq!(m.count(), 1);
        m.tick(link + UNANSWERED + Duration::from_secs(1));
        assert_eq!(outs(&mut m), [(1, Out::Close)]);
    }

    /// A bound session whose far end allows only the BIND's result.
    fn starved() -> (Mux, Instant) {
        let now = Instant::now();
        let mut m = Mux::new();
        m.link_up(false, 521, now);
        m.open(1, 28, "NETB.FAR", now);
        m.event(1, SessionEvent::BindRequest(h(BIND_UNIT)), now);
        let mut rsp = h("2f00 fefe");
        rsp.extend(h(BIND_OK));
        m.machine_unit(&rsp, now);
        machine(&mut m);
        assert_eq!(outs(&mut m).len(), 1);
        (m, now)
    }

    #[test]
    fn a_session_whose_far_end_gives_no_credit_is_reset_after_a_while() {
        let (mut m, now) = starved();
        m.machine_unit(&h("2e00 fefe 0001 039100 aabbcc"), now);
        m.tick(now);
        assert!(outs(&mut m).is_empty());
        assert_eq!(m.waiting(), 1);
        m.tick(now + CREDIT_WAIT + Duration::from_secs(1));
        assert_eq!(outs(&mut m), [(1, Out::Reset(msg::RESET_PROTOCOL))]);
        // the machine's session is ended (a cleanup UNBIND), and nothing waits
        assert_eq!(machine(&mut m).len(), 1);
        assert_eq!(m.waiting(), 0);
        assert_eq!(m.count(), 0);
    }

    #[test]
    fn a_session_with_more_waiting_than_its_share_is_reset_at_once() {
        let (mut m, now) = starved();
        for _ in 0..=SESSION_QUEUE {
            m.machine_unit(&h("2e00 fefe 0001 039100 aabbcc"), now);
        }
        assert_eq!(m.waiting(), SESSION_QUEUE + 1);
        m.tick(now);
        assert_eq!(outs(&mut m), [(1, Out::Reset(msg::RESET_PROTOCOL))]);
        assert_eq!(m.waiting(), 0);
        // credit that comes keeps a session's wait from running out
        let (mut m, now) = starved();
        m.machine_unit(&h("2e00 fefe 0001 039100 aabbcc"), now);
        m.machine_unit(&h("2e00 fefe 0002 039100 aabbcc"), now);
        m.tick(now);
        m.credit(1, 28 + 8);
        assert_eq!(outs(&mut m).len(), 1);
        m.tick(now + CREDIT_WAIT + Duration::from_secs(1));
        assert!(outs(&mut m).is_empty());
    }

    #[test]
    fn the_table_is_full_at_its_limit() {
        let now = Instant::now();
        let mut m = Mux::new();
        for id in 0..MAX_SESSIONS as u64 {
            m.open(id, 100, "NETB.FAR", now);
        }
        assert!(outs(&mut m).is_empty());
        m.open(99, 100, "NETB.FAR", now);
        assert_eq!(outs(&mut m), [(99, Out::Reset(msg::RESET_LOCAL_LINK))]);
        assert_eq!(m.count(), MAX_SESSIONS);
    }
}
