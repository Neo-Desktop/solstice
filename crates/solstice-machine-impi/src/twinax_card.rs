//! A 2661 twinax workstation controller that runs its own code: the card the system loads with
//! the controller's code (load A0300000) at the IPL, on the `solstice-wsc` board (an 80286 and
//! the board's hardware around it), with twinax display stations on its cable.  It answers at
//! its own bus card position: in the built-in workstation function's (2), it is the console's
//! controller; in another, a card beside it.
//!
//! The card's side of the IPL exchange is its board ROM's, carried out here (the ROM is not
//! available): GLD names A0300000; ISL answers status 0x22 ("no load here"), which turns the
//! system to LFS; each LFS page (512 bytes at the real address in data +8, page number at +6,
//! data +2 bit 0x80 on the last) is copied into the board and answered 0x83 status 0; after the
//! last, the controller's code is started and the card sends OLC.  From then on the card's
//! messages are the code's: a message to the card goes into the board's mailbox, and what the
//! code sends goes on the bus.
//!
//! The code runs on a clock of its own ([`CardClock`]): [`INSTRUCTIONS_PER_SECOND`] of the
//! machine's time, with a timer tick every [`TICK`] of the card's time ([`TICK`] says what
//! bounds it), the system busy or waiting, on the instruction clock or the host's.  A message
//! from the system reaches the code no earlier than the card's time it was sent at.

use std::collections::VecDeque;

use solstice_cpu_impi::address::{RealAddress, VirtualAddress};
use solstice_cpu_impi::system::{BusFault, BusIo, Inbound, TOD_HZ};
use solstice_devices::twinax_station::{TwinaxModel, TwinaxStation};
use solstice_wsc::glass::SharedGlass;
use solstice_wsc::line::Port;
use solstice_wsc::{Event, Wsc, LOAD_PAGES};

use crate::block::hex;
use crate::card_clock::CardClock;
use crate::mfiop_2507::sent_into_run;
use crate::latency::IOP_REPLY_STEPS;
use crate::mfiop::src_code;

/// The controller's rate, in instructions per second of the machine's time: [`TICK_INSTRUCTIONS`]
/// in each [`TICK`] (chosen: the board's clock is not known; the 80286 of a controller of its
/// time ran some millions a second).
pub const INSTRUCTIONS_PER_SECOND: u64 = 2_000_000;
/// The card's time between timer ticks: 50 ms (chosen).  The tick is the code's clock, not the
/// cable's: the line device polls the stations on its own ([`LINE_INSTRUCTIONS`]), as a station
/// must be polled at least 40 times in any 2 seconds, never more than 270 ms apart (5250 Product
/// Attachment Information, 1989, 2.4.2 "System Response Time").
///
/// The tick is 100,000 of the code's instructions ([`TICK_INSTRUCTIONS`]), 50 ms of the card's
/// time, and well above what bounds it from below:
///
/// - The code's timer handler (7000:BB60) counts the passes of its idle loop (7000:C20E, some
///   16 instructions) over every 128 ticks and sets the line device's pacing register (F100A)
///   from the count: 0x2E6 * 256 passes or more is an idle card.  That is some 23,700
///   instructions a tick: with fewer an idle card counts as loaded.
/// - The code sends a station nothing when it drops its session (after a 348x's code-patch
///   download it reports the display powered off and goes back to discovery polls); the
///   station's own firmware starts over when it has not been polled for 2 to 4 s.  Measured with
///   a 3487's firmware on the cable, when the card ran two instruction-clock steps an
///   instruction: at 5,000 and 13,000 instructions a tick the dropped station was polled all
///   along and never came back; at 100,000 and 150,000 the controller was silent for 5 s and
///   more, the station started over and the system went on to Sign On.  Those runs took some
///   200 ms of machine time a tick, and the line device's polls came with the tick; with this
///   clock (50 ms a tick) and the line device apart from it ([`LINE_INSTRUCTIONS`]), measured
///   again with a 3487's firmware on the cable over a TWX1 link (`solstice_wsc::remote`), the
///   machine's time following the host's: after the download the code left the station unpolled
///   for some 3 s (2 to 4 s: the relay's log counts whole seconds), the station started over,
///   and the system went on to Sign On.  That is within the 2 to 4 s a 348x waits, not well
///   above it.
pub const TICK: u64 = TOD_HZ / 20;
/// The line device's pace: a pass over the ring blocks the code has armed every millisecond of
/// the card's time (chosen: the device is the board's own hardware and polls on its own, apart
/// from the code's timer; a poll and its answer take some tens of microseconds on the cable, so
/// a millisecond is a slow device's pace, not a fast one's).  The code's timer tick ([`TICK`]) is
/// not the polling rate: tied to it, a station was polled once a tick, a display that answers a
/// poll on a later pass once every other tick, and keys queued behind it.
pub const LINE_INSTRUCTIONS: u64 = INSTRUCTIONS_PER_SECOND / 1000;
/// The card's instructions between two ticks.
pub const TICK_INSTRUCTIONS: u64 = INSTRUCTIONS_PER_SECOND * TICK / TOD_HZ;
/// The machine's time between looks while the card is quiet: 20 ms.  What the code sends waits
/// for a look (or a bus operation) to reach the bus.
pub const LOOK: u64 = TOD_HZ / 50;
/// The same while a message waits for the card or within [`BUSY`] of the last message either
/// way: 2 ms.
pub const LOOK_BUSY: u64 = TOD_HZ / 500;
/// How long the card counts as having work after a message in or a send out: 2 s.
pub const BUSY: u64 = 2 * TOD_HZ;
/// The most of the card's time a message may wait for a free inbound slot of the mailbox: 1 s.
/// The code takes a slot in its bus interrupt; a message that waits longer finds the code not
/// taking them at all, and the run stops (a message is never dropped).
pub const SLOT_WAIT_MAX: u64 = TOD_HZ;
/// The card's instructions between two tries of a message that waits for a slot.
const SLOT_RETRY: u64 = 64;
/// The steps from the last LFS page to the ROM's OLC (chosen: the code reaches its idle loop in
/// about 4,500 instructions).
pub const OLC_STEPS: u64 = 100_000;
/// What the system sent a cable printer's LU-LU session, in its order: a write of print data
/// (its chain marks and its bytes), a CANCEL of the chain under way, or an UNBIND.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrinterWrite {
    Data { begin: bool, end: bool, len: usize },
    Cancel,
    SessionEnd,
}

