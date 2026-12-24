//! The System/38's communications I/O controller: teleprocessing lines, each at a transmit OU
//! (X'20' for the IOC's first line) and the receive OU eight above it (X'28').
//!
//! The VMC drives a line with a line I/O manager (the primary SDLC station's, here), which
//! keeps the whole of the link protocol: XID, SNRM and UA, the sequence numbers, RR and RNR,
//! the retries.  The controller frames: a write's data is a frame from its address byte on
//! (address, control, information), its length in cmd/resp A-B, and the controller adds the
//! flags and the frame check; a read is ended by the frames that answer a poll.
//!
//! A line with nothing on it: it is woken, initialized, a frame written goes nowhere, and a
//! poll is answered by silence -- the read out on the line ends with the idle time-out.  The
//! line I/O manager then takes the station as not there yet (its delayed contact) and polls
//! again.
//!
//! A line with a far end ([`CommunicationsIoc::connect`], a [`Line`]: the serial pseudowire to
//! another process, or a pair's end in this one) carries [`solstice_lan_iop::line`]'s records,
//! the frames as the controller frames them: a write's frame goes out whole, and the frames that come in end the read out on the
//! line.  The line I/O manager keeps the whole of SDLC; the controller adds nothing to it.  A
//! frame that comes in with no read out on the line is lost, as on a line with no receive
//! active, and so is one past [`MAX_WAITING`] frames waiting for the read.
//!
//! **A read's buffer.**  The frames that answer a poll go into the buffer one after another,
//! each from its address byte on and followed by three bytes: a byte of status (X'00'; the
//! line I/O manager marks a frame it has handled X'80') and the record's length, the frame
//! and these three bytes, high byte first.  FOB +E-F is the count of every byte stored, and the
//! line I/O manager walks the frames back from the buffer's end; FOB +C is zero and the status
//! X'0100' [I: the primary's #TPLISIN, #TPLXID2 and #TPLIOS read them so; the frame's
//! information is the count less five].  A read ends at the frame with the final bit, or, the
//! idle time out, with the frames come in so far.  A frame that does not fit what is left of
//! the buffer waits for the next read [I].
//!
//! The commands, as the VMC issues them (each one traced; any other stops the run, named):
//!
//! | OU | command | the VMC's use | the unit |
//! |---|---|---|---|
//! | the IOC's first | 0C | the wake-up: cmd/resp A-C its register numbers | completes |
//! | the IOC's first | 19 | the wake-up: the data store, cmd/resp B its doublewords less one | kept, completes |
//! | the IOC's first | 39 | the wake-up, and the activate link: the line priorities, 8 bytes | kept, completes |
//! | transmit | 01 | initialize the line: its parameters at the data address | kept, completes |
//! | either | 04 | reset: cmd/resp A X'80' is the line reset | completes; the line's read out ends |
//! | transmit | 11 | write data: cmd/resp A-B the frame's length | the frame to the far end (none: it goes nowhere); one with the poll bit starts the idle time; completes |
//! | transmit | 0A | read sense: eight bytes to the data address | zeros, completes |
//! | receive | 12 | read data: cmd/resp A-B the buffer's length | pending until the frames that answer the poll come in (up to the final one), or the poll's idle time is out |
//! | transmit | 21 | autopoll: the poll list at the data address, cmd/resp A its stations ([`Autopoll`]) | completes; the adapter polls the list's stations by itself, and the read out on the line ends with the first answer that differs, or the idle time-out |
//! | transmit | 34 | stop autopoll | pending until the next answer ends the autopoll's read; completes at once with no autopoll |
//!
//! **A poll unanswered.**  The line I/O manager sends the read before the write that carries
//! the poll; the controller holds the read until a frame with the poll bit has gone out, and
//! when no station answers within the idle time ends it with X'0800' (I/O exception), FOB +C
//! X'01' and a count of zero at +E-F [I: the status the XID handler takes for its delayed
//! contact, error F705].  The idle time is the line's, set by the initialize command, whose
//! parameters are not read yet: one second here, a stand-in.
//!
//! Not here yet: the secondary's commands (52, 24, 64), the switched line's (22, 31) and the
//! diagnostics' (2A, 5C).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use solstice_host::net::pseudowire::Line;
use solstice_lan_iop::line::{self, Record, Signals};

use solstice_cpu_impi::system::{Bstat, ChannelIo, ChannelStop, FobEnd};

use crate::s38::FobData;

/// The transmit OUs of a controller's eight lines, the first IOC's; each line's receive OU is
/// eight above.
pub const TRANSMIT_OUS: std::ops::RangeInclusive<u8> = 0x20..=0x27;
/// A line's receive OU above its transmit OU.
pub const RECEIVE: u8 = 0x08;

/// The commands.
pub const START: u8 = 0x0C;
pub const DATA_STORE: u8 = 0x19;
pub const PRIORITIES: u8 = 0x39;
pub const INITIALIZE: u8 = 0x01;
pub const RESET: u8 = 0x04;
pub const WRITE_DATA: u8 = 0x11;
pub const READ_DATA: u8 = 0x12;
pub const SENSE: u8 = 0x0A;
/// Autopoll, to a line's transmit OU: its data the poll list, two bytes a station ([`Autopoll`]),
/// FOB +A the stations in it [I].
pub const AUTOPOLL: u8 = 0x21;
/// Stop autopoll, to a line's transmit OU, no data: the autopoll's read comes back [I].
pub const STOP_AUTOPOLL: u8 = 0x34;
/// Between an autopoll's answer and its next poll, in TOD units: a tenth of a second, a stand-in
/// for the line's time (a 9600 bps line polls one station about every 10 ms).
pub const AUTOPOLL_PAUSE: u64 = 409_600_000;
/// Command 0A's data: eight bytes, of which the line I/O manager tests two bits and logs the
/// rest.  This controller has nothing to report: zeros [I].
pub const SENSE_LEN: usize = 8;
/// Command 39's data: a priority a line.
pub const PRIORITIES_LEN: usize = 8;
/// As much of the initialize command's parameters as is kept: their length is not in the FOB.
pub const INITIALIZE_KEPT: usize = 32;
/// The poll bit of a frame's control byte.
pub const POLL: u8 = 0x10;
/// How a read ends when no station answers the poll: I/O exception, with [`NO_RESPONSE`] at
/// FOB +C [I].
pub const IDLE_TIME_OUT: Bstat = Bstat(0x0800);
/// FOB +C of a read ended by the idle time-out [I].
pub const NO_RESPONSE: u8 = 0x01;
/// The idle time, in TOD units (4,096 a microsecond): one second, a stand-in for the line's.
pub const IDLE_TIME: u64 = 4_096_000_000;

/// A read's frame is followed by these bytes: its status and the record's length.
pub const TRAILER: usize = 3;
/// The most frames kept for a read: a station's answer is at most seven I-frames (modulo 8)
/// and a supervisory frame; past this a far end that keeps sending loses its frames.
pub const MAX_WAITING: usize = 16;

/// A line's far end and what is in flight on it: not in the state (a resume connects again; a
/// frame in flight is lost, as on a line, and SDLC sends it again).
struct Link {
    wire: Box<dyn Line>,
    reader: line::Reader,
    /// The frames come in and not yet in a read's buffer.
    came: VecDeque<Vec<u8>>,
    /// Whether the far end was there at the last look.
    there: bool,
    /// The signals this end holds up, as the far end was last told.
    told: Option<Signals>,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Link {{ came: {}, there: {}, told: {:?} }}", self.came.len(), self.there, self.told)
    }
}

