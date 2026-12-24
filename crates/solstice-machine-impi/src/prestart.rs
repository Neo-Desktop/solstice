//! The IPL exchange of a machine whose MFIOP runs its own code (the 9404 B10's 2507), before
//! any IMPI instruction runs: the system processor's side of it.
//!
//! The card's code resets the system processor (bus unit 0), wraps a message through it, asks
//! it which control store to load and hands the control store over in blocks the processor
//! fetches from the card's storage.  The started microcode then asks for its starting loads by
//! id and places each block where it wants the load, writes its own fields into main storage,
//! says it is initialised, serves the card's reads of main storage through the processor and
//! answers the card's notice.  The microcode is not run: [`SystemProcessor`] plays unit 0 for
//! that exchange, message by message, and [`prestart`] hands the main storage it assembled to
//! the IMPI engine ([`Handover`]).  The engine starts there; the system's own "loading
//! complete" (CF 0x71) and the card's "continue" are the running bus's.
//!
//! The stand-in's choices: the answers' timing ([`REPLY_NS`], [`START_NS`]); the control
//! store's id, the loads asked for, their order and where they go (the [`Load`]s its caller
//! gives: the addresses the engine's own hand-over uses, [`crate::handover`]); the reset's
//! status and the ready bit of the status read; the answers' contents (an echo, zeros).

use std::collections::VecDeque;

use solstice_bus::wire::{IPL_CLASS, MAINT_CLASS};
pub use solstice_mfiop_2507::Time;
use solstice_mfiop_2507::{Answer, Send, System};

use crate::handover::Contract;

/// The card as [`prestart`] drives it.
pub trait CardSide {
    /// The card's time.
    fn now(&self) -> Time;
    /// One step of the card's (its processor, its devices, its panel), `unit0` on the bus.
    fn step(&mut self, unit0: &mut dyn System) -> Result<(), String>;
    /// `len` bytes of the card's storage at `at`; `None` when they are not all there.
    fn storage(&self, at: u32, len: usize) -> Option<&[u8]>;
    fn storage_mut(&mut self, at: u32, len: usize) -> Option<&mut [u8]>;
    /// The card's bus adapter takes a message from the system now (its code took the last).
    fn takes_message(&mut self) -> bool;
    /// A message from the system into the card's inbound ring; `false` when the card's code
    /// has not laid the ring out yet.
    fn deliver(&mut self, message: [u32; 4]) -> bool;
    /// The card's lines for the run's trace since the last call, with its time.
    fn take_lines(&mut self) -> Vec<(Time, String)> {
        Vec::new()
    }
}

/// From a send of the card's to unit 0's answering message: a stand-in's choice.
pub const REPLY_NS: u64 = 50_000;
/// From the control store's last block to the microcode's first request: a stand-in's choice.
pub const START_NS: u64 = 1_000_000;
/// A sector of a load: what one block's sector count counts.
pub const SECTOR: usize = 512;

/// Port CF's functions in the exchange.
pub const WRAP: u8 = 0x00;
pub const LOAD_ID: u8 = 0x02;
pub const BLOCK: u8 = 0x03;
/// A block's function word bit: the load's last block.
pub const LAST_BLOCK: u32 = 0x8000;
pub const LOAD_REQUEST: u8 = 0x70;
pub const LOADING_COMPLETE: u8 = 0x71;
/// Port CE's functions in the exchange.
pub const INITIALIZED: u8 = 0x61;
pub const MAIN_STORAGE: u8 = 0x62;
pub const NOTICE: u8 = 0x64;
/// A direct select of unit 0: reset the processor; read its status.
pub const RESET: u16 = 0xFF;
/// The second reset the card's program sends, after a reset, when the processor's status asks
/// for it (seen on an IPL from side B: function 0x8000).
pub const RESET_SECOND: u16 = 0xFE;
pub const STATUS: u16 = 0xB1;
/// The status read's first long once the processor is reset: bit 24, ready.
pub const READY: u32 = 0x0100_0000;

/// A direct select of unit 0 to its scan interface: answered by a CE 0x63 message.
pub const SCAN: u16 = 0xD9;
pub const SCAN_ANSWER: u8 = 0x63;
/// The scan answer's first long: bits 16-18 set, the operation done (what the card's scripts
/// test; the rest of the long a stand-in's zeros).
pub const SCAN_DONE: u32 = 0x0007_0000;

/// The processor's scan rings the card's IPL diagnostics shift whole, by ring number, and their
/// lengths in bits (INFERRED: the counts the card's own scripts shift each ring by).
pub const RINGS: [(u8, usize); 7] = [(0x60, 851), (0xE0, 851), (0x50, 739), (0x40, 303), (0x30, 470), (0x20, 362), (0x10, 390)];

/// The control that captures the processor's latches when the scan mask is set.
const CAPTURE: u32 = 0xD800_8000;

/// The scan rings as shift registers: a scan in shifts its bits in at the tail and the oldest
/// out at the head; a scan out shifts the head out and back in at the tail.  A ring scanned
/// whole reads back what was scanned into it, as often as it is read, and a ring is not
/// disturbed by another's scans (a healthy ring, as the card's ring test wants).  The one
/// exception is the capture window (`capture`).
#[derive(Clone, Debug, Default)]
pub(crate) struct ScanRings {
    selected: Option<u8>,
    rings: Vec<(u8, VecDeque<bool>)>,
    /// The scan mask, the low byte of the last `D08000xx`: zero until one sets it, and kept
    /// across ring selects.
    mask: u8,
}

