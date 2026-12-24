//! A 2617 LAN I/O processor that runs its own code: the `solstice-lan-iop` board (a 68000, the
//! card's storage, its boot ROM and devices) at the card's bus position, in place of the port
//! [`crate::mfiop`] imitates.  A machine has it when its storage holds the card's ROM, the
//! user's own from the install tape (`init --lan-code-from TAP`).
//!
//! Nothing of the IPL exchange is carried out here: a message the system sends the card goes
//! into the board's bus adapter, and what the card's code sends goes on the bus.  The system's
//! storage is the card's to fetch from and store into through the adapter's data mover.
//!
//! The card is powered before the system looks at it: its ROM's power-on tests are run through
//! when the card is made.  From then on its code runs on the machine's time at a rate of its own
//! ([`INSTRUCTIONS_PER_SECOND`], chosen: the card's oscillator is not known), the system
//! processor busy or waiting ([`crate::card_clock`]).

use std::collections::VecDeque;

use solstice_cpu_impi::address::{RealAddress, VirtualAddress};
use solstice_cpu_impi::system::{BusFault, BusIo, Inbound, TOD_HZ};
use solstice_cpu_m68k::{Cpu, Stop};
use solstice_lan_iop::{Absent, Board, System};

use crate::block::hex;
use crate::card_clock::CardClock;
use crate::latency::IOP_REPLY_STEPS;
use crate::mfiop::src_code;

/// The card processor's rate, in instructions per second of the machine's time (chosen: a
/// 68000's order).  The system serves the card's loads only for a while after it starts the
/// card -- about 137 s, in which the card's storage test alone is 65 M instructions -- so the
/// card must not be much slower than a quarter of this.
pub const INSTRUCTIONS_PER_SECOND: u64 = 2_000_000;
// the board's timer counts 10 microseconds in the card's instructions: the two must agree
const _: () = assert!(INSTRUCTIONS_PER_SECOND == 100_000 * solstice_lan_iop::board::INSTRUCTIONS_PER_COUNT as u64);
/// The machine's time between looks, at which the card is run up to that time: 20 ms.  Every
/// message between the card and the system waits for a look.
pub const LOOK: u64 = TOD_HZ / 50;
/// The same while the card's line is open or it has work from the system: 2 ms.
pub const LOOK_BUSY: u64 = TOD_HZ / 500;
/// The most instructions the power-on tests may take, and how long the card is run on after
/// its first message before the system is let at it.
const POWER_ON_LIMIT: u64 = 200_000_000;
const POWER_ON_SETTLE: u64 = 100_000;

/// The transport's port: requests, their ends and the card's own requests up.
const TRANSPORT_CLASS: u8 = 0xC0;
/// Frames each way whose first bytes go to the trace.
/// What opens the card's part of a snapshot's state.
const STATE_MARK: u32 = 0x2617_C10E;
/// The same for a state whose messages for the card carry no time they were sent at: read, each
/// taken as sent before the card's next run.
const STATE_MARK_UNSTAMPED: u32 = 0x2617_C10D;
const WIRE_TRACED: u64 = 40;
/// The bytes the wire delivers between two looks, and what a frame costs beside its own
/// (preamble, check sequence, the gap).
const WIRE_FRAME_OVERHEAD: u64 = 24;
/// The wire's pace: 10 Mb/s of the machine's time, 1,250,000 bytes a second; and the most it
/// has ready after a quiet time, one full frame.  The credit is kept in bytes times [`TOD_HZ`]
/// (a TOD unit of the wire's time is worth `WIRE_BYTES_PER_SECOND` of it), so no part of a
/// byte is lost between looks.
const WIRE_BYTES_PER_SECOND: u64 = 1_250_000;
const WIRE_CREDIT_MAX: u64 = 1600 * TOD_HZ;
/// The steps between two summaries of the wire in the trace.
const WIRE_SUMMARY_STEPS: u64 = 20_000_000;

/// The system as the card's adapter reaches it during a run: its storage, and a list for what
/// the card sends.
struct Machine<'a> {
    io: &'a mut dyn BusIo,
    sent: &'a mut Vec<[u32; 4]>,
    /// What the card stored into the system's storage, for the trace: (address, bytes).
    stored: &'a mut Vec<(u32, Vec<u8>)>,
    /// Records the system sent in pieces, joined.
    records: &'a Records,
}

impl System for Machine<'_> {
    fn message(&mut self, message: [u32; 4]) -> (u8, [u32; 2]) {
        self.sent.push(message);
        (0, [0, 0])
    }
    fn fetch(&mut self, addr: u32, into: &mut [u8]) -> bool {
        if let Some(record) = self.records.of(addr, into.len()) {
            into.copy_from_slice(record);
            return true;
        }
        let at = addr as usize;
        match self.io.real().get(at..at + into.len()) {
            Some(bytes) => {
                into.copy_from_slice(bytes);
                true
            }
            None => false,
        }
    }
    fn store(&mut self, addr: u32, from: &[u8]) -> bool {
        if (addr as usize).checked_add(from.len()).is_some_and(|end| end <= self.io.real().len()) {
            self.io.dma(RealAddress::new(addr), from);
            self.stored.push((addr, from.to_vec()));
            true
        } else {
            false
        }
    }
}