/// Which workstation controller the card is.  Both run the controller's code (load A0300000) on
/// the same board; what differs is what the card says of itself before and beside that code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardKind {
    /// A 9402's (A02, F02).
    C2661,
    /// A 9404 B10's.
    C6140,
}

impl CardKind {
    /// The card type: the board ROM's identification word (F000:FFFA), which the code reports
    /// as four characters in its BUIP answer.  OS/400 V1 opens no connection to a workstation
    /// controller that says 2661.
    pub fn type_word(self) -> u16 {
        match self {
            CardKind::C2661 => 0x2661,
            CardKind::C6140 => 0x6140,
        }
    }

    /// The card's model: the word at F000:7200 of the board's identity store, which the 6140's
    /// code reports beside the type (its last three digits, as characters) in its resource
    /// entry and its Read VPD record.  A 6140 is model 1; with the word zero the code says
    /// model 000, and OS/400 V1 makes no controller description of that.  The 2661's is left
    /// as it was (zero).
    pub fn model_word(self) -> Option<u16> {
        match self {
            CardKind::C2661 => None,
            CardKind::C6140 => Some(0x0001),
        }
    }

    /// The card's immediate status (direct select, ReadImmStatus).  The 2661 answers as a loaded
    /// IOP always: OS/400 V3 sends the load exchange whatever the status says.  The 6140 says
    /// not loaded (0100) until its code runs: OS/400 V1 sends the load exchange to such a card
    /// only, and to one that says loaded it sends its bus-unit identification at once.
    pub fn immediate_status(self, running: bool) -> [u8; 2] {
        match self {
            CardKind::C6140 if !running => [0x01, 0x00],
            _ => crate::mfiop::IMMEDIATE_STATUS,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CardKind::C2661 => "2661",
            CardKind::C6140 => "6140",
        }
    }
}

/// The load the card asks for at the IPL: the controller's code.
pub const CONTROLLER_LID: u32 = 0xA030_0000;

const IPL_CLASS: u8 = 0xCF;

/// A display on the card's cable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StationDeclaration {
    /// The cable port, 0..7, and the station address on it, 0..6.
    pub port: u8,
    pub address: u8,
    pub model: &'static TwinaxModel,
    /// Where the station's own program connects (`solstice_wsc::remote`), for a station that is
    /// not modelled here: any of these addresses.  None for a station modelled here.
    pub link: Option<Vec<std::net::SocketAddr>>,
}

impl StationDeclaration {
    /// The key of its glass, the same at every IPL of the run (the card's position, the port and
    /// the address).
    pub fn glass_key(&self, position: u8) -> u32 {
        (u32::from(position) << 16) | (u32::from(self.port) << 8) | u32::from(self.address)
    }
}

/// A printer on the card's cable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrinterDeclaration {
    /// The cable port, 0..7, and the station address on it, 0..6.
    pub port: u8,
    pub address: u8,
    pub model: &'static solstice_devices::twinax_printer::TwinaxPrinterModel,
}

/// What a printer on the card's cable was sent since the last look: its port and address, the
/// bytes it stored, and the bytes an overrun did not store (where in `data`, how many).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Printed {
    pub port: u8,
    pub address: u8,
    pub data: Vec<u8>,
    pub lost: Vec<(usize, usize)>,
}

/// The card as the chassis declares it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TwinaxCardDeclaration {
    pub kind: CardKind,
    /// The bus card position, 2..15 (2 = the built-in workstation function's).
    pub position: u8,
    pub stations: Vec<StationDeclaration>,
    pub printers: Vec<PrinterDeclaration>,
}

/// The card.
pub struct TwinaxCard {
    /// What the cable's printers were sent since it was last taken: (port, address, the bytes).
    pub printed: Vec<Printed>,
    /// The writes the system gave the code for a printer's LU since they were last taken, in
    /// their order: (port, address, begins a chain, ends one, bytes of print data).
    pub written: Vec<(u8, u8, PrinterWrite)>,
    /// The cable's printers: (port, address).
    printers: Vec<(u8, u8)>,
    kind: CardKind,
    position: u8,
    wsc: Wsc,
    pages: usize,
    running: bool,
    /// The code's clock: the machine's time it has been run up to.
    clock: CardClock,
    /// The slipped time last told of.
    slip_told: u64,
    /// The card's instructions to the next timer tick, and to the line device's next pass.
    to_tick: u64,
    to_line: u64,
    /// The system's messages not yet in the mailbox, in the order sent: (the machine's time
    /// they were sent at, port, data).
    to_card: VecDeque<(u64, u8, [u8; 12])>,
    /// The card's time the front message began to wait for a free slot.
    slot_wait: Option<u64>,
    /// The machine's time until which the card counts as having work ([`BUSY`]).
    busy_until: u64,
    pub lines: Vec<String>,
    /// Messages the card sends after an answer: (steps after, function, data).
    pub later: Vec<(u64, u8, [u8; 12])>,
    /// IPCF requests given to the code and not ended: (the RRCB's id, +0x0C; the op block; the
    /// request message's real address).
    pending: Vec<(u32, VirtualAddress, u32)>,
    /// The queue (SRQ) of the system's IPCF router for the card's connections, learnt from the
    /// requests it sends: where a request the code sends up (C0 form 01/81) is delivered.
    pub router: Option<VirtualAddress>,
    /// The first display's screen as last traced (its buffer), to trace it again when it changes.
    shown_screen: Vec<u8>,
    /// Each display's glass, in the order of the cable's stations: what a terminal draws and the
    /// keys it typed.
    glass: Vec<SharedGlass>,
    /// Each station's service as the code gives it: (port, address, messages addressed to it
    /// when last counted, the machine's time they last went up, a gap told).
    served: Vec<(u8, u8, u64, Option<u64>, bool)>,
}