impl ScanRings {
    /// A `D8008000` with the scan mask non-zero is a capture window: the selected ring's latches
    /// take what the processor's logic holds.  A stand-in's choice: the logic is not modelled,
    /// the diagnostics check only that the window changed the latches scanned in, and zeros are
    /// the value declared.  With the mask zero the window leaves the rings alone.
    fn capture(&mut self) {
        if self.mask == 0 {
            return;
        }
        let Some(r) = self.selected else { return };
        if let Some((_, q)) = self.rings.iter_mut().find(|x| x.0 == r) {
            q.iter_mut().for_each(|b| *b = false);
        }
    }

    /// One scan operation (`data1` its command, `data2` the bits in): the bits out, or `None`
    /// for an operation not carried.
    pub(crate) fn operate(&mut self, data1: u32, data2: u32) -> Option<(u32, String)> {
        let n = match (data1 >> 8) & 0xFF {
            0 => 32,
            x => x as usize,
        };
        match data1 >> 24 {
            // a ring is selected whatever it is; a scan of one of no known length is not carried
            0xD1 => {
                let r = data1 as u8;
                if let (Some(&(_, len)), false) = (RINGS.iter().find(|x| x.0 == r), self.rings.iter().any(|x| x.0 == r)) {
                    self.rings.push((r, std::iter::repeat(false).take(len).collect()));
                }
                self.selected = Some(r);
                Some((0, format!("ring {r:02X} selected")))
            }
            0x40 if n <= 32 => {
                let r = self.selected?;
                let q = &mut self.rings.iter_mut().find(|x| x.0 == r)?.1;
                for i in 0..n {
                    q.pop_front();
                    q.push_back(data2 & (0x8000_0000 >> i) != 0);
                }
                Some((0, format!("ring {r:02X}: {n} bits in")))
            }
            0x50 if n <= 32 => {
                let r = self.selected?;
                let q = &mut self.rings.iter_mut().find(|x| x.0 == r)?.1;
                let mut v = 0u32;
                for i in 0..n {
                    let bit = q.pop_front().unwrap_or(false);
                    if bit {
                        v |= 0x8000_0000 >> i;
                    }
                    q.push_back(bit);
                }
                Some((v, format!("ring {r:02X}: {n} bits out")))
            }
            0xD8 if data1 == CAPTURE => {
                self.capture();
                Some((0, format!("control {data1:08X} taken (scan mask {:02X})", self.mask)))
            }
            // the clock and reset controls the ring test gives: taken (what they do to the
            // processor is not decoded; nothing of the rings changes)
            0x80 | 0x90 | 0xB0 | 0xC0 | 0xD8 => Some((0, format!("control {data1:08X} taken"))),
            0xD0 if (data1 >> 20) & 0xF == 8 => {
                self.mask = data1 as u8;
                Some((0, format!("control {data1:08X} taken: scan mask {:02X}", self.mask)))
            }
            // the processor's VPD word x: zeros (a stand-in's choice: what a B10's processor
            // holds there is not known; the card's VPD check refuses only all ones in the status
            // and one pattern in the word)
            0xD0 if (data1 >> 20) & 0xF == 4 => Some((0, format!("VPD word {} read: zeros", (data1 >> 16) & 0xF))),
            _ => None,
        }
    }
}

/// A CE 0x62 request block in the card's storage: its length, and its fields.
const MS_BLOCK: usize = 0x11A;
const MS_READ: u8 = 0x0B;
const MS_WRITE: u8 = 0x08;
/// The status in a CE 0xE2 answer (its function word's byte 2): an address beyond main storage,
/// an operation not known.
const MS_BEYOND: u32 = 0x81;
const MS_UNKNOWN: u32 = 0x85;

/// A load the microcode asks for, and where it puts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Load {
    pub id: u32,
    /// Main storage's real address of its first sector.
    pub at: usize,
    /// The most of it the microcode takes (the rest of its blocks is not placed).
    pub max: usize,
    pub what: &'static str,
}

/// Where unit 0 stands in the exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit0Phase {
    /// Powered, not reset yet.
    PoweredOn,
    /// Reset by the card: its status says ready; the control store comes in blocks.
    ControlStore,
    /// Started: asking for the starting loads; the one asked last.
    Loading { load: usize },
    /// The loads placed, the microcode's fields written, "initialised" (CE 0x61) said.
    Initialized,
    /// The card's notice (CE 0x64) answered: the engine starts.
    Started,
}

impl Unit0Phase {
    pub fn name(self) -> &'static str {
        match self {
            Unit0Phase::PoweredOn => "powered on, not reset",
            Unit0Phase::ControlStore => "taking the control store",
            Unit0Phase::Loading { .. } => "asking for the starting loads",
            Unit0Phase::Initialized => "initialised, serving the card's reads",
            Unit0Phase::Started => "started",
        }
    }
}

/// Why the exchange could not go on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrestartStop {
    /// The card sent what unit 0 has no answer for in this phase.
    Unexpected { at: Time, phase: Unit0Phase, send: Send },
    /// The card's bus channel moved bytes to or from the system's storage: nothing on this
    /// side has storage for it before the engine runs.
    BusChannel { at: Time, addr: u32, len: usize },
    /// A block or a request names storage that is not there.
    OutOfReach { at: Time, what: String },
    /// The card itself stopped.
    Card { at: Time, why: String },
    /// The card's time reached the limit: the phase, and what unit 0 last said.
    TimedOut { at: Time, phase: Unit0Phase },
}