/// The communications IOC behind the channel: the lines at the transmit OUs `lines` names
/// (and each one's receive OU, eight above).
#[derive(Debug, Default)]
pub struct CommunicationsIoc {
    pub lines: Vec<u8>,
    /// The FOBs each command has had: (OU, command) -> count.
    pub commands: BTreeMap<(u8, u8), u64>,
    /// The data store the wake-up wrote.
    pub data_store: Vec<u8>,
    /// The line priorities command 39 last gave.
    pub priorities: Vec<u8>,
    /// Each line's initialize parameters, their first bytes.
    pub initialized: BTreeMap<u8, Vec<u8>>,
    /// The frames written, a line: the last one of each.
    pub last_frame: BTreeMap<u8, Vec<u8>>,
    /// The frames written, a line: how many.
    pub frames: BTreeMap<u8, u64>,
    /// The lines with a read out: the read's FOB, by its address.
    reading: BTreeMap<u8, u64>,
    /// The lines polled and not answered: when the poll went out (TOD).
    polled: BTreeMap<u8, u64>,
    /// The reads a line's reset ended, each by its FOB's address: that read ends at its next
    /// look, and no other -- a read issued on the line after the reset is a new one.
    reset: BTreeSet<u64>,
    /// A read is to be looked at again: the channel owes the processor an I/O event.
    event: bool,
    /// The lines whose poll's idle time is out and has been told ([`Self::due`]): one event an
    /// expiry.  Not in the state: a resume tells an expiry still out once more.
    told: BTreeSet<u8>,
    /// The lines with a far end, by transmit OU.
    links: BTreeMap<u8, Link>,
    /// What the lines did since the last look, for the run's log ([`Self::take_notes`]).
    notes: Vec<String>,
    /// The lines the adapter polls by itself, by transmit OU: in the state, so a resume goes on
    /// polling where the save left off (a poll out ends with the idle time-out, its station at
    /// FOB +D, as the frames in flight are lost).
    autopoll: BTreeMap<u8, Autopoll>,
}

/// A line the adapter polls by itself (command 21), as the VMC's scheduler asks once the line
/// has had nothing but polling: each station of its poll list in turn, polled with receive ready,
/// for as long as each answers as it did.  The read out on the line (the VMC's, issued with the
/// autopoll) ends with the first answer that differs -- another frame, receive ready for
/// receive not ready or the reverse, another number received, bytes after the control byte -- or
/// with no answer in the idle time, or with the next answer after a stop autopoll (34) [I].
///
/// A poll list entry is the station's address, then N(R) << 5 | busy << 4 | N(S) << 1: the number
/// the poll carries, whether the station last said receive not ready, and the number its answer
/// should carry (#TPLSCED builds it from the station's counts) [I].
#[derive(Debug, Default)]
struct Autopoll {
    list: Vec<[u8; 2]>,
    /// The entry polled last, or to poll next.
    next: usize,
    /// When to poll next (TOD), none while a poll is out.
    at: Option<u64>,
    /// An answer that differs came: the read takes it.
    ended: bool,
    /// A stop autopoll is pending: the next answer ends the read.
    stop: bool,
}

solstice_formats::state_struct!(Autopoll { list, next, at, ended, stop });

impl Autopoll {
    /// The station polled last and the answer that keeps it polling: receive ready (or not
    /// ready, if it said so last) with the number it should carry, final.
    fn expected(&self) -> [u8; 2] {
        let [station, c] = self.list[self.next];
        let s = if c & 0x10 != 0 { 0x05 } else { 0x01 };
        [station, (c >> 1 & 7) << 5 | POLL | s]
    }
}

impl CommunicationsIoc {
    /// The controller with the lines at the transmit OUs `lines`.
    pub fn new(lines: Vec<u8>) -> CommunicationsIoc {
        CommunicationsIoc { lines, ..Default::default() }
    }

    /// The transmit OU the wake-up of line `line`'s controller goes through: its first line's.
    pub fn first(line: u8) -> u8 {
        line & !0x07
    }

    /// Whether OU `ou` is this controller's: a declared line's transmit or receive OU, or the
    /// first line's transmit OU of a controller with a declared line (the wake-up's).
    pub fn has(&self, ou: u8) -> bool {
        self.lines.iter().any(|&l| ou == l || ou == l | RECEIVE || ou == Self::first(l))
    }

    /// Line `line` (a declared transmit OU) carried on `wire` to its far end.
    pub fn connect(&mut self, line: u8, wire: Box<dyn Line>) {
        self.links.insert(line, Link { wire, reader: line::Reader::default(), came: VecDeque::new(), there: false, told: None });
    }

    /// Whether line `line` has a far end declared.
    pub fn connected(&self, line: u8) -> bool {
        self.links.contains_key(&line)
    }

    /// What the lines did since the last look: a line a run's log.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// Move what there is to move on the lines with a far end: the frames come in are kept for
    /// the reads, and the far end coming or going is noted.  Whether a read out on a line has
    /// frames to take.
    fn exchange(&mut self) -> bool {
        let mut ready = false;
        for (&l, k) in self.links.iter_mut() {
            let mut bytes = Vec::new();
            let before = k.came.len();
            let there = k.wire.read(&mut bytes);
            k.reader.feed(&bytes);
            while let Some(r) = k.reader.record() {
                match r {
                    // a frame that comes with no read out on the line, or with the read's frames
                    // already waiting (MAX_WAITING), is lost, as on a line with no receive active
                    Record::Frame(f) | Record::Followed(f) if !self.reading.contains_key(&l) || k.came.len() >= MAX_WAITING => {
                        self.notes.push(format!(
                            "COMM OU {l:02X}: a frame comes in, {} bytes: {}: lost: {}",
                            f.len(),
                            frame_name(&f),
                            if self.reading.contains_key(&l) { "the read's frames already wait" } else { "no read out on the line" }
                        ));
                    }
                    Record::Frame(f) | Record::Followed(f) => {
                        self.notes.push(format!("COMM OU {l:02X}: a frame comes in, {} bytes: {}: {}", f.len(), hex(&f[..f.len().min(48)]), frame_name(&f)));
                        k.came.push_back(f);
                    }
                    Record::Signals(sg) => self.notes.push(format!("COMM OU {l:02X}: the far end holds up{}{}", if sg.dtr { " DTR" } else { "" }, if sg.rts { " RTS" } else { "" })),
                }
            }
            if there != k.there {
                self.notes.push(format!("COMM OU {l:02X}: {}", if there { "the far end is there" } else { "nobody is at the far end" }));
                k.there = there;
                if !there {
                    k.told = None;
                    k.reader = line::Reader::default();
                }
            }
            if k.came.len() > before && self.reading.contains_key(&l) {
                ready = true;
            }
        }
        ready
    }

    /// Poll the stations of the lines autopolled (at time `tod`): an answer as before is taken
    /// and the next station polled after the pause; one that differs ends the autopoll, for the
    /// read to take.  Whether an autopoll ended.
    fn autopolls(&mut self, tod: u64) -> bool {
        let mut ended = false;
        for (&l, a) in self.autopoll.iter_mut().filter(|(_, a)| !a.ended) {
            let Some(k) = self.links.get_mut(&l) else { continue };
            if a.at.is_none() {
                match k.came.front() {
                    Some(f) if !a.stop && f[..] == a.expected()[..] => {
                        k.came.pop_front();
                        self.polled.remove(&l);
                        self.told.remove(&l);
                        a.next = (a.next + 1) % a.list.len();
                        a.at = Some(tod.wrapping_add(AUTOPOLL_PAUSE));
                    }
                    Some(f) => {
                        self.notes.push(format!("COMM OU {l:02X}: autopoll ends: station {:02X} answers {}{}", a.list[a.next][0], frame_name(f), if a.stop { " (stopped)" } else { "" }));
                        a.ended = true;
                        ended = true;
                        continue;
                    }
                    None => continue,
                }
            }
            if a.stop {
                a.at = Some(tod);
            }
            if a.at.is_some_and(|at| tod.wrapping_sub(at) < 1 << 63) {
                let [station, c] = a.list[a.next];
                k.wire.write(&Record::Frame(vec![station, c & 0xE0 | POLL | 0x01]).bytes());
                self.polled.insert(l, tod);
                self.told.remove(&l);
                a.at = None;
            }
        }
        ended
    }

