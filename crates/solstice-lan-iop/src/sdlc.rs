//! An SDLC station for the far end of a communications line (a 2666's, a 6152's): a secondary in
//! normal response mode, modulo 8, that speaks only when polled.
//!
//! Frames here are as the line hardware hands them over: the address, the control byte and
//! the information, without flags and without the frame check (the controller makes and takes
//! those).  [`describe`] reads one for a trace; [`Station`] answers them.
//!
//! What the station does: it answers an exchange of identification with its own, a set normal
//! response mode or a disconnect with an unnumbered acknowledgement, a test with the test
//! returned; in normal response mode it takes numbered information frames in order,
//! acknowledges them, and at a poll sends what it has waiting and gives the poll back.  Out
//! of the mode it answers a poll with disconnected mode, and a command it does not know with
//! a frame reject.

use std::collections::VecDeque;

/// The address every station takes.
pub const ALL_STATIONS: u8 = 0xFF;
/// The poll bit of a command, the final bit of a response.
pub const POLL: u8 = 0x10;

// Unnumbered frames' control bytes, the poll/final bit out.
const SNRM: u8 = 0x83;
const DISC: u8 = 0x43;
const UA: u8 = 0x63;
const DM: u8 = 0x0F;
const FRMR: u8 = 0x87;
const XID: u8 = 0xAF;
const TEST: u8 = 0xE3;
const UI: u8 = 0x03;
// Supervisory frames' low four bits.
const RR: u8 = 0x01;
const RNR: u8 = 0x05;
const REJ: u8 = 0x09;

/// Set normal response mode extended: numbers modulo 128, information and supervisory frames
/// with two control bytes.
pub const SNRME: u8 = 0xCF;

/// How many information frames may go unacknowledged: one less than the modulus.
pub const WINDOW: usize = 7;
/// The same, modulo 128.
pub const EXTENDED_WINDOW: usize = 127;

/// A frame's address and control field, read in either modulus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fields<'a> {
    pub address: u8,
    /// The first control byte, the poll/final bit out of an unnumbered one; for an information
    /// frame its low bit is 0, for a supervisory one its low two bits are 01 and the next two
    /// its kind ([RR], [RNR], [REJ] in the low four), for an unnumbered one its low two are 11.
    pub control: u8,
    /// Numbered and supervisory frames' N(R), information frames' N(S).
    pub nr: u8,
    pub ns: u8,
    /// The poll or final bit.
    pub pf: bool,
    pub info: &'a [u8],
}

impl Fields<'_> {
    pub fn information(&self) -> bool {
        self.control & 1 == 0
    }
    pub fn supervisory(&self) -> bool {
        self.control & 3 == 1
    }
    pub fn unnumbered(&self) -> bool {
        self.control & 3 == 3
    }
}

/// `frame` read modulo 8 or (`extended`) modulo 128: unnumbered frames have one control byte in
/// both, the others two in extended mode, the numbers seven bits and the poll/final bit the low
/// bit of the second.  `None` if it is too short.
pub fn fields(frame: &[u8], extended: bool) -> Option<Fields<'_>> {
    let [address, c, rest @ ..] = frame else { return None };
    let (address, c) = (*address, *c);
    if c & 3 == 3 {
        return Some(Fields { address, control: c & !POLL, nr: 0, ns: 0, pf: c & POLL != 0, info: rest });
    }
    if !extended {
        return Some(Fields { address, control: if c & 1 == 0 { 0 } else { c & 0x0F }, nr: c >> 5, ns: c >> 1 & 7, pf: c & POLL != 0, info: rest });
    }
    let [d, info @ ..] = rest else { return None };
    Some(Fields { address, control: if c & 1 == 0 { 0 } else { c & 0x0F }, nr: d >> 1, ns: c >> 1, pf: d & 1 != 0, info })
}

/// A frame in words, for a trace: `c1 I ns=2 nr=5 P 12 bytes`, `ff XID P 70 bytes`.
pub fn describe(frame: &[u8]) -> String {
    describe_in(frame, false)
}

/// [`describe`], the frame read modulo 128 if `extended`.
pub fn describe_in(frame: &[u8], extended: bool) -> String {
    let Some(f) = fields(frame, extended) else {
        return format!("short frame: {} bytes", frame.len());
    };
    let (address, c, info) = (f.address, f.control, f.info);
    let pf = if f.pf { " P/F" } else { "" };
    let kind = if f.information() {
        format!("I ns={} nr={}", f.ns, f.nr)
    } else if f.supervisory() {
        let name = match c & 0x0F {
            RR => "RR",
            RNR => "RNR",
            REJ => "REJ",
            _ => "S?",
        };
        format!("{name} nr={}", f.nr)
    } else {
        match c {
            SNRM => "SNRM".into(),
            SNRME => "SNRME".into(),
            DISC => "DISC".into(),
            UA => "UA".into(),
            DM => "DM".into(),
            FRMR => "FRMR".into(),
            XID => "XID".into(),
            TEST => "TEST".into(),
            UI => "UI".into(),
            other => format!("U? {other:02x}"),
        }
    };
    let bytes = if info.is_empty() { String::new() } else { format!(" {} bytes", info.len()) };
    format!("{address:02x} {kind}{pf}{bytes}")
}

/// A name in the letters, digits and full stop of EBCDIC, as an identification carries it;
/// `None` if it has anything else.
pub fn ebcdic_name(name: &str) -> Option<Vec<u8>> {
    name.bytes()
        .map(|c| match c.to_ascii_uppercase() {
            c @ b'A'..=b'I' => Some(0xC1 + (c - b'A')),
            c @ b'J'..=b'R' => Some(0xD1 + (c - b'J')),
            c @ b'S'..=b'Z' => Some(0xE2 + (c - b'S')),
            c @ b'0'..=b'9' => Some(0xF0 + (c - b'0')),
            b'.' => Some(0x4B),
            _ => None,
        })
        .collect()
}