/// The records of open requests that the system sent in pieces, joined for the card: (the
/// address the card knows the record by, its bytes).  A record is kept for as long as its
/// request is open and no longer: once the request has ended the system is free to put
/// anything else at that address, and a fetch from there must see the system's storage.
#[derive(Default)]
struct Records(Vec<(u32, Vec<u8>)>);

impl Records {
    /// The most kept at once; the oldest goes first.
    const KEPT: usize = 8;

    /// A request's record, joined, known to the card by `addr`.
    fn keep(&mut self, addr: u32, whole: Vec<u8>) {
        self.end(addr);
        self.0.push((addr, whole));
        if self.0.len() > Self::KEPT {
            self.0.remove(0);
        }
    }

    /// The request whose record is at `addr` has ended, or a new one begins there.
    fn end(&mut self, addr: u32) {
        self.0.retain(|r| r.0 != addr);
    }

    /// The first `len` bytes of the open request's record at `addr`, if one is kept.
    fn of(&self, addr: u32, len: usize) -> Option<&[u8]> {
        self.0.iter().find(|r| r.0 == addr).and_then(|r| r.1.get(..len))
    }
}

pub struct LanCard {
    board: Board,
    cpu: Cpu,
    /// The card's processor on the machine's time line.
    clock: CardClock,
    /// The slipped time last told of.
    slip_told: u64,
    /// Messages for the card not yet in its adapter, in order, each with the machine's time it
    /// was sent at ([`LanCard::advance`] gives it to the card no earlier).
    to_card: VecDeque<(u64, [u32; 4])>,
    /// Requests the card has not ended: (id, the request's block, its message's real address).
    pending: Vec<(u32, VirtualAddress, u32)>,
    /// The queue the card's own requests go up to: the router's, learnt from the first
    /// asynchronous request.
    pub router: Option<VirtualAddress>,
    /// The mover's transfers already traced.
    moved: usize,
    pub lines: Vec<String>,
    /// The base has reported in (its online-complete message).
    online: bool,
    stopped: bool,
    /// Frames taken from the wire and put on it.
    pub frames: (u64, u64),
    /// Frames the wire delivered while the receive unit was not ready.
    pub frames_lost: u64,
    /// The bytes the wire may deliver now, the step that was reckoned at, and the frame that
    /// waits for enough of them.
    wire_credit: u64,
    wire_at: u64,
    wire_held: Option<Vec<u8>>,
    /// The last summary's step and counts.
    summary: (u64, (u64, u64), u64, u64),
    /// Requests' records the system sent in pieces, joined for the card.
    records: Records,
}

impl LanCard {
    /// A card with this ROM image, powered: its power-on tests run, its first message sent
    /// (to nobody: the system is not listening yet).
    pub fn new(rom: &[u8], station: Option<[u8; 6]>) -> Result<LanCard, String> {
        let mut board = Board::new(rom).map_err(|e| e.to_string())?;
        if let Some(station) = station {
            board.set_station(station);
        }
        let mut cpu = Cpu::new();
        let mut absent = Absent;
        let halted = |cpu: &Cpu, stop: Stop| format!("the 2617's ROM halted at {:06x} after {} instructions: {stop:?}", cpu.pc, cpu.count);
        cpu.reset(&mut board.attach(&mut absent)).map_err(|s| halted(&cpu, s))?;
        let mut settle = None;
        while settle.map_or(true, |at| cpu.count < at) {
            if cpu.count > POWER_ON_LIMIT {
                return Err(format!("the 2617's ROM sent nothing in {POWER_ON_LIMIT} instructions (at {:06x}, test {:02x?}, progress {:02x?})", cpu.pc, board.tests.last(), board.progress.last()));
            }
            Self::step(&mut cpu, &mut board, &mut absent).map_err(|s| halted(&cpu, s))?;
            if settle.is_none() && !board.sent.is_empty() {
                settle = Some(cpu.count + POWER_ON_SETTLE);
            }
        }
        let lines = vec![format!("2617| the card's ROM ran its power-on tests in {} instructions (type {:04x}); its first message {}; station address {}", cpu.count, board.card_type(), board.sent.first().map_or(String::new(), words), hex(&board.station()))];
        board.sent.clear();
        Ok(Self::of(board, cpu, CardClock::at_rate(INSTRUCTIONS_PER_SECOND), lines))
    }

    /// A card of this board and processor, its clock not started, nothing between it and the
    /// system.
    fn of(board: Board, cpu: Cpu, clock: CardClock, lines: Vec<String>) -> LanCard {
        LanCard { board, cpu, clock, slip_told: 0, to_card: VecDeque::new(), pending: Vec::new(), router: None, moved: 0, lines, online: false, stopped: false, frames: (0, 0), frames_lost: 0, wire_credit: 0, wire_at: 0, wire_held: None, summary: (0, (0, 0), 0, 0), records: Records::default() }
    }