/// The longest a station may go unpolled: 5250 attachment information (1989) 2.4.2, "System
/// Response Time": no more than 270 ms between polls, 40 in any 2 seconds.
pub const POLL_GAP: u64 = TOD_HZ * 270 / 1000;

impl TwinaxCard {
    /// The card in its declared position, its displays on their ports and addresses.
    pub fn new(decl: &TwinaxCardDeclaration) -> TwinaxCard {
        let ports: Vec<Port> = decl.stations.iter().map(|s| Port { port: s.port, station: TwinaxStation::new(s.model, s.address), remote: s.link.as_deref().map(solstice_wsc::remote::RemoteStation::listen) }).collect();
        let glass = decl.stations.iter().map(|s| solstice_wsc::glass::shared(s.glass_key(decl.position))).collect();
        let mut wsc = Wsc::new(ports);
        for p in &decl.printers {
            wsc.printers().push(solstice_wsc::line::PrinterPort { port: p.port, printer: solstice_devices::twinax_printer::TwinaxPrinter::new(p.model, p.address) });
        }
        // the card type: the board ROM's identification word at F000:FFFA
        wsc.set_rom(0x7FFA, &decl.kind.type_word().to_be_bytes());
        // the card model: the identity store's word at F000:7200
        if let Some(model) = decl.kind.model_word() {
            wsc.set_store(0x200, &model.to_be_bytes());
        }
        TwinaxCard { printed: Vec::new(), written: Vec::new(), printers: decl.printers.iter().map(|p| (p.port, p.address)).collect(), kind: decl.kind, position: decl.position, wsc, pages: 0, running: false, clock: CardClock::at_rate(INSTRUCTIONS_PER_SECOND), slip_told: 0, to_tick: TICK_INSTRUCTIONS, to_line: LINE_INSTRUCTIONS, to_card: VecDeque::new(), slot_wait: None, busy_until: 0, lines: Vec::new(), later: Vec::new(), pending: Vec::new(), router: None, shown_screen: Vec::new(), glass, served: Vec::new() }
    }

    /// Which controller it is.
    pub fn kind(&self) -> CardKind {
        self.kind
    }

    /// What the card answers a ReadImmStatus now.
    pub fn immediate_status(&self) -> [u8; 2] {
        self.kind.immediate_status(self.running)
    }

    /// The bus card position it answers at.
    pub fn position(&self) -> u8 {
        self.position
    }

    /// A message to the card on `port`; the answer the ROM gives (IPL messages), or none (the
    /// code's messages answer through [`TwinaxCard::advance`]).
    pub fn message(&mut self, port: u8, data: &[u8; 12], io: &mut dyn BusIo) -> Option<(u8, u8, [u8; 12])> {
        let step = io.steps().get();
        if port == IPL_CLASS {
            return self.ipl(data, io);
        }
        if !self.running {
            self.lines.push(format!("2661| step {step} {port:02x} {} before the code runs: not answered", hex(data)));
            return None;
        }
        self.lines.push(format!("2661| step {step} -> card {port:02x} {}", hex(data)));
        self.send_in(port, data, io);
        None
    }

    /// A message for the code, stamped with the machine's time it is sent at: it goes into the
    /// mailbox when the card's run comes to that time ([`TwinaxCard::advance`]).
    fn send_in(&mut self, port: u8, data: &[u8; 12], io: &mut dyn BusIo) {
        let time = io.time();
        self.to_card.push_back((time, port, *data));
        self.busy_until = time + BUSY;
        io.look_at_time(time + LOOK_BUSY);
    }

    /// The board ROM's side of the IPL exchange.
    fn ipl(&mut self, data: &[u8; 12], io: &mut dyn BusIo) -> Option<(u8, u8, [u8; 12])> {
        let step = io.steps().get();
        let f = data[3];
        let mut d = [0u8; 12];
        match f {
            0x00 => d = *data,
            0x02 => d[4..8].copy_from_slice(&CONTROLLER_LID.to_be_bytes()),
            0x20 => d[2] = 0x22,
            0x03 => {
                let n = usize::from(u16::from_be_bytes([data[6], data[7]]));
                let at = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;
                match io.real().get(at..at + 512).map(<[u8]>::to_vec) {
                    Some(p) if self.wsc.load_page(n, &p) => self.pages += 1,
                    Some(_) => self.lines.push(format!("2661| step {step} LFS page {n}: past the load's {LOAD_PAGES} pages, not taken")),
                    None => self.lines.push(format!("2661| step {step} LFS page {n} at {at:08x}: outside storage")),
                }
                if data[2] & 0x80 != 0 {
                    self.lines.push(format!("2661| step {step} LFS: {} pages taken, the last page {n}: the controller's code starts", self.pages));
                    // which build the system pushed: the load's header (its name, level and date)
                    let head = hex(&self.wsc.ram()[0x44008..0x4403C]);
                    self.lines.push(format!("2661| step {step} LFS: the load's header +8 {head}"));
                    self.wsc.start();
                    self.running = true;
                    // the code starts on a clock of its own, from now; what was waiting for the
                    // code before is the started code's no more
                    if !self.to_card.is_empty() {
                        self.lines.push(format!("2661| step {step} {} messages for the code before it started: dropped with the board's restart", self.to_card.len()));
                    }
                    self.to_card.clear();
                    self.slot_wait = None;
                    self.clock = CardClock::at_rate(INSTRUCTIONS_PER_SECOND);
                    self.clock.due(io.time());
                    self.slip_told = 0;
                    self.to_tick = TICK_INSTRUCTIONS;
                    self.to_line = LINE_INSTRUCTIONS;
                    self.served.clear();
                    io.look_at_time(io.time() + LOOK);
                    // the ROM reports the card loaded and running once the code is up
                    let mut olc = [0u8; 12];
                    olc[3] = 0x71;
                    self.later.push((OLC_STEPS, 0x71, olc));
                }
            }
            _ => {}
        }
        d[3] = if f == 0x20 { 0xA0 } else { f | 0x80 };
        if f != 0x03 {
            self.lines.push(format!("2661| step {step} IPL message {f:02x} -> {}", hex(&d)));
        }
        Some((src_code(IPL_CLASS), d[3], d))
    }