/// An identification (format 3) for a station that is the other station's like in all but who
/// it is: `theirs` with the node identification `id`, the control point `name` (network and
/// name, `APPN.RMTSYS`) in its network name vector, the secondary's role, and no negotiation
/// error vector.  `None` if `theirs` is not a format 3 identification or the name cannot be
/// written.
pub fn identification_like(theirs: &[u8], id: u32, name: &str) -> Option<Vec<u8>> {
    const NETWORK_NAME: u8 = 0x0E;
    const CP_NAME: u8 = 0xF4;
    const NEGOTIATION_ERROR: u8 = 0x22;
    let name = ebcdic_name(name)?;
    // the fixed part ends with the link's own section: its length at 18, counted from there
    let fixed = 18 + usize::from(*theirs.get(18)?);
    if theirs[0] >> 4 != 3 || theirs.len() < fixed || fixed < 20 {
        return None;
    }
    let mut out = theirs[..fixed].to_vec();
    out[2..6].copy_from_slice(&id.to_be_bytes());
    // the link station's role, bits 2 and 3 of the section's first byte: 00 secondary
    out[19] &= !0x30;
    let mut vectors = &theirs[fixed..];
    while let [key, len, rest @ ..] = vectors {
        let data = rest.get(..usize::from(*len))?;
        match (*key, data.first()) {
            (NEGOTIATION_ERROR, _) => {}
            (NETWORK_NAME, Some(&CP_NAME)) => {
                out.extend([NETWORK_NAME, name.len() as u8 + 1, CP_NAME]);
                out.extend(&name);
            }
            _ => out.extend(&vectors[..2 + data.len()]),
        }
        vectors = &rest[data.len()..];
    }
    out[1] = u8::try_from(out.len()).ok()?;
    Some(out)
}

/// A path information unit on SNA's expedited flow: a FID2 transmission header (first half-byte
/// 2) with its expedited flow indicator (byte 0, bit 7) on.
pub fn expedited(info: &[u8]) -> bool {
    info.len() >= 6 && info[0] >> 4 == 2 && info[0] & 1 != 0
}

/// `info` into `waiting` behind the expedited units at its head and ahead of the rest: an
/// expedited unit (a pacing response, say) does not wait behind a file's worth of normal flow;
/// anything else goes at the end.  Nothing waiting has its sequence number yet.
pub fn ahead(waiting: &mut VecDeque<Vec<u8>>, info: Vec<u8>) {
    if expedited(&info) {
        let at = waiting.iter().take_while(|w| expedited(w)).count();
        waiting.insert(at, info);
    } else {
        waiting.push_back(info);
    }
}

/// A secondary station.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Station {
    /// The station's address.
    pub address: u8,
    /// What it sends as its identification (the information field of its XID).
    pub identification: Vec<u8>,
    /// In normal response mode: a SNRM taken and no DISC since.
    pub connected: bool,
    /// Busy: it answers a poll with receive not ready, takes no information and sends none.
    pub busy: bool,
    /// The number of the next information frame it sends.
    vs: u8,
    /// The number of the next information frame it expects.
    vr: u8,
    /// Sent and not yet acknowledged, oldest first, the first one's number `va`.
    unacknowledged: VecDeque<Vec<u8>>,
    va: u8,
    /// Waiting to be sent.
    waiting: VecDeque<Vec<u8>>,
    /// Information taken from the line, in order.
    pub taken: VecDeque<Vec<u8>>,
    /// The identification the other station sent last.
    pub identified: Option<Vec<u8>>,
    /// In extended mode: the mode set by a SNRME, numbers modulo 128.
    extended: bool,
}

impl Station {
    pub fn new(address: u8, identification: Vec<u8>) -> Station {
        Station { address, identification, connected: false, busy: false, vs: 0, vr: 0, unacknowledged: VecDeque::new(), va: 0, waiting: VecDeque::new(), taken: VecDeque::new(), identified: None, extended: false }
    }

    /// Whether the mode set is the extended one (SNRME): numbers modulo 128.
    pub fn extended(&self) -> bool {
        self.extended
    }

    /// The numbers' modulus less one.
    fn mask(&self) -> u8 {
        if self.extended { 0x7F } else { 7 }
    }

    /// How many information frames may go unacknowledged: the modulus less one, and in extended
    /// mode no more than the other station said it takes (its identification's maximum, byte
    /// 27 of a format 3 one) if it said.
    pub fn window(&self) -> usize {
        if !self.extended {
            return WINDOW;
        }
        match self.identified.as_deref() {
            Some(id) if id.len() > 27 && id[0] >> 4 == 3 && id[27] & 0x7F != 0 => usize::from(id[27] & 0x7F),
            _ => EXTENDED_WINDOW,
        }
    }

    /// An information frame numbered `vs`, acknowledging `vr`, without the final bit.
    fn numbered(&self, info: &[u8]) -> Vec<u8> {
        let mut out = if self.extended {
            vec![self.address, self.vs << 1, self.vr << 1]
        } else {
            vec![self.address, self.vr << 5 | self.vs << 1]
        };
        out.extend_from_slice(info);
        out
    }

    /// A supervisory response of kind `s` acknowledging `vr`, with the final bit.
    fn supervisory(&self, s: u8) -> Vec<u8> {
        if self.extended { vec![self.address, s, self.vr << 1 | 1] } else { vec![self.address, self.vr << 5 | s | POLL] }
    }

    /// A frame reject's information: the control field rejected, the station's numbers, why.
    fn rejection(&self, frame: &[u8], why: u8) -> Vec<u8> {
        if self.extended {
            // the rejected control field in two bytes: an unnumbered frame's is one byte even in
            // extended mode (the second is then zero), a numbered or supervisory frame's two
            let second = if frame[1] & 3 == 3 { 0 } else { frame.get(2).copied().unwrap_or(0) };
            vec![frame[1], second, self.vs << 1, self.vr << 1, why]
        } else {
            vec![frame[1], self.vr << 5 | self.vs << 1, why]
        }
    }

    /// Information to send at the next poll.
    pub fn send(&mut self, info: Vec<u8>) {
        self.waiting.push_back(info);
    }

    /// Information to send at the next poll, ahead of what waits unless it is expedited too
    /// ([`ahead`]).
    pub fn send_expedited(&mut self, info: Vec<u8>) {
        ahead(&mut self.waiting, info);
    }

    /// Information sent or waiting that the other station has not acknowledged.
    pub fn outstanding(&self) -> usize {
        self.unacknowledged.len() + self.waiting.len()
    }