    /// The card's state for a snapshot: its board, its processor, and what stands between the
    /// card and the machine (messages waiting, requests not ended, the wire's reckoning).
    /// Taken with the card's lines drained.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        use solstice_formats::state::StateError;
        if !self.lines.is_empty() {
            return Err(StateError::new("the 2617 LAN IOP holds trace lines the run has not taken"));
        }
        if self.cpu.halted.is_some() {
            return Err(StateError::new("the 2617 LAN IOP's processor is halted"));
        }
        w.u32(STATE_MARK);
        self.board.save_state(w);
        let c = &self.cpu;
        w.put(&(c.d, c.a, c.pc, c.sr, c.other_sp));
        w.put(&(c.stopped, c.count));
        w.put(&(self.clock, self.slip_told, self.moved as u64, self.online, self.stopped));
        w.put(&self.to_card);
        w.put(&self.pending);
        w.put(&self.router);
        w.put(&(self.frames, self.frames_lost, self.wire_credit, self.wire_at));
        w.put(&self.wire_held);
        w.put(&self.summary);
        w.put(&self.records.0);
        Ok(())
    }

    /// The state [`LanCard::save_state`] wrote, over a card built with the same ROM.
    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let mark = r.u32()?;
        if mark != STATE_MARK && mark != STATE_MARK_UNSTAMPED {
            return Err(r.error("the state holds no 2617 LAN IOP running its own code: it was taken on a machine whose card had no ROM (storage/lan-2617.rom)"));
        }
        self.board.load_state(r)?;
        let c = &mut self.cpu;
        (c.d, c.a, c.pc, c.sr, c.other_sp) = r.get()?;
        (c.stopped, c.count) = r.get()?;
        c.halted = None;
        let moved: u64;
        (self.clock, self.slip_told, moved, self.online, self.stopped) = r.get()?;
        self.moved = moved as usize;
        self.to_card = if mark == STATE_MARK {
            r.get()?
        } else {
            r.get::<VecDeque<[u32; 4]>>()?.into_iter().map(|m| (0, m)).collect()
        };
        self.pending = r.get()?;
        self.router = r.get()?;
        (self.frames, self.frames_lost, self.wire_credit, self.wire_at) = r.get()?;
        self.wire_held = r.get()?;
        self.summary = r.get()?;
        self.records = Records(r.get()?);
        self.lines.clear();
        Ok(())
    }

    /// One instruction of the card's, and what its devices do in that time.
    fn step(cpu: &mut Cpu, board: &mut Board, system: &mut dyn System) -> Result<(), Stop> {
        let mut card = board.attach(system);
        cpu.step(&mut card)?;
        card.tick();
        if let Some(addr) = card.board.bus_error_due.take() {
            cpu.bus_error(&mut card, addr, false)?;
        }
        if card.board.level6.is_some() && cpu.mask() < 6 && !card.board.lan_held() {
            cpu.interrupt(&mut card, 6)?;
        }
        if card.board.level3 {
            cpu.interrupt(&mut card, 3)?;
        }
        if card.board.level1 {
            cpu.interrupt(&mut card, 1)?;
        }
        Ok(())
    }

    /// The system's enable of the card's position (a direct select).
    pub fn enable(&mut self) {
        self.board.enable();
        self.lines.push("2617| the system enables the card on the bus".into());
    }

    /// A message from the system on `port`: into the card's adapter, to be answered by its code.
    pub fn message(&mut self, port: u8, data: &[u8; 12], io: &mut dyn BusIo) {
        let step = io.steps().get();
        let long = |at: usize| u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
        self.to_card.push_back((io.time(), [u32::from(port), long(0), long(4), long(8)]));
        // the load's pages come by the hundred: not traced one by one
        if !(port == 0xCF && data[3] == 0x03) {
            self.lines.push(format!("2617| step {step} -> card {port:02x} {}", hex(data)));
        }
        io.look_at_time(io.time() + LOOK_BUSY);
    }

    /// An IPCF request to the card: the transport's ordinary request message (C0 form 01: +1
    /// the request's length, +4 its real address as the token, +8 the connection).  Its end is
    /// the code's to give.
    pub fn request(&mut self, va: VirtualAddress, rrcb_real: u32, len: u16, conn: u32, io: &mut dyn BusIo) {
        let a = rrcb_real as usize;
        if let Some(id) = io.real().get(a + 0x0C..a + 0x10).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])) {
            self.pending.retain(|p| p.0 != id);
            self.pending.push((id, va, rrcb_real));
        }
        let mut d = [0u8; 12];
        // A record longer than the 512-byte page it starts in is in pieces: the last element
        // of a piece (`88 00`, a length, an address) says where the rest is.  The card's code
        // refuses that element (its parser knows three kinds, and answers the record with
        // 0x82), so on the machine something before it follows the link; what, is not known.
        // Here the card is given the record whole, the link taken out.  (A fit.)
        let mut len = len;
        self.records.end(rrcb_real);
        if let Some(whole) = Self::joined(io.real(), a, usize::from(len)) {
            len = whole.len() as u16;
            self.lines.push(format!("2617| step {} the request's record is in pieces: joined, {len:#x} bytes", io.steps()));
            self.records.keep(rrcb_real, whole);
        }
        d[1..3].copy_from_slice(&len.to_be_bytes());
        d[3] = 0x01;
        d[4..8].copy_from_slice(&rrcb_real.to_be_bytes());
        d[8..12].copy_from_slice(&conn.to_be_bytes());
        let body = io.real().get(a..a + usize::from(len).min(0x400)).map_or(String::new(), hex);
        self.lines.push(format!("2617| step {} IPCF request -> card C0 {}: {body}", io.steps(), hex(&d)));
        self.message(TRANSPORT_CLASS, &d, io);
    }

    /// A record in pieces, joined: `None` when it lies in one page or has no link where its
    /// page ends.
    pub(crate) fn joined(real: &[u8], at: usize, len: usize) -> Option<Vec<u8>> {
        const PAGE: usize = 0x200;
        // a record's length is sixteen bits: more pieces than fill that are not a record
        const PIECES: usize = 0x1_0000 / (PAGE - 8) + 1;
        let (mut whole, mut at, mut left) = (Vec::new(), at, len);
        for piece in 0.. {
            if piece == PIECES {
                return None;
            }
            let room = PAGE - at % PAGE;
            if left <= room {
                whole.extend_from_slice(real.get(at..at + left)?);
                break;
            }
            let link = real.get(at + room - 8..at + room)?;
            if link[..2] != [0x88, 0] {
                return None;
            }
            whole.extend_from_slice(real.get(at..at + room - 8)?);
            left = usize::from(u16::from_be_bytes([link[2], link[3]]));
            at = u32::from_be_bytes([link[4], link[5], link[6], link[7]]) as usize;
        }
        if whole.len() == len || whole.len() > usize::from(u16::MAX) {
            return None;
        }
        let n = (whole.len() as u16).to_be_bytes();
        whole[..2].copy_from_slice(&n);
        Some(whole)
    }

    /// The card's port and the wire: the frames the controller sent go out, and the wire's come
    /// in while the receive unit has a descriptor for them (the rest wait in the host's queue).
    /// Before the base is up the controller is the diagnostics', which loop their own frames:
    /// nothing of theirs goes out.
    pub fn wire(&mut self, wire: &mut dyn solstice_host::net::EthernetPort, io: &mut dyn BusIo) {
        let out = std::mem::take(&mut self.board.chip.sent);
        // not on the wire: the diagnostics' chip, or a chip still set as they left it
        let apart = !self.online || self.board.chip.loopback();
        let step = io.steps();
        for (frame, _) in out {
            if apart {
                break;
            }
            let sent = wire.send(&frame);
            self.frames.1 += 1;
            if self.frames.1 <= WIRE_TRACED || sent.is_err() {
                self.lines.push(format!("2617| step {step} frame out, {} bytes{}: {}", frame.len(), sent.err().map_or(String::new(), |e| format!(" (NOT sent: {e})")), hex(&frame[..frame.len().min(48)])));
            }
        }
        // A wire has no memory: what comes while the card is apart from it or the receive unit
        // is not ready is lost.  And it has a pace: 10 Mb/s of the machine's time, so a host's
        // backlog reaches the card frame after frame with the card's code running between, not
        // all in one instant.  A frame longer than Ethernet's longest is not the wire's to
        // carry (a host's TAP can hand one over): lost.
        let (now, time) = (step.get(), io.time());
        self.wire_credit = self.wire_credit.saturating_add(time.saturating_sub(self.wire_at).saturating_mul(WIRE_BYTES_PER_SECOND)).min(WIRE_CREDIT_MAX);
        self.wire_at = time;
        while let Some(frame) = self.wire_held.take().or_else(|| wire.recv()) {
            if frame.len() > solstice_host::net::MAX_FRAME {
                self.frames_lost += 1;
                continue;
            }
            let cost = (frame.len().max(solstice_host::net::MIN_FRAME) as u64 + WIRE_FRAME_OVERHEAD) * TOD_HZ;
            if cost > self.wire_credit {
                self.wire_held = Some(frame);
                break;
            }
            self.wire_credit -= cost;
            if apart || self.board.chip.receiving.is_none() {
                self.frames_lost += 1;
                continue;
            }
            let mut frame = frame;
            // the wire's least frame: a host's TAP hands a short one over unpadded
            if frame.len() < solstice_host::net::MIN_FRAME {
                frame.resize(solstice_host::net::MIN_FRAME, 0);
            }
            let taken = self.board.frame_in(&frame);
            self.frames.0 += u64::from(taken);
            if taken && self.frames.0 <= WIRE_TRACED {
                self.lines.push(format!("2617| step {step} frame in, {} bytes: {}", frame.len(), hex(&frame[..frame.len().min(48)])));
            }
        }
        // now and then, while frames move: the counts since the last time
        let (at, frames, lost, count) = self.summary;
        if now >= at + WIRE_SUMMARY_STEPS {
            if frames != self.frames || lost != self.frames_lost {
                self.lines.push(format!(
                    "2617| step {step} the wire in {} steps: {} frames in, {} out, {} lost (unit not ready), {} lost before the card in all (the host's queue full); the card ran {} instructions",
                    now - at,
                    self.frames.0 - frames.0,
                    self.frames.1 - frames.1,
                    self.frames_lost - lost,
                    wire.overflowed(),
                    self.cpu.count - count
                ));
            }
            self.summary = (now, self.frames, self.frames_lost, self.cpu.count);
        }
    }

    /// The card's port with no wire declared, or none opened: what the controller sends goes
    /// nowhere.
    pub fn no_wire(&mut self) {
        self.board.chip.sent.clear();
    }

    /// Run the card's code up to the machine's time; put what it sent on the bus.  `unit` is
    /// the card's bus unit.
    pub fn advance(&mut self, unit: u8, io: &mut dyn BusIo) -> Result<(), BusFault> {
        if self.stopped {
            return Ok(());
        }
        let now = io.steps().get();
        let mut sent = Vec::new();
        let mut stored = Vec::new();
        let due = self.clock.due(io.time());
        if self.clock.slipped() != self.slip_told {
            let by = self.clock.slipped() - self.slip_told;
            self.slip_told = self.clock.slipped();
            self.lines.push(format!("2617| step {now} the machine's time went on {} ms without the card: its clock is moved up ({} ms in all)", by / (TOD_HZ / 1000), self.slip_told / (TOD_HZ / 1000)));
        }
        // The machine's time the run starts at: a message the system sent later reaches the card
        // only when the run has come to the card time it was sent at, the card's code running on
        // meanwhile (an answer is never taken before the system could have given it).  The bus's
        // own time to carry the message is not counted: it reaches the card at the time it was
        // sent (a choice; the transfer's time is not known).
        let (base, rate) = (self.clock.ran_to().unwrap_or(io.time()), self.clock.rate());
        for ran in 0..due {
            // a waiting message goes in when its time has come, the adapter's interrupt is open
            // and nothing stands; only the front, so they go in the order sent
            if !self.board.level3 && self.cpu.mask() < 3 && self.to_card.front().is_some_and(|m| ran >= sent_into_run(m.0, base, rate) && self.board.deliver(m.1)) {
                self.to_card.pop_front();
            }
            let mut machine = Machine { io: &mut *io, sent: &mut sent, stored: &mut stored, records: &self.records };
            let result = Self::step(&mut self.cpu, &mut self.board, &mut machine);
            if let Err(stop) = result {
                self.stopped = true;
                self.clock.ran(ran);
                return Err(BusFault::Stop(format!("the 2617's code halted at {:06x} after {} instructions: {stop:?}", self.cpu.pc, self.cpu.count)));
            }
        }
        self.clock.ran(due);
        // the chip's lists of what it was asked are a bench's to read: here they are let go
        self.board.chip.attentions.clear();
        self.board.chip.commands.clear();
        self.board.chip.ports.clear();
        self.board.chip.loops.clear();
        self.board.tests.clear();
        self.board.progress.clear();
        self.board.refused.clear();
        let step = io.steps();
        for (command, len, system, card, done) in std::mem::take(&mut self.board.moved) {
            self.moved += 1;
            // the load's pages are 512 bytes each and many: every 64th, and whatever else moves
            if len != 0x200 || self.moved % 64 == 1 || !done {
                self.lines.push(format!("2617| step {step} mover: command {command:02x}, {len:#x} bytes, system {system:08x}, card {card:06x}{}", if done { "" } else { ": NOT done" }));
            }
        }
        for (addr, bytes) in stored {
            self.lines.push(format!("2617| step {step} card -> system {addr:08x}: {}", hex(&bytes[..bytes.len().min(0x120)])));
        }
        self.board.sent.clear();
        for m in sent {
            self.send(unit, m, io);
        }
        let busy = self.board.chip.receiving.is_some() || !self.to_card.is_empty();
        io.look_at_time(io.time() + if busy { LOOK_BUSY } else { LOOK });
        Ok(())
    }

    /// A message of the card's onto the bus.
    fn send(&mut self, unit: u8, m: [u32; 4], io: &mut dyn BusIo) {
        let step = io.steps();
        let class = m[0] as u8;
        let mut data = [0u8; 12];
        for (k, long) in m[1..].iter().enumerate() {
            data[4 * k..4 * k + 4].copy_from_slice(&long.to_be_bytes());
        }
        if class == 0xCF && data[3] == 0x71 {
            self.online = true;
        }
        if !(class == 0xCF && data[3] == 0x83) {
            self.lines.push(format!("2617| step {step} <- card {} (header {:08x})", words(&m), m[0]));
        }
        // a Response (C0 02/42) ends a request: `0000 8002 <id> <status>`, the op-end itself;
        // its 16-byte reply the code has put at the request message's +0x14
        if class == TRANSPORT_CLASS && (data[3] == 0x02 || data[3] == 0x42) {
            let id = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
            if let Some(i) = self.pending.iter().position(|p| p.0 == id) {
                let (_, va, msg) = self.pending.remove(i);
                // the request is over: its address is the system's again
                self.records.end(msg);
                let at = msg as usize;
                let reply = io.real().get(at + 0x14..at + 0x18).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])) as usize;
                let mut blob = [0u8; 16];
                if let Some(b) = io.real().get(reply..reply + 16) {
                    blob.copy_from_slice(b);
                }
                let status = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
                self.lines.push(format!("2617| step {step} request {id:08x} ended, status {status:08x}, reply {}", hex(&blob)));
                io.post(step + IOP_REPLY_STEPS, Inbound::RequestEnd { va, id, blob, status });
                return;
            }
        }
        // a request the code sends up (C0 01/81) goes to the router's queue
        if class == TRANSPORT_CLASS && (data[3] == 0x01 || data[3] == 0x81) {
            if let Some(queue) = self.router {
                io.post(step + IOP_REPLY_STEPS, Inbound::Request { queue, bus: 0, ua: unit & 0x1F, src: src_code(class), data });
                return;
            }
            self.lines.push(format!("2617| step {step} a request up before the router's queue is known: sent as a message"));
        }
        io.post(step + IOP_REPLY_STEPS, Inbound::Message { unit: 0, function: data[3], src: src_code(class), ua: unit & 0x1F, data: Some(data) });
    }
}