    /// Run the code up to the machine's time; post what it sent.  `unit` is the card's bus unit.
    pub fn advance(&mut self, unit: u8, io: &mut dyn BusIo) -> Result<(), BusFault> {
        if !self.running {
            return Ok(());
        }
        let (now, time) = (io.steps().get(), io.time());
        let due = self.clock.due(time);
        if self.clock.slipped() != self.slip_told {
            let by = self.clock.slipped() - self.slip_told;
            self.slip_told = self.clock.slipped();
            self.lines.push(format!("2661| step {now} the machine's time went on {} ms without the card: its clock is moved up ({} ms in all)", by / (TOD_HZ / 1000), self.slip_told / (TOD_HZ / 1000)));
        }
        // The machine's time the run starts at: a message the system sent later goes into the
        // mailbox only when the run has come to the card time it was sent at (as the 2617's).
        let (base, rate) = (self.clock.ran_to().unwrap_or(time), self.clock.rate());
        let mut ran = 0;
        while ran < due {
            let next = self.deliver_due(ran, base, rate, io)?;
            let n = next.min(due).min(ran + self.to_tick).min(ran + self.to_line) - ran;
            if let Err(stop) = self.wsc.run(n) {
                self.clock.ran(ran);
                self.drain(unit, io);
                self.running = false;
                return Err(BusFault::Stop(format!("the {}'s code stopped at {:04x}:{:04x} after {} instructions: {stop}", self.kind.name(), self.wsc.cpu.s[1], self.wsc.cpu.ip, self.wsc.cpu.count)));
            }
            ran += n;
            if let Some(d) = self.wsc.take_dma() {
                self.dma(&d, io);
            }
            self.to_tick -= n;
            if self.to_tick == 0 {
                self.wsc.tick();
                self.to_tick = TICK_INSTRUCTIONS;
            }
            self.to_line -= n;
            if self.to_line == 0 {
                self.wsc.line();
                self.to_line = LINE_INSTRUCTIONS;
            }
        }
        self.clock.ran(due);
        self.watch_polls(self.clock.ran_to().unwrap_or(time));
        self.trace_screen(now);
        self.sync_glass();
        self.drain(unit, io);
        for p in self.wsc.printers().iter_mut() {
            let (data, lost) = (p.printer.take_data(), p.printer.take_lost());
            if !data.is_empty() || !lost.is_empty() {
                self.lines.push(format!("2661| step {now} printer {}.{}: {} bytes {}", p.port, p.printer.address, data.len(), hex(&data[..data.len().min(32)])));
                for (at, n) in &lost {
                    self.lines.push(format!("2661| step {now} printer {}.{}: {n} bytes overran its buffer after byte {at}: not stored", p.port, p.printer.address));
                }
                self.printed.push(Printed { port: p.port, address: p.printer.address, data, lost });
            }
        }
        // the card runs on its own clock: it asks to be looked at again, so it keeps running
        // while the system waits
        let busy = !self.to_card.is_empty() || time < self.busy_until;
        io.look_at_time(time + if busy { LOOK_BUSY } else { LOOK });
        Ok(())
    }

    /// The messages whose time has come at instruction `ran` of a run from the machine's time
    /// `base` go into the mailbox, in the order sent, while it has a free slot.  The instruction
    /// the run may go to before it looks again: the next message's time, or a retry soon while
    /// one waits for a slot.  A message that has waited [`SLOT_WAIT_MAX`] stops the run.
    fn deliver_due(&mut self, ran: u64, base: u64, rate: u64, io: &mut dyn BusIo) -> Result<u64, BusFault> {
        while let Some(&(at, port, data)) = self.to_card.front() {
            let from = sent_into_run(at, base, rate);
            if ran < from {
                return Ok(from);
            }
            let card_time = base + (u128::from(ran) * u128::from(TOD_HZ) / u128::from(rate)) as u64;
            if !self.wsc.deliver(port, 0, &data) {
                let since = match self.slot_wait {
                    Some(since) => since,
                    None => {
                        self.lines.push(format!("2661| step {} -> card {port:02x} {}: the mailbox has no free slot, the message waits", io.steps(), hex(&data)));
                        self.slot_wait = Some(card_time);
                        card_time
                    }
                };
                if card_time.saturating_sub(since) >= SLOT_WAIT_MAX {
                    return Err(BusFault::Stop(format!("the {}'s mailbox took no message for {} ms of the card's time: {port:02x} {} waits ({} behind it)", self.kind.name(), (card_time - since) / (TOD_HZ / 1000), hex(&data), self.to_card.len() - 1)));
                }
                return Ok(ran + SLOT_RETRY);
            }
            if let Some(since) = self.slot_wait.take() {
                self.lines.push(format!("2661| step {} -> card {port:02x} {}: in after {} us waiting for a slot", io.steps(), hex(&data), (card_time - since) / (TOD_HZ / 1_000_000)));
            }
            self.to_card.pop_front();
        }
        Ok(u64::MAX)
    }