    fn reset(&mut self) {
        (self.vs, self.vr, self.va) = (0, 0, 0);
        self.unacknowledged.clear();
    }

    /// The other station acknowledges up to `nr`; `false` if `nr` is no number it could
    /// acknowledge.
    fn acknowledged(&mut self, nr: u8) -> bool {
        let n = usize::from(nr.wrapping_sub(self.va) & self.mask());
        if n > self.unacknowledged.len() {
            return false;
        }
        self.unacknowledged.drain(..n);
        self.va = nr;
        true
    }

    /// A frame from the line: the frames the station answers with, in order (none unless the
    /// frame is for it and polls).
    pub fn frame(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        let Some(f) = fields(frame, self.extended) else { return Vec::new() };
        if f.address != self.address && f.address != ALL_STATIONS {
            return Vec::new();
        }
        let (c, polled, info) = (f.control, f.pf, f.info);
        let own = self.address;
        let answer = |control: u8, info: &[u8]| [&[own, control | if polled { POLL } else { 0 }], info].concat();
        // Unnumbered: the link's own commands.
        if f.unnumbered() {
            let one = match c {
                XID => {
                    self.identified = Some(info.to_vec());
                    answer(XID, &self.identification.clone())
                }
                TEST => answer(TEST, info),
                SNRM | SNRME => {
                    self.reset();
                    (self.connected, self.extended) = (true, c == SNRME);
                    answer(UA, &[])
                }
                DISC => {
                    let was = std::mem::take(&mut self.connected);
                    // out of the mode, frames are read modulo 8 again until a SNRME
                    self.extended = false;
                    self.reset();
                    answer(if was { UA } else { DM }, &[])
                }
                UI => return Vec::new(),
                _ if self.connected => answer(FRMR, &self.rejection(frame, 0x01)),
                _ => answer(DM, &[]),
            };
            return if polled { vec![one] } else { Vec::new() };
        }
        if !self.connected {
            return if polled { vec![answer(DM, &[])] } else { Vec::new() };
        }
        // Numbered and supervisory frames: both acknowledge.
        if !self.acknowledged(f.nr) {
            return vec![answer(FRMR, &self.rejection(frame, 0x08))];
        }
        let mut rejected = false;
        if f.information() {
            if self.busy {
                // not taken: the other station sends it again when the station is ready
            } else if f.ns == self.vr {
                self.vr = (self.vr + 1) & self.mask();
                self.taken.push_back(info.to_vec());
            } else {
                rejected = true;
            }
        } else if c == REJ {
            // sent again from the one asked for
            while let Some(f) = self.unacknowledged.pop_back() {
                self.waiting.push_front(f);
            }
            self.vs = self.va;
        }
        if !polled {
            return Vec::new();
        }
        // A poll is the primary's checkpoint: the station's last turn ended with a final, so what
        // its N(R) leaves unacknowledged was lost on the way, and goes again from N(R).  (MEASURED
        // 12-11: a B10 polling with N(R) behind the station's V(S), never REJ, for 280 s.)
        while let Some(f) = self.unacknowledged.pop_back() {
            self.waiting.push_front(f);
        }
        self.vs = self.va;
        // The poll: what waits goes out, the last frame giving the poll back.
        let mut out = Vec::new();
        let other_busy = c == RNR;
        while !rejected && !other_busy && !self.busy && self.unacknowledged.len() < self.window() {
            let Some(info) = self.waiting.pop_front() else { break };
            out.push(self.numbered(&info));
            self.vs = (self.vs + 1) & self.mask();
            self.unacknowledged.push_back(info);
        }
        match out.last_mut() {
            Some(last) if self.extended => last[2] |= 1,
            Some(last) => last[1] |= POLL,
            None => out.push(self.supervisory(if self.busy { RNR } else if rejected { REJ } else { RR })),
        }
        out
    }
}

/// A secondary's request to be disconnected (a response).
const RD: u8 = 0x43;

/// What a [`Primary`] tells its user of, in the order it happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told {
    /// The secondary's identification, answering the primary's.
    Identification(Vec<u8>),
    /// The secondary took the mode: information can go.
    Up,
    /// The mode is ended: the secondary said so (disconnected mode, a frame reject) or
    /// stopped answering.
    Down,
}

/// What the command out, with its poll bit, asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Identification,
    Mode,
    Disconnect,
    Poll,
}

/// A primary station: the near end of a line whose far end is a secondary.  It sends the
/// link's commands and polls the secondary in turn, one poll out at a time; the secondary
/// answers only then, the last frame of its answer carrying the final bit.  Its user asks for
/// an exchange of identification, the mode set or ended, and gives information; it calls
/// [`Primary::tick`] now and then for what to send, and hands each frame from the line to
/// [`Primary::frame`].  Times are in nanoseconds, from any origin.
#[derive(Clone, Debug)]
pub struct Primary {
    /// The secondary's address.
    pub address: u8,
    /// In normal response mode: the secondary took a SNRM and has not left the mode since.
    pub connected: bool,
    /// The secondary said it is busy.
    pub other_busy: bool,
    vs: u8,
    vr: u8,
    unacknowledged: VecDeque<Vec<u8>>,
    va: u8,
    waiting: VecDeque<Vec<u8>>,
    /// Information taken from the secondary, in order.
    pub taken: VecDeque<Vec<u8>>,
    /// A frame out of order came since the last poll: the next poll asks again from it.
    rejected: bool,
    /// The poll out, and when it was sent or the secondary last heard.
    out: Option<Asked>,
    since: u64,
    retries: u32,
    /// A frame of the answer to the command out has come: its first, not only its last, is in.
    answering: bool,
    /// When the first command the secondary has not answered went: no frame heard since.
    unanswered_since: Option<u64>,
    /// A poll went unanswered: the next asks with a supervisory frame only (a checkpoint), and
    /// the N(R) of its answer says which information frames go again -- never sent blind, as the
    /// secondary may have taken them and lost only its answer.
    checkpoint: bool,
    /// Asked for and not yet sent: an identification (the primary's), the mode, its end.
    identifying: Option<Vec<u8>>,
    setting: bool,
    ending: bool,
    /// A SNRM the secondary refused goes again no sooner than this.
    pause: u64,
    /// The last exchange carried information one way or the other.
    carried: bool,
    pub told: VecDeque<Told>,
    /// The frames sent before an acknowledgement is needed: [`WINDOW`], or fewer when the
    /// secondary takes fewer (its identification's MAXIN).
    pub window: usize,
}