/// The first instruction of a card's run (counted from its start) that a message the system sent
/// at the machine's time `at` reaches: the run starts at the machine's time `base`, the card's
/// clock at `rate` instructions a second.  Rounded up, so no instruction that reaches it starts
/// before `at`.  Sent at or before `base` (or within time the card slipped, which moves `base`
/// past it), the run's first.
fn sent_into_run(at: u64, base: u64, rate: u64) -> u64 {
    let owed = u128::from(at.saturating_sub(base)) * u128::from(rate);
    ((owed + u128::from(TOD_HZ) - 1) / u128::from(TOD_HZ)) as u64
}

/// A message's port and twelve data bytes, as text.
fn words(m: &[u32; 4]) -> String {
    format!("{:02x} {:08x} {:08x} {:08x}", m[0] & 0xFF, m[1], m[2], m[3])
}

#[cfg(test)]
mod tests {
    use super::{sent_into_run, CardClock, LanCard, Records, STATE_MARK_UNSTAMPED};
    use solstice_cpu_impi::address::{RealAddress, Step, VirtualAddress};
    use solstice_cpu_impi::system::{Access, BusIo, Inbound, Suspended, TOD_HZ};
    use solstice_cpu_m68k::{Cpu, Size};
    use solstice_lan_iop::board::{INBOUND_POINTER, RING, ROM_LEN};
    use solstice_lan_iop::{Absent, Board};