    /// Tell line `line`'s far end the signals this end holds up, if they changed.
    fn hold(&mut self, line: u8, signals: Signals) {
        if let Some(k) = self.links.get_mut(&line) {
            if k.told != Some(signals) {
                k.told = Some(signals);
                k.wire.write_state(&Record::Signals(signals).bytes());
            }
        }
    }

    /// Whether a read is to be looked at again since the last look: a line reset, frames come
    /// in on a line with a read out, or (at time `tod`) a poll whose idle time has run out
    /// since.  An expiry is told once: a read nobody looks at again (its OU task gone) raises
    /// no further events.
    pub fn due(&mut self, tod: u64) -> bool {
        let mut out = self.exchange();
        out |= self.autopolls(tod);
        for l in self.reading.keys() {
            if self.polled.get(l).is_some_and(|&at| tod.wrapping_sub(at) >= IDLE_TIME) && self.told.insert(*l) {
                out = true;
            }
        }
        std::mem::take(&mut self.event) || out
    }

    /// The controller's state: its lines, what the wake-up and each initialize gave it, the
    /// frames written, and what is out on each line -- a read, a poll and when it went, a
    /// reset's read to give back, the event owed, the autopolls.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.lines);
        w.put(&self.commands);
        w.put(&self.data_store);
        w.put(&self.priorities);
        w.put(&self.initialized);
        w.put(&self.last_frame);
        w.put(&self.frames);
        w.put(&self.reading);
        w.put(&self.polled);
        w.put(&self.reset);
        w.put(&self.event);
        w.put(&self.autopoll);
    }

    /// The state [`Self::save_state`] wrote, over the controller the resume declared: the same
    /// lines, or the state is refused naming both.
    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let lines: Vec<u8> = r.get()?;
        if lines != self.lines {
            return Err(r.error(&format!("the state's communications lines are at OU {lines:02X?}, this machine's at {:02X?}", self.lines)));
        }
        self.commands = r.get()?;
        self.data_store = r.get()?;
        self.priorities = r.get()?;
        self.initialized = r.get()?;
        self.last_frame = r.get()?;
        self.frames = r.get()?;
        self.reading = r.get()?;
        self.polled = r.get()?;
        self.reset = r.get()?;
        self.event = r.get()?;
        self.autopoll = r.get()?;
        Ok(())
    }

    /// Whether a line was reset with its read out since the last look.
    pub fn take_event(&mut self) -> bool {
        std::mem::take(&mut self.event)
    }

    /// FOB `fob` to one of the controller's OUs.
    pub fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<FobEnd, ChannelStop> {
        let (ou, cr) = (fob.ou, fob.command_response);
        let crx: String = cr.iter().map(|b| format!("{b:02x}")).collect();
        *self.commands.entry((ou, fob.command)).or_default() += 1;
        if fob.page_chaining() {
            return Err(ChannelStop(format!("COMM OU {ou:02X} command {:02X} (cmd/resp {crx}): page chaining (an ALE stack) is not modelled for the communications IOC", fob.command)));
        }
        let receive = ou & RECEIVE != 0;
        let line = ou & !RECEIVE;
        let has_data = fob.control & 0x08 != 0;
        match (receive, fob.command) {
            (false, START) => {
                if io.tracing() {
                    io.trace(&format!("COMM OU {ou:02X}: start (0C), cmd/resp {crx}: completed"));
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (false, DATA_STORE) => {
                let n = (usize::from(cr[1]) + 1) * 8;
                self.data_store = if has_data { io.read(fob.address, n)? } else { Vec::new() };
                if io.tracing() {
                    let set: Vec<String> = self.data_store.iter().enumerate().filter(|(_, b)| **b != 0).map(|(i, b)| format!("{i:03x}={b:02x}")).collect();
                    io.trace(&format!("COMM OU {ou:02X}: write data store (19), cmd/resp {crx}, {n} bytes from {}: kept, completed; the bytes not zero: {}", fob.address, set.join(" ")));
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (false, PRIORITIES) => {
                self.priorities = if has_data { io.read(fob.address, PRIORITIES_LEN)? } else { Vec::new() };
                if io.tracing() {
                    io.trace(&format!("COMM OU {ou:02X}: line priorities (39), cmd/resp {crx}, data {}: kept, completed", hex(&self.priorities)));
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (false, INITIALIZE) => {
                // the parameters' length is not in the FOB: their first bytes are kept, as far
                // as they lie in the data address's page
                let n = INITIALIZE_KEPT.min(0x200 - (fob.address.bits() as usize & 0x1FF));
                let data = if has_data { io.read(fob.address, n)? } else { Vec::new() };
                if io.tracing() {
                    io.trace(&format!("COMM OU {ou:02X}: initialize line (01), cmd/resp {crx}, data {}: kept, completed", hex(&data)));
                }
                self.initialized.insert(line, data);
                // a nonswitched line's adapter holds its leads up from the initialize on
                self.hold(line, Signals { dtr: true, rts: true, cts_down: false });
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (_, RESET) => {
                // the line is idle again: a poll out is forgotten, and the read out on the
                // line is given back at its next look
                self.polled.remove(&line);
                self.told.remove(&line);
                self.autopoll.remove(&line);
                // the frames come in and not taken are gone with the reset
                if let Some(k) = self.links.get_mut(&line) {
                    k.came.clear();
                }
                let read = self.reading.remove(&line);
                if let Some(at) = read {
                    self.reset.insert(at);
                    self.event = true;
                }
                let read = read.is_some();
                if io.tracing() {
                    io.trace(&format!("COMM OU {ou:02X}: reset (04), cmd/resp {crx}: completed{}", if read { "; the line's read out ends" } else { "" }));
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (false, WRITE_DATA) => {
                let n = usize::from(u16::from_be_bytes([cr[0], cr[1]]));
                let frame = if has_data && n > 0 { io.read(fob.address, n)? } else { Vec::new() };
                let poll = frame.get(1).is_some_and(|c| c & POLL != 0);
                if poll {
                    self.polled.insert(line, io.time());
                    self.told.remove(&line);
                }
                let sent = match self.links.get_mut(&line) {
                    Some(k) if !frame.is_empty() => {
                        let there = k.wire.write(&Record::Frame(frame.clone()).bytes());
                        if there { "sent to the far end" } else { "nobody at the far end: lost" }
                    }
                    Some(_) => "an empty frame: not sent",
                    None => "no station on the line",
                };
                if io.tracing() {
                    io.trace(&format!(
                        "COMM OU {ou:02X}: write data (11), cmd/resp {crx}, a frame of {n} bytes: {}: {}; {sent}: completed{}",
                        hex(&frame[..frame.len().min(48)]),
                        frame_name(&frame),
                        if poll { ", the idle time started" } else { "" }
                    ));
                }
                *self.frames.entry(line).or_default() += 1;
                self.last_frame.insert(line, frame);
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (false, AUTOPOLL) => {
                let n = usize::from(cr[0]);
                let data = if has_data && n > 0 { io.read(fob.address, 2 * n)? } else { Vec::new() };
                let list: Vec<[u8; 2]> = data.chunks_exact(2).map(|e| [e[0], e[1]]).collect();
                let polls = self.links.contains_key(&line) && !list.is_empty();
                if io.tracing() {
                    io.trace(&format!(
                        "COMM OU {ou:02X}: autopoll (21), cmd/resp {crx}, poll list {}: {}, completed",
                        hex(&data),
                        if polls { "polled by the adapter until an answer differs" } else { "no station on the line: nothing polled" }
                    ));
                }
                if polls {
                    self.autopoll.insert(line, Autopoll { list, next: 0, at: Some(io.time()), ended: false, stop: false });
                    self.event = true;
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (false, STOP_AUTOPOLL) => {
                let out = match self.autopoll.get_mut(&line) {
                    Some(a) => {
                        a.stop = true;
                        self.event = true;
                        true
                    }
                    None => false,
                };
                if io.tracing() {
                    io.trace(&format!("COMM OU {ou:02X}: stop autopoll (34), cmd/resp {crx}: {}", if out { "pending until the next answer ends the autopoll's read" } else { "no autopoll: completed" }));
                }
                Ok(if out { FobEnd::Pending } else { FobEnd::Complete(Bstat::COMPLETE) })
            }
            (false, SENSE) => {
                if has_data {
                    io.write(fob.address, &[0; SENSE_LEN])?;
                }
                if io.tracing() {
                    io.trace(&format!("COMM OU {ou:02X}: read sense (0A), cmd/resp {crx}: {SENSE_LEN} zero bytes at {}, completed", fob.address));
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (true, READ_DATA) => {
                // the whole buffer must be in main storage, as the channel needs it: a page not
                // there is the OU task's page fault now, not when a station answers
                let n = usize::from(u16::from_be_bytes([cr[0], cr[1]]));
                if has_data && n > 0 {
                    io.read(fob.address, n)?;
                }
                if io.tracing() {
                    io.trace(&format!("COMM OU {ou:02X}: read data (12), {n}-byte buffer at {}, cmd/resp {crx}: out until the line is polled and answers or stays idle", fob.address));
                }
                // a read issued again at a FOB whose read a reset ended is a new read
                self.reset.remove(&fob.at.bits());
                // what came before the read was out is judged first: a frame still waiting on
                // the wire arrived with no receive active, and is lost
                self.exchange();
                self.reading.insert(line, fob.at.bits());
                match self.complete(fob, io)? {
                    Some(b) => Ok(FobEnd::Complete(b)),
                    None => Ok(FobEnd::Pending),
                }
            }
            (_, c) => Err(ChannelStop(format!("COMM OU {ou:02X} ({}) command {c:02X} (control {:02X}, cmd/resp {crx}, data {}): not modelled", if receive { "receive" } else { "transmit" }, fob.control, fob.address))),
        }
    }

    /// The pending read `fob`: ended when its line is reset, or polled and idle for the idle
    /// time.
    pub fn poll(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Option<Bstat>, ChannelStop> {
        if fob.ou & RECEIVE == 0 && fob.command == STOP_AUTOPOLL {
            let done = !self.autopoll.contains_key(&fob.ou);
            if done && io.tracing() {
                io.trace(&format!("COMM OU {:02X}: stop autopoll (34) completes: the autopoll's read is back", fob.ou));
            }
            return Ok(done.then_some(Bstat::COMPLETE));
        }
        self.complete(fob, io)
    }

    /// End read `fob` when a reset of its line ended it (complete, nothing read) or, the read
    /// out on its line, its poll has gone unanswered for the idle time (the idle time-out): a
    /// count of zero at FOB +E-F either way.  A reset ends the read that was out when it came,
    /// by its FOB: a read issued on the line since stays out.
    fn complete(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Option<Bstat>, ChannelStop> {
        let line = fob.ou & !RECEIVE;
        if self.reset.remove(&fob.at.bits()) {
            io.write(fob.at + 0xE, &[0, 0])?;
            if io.tracing() {
                io.trace(&format!("COMM OU {:02X}: the read ends with nothing read: the line is reset", fob.ou));
            }
            return Ok(Some(Bstat::COMPLETE));
        }
        if self.reading.get(&line) != Some(&fob.at.bits()) {
            return Ok(None);
        }
        let idle = self.polled.get(&line).is_some_and(|&at| io.time().wrapping_sub(at) >= IDLE_TIME);
        // an autopoll's read: its station at FOB +D; it ends only as the autopoll does
        let station = match self.autopoll.get(&line) {
            Some(a) if !a.ended && !idle => return Ok(None),
            Some(a) => a.list[a.next][0],
            None => 0,
        };
        // the frames come in: up to the one with the final bit, or all of them once the idle
        // time is out
        let came = self.links.get(&line).map_or(0, |k| k.came.len());
        let last = self.links.get(&line).and_then(|k| k.came.iter().position(|f| f.get(1).is_some_and(|c| c & POLL != 0)));
        if came > 0 && (last.is_some() || idle) {
            let room = usize::from(u16::from_be_bytes([fob.command_response[0], fob.command_response[1]]));
            let k = self.links.get_mut(&line).expect("frames came on a link");
            let mut buffer = Vec::new();
            let mut taken = 0;
            while let Some(f) = k.came.front() {
                let record = f.len() + TRAILER;
                if buffer.len() + record > room || record > 0xFFFF {
                    break;
                }
                let f = k.came.pop_front().expect("a frame at the front");
                let fin = f.get(1).is_some_and(|c| c & POLL != 0);
                buffer.extend_from_slice(&f);
                buffer.push(0);
                buffer.extend_from_slice(&(record as u16).to_be_bytes());
                taken += 1;
                if fin {
                    break;
                }
            }
            if taken > 0 {
                io.write(fob.address, &buffer)?;
                io.write(fob.at + 0xC, &[0, station])?;
                io.write(fob.at + 0xE, &(buffer.len() as u16).to_be_bytes())?;
                self.polled.remove(&line);
                self.told.remove(&line);
                self.reading.remove(&line);
                self.end_autopoll(line);
                if io.tracing() {
                    io.trace(&format!("COMM OU {:02X}: the read ends {:04X} with {taken} frame(s), {} bytes at {}", fob.ou, Bstat::COMPLETE.0, buffer.len(), fob.address));
                }
                return Ok(Some(Bstat::COMPLETE));
            }
            // the first frame is larger than the buffer: an overrun, the frame lost [I]; the poll
            // goes on as unanswered and SDLC sends it again
            let lost = k.came.pop_front().map_or(0, |f| f.len());
            if io.tracing() {
                io.trace(&format!("COMM OU {:02X}: a frame of {lost} bytes does not fit the read's {room}-byte buffer: lost", fob.ou));
            }
        }
        if !idle {
            return Ok(None);
        }
        io.write(fob.at + 0xC, &[NO_RESPONSE, station, 0, 0])?;
        self.polled.remove(&line);
        self.told.remove(&line);
        self.reading.remove(&line);
        self.end_autopoll(line);
        if io.tracing() {
            io.trace(&format!("COMM OU {:02X}: the read ends {:04X}, FOB +C {NO_RESPONSE:02X}, nothing read: no station answered the poll within the idle time", fob.ou, IDLE_TIME_OUT.0));
        }
        Ok(Some(IDLE_TIME_OUT))
    }
}

impl CommunicationsIoc {
    /// Line `line`'s autopoll is over, its read back: a stop autopoll pending completes at its
    /// next look.
    fn end_autopoll(&mut self, line: u8) {
        if self.autopoll.remove(&line).is_some_and(|a| a.stop) {
            self.event = true;
        }
    }
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

/// What SDLC frame `frame` is, by its control byte: for the trace.
fn frame_name(frame: &[u8]) -> String {
    let Some(&c) = frame.get(1) else { return "no control byte".into() };
    let pf = if c & POLL != 0 { ", poll" } else { "" };
    let name = match c & !POLL {
        0xAF => "XID".to_string(),
        0x83 => "SNRM".to_string(),
        0x43 => "DISC".to_string(),
        0xE3 => "TEST".to_string(),
        0x63 => "UA".to_string(),
        0x0F => "DM".to_string(),
        0x87 => "FRMR".to_string(),
        c if c & 0x0F == 0x01 => format!("RR, N(R) {}", c >> 5),
        c if c & 0x0F == 0x05 => format!("RNR, N(R) {}", c >> 5),
        c if c & 0x0F == 0x09 => format!("REJ, N(R) {}", c >> 5),
        c if c & 0x01 == 0 => format!("I, N(S) {} N(R) {}", (c >> 1) & 7, c >> 5),
        c => format!("control {c:02X}"),
    };
    format!("to station {:02X}, {name}{pf}", frame[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_impi::address::{Step, VirtualAddress};

    /// Main storage as a map of written bytes, and the time of day.
    #[derive(Default)]
    struct Store {
        bytes: BTreeMap<u64, u8>,
        tod: u64,
    }

    impl ChannelIo for Store {
        fn steps(&self) -> Step {
            Step(0)
        }
        fn time(&self) -> u64 {
            self.tod
        }
        fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, ChannelStop> {
            let a = va.bits();
            Ok((a..a + n as u64).map(|x| *self.bytes.get(&x).unwrap_or(&0)).collect())
        }
        fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), ChannelStop> {
            for (k, b) in data.iter().enumerate() {
                self.bytes.insert(va.bits() + k as u64, *b);
            }
            Ok(())
        }
        fn tracing(&self) -> bool {
            false
        }
        fn trace(&mut self, _: &str) {}
        fn operator(&mut self, _: &str) {}
    }

    const FOB_AT: u64 = 0x100;

    fn fob(ou: u8, command: u8, control: u8, address: u64, cr: [u8; 6]) -> FobData {
        fob_at(FOB_AT, ou, command, control, address, cr)
    }

    fn fob_at(at: u64, ou: u8, command: u8, control: u8, address: u64, cr: [u8; 6]) -> FobData {
        FobData { at: VirtualAddress::new(at), ou, command, control, address: VirtualAddress::new(address), bytes: vec![], command_response: cr }
    }

    #[test]
    fn a_line_brings_its_controllers_first_ou_with_it() {
        let c = CommunicationsIoc::new(vec![0x22]);
        assert!(c.has(0x22) && c.has(0x2A), "the line's transmit and receive OUs");
        assert!(c.has(0x20), "the wake-up goes through the controller's first line");
        assert!(!c.has(0x28) && !c.has(0x23) && !c.has(0x30));
        assert!(!CommunicationsIoc::default().has(0x20), "no line, no controller");
    }

    #[test]
    fn the_wake_up_and_the_initialize_complete_and_are_kept() {
        let mut c = CommunicationsIoc::new(vec![0x22]);
        let mut s = Store::default();
        assert_eq!(c.fob(&fob(0x20, START, 0x80, 0, [0x10, 0x70, 0x71, 0, 0, 0]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        s.write(VirtualAddress::new(0x2000 + 0x0E), &[0x3C]).unwrap();
        assert_eq!(c.fob(&fob(0x20, DATA_STORE, 0x88, 0x2000, [0x02, 0x7F, 0, 0, 0, 0]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!((c.data_store.len(), c.data_store[0x0E]), (1024, 0x3C));
        s.write(VirtualAddress::new(0x3000), &[4, 3, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).unwrap();
        assert_eq!(c.fob(&fob(0x20, PRIORITIES, 0x88, 0x3000, [0; 6]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(c.priorities, [4, 3, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        s.write(VirtualAddress::new(0x4000), &[0x20, 0x40]).unwrap();
        assert_eq!(c.fob(&fob(0x22, INITIALIZE, 0x88, 0x4000, [0x80, 0, 0, 0, 0, 0]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(c.initialized[&0x22][..2], [0x20, 0x40]);
    }

    #[test]
    fn a_poll_nobody_answers_ends_the_read_with_the_idle_time_out() {
        let mut c = CommunicationsIoc::new(vec![0x22]);
        let mut s = Store { tod: 1000, ..Default::default() };
        let read = fob(0x2A, READ_DATA, 0x88, 0x5000, [0x10, 0x00, 0, 0, 0, 0]);
        assert_eq!(c.fob(&read, &mut s), Ok(FobEnd::Pending), "the read goes out first");
        assert!(!c.due(s.tod + 10 * IDLE_TIME), "no poll yet: the read waits however long");
        // XID with the poll bit to station C1
        s.write(VirtualAddress::new(0x6000), &[0xC1, 0xBF, 0x02, 0x20]).unwrap();
        assert_eq!(c.fob(&fob(0x22, WRITE_DATA, 0x88, 0x6000, [0, 4, 0, 0, 0, 0]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!((c.frames[&0x22], c.last_frame[&0x22].as_slice()), (1, &[0xC1, 0xBF, 0x02, 0x20][..]));
        assert!(!c.due(s.tod + IDLE_TIME - 1));
        assert_eq!(c.poll(&read, &mut s), Ok(None), "not before the idle time");
        s.tod += IDLE_TIME;
        assert!(c.due(s.tod));
        assert!(!c.due(s.tod) && !c.due(s.tod + IDLE_TIME), "an expiry is told once, the read looked at or not");
        assert_eq!(c.poll(&read, &mut s), Ok(Some(IDLE_TIME_OUT)));
        assert_eq!(s.read(VirtualAddress::new(FOB_AT + 0xC), 4).unwrap(), [NO_RESPONSE, 0, 0, 0], "FOB +C the status, +E-F nothing read");
        assert!(!c.due(s.tod + IDLE_TIME), "the read is ended: nothing more is due");
    }

    #[test]
    fn a_frame_without_the_poll_bit_starts_no_idle_time() {
        let mut c = CommunicationsIoc::new(vec![0x20]);
        let mut s = Store::default();
        let read = fob(0x28, READ_DATA, 0x88, 0x5000, [0x10, 0x00, 0, 0, 0, 0]);
        assert_eq!(c.fob(&read, &mut s), Ok(FobEnd::Pending));
        s.write(VirtualAddress::new(0x6000), &[0xC1, 0x00, 0x2E]).unwrap();
        c.fob(&fob(0x20, WRITE_DATA, 0x08, 0x6000, [0, 3, 0, 0, 0, 0]), &mut s).unwrap();
        s.tod += 5 * IDLE_TIME;
        assert!(!c.due(s.tod));
        assert_eq!(c.poll(&read, &mut s), Ok(None));
    }

    #[test]
    fn a_line_reset_gives_the_read_back_with_nothing_read() {
        let mut c = CommunicationsIoc::new(vec![0x22]);
        let mut s = Store::default();
        let read = fob(0x2A, READ_DATA, 0x88, 0x5000, [0x10, 0x00, 0, 0, 0, 0]);
        s.write(VirtualAddress::new(FOB_AT + 0xE), &[0x12, 0x34]).unwrap();
        assert_eq!(c.fob(&read, &mut s), Ok(FobEnd::Pending));
        assert_eq!(c.fob(&fob(0x22, RESET, 0x80, 0, [0x80, 0, 0, 0, 0, 0]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert!(c.take_event(), "the channel owes the read's OU task an event");
        assert_eq!(c.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(s.read(VirtualAddress::new(FOB_AT + 0xE), 2).unwrap(), [0, 0]);
        // with no read out a reset is only a reset
        assert_eq!(c.fob(&fob(0x22, RESET, 0x80, 0, [0x80, 0, 0, 0, 0, 0]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert!(!c.take_event());
    }

    /// A reset ends the read that was out when it came, and no other: a read issued on the
    /// line before the old read is looked at again stays out, and the old one ends at its look.
    #[test]
    fn a_reset_ends_the_read_it_found_not_the_next_one() {
        let mut c = CommunicationsIoc::new(vec![0x22]);
        let mut s = Store::default();
        let old = fob_at(0x100, 0x2A, READ_DATA, 0x88, 0x5000, [0x10, 0x00, 0, 0, 0, 0]);
        let new = fob_at(0x200, 0x2A, READ_DATA, 0x88, 0x5800, [0x10, 0x00, 0, 0, 0, 0]);
        s.write(VirtualAddress::new(0x100 + 0xE), &[0x12, 0x34]).unwrap();
        s.write(VirtualAddress::new(0x200 + 0xE), &[0x56, 0x78]).unwrap();
        assert_eq!(c.fob(&old, &mut s), Ok(FobEnd::Pending));
        assert_eq!(c.fob(&fob(0x22, RESET, 0x80, 0, [0x80, 0, 0, 0, 0, 0]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        // the new read comes before the old read's OU task is dispatched again
        assert_eq!(c.fob(&new, &mut s), Ok(FobEnd::Pending), "the new read is not the one the reset ended");
        assert_eq!(s.read(VirtualAddress::new(0x200 + 0xE), 2).unwrap(), [0x56, 0x78], "its FOB untouched");
        assert_eq!(c.poll(&old, &mut s), Ok(Some(Bstat::COMPLETE)), "the old read ends at its look");
        assert_eq!(s.read(VirtualAddress::new(0x100 + 0xE), 2).unwrap(), [0, 0]);
        assert_eq!(c.poll(&old, &mut s), Ok(None), "once");
        // the new read is the line's: a poll nobody answers ends it, and only it
        s.write(VirtualAddress::new(0x6000), &[0xC1, 0xBF]).unwrap();
        c.fob(&fob(0x22, WRITE_DATA, 0x88, 0x6000, [0, 2, 0, 0, 0, 0]), &mut s).unwrap();
        s.tod += IDLE_TIME;
        assert!(c.due(s.tod));
        assert_eq!(c.poll(&old, &mut s), Ok(None));
        assert_eq!(c.poll(&new, &mut s), Ok(Some(IDLE_TIME_OUT)));
    }

    /// A read nobody looks at again after its poll's idle time raises one event, not one a
    /// pass of the run loop; a new poll on the line is a new expiry.
    #[test]
    fn an_idle_time_out_nobody_takes_is_told_once() {
        let mut c = CommunicationsIoc::new(vec![0x22]);
        let mut s = Store::default();
        let read = fob(0x2A, READ_DATA, 0x88, 0x5000, [0x10, 0x00, 0, 0, 0, 0]);
        assert_eq!(c.fob(&read, &mut s), Ok(FobEnd::Pending));
        s.write(VirtualAddress::new(0x6000), &[0xC1, 0xBF]).unwrap();
        let poll = fob(0x22, WRITE_DATA, 0x88, 0x6000, [0, 2, 0, 0, 0, 0]);
        c.fob(&poll, &mut s).unwrap();
        s.tod += IDLE_TIME;
        assert!(c.due(s.tod));
        for later in 1..100 {
            assert!(!c.due(s.tod + later * IDLE_TIME), "the read is not looked at: no more events");
        }
        c.fob(&poll, &mut s).unwrap();
        assert!(!c.due(s.tod + IDLE_TIME - 1));
        assert!(c.due(s.tod + IDLE_TIME), "the poll sent again: its own expiry");
    }

    /// A controller with a read out and a poll unanswered saves, and reads back over one the
    /// resume declares: the read ends there when the idle time the poll started is out.
    #[test]
    fn a_poll_out_survives_a_snapshot_and_a_state_over_other_lines_is_refused() {
        let mut a = CommunicationsIoc::new(vec![0x22]);
        let mut s = Store { tod: 5000, ..Default::default() };
        let read = fob(0x2A, READ_DATA, 0x88, 0x5000, [0x10, 0x00, 0, 0, 0, 0]);
        s.write(VirtualAddress::new(0x4000), &[0x18, 0x02]).unwrap();
        a.fob(&fob(0x22, INITIALIZE, 0x88, 0x4000, [0x80, 0, 0, 0, 0, 0]), &mut s).unwrap();
        assert_eq!(a.fob(&read, &mut s), Ok(FobEnd::Pending));
        s.write(VirtualAddress::new(0x6000), &[0xC1, 0xBF]).unwrap();
        a.fob(&fob(0x22, WRITE_DATA, 0x88, 0x6000, [0, 2, 0, 0, 0, 0]), &mut s).unwrap();
        let blob = |c: &CommunicationsIoc| {
            let mut w = solstice_formats::state::Writer::new();
            c.save_state(&mut w);
            w.into_bytes()
        };
        let bytes = blob(&a);
        let mut b = CommunicationsIoc::new(vec![0x22]);
        let mut r = solstice_formats::state::Reader::new(&bytes, "S38C");
        b.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(blob(&b), bytes, "read back as the same bytes");
        assert_eq!((b.frames[&0x22], b.initialized[&0x22][..2].to_vec()), (1, vec![0x18, 0x02]));
        assert!(!b.due(s.tod + IDLE_TIME - 1), "the idle time runs from the poll, not from the resume");
        s.tod += IDLE_TIME;
        assert!(b.due(s.tod));
        assert_eq!(b.poll(&read, &mut s), Ok(Some(IDLE_TIME_OUT)));
        // a machine that declares another line is not this state's
        let mut other = CommunicationsIoc::new(vec![0x23]);
        let refused = other.load_state(&mut solstice_formats::state::Reader::new(&bytes, "S38C")).unwrap_err().0;
        assert!(refused.contains("the state's communications lines are at OU [22], this machine's at [23]"), "{refused}");
    }

    #[test]
    fn the_sense_is_zeros_and_an_unknown_command_stops_naming_the_fob() {
        let mut c = CommunicationsIoc::new(vec![0x22]);
        let mut s = Store::default();
        s.write(VirtualAddress::new(0x7000), &[0xFF; 8]).unwrap();
        assert_eq!(c.fob(&fob(0x22, SENSE, 0x88, 0x7000, [0; 6]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(s.read(VirtualAddress::new(0x7000), 8).unwrap(), [0; 8]);
        let stop = c.fob(&fob(0x22, 0x2A, 0x88, 0x7000, [3, 1, 0, 0, 0, 0]), &mut s).unwrap_err().0;
        assert!(stop.contains("COMM OU 22 (transmit) command 2A") && stop.contains("not modelled"), "{stop}");
    }

    #[test]
    fn frames_are_named_for_the_trace() {
        assert_eq!(frame_name(&[0xC1, 0xBF]), "to station C1, XID, poll");
        assert_eq!(frame_name(&[0xC1, 0x93]), "to station C1, SNRM, poll");
        assert_eq!(frame_name(&[0xC1, 0x51]), "to station C1, RR, N(R) 2, poll");
        assert_eq!(frame_name(&[0xC1, 0x24, 0x2E]), "to station C1, I, N(S) 2 N(R) 1");
    }

    /// A far end the test writes and reads: what it sends the line, what the line sent it.
    #[derive(Default)]
    struct Far {
        to_line: Vec<u8>,
        sent: Vec<u8>,
        states: Vec<Vec<u8>>,
        gone: bool,
    }

    #[derive(Clone, Default)]
    struct Scripted(std::sync::Arc<std::sync::Mutex<Far>>);

    impl Scripted {
        fn send(&self, record: Record) {
            self.0.lock().unwrap().to_line.extend_from_slice(&record.bytes());
        }
        /// The records the line sent, taken.
        fn records(&self) -> Vec<Record> {
            let mut r = line::Reader::default();
            r.feed(&std::mem::take(&mut self.0.lock().unwrap().sent));
            std::iter::from_fn(|| r.record()).collect()
        }
    }

    impl Line for Scripted {
        fn read(&mut self, into: &mut Vec<u8>) -> bool {
            let mut f = self.0.lock().unwrap();
            into.append(&mut f.to_line);
            !f.gone
        }
        fn write(&mut self, records: &[u8]) -> bool {
            let mut f = self.0.lock().unwrap();
            f.sent.extend_from_slice(records);
            !f.gone
        }
        fn write_state(&mut self, state: &[u8]) -> bool {
            let mut f = self.0.lock().unwrap();
            f.states.push(state.to_vec());
            !f.gone
        }
    }

    const READ_AT: u64 = 0x400;
    const BUFFER: u64 = 0x5000;

    /// A line at OU 22 with a scripted far end, its read out with a `room`-byte buffer, and an
    /// XID poll to station C1 written.
    fn polled(room: u16) -> (CommunicationsIoc, Scripted, Store, FobData) {
        let mut c = CommunicationsIoc::new(vec![0x22]);
        let far = Scripted::default();
        c.connect(0x22, Box::new(far.clone()));
        let mut s = Store { tod: 1000, ..Default::default() };
        let read = fob_at(READ_AT, 0x2A, READ_DATA, 0x88, BUFFER, [(room >> 8) as u8, room as u8, 0, 0, 0, 0]);
        assert_eq!(c.fob(&read, &mut s), Ok(FobEnd::Pending));
        s.write(VirtualAddress::new(0x6000), &[0xC1, 0xBF]).unwrap();
        assert_eq!(c.fob(&fob(0x22, WRITE_DATA, 0x88, 0x6000, [0, 2, 0, 0, 0, 0]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        (c, far, s, read)
    }

    fn stored(s: &mut Store, n: usize) -> Vec<u8> {
        s.read(VirtualAddress::new(BUFFER), n).unwrap()
    }

    fn count(s: &mut Store) -> u16 {
        let b = s.read(VirtualAddress::new(READ_AT + 0xE), 2).unwrap();
        u16::from_be_bytes([b[0], b[1]])
    }

    /// A line at OU 22 with a scripted far end and its read out, autopolled: station C1, which
    /// should acknowledge 1 and is sent N(R) 1.
    fn autopolled() -> (CommunicationsIoc, Scripted, Store, FobData) {
        let mut c = CommunicationsIoc::new(vec![0x22]);
        let far = Scripted::default();
        c.connect(0x22, Box::new(far.clone()));
        let mut s = Store { tod: 1000, ..Default::default() };
        let read = fob_at(READ_AT, 0x2A, READ_DATA, 0x88, BUFFER, [1, 0, 0, 0, 0, 0]);
        assert_eq!(c.fob(&read, &mut s), Ok(FobEnd::Pending));
        s.write(VirtualAddress::new(0x6000), &[0xC1, 1 << 5 | 1 << 1]).unwrap();
        assert_eq!(c.fob(&fob(0x22, AUTOPOLL, 0x88, 0x6000, [1, 1, 0, 0, 0, 0]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert!(c.due(s.tod));
        assert_eq!(far.records(), [Record::Frame(vec![0xC1, 0x31])], "receive ready, N(R) 1, poll");
        (c, far, s, read)
    }

    #[test]
    fn an_autopoll_goes_on_while_the_answers_stay_the_same_and_ends_at_one_that_differs() {
        let (mut c, far, mut s, read) = autopolled();
        far.send(Record::Frame(vec![0xC1, 0x31]));
        c.due(s.tod);
        assert_eq!(c.poll(&read, &mut s), Ok(None), "receive ready, N(R) 1, as expected: the read stays out");
        assert!(far.records().is_empty(), "not polled again before the pause");
        c.due(s.tod + AUTOPOLL_PAUSE);
        assert_eq!(far.records(), [Record::Frame(vec![0xC1, 0x31])]);
        // receive not ready now
        far.send(Record::Frame(vec![0xC1, 0x35]));
        assert!(c.due(s.tod + AUTOPOLL_PAUSE));
        assert_eq!(c.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(stored(&mut s, 5), [0xC1, 0x35, 0, 0, 5]);
        assert_eq!(s.read(VirtualAddress::new(READ_AT + 0xC), 2).unwrap(), [0, 0xC1], "FOB +D: the station");
        assert!(!c.due(s.tod + 4 * AUTOPOLL_PAUSE) && far.records().is_empty(), "the autopoll is over");
    }

    #[test]
    fn a_stop_autopoll_ends_the_read_at_the_next_answer_and_then_completes() {
        let (mut c, far, mut s, read) = autopolled();
        let stop = fob_at(0x800, 0x22, STOP_AUTOPOLL, 0x80, 0, [0; 6]);
        assert_eq!(c.fob(&stop, &mut s), Ok(FobEnd::Pending));
        assert_eq!(c.poll(&stop, &mut s), Ok(None), "the read is still out");
        far.send(Record::Frame(vec![0xC1, 0x31]));
        assert!(c.due(s.tod));
        assert_eq!(c.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(stored(&mut s, 5), [0xC1, 0x31, 0, 0, 5], "the answer as it came");
        assert_eq!(c.poll(&stop, &mut s), Ok(Some(Bstat::COMPLETE)));
    }

    #[test]
    fn an_autopoll_nobody_answers_ends_with_the_idle_time_out_naming_the_station() {
        let (mut c, _, mut s, read) = autopolled();
        assert!(c.due(s.tod + IDLE_TIME));
        s.tod += IDLE_TIME;
        assert_eq!(c.poll(&read, &mut s), Ok(Some(IDLE_TIME_OUT)));
        assert_eq!(s.read(VirtualAddress::new(READ_AT + 0xC), 2).unwrap(), [NO_RESPONSE, 0xC1]);
    }

    /// `c` saved and loaded into a controller of the same lines, connected to a new far end.
    fn resumed(c: &CommunicationsIoc) -> (CommunicationsIoc, Scripted) {
        let mut w = solstice_formats::state::Writer::new();
        c.save_state(&mut w);
        let bytes = w.into_bytes();
        let mut b = CommunicationsIoc::new(c.lines.clone());
        let far = Scripted::default();
        b.connect(0x22, Box::new(far.clone()));
        let mut r = solstice_formats::state::Reader::new(&bytes, "S38C");
        b.load_state(&mut r).unwrap();
        r.finish().unwrap();
        (b, far)
    }

    #[test]
    fn an_autopoll_saved_between_polls_goes_on_polling_after_the_resume() {
        let (mut c, far, mut s, read) = autopolled();
        far.send(Record::Frame(vec![0xC1, 0x31]));
        c.due(s.tod);
        assert_eq!(c.poll(&read, &mut s), Ok(None), "the answer as before: the pause");
        let (mut b, far) = resumed(&c);
        assert!(far.records().is_empty() && !b.due(s.tod), "not polled before the pause is over");
        b.due(s.tod + AUTOPOLL_PAUSE);
        assert_eq!(far.records(), [Record::Frame(vec![0xC1, 0x31])], "the next poll, after the resume");
        far.send(Record::Frame(vec![0xC1, 0x35]));
        assert!(b.due(s.tod + AUTOPOLL_PAUSE));
        assert_eq!(b.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)), "the answer that differs ends the read");
        assert_eq!(s.read(VirtualAddress::new(READ_AT + 0xC), 2).unwrap(), [0, 0xC1]);
        // and a stop autopoll after a resume waits for the read, as before the save
        let (mut c, _, mut s, read) = autopolled();
        let (mut b, far) = resumed(&c);
        let stop = fob_at(0x800, 0x22, STOP_AUTOPOLL, 0x80, 0, [0; 6]);
        assert_eq!(b.fob(&stop, &mut s), Ok(FobEnd::Pending), "the autopoll is still there");
        far.send(Record::Frame(vec![0xC1, 0x31]));
        assert!(b.due(s.tod));
        assert_eq!(b.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(b.poll(&stop, &mut s), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(c.poll(&read, &mut s), Ok(None), "the saved controller is untouched");
    }

    #[test]
    fn an_autopoll_saved_with_its_poll_out_ends_with_the_idle_time_out_naming_the_station() {
        let (c, _, mut s, read) = autopolled();
        let (mut b, _) = resumed(&c);
        assert!(!b.due(s.tod), "the answer to the saved poll went with the frames in flight");
        assert_eq!(b.poll(&read, &mut s), Ok(None), "the read stays out for the idle time");
        assert!(b.due(s.tod + IDLE_TIME));
        s.tod += IDLE_TIME;
        assert_eq!(b.poll(&read, &mut s), Ok(Some(IDLE_TIME_OUT)));
        assert_eq!(s.read(VirtualAddress::new(READ_AT + 0xC), 2).unwrap(), [NO_RESPONSE, 0xC1], "FOB +D: the station polled");
    }

    #[test]
    fn a_frame_with_no_read_out_is_lost_and_the_frames_waiting_are_bounded() {
        let mut c = CommunicationsIoc::new(vec![0x22]);
        let far = Scripted::default();
        c.connect(0x22, Box::new(far.clone()));
        let mut s = Store { tod: 1000, ..Default::default() };
        far.send(Record::Frame(vec![0xC1, 0x31]));
        assert!(!c.due(s.tod));
        assert!(c.take_notes().iter().any(|n| n.ends_with("lost: no read out on the line")));
        // one still on the wire, not yet drained by due(), when the read is issued: also lost
        far.send(Record::Frame(vec![0xC1, 0x31]));
        let read = fob_at(READ_AT, 0x2A, READ_DATA, 0x88, BUFFER, [1, 0, 0, 0, 0, 0]);
        assert_eq!(c.fob(&read, &mut s), Ok(FobEnd::Pending), "the late frame is not the next read's");
        assert!(c.take_notes().iter().any(|n| n.ends_with("lost: no read out on the line")), "judged when the read is issued");
        assert!(!c.due(s.tod), "nothing for the read");
        // a far end that keeps sending without the final bit
        for n in 0..2 * MAX_WAITING {
            far.send(Record::Frame(vec![0xC1, (n as u8 & 7) << 1]));
        }
        c.due(s.tod);
        assert!(c.take_notes().iter().any(|n| n.ends_with("lost: the read's frames already wait")));
        s.write(VirtualAddress::new(0x6000), &[0xC1, 0xBF]).unwrap();
        c.fob(&fob(0x22, WRITE_DATA, 0x88, 0x6000, [0, 2, 0, 0, 0, 0]), &mut s).unwrap();
        s.tod += IDLE_TIME;
        c.due(s.tod);
        assert_eq!(c.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(usize::from(count(&mut s)), MAX_WAITING * 5, "the frames kept, each with its trailer");
    }

    #[test]
    fn a_written_frame_goes_to_the_far_end_whole() {
        let (_, far, ..) = polled(0x100);
        assert_eq!(far.records(), [Record::Frame(vec![0xC1, 0xBF])]);
    }

    #[test]
    fn the_initialize_holds_the_leads_up_and_tells_the_far_end_once() {
        let mut c = CommunicationsIoc::new(vec![0x22]);
        let far = Scripted::default();
        c.connect(0x22, Box::new(far.clone()));
        let mut s = Store::default();
        for _ in 0..2 {
            c.fob(&fob(0x22, INITIALIZE, 0x88, 0x4000, [0x80, 0, 0, 0, 0, 0]), &mut s).unwrap();
        }
        let up = Record::Signals(Signals { dtr: true, rts: true, cts_down: false }).bytes();
        assert_eq!(far.0.lock().unwrap().states, [up]);
    }

    #[test]
    fn the_answer_with_the_final_bit_ends_the_read_frame_and_trailer() {
        let (mut c, far, mut s, read) = polled(0x100);
        // XID response, final bit, format 3
        far.send(Record::Frame(vec![0xC1, 0xBF, 0x32, 0x02]));
        assert!(c.due(s.tod), "a frame for the read out: the OU task looks again");
        assert_eq!(c.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(count(&mut s), 7, "the frame and its three bytes");
        assert_eq!(stored(&mut s, 7), [0xC1, 0xBF, 0x32, 0x02, 0x00, 0x00, 0x07]);
        assert_eq!(s.read(VirtualAddress::new(READ_AT + 0xC), 2).unwrap(), [0, 0], "FOB +C zero");
        assert_eq!(usize::from(count(&mut s)) - 5, 2, "the line I/O manager's information: the count less five");
        assert!(!c.due(s.tod + 2 * IDLE_TIME), "the poll was answered: no idle time-out");
    }

    #[test]
    fn the_frames_of_one_answer_share_the_read_in_their_order() {
        let (mut c, far, mut s, read) = polled(0x100);
        far.send(Record::Followed(vec![0xC1, 0x00, 0x11]));
        far.send(Record::Frame(vec![0xC1, 0x12, 0x22, 0x33]));
        c.due(s.tod);
        assert_eq!(c.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(count(&mut s), 6 + 7);
        assert_eq!(stored(&mut s, 13), [0xC1, 0x00, 0x11, 0, 0, 6, 0xC1, 0x12, 0x22, 0x33, 0, 0, 7]);
    }

    #[test]
    fn frames_without_the_final_bit_wait_for_it_or_the_idle_time() {
        let (mut c, far, mut s, read) = polled(0x100);
        far.send(Record::Frame(vec![0xC1, 0x00, 0x11]));
        assert!(c.due(s.tod));
        assert_eq!(c.poll(&read, &mut s), Ok(None), "more of the answer to come");
        s.tod += IDLE_TIME;
        assert!(c.due(s.tod));
        assert_eq!(c.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)), "the idle time out ends it with what came");
        assert_eq!(count(&mut s), 6);
    }

    #[test]
    fn a_frame_after_a_full_buffer_waits_for_the_next_read() {
        let (mut c, far, mut s, read) = polled(8);
        far.send(Record::Followed(vec![0xC1, 0x00, 0x11]));
        far.send(Record::Frame(vec![0xC1, 0x12, 0x22, 0x33]));
        c.due(s.tod);
        assert_eq!(c.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(count(&mut s), 6, "only the first fits");
        let again = fob_at(READ_AT, 0x2A, READ_DATA, 0x88, BUFFER, [0, 0x40, 0, 0, 0, 0]);
        assert_eq!(c.fob(&again, &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)), "the next read takes the frame at once");
        assert_eq!(count(&mut s), 7);
    }

    #[test]
    fn a_frame_larger_than_the_buffer_is_lost_and_the_poll_goes_unanswered() {
        let (mut c, far, mut s, read) = polled(4);
        far.send(Record::Frame(vec![0xC1, 0xBF, 1, 2, 3]));
        c.due(s.tod);
        assert_eq!(c.poll(&read, &mut s), Ok(None));
        s.tod += IDLE_TIME;
        c.due(s.tod);
        assert_eq!(c.poll(&read, &mut s), Ok(Some(IDLE_TIME_OUT)));
        assert_eq!(count(&mut s), 0);
    }

    #[test]
    fn a_reset_drops_the_frames_not_taken() {
        let (mut c, far, mut s, read) = polled(0x100);
        far.send(Record::Frame(vec![0xC1, 0x00, 0x11]));
        c.due(s.tod);
        assert_eq!(c.fob(&fob(0x22, RESET, 0x80, 0, [0x80, 0, 0, 0, 0, 0]), &mut s), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(c.poll(&read, &mut s), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(count(&mut s), 0, "the reset's read ends with nothing read");
        let again = fob_at(READ_AT, 0x2A, READ_DATA, 0x88, BUFFER, [0, 0x40, 0, 0, 0, 0]);
        assert_eq!(c.fob(&again, &mut s), Ok(FobEnd::Pending), "the frame went with the reset");
    }

    #[test]
    fn the_far_end_coming_and_going_is_noted() {
        let (mut c, far, s, _) = polled(0x100);
        c.due(s.tod);
        far.0.lock().unwrap().gone = true;
        c.due(s.tod);
        let notes = c.take_notes();
        assert!(notes.iter().any(|n| n.ends_with("the far end is there")), "{notes:?}");
        assert!(notes.iter().any(|n| n.ends_with("nobody is at the far end")), "{notes:?}");
    }
}