impl Primary {
    /// How long a poll waits for the final answer, counted from the last frame heard: three
    /// seconds (a full window of long frames each way takes about two at 19,200 bps).
    pub const T: u64 = 3_000_000_000;
    /// How long an identification (XID) poll waits for its answer: a third of a second.  The
    /// answer is short and comes at once (MEASURED on V1R1: 9 ms), and a station that has
    /// identified itself gives its line up if the mode is not set within about 1.5 s (MEASURED
    /// on V1R1), so a poll whose answer crossed another frame is not left a full `T`.
    pub const T_IDENTIFICATION: u64 = 330_000_000;
    /// How long a command (a SNRM, a DISC, a poll) waits for its answer to begin: a third of a
    /// second, as `T_IDENTIFICATION`.  A secondary answers at once (MEASURED on V1R1: UA and RR
    /// within 230 ms, the emulator's time) and one left silent drops DTR after about 1.5 s, so a
    /// command lost on the way (a serial pseudowire over UDP loses datagrams) is sent again well
    /// before that; once a frame of the answer is in, the answer has `T` from its last frame.
    pub const T_ANSWER: u64 = 330_000_000;
    /// How long a begun answer may go quiet before the command is sent again: 700 ms.  The
    /// secondary sends its frames back to back (a long frame takes about 110 ms at 19,200 bps), so
    /// a longer silence is a lost frame -- most often the one with the final bit -- and the
    /// secondary, its turn given back, drops DTR after about 1.5 s of silence.
    pub const T_GAP: u64 = 700_000_000;
    /// How many times a poll goes unanswered before the secondary is taken for gone.
    pub const N: u32 = 8;
    /// How long a quiet line waits between polls: 20 milliseconds.
    pub const IDLE: u64 = 20_000_000;
    /// How long a SNRM the secondary refused waits before it goes again: half a second.
    pub const AGAIN: u64 = 500_000_000;

    pub fn new(address: u8) -> Primary {
        Primary { address, connected: false, other_busy: false, vs: 0, vr: 0, unacknowledged: VecDeque::new(), va: 0, waiting: VecDeque::new(), taken: VecDeque::new(), rejected: false, out: None, since: 0, retries: 0, answering: false, unanswered_since: None, checkpoint: false, identifying: None, setting: false, ending: false, pause: 0, carried: false, told: VecDeque::new(), window: WINDOW }
    }

    /// Information to send at the next poll.
    pub fn send(&mut self, info: Vec<u8>) {
        self.waiting.push_back(info);
    }

    /// Information to send at the next poll, ahead of what waits unless it is expedited too
    /// ([`ahead`]).
    pub fn send_expedited(&mut self, info: Vec<u8>) {
        ahead(&mut self.waiting, info);
    }

    /// Information sent or waiting that the secondary has not acknowledged.
    pub fn outstanding(&self) -> usize {
        self.unacknowledged.len() + self.waiting.len()
    }

    /// An identification of the primary's is out or about to go: an XID from the line now is
    /// the answer to it, not one the other end sent of its own accord.
    pub fn asking_identification(&self) -> bool {
        self.out == Some(Asked::Identification) || self.identifying.is_some()
    }

    /// Exchange identification: `info` is the primary's; the secondary's comes back as
    /// [`Told::Identification`].
    pub fn identify(&mut self, info: Vec<u8>) {
        self.identifying = Some(info);
    }

    /// Set the mode: a SNRM, sent again until the secondary takes it ([`Told::Up`]).
    pub fn connect(&mut self) {
        (self.setting, self.ending) = (true, false);
    }

    /// End the mode: a DISC.  Nothing is told: the user asked.
    pub fn disconnect(&mut self) {
        (self.connected, self.setting, self.ending) = (false, false, true);
        self.reset();
    }

    fn reset(&mut self) {
        (self.vs, self.vr, self.va) = (0, 0, 0);
        self.unacknowledged.clear();
        (self.other_busy, self.rejected) = (false, false);
    }

    fn down(&mut self) {
        // in the mode, or asking for it (a SNRM the secondary never answered): either way the
        // user is told, and what waited for the mode is dropped with it
        let setting = std::mem::take(&mut self.setting);
        if std::mem::take(&mut self.connected) || setting {
            self.told.push_back(Told::Down);
            self.waiting.clear();
        }
        self.reset();
    }

    /// What is unacknowledged goes again, from the number the secondary expects.
    fn back(&mut self) {
        while let Some(f) = self.unacknowledged.pop_back() {
            self.waiting.push_front(f);
        }
        self.vs = self.va;
    }

    /// A frame from the secondary.
    pub fn frame(&mut self, frame: &[u8], now: u64) {
        let [address, control, info @ ..] = frame else { return };
        if *address != self.address && *address != ALL_STATIONS {
            return;
        }
        let (c, last) = (*control, control & POLL != 0);
        (self.since, self.answering, self.unanswered_since) = (now, true, None);
        if c & 3 == 3 {
            match c & !POLL {
                XID => self.told.push_back(Told::Identification(info.to_vec())),
                UA if self.out == Some(Asked::Mode) => {
                    self.reset();
                    (self.connected, self.setting) = (true, false);
                    self.told.push_back(Told::Up);
                }
                // refused while the mode is asked for: asked again after a pause
                DM if self.out == Some(Asked::Mode) => self.pause = now + Self::AGAIN,
                DM | FRMR => self.down(),
                RD => {
                    self.down();
                    self.ending = true;
                }
                _ => {}
            }
        } else if self.connected {
            let nr = c >> 5;
            let n = usize::from(nr.wrapping_sub(self.va) & 7);
            if n <= self.unacknowledged.len() {
                self.unacknowledged.drain(..n);
                self.va = nr;
            }
            if c & 1 == 0 {
                self.carried = true;
                if c >> 1 & 7 == self.vr {
                    self.vr = (self.vr + 1) & 7;
                    self.taken.push_back(info.to_vec());
                } else {
                    self.rejected = true;
                }
            } else {
                self.other_busy = c & 0x0F == RNR;
            }
        }
        if last {
            // the answer is complete: what it did not acknowledge goes again at the next poll
            (self.out, self.retries, self.checkpoint) = (None, 0, false);
            self.back();
        }
    }