    const US: u64 = TOD_HZ / 1_000_000;
    /// Where the bench's code counts its loops, and where its level-3 handler copies the count.
    const LOOPS: u32 = 0x1000;
    const LOOPS_AT_MESSAGE: u32 = 0x1004;

    /// The machine as the card's run reaches it: the time, and nothing else.
    struct Machine {
        time: u64,
        real: Vec<u8>,
    }

    impl BusIo for Machine {
        fn steps(&self) -> Step {
            Step(self.time / US)
        }
        fn time(&self) -> u64 {
            self.time
        }
        fn translate(&mut self, _: VirtualAddress) -> Result<RealAddress, Access> {
            Ok(RealAddress::new(0))
        }
        fn read(&mut self, _: VirtualAddress, n: usize) -> Result<Vec<u8>, Access> {
            Ok(vec![0; n])
        }
        fn write(&mut self, _: VirtualAddress, _: &[u8]) -> Result<(), Access> {
            Ok(())
        }
        fn real(&self) -> &[u8] {
            &self.real
        }
        fn dma(&mut self, _: RealAddress, _: &[u8]) {}
        fn post(&mut self, _: Step, _: Inbound) {}
        fn complete(&mut self, _: Inbound) -> Result<(), Access> {
            Ok(())
        }
        fn suspend(&mut self, _: VirtualAddress) -> Result<Suspended, Access> {
            Ok(Suspended::Running)
        }
        fn tracing(&self) -> bool {
            false
        }
        fn event(&mut self, _: &str) {}
        fn look_at(&mut self, _: Step) {}
        fn step_at(&self, time: u64) -> Step {
            Step(time / US + 1)
        }
        fn end_lap(&mut self) {}
    }