impl std::fmt::Display for PrestartStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PrestartStop::Unexpected { at, phase, send } => write!(f, "at {} ms of the card's time ({}): the card sent {} -- unit 0 has no answer for it", at.ns() / 1_000_000, phase.name(), describe(send)),
            PrestartStop::BusChannel { at, addr, len } => write!(f, "at {} ms of the card's time: the card's bus channel moved {len:#x} bytes at the system's {addr:08x} before the system processor runs", at.ns() / 1_000_000),
            PrestartStop::OutOfReach { at, what } => write!(f, "at {} ms of the card's time: {what}", at.ns() / 1_000_000),
            PrestartStop::Card { at, why } => write!(f, "at {} ms of the card's time: the card stopped: {why}", at.ns() / 1_000_000),
            PrestartStop::TimedOut { at, phase } => write!(f, "the card's time reached {} s with unit 0 {}", at.ns() / 1_000_000_000, phase.name()),
        }
    }
}

/// A send, in words.
pub fn describe(s: &Send) -> String {
    format!("{} unit {} port {:02X} function {:08X} data {:08X} {:08X}", if s.start == 0 { "a direct select (start 0) to" } else { "a message to" }, s.unit, s.port, s.function, s.data[0], s.data[1])
}

/// What the exchange leaves for the engine.
#[derive(Clone, Debug)]
pub struct Handover {
    /// Main storage as the microcode leaves it.
    pub main_store: Vec<u8>,
    /// The card's time then.
    pub at: Time,
    /// Each load placed: its id, where, how many bytes.
    pub placed: Vec<(u32, usize, usize)>,
}

/// A block the card offered: unit 0 fetches it from the card's storage when it is due.
#[derive(Clone, Copy, Debug)]
struct Block {
    from: u32,
    first: usize,
    sectors: usize,
    last: bool,
}

/// Unit 0 for the IPL exchange: the processor reset and loaded, then its microcode started.
pub struct SystemProcessor {
    phase: Unit0Phase,
    /// The control store's load id the processor reports (CF 0x02).
    cs_id: u32,
    wanted: Vec<Load>,
    /// What the microcode writes beside its loads, and main storage's size.
    contract: Contract,
    main_store: Vec<u8>,
    /// The card's time at its last step.
    now: Time,
    /// Messages for the card, each from its time on.
    to_card: VecDeque<(Time, [u32; 4])>,
    blocks: VecDeque<(Time, Block)>,
    /// CE 0x62 request blocks to serve, at the card's address.
    reads: VecDeque<(Time, u32)>,
    placed: Vec<(u32, usize, usize)>,
    control_store_blocks: usize,
    rings: ScanRings,
    /// Scan operations answered, and the last one told.
    scans: u64,
    stop: Option<PrestartStop>,
    /// What unit 0 did, for the run's trace, with the card's time.
    pub lines: Vec<(Time, String)>,
}

impl SystemProcessor {
    /// Unit 0 with its control store `cs_id`, to ask for `wanted` in order and write
    /// `contract`'s microcode fields ([`Contract::microcode_fields`]) into a main storage of
    /// `contract.main_store` bytes.
    pub fn new(cs_id: u32, wanted: Vec<Load>, contract: Contract) -> SystemProcessor {
        let main_store = vec![0; contract.main_store as usize];
        SystemProcessor { phase: Unit0Phase::PoweredOn, cs_id, wanted, contract, main_store, now: Time::ZERO, to_card: VecDeque::new(), blocks: VecDeque::new(), reads: VecDeque::new(), placed: Vec::new(), control_store_blocks: 0, rings: ScanRings::default(), scans: 0, stop: None, lines: Vec::new() }
    }

    /// The processor as the card's reset left it while the system ran (a re-IPL of the card's
    /// code): its status says ready, the control store comes next.
    pub fn reset_by_the_card(mut self) -> SystemProcessor {
        self.phase = Unit0Phase::ControlStore;
        self
    }

    pub fn phase(&self) -> Unit0Phase {
        self.phase
    }

    fn say(&mut self, text: String) {
        self.lines.push((self.now, format!("UNIT0| {text}")));
    }

    fn answer_later(&mut self, port: u8, function: u32, data: [u32; 2]) {
        self.to_card.push_back((self.now.after(REPLY_NS), [u32::from(port), function, data[0], data[1]]));
    }

    fn unexpected(&mut self, send: Send) -> Answer {
        if self.stop.is_none() {
            self.stop = Some(PrestartStop::Unexpected { at: self.now, phase: self.phase, send });
        }
        Answer::NoUnit
    }

    /// The microcode's next request, or (all placed) its fields and "initialised".
    fn next_load(&mut self, after: u64) {
        let next = match self.phase {
            Unit0Phase::ControlStore => 0,
            Unit0Phase::Loading { load } => load + 1,
            _ => return,
        };
        let at = self.now.after(after);
        match self.wanted.get(next) {
            Some(l) => {
                let (id, what) = (l.id, l.what);
                self.phase = Unit0Phase::Loading { load: next };
                self.to_card.push_back((at, [u32::from(IPL_CLASS), u32::from(LOAD_REQUEST), id, 0]));
                self.say(format!("the microcode asks for load {id:08X} (CF 0x70): {what}"));
            }
            None => {
                self.contract.microcode_fields(&mut self.main_store);
                self.phase = Unit0Phase::Initialized;
                self.to_card.push_back((at, [u32::from(MAINT_CLASS), u32::from(INITIALIZED), 0, 0]));
                self.say("the microcode's fields written (main-storage VPD, MCA, system VPD); initialised (CE 0x61)".into());
            }
        }
    }