    fn command(&mut self, address: u8, control: u8, info: &[u8], asked: Asked, now: u64) -> Vec<Vec<u8>> {
        (self.out, self.since, self.answering) = (Some(asked), now, false);
        self.unanswered_since.get_or_insert(now);
        vec![[&[address, control | POLL][..], info].concat()]
    }

    /// The station's timer, to be looked at now and then: the frames to send, in order.
    pub fn tick(&mut self, now: u64) -> Vec<Vec<u8>> {
        if let Some(asked) = self.out {
            let t = match asked {
                Asked::Identification => Self::T_IDENTIFICATION,
                _ if !self.answering => Self::T_ANSWER,
                _ => Self::T_GAP,
            };
            if now.saturating_sub(self.since) < t {
                return Vec::new();
            }
            self.out = None;
            self.retries += 1;
            // a command is sent again sooner than `T`, so the secondary is gone after `N` times `T`
            // of silence, not after `N` commands
            let silent = now.saturating_sub(self.unanswered_since.unwrap_or(now));
            let gone = if asked == Asked::Identification { self.retries > Self::N } else { silent >= Self::T * u64::from(Self::N) };
            if gone {
                self.retries = 0;
                self.down();
                return Vec::new();
            }
            if asked == Asked::Poll {
                self.checkpoint = true;
            }
        }
        if std::mem::take(&mut self.ending) {
            return self.command(self.address, DISC, &[], Asked::Disconnect, now);
        }
        if let Some(info) = self.identifying.take() {
            return self.command(ALL_STATIONS, XID, &info, Asked::Identification, now);
        }
        if self.setting {
            if now < self.pause {
                return Vec::new();
            }
            return self.command(self.address, SNRM, &[], Asked::Mode, now);
        }
        if !self.connected {
            return Vec::new();
        }
        if !self.checkpoint && !self.carried && !self.rejected && (self.waiting.is_empty() || self.other_busy) && now.saturating_sub(self.since) < Self::IDLE {
            return Vec::new();
        }
        let mut out = Vec::new();
        while !self.checkpoint && !self.other_busy && !self.rejected && self.unacknowledged.len() < self.window {
            let Some(info) = self.waiting.pop_front() else { break };
            out.push([&[self.address, self.vr << 5 | self.vs << 1][..], &info].concat());
            self.vs = (self.vs + 1) & 7;
            self.unacknowledged.push_back(info);
        }
        self.carried = !out.is_empty();
        match out.last_mut() {
            Some(last) => last[1] |= POLL,
            // after a frame out of order, RR P with N(R) at the gap: the secondary sends again
            // from there.  Never REJ: a B10's 6152 line refuses it as a command it does not
            // implement (FRMR W, MEASURED 12-11) -- REJ is optional in SDLC.
            None => out.push(vec![self.address, self.vr << 5 | RR | POLL]),
        }
        self.rejected = false;
        (self.out, self.since, self.answering) = (Some(Asked::Poll), now, false);
        self.unanswered_since.get_or_insert(now);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn station() -> Station {
        Station::new(0xC1, vec![0x32, 0x04, 0xAA, 0xBB])
    }

    #[test]
    fn identification_is_exchanged_before_the_mode_is_set() {
        let mut s = station();
        assert_eq!(s.frame(&[0xFF, 0xBF, 1, 2, 3]), vec![vec![0xC1, 0xBF, 0x32, 0x04, 0xAA, 0xBB]]);
        assert_eq!(s.identified, Some(vec![1, 2, 3]));
        assert_eq!(s.frame(&[0xC2, 0xBF]), Vec::<Vec<u8>>::new(), "another station's frame");
        assert_eq!(s.frame(&[0xC1, 0x11]), vec![vec![0xC1, 0x1F]], "a poll before the mode is set: disconnected mode");
    }

    #[test]
    fn the_mode_is_set_and_ended() {
        let mut s = station();
        assert_eq!(s.frame(&[0xC1, 0x93]), vec![vec![0xC1, 0x73]]);
        assert!(s.connected);
        assert_eq!(s.frame(&[0xC1, 0x11]), vec![vec![0xC1, 0x11]], "receive ready for receive ready");
        assert_eq!(s.frame(&[0xC1, 0x53]), vec![vec![0xC1, 0x73]]);
        assert!(!s.connected);
        assert_eq!(s.frame(&[0xC1, 0x53]), vec![vec![0xC1, 0x1F]]);
    }

    #[test]
    fn information_is_taken_in_order_and_acknowledged() {
        let mut s = station();
        s.frame(&[0xC1, 0x93]);
        assert_eq!(s.frame(&[0xC1, 0x00, 7]), Vec::<Vec<u8>>::new(), "no poll, no answer");
        assert_eq!(s.frame(&[0xC1, 0x12, 8]), vec![vec![0xC1, 0x51]], "two taken: receive ready, nr 2");
        assert_eq!(s.frame(&[0xC1, 0x16, 9]), vec![vec![0xC1, 0x59]], "number 3 for 2: reject, nr 2");
        assert_eq!(s.taken, [vec![7], vec![8]]);
    }

    #[test]
    fn what_waits_is_sent_at_a_poll_and_kept_until_acknowledged() {
        let mut s = station();
        s.frame(&[0xC1, 0x93]);
        s.send(vec![1]);
        s.send(vec![2]);
        assert_eq!(s.frame(&[0xC1, 0x11]), vec![vec![0xC1, 0x00, 1], vec![0xC1, 0x12, 2]]);
        assert_eq!(s.outstanding(), 2);
        assert_eq!(s.frame(&[0xC1, 0x31]), vec![vec![0xC1, 0x12, 2]], "one acknowledged: the poll's N(R) is a checkpoint, the other goes again");
        assert_eq!(s.outstanding(), 1);
        assert_eq!(s.frame(&[0xC1, 0x39]), vec![vec![0xC1, 0x12, 2]], "rejected from 1: sent again");
        assert_eq!(s.frame(&[0xC1, 0x51]), vec![vec![0xC1, 0x11]]);
        assert_eq!(s.outstanding(), 0);
        assert_eq!(s.frame(&[0xC1, 0xF1])[0][1], 0x97, "an acknowledgement of nothing sent: frame reject");
    }

    #[test]
    fn a_busy_station_takes_nothing_and_says_so() {
        let mut s = station();
        s.frame(&[0xC1, 0x93]);
        s.busy = true;
        s.send(vec![1]);
        assert_eq!(s.frame(&[0xC1, 0x10, 7]), vec![vec![0xC1, 0x15]], "receive not ready, nr 0");
        assert!(s.taken.is_empty());
        s.busy = false;
        assert_eq!(s.frame(&[0xC1, 0x10, 7]), vec![vec![0xC1, 0x30, 1]], "taken now, and its own sent");
    }

    #[test]
    fn no_more_than_the_window_goes_unacknowledged() {
        let mut s = station();
        s.frame(&[0xC1, 0x93]);
        for k in 0..9 {
            s.send(vec![k]);
        }
        assert_eq!(s.frame(&[0xC1, 0x11]).len(), WINDOW);
        let more = s.frame(&[0xC1, 0xF1]);
        assert_eq!(more, vec![vec![0xC1, 0x0E, 7], vec![0xC1, 0x10, 8]], "numbers 7 and 0");
    }

    #[test]
    fn an_identification_is_made_like_the_other_station_s() {
        let theirs: Vec<u8> = [
            &[0x32, 0x2B, 0x05, 0x60, 0x32, 0x32, 0, 0, 0, 0xB4, 0xC0, 0, 0, 0, 0, 0x80, 0x01, 0x01, 0x0B, 0x30, 0, 0x02, 0x09, 0, 0, 0, 0, 0x07, 0][..],
            &[0x0E, 0x05, 0xF4, 0xC1, 0x4B, 0xC2, 0xF1],
            &[0x10, 0x02, 0xAA, 0xBB],
            &[0x22, 0x01, 0x00],
        ]
        .concat();
        let ours = identification_like(&theirs, 0x0560_0001, "appn.rmtsys").unwrap();
        assert_eq!(ours[..29], [0x32, 0x2F, 0x05, 0x60, 0x00, 0x01, 0, 0, 0, 0xB4, 0xC0, 0, 0, 0, 0, 0x80, 0x01, 0x01, 0x0B, 0x00, 0, 0x02, 0x09, 0, 0, 0, 0, 0x07, 0]);
        assert_eq!(ours[29..], [0x0E, 0x0C, 0xF4, 0xC1, 0xD7, 0xD7, 0xD5, 0x4B, 0xD9, 0xD4, 0xE3, 0xE2, 0xE8, 0xE2, 0x10, 0x02, 0xAA, 0xBB]);
        assert_eq!(identification_like(&theirs[..10], 1, "A"), None);
        assert_eq!(identification_like(&theirs, 1, "a b"), None);
    }

    /// A primary for the secondary 0xC1 with the mode set, at time 0.
    fn primary() -> Primary {
        let mut p = Primary::new(0xC1);
        p.connect();
        assert_eq!(p.tick(0), [vec![0xC1, 0x93]]);
        p.frame(&[0xC1, 0x73], 0);
        assert_eq!(p.told.pop_front(), Some(Told::Up));
        p
    }

    #[test]
    fn an_unanswered_identification_waits_a_third_of_a_second_not_a_poll_s_three() {
        let mut p = Primary::new(0xC1);
        p.identify(vec![0x32, 0x10]);
        p.connect();
        assert_eq!(p.tick(0), [vec![0xFF, 0xBF, 0x32, 0x10]]);
        assert!(p.tick(Primary::T_IDENTIFICATION - 1).is_empty(), "still waiting");
        assert_eq!(p.tick(Primary::T_IDENTIFICATION), [vec![0xC1, 0x93]], "then the mode is set");
    }

    #[test]
    fn a_primary_identifies_itself_then_sets_the_mode() {
        let mut p = Primary::new(0xC1);
        assert!(p.tick(0).is_empty(), "nothing asked, nothing sent");
        p.identify(vec![0x32, 0x10]);
        p.connect();
        assert!(p.asking_identification(), "asked for, not yet sent");
        assert_eq!(p.tick(0), [vec![0xFF, 0xBF, 0x32, 0x10]], "the identification first, to every station");
        assert!(p.asking_identification(), "out");
        assert!(p.tick(1).is_empty(), "one poll out at a time");
        p.frame(&[0xC1, 0xBF, 0x32, 0x00], 2);
        assert_eq!(p.told.pop_front(), Some(Told::Identification(vec![0x32, 0x00])));
        assert!(!p.asking_identification(), "answered");
        assert_eq!(p.tick(3), [vec![0xC1, 0x93]]);
        p.frame(&[0xC1, 0x1F], 4);
        assert!(!p.connected && p.tick(5).is_empty(), "refused: asked again after a pause");
        assert_eq!(p.tick(4 + Primary::AGAIN), [vec![0xC1, 0x93]]);
        p.frame(&[0xC1, 0x73], 6);
        assert!(p.connected);
        assert_eq!(p.told.pop_front(), Some(Told::Up));
    }

    #[test]
    fn a_primary_polls_and_carries_information_both_ways() {
        let mut p = primary();
        p.send(vec![1]);
        p.send(vec![2]);
        assert_eq!(p.tick(1), [vec![0xC1, 0x00, 1], vec![0xC1, 0x12, 2]], "the last frame polls");
        assert_eq!(p.outstanding(), 2);
        // the secondary's answer: one of its own, acknowledging both, with the final bit
        p.frame(&[0xC1, 0x50, 9], 2);
        assert_eq!(p.outstanding(), 0);
        assert_eq!(p.taken, [vec![9]]);
        assert_eq!(p.tick(3), [vec![0xC1, 0x31]], "information came: polled again at once, nr 1");
        p.frame(&[0xC1, 0x51], 4);
        assert!(p.tick(5).is_empty(), "a quiet exchange: the next poll waits");
        assert_eq!(p.tick(4 + Primary::IDLE), [vec![0xC1, 0x31]]);
    }

    #[test]
    fn a_primary_sends_again_what_the_final_answer_does_not_acknowledge() {
        let mut p = primary();
        p.send(vec![1]);
        p.send(vec![2]);
        p.tick(1);
        p.frame(&[0xC1, 0x31], 2);
        assert_eq!(p.outstanding(), 1);
        assert_eq!(p.tick(3), [vec![0xC1, 0x12, 2]], "number 1 again");
        // out of order from the secondary: the next poll asks again from the gap, as RR (not REJ)
        p.frame(&[0xC1, 0x54, 7], 4);
        assert_eq!(p.tick(5), [vec![0xC1, 0x11]], "RR nr 0, poll");
        assert!(p.taken.is_empty());
    }

    #[test]
    fn a_secondary_that_stops_answering_is_taken_for_gone() {
        let mut p = primary();
        let first = Primary::IDLE;
        let mut now = first;
        assert_eq!(p.tick(now), [vec![0xC1, 0x11]]);
        while now + Primary::T_ANSWER - first < Primary::T * u64::from(Primary::N) {
            assert!(p.tick(now + Primary::T_ANSWER - 1).is_empty());
            now += Primary::T_ANSWER;
            assert_eq!(p.tick(now), [vec![0xC1, 0x11]], "asked again");
            assert!(p.connected);
        }
        p.tick(now + Primary::T_ANSWER);
        assert!(!p.connected);
        assert_eq!(p.told.pop_front(), Some(Told::Down));
    }

    #[test]
    fn a_mode_never_taken_is_told_as_down_and_what_waited_is_dropped() {
        let mut p = Primary::new(0xC1);
        p.connect();
        p.send(vec![1, 2, 3]);
        let mut now = 0;
        assert_eq!(p.tick(now), [vec![0xC1, 0x93]], "SNRM");
        while p.told.is_empty() && now < Primary::T * u64::from(Primary::N + 2) {
            now += Primary::T_ANSWER;
            p.tick(now);
        }
        assert_eq!(p.told.pop_front(), Some(Told::Down));
        assert!(!p.connected && p.outstanding() == 0);
        assert!(p.tick(now + Primary::T).is_empty(), "the SNRM is not sent again");
    }

    #[test]
    fn a_station_sends_again_from_the_n_r_of_a_poll() {
        let mut s = Station::new(0xC1, vec![]);
        assert_eq!(s.frame(&[0xC1, 0x93]), [vec![0xC1, 0x73]], "SNRM, UA");
        s.send(vec![7]);
        assert_eq!(s.frame(&[0xC1, 0x11]), [vec![0xC1, 0x10, 7]], "I ns=0 with the final");
        // lost on the way: the primary polls again with N(R) 0
        assert_eq!(s.frame(&[0xC1, 0x11]), [vec![0xC1, 0x10, 7]], "sent again");
        // taken this time
        assert_eq!(s.frame(&[0xC1, 0x31]), [vec![0xC1, 0x11]], "acknowledged: RR");
        assert_eq!(s.outstanding(), 0);
    }

    #[test]
    fn an_information_frame_whose_acknowledgement_is_lost_is_not_sent_again_blind() {
        let mut p = primary();
        p.send(vec![1, 2, 3]);
        let now = Primary::IDLE;
        assert_eq!(p.tick(now), [vec![0xC1, 0x10, 1, 2, 3]], "I ns=0 with the poll");
        // the secondary takes it; its RR F nr=1 is lost on the way
        let late = now + Primary::T_ANSWER;
        assert_eq!(p.tick(late), [vec![0xC1, 0x11]], "a checkpoint: RR P, not the frame again");
        p.frame(&[0xC1, 0x31], late + 5);
        assert!(p.unacknowledged.is_empty() && p.waiting.is_empty(), "acknowledged by the checkpoint's answer");
        assert_eq!(p.tick(late + 5 + Primary::IDLE), [vec![0xC1, 0x11]], "only a poll: nothing went again");
    }

    #[test]
    fn a_checkpoint_sends_again_what_the_secondary_did_not_take() {
        let mut p = primary();
        p.send(vec![1]);
        assert_eq!(p.tick(Primary::IDLE), [vec![0xC1, 0x10, 1]]);
        let late = Primary::IDLE + Primary::T_ANSWER;
        assert_eq!(p.tick(late), [vec![0xC1, 0x11]]);
        p.frame(&[0xC1, 0x11], late + 5); // nr=0: the frame was lost
        assert_eq!(p.tick(late + 5), [vec![0xC1, 0x10, 1]], "then it goes again");
    }

    #[test]
    fn a_lost_snrm_is_sent_again_soon() {
        let mut p = Primary::new(0xC1);
        p.connect();
        assert_eq!(p.tick(0), [vec![0xC1, 0x93]]);
        assert!(p.tick(Primary::T_ANSWER - 1).is_empty());
        assert_eq!(p.tick(Primary::T_ANSWER), [vec![0xC1, 0x93]], "no UA: the SNRM again");
        p.frame(&[0xC1, 0x73], Primary::T_ANSWER + 5);
        assert_eq!(p.told.pop_front(), Some(Told::Up));
    }

    #[test]
    fn a_lost_poll_is_sent_again_soon_and_a_begun_answer_has_t_gap_from_its_last_frame() {
        let mut p = primary();
        let now = Primary::IDLE;
        assert_eq!(p.tick(now), [vec![0xC1, 0x11]]);
        assert!(p.tick(now + Primary::T_ANSWER - 1).is_empty());
        assert_eq!(p.tick(now + Primary::T_ANSWER), [vec![0xC1, 0x11]], "no answer begun: polled again");
        // an answer begins (an information frame, no final bit): it has T from that frame
        let at = now + Primary::T_ANSWER + 10;
        p.frame(&[0xC1, 0x00, 1, 2, 3], at);
        assert!(p.tick(at + Primary::T_GAP - 1).is_empty(), "the answer is still coming");
        assert_eq!(p.tick(at + Primary::T_GAP).len(), 1, "its final lost: polled again");
    }

    #[test]
    fn a_primary_ends_the_mode_or_hears_it_ended() {
        let mut p = primary();
        p.disconnect();
        assert_eq!(p.tick(1), [vec![0xC1, 0x53]]);
        p.frame(&[0xC1, 0x73], 2);
        assert!(p.told.is_empty(), "the user asked: nothing told");
        let mut p = primary();
        assert_eq!(p.tick(Primary::IDLE), [vec![0xC1, 0x11]]);
        p.frame(&[0xC1, 0x1F], Primary::IDLE + 1);
        assert_eq!(p.told.pop_front(), Some(Told::Down), "disconnected mode in the mode");
        assert!(p.tick(2 * Primary::IDLE).is_empty(), "not polled out of the mode");
    }

    #[test]
    fn frames_read_in_words() {
        assert_eq!(describe(&[0xFF, 0xBF, 0, 0]), "ff XID P/F 2 bytes");
        assert_eq!(describe(&[0xC1, 0x93]), "c1 SNRM P/F");
        assert_eq!(describe(&[0xC1, 0x54, 1]), "c1 I ns=2 nr=2 P/F 1 bytes");
        assert_eq!(describe(&[0xC1, 0xA1]), "c1 RR nr=5");
    }
}

#[cfg(test)]
mod expedited_tests {
    use super::*;