    /// A card on a bench ROM at `rate` instructions a second: its code opens its interrupts and
    /// counts loops (`ADDQ.L #1,LOOPS; BRA` -- two instructions a loop); its adapter's handler
    /// copies the count (`MOVE.L LOOPS,LOOPS_AT_MESSAGE; RTE`).  Its clock started at `start`.
    fn bench(rate: u64, start: u64) -> (LanCard, Machine) {
        let mut rom = vec![0u8; ROM_LEN as usize];
        let code: [u16; 8] = [0x46FC, 0x2000, 0x52B8, LOOPS as u16, 0x60FA, 0x21F8, LOOPS as u16, LOOPS_AT_MESSAGE as u16];
        rom[..8].copy_from_slice(&[0x00, 0x40, 0x28, 0x80, 0x00, 0xC0, 0x01, 0x00]);
        for (k, w) in code.iter().chain(&[0x4E73]).enumerate() {
            rom[0x100 + 2 * k..0x102 + 2 * k].copy_from_slice(&w.to_be_bytes());
        }
        let sum = (0..rom.len() - 2).step_by(2).fold(0u16, |s, at| s.wrapping_add(u16::from_be_bytes([rom[at], rom[at + 1]])));
        let end = rom.len() - 2;
        rom[end..].copy_from_slice(&sum.to_be_bytes());
        let mut board = Board::new(&rom).unwrap();
        let mut cpu = Cpu::new();
        cpu.reset(&mut board.attach(&mut Absent)).unwrap();
        // the level-3 autovector, and the adapter's pointer into its ring
        board.bus_write(&mut Absent, 0x6C, Size::Long, 0x00C0_010A).unwrap();
        board.bus_write(&mut Absent, INBOUND_POINTER, Size::Long, RING.start).unwrap();
        let mut card = LanCard::of(board, cpu, CardClock::at_rate(rate), Vec::new());
        let mut io = Machine { time: start, real: vec![0; 0x1000] };
        card.advance(1, &mut io).unwrap();
        io.time += 10 * US;
        card.advance(1, &mut io).unwrap();
        (card, io)
    }