    /// The code's sends onto the bus; the board's other events into the trace.
    fn drain(&mut self, unit: u8, io: &mut dyn BusIo) {
        let step = io.steps();
        for e in self.wsc.take_events() {
            match e {
                Event::Sent { class, unit: u, data } => {
                    self.busy_until = io.time() + BUSY;
                    self.lines.push(format!("2661| step {step} <- card {class:02x} unit {u} {}", hex(&data)));
                    // a Response (C0 02/42) ends a request: `0000 8002 <id> <status>`, the op-end
                    // itself; its 16-byte reply the code has put at the request message's +0x14
                    if class == 0xC0 && (data[3] == 0x02 || data[3] == 0x42) {
                        let id = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                        if let Some(i) = self.pending.iter().position(|p| p.0 == id) {
                            let (_, va, msg) = self.pending.remove(i);
                            let m = msg as usize;
                            let reply = io.real().get(m + 0x14..m + 0x18).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])) as usize;
                            let mut blob = [0u8; 16];
                            if let Some(b) = io.real().get(reply..reply + 16) {
                                blob.copy_from_slice(b);
                            }
                            let status = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
                            self.lines.push(format!("2661| step {step} request {id:08x} ended, status {status:08x}, reply {}", hex(&blob)));
                            io.post(step + IOP_REPLY_STEPS, Inbound::RequestEnd { va, id, blob, status });
                            continue;
                        }
                    }
                    // a request the code sends up (C0 01/81: +4 the record's real address in
                    // storage the system lent, +8 the connection) goes to the router's queue
                    if class == 0xC0 && (data[3] == 0x01 || data[3] == 0x81) {
                        if let Some(queue) = self.router {
                            io.post(step + IOP_REPLY_STEPS, Inbound::Request { queue, bus: 0, ua: unit & 0x1F, src: src_code(class), data });
                            continue;
                        }
                        self.lines.push(format!("2661| step {step} a request up before the router's queue is known: sent as a message"));
                    }
                    io.post(step + IOP_REPLY_STEPS, Inbound::Message { unit: 0, function: data[3], src: src_code(class), ua: unit & 0x1F, data: Some(data) });
                }
                Event::Line(done) => {
                    for d in done {
                        self.lines.push(format!("2661| step {step} line: block {:05x} station {:02x} mode {:02x} status {:02x}: {}", d.block, d.station, d.mode, d.status, d.note));
                    }
                }
                Event::Note(n) => {
                    // the line device's freeze and thaw come many times a second: not traced
                    if !(n.contains("control 05") || n.contains("control 06")) {
                        self.lines.push(format!("2661| step {step} {n}"));
                    }
                }
            }
        }
    }

    /// An IPCF request to the card: the transport's ordinary request message (C0 form 01: +1
    /// the RRCB's length, +4 its real address as the token, +8 the connection) into the mailbox.
    /// Its op-end is the code's to give.
    pub fn request(&mut self, va: VirtualAddress, rrcb_real: u32, len: u16, conn: u32, io: &mut dyn BusIo) {
        let a = rrcb_real as usize;
        if let Some(id) = io.real().get(a + 0x0C..a + 0x10).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])) {
            self.pending.retain(|p| p.0 != id);
            self.pending.push((id, va, rrcb_real));
        }
        let mut d = [0u8; 12];
        d[1..3].copy_from_slice(&len.to_be_bytes());
        d[3] = 0x01;
        d[4..8].copy_from_slice(&rrcb_real.to_be_bytes());
        d[8..12].copy_from_slice(&conn.to_be_bytes());
        self.lines.push(format!("2661| step {} IPCF request -> card C0 {}", io.steps(), hex(&d)));
        self.note_writes(a, usize::from(len), io);
        self.send_in(0xC0, &d, io);
    }

    /// The print data among a request's writes.  A write request (parameters at +0x1C, their
    /// length at +0x1A: 12 bytes a write, `000C 0D10`, the write's length at +4) names its data
    /// by descriptors after the parameters, on a doubleword (`68 00`, length, real address).  A
    /// write is one path information unit: TH (2 bytes, the second the LU's session: C0 + 7 x
    /// port + address for the LU-LU session), RH (3) and the request unit.  A request of FM
    /// data on a printer's session is its print data, the RH's chain marks the spooled file's.
    fn note_writes(&mut self, a: usize, len: usize, io: &mut dyn BusIo) {
        if self.printers.is_empty() {
            return;
        }
        let real = io.real();
        let Some(m) = real.get(a..a + len).filter(|m| m.len() >= 0x1C && m[0x18] == 0x30) else { return };
        let be16 = |at: usize| usize::from(u16::from_be_bytes([m[at], m[at + 1]]));
        let parms = be16(0x1A);
        let mut d = (0x1C + parms + 7) & !7;
        for w in (0x1C..0x1C + parms).step_by(12) {
            if w + 12 > m.len() || be16(w) != 0x0C || be16(w + 2) != 0x0D10 {
                return;
            }
            let want = be16(w + 4);
            let mut piu = Vec::new();
            while piu.len() < want && d + 8 <= m.len() && m[d] == 0x68 {
                let (n, at) = (be16(d + 2), u32::from_be_bytes([m[d + 4], m[d + 5], m[d + 6], m[d + 7]]) as usize);
                let Some(bytes) = real.get(at..at + n) else { return };
                piu.extend_from_slice(bytes);
                d += 8;
            }
            if piu.len() < 5 || piu.len() != want {
                return;
            }
            let (session, rh) = (piu[1], piu[2]);
            // a request (not a response) on an LU-LU session
            if session & 0xC0 != 0xC0 || rh & 0x80 != 0 {
                continue;
            }
            let lu = session & 0x3F;
            let at = (lu / 7, lu % 7);
            if !self.printers.contains(&at) {
                continue;
            }
            // FM data; data flow control's CANCEL; session control's UNBIND
            let what = match (rh & 0x60, piu.get(5)) {
                (0x00, _) => PrinterWrite::Data { begin: rh & 0x02 != 0, end: rh & 0x01 != 0, len: piu.len() - 5 },
                (0x40, Some(0x83)) => PrinterWrite::Cancel,
                (0x60, Some(0x32)) => PrinterWrite::SessionEnd,
                _ => continue,
            };
            self.written.push((at.0, at.1, what));
        }
    }

    /// A transfer the code started, carried out against main storage.
    fn dma(&mut self, d: &solstice_wsc::Dma, io: &mut dyn BusIo) {
        let step = io.steps();
        let (sys, n) = (d.system as usize, usize::from(d.len));
        let status = if d.to_system {
            let data = self.wsc.local(d).to_vec();
            io.dma(RealAddress::new(d.system), &data);
            0
        } else {
            match io.real().get(sys..sys + n).map(<[u8]>::to_vec) {
                Some(bytes) => {
                    let dst = self.wsc.local_mut(d);
                    let k = dst.len().min(bytes.len());
                    dst[..k].copy_from_slice(&bytes[..k]);
                    0
                }
                None => 0x01,
            }
        };
        let shown = if d.to_system { self.wsc.local(d).get(..n.min(32)).map_or(String::new(), hex) } else { io.real().get(sys..sys + n.min(32)).map_or(String::new(), hex) };
        self.lines.push(format!(
            "2661| step {step} DMA {} {:#x} bytes, system {:08x} {} card {:05x}, status {status:02x}: {shown}",
            if d.to_system { "out" } else { "in" },
            d.len,
            d.system,
            if d.to_system { "<-" } else { "->" },
            d.local
        ));
        self.wsc.dma_done(d, status);
    }

    /// The first display's screen into the trace when its buffer has changed: the non-blank
    /// rows, cp037, with the cursor's row and column.
    fn trace_screen(&mut self, step: u64) {
        let Some(p) = self.wsc.ports().first() else { return };
        let st = &p.station;
        let (rows, cols) = st.size();
        let regen = st.regen()[..rows * cols].to_vec();
        if regen == self.shown_screen {
            return;
        }
        let cursor = st.registers().1 as usize;
        let mut lines = vec![format!(
            "2661| step {step} the screen of display {}.{}.{} (cursor row {} column {}, indicators {:02x}):",
            self.position,
            p.port,
            st.address,
            cursor / cols + 1,
            cursor % cols + 1,
            st.indicators()
        )];
        for (r, row) in regen.chunks(cols).enumerate() {
            let text: String = row.iter().map(|&b| solstice_devices::display5250::cp037_char(b)).collect();
            if !text.trim().is_empty() {
                lines.push(format!("2661|   {:2} {}", r + 1, text.trim_end()));
            }
        }
        self.shown_screen = regen;
        self.lines.extend(lines);
    }

    /// Each station's polls against the attachment's bound ([`POLL_GAP`]), at the machine's time
    /// `at` the code has run to: a station the code has served once and then leaves unserved
    /// longer is told of (an operator line, `TWINAX| `), once a gap, and again when served.
    fn watch_polls(&mut self, at: u64) {
        let mut counts: Vec<(u8, u8, u64)> = self.wsc.ports().iter().map(|p| (p.port, p.station.address, p.station.addressed())).collect();
        counts.extend(self.wsc.printers().iter().map(|p| (p.port, p.printer.address, p.printer.addressed())));
        let position = self.position;
        for (port, address, n) in counts {
            let i = match self.served.iter().position(|s| s.0 == port && s.1 == address) {
                Some(i) => i,
                None => {
                    self.served.push((port, address, n, None, false));
                    continue;
                }
            };
            let s = &mut self.served[i];
            if n != s.2 {
                if s.4 {
                    let gap = s.3.map_or(0, |t| at.saturating_sub(t)) * 1000 / TOD_HZ;
                    self.lines.push(format!("TWINAX| station {position}.{port}.{address} polled again after {gap} ms"));
                }
                (s.2, s.3, s.4) = (n, Some(at), false);
            } else if let Some(t) = s.3.filter(|t| !s.4 && at.saturating_sub(*t) > POLL_GAP) {
                s.4 = true;
                self.lines.push(format!("TWINAX| station {position}.{port}.{address} not polled for {} ms (the attachment's bound is 270 ms)", at.saturating_sub(t) * 1000 / TOD_HZ));
            }
        }
    }

    /// The glasses: the keys a terminal typed into its display's buffer as it has room, and a
    /// copy of the display for the terminal to draw.
    fn sync_glass(&mut self) {
        let glasses = self.glass.clone();
        let mut news = Vec::new();
        for p in self.wsc.ports().iter_mut() {
            if let Some(r) = &mut p.remote {
                news.extend(r.news.drain(..).map(|n| format!("2661| {n}")));
            }
        }
        self.lines.extend(news);
        for (g, p) in glasses.iter().zip(self.wsc.ports().iter_mut()) {
            let Ok(mut g) = g.lock() else { continue };
            while p.station.keys_waiting() < 4 {
                match g.keys.pop_front() {
                    Some(k) => p.station.key(k),
                    None => break,
                }
            }
            g.station = Some(p.station.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_6140_says_not_loaded_until_its_code_runs_and_a_2661_always_loaded() {
        assert_eq!(CardKind::C2661.type_word(), 0x2661);
        assert_eq!(CardKind::C6140.type_word(), 0x6140);
        assert_eq!(CardKind::C2661.immediate_status(false), [0x01, 0x40]);
        assert_eq!(CardKind::C2661.immediate_status(true), [0x01, 0x40]);
        assert_eq!(CardKind::C6140.immediate_status(false), [0x01, 0x00], "OS/400 V1 loads a card that says so");
        assert_eq!(CardKind::C6140.immediate_status(true), [0x01, 0x40]);
    }

    #[test]
    fn the_card_carries_its_kind_into_the_boards_rom_word() {
        for kind in [CardKind::C2661, CardKind::C6140] {
            let card = TwinaxCard::new(&TwinaxCardDeclaration { kind, position: 3, stations: Vec::new(), printers: Vec::new() });
            assert_eq!(card.wsc.ram()[0xFFFFA..0xFFFFC], kind.type_word().to_be_bytes());
            assert_eq!(card.wsc.ram()[0xF7200..0xF7202], kind.model_word().unwrap_or(0).to_be_bytes());
            assert_eq!(card.immediate_status(), kind.immediate_status(false));
        }
    }

    use crate::mfiop_2507::sent_into_run;
    use solstice_cpu_impi::address::{RealAddress, Step, VirtualAddress};
    use solstice_cpu_impi::system::{Access, BusFault, BusIo, Inbound, Suspended, TOD_HZ};

    const US: u64 = TOD_HZ / 1_000_000;
    const RATE: u64 = INSTRUCTIONS_PER_SECOND;
    /// Where the bench's code counts its loops (32 bits), the count copied by its bus handler,
    /// the messages its handler took, the timer ticks, and the log of the messages' data byte 3.
    const LOOPS: usize = 0x600;
    const LOOPS_AT_MESSAGE: usize = 0x604;
    const TAKEN: usize = 0x608;
    const TICKS: usize = 0x612;
    const LOG: usize = 0x700;
    /// Where the bench's load page lies in main storage.
    const PAGE_AT: usize = 0x1000;

    /// The machine as the card's run reaches it: its steps and its time, each moved by the test
    /// (an idle system on the host's clock: time on, few steps; a busy one: many steps, little
    /// time), and the load page in main storage.
    struct Machine {
        steps: u64,
        time: u64,
        real: Vec<u8>,
    }

    impl BusIo for Machine {
        fn steps(&self) -> Step {
            Step(self.steps)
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
        fn step_at(&self, _: u64) -> Step {
            Step(self.steps + 1)
        }
        fn end_lap(&mut self) {}
    }

    /// The bench load's page holding 7000:D800, where the code starts: it sets the bus vector
    /// (0x36) to 7000:D900 and the timer's (0x37) to 7000:D980, opens its interrupts (unless
    /// `deaf`) and counts loops (`ADD [600],1; ADC [602],0; JMP` -- three instructions a loop).
    /// The bus handler takes every full inbound slot in the board's order (from slot 1): it logs
    /// the message's data byte 3, counts it, copies the loop count and frees the slot.  The
    /// timer's counts ticks.
    fn bench_page(deaf: bool) -> Vec<u8> {
        let mut p = vec![0u8; 512];
        let main: Vec<u8> = [
            &[0xFA, 0x31, 0xC0, 0x8E, 0xD8][..],
            &[0xC7, 0x06, 0xD8, 0x00, 0x00, 0xD9, 0xC7, 0x06, 0xDA, 0x00, 0x00, 0x70],
            &[0xC7, 0x06, 0xDC, 0x00, 0x80, 0xD9, 0xC7, 0x06, 0xDE, 0x00, 0x00, 0x70],
            &[0xC7, 0x06, 0x10, 0x06, 0x10, 0x00],
            &[if deaf { 0x90 } else { 0xFB }],
            &[0x83, 0x06, 0x00, 0x06, 0x01, 0x83, 0x16, 0x02, 0x06, 0x00, 0xEB, 0xF4],
        ]
        .concat();
        let bus: Vec<u8> = [
            &[0x50, 0x53, 0x06, 0xB8, 0x00, 0xF0, 0x8E, 0xC0][..],
            // again: bx = 2 * slot; a slot with no flag ends it
            &[0x8B, 0x1E, 0x10, 0x06, 0xD1, 0xEB, 0xD1, 0xEB, 0xD1, 0xEB],
            &[0x26, 0x83, 0xBF, 0xEE, 0x00, 0x00, 0x74, 0x3C],
            &[0x26, 0xC7, 0x87, 0xEE, 0x00, 0x00, 0x00],
            // log byte 3, count, copy the loops
            &[0x8B, 0x1E, 0x10, 0x06, 0x26, 0x8A, 0x47, 0x07, 0x8B, 0x1E, 0x08, 0x06, 0x88, 0x87, 0x00, 0x07],
            &[0xFF, 0x06, 0x08, 0x06, 0xA1, 0x00, 0x06, 0xA3, 0x04, 0x06, 0xA1, 0x02, 0x06, 0xA3, 0x06, 0x06],
            // the next slot, 1..3
            &[0x8B, 0x1E, 0x10, 0x06, 0x83, 0xC3, 0x10, 0x83, 0xFB, 0x40, 0x75, 0x03, 0xBB, 0x10, 0x00, 0x89, 0x1E, 0x10, 0x06],
            &[0xEB, 0xB2, 0x07, 0x5B, 0x58, 0xCF],
        ]
        .concat();
        p[..main.len()].copy_from_slice(&main);
        p[0x100..0x100 + bus.len()].copy_from_slice(&bus);
        p[0x180..0x185].copy_from_slice(&[0xFF, 0x06, 0x12, 0x06, 0xCF]);
        p
    }

    /// A card whose code is the bench's (pushed by LFS as the system pushes the controller's),
    /// run 100 us of the machine's time (and 100 steps) past its start: its set-up done.
    fn bench(deaf: bool) -> (TwinaxCard, Machine) {
        let mut io = Machine { steps: 1_000, time: 1_000 * US, real: vec![0; 0x2000] };
        io.real[PAGE_AT..PAGE_AT + 512].copy_from_slice(&bench_page(deaf));
        let mut card = TwinaxCard::new(&TwinaxCardDeclaration { kind: CardKind::C2661, position: 3, stations: Vec::new(), printers: Vec::new() });
        // LFS, the last page: page 460 of the load holds 7000:D800
        let mut lfs = [0u8; 12];
        lfs[2] = 0x80;
        lfs[3] = 0x03;
        lfs[6..8].copy_from_slice(&460u16.to_be_bytes());
        lfs[8..12].copy_from_slice(&(PAGE_AT as u32).to_be_bytes());
        assert!(card.message(0xCF, &lfs, &mut io).is_some());
        card.advance(3, &mut io).unwrap();
        io.steps += 100;
        io.time += 100 * US;
        card.advance(3, &mut io).unwrap();
        (card, io)
    }

    fn word(card: &TwinaxCard, at: usize) -> u64 {
        u64::from(u16::from_le_bytes([card.wsc.ram()[at], card.wsc.ram()[at + 1]]))
    }

    fn long(card: &TwinaxCard, at: usize) -> u64 {
        word(card, at) | word(card, at + 2) << 16
    }

    fn msg(f: u8) -> [u8; 12] {
        [0, 0, 0, f, 0, 0, 0, 1, 0, 0, 0, 0]
    }

    /// An idle system under the host's clock: the machine's time goes on, its steps hardly.  The
    /// card runs its rate's instructions for the time, and its timer ticks every 50 ms of it.
    #[test]
    fn the_card_runs_and_ticks_on_the_machine_s_time_while_the_system_waits() {
        let (mut card, mut io) = bench(false);
        let (loops, ticks) = (long(&card, LOOPS), word(&card, TICKS));
        for _ in 0..200 {
            io.time += 5_000 * US;
            io.steps += 10;
            card.advance(3, &mut io).unwrap();
        }
        let ran = (long(&card, LOOPS) - loops) * 3;
        assert!(ran.abs_diff(RATE) <= 1_200, "a second at its rate: {ran} instructions");
        assert_eq!(word(&card, TICKS) - ticks, 20, "a tick every 50 ms of the card's time");
    }

    /// A busy system: a million steps in a millisecond of the machine's time.  The card does not
    /// run ahead of its time: a millisecond's instructions, no tick.
    #[test]
    fn a_busy_system_s_steps_do_not_run_the_card_ahead_of_its_time() {
        let (mut card, mut io) = bench(false);
        let (loops, ticks) = (long(&card, LOOPS), word(&card, TICKS));
        for _ in 0..100 {
            io.time += 10 * US;
            io.steps += 10_000;
            card.advance(3, &mut io).unwrap();
        }
        let ran = (long(&card, LOOPS) - loops) * 3;
        assert!(ran.abs_diff(RATE / 1_000) <= 24, "1 ms at its rate: {ran} instructions");
        assert_eq!(word(&card, TICKS) - ticks, 0);
    }

    /// A message sent `d` of the machine's time after the card's last instruction is in the
    /// mailbox no earlier than the card's run has come to that time: run to the send, the code
    /// has not seen it; its handler's run on, it has, as many instructions into the run as the
    /// time is worth.
    #[test]
    fn a_message_reaches_the_code_no_earlier_than_the_card_time_it_was_sent_at() {
        for d in [0u64, 1, 7, 250, 5_000] {
            let (mut card, mut io) = bench(false);
            let (base, loops) = (io.time, long(&card, LOOPS));
            io.time = base + d * US;
            io.steps += d;
            assert!(card.message(0xC0, &msg(0x4A), &mut io).is_none());
            card.advance(3, &mut io).unwrap();
            assert_eq!(word(&card, TAKEN), 0, "sent {d} us on: not taken before its time");
            // the handler's thirty-odd instructions after it
            io.time += 200 * US;
            io.steps += 200;
            card.advance(3, &mut io).unwrap();
            assert_eq!((word(&card, TAKEN), card.wsc.ram()[LOG]), (1, 0x4A), "sent {d} us on: taken once its time has come");
            let at = (long(&card, LOOPS_AT_MESSAGE) - loops) * 3;
            let owed = sent_into_run(base + d * US, base, RATE);
            assert!(at.abs_diff(owed) <= 6, "sent {d} us on: {at} instructions in, {owed} owed");
        }
    }

    /// Six messages sent at one time: the mailbox has three slots.  All six reach the code, in
    /// the order sent; the last three wait for slots the code frees, none is lost.
    #[test]
    fn messages_go_in_in_order_and_none_is_lost_while_the_slots_are_full() {
        let (mut card, mut io) = bench(false);
        io.time += 10 * US;
        for f in 1..=6 {
            card.message(0xC0, &msg(f), &mut io);
        }
        io.time += 1_000 * US;
        io.steps += 1_000;
        card.advance(3, &mut io).unwrap();
        assert_eq!(word(&card, TAKEN), 6, "none lost");
        assert_eq!(card.wsc.ram()[LOG..LOG + 6], [1, 2, 3, 4, 5, 6], "in the order sent");
        assert!(card.lines.iter().any(|l| l.contains("no free slot, the message waits")));
        assert!(card.lines.iter().any(|l| l.contains("waiting for a slot")));
    }

    /// Code that never takes a message (its interrupts shut): a message that finds no slot for
    /// a second of the card's time stops the run; it is not dropped in silence.
    #[test]
    fn a_mailbox_the_code_never_empties_stops_the_run() {
        let (mut card, mut io) = bench(true);
        io.time += 10 * US;
        for f in 1..=4 {
            card.message(0xC0, &msg(f), &mut io);
        }
        let mut stop = None;
        for _ in 0..30 {
            io.time += 50_000 * US;
            io.steps += 50;
            if let Err(BusFault::Stop(s)) = card.advance(3, &mut io) {
                stop = Some(s);
                break;
            }
        }
        let stop = stop.expect("the run stops");
        assert!(stop.contains("took no message for 1000 ms"), "{stop}");
        assert!(io.time - 1_000 * US <= 1_200_000 * US, "within the limit and a look");
    }

    /// A jump of the machine's time (a machine stopped in its debugger): the card runs the last
    /// 100 ms of it, and the rest is told.
    #[test]
    fn a_jump_of_the_machine_s_time_is_told_not_run() {
        let (mut card, mut io) = bench(false);
        let ticks = word(&card, TICKS);
        io.time += 3 * TOD_HZ;
        card.advance(3, &mut io).unwrap();
        assert!(word(&card, TICKS) - ticks <= 2, "100 ms of the card's time: two ticks at most");
        assert!(card.lines.iter().any(|l| l.contains("went on 2900 ms without the card")));
    }
    #[test]
    fn a_station_left_unpolled_past_the_attachments_bound_is_told_once_and_again_when_polled() {
        use solstice_devices::twinax_station::{lookup, Frame};
        let model = lookup("3179", "2").unwrap();
        let mut card = TwinaxCard::new(&TwinaxCardDeclaration { kind: CardKind::C6140, position: 2, stations: vec![StationDeclaration { port: 1, address: 3, model, link: None }], printers: Vec::new() });
        let ms = |n: u64| n * TOD_HZ / 1000;
        let poll = |card: &mut TwinaxCard| {
            card.wsc.ports()[0].station.receive(&[Frame::new(3, 0x00)]);
        };
        card.watch_polls(ms(0));
        card.watch_polls(ms(1_000));
        assert!(card.lines.is_empty(), "a station never served is not watched");
        poll(&mut card);
        card.watch_polls(ms(1_050));
        card.watch_polls(ms(1_300));
        assert!(card.lines.is_empty(), "250 ms: inside the bound");
        card.watch_polls(ms(1_330));
        card.watch_polls(ms(1_500));
        assert_eq!(card.lines.len(), 1, "told once: {:?}", card.lines);
        assert!(card.lines[0].starts_with("TWINAX| station 2.1.3 not polled for 280 ms"), "{:?}", card.lines[0]);
        poll(&mut card);
        card.watch_polls(ms(1_600));
        assert_eq!(card.lines[1], "TWINAX| station 2.1.3 polled again after 550 ms");
        poll(&mut card);
        card.watch_polls(ms(1_650));
        assert_eq!(card.lines.len(), 2, "served in time again: nothing to tell");
    }
}