    #[test]
    fn an_expedited_unit_goes_ahead_of_normal_flow_and_behind_earlier_expedited_ones() {
        let normal = |n: u8| vec![0x2C, 0, 0, 0, 0, n];
        let fast = |n: u8| vec![0x2D, 0, 0, 0, 0, n];
        let mut q = VecDeque::new();
        for u in [normal(1), normal(2), fast(3), normal(4), fast(5)] {
            ahead(&mut q, u);
        }
        assert_eq!(q.iter().map(|u| u[5]).collect::<Vec<_>>(), [3, 5, 1, 2, 4]);
        assert!(!expedited(&[0x2D, 0, 0]), "too short for a transmission header");
        assert!(!expedited(&[0x1D, 0, 0, 0, 0, 0]), "not FID2");
    }
}

#[cfg(test)]
mod extended_tests {
    use super::*;

    fn station() -> Station {
        let mut s = Station::new(0xC1, vec![0x32, 0x04, 0xAA, 0xBB]);
        assert_eq!(s.frame(&[0xC1, 0xDF]), vec![vec![0xC1, 0x73]], "SNRME taken: UA");
        assert!(s.extended());
        s
    }

    #[test]
    fn frames_are_read_with_two_control_bytes() {
        assert_eq!(describe_in(&[0xC1, 0x0A, 0x0B, 1, 2], true), "c1 I ns=5 nr=5 P/F 2 bytes");
        assert_eq!(describe_in(&[0xC1, 0x05, 0xFE], true), "c1 RNR nr=127");
        assert_eq!(describe_in(&[0xC1, 0xDF], true), "c1 SNRME P/F");
        assert_eq!(describe(&[0xC1, 0x0A, 0x0B]), "c1 I ns=5 nr=0 1 bytes", "the same, modulo 8");
    }