    fn read(card: &mut LanCard, addr: u32) -> u32 {
        card.board.bus_read(addr, Size::Long).unwrap()
    }

    /// A message sent `d` of the machine's time after the card's last instruction reaches the
    /// card's code no earlier than the card's run has come to that time, at any rate: run to
    /// that time it is still waiting, two instructions on it is in.
    #[test]
    fn a_message_reaches_the_card_no_earlier_than_the_card_time_it_was_sent_at() {
        for rate in [2_000_000u64, 3_000_000, 700_000] {
            for d in [0u64, 1, 7, 250, 5_000] {
                let (mut card, mut io) = bench(rate, 1_000 * US);
                let (base, loops) = (io.time, read(&mut card, LOOPS));
                io.time = base + d * US;
                card.message(0xC0, &[0, 0, 0, 0x0F, 0, 0, 0, 3, 0, 0, 0, 0], &mut io);
                // the run up to the send: every instruction run starts before it
                card.advance(1, &mut io).unwrap();
                assert_eq!(card.to_card.len(), 1, "rate {rate}, sent {d} us on: not in before its time");
                // two of the card's instructions past it (the run's start is the card's time
                // less a part of an instruction): in
                io.time += 2 * ((TOD_HZ + rate - 1) / rate) + 1;
                card.advance(1, &mut io).unwrap();
                assert!(card.to_card.is_empty(), "rate {rate}, sent {d} us on: in once its time has come");
                assert_eq!(read(&mut card, RING.start + 4), 0x0F);
                // the instructions to the send at the card's rate, give or take a loop (the
                // handler's copy run first)
                io.time += 10 * US;
                card.advance(1, &mut io).unwrap();
                let at = u64::from(read(&mut card, LOOPS_AT_MESSAGE) - loops) * 2;
                let owed = sent_into_run(base + d * US, base, rate);
                assert!(at + 2 >= owed && at <= owed + 2, "rate {rate}, sent {d} us on: {at} instructions in, {owed} owed");
            }
        }
    }

    /// Messages go in in the order sent, those sent at one time too; the second waits for the
    /// first's handler, not for a time of its own.
    #[test]
    fn messages_sent_at_one_time_go_in_in_order() {
        let (mut card, mut io) = bench(2_000_000, 0);
        io.time += 40 * US;
        for f in [0x4Au8, 0x0F, 0x0D] {
            card.message(0xC0, &[0, 0, 0, f, 0, 0, 0, 3, 0, 0, 0, 0], &mut io);
        }
        assert_eq!(card.to_card.iter().map(|m| (m.0, m.1[1])).collect::<Vec<_>>(), vec![(io.time, 0x4A), (io.time, 0x0F), (io.time, 0x0D)]);
        io.time += 100 * US;
        card.advance(1, &mut io).unwrap();
        assert!(card.to_card.is_empty());
        assert_eq!([0, 16, 32].map(|k| read(&mut card, RING.start + k + 4)), [0x4A, 0x0F, 0x0D]);
    }