    /// A block fetched from the card's storage: discarded (the control store), or placed.
    fn fetch(&mut self, b: Block, card: &mut dyn CardSide) -> Result<(), PrestartStop> {
        let n = b.sectors * SECTOR;
        let at = self.now;
        let Some(data) = card.storage(b.from, n).map(<[u8]>::to_vec) else {
            return Err(PrestartStop::OutOfReach { at, what: format!("a block of {} sectors at the card's {:06x} runs past its storage", b.sectors, b.from) });
        };
        match self.phase {
            Unit0Phase::ControlStore => {
                // the microcode is not run: its control store is taken and let go
                self.control_store_blocks += 1;
                if b.last {
                    self.say(format!("the control store taken: {} blocks (not kept: the microcode is not run); the processor starts", self.control_store_blocks));
                }
            }
            Unit0Phase::Loading { load } => {
                let l = self.wanted[load].clone();
                let off = b.first * SECTOR;
                let take = n.min(l.max.saturating_sub(off));
                let to = l.at + off;
                let Some(m) = self.main_store.get_mut(to..to + take) else {
                    return Err(PrestartStop::OutOfReach { at, what: format!("load {:08X}'s sectors {:#x}.. go to {to:#x}, past main storage", l.id, b.first) });
                };
                m.copy_from_slice(&data[..take]);
                match self.placed.last_mut() {
                    Some(p) if p.0 == l.id => p.2 = p.2.max(off + take),
                    _ => self.placed.push((l.id, l.at, off + take)),
                }
                if b.last {
                    let len = self.placed.last().map_or(0, |p| p.2);
                    self.say(format!("load {:08X} placed at {:#x}, {len:#x} bytes", l.id, l.at));
                }
            }
            // a block the card offers after the last load's last block, or before the first
            phase => return Err(PrestartStop::OutOfReach { at, what: format!("the card offered a block of {} sectors at its {:06x} while unit 0 is {}: no load is under way", b.sectors, b.from, phase.name()) }),
        }
        self.answer_later(IPL_CLASS, u32::from(BLOCK) | 0x80, [(b.sectors as u32) << 16 | b.first as u32, b.from]);
        if b.last {
            let after = if self.phase == Unit0Phase::ControlStore { START_NS } else { REPLY_NS };
            self.next_load(after);
        }
        Ok(())
    }

    /// A CE 0x62 request: main storage read or written through the processor for the card.
    fn serve(&mut self, block: u32, card: &mut dyn CardSide) -> Result<(), PrestartStop> {
        let at = self.now;
        let Some(b) = card.storage_mut(block, MS_BLOCK) else {
            return Err(PrestartStop::OutOfReach { at, what: format!("a main-storage request block at the card's {block:06x} runs past its storage") });
        };
        let op = b[0];
        let addr = b[2..8].iter().fold(0u64, |a, &x| a << 8 | u64::from(x));
        // bit 47 of the address says real (inferred): masked
        let real = (addr & 0x7FFF_FFFF_FFFF) as usize;
        let len = usize::from(b[0xC]) + 1;
        let (status, what) = match (op, self.main_store.get(real..real + len)) {
            (_, None) => (MS_BEYOND, format!("{real:#x} + {len:#x}: beyond main storage")),
            (MS_READ, Some(m)) => {
                b[0x10..0x10 + len].copy_from_slice(m);
                b[0x110..0x118].fill(0);
                b[0x118] = (len - 1) as u8;
                (0, format!("read {len:#x} bytes at {real:#x}"))
            }
            (MS_WRITE, Some(_)) => {
                let d = b[0x10..0x10 + len].to_vec();
                self.main_store[real..real + len].copy_from_slice(&d);
                (0, format!("wrote {len:#x} bytes at {real:#x}"))
            }
            (op, Some(_)) => (MS_UNKNOWN, format!("operation {op:02x}, not known")),
        };
        self.say(format!("the card's main-storage request (CE 0x62, block at {block:06x}): {what}; answered CE 0xE2 status {status:02x}"));
        self.answer_later(MAINT_CLASS, status << 8 | u32::from(MAIN_STORAGE) | 0x80, [0, 0]);
        Ok(())
    }

    /// What is due at the card's time `now`: blocks fetched, requests served, a message
    /// delivered when the card takes one.
    fn due(&mut self, card: &mut dyn CardSide) -> Result<(), PrestartStop> {
        self.now = card.now();
        while let Some(&(_, b)) = self.blocks.front().filter(|b| b.0 <= self.now) {
            self.blocks.pop_front();
            self.fetch(b, card)?;
        }
        while let Some(&(_, r)) = self.reads.front().filter(|r| r.0 <= self.now) {
            self.reads.pop_front();
            self.serve(r, card)?;
        }
        if let Some(&(when, m)) = self.to_card.front() {
            if when <= self.now && card.takes_message() && card.deliver(m) {
                self.to_card.pop_front();
            }
        }
        Ok(())
    }

    /// Nothing waits on unit 0's side.
    fn idle(&self) -> bool {
        self.to_card.is_empty() && self.blocks.is_empty() && self.reads.is_empty()
    }
}