    #[test]
    fn information_is_taken_and_answered_modulo_128() {
        let mut s = station();
        assert_eq!(s.frame(&[0xC1, 0x00, 0x00, 7]), Vec::<Vec<u8>>::new(), "no poll, no answer");
        assert_eq!(s.frame(&[0xC1, 0x02, 0x01, 8]), vec![vec![0xC1, 0x01, 0x05]], "two taken: RR nr 2, F");
        assert_eq!(s.frame(&[0xC1, 0x06, 0x01, 9]), vec![vec![0xC1, 0x09, 0x05]], "number 3 for 2: REJ nr 2");
        assert_eq!(s.taken, [vec![7], vec![8]]);
        assert_eq!(s.frame(&[0xC1, 0x01, 0x01]), vec![vec![0xC1, 0x01, 0x05]], "an RR poll answered");
        assert_eq!(s.frame(&[0xC1, 0x01, 0x03])[0][1], 0x87 | POLL, "an acknowledgement of nothing sent: FRMR");
    }

    #[test]
    fn a_window_past_seven_goes_and_numbers_pass_seven() {
        let mut s = station();
        for k in 0..40 {
            s.send(vec![k]);
        }
        let out = s.frame(&[0xC1, 0x01, 0x01]);
        assert_eq!(out.len(), 40, "no identification taken: up to 127 go");
        assert_eq!(out[9], vec![0xC1, 9 << 1, 0, 9], "number 9");
        assert_eq!(out[39], vec![0xC1, 39 << 1, 1, 39], "the last gives the final bit");
        assert_eq!(s.frame(&[0xC1, 0x01, 40 << 1 | 1]), vec![vec![0xC1, 0x01, 0x01]]);
        assert_eq!(s.outstanding(), 0);
    }