    /// A jump of the machine's time the card does not run through: a message sent within the
    /// slipped stretch goes in at the card's first instruction after it, before one sent after,
    /// neither lost.
    #[test]
    fn a_message_sent_within_a_slip_goes_in_at_the_first_instruction_after_it() {
        let slipped = TOD_HZ - crate::card_clock::CATCH_UP_MAX;
        for later in [false, true] {
            let (mut card, mut io) = bench(2_000_000, 0);
            let (base, loops) = (io.time, read(&mut card, LOOPS));
            io.time = base + 500_000 * US;
            card.message(0xC0, &[0, 0, 0, 0x4A, 0, 0, 0, 1, 0, 0, 0, 0], &mut io);
            if later {
                io.time = base + 950_000 * US;
                card.message(0xC0, &[0, 0, 0, 0x0F, 0, 0, 0, 2, 0, 0, 0, 0], &mut io);
            }
            io.time = base + TOD_HZ;
            card.advance(1, &mut io).unwrap();
            assert_eq!(card.clock.slipped(), slipped);
            assert!(card.to_card.is_empty(), "none lost");
            let at = u64::from(read(&mut card, LOOPS_AT_MESSAGE) - loops) * 2;
            if later {
                // in order; the second 50 ms of the card's time into the run
                assert_eq!([0, 16].map(|k| read(&mut card, RING.start + k + 4)), [0x4A, 0x0F]);
                let owed = sent_into_run(base + 950_000 * US, base + slipped, 2_000_000);
                assert_eq!(owed, 100_000);
                assert!(at + 4 >= owed && at <= owed + 4, "{at} instructions in, {owed} owed");
            } else {
                assert!(at <= 2, "the slipped one at the run's first instruction: {at} in");
            }
        }
    }

    /// A snapshot keeps the messages and their times; one written before they carried a time
    /// reads them as sent before the card's next run.
    #[test]
    fn the_waiting_messages_and_their_times_are_carried() {
        use solstice_formats::state::{Reader, Writer};
        let (mut card, mut io) = bench(2_000_000, 0);
        io.time += 30 * US;
        card.message(0xC0, &[0, 0, 0, 0x0F, 0, 0, 0, 3, 0, 0, 0, 0], &mut io);
        card.lines.clear();
        let mut w = Writer::new();
        card.save_state(&mut w).unwrap();
        let bytes = w.into_bytes();
        let (mut back, _) = bench(2_000_000, 0);
        back.load_state(&mut Reader::new(&bytes, "2617")).unwrap();
        assert_eq!(back.to_card, card.to_card);
        // the same state as the layout before: the mark, and the queue without times
        let mut old = Writer::new();
        old.u32(STATE_MARK_UNSTAMPED);
        card.board.save_state(&mut old);
        let c = &card.cpu;
        old.put(&(c.d, c.a, c.pc, c.sr, c.other_sp));
        old.put(&(c.stopped, c.count));
        old.put(&(card.clock, card.slip_told, card.moved as u64, card.online, card.stopped));
        old.put(&card.to_card.iter().map(|m| m.1).collect::<std::collections::VecDeque<_>>());
        old.put(&card.pending);
        old.put(&card.router);
        old.put(&(card.frames, card.frames_lost, card.wire_credit, card.wire_at));
        old.put(&card.wire_held);
        old.put(&card.summary);
        old.put(&card.records.0);
        let bytes = old.into_bytes();
        back.load_state(&mut Reader::new(&bytes, "2617")).unwrap();
        assert_eq!(back.to_card.iter().copied().collect::<Vec<_>>(), vec![(0, card.to_card[0].1)]);
    }

    #[test]
    fn a_joined_record_is_kept_only_while_its_request_is_open() {
        let mut records = Records::default();
        records.keep(0x4200, vec![0xAA; 0x238]);
        assert_eq!(records.of(0x4200, 0x200), Some(&[0xAA; 0x200][..]));
        assert_eq!(records.of(0x4200, 0x400), None, "longer than the record: the system's storage");
        assert_eq!(records.of(0x4400, 0x200), None);
        // the request ends and the system reuses the page for data
        records.end(0x4200);
        assert_eq!(records.of(0x4200, 0x200), None, "an ended request's record must not answer a fetch");
        // a new request at an address replaces the record kept there
        records.keep(0x1000, vec![1; 0x210]);
        records.keep(0x1000, vec![2; 0x210]);
        assert_eq!(records.of(0x1000, 1), Some(&[2][..]));
        // the oldest goes when more than KEPT are open
        for k in 0..Records::KEPT as u32 {
            records.keep(0x2000 + k * 0x200, vec![3; 0x210]);
        }
        assert_eq!(records.of(0x1000, 1), None);
    }

    #[test]
    fn a_record_in_two_pieces_is_joined_without_its_link() {
        let mut real = vec![0u8; 0x1000];
        // 0x30 bytes from 0x1E0: 0x18 of record, the link, then 0x10 more at 0x800
        real[0x1E0..0x1E2].copy_from_slice(&[0, 0x30]);
        real[0x1E2..0x1F8].fill(0x11);
        real[0x1F8..0x200].copy_from_slice(&[0x88, 0, 0, 0x10, 0, 0, 0x08, 0]);
        real[0x800..0x810].fill(0x22);
        let whole = LanCard::joined(&real, 0x1E0, 0x30).unwrap();
        assert_eq!(whole.len(), 0x28);
        assert_eq!((&whole[..2], whole[0x17], whole[0x18], whole[0x27]), (&[0, 0x28][..], 0x11, 0x22, 0x22));
        assert_eq!(LanCard::joined(&real, 0x100, 0x30), None, "within its page");
        assert_eq!(LanCard::joined(&real, 0x3E0, 0x30), None, "over the page's end with no link");
    }
}