impl System for SystemProcessor {
    fn send(&mut self, s: Send) -> Answer {
        let taken = Answer::Completed { status: 0, reply: [0, 0] };
        if s.unit != 0 && s.start == 0 {
            // no other unit is on the bus before the system runs: a direct select to one finds
            // nobody (a stand-in's choice: what the bus answers for an empty unit address)
            self.say(format!("{}: no unit answers", describe(&s)));
            return Answer::NoUnit;
        }
        if s.unit != 0 {
            return self.unexpected(s);
        }
        let function = (s.function & 0xFF) as u8;
        match (s.port & 0xFF, function, self.phase) {
            (RESET, _, Unit0Phase::PoweredOn | Unit0Phase::ControlStore) => {
                self.phase = Unit0Phase::ControlStore;
                self.say("reset by the card (direct select FF): status 0".into());
                taken
            }
            (RESET_SECOND, _, Unit0Phase::ControlStore) => {
                // a stand-in's choice: taken as the reset was (status 0); what it resets beyond
                // FF is not known
                self.say(format!("the second reset by the card (direct select FE, function {:08X}): status 0", s.function));
                taken
            }
            (STATUS, _, phase) => {
                let ready = if phase == Unit0Phase::PoweredOn { 0 } else { READY };
                Answer::Completed { status: 0, reply: [ready, 0] }
            }
            (p, WRAP, Unit0Phase::ControlStore) if p == u16::from(IPL_CLASS) => {
                self.say(format!("the message wrap (CF 0x00 {:08X} {:08X}): echoed", s.data[0], s.data[1]));
                self.answer_later(IPL_CLASS, u32::from(WRAP) | 0x80, s.data);
                taken
            }
            (p, LOAD_ID, Unit0Phase::ControlStore) if p == u16::from(IPL_CLASS) => {
                let id = self.cs_id;
                self.say(format!("which control store (CF 0x02): {id:08X}"));
                self.answer_later(IPL_CLASS, u32::from(LOAD_ID) | 0x80, [id, 0]);
                taken
            }
            (p, BLOCK, Unit0Phase::ControlStore | Unit0Phase::Loading { .. }) if p == u16::from(IPL_CLASS) => {
                let b = Block { from: s.data[1], first: (s.data[0] & 0xFFFF) as usize, sectors: (s.data[0] >> 16) as usize, last: s.function & LAST_BLOCK != 0 };
                // unit 0 fetches the block by its own DMA: half the answer's time
                self.blocks.push_back((self.now.after(REPLY_NS / 2), b));
                taken
            }
            (SCAN, _, Unit0Phase::ControlStore) => match self.rings.operate(s.data[0], s.data[1]) {
                Some((out, what)) => {
                    self.scans += 1;
                    if s.data[0] >> 24 == 0xD1 || s.data[0] >> 24 != 0x40 && s.data[0] >> 24 != 0x50 {
                        self.say(format!("scan {:08X} {:08X}: {what} (scan operations so far: {})", s.data[0], s.data[1], self.scans));
                    }
                    // the answer after the send's own completion (the bus adapter's time for it)
                    let completion = self.answer_ns(&s);
                    self.to_card.push_back((self.now.after(completion + REPLY_NS), [u32::from(MAINT_CLASS), u32::from(SCAN_ANSWER), SCAN_DONE, out]));
                    taken
                }
                None => self.unexpected(s),
            },
            (p, MAIN_STORAGE, Unit0Phase::Initialized) if p == u16::from(MAINT_CLASS) => {
                self.reads.push_back((self.now.after(REPLY_NS / 2), s.data[0]));
                taken
            }
            (p, NOTICE, Unit0Phase::Initialized) if p == u16::from(MAINT_CLASS) => {
                self.say(format!("the card's notice (CE 0x64 {:08X} {:08X}): answered CE 0xE4; the engine starts", s.data[0], s.data[1]));
                self.answer_later(MAINT_CLASS, u32::from(NOTICE) | 0x80, [0, 0]);
                self.phase = Unit0Phase::Started;
                taken
            }
            _ => self.unexpected(s),
        }
    }

    fn fetch(&mut self, addr: u32, into: &mut [u8]) -> bool {
        if self.stop.is_none() {
            self.stop = Some(PrestartStop::BusChannel { at: self.now, addr, len: into.len() });
        }
        false
    }

    fn store(&mut self, addr: u32, from: &[u8]) -> bool {
        if self.stop.is_none() {
            self.stop = Some(PrestartStop::BusChannel { at: self.now, addr, len: from.len() });
        }
        false
    }
}

/// The card's and unit 0's lines in the order of their times, each after the card's time in
/// milliseconds.
fn told(card: &mut dyn CardSide, unit0: &mut SystemProcessor, log: &mut Vec<String>) {
    let mut lines = card.take_lines();
    if lines.is_empty() && unit0.lines.is_empty() {
        return;
    }
    lines.append(&mut unit0.lines);
    lines.sort_by_key(|l| l.0);
    log.extend(lines.into_iter().map(|(t, l)| format!("{:>10.3} ms {l}", t.ns() as f64 / 1e6)));
}

/// Run the card and unit 0's stand-in from power on until the engine starts (unit 0's notice
/// answered and delivered, nothing waiting on its side), or until the card's time `limit`;
/// what both said onto `log`.
pub fn prestart(card: &mut dyn CardSide, unit0: &mut SystemProcessor, limit: Time, log: &mut Vec<String>) -> Result<Handover, PrestartStop> {
    let r = run(card, unit0, limit);
    told(card, unit0, log);
    r
}