    #[test]
    fn the_window_is_no_more_than_the_primary_takes() {
        let mut s = Station::new(0xC1, Vec::new());
        let mut theirs = vec![0x32; 29];
        theirs[27] = 28;
        s.frame(&[0xFF, 0xBF, 0x32]);
        s.identified = Some(theirs);
        s.frame(&[0xC1, 0xDF]);
        for k in 0..30 {
            s.send(vec![k]);
        }
        assert_eq!(s.frame(&[0xC1, 0x01, 0x01]).len(), 28);
    }

    #[test]
    fn snrm_after_snrme_goes_back_to_modulo_8() {
        let mut s = station();
        s.frame(&[0xC1, 0x93]);
        assert!(!s.extended());
        s.send(vec![1]);
        assert_eq!(s.frame(&[0xC1, 0x11]), vec![vec![0xC1, 0x10, 1]]);
    }

    #[test]
    fn an_extended_station_rejects_an_unknown_unnumbered_frame_with_five_bytes_and_forgets_the_mode_on_disc() {
        let mut s = Station::new(0xC1, vec![]);
        assert_eq!(s.frame(&[0xC1, 0xDF]), [vec![0xC1, 0x73]], "SNRME, UA");
        let frmr = s.frame(&[0xC1, 0x17]);
        assert_eq!(frmr, [vec![0xC1, 0x97, 0x17, 0x00, 0x00, 0x00, 0x01]]);
        assert_eq!(s.frame(&[0xC1, 0x53]), [vec![0xC1, 0x73]], "DISC, UA");
        assert!(!s.extended());
        assert_eq!(s.frame(&[0xC1, 0x11]), [vec![0xC1, 0x1F]], "a poll out of the mode: DM, modulo 8");
    }

}