fn run(card: &mut dyn CardSide, unit0: &mut SystemProcessor, limit: Time) -> Result<Handover, PrestartStop> {
    loop {
        unit0.due(card)?;
        if unit0.phase == Unit0Phase::Started && unit0.idle() {
            return Ok(Handover { main_store: std::mem::take(&mut unit0.main_store), at: unit0.now, placed: unit0.placed.clone() });
        }
        if unit0.now >= limit {
            return Err(PrestartStop::TimedOut { at: unit0.now, phase: unit0.phase });
        }
        if let Err(why) = card.step(unit0) {
            return Err(PrestartStop::Card { at: unit0.now, why });
        }
        if let Some(s) = unit0.stop.take() {
            return Err(s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handover::{Contract, MS_DEFAULT};

    /// A card that plays the exchange as a script: each step it sends what its script says
    /// next, once the answer it waits for has come; its storage holds three made-up loads.
    struct Scripted {
        now: Time,
        ram: Vec<u8>,
        inbound: Vec<[u32; 4]>,
        sent: Vec<Send>,
        /// Sends to make, each once the inbound list holds the count before it.
        script: VecDeque<(usize, Send)>,
        /// Loads in storage: id -> (address, sectors).
        loads: Vec<(u32, u32, u32)>,
        laid_out: bool,
        /// One block more offered after a load's last.
        extra: bool,
    }

    fn send(port: u16, function: u32, data: [u32; 2]) -> Send {
        Send { start: 1, unit: 0, port, function, data }
    }

    impl Scripted {
        fn new(script: Vec<(usize, Send)>) -> Scripted {
            let mut ram = vec![0u8; 0x10_0000];
            // three loads of 1, 2 and 3 sectors, each sector filled with its load's mark
            let loads = vec![(0x8070_0810, 0x1_0000, 1), (0x8070_0820, 0x2_0000, 2), (0x8070_0800, 0x3_0000, 3)];
            for &(id, at, n) in &loads {
                ram[at as usize..(at + n * 512) as usize].fill(id as u8);
            }
            Scripted { now: Time::ZERO, ram, inbound: Vec::new(), sent: Vec::new(), script: script.into(), loads, laid_out: true, extra: false }
        }
    }

    impl CardSide for Scripted {
        fn now(&self) -> Time {
            self.now
        }
        fn step(&mut self, unit0: &mut dyn System) -> Result<(), String> {
            self.now = self.now.after(1_000);
            if self.script.front().is_some_and(|s| s.0 <= self.inbound.len()) {
                let (_, s) = self.script.pop_front().unwrap();
                self.sent.push(s);
                if unit0.send(s) == Answer::NoUnit {
                    return Ok(());
                }
            }
            // a load request: its sectors offered in one-sector blocks, the last marked
            if let Some(m) = self.inbound.last().filter(|m| m[1] == 0x70).copied() {
                if let Some(&(_, at, n)) = self.loads.iter().find(|l| l.0 == m[2]) {
                    self.inbound.push([0, 0, 0, 0]);
                    for k in 0..n {
                        let f = 3 | if k + 1 == n { LAST_BLOCK } else { 0 };
                        unit0.send(send(0xCF, f, [1 << 16 | k, at + 512 * k]));
                    }
                    if self.extra {
                        unit0.send(send(0xCF, 3, [1 << 16 | n, at]));
                    }
                }
            }
            Ok(())
        }
        fn storage(&self, at: u32, len: usize) -> Option<&[u8]> {
            self.ram.get(at as usize..at as usize + len)
        }
        fn storage_mut(&mut self, at: u32, len: usize) -> Option<&mut [u8]> {
            self.ram.get_mut(at as usize..at as usize + len)
        }
        fn takes_message(&mut self) -> bool {
            true
        }
        fn deliver(&mut self, m: [u32; 4]) -> bool {
            if self.laid_out {
                self.inbound.push(m);
            }
            self.laid_out
        }
    }

    fn loads() -> Vec<Load> {
        vec![
            Load { id: 0x8070_0810, at: 0, max: 0x200, what: "the CAT" },
            Load { id: 0x8070_0820, at: 0x3_0000, max: 0x1_0000, what: "a load in two sectors" },
            Load { id: 0x8070_0800, at: 0x6_0000, max: 0x400, what: "the nucleus, two sectors of its three" },
        ]
    }

    /// The card's side of a whole IPL exchange, as the card's code makes it.
    fn ipl_script() -> Vec<(usize, Send)> {
        let reset = Send { start: 0, unit: 0, port: RESET, function: 0x8000, data: [0, 0] };
        let status = Send { start: 0, unit: 0, port: STATUS, function: 0, data: [0, 0] };
        vec![
            (0, reset),
            (0, status),
            (0, send(0xCF, 0x00, [0x5555_5555, 0xAAAA_AAAA])),
            (1, send(0xCF, 0x02, [0, 0])),
            // the control store: two blocks, the second the last
            (2, send(0xCF, 0x03, [1 << 16, 0x8_0000])),
            (3, send(0xCF, 0x8003, [1 << 16 | 1, 0x8_0200])),
            // after the three loads (3 requests + 6 blocks answered + 3 markers) and CE 0x61:
            // two reads of main storage, then the notice
            (4 + 3 * 2 + 6 + 1, send(0xCE, 0x62, [0x9_0000, 0x119])),
            (4 + 3 * 2 + 6 + 2, send(0xCE, 0x64, [0x0D00_0000, 0])),
        ]
    }

    #[test]
    fn the_exchange_runs_to_the_start_with_the_loads_where_the_microcode_puts_them() {
        let mut card = Scripted::new(ipl_script());
        // the read request: 0x20 bytes at real 0x1A00 (the main-storage VPD)
        card.ram[0x9_0000] = MS_READ;
        card.ram[0x9_0002..0x9_0008].copy_from_slice(&[0x80, 0, 0, 0, 0x1A, 0]);
        card.ram[0x9_000C] = 0x1F;
        let contract = Contract::new(MS_DEFAULT).unwrap();
        let mut unit0 = SystemProcessor::new(0x8174_0110, loads(), contract.clone());
        let h = prestart(&mut card, &mut unit0, Time::from_ns(1_000_000_000), &mut Vec::new()).unwrap();
        // the answers, in order: wrap echo, the id, two control-store blocks, then per load the
        // request and its blocks, then CE 0x61, CE 0xE2, CE 0xE4
        let fns: Vec<u32> = card.inbound.iter().filter(|m| m[0] != 0).map(|m| m[1]).collect();
        assert_eq!(fns, vec![0x80, 0x82, 0x83, 0x83, 0x70, 0x83, 0x70, 0x83, 0x83, 0x70, 0x83, 0x83, 0x83, 0x61, 0xE2, 0xE4]);
        assert_eq!(card.inbound[1], [0xCF, 0x82, 0x8174_0110, 0]);
        assert_eq!(card.inbound[0], [0xCF, 0x80, 0x5555_5555, 0xAAAA_AAAA]);
        assert_eq!(&h.main_store[0xC0..0x200], &[0x10u8; 0x140][..], "the CAT page past the MCA's fields");
        assert!(h.main_store[0x3_0000..0x3_0400].iter().all(|&b| b == 0x20));
        assert!(h.main_store[0x6_0000..0x6_0400].iter().all(|&b| b == 0x00), "the nucleus's mark is 00");
        assert_eq!(h.placed, vec![(0x8070_0810, 0, 0x200), (0x8070_0820, 0x3_0000, 0x400), (0x8070_0800, 0x6_0000, 0x400)]);
        // the microcode's fields are in: the main-storage VPD the card read
        let mut expect = vec![0u8; MS_DEFAULT as usize];
        contract.microcode_fields(&mut expect);
        assert_eq!(&h.main_store[0x1A00..0x1A40], &expect[0x1A00..0x1A40]);
        assert_eq!(&card.ram[0x9_0010..0x9_0030], &expect[0x1A00..0x1A20], "the read's data in the card's block");
        assert_eq!(card.ram[0x9_0118], 0x1F);
        assert_eq!(unit0.phase(), Unit0Phase::Started);
    }

    /// A block the card offers after a load's last one is a stop that says so, not a panic.
    #[test]
    fn a_block_after_the_last_loads_last_stops_by_name() {
        let mut card = Scripted::new(ipl_script());
        card.extra = true;
        let mut unit0 = SystemProcessor::new(0x8174_0110, loads(), Contract::new(MS_DEFAULT).unwrap());
        let stop = prestart(&mut card, &mut unit0, Time::from_ns(1_000_000_000), &mut Vec::new()).unwrap_err();
        assert!(stop.to_string().contains("no load is under way"), "{stop}");
    }

    #[test]
    fn a_send_unit_0_has_no_answer_for_stops_with_what_it_was() {
        let stray = send(0xCE, 0x4A, [1, 2]);
        let mut card = Scripted::new(vec![(0, Send { start: 0, unit: 0, port: RESET, function: 0, data: [0, 0] }), (0, stray)]);
        let mut unit0 = SystemProcessor::new(0, loads(), Contract::new(MS_DEFAULT).unwrap());
        let stop = prestart(&mut card, &mut unit0, Time::from_ns(1_000_000_000), &mut Vec::new()).unwrap_err();
        assert_eq!(stop, PrestartStop::Unexpected { at: Time::from_ns(1_000), phase: Unit0Phase::ControlStore, send: stray });
        assert!(stop.to_string().contains("port CE function 0000004A"), "{stop}");
    }

    #[test]
    fn the_status_read_says_ready_only_after_the_reset() {
        let mut unit0 = SystemProcessor::new(0, loads(), Contract::new(MS_DEFAULT).unwrap());
        let status = Send { start: 0, unit: 0, port: STATUS, function: 0, data: [0, 0] };
        assert_eq!(unit0.send(status), Answer::Completed { status: 0, reply: [0, 0] });
        unit0.send(Send { start: 0, unit: 0, port: RESET, function: 0, data: [0, 0] });
        assert_eq!(unit0.send(status), Answer::Completed { status: 0, reply: [READY, 0] });
        // another unit: nobody answers a direct select to it, and a message to it is a stop
        assert_eq!(unit0.send(Send { unit: 31, ..status }), Answer::NoUnit);
        assert!(unit0.stop.is_none());
        assert_eq!(unit0.send(Send { unit: 1, start: 1, ..status }), Answer::NoUnit);
        assert!(matches!(unit0.stop, Some(PrestartStop::Unexpected { .. })));
    }

    #[test]
    fn a_card_that_never_lays_its_ring_out_times_out_waiting() {
        let mut card = Scripted::new(ipl_script());
        card.laid_out = false;
        let mut unit0 = SystemProcessor::new(0, loads(), Contract::new(MS_DEFAULT).unwrap());
        let stop = prestart(&mut card, &mut unit0, Time::from_ns(10_000_000), &mut Vec::new()).unwrap_err();
        assert!(matches!(stop, PrestartStop::TimedOut { phase: Unit0Phase::ControlStore, .. }), "{stop:?}");
    }

    #[test]
    fn a_ring_scanned_whole_reads_back_what_was_scanned_in() {
        let mut r = ScanRings::default();
        assert!(r.operate(0xD100_0040, 0).is_some());
        // 303 bits of ones in: the remainder chunk of 15 first, then nine of 32
        assert!(r.operate(0x4000_0F00, 0xFFFE_0000).is_some());
        for _ in 0..9 {
            r.operate(0x4000_0000, 0xFFFF_FFFF);
        }
        assert_eq!(r.operate(0x5000_0F00, 0).map(|x| x.0), Some(0xFFFE_0000));
        assert_eq!(r.operate(0x5000_0000, 0).map(|x| x.0), Some(0xFFFF_FFFF));
        for _ in 0..8 {
            r.operate(0x5000_0000, 0);
        }
        // read whole once, the ring holds its bits still
        assert_eq!(r.operate(0x5000_0F00, 0).map(|x| x.0), Some(0xFFFE_0000));
        assert!(r.operate(0xD100_0099, 0).is_some(), "any ring is selected");
        assert!(r.operate(0x4000_0000, 0).is_none(), "a ring of no known length is not scanned");
        assert!(r.operate(0xA000_0000, 0).is_none(), "an operation not carried");
        assert_eq!(r.operate(0xD047_0000, 0).map(|x| x.0), Some(0), "a VPD word");
    }

    /// Select ring `r` and scan `len` ones into it, the remainder chunk first, as the card does.
    fn scan_in_ones(rings: &mut ScanRings, r: u8, len: usize) {
        assert!(rings.operate(0xD100_0000 | r as u32, 0).is_some());
        let rem = len % 32;
        if rem != 0 {
            let ones = !(u32::MAX >> rem);
            assert_eq!(rings.operate(0x4000_0000 | (rem as u32) << 8, ones).map(|x| x.0), Some(0));
        }
        for _ in 0..len / 32 {
            assert_eq!(rings.operate(0x4000_0000, u32::MAX).map(|x| x.0), Some(0), "ring {r:02X} scans in");
        }
    }

    /// Select ring `r` and scan its `len` bits out: whether every one read was a one.
    fn reads_all_ones(rings: &mut ScanRings, r: u8, len: usize) -> bool {
        assert!(rings.operate(0xD100_0000 | r as u32, 0).is_some());
        let rem = len % 32;
        let mut all = true;
        if rem != 0 {
            all &= rings.operate(0x5000_0000 | (rem as u32) << 8, 0).map(|x| x.0) == Some(!(u32::MAX >> rem));
        }
        for _ in 0..len / 32 {
            all &= rings.operate(0x5000_0000, 0).map(|x| x.0) == Some(u32::MAX);
        }
        all
    }

    #[test]
    fn every_ring_of_known_length_scans_whole_e0_and_10_included() {
        let mut r = ScanRings::default();
        for &(ring, len) in &RINGS {
            scan_in_ones(&mut r, ring, len);
            assert!(reads_all_ones(&mut r, ring, len), "ring {ring:02X}");
        }
        for ring in [0x70, 0xC0, 0x00] {
            assert!(r.operate(0xD100_0000 | ring, 0).is_some(), "ring {ring:02X} is selected");
        }
    }

    #[test]
    fn without_the_scan_mask_a_capture_changes_no_ring() {
        let mut r = ScanRings::default();
        scan_in_ones(&mut r, 0x40, 303);
        assert!(r.operate(CAPTURE, 0).is_some());
        assert!(r.operate(0xD800_0000, 0).is_some());
        assert!(reads_all_ones(&mut r, 0x40, 303));
    }

    #[test]
    fn a_capture_with_the_scan_mask_set_clears_the_selected_ring_only() {
        let mut r = ScanRings::default();
        assert!(r.operate(0xD080_000E, 0).is_some());
        scan_in_ones(&mut r, 0x20, 362);
        scan_in_ones(&mut r, 0x40, 303);
        assert_eq!(r.mask, 0x0E, "the mask survives ring selects");
        assert!(r.operate(CAPTURE, 0).is_some());
        assert!(r.operate(0xD800_0000, 0).is_some());
        assert!(!reads_all_ones(&mut r, 0x40, 303), "the window changed ring 40's latches");
        assert!(r.operate(0xD100_0040, 0).is_some());
        assert_eq!(r.operate(0x5000_0000, 0).map(|x| x.0), Some(0), "zeros, the value declared");
        assert!(reads_all_ones(&mut r, 0x20, 362), "ring 20 keeps its ones");
    }

    #[test]
    fn the_scan_mask_cleared_makes_the_capture_change_nothing() {
        let mut r = ScanRings::default();
        assert!(r.operate(0xD080_000E, 0).is_some());
        scan_in_ones(&mut r, 0x40, 303);
        assert!(r.operate(0xD080_0000, 0).is_some());
        assert_eq!(r.mask, 0);
        assert!(r.operate(0xD100_0040, 0).is_some());
        assert!(r.operate(CAPTURE, 0).is_some());
        assert!(reads_all_ones(&mut r, 0x40, 303));
    }

    #[test]
    fn the_bus_channel_before_the_engine_runs_is_a_stop() {
        let mut unit0 = SystemProcessor::new(0, loads(), Contract::new(MS_DEFAULT).unwrap());
        assert!(!System::fetch(&mut unit0, 0x1000, &mut [0; 8]));
        assert!(matches!(unit0.stop, Some(PrestartStop::BusChannel { addr: 0x1000, len: 8, .. })));
    }
}
