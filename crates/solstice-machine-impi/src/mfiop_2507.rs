//! The 9404 B10's 2507 multifunction I/O processor on its own code: the `solstice-mfiop-2507`
//! card (its 68000, storage, ROM, devices and control panel) in the machine, on the machine's
//! time, its disks and tape over the machine's images.  The card's ROM is the emulator's
//! stand-in for it ([`solstice_mfiop_2507::rom_standin`]) or the user's ROM image; the panel's
//! firmware is the user's.
//!
//! The card has power while the system's power is off (its panel runs on standby power), so it
//! outlives an IPL: the machine powers it once and hands it from one IPL to the next.  At a
//! power-on the operator presses the panel's Power On key; the card's ROM loads the card's
//! program from the load-source disk, and that program performs the IPL with the system
//! processor ([`crate::prestart`]).  While the system runs, the card is bus unit 0's service
//! processor to it: the system's messages go into the card's inbound ring and what the card's
//! code sends goes on the bus ([`Card2507::advance`]).
//!
//! The card is also the system's I/O processor, at card position 1 ([`IOP_UNIT`]): the
//! system's messages to it go into the same ring; a request the system issues goes to the card
//! as the bus transport's request message (C0 form 01, the request message's real address as
//! its token, [`Card2507::request`]), and the card's Response to it (C0 02/42) is the request's
//! end -- for a synchronous request the end of its task's wait.  The card's own requests (C0
//! 01/81) go up to the queue of the system's router; the rest of what it sends on port C0
//! (storage requests, responses to the system's answers) reaches the system as messages.  Its
//! bus channel reads and writes main storage ([`System::fetch`], [`System::store`]).
//!
//! What the card does that the machine does not carry yet stops the run with a named
//! [`NotYet`] error, never answered by a guess.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use solstice_bus::wire::{Refusal, IPL_CLASS, MAINT_CLASS, RESTART_Q};
use solstice_cpu_impi::address::{RealAddress, VirtualAddress};
use solstice_cpu_impi::system::{BusIo, Inbound, INSN_US, TOD_HZ, TOD_US};
use solstice_devices::dasd::DasdImage;
use solstice_devices::traits::{DiskGeometry, TapeRead, TapeUnit};
use solstice_mfiop_2507::dev406::ClockTime;
use solstice_host::net::pseudowire::Line;
use solstice_lan_iop::line;
use solstice_mfiop_2507::adapter6152::{Far, LineOut};
use solstice_mfiop_2507::disk::{BlockStore, Disk, Identity, StoreError, SECTOR};
use solstice_mfiop_2507::nvram::{Nvram, CELLS};
pub use solstice_mfiop_2507::adapter6152::{SPEED as LINE_SPEED, SPEEDS as LINE_SPEEDS};
pub use solstice_mfiop_2507::panel::Key;
use solstice_mfiop_2507::panel::{From, Keylock};
use solstice_mfiop_2507::records::{ebcdic4, CardRecord, SystemRecord};
use solstice_mfiop_2507::tape::{Cartridge, Record, Tape};
use solstice_mfiop_2507::{mailbox, Answer, Card, Send, System, Time};

use crate::block::hex;
use crate::card_clock::CardClock;
use crate::mfiop::src_code;
use crate::prestart::{describe, CardSide};
use crate::sp::{BusEvent, Takes};

/// The card's time runs in nanoseconds: its clock's rate on the machine's time.
const NS_PER_SECOND: u64 = 1_000_000_000;
/// The machine's time between two looks at the card while the system runs: 2 ms.
pub const LOOK: u64 = TOD_HZ / 500;
/// While the card's processor runs (it is not stopped for an interrupt) the machine looks at it
/// again this soon: 100 µs of the machine's time, so an answer the card gives is taken without
/// waiting for [`LOOK`].
pub const LOOK_BUSY: u64 = TOD_HZ / 10_000;
/// The card's bus unit as the system's I/O processor: the MFIOP's card position.
pub const IOP_UNIT: u8 = crate::mfiop::MFIOP_CARD;
/// The system's table of its I/O queues ([`Card2507::request_queue`]): its virtual address, the
/// piece read at a time, and the most read of it (256 entries) when no end mark comes.
const QUEUE_TABLE: u64 = 0x0000_0700_0000;
const QUEUE_TABLE_PIECE: usize = 0x100;
const QUEUE_TABLE_MAX: usize = 0x1000;
/// The bus transport's port.
pub const TRANSPORT: u8 = 0xC0;
/// The transport's forms the machine takes apart: the request message (an opstart), its
/// Response, and the card's own request.
pub const TOKEN: u8 = 0x01;
pub const RESPONSE: u8 = 0x02;
pub const RESPONSE_42: u8 = 0x42;
pub const REQUEST_UP: u8 = 0x81;
/// The service function that turns the system's power off.
pub const POWER_OFF: u8 = 0x4D;
/// The system's service function asking for a programmed IPL.
pub const PROGRAMMED_IPL: u8 = 0x4E;
/// The system's service function setting the card's real-time clock (OS/400 V2R1 gives it; V1R1
/// does not).  The card's code sets the counters, waits in a delay loop of about 1.4 s of its
/// own time and takes the clock for failed unless the counters then read later than it set.
pub const SET_CLOCK: u8 = 0x41;
/// The transport's refusal of a request message (its token at `+4`, the condition at `+8`).
/// The card's code refuses a request when the request's connection group has no receive
/// element free (condition `30 01 gg 00`, [`Refusal::QueueFull`]); the group then refuses
/// every request until the card says it has one free again ([`QUEUE_AVAILABLE`]) and the
/// system has answered with a RestartQ ([`RESTART_Q`]).
pub const REFUSED: u8 = 0x82;
/// The card's word that a group which refused requests has a receive element free again
/// (`+7` the group).
pub const QUEUE_AVAILABLE: u8 = 0x0F;
/// The requests, responses and bus-channel transfers the trace carries one by one; past them
/// only a summary every [`SUMMARY_EVERY`] requests (every other message is traced).
pub const TRACED: u64 = 3_000;
pub const SUMMARY_EVERY: u64 = 10_000;
/// Past [`TRACED`], every this many-th request is still traced, whole.
pub const SAMPLE_EVERY: u64 = 500;

/// The operator's press of Power On: this long after the card has its standby power (the
/// panel's firmware is up by then), held this long.  A stand-in's choice of an operator.
pub const POWER_ON_AFTER_NS: u64 = 2_000_000_000;
pub const PRESS_NS: u64 = 100_000_000;
/// From one of the operator's actions to the next: 400 ms (the panel wants 200 ms or more
/// between presses, after its 118 ms blank on an Enter).  A stand-in's choice of an operator.
pub const BETWEEN_NS: u64 = 400_000_000;

/// One of the operator's actions at the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operator {
    Keylock(Keylock),
    Press(Key),
    Release(Key),
    /// Select up until the panel shows this function, then Enter; at most [`SELECTS`] steps.
    ToFunction { function: u8, tries: u8 },
    /// This IPL type (0 = A ... 3 = D) put into the panel's storage: a stand-in's shortcut for
    /// function 02's keys.
    Type(u8),
    /// Nothing: the pause after a look's last press.
    Done,
}

/// Control panel function 22: main storage dump.
const MAIN_STORAGE_DUMP: u8 = 22;

/// The most Select presses the operator makes looking for a function or a type: a list of
/// functions longer than this is not the panel's (01-04, 11, 12-19, 20-31, 32-63).
pub const SELECTS: u8 = 64;

/// How long the card's stopped program is given for its panel to switch the system's power off
/// (the card's `04 80` frame) before the stop itself ends the system's power, and how long the
/// panel then runs on before its state is kept: longer than the time its firmware refuses a
/// power-on after a power-off (a stand-in's choice: the standby lasts at least that long).
pub const PANEL_OFF_GRACE_NS: u64 = 2_000_000_000;
pub const PANEL_REST_NS: u64 = 30_000_000_000;

/// The IPL type's letter as the panel shows it (0 = A ... 3 = D).
pub fn type_letter(ipl_type: u8) -> char {
    char::from(b'A' + ipl_type.min(3))
}

/// The function the panel's display shows (its first two cells), if it shows one.
pub fn shown_function(display: &str) -> Option<u8> {
    display.get(..2).and_then(|f| f.trim().parse().ok())
}
/// The SCSI targets: the disk units from 0 in the chassis's order, the load source first;
/// the tape unit at 6, the first the ROM looks at for a removable one.
pub const TAPE_TARGET: usize = 6;

/// The adapter slot of the card's 6152 Comm Adaptor (window `608000`).
pub const LINE_SLOT: u8 = 2;
/// The Comm Adaptor's port senses an EIA-232 / V.24 cable.
const LINE_SENSE: u8 = solstice_mfiop_2507::adapter6152::SENSE_EIA232;
/// The cable's far end answers as a modem that is always ready: data set ready follows data
/// terminal ready, clear to send follows request to send.  With nothing at the line's far end
/// there is no carrier: the card's line code takes a carrier as the far end sending, and then
/// holds its own transmitter back until it drops.
const LINE_LEADS: solstice_mfiop_2507::adapter6152::Leads = solstice_mfiop_2507::adapter6152::Leads::Modem { carrier: false, clear_to_send: true };

/// A disk unit's identity on the card's SCSI bus: what the card's code takes for a 6100 of
/// `model` (three characters, e.g. `015`) with `serial` (the unit's serial as the machine
/// keeps it).  The card's code tests the vendor and the product's first four characters, and
/// reads three fields in hexadecimal digits: the model's last two at product characters 5-6,
/// its first at revision character 1, and the serial's eight digits in the vendor-specific
/// bytes after the revision (its packed form, [`crate::mfiop::packed_serial`], as the
/// stand-in's resource table carries it).  A stand-in's choice: the other characters.
pub fn disk_identity(model: &str, serial: &str) -> Identity {
    let m: Vec<char> = format!("{model:0>3}").chars().collect();
    let (high, low) = (m[m.len() - 3], format!("{}{}", m[m.len() - 2], m[m.len() - 1]));
    let packed = crate::mfiop::packed_serial(serial).map_or("00000000".to_string(), |b| crate::block::hex(&b).replace(' ', "").to_ascii_uppercase());
    Identity::new("IBM", &format!("0671 {low}"), &format!("0{high}")).with_specific(&packed)
}

/// The tape unit's identity: what the card's code takes for a 6346.  A stand-in's choice of
/// the text around the characters the code tests.
pub fn tape_identity() -> Identity {
    Identity::new("TANDBERG", "TDC 3600 92X4180", "0001")
}

/// The B10's machine type, as the system's record names it.
pub const MACHINE_TYPE: &str = "9404";
/// The card's type and level in its own record.
pub const CARD_TYPE: u16 = 0x2507;
pub const CARD_LEVEL: u16 = 1;
/// The load id of the card's program for an IPL from side A: the one the card's ROM takes for a
/// 2507 whose record names none (the ROM sets the side's bit itself for side B).
pub const PROGRAM_LOAD_A: u32 = 0x8174_0702;

/// The card's own record: its type, level and program.
pub fn card_record() -> CardRecord {
    CardRecord { card_type: CARD_TYPE, level: CARD_LEVEL, load_id: PROGRAM_LOAD_A }
}

/// The machine type and model (four EBCDIC bytes each) the system's record holds in a kept copy
/// of the card's nonvolatile storage, `None` for a copy that is not the 512 cells or whose
/// system record does not decode.
pub fn kept_type_and_model(copy: &[u8]) -> Option<([u8; 4], [u8; 4])> {
    if copy.len() != CELLS {
        return None;
    }
    Nvram::new(copy).system_record().ok().map(|r| (r.machine_type, r.model))
}

/// The system's record for a machine with this serial (as the system keeps it, 8 bytes:
/// `sp::packed_system_serial`; `None` leaves it zero, and the system asks for it) and model
/// (three characters).  The model is right-aligned in its four bytes behind a zero, as the
/// system writes its record back; the load id is 0, the card's own choice.
pub fn system_record(serial: Option<[u8; 8]>, model: &str) -> SystemRecord {
    let m = ebcdic4(model);
    SystemRecord { load_id: 0, word_4: 0, serial: serial.unwrap_or([0; 8]), machine_type: ebcdic4(MACHINE_TYPE), model: [0, m[0], m[1], m[2]] }
}

/// The records in a nonvolatile storage's copy, in words.
fn nonvolatile_text(n: &Nvram) -> String {
    let card = match n.card_record() {
        Ok(c) => format!("card {:04X} level {} program {:08X}", c.card_type, c.level, c.load_id),
        Err(e) => format!("the card's record unreadable ({e:?})"),
    };
    let system = match n.system_record() {
        Ok(s) => format!("system serial {} type {} model {}", hex(&s.serial), hex(&s.machine_type), hex(&s.model)),
        Err(e) => format!("the system's record unreadable ({e:?})"),
    };
    format!("{card}; {system}")
}

/// The chip's holding register in which the card's program keeps its leap-day flag.
pub const LEAP_FLAG_REGISTER: u32 = 0x40_6013;
/// Bit 1 of [`LEAP_FLAG_REGISTER`]: set, no 29 February is owed to the chip ([`Card2507::set_clock`]).
pub const LEAP_DAY_SETTLED: u8 = 0x02;

/// The real-time clock's counters for a civil date and time; the weekday counts from 1 on a
/// Sunday (a stand-in's choice: which day the card's code takes for 1 is not known).  29
/// February is the 31st, as the card's program writes it to the chip (whose February has 28
/// days) and reads it back as the 29th; the chip goes from there to 1 March.
pub fn clock_time(year: u32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> ClockTime {
    // days from 1970-01-01 (a Thursday) by the civil-from-days inverse
    let (y, m) = if month <= 2 { (i64::from(year) - 1, i64::from(month) + 9) } else { (i64::from(year), i64::from(month) - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let weekday = ((days + 4).rem_euclid(7) + 1) as u8;
    let day = if (month, day) == (2, 29) { 31 } else { day };
    ClockTime { month: month as u8, day: day as u8, weekday, hour: hour as u8, minute: minute as u8, second: second as u8, millis: 0 }
}

/// The machine's time (TOD units) `ns` of the card's time takes at a clock of `rate` card
/// nanoseconds per second of the machine's, rounded up (a look at it never comes early).
pub fn machine_time(ns: u64, rate: u64) -> u64 {
    let r = u128::from(rate.max(1));
    ((ns as u128 * TOD_HZ as u128 + r - 1) / r) as u64
}

/// A role of the card's that the machine does not carry yet: the run stops with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotYet(pub String);

impl std::fmt::Display for NotYet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "not yet on the card's own code: {}", self.0)
    }
}

/// A disk unit's image as the card's target reads and writes it: 520-byte sectors, header
/// first, at their sector number's place in the image.
pub struct ImageStore {
    image: DasdImage,
    sectors: u64,
}

impl ImageStore {
    /// The image at `path`, writable, of `sectors` sectors.
    pub fn open(path: &Path, sectors: u64) -> std::io::Result<ImageStore> {
        let image = DasdImage::open(path, DiskGeometry { sectors, sector_size: SECTOR, header_bytes: 8 }, false)?;
        Ok(ImageStore { image, sectors })
    }
}

impl BlockStore for ImageStore {
    fn sectors(&self) -> u64 {
        self.sectors
    }
    fn read(&mut self, lba: u64, into: &mut [u8; SECTOR]) -> Result<(), StoreError> {
        self.image.read_at(lba * SECTOR as u64, into).map_err(|e| StoreError(e.to_string()))
    }
    fn write(&mut self, lba: u64, from: &[u8; SECTOR]) -> Result<(), StoreError> {
        self.image.write_at(lba * SECTOR as u64, from).map_err(|e| StoreError(e.to_string()))
    }
}

/// The cartridge in the tape image at `path`, and the image kept open behind it: what the
/// system writes on the cartridge is written back to the image ([`Card2507::write_back`]).
pub fn tape_file(path: &Path) -> Result<(Cartridge, solstice_devices::Tape6382), String> {
    let mut unit = solstice_devices::Tape6382::with_media(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let c = cartridge(&mut unit).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((c, unit))
}

/// The cartridge in the tape unit, read whole through the machine's tape unit: its records
/// and marks to the end of its data.
pub fn cartridge(unit: &mut dyn TapeUnit) -> std::io::Result<Cartridge> {
    const MAX: usize = 1 << 20;
    unit.rewind()?;
    let mut records = Vec::new();
    loop {
        match unit.read_forward(MAX)? {
            TapeRead::Block { data, .. } => records.push(Record::Data(data)),
            TapeRead::Mark => records.push(Record::Filemark),
            _ => break,
        }
    }
    unit.rewind()?;
    Ok(Cartridge { records: recorded(records), write_protected: unit.write_protected() })
}

/// The records as they are on the cartridge.  A tape image ends its data with two tape marks;
/// on the cartridge the last file's tape mark is followed by blank tape.  The card's tape code
/// knows it so: where the system asks for the two marks that end a volume it writes one, and
/// after the last file it takes blank tape for the volume's end and a tape mark for an error
/// (the system then answers "cannot process loaded volume").  So the image's second mark is
/// not on the cartridge.
fn recorded(mut records: Vec<Record>) -> Vec<Record> {
    if records.ends_with(&[Record::Filemark, Record::Filemark]) {
        records.pop();
    }
    records
}

/// The card's sends while the system runs, and its bus channel: messages to unit 0 are taken
/// for the system; main storage is read and written as the system's I/O processor reaches it.
struct OnBus<'a> {
    io: &'a mut dyn BusIo,
    sends: &'a mut Vec<Send>,
    stop: &'a mut Option<NotYet>,
    traffic: &'a mut Traffic,
    /// The bus channel's transfers for the trace: (into main storage, the address, the length,
    /// the first bytes of a write).
    moved: &'a mut Vec<(bool, u32, usize, Vec<u8>)>,
    /// Request messages the system sent in pieces, joined ([`Card2507::request`]): each is the
    /// answer to one fetch, the card's of its message, and is gone once given.
    records: &'a mut Vec<(u32, Vec<u8>)>,
    /// The card's code reset the processor.
    reset: &'a mut bool,
}

impl OnBus<'_> {
    fn not_yet(&mut self, what: String) {
        if self.stop.is_none() {
            *self.stop = Some(NotYet(what));
        }
    }
}

impl System for OnBus<'_> {
    fn send(&mut self, s: Send) -> Answer {
        let port = (s.port & 0xFF) as u8;
        if s.unit != 0 && s.start == 0 {
            // no unit but the processor is on this machine's bus: a direct select to another
            // address finds nobody, as before the system runs ([`crate::prestart`]); the card's
            // code makes one (unit 31) as it begins an IPL
            if self.io.tracing() {
                self.io.event(&format!("2507| {}: no unit answers", describe(&s)));
            }
            return Answer::NoUnit;
        }
        if s.unit == 0 && s.port & 0xFF == crate::prestart::STATUS {
            // the processor's status: reset and ready (as at the IPL, [`crate::prestart`])
            return Answer::Completed { status: 0, reply: [crate::prestart::READY, 0] };
        }
        if s.unit == 0 && s.port & 0xFF == IDENTITY {
            // the processor's identity: bits 15-14 of the second long set (what the card's code
            // tests); its type field (bits 8-13) 01, a stand-in's choice (a B10's is not known)
            return Answer::Completed { status: 0, reply: [0, PROCESSOR_IDENTITY] };
        }
        if s.unit == 0 && s.port & 0xFF == crate::prestart::RESET {
            // the card's code resets the processor: the system's run ends here, and the IPL
            // exchange goes on from this reset ([`Card2507::reset_the_processor`])
            *self.reset = true;
            return Answer::Completed { status: 0, reply: [0, 0] };
        }
        if s.unit == 0 && s.start == 0 && s.port & 0xFF == crate::prestart::SCAN {
            // the processor's scan interface takes the operation whether the system runs or not
            // ([`Card2507::scanned`] answers it)
            self.sends.push(s);
            return Answer::Completed { status: 0, reply: [0, 0] };
        }
        if s.unit == 0 && (port == MAINT_CLASS || port == IPL_CLASS || port == TRANSPORT) {
            // the processor takes the card's message (status 0); what it means is the system's
            self.sends.push(s);
            return Answer::Completed { status: 0, reply: [0, 0] };
        }
        self.not_yet(format!("the card sends {} while the system runs", describe(&s)));
        Answer::NoUnit
    }
    fn fetch(&mut self, addr: u32, into: &mut [u8]) -> bool {
        let at = addr as usize;
        // a joined message answers the card's fetch of that message, once: what it fetches from
        // there later (the request ended, the storage reused, a data page) is main storage's
        let joined = self.records.iter().position(|r| r.0 == addr && r.1.len() >= into.len()).map(|i| self.records.remove(i).1);
        match joined.as_deref().map(|r| &r[..into.len()]).or_else(|| at.checked_add(into.len()).and_then(|end| self.io.real().get(at..end))) {
            Some(b) => {
                into.copy_from_slice(b);
                self.traffic.fetches += 1;
                self.traffic.fetched += into.len() as u64;
                self.moved.push((false, addr, into.len(), Vec::new()));
                true
            }
            None => {
                // refused: the channel ends with an error the card's code sees
                self.traffic.refused += 1;
                self.moved.push((false, addr, usize::MAX, Vec::new()));
                false
            }
        }
    }
    fn store(&mut self, addr: u32, from: &[u8]) -> bool {
        let at = addr as usize;
        if at.checked_add(from.len()).is_some_and(|end| end <= self.io.real().len()) {
            // main storage written behind the processor's back: the DMA path
            self.io.dma(RealAddress::new(addr), from);
            self.traffic.stores += 1;
            self.traffic.stored += from.len() as u64;
            self.moved.push((true, addr, from.len(), from[..from.len().min(0x40)].to_vec()));
            true
        } else {
            self.traffic.refused += 1;
            self.moved.push((true, addr, usize::MAX, Vec::new()));
            false
        }
    }
}

/// What passed between the system and the card as its I/O processor, counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    /// The system's requests to the card, those whose task waited for the end, and the ends.
    pub requests: u64,
    pub waited: u64,
    pub ended: u64,
    /// The card's own requests up to the system.
    pub up: u64,
    /// Other transport messages each way.
    pub to_card: u64,
    pub from_card: u64,
    /// The bus channel: reads of main storage and their bytes, writes and theirs, and transfers
    /// the system refused (beyond main storage).
    pub fetches: u64,
    pub fetched: u64,
    pub stores: u64,
    pub stored: u64,
    pub refused: u64,
    /// The system's requests the card refused for a full group, those held back while their
    /// group was full, and the RestartQs the system sent.
    pub queue_full: u64,
    pub held: u64,
    pub restarts: u64,
    /// The card's time its processor spent stopped, waiting for an interrupt (ns).
    pub waiting_ns: u64,
    /// The system's messages stamped later than the machine's time ([`Card2507::sent_at`]),
    /// the most and the sum of how much later (TOD units); and those sent after the machine's
    /// time moved since the card's last message, but by less than the system's instructions
    /// since then would have taken (a time that stood still part of the way: stamped with the
    /// machine's time).
    pub extended: u64,
    pub extended_max: u64,
    pub extended_sum: u128,
    pub part_frozen: u64,
}

/// A request of the system's the card has not ended: its id (the request message's `+0xC`),
/// its operation block, its request message's real address, and whether its task waits; the
/// transport message that carries it to the card, and when it last went ([`Card2507::rung`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pending {
    pub id: u32,
    pub va: VirtualAddress,
    pub message: u32,
    pub waits: bool,
    pub wire: [u8; 12],
    pub sent: u64,
}

/// How far into a run of the card's (card nanoseconds from its start) a message the system sent
/// at the machine's time `at` reaches it: the run starts at the machine's time `base`, the card's
/// clock at `rate` card nanoseconds a second.  Sent at or before `base` (or within time the card
/// slipped), at the run's start.
pub(crate) fn sent_into_run(at: u64, base: u64, rate: u64) -> u64 {
    (u128::from(at.saturating_sub(base)) * u128::from(rate) / u128::from(TOD_HZ)) as u64
}

/// Whether the `n`th of a recurring event is traced: the first eight, then each power of two.
fn sampled(n: u64) -> bool {
    n <= 8 || n.is_power_of_two()
}

/// A direct select of unit 0 for the processor's identity, and the stand-in's answer.
pub const IDENTITY: u16 = 0x91;
pub const PROCESSOR_IDENTITY: u32 = 0x0000_C100;

/// Where the system's command 03 ("service processor storage") reaches in the card's storage:
/// the address it names, as it names it.  Inferred: unit 0 reaches the card's storage itself, as
/// a master on the bus, with no code of the card's running and no message -- as it fetches a
/// control-store block (its message names a card address) and answers a main-storage request
/// (in a block in the card's storage); so a transfer is served at once, both ways.
pub fn service_storage_at(at: usize) -> u32 {
    at as u32
}

/// The 2507 card in the machine.
pub struct Card2507 {
    card: Card,
    /// The card's time on the machine's while the system runs (1 "instruction" a nanosecond).
    clock: CardClock,
    /// The system's messages for the card's inbound ring, in order, each with the machine's
    /// time it was sent at ([`Card2507::advance`] gives it to the card no earlier).
    to_card: VecDeque<(u64, [u32; 4])>,
    /// The processor's scan rings as the card's code leaves them while the system runs (not in
    /// a snapshot: a restored run's start as a power-on's, cleared).
    scan: crate::prestart::ScanRings,
    /// The card's rate before the system's setting of its clock put it at its own pace, to be
    /// set again at the card's answer ([`SET_CLOCK`]).
    rate_after_clock: Option<u32>,
    /// The operator's actions at the panel still to come, in time order.
    operator: VecDeque<(Time, Operator)>,
    /// Where the nonvolatile storage's copy is kept, and the copy as last kept there.
    nonvolatile: Option<(PathBuf, Vec<u8>)>,
    /// Lines for the run's trace, with the card's time, not yet taken.
    lines: Vec<(Time, String)>,
    /// What the bus is to take while the system runs: panel SRCs and lines.
    pub events: Vec<BusEvent>,
    stop: Option<NotYet>,
    /// The system's requests the card has not ended.
    pending: Vec<Pending>,
    /// The queue the card's own requests go up to: the router's, from the first asynchronous
    /// request the system sends the card.
    pub router: Option<VirtualAddress>,
    /// The queue set of the system's requests to the card (their block's +0x0D,
    /// [`Card2507::name_queue_set`]), the queue the system's queue table last named for the
    /// card's own requests with its entry (kind, set), and the set last found without an entry
    /// ([`Card2507::request_queue`]).
    queue_set: u8,
    request_queue: Option<(VirtualAddress, [u8; 2])>,
    queue_missed: Option<u8>,
    /// The card's own requests sent before the router was known, waiting for it.
    held_up: Vec<[u8; 12]>,
    /// Request messages the system sent in pieces, joined for the card: (the message's real
    /// address, its bytes).
    records: Vec<(u32, Vec<u8>)>,
    /// What passed as the I/O processor, and the request count at the last summary.
    pub traffic: Traffic,
    /// What the card's disk and tape units have moved, for the front panel's meters: counted
    /// from the SCSI commands the card's code completed (`storage_activity`).
    moved_storage: solstice_machine::machine::StorageActivity,
    moved_tape: (u64, u64),
    /// The read and write commands each disk unit has completed, by its SCSI target.
    unit_ops: Vec<u64>,
    /// The requests by connection and command code.
    pub traffic_by: std::collections::BTreeMap<(u32, u16), u64>,
    summarised: u64,
    /// The system's power as the panel last had it, and the last service function the system
    /// sent (the one a power-off answers).
    system_power: bool,
    /// Since when the card's program has been stopped after the system's power-off message.
    stopped_at: Option<Time>,
    last_service: u32,
    /// The card's code reset the processor while the system ran ([`Card2507::take_reset`]).
    reset_pending: bool,
    /// The messages put in the card's ring so far: a request's [`Pending::sent`] and a
    /// RestartQ's place among them.
    rung: u64,
    /// The bus transport's flow control as the system's side keeps it: the connection groups
    /// refusing requests (queue full), the requests held for them in order (group, request
    /// message), the group each refused request's connection is in, and where each group's
    /// last RestartQ went in the ring.
    full_groups: Vec<u8>,
    held: Vec<(u8, u32)>,
    conn_group: Vec<(u32, u8)>,
    restart_at: Vec<(u8, u64)>,
    /// The machine's time and the system's step at which the card's last message was posted
    /// to the system ([`Card2507::sent_at`]).
    posted_at: Option<(u64, u64)>,
    /// The tape image behind the cartridge in the tape unit, written back as the system writes.
    tape_medium: Option<solstice_devices::Tape6382>,
    /// The 6152's line carried to another process, if it is.
    line: Option<LineLink>,
}

/// The 6152 port's line ([`Line`]: the serial pseudowire over UDP, or a pair's end in this
/// process): what crosses is [`solstice_lan_iop::line`]'s, frames and the signals each end
/// holds up.  A line has no memory: what the card sends with nobody
/// connected is lost, and with nobody there the port's far end is nothing.
struct LineLink {
    link: Box<dyn Line>,
    reader: line::Reader,
    /// The signals the far end was last told this end holds up.
    told: Option<line::Signals>,
    /// What the port put on its line, at its moments in the card's time, not yet written to
    /// the link.
    out: Vec<(Time, line::Record)>,
    /// What the far end sent that is not on the port yet.
    schedule: line::Schedule,
}

impl Card2507 {
    /// The card with the emulator's stand-in for its ROM and the user's panel firmware, its
    /// standby power on.
    pub fn new(panel_firmware: Option<&[u8]>) -> Result<Card2507, String> {
        Card::with_rom_stand_in(panel_firmware).map(Card2507::with).map_err(|e| format!("the 2507: {}", e.0))
    }

    /// The card with the user's ROM image in the ROM's place.
    pub fn with_rom_image(rom: &[u8], panel_firmware: Option<&[u8]>) -> Result<Card2507, String> {
        Card::new(rom, panel_firmware).map(Card2507::with).map_err(|e| format!("the 2507: {}", e.0))
    }

    fn with(card: Card) -> Card2507 {
        Card2507 { card, clock: CardClock::at_rate(NS_PER_SECOND), to_card: VecDeque::new(), scan: Default::default(), rate_after_clock: None, operator: VecDeque::new(), nonvolatile: None, lines: Vec::new(), events: Vec::new(), stop: None, pending: Vec::new(), router: None, queue_set: 0, request_queue: None, queue_missed: None, held_up: Vec::new(), records: Vec::new(), traffic: Traffic::default(), moved_storage: Default::default(), moved_tape: (0, 0), unit_ops: Vec::new(), traffic_by: Default::default(), summarised: 0, system_power: false, stopped_at: None, last_service: 0, reset_pending: false, rung: 0, full_groups: Vec::new(), held: Vec::new(), conn_group: Vec::new(), restart_at: Vec::new(), posted_at: None, tape_medium: None, line: None }
    }

    /// A disk unit at SCSI target `target`: its model and serial ([`disk_identity`]).
    pub fn attach_disk(&mut self, target: usize, store: Box<dyn BlockStore>, model: &str, serial: &str) {
        if self.unit_ops.len() <= target {
            self.unit_ops.resize(target + 1, 0);
        }
        self.card.board.scsi.attach(target, Box::new(Disk::new(store, disk_identity(model, serial))));
    }

    /// The 6152 Comm Adaptor in its slot ([`LINE_SLOT`]): its ROS
    /// ([`solstice_mfiop_2507::ros6152::Ros::adapter_6152`]), its port on an EIA-232 / V.24
    /// cable, and the line at `bits_per_second` of the card's time.
    pub fn fit_line_adapter(&mut self, bits_per_second: u32) {
        use solstice_mfiop_2507::adapter6152::Adapter;
        let mut a = Adapter::new(LINE_SLOT, solstice_mfiop_2507::ros6152::Ros::adapter_6152().build(), LINE_SENSE, LINE_LEADS);
        a.set_speed(bits_per_second);
        self.card.board.adapters.retain(|x| x.slot() != LINE_SLOT);
        self.card.board.adapters.push(a);
    }

    /// The Comm Adaptor's port carried on `link` to the line's far end.
    pub fn connect_line(&mut self, link: Box<dyn Line>) {
        self.line = Some(LineLink { link, reader: line::Reader::default(), told: None, out: Vec::new(), schedule: Default::default() });
    }

    /// Move what there is to move between the 6152's port and the link: the frames the far end
    /// sent into the port's receiver now, the signals each end holds up, the frames the port
    /// sent.
    fn exchange_line(&mut self) {
        let now = self.card.now();
        let Some(l) = self.line.as_mut() else { return };
        let Some(a) = self.card.board.adapters.iter_mut().find(|a| a.slot() == LINE_SLOT) else { return };
        let mut bytes = Vec::new();
        let mut connected = l.link.read(&mut bytes);
        l.reader.feed(&bytes);
        while let Some(record) = l.reader.record() {
            l.schedule.came(record);
        }
        // the far end's records go on the port in their order: the link carries a frame whole
        // once it has ended and the port takes it in a byte a byte time, so the far end's request
        // to send falls (the carrier here) after its last frame has come in, not as it starts to
        while let Some(record) = l.schedule.next(a.received_by(0).is_some()) {
            match record {
                line::Record::Frame(ref f) | line::Record::Followed(ref f) => {
                    let followed = matches!(record, line::Record::Followed(_));
                    let hex: String = f.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
                    self.lines.push((now, format!("2507| line: slot {LINE_SLOT} port 0 a frame comes in, {} bytes: {hex}", f.len())));
                    a.from_line(0, f, followed, now);
                }
                line::Record::Signals(s) => {
                    self.lines.push((now, format!("2507| line: slot {LINE_SLOT} port 0 the far end holds up{}{}{}", if s.dtr { " DTR" } else { "" }, if s.rts { " RTS" } else { "" }, if s.cts_down { ", clear to send withheld" } else { "" })));
                    a.set_far(0, Some(Far { dtr: s.dtr, rts: s.rts, cts_down: s.cts_down }));
                }
            }
        }
        // what the port put on its line, in the order of the card's time
        let mut out = std::mem::take(&mut l.out);
        out.sort_by_key(|(at, _)| *at);
        let own = a.signals(0);
        let own = line::Signals { dtr: own.dtr, rts: own.rts, cts_down: false };
        // what the leads are now, if no record said (the link's first word, or a change the
        // port's log has none of: its leads as it leaves the internal loop)
        // (none while the internal loop keeps the leads off the line)
        if a.leads_on_line(0) && out.iter().rev().find_map(|(_, r)| if let line::Record::Signals(s) = r { Some(*s) } else { None }).or(l.told) != Some(own) {
            out.push((now.max(out.last().map_or(now, |(at, _)| *at)), line::Record::Signals(own)));
        }
        for (_, record) in out {
            if !connected {
                break;
            }
            connected = if let line::Record::Signals(s) = record {
                l.told = Some(s);
                // the leads' state: over UDP it rides in every datagram after
                l.link.write_state(&record.bytes())
            } else {
                l.link.write(&record.bytes())
            };
        }
        if !connected {
            if l.told.is_some() {
                self.lines.push((now, format!("2507| line: slot {LINE_SLOT} port 0 nobody is at the far end")));
            }
            a.set_far(0, None);
            l.told = None;
            l.reader = line::Reader::default();
            l.out.clear();
            l.schedule.clear();
        }
    }

    /// The Comm Adaptor's line speed, if one is fitted: bits a second of the card's time.
    pub fn line_speed(&self) -> Option<u32> {
        self.card.board.adapters.iter().find(|a| a.slot() == LINE_SLOT).map(|a| a.speed())
    }

    /// The tape unit at [`TAPE_TARGET`], with `cartridge` in it.
    pub fn attach_tape(&mut self, loaded: Option<(Cartridge, solstice_devices::Tape6382)>) {
        let (cartridge, medium) = loaded.unzip();
        self.tape_medium = medium;
        let mut tape = Tape::new(tape_identity());
        if let Some(c) = cartridge {
            tape.load(c);
        }
        self.card.board.scsi.attach(TAPE_TARGET, Box::new(tape));
    }

    /// What the disk units and the tape unit have moved (as `Mfiop::storage_activity`): the
    /// disks' bytes, operations and sectors written, the tape's bytes and operations, and each
    /// disk unit's operations by its target.
    pub fn storage_activity(&self) -> (solstice_machine::machine::StorageActivity, (u64, u64), &[u64]) {
        (self.moved_storage, self.moved_tape, &self.unit_ops)
    }

    /// One SCSI command the card's code completed, counted when it is a read or a write: a
    /// disk unit's by its transfer length in sectors, the tape unit's by the length the command
    /// asked for (a record shorter than that is counted at the asked length).
    fn count_storage(&mut self, target: usize, cdb: &[u8]) {
        let Some(&op) = cdb.first() else { return };
        if target == TAPE_TARGET {
            if matches!(op, 0x08 | 0x0A) && cdb.len() >= 5 {
                self.moved_tape.0 += u64::from(u32::from_be_bytes([0, cdb[2], cdb[3], cdb[4]]));
                self.moved_tape.1 += 1;
            }
            return;
        }
        let sectors = match op {
            0x08 | 0x0A if cdb.len() >= 5 => if cdb[4] == 0 { 256 } else { u64::from(cdb[4]) },
            0x28 | 0x2A if cdb.len() >= 9 => u64::from(u16::from_be_bytes([cdb[7], cdb[8]])),
            _ => return,
        };
        self.moved_storage.dasd_bytes += sectors * SECTOR as u64;
        self.moved_storage.dasd_ops += 1;
        if matches!(op, 0x0A | 0x2A) {
            self.moved_storage.sectors_written += sectors;
        }
        if let Some(n) = self.unit_ops.get_mut(target) {
            *n += 1;
        }
    }

    /// The panel's battery-backed bytes ([`solstice_mfiop_2507::panel::Panel::kept_memory`]).
    pub fn panel_memory(&self) -> [u8; 2] {
        self.card.board.panel.kept_memory()
    }

    /// Those bytes as the machine kept them, into this card's panel before it has run.
    pub fn restore_panel_memory(&mut self, kept: [u8; 2]) {
        self.card.board.panel.restore_memory(kept);
    }

    /// The system's power is off: the panel, on its standby power, runs on through its power-off
    /// (its lock-out of a new power-on) and its state is taken for the next power-on's card
    /// ([`Card2507::resume_panel`]).  A panel that still holds the system's power on is not kept.
    pub fn park_panel(&mut self) -> Result<Vec<u8>, String> {
        let panel = &mut self.card.board.panel;
        if panel.system_power() {
            return Err(format!("it still holds the system's power on (it shows |{}|)", panel.display()));
        }
        let rest = panel.time().after(PANEL_REST_NS);
        panel.run_to(rest).map_err(|e| format!("its 8031 cannot go on: {e:?}"))?;
        let mut w = solstice_formats::state::Writer::new();
        panel.save(&mut w);
        Ok(w.into_bytes())
    }

    /// A panel [`Card2507::park_panel`] kept, into this card just built.
    pub fn resume_panel(&mut self, state: &[u8]) -> Result<(), String> {
        self.card.resume_panel(state).map_err(|e| e.to_string())
    }

    /// The operator changes the cartridge in the tape unit: the one in it comes out (the tape
    /// rewinds; what was written stays with the cartridge taken out), `cartridge` goes in, at
    /// its beginning, and the unit reports a unit attention to its next command.  The trace's
    /// line for it.
    pub fn change_cartridge(&mut self, loaded: Option<(Cartridge, solstice_devices::Tape6382)>) -> Result<String, NotYet> {
        if self.card.board.scsi.target_mut(TAPE_TARGET).and_then(|t| t.as_tape()).is_none() {
            return Err(NotYet(format!("a cartridge changed in a tape unit the card does not have (SCSI target {TAPE_TARGET})")));
        }
        self.write_back()?;
        let (cartridge, medium) = loaded.unzip();
        self.tape_medium = medium;
        let Some(tape) = self.card.board.scsi.target_mut(TAPE_TARGET).and_then(|t| t.as_tape()) else { unreachable!("looked at above") };
        let out = tape.unload().map_or("none".to_string(), |c| format!("{} records and marks", c.records.len()));
        let line = match cartridge {
            Some(c) => {
                let n = c.records.len();
                tape.load(c);
                format!("2507| the operator changes the cartridge in the tape unit (SCSI target {TAPE_TARGET}): out {out}; in {n} records and marks, a unit attention to come")
            }
            None => format!("2507| the operator takes the cartridge out of the tape unit (SCSI target {TAPE_TARGET}): {out}; the unit is not ready"),
        };
        self.lines.push((self.card.now(), line.clone()));
        Ok(line)
    }

    /// The tape unit for the operator: its cartridge's image (and whether it is write-protected),
    /// or empty; `None` when the card has no tape unit.
    pub fn tape_state(&self) -> Option<String> {
        let tape = self.card.board.scsi.target(TAPE_TARGET).and_then(|t| t.tape())?;
        Some(match (tape.cartridge(), &self.tape_medium) {
            (None, _) => "empty".to_string(),
            (Some(c), m) => format!(
                "cartridge {}, record {} of {}{}",
                m.as_ref().and_then(|m| m.path()).map_or("(no image)".into(), |p| p.display().to_string()),
                tape.position().0,
                c.records.len(),
                if c.write_protected { ", write-protected" } else { "" }
            ),
        })
    }

    /// What the system wrote on the cartridge since the last look, written to the tape image
    /// behind it: the image is cut at the first record replaced and the cartridge's records
    /// from there on follow (the image closes itself with its double tape mark).  A cartridge
    /// with no image behind it keeps what is written only while it is in the unit.  What could
    /// not be written stays to be written at the next look.
    pub fn write_back(&mut self) -> Result<(), NotYet> {
        let Some(tape) = self.card.board.scsi.target_mut(TAPE_TARGET).and_then(|t| t.as_tape()) else { return Ok(()) };
        let Some((from, records)) = tape.changes() else { return Ok(()) };
        let Some(medium) = self.tape_medium.as_mut() else {
            tape.changes_written();
            return Ok(());
        };
        let failed = |e: std::io::Error, medium: &solstice_devices::Tape6382| NotYet(format!("the tape unit's writes could not reach the tape image {}: {e}", medium.path().map_or("?".into(), |p| p.display().to_string())));
        let wrote = (|| {
            medium.seek_record(from)?;
            if records.is_empty() {
                medium.erase()?;
            }
            for r in records {
                match r {
                    Record::Data(d) => medium.write_block(d)?,
                    Record::Filemark => medium.write_mark()?,
                }
            }
            Ok(())
        })();
        wrote.map_err(|e| failed(e, medium))?;
        tape.changes_written();
        Ok(())
    }

    /// The nonvolatile storage: the copy kept at `path` when there is one, else a copy holding
    /// `records` (the card's and the system's); from then on kept at `path` each time the card's
    /// code stores it ([`Card2507::keep_stored`]).  The line the run's trace carries for it.
    pub fn keep_nonvolatile(&mut self, path: &Path, records: (&CardRecord, &SystemRecord)) -> Result<String, String> {
        let (nvram, from) = match std::fs::read(path) {
            Ok(copy) if copy.len() == CELLS => (Nvram::new(&copy), format!("as kept in {}", path.display())),
            Ok(copy) => return Err(format!("{}: {} bytes, not the {CELLS} cells of the 2507's nonvolatile storage", path.display(), copy.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Nvram::with_records(records.0, records.1), format!("built from the machine's (none kept yet in {})", path.display())),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let line = format!("MFIOP| the 2507's nonvolatile storage {from}: {}", nonvolatile_text(&nvram));
        self.nonvolatile = Some((path.to_path_buf(), nvram.copy().to_vec()));
        self.card.board.nvram = nvram;
        Ok(line)
    }

    /// The nonvolatile storage holding these records, kept nowhere.
    pub fn set_nonvolatile(&mut self, card: &CardRecord, system: &SystemRecord) {
        self.nonvolatile = None;
        self.card.board.nvram = Nvram::with_records(card, system);
    }

    /// The nonvolatile storage's copy written to its file when the card's code has stored it
    /// since the last look; the line for the trace when it was.
    pub fn keep_stored(&mut self) -> Option<String> {
        let (path, kept) = self.nonvolatile.as_mut()?;
        let copy = self.card.board.nvram.copy();
        if copy == kept.as_slice() {
            return None;
        }
        *kept = copy.to_vec();
        let what = nonvolatile_text(&self.card.board.nvram);
        // whole or not at all, across a host crash too: the card reads it at its next start
        Some(match solstice_host::fs::write_whole(path, kept) {
            Ok(()) => format!("2507| the card's code stored its nonvolatile storage: kept in {} ({what})", path.display()),
            Err(e) => format!("2507| the card's code stored its nonvolatile storage; NOT kept: {}: {e}", path.display()),
        })
    }

    /// The card's pace on the machine's time from now on: `rate` seconds of the card's time per
    /// second of the machine's (1 = its own pace).  The whole card runs faster -- its processor,
    /// its panel, its timer and devices keep their ratios, so its code's delay loops and its
    /// self-tests see what they see at its own pace --; its real-time clock keeps the machine's
    /// time of day.  Configuration, not state.
    pub fn set_rate(&mut self, rate: u32) {
        // the machine's rate, set after an IPL exchange: a rate kept for a clock setting the
        // IPL cut short is the old run's
        self.rate_after_clock = None;
        self.pace(rate);
    }

    /// The card's pace, as its own model changes it for a while ([`SET_CLOCK`], the programmed
    /// IPL).
    fn pace(&mut self, rate: u32) {
        let rate = u64::from(rate.max(1));
        self.clock = CardClock::at_rate(NS_PER_SECOND * rate);
        let now = self.card.now();
        self.card.board.dev406.set_pace(rate, now);
    }

    /// The card's pace ([`Card2507::set_rate`]).
    pub fn rate(&self) -> u32 {
        (self.clock.rate() / NS_PER_SECOND) as u32
    }

    /// The real-time clock's counters set to `time`, now (the clock keeps no year: the card's
    /// code holds it in its storage, from the system).
    ///
    /// The card's program keeps a flag of its own in the chip's battery-backed holding register
    /// `406013`, bit 1 ([`LEAP_DAY_SETTLED`]): clear, a 29 February is still owed to the chip,
    /// whose February has 28 days.  At a read of the date in a leap year from 29 February on,
    /// or in the year after one, a clear flag makes the program put the chip back a day and set
    /// the flag (its routine at `3CC1C` in V1R1's card program, with the test at `39280`).  A
    /// civil date already counts every 29 February, so the host's setting leaves the flag set,
    /// as the program's own setting of a date past February leaves it (`3E970`).  Left clear,
    /// the card answers a day behind in such a year (#413).
    pub fn set_clock(&mut self, time: ClockTime) {
        let now = self.card.now();
        self.card.board.dev406.set_time(time, now);
        let held = self.card.board.dev406.read(LEAP_FLAG_REGISTER, solstice_cpu_m68k::Size::Byte, now).unwrap_or(0) as u8;
        let _ = self.card.board.dev406.write(LEAP_FLAG_REGISTER, solstice_cpu_m68k::Size::Byte, u32::from(held | LEAP_DAY_SETTLED), now);
    }

    /// The operator's power-on for an IPL of type `ipl_type` (0 = A, 1 = B, 2 = C, 3 = D) with
    /// the keylock at Manual (`manual`) or Normal, [`POWER_ON_AFTER_NS`] from now (the panel's
    /// firmware is up by then): the keylock turned to the IPL's mode, the type put into the
    /// panel's storage (a stand-in's shortcut for function 02's keys: the panel holds the type
    /// as if the operator had chosen it), Power On.
    pub fn power_on(&mut self, ipl_type: u8, manual: bool) {
        let keylock = if manual { Keylock::Manual } else { Keylock::Normal };
        let plan = vec![Operator::Keylock(keylock), Operator::Type(ipl_type), Operator::Press(Key::PowerOn)];
        self.operator.clear();
        self.plan(self.card.now().after(POWER_ON_AFTER_NS), plan);
    }

    /// The operator selects control panel function `function` and presses Enter (keylock
    /// Manual for functions 02, 03 and 20 and up; the run's keylock is the operator's).  A
    /// function the panel cannot show at its keylock is refused here, and the machine runs on;
    /// so is function 22, main storage dump: the card's code asks the processor for the dump with
    /// a direct select to port D9 that this machine does not take, and the run would end there.
    pub fn select_function(&mut self, function: u8) -> Result<(), String> {
        let keylock = self.planned_keylock();
        if !(1..=70).contains(&function) {
            return Err(format!("function {function:02}: the control panel's functions are 01 to 70"));
        }
        if function == MAIN_STORAGE_DUMP {
            return Err(format!("function {function:02} (main storage dump): not yet on the card's own code, which asks the processor for the dump (a direct select to port D9) -- the machine runs on"));
        }
        if keylock != Keylock::Manual && matches!(function, 2 | 3 | 20..) {
            return Err(format!("function {function:02} is selected with the keylock in Manual; it is in {keylock:?}"));
        }
        let at = self.operator.back().map_or(self.card.now(), |o| o.0.after(BETWEEN_NS)).max(self.card.now());
        self.plan(at, vec![Operator::ToFunction { function, tries: SELECTS }]);
        Ok(())
    }

    /// The keylock the panel will have once the operator's planned actions are done.
    fn planned_keylock(&self) -> Keylock {
        let turned = self.operator.iter().rev().find_map(|(_, o)| if let Operator::Keylock(k) = o { Some(*k) } else { None });
        turned.unwrap_or_else(|| self.card.board.panel.keylock())
    }

    /// The operator turns the keylock (`Some`) or selects an IPL type (0 = A ... 3 = D) at the
    /// card's own panel while the system runs, after the actions already planned: the line to
    /// answer with, or why not.  The IPL type is function 02's, which takes the keylock in
    /// Manual.
    pub fn panel_selection(&mut self, keylock: Option<bool>, ipl_type: Option<u8>) -> Result<String, String> {
        let at = self.operator.back().map_or(self.card.now(), |o| o.0.after(BETWEEN_NS)).max(self.card.now());
        let lock = self.planned_keylock();
        let mut plan = Vec::new();
        let mut said = Vec::new();
        if let Some(manual) = keylock {
            let k = if manual { Keylock::Manual } else { Keylock::Normal };
            plan.push(Operator::Keylock(k));
            said.push(format!("the keylock of the 2507's panel turned to {k:?}"));
        }
        if let Some(t) = ipl_type {
            if t > 3 {
                return Err(format!("IPL type {t}: A to D"));
            }
            if keylock.map_or(lock, |m| if m { Keylock::Manual } else { Keylock::Normal }) != Keylock::Manual {
                return Err(format!("IPL type {}: function 02 at the 2507's panel takes the keylock in Manual; it is in {lock:?}", type_letter(t)));
            }
            plan.push(Operator::Type(t));
            said.push(format!("IPL type {} selected at the 2507's panel (function 02)", type_letter(t)));
        }
        self.plan(at, plan);
        Ok(said.join("; "))
    }

    /// The operator presses `key` once ([`PRESS_NS`]), after the actions already planned.
    pub fn press_key(&mut self, key: Key) {
        let at = self.operator.back().map_or(self.card.now(), |o| o.0.after(BETWEEN_NS)).max(self.card.now());
        self.plan(at, vec![Operator::Press(key)]);
    }

    /// The operator's actions from `at`, [`BETWEEN_NS`] apart, each press released after
    /// [`PRESS_NS`].
    fn plan(&mut self, mut at: Time, plan: Vec<Operator>) {
        for op in plan {
            self.operator.push_back((at, op));
            if let Operator::Press(key) = op {
                self.operator.push_back((at.after(PRESS_NS), Operator::Release(key)));
            }
            at = at.after(BETWEEN_NS);
        }
    }

    /// A look of the operator's that was due at `due` ends in a press of `key` now (released
    /// after [`PRESS_NS`]) and `then` [`BETWEEN_NS`] later; the actions after it move as much
    /// later, keeping their spacing.
    fn press_now(&mut self, due: Time, now: Time, key: Key, then: Operator) {
        let shift = now.since(due) + BETWEEN_NS;
        for o in self.operator.iter_mut() {
            o.0 = o.0.after(shift);
        }
        self.operator.push_front((now.after(BETWEEN_NS), then));
        self.operator.push_front((now.after(PRESS_NS), Operator::Release(key)));
        self.operator.push_front((now, Operator::Press(key)));
    }

    /// The card's time.
    pub fn now(&self) -> Time {
        self.card.now()
    }

    /// The IPL type the card's panel holds, 0-3 for A-D ([`solstice_mfiop_2507::panel::Panel::held_ipl_type`]):
    /// the type of the IPL the card performs when it resets the processor while the system ran.
    pub fn held_ipl_type(&self) -> u8 {
        self.card.board.panel.held_ipl_type()
    }

    /// What the panel's display shows.
    pub fn display(&self) -> String {
        self.card.board.panel.display()
    }

    /// The trace's lines since the last call, with the card's time.
    pub fn take_lines(&mut self) -> Vec<(Time, String)> {
        std::mem::take(&mut self.lines)
    }

    /// A role of the card's the run asked for and the machine does not carry yet: the run stops
    /// with it (the first one held).
    pub fn hold(&mut self, why: NotYet) {
        if self.stop.is_none() {
            self.stop = Some(why);
        }
    }

    /// The role that stopped the card's run, once.
    pub fn take_stop(&mut self) -> Option<NotYet> {
        self.stop.take()
    }

    /// Whether the card holds what the run has not taken.
    pub fn holds_events(&self) -> bool {
        !self.events.is_empty() || !self.lines.is_empty()
    }

    /// The operator's actions, as their time comes.
    fn operate(&mut self) {
        let now = self.card.now();
        while let Some(&(at, op)) = self.operator.front().filter(|(at, _)| *at <= now) {
            self.operator.pop_front();
            self.card.touched();
            let shown = self.card.board.panel.display();
            let keylock = self.card.board.panel.keylock();
            match op {
                Operator::Keylock(k) => {
                    self.card.board.panel.set_keylock(k);
                    self.lines.push((at, format!("2507| the operator turns the keylock to {k:?}")));
                }
                Operator::Press(key) => {
                    self.card.board.panel.press(key);
                    self.lines.push((at, format!("2507| the operator presses {key:?} (keylock {keylock:?}; the panel shows |{shown}|)")));
                }
                Operator::Release(key) => self.card.board.panel.release(key),
                Operator::Done => {}
                Operator::Type(t) => {
                    let (before, after) = self.card.board.panel.hold_ipl_type(t);
                    self.lines.push((at, format!("2507| IPL type {} put into the panel's storage (2Fh {before:02X} -> {after:02X}): a stand-in's shortcut for function 02's keys", type_letter(t))));
                }
                Operator::ToFunction { function, tries: 0 } => {
                    // the panel does not offer it (the card's code has not enabled it): the
                    // operator gives up, as at a real panel, and the machine runs on
                    self.lines.push((at, format!("2507| the operator looks for function {function:02} at the panel and it never shows it ({SELECTS} Select presses; the panel shows |{shown}|, keylock {keylock:?}): given up")));
                    self.operator.clear();
                    return;
                }
                Operator::ToFunction { function, tries } => {
                    if shown_function(&shown) == Some(function) {
                        self.press_now(at, now, Key::Enter, Operator::Done);
                    } else {
                        self.press_now(at, now, Key::SelectUp, Operator::ToFunction { function, tries: tries - 1 });
                    }
                }
            }
        }
    }

    /// The frames the card sent its panel since the last look: each a line; an SRC (first byte
    /// 05 or more, as the panel takes one) also an event for the machine's panel at `step`.
    fn frames(&mut self, step: Option<u64>) {
        for (pc, ch) in self.card.board.panel.take_cut_off() {
            self.lines.push((self.card.now(), format!("2507| the panel's firmware (at {pc:04X}) writes a character while {ch:02X} is still going out to the card: it follows {ch:02X}")));
        }
        let late = self.card.board.panel.take_late();
        if late > 0 {
            self.lines.push((self.card.now(), format!("2507| the card's answer to the operator's Enter did not come in the two timer ticks the panel waits (about 64 ms): the panel shows |{}|", self.card.board.panel.display())));
        }
        let now = self.card.now();
        for a in self.card.board.adapters.iter_mut() {
            let slot = a.slot();
            for sent in a.take_sent() {
                let port = sent.port;
                let record = match sent.what {
                    LineOut::Frame { address, bytes, followed } => {
                        let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
                        self.lines.push((now, format!("2507| line: slot {slot} port {port} sent a frame, address {address:02X} (+13), then {} bytes: {hex}", bytes.len())));
                        let frame = [&[address][..], &bytes].concat();
                        if followed { line::Record::Followed(frame) } else { line::Record::Frame(frame) }
                    }
                    LineOut::Leads(f) => line::Record::Signals(line::Signals { dtr: f.dtr, rts: f.rts, cts_down: false }),
                };
                if let Some(l) = self.line.as_mut().filter(|_| slot == LINE_SLOT && port == 0) {
                    l.out.push((sent.at, record));
                }
            }
        }
        self.exchange_line();
        for f in self.card.board.panel.take_frames().into_iter().filter(|f| f.from == From::Card) {
            let word = u32::from_be_bytes(f.bytes);
            let src = f.bytes[0] >= 0x05;
            self.lines.push((f.at, format!("2507| panel frame {word:08X}{}", if src { " (an SRC)" } else { "" })));
            // the card's own SRCs before the system's processor runs (its IPL's progress and
            // its failures) are the panel's too: at step 0, the system has retired nothing
            if src {
                self.events.push(BusEvent::Panel { step: step.unwrap_or(0), words: vec![word] });
            }
        }
    }

    /// One step of the card's, the system's side `system`.
    fn step_on(&mut self, system: &mut dyn System) -> Result<(), String> {
        self.operate();
        self.card.step(system).map(|_| ()).map_err(|s| format!("the 2507 stopped at {:06x}: {s:x?}", self.card.cpu.pc))
    }

    /// A message from the system on `port` (the operation block's twelve bytes): into the
    /// card's inbound ring, for the card's code to answer.
    pub fn message(&mut self, port: u8, data: &[u8; 12], io: &mut dyn BusIo) {
        self.deliver(port, data, true, io);
    }

    /// A message of the system's walk of the card as one of its I/O processors (bus unit 1's,
    /// not a service function of unit 0's): into the ring the same way, and nothing of the
    /// service functions' bookkeeping -- the last service function stays the last one the
    /// system sent the service processor, which the power-off and the clock's answer go by.
    pub fn iop_message(&mut self, port: u8, data: &[u8; 12], io: &mut dyn BusIo) {
        self.deliver(port, data, false, io);
    }

    fn deliver(&mut self, port: u8, data: &[u8; 12], service: bool, io: &mut dyn BusIo) {
        if service && port == MAINT_CLASS {
            self.last_service = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
            if data[3] == PROGRAMMED_IPL {
                // the IPL the system asks for ends its run: a clock setting it has not had its
                // answer to restores no rate (the machine sets the rate after the IPL exchange)
                self.rate_after_clock = None;
            }
            if data[3] == PROGRAMMED_IPL && self.rate() > 1 {
                // a stand-in's choice: from the system's request for a programmed IPL the card
                // runs at its own pace, as for a power-on's IPL exchange (its IPL code checks
                // its timer against its real-time clock, which keeps the machine's time); the
                // machine sets its rate again once the IPL exchange is done
                self.events.push(BusEvent::Line(format!("2507| step {} the system asks for a programmed IPL: the card runs at its own pace (rate 1, was {}) until the IPL exchange is done", io.steps(), self.rate())));
                self.pace(1);
            }
        }
        if service && port == MAINT_CLASS && data[3] == SET_CLOCK && self.rate() > 1 && self.rate_after_clock.is_none() {
            // a stand-in's choice, as for the programmed IPL: the card's delay loop is measured
            // against its real-time clock, which keeps the machine's time; at a faster pace the
            // loop ends before the clock's second does and the card's code reports the clock failed
            self.rate_after_clock = Some(self.rate());
            self.events.push(BusEvent::Line(format!("2507| step {} the system sets the card's clock: the card runs at its own pace (rate 1, was {}) until its answer", io.steps(), self.rate())));
            self.pace(1);
        }
        if port == TRANSPORT {
            self.traffic.to_card += 1;
        }
        self.events.push(BusEvent::Line(format!("2507| step {} -> card {port:02X} {}", io.steps(), hex(data))));
        self.ring_message(port, data, io);
    }

    /// The card's messages of this run went to the system now.
    fn note_posted(&mut self, io: &dyn BusIo) {
        self.posted_at = Some((io.time(), io.steps().get()));
    }

    /// The machine's time a message the system sends the card now is stamped with: the
    /// machine's time; but if that has not moved since the card's last message reached the
    /// system, the time the system's instructions since then took, at the processor's own time
    /// for one ([`INSN_US`]).  Under a reference clock (the host's) the processor's time of day
    /// may lead the reference only so far and then stands still while the system goes on
    /// executing, so an answer the system worked out over thousands of instructions could carry
    /// the very time of the card's message it answers, and reach the card's code a few of its
    /// instructions after its send.  While the time stands still every step is an instruction
    /// (the wait state passes time).  On the instruction clock the time never stands still
    /// across a step, and the stamp is the machine's time.  The machine's choice.
    fn sent_at(&mut self, io: &dyn BusIo) -> u64 {
        let now = io.time();
        let Some((t, step)) = self.posted_at else { return now };
        let work = io.steps().get().saturating_sub(step).saturating_mul(INSN_US * TOD_US);
        if t != now {
            if now.saturating_sub(t) < work {
                self.traffic.part_frozen += 1;
            }
            return now;
        }
        if work > 0 {
            self.traffic.extended += 1;
            self.traffic.extended_max = self.traffic.extended_max.max(work);
            self.traffic.extended_sum += u128::from(work);
        }
        now.saturating_add(work)
    }

    fn ring_message(&mut self, port: u8, data: &[u8; 12], io: &mut dyn BusIo) {
        let long = |at: usize| u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
        let at = self.sent_at(io);
        self.to_card.push_back((at, [u32::from(port), long(0), long(4), long(8)]));
        self.rung += 1;
        io.look_at_time(io.time());
    }

    /// A line for the run's trace, in its order among the card's events.
    pub fn say(&mut self, line: String) {
        self.events.push(BusEvent::Line(line));
    }

    /// Whether the trace still carries the requests one by one.
    fn traced(&self) -> bool {
        self.traffic.requests <= TRACED
    }

    /// A request of the system's to the card (`va` its operation block; `message` the request
    /// message's real address, `len` its length, `conn` the connection it names): the bus
    /// transport's request message to the card, C0 form 01 with the length at `+1`, the token
    /// (the message's real address) at `+4` and the connection at `+8`.  `waits`: the issuing
    /// task waits for the end (a synchronous request).  Its end is the card's Response.
    pub fn request(&mut self, va: VirtualAddress, message: u32, len: u16, conn: u32, waits: bool, io: &mut dyn BusIo) -> Result<(), NotYet> {
        let a = message as usize;
        let Some(id) = io.real().get(a + 0x0C..a + 0x10).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])) else {
            return Err(NotYet(format!("a request whose message ({message:#x}) is beyond main storage")));
        };
        self.pending.retain(|p| p.id != id);
        // A message longer than the 512-byte page it starts in is in pieces: the last element of
        // a piece (`88 00`, a length, an address) says where the rest is.  The card's code
        // refuses that element (C0 0x82, code 1111), as the 2617's does, so on the machine
        // something before it follows the link; what, is not known.  Here the card is given the
        // message whole, the link taken out (a fit, as for the 2617).
        let mut len = len;
        self.records.retain(|r| r.0 != message);
        if let Some(whole) = crate::lan_card::LanCard::joined(io.real(), a, usize::from(len)) {
            len = whole.len() as u16;
            if self.traced() {
                self.events.push(BusEvent::Line(format!("2507| step {} request {id:08x}: its message is in pieces, joined ({len:#x} bytes)", io.steps())));
            }
            self.records.push((message, whole));
            if self.records.len() > 16 {
                self.records.remove(0);
            }
        }
        self.traffic.requests += 1;
        if waits {
            self.traffic.waited += 1;
        }
        let mut d = [0u8; 12];
        d[1..3].copy_from_slice(&len.to_be_bytes());
        d[3] = TOKEN;
        d[4..8].copy_from_slice(&message.to_be_bytes());
        d[8..12].copy_from_slice(&conn.to_be_bytes());
        // the request's command (its first block's code), counted by connection
        let code = io.real().get(a + 0x1E..a + 0x20).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]));
        *self.traffic_by.entry((conn, code)).or_insert(0) += 1;
        if self.traced() || self.traffic.requests % SAMPLE_EVERY == 0 {
            let body = io.real().get(a..a + usize::from(len).min(0x100)).map_or(String::new(), hex);
            self.events.push(BusEvent::Line(format!("2507| step {} t {} µs card {} µs request {id:08x}{} -> card C0 {}: {body}", io.steps(), io.time() / (TOD_HZ / 1_000_000), self.card.now().ns() / 1000, if waits { " (its task waits)" } else { "" }, hex(&d))));
        }
        self.pending.push(Pending { id, va, message, waits, wire: d, sent: 0 });
        // A request on a connection whose group refuses requests waits for the group's
        // restart, behind those it refused (the group would refuse it too).
        if let Some(group) = self.conn_group.iter().find(|c| c.0 == conn).map(|c| c.1).filter(|g| self.full_groups.contains(g)) {
            self.traffic.held += 1;
            self.held.push((group, message));
            return Ok(());
        }
        self.send_request(message, io);
        Ok(())
    }

    /// The transport message of the pending request whose message is at `message` into the
    /// card's ring, again if it went before.
    fn send_request(&mut self, message: u32, io: &mut dyn BusIo) {
        let Some(i) = self.pending.iter().position(|p| p.message == message) else {
            return;
        };
        let wire = self.pending[i].wire;
        self.ring_message(TRANSPORT, &wire, io);
        self.pending[i].sent = self.rung;
    }

    /// The card refused the system's request `p`: its connection group `group` has no receive
    /// element free.  The request waits, with any later one on the group, for the group's
    /// restart ([`Card2507::restart`]); a request the group refused as it was before its last
    /// RestartQ goes again at once, behind that RestartQ.
    fn queue_full(&mut self, p: Pending, group: u8, data: &[u8; 12], io: &mut dyn BusIo) {
        self.traffic.queue_full += 1;
        let step = io.steps();
        let conn = u32::from_be_bytes([p.wire[8], p.wire[9], p.wire[10], p.wire[11]]);
        self.conn_group.retain(|c| c.0 != conn);
        self.conn_group.push((conn, group));
        let before_restart = self.restart_at.iter().any(|&(g, at)| g == group && p.sent < at);
        if before_restart && !self.full_groups.contains(&group) {
            if sampled(self.traffic.queue_full) {
                self.events.push(BusEvent::Line(format!("2507| step {step} <- card C0 {}: group {group:#04x} refused request {:08x} as it was before its RestartQ: sent again (refusal {})", hex(data), p.id, self.traffic.queue_full)));
            }
            self.send_request(p.message, io);
            return;
        }
        if !self.full_groups.contains(&group) {
            self.full_groups.push(group);
        }
        self.held.push((group, p.message));
        if sampled(self.traffic.queue_full) {
            self.events.push(BusEvent::Line(format!("2507| step {step} t {} µs card {} µs <- card C0 {}: group {group:#04x} (connection {conn:08x}) has no receive element free: request {:08x} waits for the group's restart (refusal {})", io.time() / (TOD_HZ / 1_000_000), self.card.now().ns() / 1000, hex(data), p.id, self.traffic.queue_full)));
        }
    }

    /// The card has a receive element free again for `group`: the system answers with a
    /// RestartQ for the group, then sends again what the group refused and held, in order.
    fn restart(&mut self, group: u8, data: &[u8; 12], io: &mut dyn BusIo) {
        self.traffic.restarts += 1;
        self.full_groups.retain(|g| *g != group);
        let mut d = [0u8; 12];
        d[3] = RESTART_Q;
        d[7] = group;
        self.ring_message(TRANSPORT, &d, io);
        self.restart_at.retain(|r| r.0 != group);
        self.restart_at.push((group, self.rung));
        let mut again = Vec::new();
        self.held.retain(|&(g, m)| {
            if g == group {
                again.push(m);
            }
            g != group
        });
        if sampled(self.traffic.restarts) {
            self.events.push(BusEvent::Line(format!("2507| step {} t {} µs card {} µs <- card C0 {}: group {group:#04x} has a receive element free: -> card C0 {} (RestartQ), then {} held request(s) again (restart {})", io.steps(), io.time() / (TOD_HZ / 1_000_000), self.card.now().ns() / 1000, hex(data), hex(&d), again.len(), self.traffic.restarts)));
        }
        for m in again {
            self.send_request(m, io);
        }
    }

    /// The system's requests the card has not ended.
    pub fn pending(&self) -> &[Pending] {
        &self.pending
    }

    /// The card's storage as command 03 reaches it ([`service_storage_at`]).
    pub fn read_storage(&self, at: usize, len: usize) -> Result<&[u8], NotYet> {
        let a = service_storage_at(at);
        let b = self.card.board.storage(a, len);
        if b.len() == len {
            Ok(b)
        } else {
            Err(NotYet(format!("command 03 reads {len:#x} bytes at {at:#06x}, past the card's storage")))
        }
    }

    pub fn write_storage(&mut self, at: usize, bytes: &[u8]) -> Result<(), NotYet> {
        let a = service_storage_at(at) as usize;
        match self.card.board.storage_mut().get_mut(a..a + bytes.len()) {
            Some(m) => {
                m.copy_from_slice(bytes);
                Ok(())
            }
            None => Err(NotYet(format!("command 03 writes {:#x} bytes at {at:#06x}, past the card's storage", bytes.len()))),
        }
    }

    /// Run the card up to the machine's time: the system's messages delivered as its code takes
    /// them, what it sends to the system posted, its panel's SRCs told, the system's power as the
    /// panel switches it.  A role not carried yet is held for [`Card2507::take_stop`].
    pub fn advance(&mut self, io: &mut dyn BusIo) {
        if self.stop.is_some() {
            return;
        }
        let from = self.card.now();
        let until = from.after(self.clock.due(io.time()));
        // The machine's time the card's time `from` stands for: a message the system sent later
        // than that reaches the card only when the card's run has come to the time it was sent
        // at, so the card's code runs on meanwhile, as it does while the system works on what it
        // sends (an answer is never taken before the system could have given it).
        let (base, rate) = (self.clock.ran_to().unwrap_or(io.time()), self.clock.rate());
        let mut sends = Vec::new();
        let mut moved = Vec::new();
        let mut stop = None;
        let mut reset = false;
        let mut traffic = self.traffic;
        // whatever changed the card since its last run ends a quiet stretch
        self.card.touched();
        while self.card.now() < until && stop.is_none() && !reset {
            if self.to_card.front().is_some_and(|m| self.card.now().since(from) >= sent_into_run(m.0, base, rate)) && self.takes_message() {
                if let Some((_, m)) = self.to_card.front().copied() {
                    if self.card.board.deliver(m) {
                        self.to_card.pop_front();
                    }
                }
            }
            self.operate();
            let mut bus = OnBus { io: &mut *io, sends: &mut sends, stop: &mut stop, traffic: &mut traffic, moved: &mut moved, records: &mut self.records, reset: &mut reset };
            let before = self.card.now();
            match self.card.step_quietly(&mut bus) {
                Ok(solstice_mfiop_2507::card::Stepped::Waiting) => traffic.waiting_ns += self.card.now().since(before),
                Ok(_) => {}
                Err(s) => stop = Some(NotYet(format!("the 2507 stopped at {:06x}: {s:x?}", self.card.cpu.pc))),
            }
        }
        self.traffic = traffic;
        // the panel run up to the card's time, for everything that looks at the card now
        self.card.touched();
        if let Some(NotYet(why)) = stop.take() {
            // where the card's code stood when it asked what the machine does not carry
            let c = &self.card.cpu;
            let regs = |r: &[u32; 8]| r.iter().map(|v| format!("{v:08x}")).collect::<Vec<_>>().join(" ");
            stop = Some(NotYet(format!("{why} (the card's processor at {:06x}, d {}, a {})", c.pc, regs(&c.d), regs(&c.a))));
        }
        self.clock.ran(self.card.now().since(from));
        if let Some(l) = self.keep_stored() {
            self.lines.push((self.card.now(), l));
        }
        let step = io.steps().get();
        self.frames(Some(step));
        let scsi = self.card.board.scsi.take_commands_done();
        for (_, target, cdb) in &scsi {
            self.count_storage(*target, cdb);
        }
        if let Err(e) = self.write_back() {
            stop.get_or_insert(e);
        }
        if self.traced() {
            for (_, target, cdb) in scsi {
                self.lines.push((self.card.now(), format!("2507| step {step} SCSI target {target}: command {}", hex(&cdb))));
            }
            for (into, at, n, first) in moved {
                let what = if n == usize::MAX { "REFUSED (beyond main storage)".to_string() } else if first.is_empty() || n >= 0x200 { format!("{n:#x} bytes") } else { format!("{n:#x} bytes: {}", hex(&first)) };
                self.lines.push((self.card.now(), format!("2507| step {step} bus channel {} main storage {at:08x}: {what}", if into { "->" } else { "<-" })));
            }
        }
        if !sends.is_empty() {
            self.note_posted(io);
        }
        for s in sends {
            self.posted(s, io);
        }
        if reset {
            self.reset_the_processor(io);
            return;
        }
        self.power(io);
        if self.traffic.requests >= self.summarised + SUMMARY_EVERY {
            self.summarised = self.traffic.requests;
            let t = &self.traffic;
            let line = format!(
                "2507| step {step} as the I/O processor: {} requests ({} waited for), {} ended, {} pending; {} of its own up; transport messages {} in, {} out; bus channel {} reads ({} bytes), {} writes ({} bytes), {} refused; {} requests refused for a full group, {} held for one, {} RestartQs; {} messages to the card stamped past the machine's time (by {} µs at most, {} µs on average), {} sent after a time that stood still part of the way; the card has run {} instructions and waited {} ms stopped for an interrupt, of {} ms of its time; its clock has slipped {} ms behind the machine's",
                t.requests, t.waited, t.ended, self.pending.len(), t.up, t.to_card, t.from_card, t.fetches, t.fetched, t.stores, t.stored, t.refused, t.queue_full, t.held, t.restarts, t.extended, t.extended_max / TOD_US, t.extended_sum / u128::from(t.extended.max(1)) / u128::from(TOD_US), t.part_frozen, self.card.cpu.count, t.waiting_ns / 1_000_000, self.card.now().ns() / 1_000_000, self.clock.slipped() / (TOD_HZ / 1000)
            );
            self.lines.push((self.card.now(), line));
            let by: Vec<String> = self.traffic_by.iter().map(|((conn, code), n)| format!("{conn:08x}/{code:04x} {n}")).collect();
            self.lines.push((self.card.now(), format!("2507| step {step} the requests by connection and command: {}", by.join(", "))));
        }
        if self.stop.is_none() {
            self.stop = stop;
        }
        for (_, l) in std::mem::take(&mut self.lines) {
            self.events.push(BusEvent::Line(l));
        }
        io.look_at_time(io.time() + self.next_look());
    }

    /// How soon the machine looks at the card again: soon while its processor runs, else at its
    /// devices' next event, at the latest [`LOOK`].
    fn next_look(&self) -> u64 {
        if !self.card.cpu.stopped || !self.to_card.is_empty() {
            return LOOK_BUSY;
        }
        let now = self.card.now();
        self.card.next_event().map_or(LOOK, |t| machine_time(t.since(now), self.clock.rate())).clamp(1, LOOK)
    }

    /// The system's power as the panel switches it: off after it was on is the end of the run's
    /// IPL (the card's code told the panel, at the system's power-off).
    fn power(&mut self, io: &mut dyn BusIo) {
        let on = self.card.board.panel.system_power();
        // After the system's power-off message (CE 0x4D) the card's program ends in STOP with
        // every interrupt masked, its panel's latch still on: the line that removes the
        // system's power is not derived (its program sets 403003 bit 5 only on one condition).
        // A stand-in's choice: that stop ends the system's power.
        let stopped = self.card.cpu.stopped && self.card.cpu.sr & 0x0700 == 0x0700;
        if self.system_power && on && stopped && self.last_service & 0xFF == u32::from(POWER_OFF) {
            // the card has told its panel (frame 04 80): the panel switches the power off itself
            let now = self.card.now();
            let since = *self.stopped_at.get_or_insert(now);
            if now.since(since) < PANEL_OFF_GRACE_NS {
                return;
            }
            let step = io.steps().get();
            self.events.push(BusEvent::Line(format!("2507| step {step} after the system's power-off message the card's processor has stopped with every interrupt masked: the system's power goes (a stand-in's choice; the panel shows |{}|)", self.display())));
            self.events.push(BusEvent::Takes { step, what: Takes::PowerOff, function: self.last_service });
            io.end_lap();
            self.system_power = false;
            return;
        }
        if self.system_power && !on {
            let step = io.steps().get();
            self.events.push(BusEvent::Line(format!("2507| step {step} the panel turns the system's power off (the last service function the system sent: {:08X})", self.last_service)));
            self.events.push(BusEvent::Takes { step, what: Takes::PowerOff, function: self.last_service });
            io.end_lap();
        }
        self.system_power = on;
    }

    /// The card's code reset the processor while the system ran (after the system's programmed
    /// IPL message, say): the system's run ends; the card waits for the machine to go on with
    /// the IPL exchange from this reset ([`Card2507::reset_pending`]).
    fn reset_the_processor(&mut self, io: &mut dyn BusIo) {
        let step = io.steps().get();
        self.reset_pending = true;
        self.events.push(BusEvent::Line(format!("2507| step {step} the card's code resets the processor (direct select FF; the last service function the system sent: {:08X}): the system's run ends, the card goes on with an IPL", self.last_service)));
        // what the card knew of the system's run is the old system's: the next system's router
        // is learnt from its own first asynchronous request, and its requests are its own
        self.rate_after_clock = None;
        self.request_queue = None;
        self.queue_missed = None;
        self.queue_set = 0;
        let (router, pending, held) = (self.router.take(), std::mem::take(&mut self.pending).len(), std::mem::take(&mut self.held_up).len());
        self.records.clear();
        // and its flow control: the new system's groups start open
        self.full_groups.clear();
        self.held.clear();
        self.conn_group.clear();
        self.restart_at.clear();
        self.events.push(BusEvent::Line(format!("2507| step {step} the old system's router ({}) forgotten; {pending} of its requests not ended, {held} of the card's own not sent, dropped", router.map_or("none".to_string(), |q| q.to_string()))));
        for (_, l) in std::mem::take(&mut self.lines) {
            self.events.push(BusEvent::Line(l));
        }
        self.events.push(BusEvent::Takes { step, what: Takes::Ipl, function: self.last_service });
        io.end_lap();
    }

    /// Whether the card's code reset the processor while the system ran and the IPL exchange
    /// is to go on from there; taken once.
    pub fn take_reset(&mut self) -> bool {
        std::mem::take(&mut self.reset_pending)
    }

    /// Whether the card's code reset the processor while the system ran.
    pub fn reset_pending(&self) -> bool {
        self.reset_pending
    }

    /// A message the card sent unit 0 while the system runs: to the system, or not yet.
    fn posted(&mut self, s: Send, io: &mut dyn BusIo) {
        if s.start == 0 && s.port & 0xFF == crate::prestart::SCAN {
            return self.scanned(s, io);
        }
        let step = io.steps();
        let (port, function) = ((s.port & 0xFF) as u8, (s.function & 0xFF) as u8);
        let mut data = [0u8; 12];
        data[0..4].copy_from_slice(&s.function.to_be_bytes());
        data[4..8].copy_from_slice(&s.data[0].to_be_bytes());
        data[8..12].copy_from_slice(&s.data[1].to_be_bytes());
        match (port, function) {
            // the card's answers in the system's walk of it as an I/O processor (CF 81 to CF 01,
            // CF 82 to a GLD, ...): from card position IOP_UNIT, as the system's walk expects them
            (IPL_CLASS, _) => {
                self.events.push(BusEvent::Line(format!("2507| step {step} <- card CF {}", hex(&data))));
                io.post(step, Inbound::Message { unit: 0, function, src: src_code(IPL_CLASS), ua: IOP_UNIT, data: Some(data) });
            }
            (MAINT_CLASS, crate::prestart::MAIN_STORAGE | crate::prestart::NOTICE) => {
                if self.stop.is_none() {
                    self.stop = Some(NotYet(format!("the card sends {} to the processor's microcode while the system runs", describe(&s))));
                }
            }
            (TRANSPORT, _) => self.transport(data, io),
            (MAINT_CLASS, f) if f == SET_CLOCK | 0x80 && self.rate_after_clock.is_some() => {
                // the rate it had; a programmed IPL asked for since has dropped it, and the
                // machine's own setting of the rate too
                let rate = self.rate_after_clock.take().unwrap_or(1);
                if self.rate() == 1 {
                    self.pace(rate);
                }
                self.events.push(BusEvent::Line(format!("2507| step {step} <- card {port:02X} {}: the clock set (status {:02X}); the card's rate {} again", hex(&data), data[2], self.rate())));
                io.post(step, Inbound::Message { unit: 0, function, src: src_code(port), ua: 0, data: Some(data) });
            }
            _ => {
                self.events.push(BusEvent::Line(format!("2507| step {step} <- card {port:02X} {}", hex(&data))));
                io.post(step, Inbound::Message { unit: 0, function, src: src_code(port), ua: 0, data: Some(data) });
            }
        }
    }

    /// A scan operation the card's code gives the processor while the system runs (a direct
    /// select of unit 0, port D9): the rings are the ones the IPL's diagnostics shift
    /// ([`crate::prestart`]), and the answer the same CE 0x63.  What a clock or reset control
    /// does to the running processor is not modelled: the control is taken, the system runs on
    /// until the card's code resets it.
    fn scanned(&mut self, s: Send, io: &mut dyn BusIo) {
        let step = io.steps();
        match self.scan.operate(s.data[0], s.data[1]) {
            Some((out, what)) => {
                self.events.push(BusEvent::Line(format!("2507| step {step} the card scans the running processor: {:08X} {:08X}: {what}", s.data[0], s.data[1])));
                let at = self.sent_at(io);
                self.to_card.push_back((at, [u32::from(MAINT_CLASS), u32::from(crate::prestart::SCAN_ANSWER), crate::prestart::SCAN_DONE, out]));
                io.look_at_time(io.time());
            }
            None => {
                if self.stop.is_none() {
                    self.stop = Some(NotYet(format!("the card sends {} while the system runs: a scan operation not carried", describe(&s))));
                }
            }
        }
    }

    /// A request of the card's own up to the router's `queue`.
    fn up(&mut self, queue: VirtualAddress, data: [u8; 12], io: &mut dyn BusIo) {
        self.traffic.up += 1;
        // the request's record, in main storage where the card wrote it: +1 its length
        let (at, len) = (u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize, usize::from(u16::from_be_bytes([data[1], data[2]])));
        let record = io.real().get(at..at + len.min(0x100)).map_or(String::new(), hex);
        let (queue, whose) = match self.request_queue(io) {
            Some((named, e)) => (named, format!("the queue table's entry {:02X}{:02X}", e[0], e[1])),
            None => (queue, "the router's".to_string()),
        };
        self.events.push(BusEvent::Line(format!("2507| step {} <- card C0 {}: a request of its own, to queue {queue} ({whose}): {record}", io.steps(), hex(&data))));
        io.post(io.steps(), Inbound::Request { queue, bus: 0, ua: IOP_UNIT, src: src_code(TRANSPORT), data });
    }

    /// The queue the system keeps for the card's own requests: the licensed internal code holds
    /// a table of its I/O queues at virtual [`QUEUE_TABLE`], 16-byte entries of a kind, a queue
    /// set and a queue (+2); a request block names its entry (+0x0C the kind, +0x0D the set),
    /// and the entry of kind 4x in the same set is the queue of the task that takes what the
    /// I/O processor sends on its own.  In V1 and V2 that is the queue the first asynchronous
    /// request names; V3's first requests come from an I/O manager with a queue of its own.
    /// None while the system has no table (or the card has seen no request's set): the queue
    /// it named last stands.
    /// A miss (a set with no such entry up to the table's end mark) is said once per set; the
    /// router's queue then stands.
    fn request_queue(&mut self, io: &mut dyn BusIo) -> Option<(VirtualAddress, [u8; 2])> {
        if self.queue_set == 0 {
            return self.request_queue;
        }
        let set = self.queue_set;
        let (mut at, mut entries, mut found, mut ended) = (0, 0, None, false);
        while found.is_none() && !ended && at < QUEUE_TABLE_MAX {
            let Ok(piece) = io.read(VirtualAddress::new(QUEUE_TABLE + at as u64), QUEUE_TABLE_PIECE) else { break };
            for e in piece.chunks_exact(16) {
                if e[0] == 0 && e[1] == 0 {
                    ended = true;
                    break;
                }
                entries += 1;
                if e[0] & 0xF0 == 0x40 && e[1] == set {
                    found = Some((VirtualAddress::new(e[2..8].iter().fold(0u64, |a, b| a << 8 | u64::from(*b))), [e[0], e[1]]));
                    break;
                }
            }
            at += QUEUE_TABLE_PIECE;
        }
        match found {
            Some(f) => {
                if self.request_queue != Some(f) {
                    self.events.push(BusEvent::Line(format!("2507| step {} the system's queue for the card's own requests: {} (its queue table's entry {:02X}{:02X})", io.steps(), f.0, f.1[0], f.1[1])));
                }
                self.request_queue = Some(f);
                self.queue_missed = None;
            }
            None if entries > 0 && self.queue_missed != Some(set) => {
                let end = if ended { "to its end mark" } else { "without an end mark" };
                self.events.push(BusEvent::Line(format!("2507| step {} the system's queue table has no request queue (kind 4x) for set {set:02X}: {entries} entries read {end}; the queue named before stands", io.steps())));
                self.queue_missed = Some(set);
            }
            None => {}
        }
        self.request_queue
    }

    /// The queue set a request block the system sends the card names (+0x0C its kind, +0x0D its
    /// set): the set whose request queue the card's own requests go to.  A change of set is said.
    pub fn name_queue_set(&mut self, kind: u8, set: u8, io: &dyn BusIo) {
        if set != 0 && set != self.queue_set {
            let was = if self.queue_set == 0 { String::new() } else { format!(" (was {:02X})", self.queue_set) };
            self.events.push(BusEvent::Line(format!("2507| step {} the system's requests to the card name queue set {set:02X}{was}, kind {kind:02X}", io.steps())));
            self.queue_set = set;
        }
    }

    /// The system's router is known: its queue, the one the system's first asynchronous request
    /// to the card names.  The card's own requests that waited for it go up now, in order.
    pub fn learn_router(&mut self, queue: VirtualAddress, io: &mut dyn BusIo) {
        if self.router.is_some() {
            return;
        }
        self.router = Some(queue);
        self.events.push(BusEvent::Line(format!("2507| step {} the system's router: queue {queue} (its first asynchronous request to the card)", io.steps())));
        for data in std::mem::take(&mut self.held_up) {
            self.up(queue, data, io);
        }
    }

    /// The card's own requests waiting for the system's router.
    pub fn held_up(&self) -> usize {
        self.held_up.len()
    }

    /// A bus-transport message of the card's as the system's I/O processor: a Response ends the
    /// request it names, a request of its own goes up to the router's queue, anything else is a
    /// message from card position [`IOP_UNIT`].
    fn transport(&mut self, data: [u8; 12], io: &mut dyn BusIo) {
        let step = io.steps();
        let be = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        let form = data[3];
        if form == RESPONSE || form == RESPONSE_42 {
            let id = be(&data[4..8]);
            if let Some(i) = self.pending.iter().position(|p| p.id == id) {
                let p = self.pending.remove(i);
                // its joined message, if the card never fetched it, ends with it
                self.records.retain(|r| r.0 != p.message);
                // the request's 16-byte reply (the extended status), where its message's +0x14
                // says
                let at = p.message as usize;
                let reply = io.real().get(at + 0x14..at + 0x18).map_or(0, be) as usize;
                let mut blob = [0u8; 16];
                if let Some(b) = io.real().get(reply..reply + 16) {
                    blob.copy_from_slice(b);
                }
                let status = be(&data[8..12]);
                self.traffic.ended += 1;
                if self.traced() || status != 0 {
                    self.events.push(BusEvent::Line(format!("2507| step {step} t {} µs card {} µs request {id:08x} ended by the card ({}), status {status:08x}, reply {}", io.time() / (TOD_HZ / 1_000_000), self.card.now().ns() / 1000, hex(&data[..4]), hex(&blob))));
                }
                let end = if p.waits { Inbound::SynchronousEnd { va: p.va, id, blob, status } } else { Inbound::RequestEnd { va: p.va, id, blob, status } };
                io.post(step, end);
                return;
            }
        }
        if form == REFUSED {
            let token = be(&data[4..8]);
            if let Some(p) = self.pending.iter().find(|p| p.message == token).copied() {
                if let Refusal::QueueFull { group } = Refusal::of(be(&data[8..12])) {
                    self.queue_full(p, group, &data, io);
                    return;
                }
                // the card refused a request of the system's for another reason: sending it
                // again fails again, and its task would wait for ever
                let at = p.message as usize;
                let len = io.real().get(at..at + 2).map_or(0, |b| usize::from(u16::from_be_bytes([b[0], b[1]])));
                let body = io.real().get(at..at + len.min(0x400)).map_or(String::new(), hex);
                if self.stop.is_none() {
                    self.stop = Some(NotYet(format!("the card refuses the system's request {:08x} (C0 {}): its message {body}", p.id, hex(&data))));
                }
                return;
            }
        }
        if form == QUEUE_AVAILABLE {
            self.restart(data[7], &data, io);
            return;
        }
        if form == TOKEN || form == REQUEST_UP {
            match self.router {
                Some(queue) => self.up(queue, data, io),
                None => {
                    // the router is learnt from the system's first asynchronous request to the
                    // card (its block names the router's queue): until then the card's own
                    // requests wait, in order, on the bus
                    let (at, len) = (u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize, usize::from(u16::from_be_bytes([data[1], data[2]])));
                    let record = io.real().get(at..at + len.min(0x100)).map_or(String::new(), hex);
                    self.events.push(BusEvent::Line(format!("2507| step {step} <- card C0 {}: a request of its own; it waits for the system's router to be known ({} waiting): {record}", hex(&data), self.held_up.len() + 1)));
                    self.held_up.push(data);
                }
            }
            return;
        }
        self.traffic.from_card += 1;
        let note = if form == RESPONSE || form == RESPONSE_42 { " (a Response naming no request the system has pending)" } else { "" };
        self.events.push(BusEvent::Line(format!("2507| step {step} <- card C0 {}{note}", hex(&data))));
        io.post(step, Inbound::Message { unit: 0, function: form, src: src_code(TRANSPORT), ua: IOP_UNIT, data: Some(data) });
    }
}

impl CardSide for Card2507 {
    fn now(&self) -> Time {
        self.card.now()
    }

    fn step(&mut self, unit0: &mut dyn System) -> Result<(), String> {
        let r = self.step_on(unit0);
        if !self.card.board.panel.frames.is_empty() {
            self.frames(None);
        }
        r
    }

    fn storage(&self, at: u32, len: usize) -> Option<&[u8]> {
        let b = self.card.board.storage(at, len);
        (b.len() == len).then_some(b)
    }

    fn storage_mut(&mut self, at: u32, len: usize) -> Option<&mut [u8]> {
        self.card.board.storage_mut().get_mut(at as usize..at as usize + len)
    }

    fn takes_message(&mut self) -> bool {
        self.card.board.mailbox.read(mailbox::EVENTS, solstice_cpu_m68k::Size::Word).is_ok_and(|e| e as u16 & mailbox::CAME == 0)
    }

    fn deliver(&mut self, message: [u32; 4]) -> bool {
        self.card.board.deliver(message)
    }

    fn take_lines(&mut self) -> Vec<(Time, String)> {
        Card2507::take_lines(self)
    }
}

#[cfg(test)]
mod tests {
    /// A tape image's closing pair of tape marks is one mark on the cartridge; a mark alone,
    /// and a pair inside the data, stay.
    #[test]
    fn an_images_second_closing_tape_mark_is_not_on_the_cartridge() {
        use solstice_mfiop_2507::tape::Record::{Data, Filemark};
        let d = || Data(vec![1, 2, 3]);
        assert_eq!(super::recorded(vec![d(), Filemark, Filemark]), [d(), Filemark]);
        assert_eq!(super::recorded(vec![d(), Filemark]), [d(), Filemark]);
        assert_eq!(super::recorded(vec![Filemark, Filemark, d(), Filemark, Filemark]), [Filemark, Filemark, d(), Filemark]);
        assert!(super::recorded(Vec::new()).is_empty());
    }

    use super::*;
    use solstice_cpu_m68k::Size;
    use solstice_mfiop_2507::nvram::STORE;

    /// A selection the card's panel cannot make at its keylock is refused when asked, and the
    /// keylock and IPL type asked of a running machine are planned at the card's panel.
    #[test]
    fn the_operators_selections_reach_the_cards_panel_or_are_refused() {
        let mut card = blank_card();
        card.card.board.panel.set_keylock(Keylock::Normal);
        assert!(card.select_function(21).unwrap_err().contains("Manual"));
        assert!(card.select_function(0).is_err());
        assert!(card.panel_selection(None, Some(3)).unwrap_err().contains("Manual"));
        assert!(card.operator.is_empty(), "nothing planned for a refusal");
        let said = card.panel_selection(Some(true), Some(3)).unwrap();
        assert!(said.contains("Manual") && said.contains("type D"), "{said}");
        assert!(card.select_function(21).is_ok(), "the keylock turned first");
        // the main storage dump is refused at any keylock, before anything is planned
        let planned = card.operator.len();
        assert!(card.select_function(MAIN_STORAGE_DUMP).unwrap_err().contains("D9"));
        assert_eq!(card.operator.len(), planned);
        let ops: Vec<Operator> = card.operator.iter().map(|o| o.1).collect();
        assert!(ops.contains(&Operator::Keylock(Keylock::Manual)) && ops.contains(&Operator::Type(3)), "{ops:?}");
    }

    /// What the system writes on an own-code machine's cartridge reaches the tape image: as it
    /// runs, and what is written after the last look when the cartridge comes out.
    #[test]
    fn the_systems_writes_reach_the_tape_image() {
        use solstice_mfiop_2507::scsi::Target;
        use solstice_mfiop_2507::tape::Record::{Data, Filemark};
        let path = std::env::temp_dir().join(format!("solstice-2507-write-back-{}.tap", std::process::id()));
        let simh = |r: &[u8]| [&(r.len() as u32).to_le_bytes()[..], r, &(r.len() as u32).to_le_bytes()[..]].concat();
        std::fs::write(&path, [simh(b"VOL1"), vec![0; 4], vec![0; 4]].concat()).expect("the image");
        let mut card = blank_card();
        card.attach_tape(Some(tape_file(&path).expect("loaded")));
        let run = |card: &mut Card2507, cdb: [u8; 10], out: &[u8]| {
            let tape = card.card.board.scsi.target_mut(TAPE_TARGET).and_then(|t| t.as_tape()).expect("the tape unit");
            tape.execute(&cdb, out)
        };
        for _ in 0..2 {
            run(&mut card, [0; 10], &[]); // the unit attention after the load, taken
        }
        run(&mut card, [0x11, 3, 0, 0, 0, 0, 0, 0, 0, 0], &[]); // to the end of data
        run(&mut card, [0x0A, 0, 0, 0, 5, 0, 0, 0, 0, 0], &[7; 5]);
        run(&mut card, [0x10, 0, 0, 0, 1, 0, 0, 0, 0, 0], &[]);
        card.write_back().expect("written back");
        let on_image = |p: &Path| tape_file(p).expect("read back").0.records;
        assert_eq!(on_image(&path), [Data(b"VOL1".to_vec()), Filemark, Data(vec![7; 5]), Filemark]);
        // written over from the second record, then the cartridge taken out before a look
        run(&mut card, [0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[]);
        run(&mut card, [0x11, 1, 0, 0, 1, 0, 0, 0, 0, 0], &[]); // past the first mark
        run(&mut card, [0x0A, 0, 0, 0, 3, 0, 0, 0, 0, 0], &[8; 3]);
        card.change_cartridge(None).expect("taken out");
        // the image closes itself with its double mark, which reads back as the file's mark
        assert_eq!(on_image(&path), [Data(b"VOL1".to_vec()), Filemark, Data(vec![8; 3]), Filemark]);
        let _ = std::fs::remove_file(&path);
    }

    /// Writes the host refuses are named, and stay to be written: the operator's change of the
    /// cartridge is refused each time it is tried, and once the image takes writes again it has
    /// what the system wrote.
    #[test]
    fn writes_that_do_not_reach_the_tape_image_are_kept_until_they_do() {
        use solstice_mfiop_2507::scsi::{Status, Target};
        use solstice_mfiop_2507::tape::Record::{Data, Filemark};
        let path = std::env::temp_dir().join(format!("solstice-2507-write-refused-{}.tap", std::process::id()));
        std::fs::write(&path, []).expect("the image");
        let writable = std::fs::metadata(&path).expect("the image").permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&path, read_only).expect("made read-only");
        // the image opened for reading only, behind a cartridge the system may write on
        let (mut cartridge, medium) = tape_file(&path).expect("loaded");
        std::fs::set_permissions(&path, writable).expect("made writable");
        if !cartridge.write_protected {
            let _ = std::fs::remove_file(&path);
            return; // a user the host refuses nothing (root)
        }
        cartridge.write_protected = false;
        let mut card = blank_card();
        card.attach_tape(Some((cartridge, medium)));
        let tape = card.card.board.scsi.target_mut(TAPE_TARGET).and_then(|t| t.as_tape()).expect("the tape unit");
        for _ in 0..2 {
            tape.execute(&[0; 10], &[]); // the unit attention after the load, taken
        }
        assert_eq!(tape.execute(&[0x0A, 0, 0, 0, 5, 0, 0, 0, 0, 0], &[7; 5]).status, Status::Good);
        assert_eq!(tape.execute(&[0x10, 0, 0, 0, 1, 0, 0, 0, 0, 0], &[]).status, Status::Good);
        for _ in 0..2 {
            let e = card.change_cartridge(None).expect_err("the writes are not on the image").to_string();
            assert!(e.contains("could not reach the tape image") && e.contains(&path.display().to_string()), "{e}");
        }
        assert_eq!(std::fs::read(&path).expect("the image"), [0u8; 0]);
        // the host takes writes again
        card.tape_medium = Some(tape_file(&path).expect("loaded").1);
        card.change_cartridge(None).expect("taken out");
        assert_eq!(tape_file(&path).expect("read back").0.records, [Data(vec![7; 5]), Filemark]);
        let _ = std::fs::remove_file(&path);
    }

    /// A WRITE of no bytes writes nothing; one given fewer bytes than it covers is refused and
    /// writes nothing.
    #[test]
    fn a_write_of_nothing_or_of_too_few_bytes_records_nothing() {
        use solstice_mfiop_2507::scsi::{Status, Target};
        let mut tape = Tape::new(tape_identity());
        tape.load(Cartridge::default());
        tape.execute(&[0; 10], &[]);
        assert_eq!(tape.execute(&[0x0A, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[]).status, Status::Good);
        assert_eq!(tape.execute(&[0x0A, 0, 0, 0, 4, 0, 0, 0, 0, 0], &[1, 2]).status, Status::CheckCondition);
        assert!(tape.cartridge().expect("loaded").records.is_empty());
        // and a SPACE back over what is not there stays put
        assert_eq!(tape.execute(&[0x11, 0, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0, 0], &[]).status, Status::CheckCondition);
    }

    fn blank_card() -> Card2507 {
        Card2507::with_rom_image(&[0; 0x1_0000], Some(&[0; 0x2000])).expect("a card")
    }

    /// The processor as the bus reaches it, for the tests: main storage, what was posted, a
    /// task that waits or not.
    struct FakeIo {
        real: Vec<u8>,
        posted: Vec<Inbound>,
        waits: bool,
        lapped: bool,
        time: u64,
        steps: u64,
    }

    impl FakeIo {
        fn new() -> FakeIo {
            FakeIo { real: vec![0; 0x1_0000], posted: Vec::new(), waits: true, lapped: false, time: 0, steps: 100 }
        }
        fn put(&mut self, at: usize, bytes: &[u8]) {
            self.real[at..at + bytes.len()].copy_from_slice(bytes);
        }
    }

    impl BusIo for FakeIo {
        fn steps(&self) -> solstice_cpu_impi::address::Step {
            solstice_cpu_impi::address::Step(self.steps)
        }
        fn time(&self) -> u64 {
            self.time
        }
        fn translate(&mut self, va: VirtualAddress) -> Result<RealAddress, solstice_cpu_impi::system::Access> {
            Ok(RealAddress::new(va.bits() as u32))
        }
        fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, solstice_cpu_impi::system::Access> {
            let a = va.bits() as usize;
            Ok(self.real.get(a..a + n).map_or_else(|| vec![0; n], <[u8]>::to_vec))
        }
        fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), solstice_cpu_impi::system::Access> {
            self.put(va.bits() as usize, data);
            Ok(())
        }
        fn real(&self) -> &[u8] {
            &self.real
        }
        fn dma(&mut self, real: RealAddress, data: &[u8]) {
            self.put(real.index(), data);
        }
        fn post(&mut self, _: solstice_cpu_impi::address::Step, what: Inbound) {
            self.posted.push(what);
        }
        fn complete(&mut self, what: Inbound) -> Result<(), solstice_cpu_impi::system::Access> {
            self.posted.push(what);
            Ok(())
        }
        fn suspend(&mut self, _: VirtualAddress) -> Result<solstice_cpu_impi::system::Suspended, solstice_cpu_impi::system::Access> {
            Ok(if self.waits { solstice_cpu_impi::system::Suspended::Waiting } else { solstice_cpu_impi::system::Suspended::Running })
        }
        fn tracing(&self) -> bool {
            false
        }
        fn event(&mut self, _: &str) {}
        fn look_at(&mut self, _: solstice_cpu_impi::address::Step) {}
        fn step_at(&self, _: u64) -> solstice_cpu_impi::address::Step {
            solstice_cpu_impi::address::Step(101)
        }
        fn end_lap(&mut self) {
            self.lapped = true;
        }
    }

    /// A request message at 0x1000: length 0x20, connection `conn`, id `id`, its reply area
    /// at 0x2000 holding sixteen bytes the card left there.
    fn request_message(io: &mut FakeIo, conn: u32, id: u32) {
        io.put(0x1000, &[0, 0x20, 0, 1]);
        io.put(0x1004, &conn.to_be_bytes());
        io.put(0x100C, &id.to_be_bytes());
        io.put(0x1014, &0x2000u32.to_be_bytes());
        io.put(0x2000, &[0x00, 0x1E, 0x10, 0xBA, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9]);
    }

    fn words(w: [u32; 3]) -> [u8; 12] {
        let mut d = [0u8; 12];
        for (k, x) in w.iter().enumerate() {
            d[4 * k..4 * k + 4].copy_from_slice(&x.to_be_bytes());
        }
        d
    }

    #[test]
    fn a_request_goes_to_the_card_as_its_token_and_the_cards_response_ends_the_tasks_wait() {
        let mut card = blank_card();
        let mut io = FakeIo::new();
        request_message(&mut io, 0xFFFF_FFFF, 0xE190);
        let va = VirtualAddress::new(0x3000);
        card.request(va, 0x1000, 0x20, 0xFFFF_FFFF, true, &mut io).unwrap();
        assert_eq!(card.to_card.back().map(|m| m.1), Some([0xC0, 0x0000_2001, 0x1000, 0xFFFF_FFFF]), "C0 form 01: the length, the token, the connection");
        assert_eq!((card.pending().len(), card.traffic.requests, card.traffic.waited), (1, 1, 1));
        // a Response naming another request is a message, and ends nothing
        card.transport(words([0x0000_8002, 0x0BAD, 0]), &mut io);
        assert!(matches!(io.posted[..], [Inbound::Message { ua: IOP_UNIT, function: 0x02, .. }]));
        assert_eq!(card.pending().len(), 1);
        // the card's Response: the end of the wait, with the reply the card stored
        card.transport(words([0x0000_8002, 0xE190, 0]), &mut io);
        let blob = [0x00, 0x1E, 0x10, 0xBA, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9];
        assert_eq!(io.posted.last(), Some(&Inbound::SynchronousEnd { va, id: 0xE190, blob, status: 0 }));
        assert!(card.pending().is_empty());
        // an asynchronous one ends with the op-end on its queue
        card.request(va, 0x1000, 0x20, 0x001E_10BA, false, &mut io).unwrap();
        card.transport(words([0x0000_0002, 0xE190, 0x0301_0000]), &mut io);
        assert_eq!(io.posted.last(), Some(&Inbound::RequestEnd { va, id: 0xE190, blob, status: 0x0301_0000 }));
        assert_eq!(card.traffic.ended, 2);
        // a message beyond main storage is not sent
        assert!(card.request(va, 0xFFF8, 0x20, 0, false, &mut io).is_err());
    }

    #[test]
    fn a_message_reaches_the_card_no_earlier_than_the_card_time_it_was_sent_at() {
        let us = TOD_HZ / 1_000_000;
        for pace in [1u64, 4] {
            let rate = NS_PER_SECOND * pace;
            // sent d of the machine's time after the run's start: not before d * pace of card time
            for d in [0u64, 1, 10, 250, 100_000] {
                assert_eq!(sent_into_run(1_000 * us + d * us, 1_000 * us, rate), d * 1_000 * pace);
            }
            // sent before the run's start, or within time the card slipped: at the start
            assert_eq!(sent_into_run(10 * us, 1_000 * us, rate), 0);
        }
        // in order: the ring takes them front first, each when its time has come
        let mut card = blank_card();
        let mut io = FakeIo::new();
        io.time = 5 * us;
        card.message(MAINT_CLASS, &[0, 0, 0, 0x4A, 0, 0, 0, 1, 0, 0, 0, 0], &mut io);
        card.message(TRANSPORT, &[0, 0, 0, 0x0F, 0, 0, 0, 3, 0, 0, 0, 0], &mut io);
        io.time = 7 * us;
        card.message(TRANSPORT, &[0, 0, 0, 0x0D, 0, 0, 0, 3, 0, 0, 0, 0], &mut io);
        assert_eq!(card.to_card.iter().map(|m| (m.0, m.1[1] & 0xFF)).collect::<Vec<_>>(), vec![(5 * us, 0x4A), (5 * us, 0x0F), (7 * us, 0x0D)]);
    }

    #[test]
    fn an_answer_worked_out_while_the_machines_time_stood_still_reaches_the_card_after_that_work() {
        let us = TOD_HZ / 1_000_000;
        for pace in [1u64, 4] {
            let rate = NS_PER_SECOND * pace;
            for n in [1u64, 10, 4_133] {
                let mut card = blank_card();
                let mut io = FakeIo::new();
                io.time = 1_000 * us;
                // the card's run reached the machine's time and its message went to the system
                card.note_posted(&io);
                let base = io.time;
                // the system executes n instructions with the machine's time standing still,
                // then answers
                io.steps += n;
                card.message(TRANSPORT, &[0, 0, 0, 0x07, 0, 0, 0xE0, 0, 0, 0, 0, 0x28], &mut io);
                let at = card.to_card.back().map(|m| m.0).unwrap();
                assert_eq!(at, io.time + n * INSN_US * TOD_US);
                assert!(sent_into_run(at, base, rate) >= n * INSN_US * 1_000 * pace, "{n} instructions at pace {pace}");
            }
        }
        // the machine's time moved since the card's message: the stamp is the machine's time
        let mut card = blank_card();
        let mut io = FakeIo::new();
        io.time = 1_000 * us;
        card.note_posted(&io);
        io.steps += 50_000;
        io.time += 3 * us;
        card.message(TRANSPORT, &[0, 0, 0, 0x07, 0, 0, 0xE0, 0, 0, 0, 0, 0x28], &mut io);
        assert_eq!(card.to_card.back().map(|m| m.0), Some(io.time));
        // nothing posted yet: the machine's time
        let mut card = blank_card();
        card.message(TRANSPORT, &[0, 0, 0, 0x0E, 0, 0, 0, 0, 0, 0, 0, 0], &mut io);
        assert_eq!(card.to_card.back().map(|m| m.0), Some(io.time));
    }

    #[test]
    fn a_request_refused_for_a_full_group_waits_for_the_groups_restart_and_goes_again() {
        let mut card = blank_card();
        let mut io = FakeIo::new();
        let va = VirtualAddress::new(0x3000);
        let conn = 0x001D_E68C;
        request_message(&mut io, conn, 0x1000);
        card.request(va, 0x1000, 0x20, conn, true, &mut io).unwrap();
        let first = [0xC0, 0x0000_2001, 0x1000, conn];
        assert_eq!(card.to_card.pop_back().map(|m| m.1), Some(first));
        // the card refuses it: group 3 has no receive element free; nothing ends, nothing stops
        card.transport(words([0x0000_0082, 0x1000, 0x3001_0300]), &mut io);
        assert!(io.posted.is_empty() && card.stop.is_none());
        assert_eq!((card.pending().len(), card.traffic.queue_full), (1, 1));
        // a later request on the group's connection is held, not sent
        io.put(0x4000, &[0, 0x20, 0, 1]);
        io.put(0x4004, &conn.to_be_bytes());
        io.put(0x400C, &0x4000u32.to_be_bytes());
        card.request(va, 0x4000, 0x20, conn, false, &mut io).unwrap();
        assert!(card.to_card.is_empty());
        assert_eq!(card.traffic.held, 1);
        // a request on another connection goes
        io.put(0x5000, &[0, 0x20, 0, 1]);
        io.put(0x500C, &0x5000u32.to_be_bytes());
        card.request(va, 0x5000, 0x20, 0x001D_514C, false, &mut io).unwrap();
        assert_eq!(card.to_card.pop_back().map(|m| m.1[2]), Some(0x5000));
        // the group has an element free: the RestartQ, then both again, in order
        card.transport(words([0x0000_000F, 0x0000_0003, 0]), &mut io);
        assert_eq!(card.to_card.iter().map(|m| (m.1[1], m.1[2])).collect::<Vec<_>>(), vec![(0x0000_000D, 3), (0x0000_2001, 0x1000), (0x0000_2001, 0x4000)]);
        assert_eq!(card.traffic.restarts, 1);
        assert!(io.posted.is_empty() && card.stop.is_none());
        // a refusal of a request that went before the group's RestartQ: sent again at once
        card.to_card.clear();
        card.pending[0].sent = 0;
        card.transport(words([0x0000_0082, 0x1000, 0x3001_0300]), &mut io);
        assert_eq!(card.to_card.back().map(|m| m.1), Some(first));
        // another kind of refusal still stops the run
        card.transport(words([0x0000_0082, 0x4000, 0x3122_0000]), &mut io);
        assert!(card.stop.is_some());
    }

    /// A request message in pieces: 0x18 bytes at 0x11E0 up to its link at 0x11F8, the rest (0x18
    /// bytes) at 0x3000; 0x38 bytes as the system counts them, the link with them.
    fn message_in_pieces(io: &mut FakeIo, id: u32) {
        io.put(0x11E0, &[0, 0x38, 0, 1, 0xFF, 0xFF, 0xFF, 0xFF]);
        io.put(0x11EC, &id.to_be_bytes());
        io.put(0x11F4, &0x2000u32.to_be_bytes());
        io.put(0x11F8, &[0x88, 0, 0, 0x18, 0, 0, 0x30, 0]);
        io.put(0x3000, &[0x5A; 0x18]);
    }

    #[test]
    fn a_joined_message_answers_only_the_cards_fetch_of_it_and_never_a_later_one_from_that_storage() {
        let mut card = blank_card();
        let mut io = FakeIo::new();
        let va = VirtualAddress::new(0x3000);
        let fetch = |card: &mut Card2507, io: &mut FakeIo| {
            let (mut sends, mut stop, mut traffic, mut moved, mut reset) = (Vec::new(), None, Traffic::default(), Vec::new(), false);
            let mut bus = OnBus { io, sends: &mut sends, stop: &mut stop, traffic: &mut traffic, moved: &mut moved, records: &mut card.records, reset: &mut reset };
            let mut got = [0u8; 0x30];
            assert!(bus.fetch(0x11E0, &mut got));
            got
        };
        // the card's fetch of the message gets it whole, the link taken out
        message_in_pieces(&mut io, 0xE190);
        card.request(va, 0x11E0, 0x38, 0xFFFF_FFFF, true, &mut io).unwrap();
        let got = fetch(&mut card, &mut io);
        assert_eq!((got[1], got[0x18]), (0x30, 0x5A), "joined");
        // a second fetch from there is main storage's: the link is still in it
        let got = fetch(&mut card, &mut io);
        assert_eq!((got[1], got[0x18]), (0x38, 0x88), "main storage");
        // a request that ends before the card fetches its message takes its joined copy with it:
        // the storage it stood in, reused for data, is read as it is
        card.request(va, 0x11E0, 0x38, 0xFFFF_FFFF, true, &mut io).unwrap();
        card.transport(words([0x0000_8002, 0xE190, 0]), &mut io);
        io.put(0x11E0, &[0xD7; 0x20]);
        assert_eq!(fetch(&mut card, &mut io), {
            let mut b = [0xD7u8; 0x30];
            b[0x20..].fill(0);
            b
        });
    }

    #[test]
    fn the_cards_own_request_goes_up_to_the_router_and_its_other_messages_come_from_its_position() {
        let mut card = blank_card();
        let mut io = FakeIo::new();
        // a storage request: a message from card position 1
        card.transport(words([0x0000_0006, 0x0000_1000, 0x0000_0200]), &mut io);
        assert_eq!(io.posted, vec![Inbound::Message { unit: 0, function: 0x06, src: src_code(TRANSPORT), ua: IOP_UNIT, data: Some(words([6, 0x1000, 0x200])) }]);
        // a request of its own before the router is known waits for it
        card.transport(words([0x0000_0081, 0x0040_0000, 0x0000_0100]), &mut io);
        assert_eq!((io.posted.len(), card.held_up()), (1, 1));
        assert_eq!(card.take_stop(), None);
        let queue = VirtualAddress::new(0x8000_0006_4E80);
        card.learn_router(queue, &mut io);
        assert_eq!(io.posted.last(), Some(&Inbound::Request { queue, bus: 0, ua: IOP_UNIT, src: src_code(TRANSPORT), data: words([0x81, 0x40_0000, 0x100]) }));
        assert_eq!(card.held_up(), 0);
        // from then on at once
        card.transport(words([0x0000_0081, 0x0040_0400, 0x0000_0100]), &mut io);
        assert_eq!(io.posted.len(), 3);
        assert_eq!((card.traffic.up, card.traffic.from_card), (2, 1));
    }

    #[test]
    fn the_cards_own_request_goes_to_the_queue_the_systems_queue_table_names() {
        // the table in "virtual" storage the fake reads as real: a reply queue and a request
        // queue for set 1, a request queue for set 2
        let mut io = FakeIo::new();
        io.real = vec![0; QUEUE_TABLE as usize + 0x100];
        let t = QUEUE_TABLE as usize;
        io.real[t..t + 8].copy_from_slice(&[0x01, 0x01, 0xA0, 0x00, 0x77, 0x00, 0x29, 0x00]);
        io.real[t + 16..t + 24].copy_from_slice(&[0x41, 0x01, 0xA0, 0x00, 0x77, 0x00, 0x21, 0x00]);
        io.real[t + 32..t + 40].copy_from_slice(&[0x41, 0x02, 0xA0, 0x01, 0x2B, 0x00, 0x01, 0x00]);
        let mut card = blank_card();
        let first = VirtualAddress::new(0xA000_7700_2900);
        card.learn_router(first, &mut io);
        // no request's set seen yet: the first asynchronous request's queue
        card.transport(words([0x0000_0081, 0x0040_0000, 0x0000_0102]), &mut io);
        assert_eq!(io.posted.last(), Some(&Inbound::Request { queue: first, bus: 0, ua: IOP_UNIT, src: src_code(TRANSPORT), data: words([0x81, 0x40_0000, 0x102]) }));
        card.name_queue_set(0x01, 1, &io);
        card.transport(words([0x0000_0081, 0x0040_0400, 0x0000_0102]), &mut io);
        let named = VirtualAddress::new(0xA000_7700_2100);
        assert_eq!(io.posted.last(), Some(&Inbound::Request { queue: named, bus: 0, ua: IOP_UNIT, src: src_code(TRANSPORT), data: words([0x81, 0x40_0400, 0x102]) }));
        assert!(card.events.iter().any(|e| matches!(e, BusEvent::Line(l) if l.contains("to queue A00077002100 (the queue table's entry 4101)"))));
    }

    #[test]
    fn the_queue_table_is_read_to_its_end_mark_and_a_set_without_an_entry_is_said_once() {
        // 20 reply-queue entries, then set 3's request queue past the first 16
        let mut io = FakeIo::new();
        io.real = vec![0; QUEUE_TABLE as usize + 0x400];
        let t = QUEUE_TABLE as usize;
        for i in 0..20 {
            io.real[t + 16 * i..t + 16 * i + 8].copy_from_slice(&[0x01, 0x03, 0xA0, 0x00, 0x77, 0x00, 0x29, i as u8]);
        }
        io.real[t + 16 * 20..t + 16 * 20 + 8].copy_from_slice(&[0x41, 0x03, 0xA0, 0x01, 0x2D, 0x00, 0x01, 0x00]);
        let mut card = blank_card();
        let router = VirtualAddress::new(0x8000_0006_4040);
        card.learn_router(router, &mut io);
        card.name_queue_set(0x01, 3, &io);
        card.transport(words([0x0000_0081, 0x0040_0000, 0x0000_0102]), &mut io);
        assert_eq!(io.posted.last(), Some(&Inbound::Request { queue: VirtualAddress::new(0xA001_2D00_0100), bus: 0, ua: IOP_UNIT, src: src_code(TRANSPORT), data: words([0x81, 0x40_0000, 0x102]) }));
        // set 4 has no request queue: the one named before stands, and the miss is said once
        card.name_queue_set(0x01, 4, &io);
        card.transport(words([0x0000_0081, 0x0040_0400, 0x0000_0102]), &mut io);
        card.transport(words([0x0000_0081, 0x0040_0800, 0x0000_0102]), &mut io);
        assert_eq!(io.posted.last(), Some(&Inbound::Request { queue: VirtualAddress::new(0xA001_2D00_0100), bus: 0, ua: IOP_UNIT, src: src_code(TRANSPORT), data: words([0x81, 0x40_0800, 0x102]) }));
        let said = |what: &str| card.events.iter().filter(|e| matches!(e, BusEvent::Line(l) if l.contains(what))).count();
        assert_eq!(said("no request queue (kind 4x) for set 04: 21 entries read to its end mark"), 1);
        assert_eq!(said("name queue set 04 (was 03)"), 1);
    }

    #[test]
    fn a_reset_of_the_processor_by_the_card_ends_the_systems_run_and_is_kept_for_the_next_ipl() {
        let mut io = FakeIo::new();
        let (mut sends, mut stop, mut traffic, mut moved, mut reset) = (Vec::new(), None, Traffic::default(), Vec::new(), false);
        let mut bus = OnBus { io: &mut io, sends: &mut sends, stop: &mut stop, traffic: &mut traffic, moved: &mut moved, records: &mut Vec::new(), reset: &mut reset };
        let answer = bus.send(Send { start: 0, unit: 0, port: crate::prestart::RESET, function: 0x8000, data: [0, 0] });
        assert_eq!(answer, Answer::Completed { status: 0, reply: [0, 0] });
        assert!(reset && stop.is_none());
        let mut card = blank_card();
        card.reset_the_processor(&mut io);
        assert!(io.lapped, "the system's run ends");
        assert!(card.events.iter().any(|e| matches!(e, BusEvent::Takes { what: Takes::Ipl, .. })));
        assert!(card.reset_pending());
        assert!(card.take_reset());
        assert!(!card.take_reset(), "taken once");
        // the old system's router is forgotten: the card's own requests wait for the new one's
        let mut card = blank_card();
        let queue = VirtualAddress::new(0x8000_0006_4E80);
        card.learn_router(queue, &mut io);
        card.reset_the_processor(&mut io);
        card.transport(words([0x0000_0081, 0x0040_0000, 0x0000_0100]), &mut io);
        assert_eq!(card.held_up(), 1, "held for the new system's router");
    }

    #[test]
    fn a_direct_select_to_another_unit_finds_nobody_while_the_system_runs() {
        let mut io = FakeIo::new();
        let (mut sends, mut stop, mut traffic, mut moved, mut reset) = (Vec::new(), None, Traffic::default(), Vec::new(), false);
        let mut bus = OnBus { io: &mut io, sends: &mut sends, stop: &mut stop, traffic: &mut traffic, moved: &mut moved, records: &mut Vec::new(), reset: &mut reset };
        assert_eq!(bus.send(Send { start: 0, unit: 31, port: 0xFF, function: 0, data: [0, 0] }), Answer::NoUnit);
        assert!(stop.is_none() && !reset, "an empty address, not a role not carried");
        let mut bus = OnBus { io: &mut io, sends: &mut sends, stop: &mut stop, traffic: &mut traffic, moved: &mut moved, records: &mut Vec::new(), reset: &mut reset };
        assert_eq!(bus.send(Send { start: 1, unit: 31, port: 0xFF, function: 0, data: [0, 0] }), Answer::NoUnit);
        assert!(stop.is_some(), "a message to another unit is still a role not carried");
    }

    #[test]
    fn the_systems_setting_of_the_clock_puts_the_card_at_its_own_pace_until_its_answer() {
        let mut io = FakeIo::new();
        let mut card = blank_card();
        card.set_rate(4);
        card.message(MAINT_CLASS, &[0, 0, 0, SET_CLOCK, 0x19, 0x88, 2, 7, 0x22, 1, 8, 0x12], &mut io);
        assert_eq!(card.rate(), 1, "its delay loop against its clock, at its own pace");
        card.posted(Send { start: 1, unit: 0, port: u16::from(MAINT_CLASS), function: u32::from(SET_CLOCK) | 0x80, data: [0, 0] }, &mut io);
        assert_eq!(card.rate(), 4, "the rate it had, at its answer");
    }

    #[test]
    fn the_walk_of_the_card_between_the_clocks_setting_and_its_answer_leaves_the_rate_to_come_back() {
        let mut io = FakeIo::new();
        let mut card = blank_card();
        card.set_rate(4);
        card.message(MAINT_CLASS, &[0, 0, 0, SET_CLOCK, 0x19, 0x88, 2, 7, 0x22, 1, 8, 0x12], &mut io);
        // the system's walk of the card as an I/O processor, on the same port
        card.iop_message(MAINT_CLASS, &[0, 0, 0, 0x70, 0, 0, 0, 0, 0, 0, 0, 0], &mut io);
        assert_eq!(card.last_service & 0xFF, u32::from(SET_CLOCK), "the walk is no service function");
        card.posted(Send { start: 1, unit: 0, port: u16::from(MAINT_CLASS), function: u32::from(SET_CLOCK) | 0x80, data: [0, 0] }, &mut io);
        assert_eq!(card.rate(), 4);
    }

    #[test]
    fn a_clock_setting_an_ipl_cut_short_does_not_keep_the_next_one_from_the_cards_own_pace() {
        let mut io = FakeIo::new();
        let mut card = blank_card();
        card.set_rate(4);
        card.message(MAINT_CLASS, &[0, 0, 0, SET_CLOCK, 0x19, 0x88, 2, 7, 0x22, 1, 8, 0x12], &mut io);
        // no answer: the card resets the processor, and the machine sets its rate after the IPL
        card.reset_the_processor(&mut io);
        card.set_rate(4);
        card.message(MAINT_CLASS, &[0, 0, 0, SET_CLOCK, 0x19, 0x88, 2, 7, 0x22, 1, 8, 0x12], &mut io);
        assert_eq!(card.rate(), 1, "the next setting runs at the card's own pace again");
        card.posted(Send { start: 1, unit: 0, port: u16::from(MAINT_CLASS), function: u32::from(SET_CLOCK) | 0x80, data: [0, 0] }, &mut io);
        assert_eq!(card.rate(), 4);
        // and without the reset: the machine's setting of the rate alone drops the kept one
        card.message(MAINT_CLASS, &[0, 0, 0, SET_CLOCK, 0x19, 0x88, 2, 7, 0x22, 1, 8, 0x12], &mut io);
        card.set_rate(4);
        card.message(MAINT_CLASS, &[0, 0, 0, SET_CLOCK, 0x19, 0x88, 2, 7, 0x22, 1, 8, 0x12], &mut io);
        assert_eq!(card.rate(), 1);
    }

    #[test]
    fn a_scan_operation_is_answered_while_the_system_runs() {
        let mut io = FakeIo::new();
        let (mut sends, mut stop, mut traffic, mut moved, mut reset) = (Vec::new(), None, Traffic::default(), Vec::new(), false);
        let mut bus = OnBus { io: &mut io, sends: &mut sends, stop: &mut stop, traffic: &mut traffic, moved: &mut moved, records: &mut Vec::new(), reset: &mut reset };
        let scan = Send { start: 0, unit: 0, port: crate::prestart::SCAN, function: 0, data: [0xB000_0000, 0] };
        assert_eq!(bus.send(scan), Answer::Completed { status: 0, reply: [0, 0] });
        assert!(stop.is_none() && !reset && sends.len() == 1);
        let mut card = blank_card();
        card.posted(sends.remove(0), &mut io);
        assert!(card.stop.is_none());
        assert_eq!(card.to_card.back().map(|m| m.1), Some([u32::from(MAINT_CLASS), u32::from(crate::prestart::SCAN_ANSWER), crate::prestart::SCAN_DONE, 0]), "the scan's answer, CE 0x63");
        // an operation the rings do not carry is a stop, not silence
        card.posted(Send { start: 0, unit: 0, port: crate::prestart::SCAN, function: 0, data: [0x1234_5678, 0] }, &mut io);
        assert!(card.stop.is_some());
    }

    #[test]
    fn the_systems_programmed_ipl_request_puts_the_card_at_its_own_pace() {
        let mut card = blank_card();
        let mut io = FakeIo::new();
        card.set_rate(4);
        card.message(MAINT_CLASS, &[0, 0, 0, 0x4C, 0, 0, 0, 1, 0, 0, 0, 0], &mut io);
        assert_eq!(card.rate(), 4, "another service function leaves the pace");
        card.message(MAINT_CLASS, &[0, 0, 0, PROGRAMMED_IPL, 0, 0, 0, 0, 0, 0, 0, 0], &mut io);
        assert_eq!(card.rate(), 1);
        assert_eq!(card.held_ipl_type(), 0, "the test firmware never sets its type byte: A");
    }

    #[test]
    fn the_bus_channel_reads_and_writes_main_storage_and_refuses_beyond_it() {
        let mut io = FakeIo::new();
        io.put(0x200, &[1, 2, 3, 4]);
        let (mut sends, mut stop, mut traffic, mut moved, mut reset) = (Vec::new(), None, Traffic::default(), Vec::new(), false);
        let mut bus = OnBus { io: &mut io, sends: &mut sends, stop: &mut stop, traffic: &mut traffic, moved: &mut moved, records: &mut Vec::new(), reset: &mut reset };
        let mut got = [0u8; 4];
        assert!(bus.fetch(0x200, &mut got));
        assert_eq!(got, [1, 2, 3, 4]);
        assert!(bus.store(0x300, &[9, 8]));
        assert!(!bus.fetch(0xFFFE, &mut got), "past main storage");
        assert!(!bus.store(0xFFFF_FFFF, &[1]), "past main storage");
        // a message to the system is answered; one to another unit is a named stop
        assert!(matches!(bus.send(Send { start: 1, unit: 0, port: 0xC0, function: 6, data: [0, 0] }), Answer::Completed { status: 0, .. }));
        assert_eq!(bus.send(Send { start: 1, unit: 5, port: 0xFF, function: 0, data: [0, 0] }), Answer::NoUnit);
        assert_eq!(&io.real[0x300..0x302], &[9, 8]);
        assert_eq!((traffic.fetches, traffic.fetched, traffic.stores, traffic.stored, traffic.refused), (1, 4, 1, 2, 2));
        assert_eq!(sends.len(), 1);
        assert!(stop.is_some_and(|n| n.0.contains("while the system runs")));
    }

    #[test]
    fn the_cards_position_answers_direct_selects_as_its_bus_adapter_and_an_empty_one_as_no_card() {
        let mut side = crate::ServiceSide::Own(Box::new(blank_card()));
        assert_eq!(side.direct_select(0xB1, 0x4000, 1), (None, vec![(0x38, crate::mfiop::IMMEDIATE_STATUS.to_vec())]));
        assert_eq!(side.direct_select(0xB1, 0x1000, 1).0, Some(crate::mfiop::EMPTY_SLOT_STATUS));
        assert_eq!(side.direct_select(0xF2, 0x4000, 1), (None, Vec::new()));
        assert_eq!(side.take_stop(), None);
        side.direct_select(0xFF, 0x4000, 1);
        assert!(side.take_stop().is_some_and(|n| n.contains("UnitReset")));
    }

    /// A card whose program sends unit 0 a CE message with a count, waits for the answer, and
    /// again; its panel turns the system's power on at once.
    fn counting_card() -> Card2507 {
        let mut panel = vec![0u8; 0x2000];
        panel[..8].copy_from_slice(&[0x75, 0x90, 0x16, 0x75, 0xA8, 0x90, 0x80, 0xFE]);
        panel[0x23..0x28].copy_from_slice(&[0xC2, 0x98, 0xC2, 0x99, 0x32]);
        // loop: addq.l #1,d1; move.w #00CE,(4082C2).l; move.l d1,(4082C8).l; move.b #1,(40840D).l
        // wait: move.w (40841E).l,d0; btst #2,d0; beq.s wait; move.w #4,(40841E).l; bra.s loop
        let code: [u16; 24] = [0x5281, 0x33FC, 0x00CE, 0x0040, 0x82C2, 0x23C1, 0x0040, 0x82C8, 0x13FC, 0x0001, 0x0040, 0x840D, 0x3039, 0x0040, 0x841E, 0x0800, 0x0002, 0x67F4, 0x33FC, 0x0004, 0x0040, 0x841E, 0x60D0, 0x4E71];
        let mut rom = vec![0u8; 0x1_0000];
        rom[..8].copy_from_slice(&[0, 0, 0x10, 0, 0, 0x80, 0x01, 0]);
        for (k, w) in code.iter().enumerate() {
            rom[0x100 + 2 * k..0x102 + 2 * k].copy_from_slice(&w.to_be_bytes());
        }
        Card2507::with_rom_image(&rom, Some(&panel)).expect("a card")
    }

    /// The card's sends with their card-time stamps, run for `card_ms` of its time at `rate`.
    fn sends_at(rate: u32, card_ms: u64) -> Vec<(u64, u32)> {
        let mut card = counting_card();
        card.set_rate(rate);
        let mut io = FakeIo::new();
        let step = TOD_HZ / 1000 / u64::from(rate);
        for k in 0..=card_ms {
            io.time = 1 + k * step;
            card.advance(&mut io);
            assert_eq!(card.take_stop(), None);
        }
        card.card.board.mailbox.take_sent().into_iter().map(|(t, s)| (t.ns(), s.data[0])).collect()
    }

    #[test]
    fn the_cards_own_sequence_is_the_same_at_every_rate() {
        let one = sends_at(1, 20);
        assert!(one.len() > 10, "the card sends: {}", one.len());
        assert_eq!(sends_at(4, 20), one, "the same sends at the same card-time stamps");
        assert_eq!(sends_at(16, 20), one);
    }

    #[test]
    fn the_ipl_type_goes_into_the_panels_storage_before_the_power_on() {
        let mut card = blank_card();
        card.power_on(3, true);
        let ops: Vec<Operator> = card.operator.iter().filter(|o| !matches!(o.1, Operator::Release(_))).map(|o| o.1).collect();
        assert_eq!(ops, [Operator::Keylock(Keylock::Manual), Operator::Type(3), Operator::Press(Key::PowerOn)]);
        assert_eq!(card.card.board.panel.hold_ipl_type(3), (0, 3), "bits 0-1 of 2Fh");
        assert_eq!(card.held_ipl_type(), 3);
        assert_eq!(card.card.board.panel.hold_ipl_type(1), (3, 1));
        let times: Vec<u64> = card.operator.iter().map(|o| o.0.ns()).collect();
        assert!(times.windows(2).all(|w| w[0] <= w[1]), "in time order");
    }

    #[test]
    fn a_key_is_pressed_once_after_what_is_already_planned() {
        let mut card = blank_card();
        let now = card.now();
        card.press_key(Key::SelectUp);
        card.press_key(Key::Enter);
        let planned: Vec<_> = card.operator.iter().copied().collect();
        assert_eq!(
            planned,
            [
                (now, Operator::Press(Key::SelectUp)),
                (now.after(PRESS_NS), Operator::Release(Key::SelectUp)),
                (now.after(PRESS_NS + BETWEEN_NS), Operator::Press(Key::Enter)),
                (now.after(2 * PRESS_NS + BETWEEN_NS), Operator::Release(Key::Enter)),
            ]
        );
    }

    #[test]
    fn a_look_that_ends_in_a_press_moves_the_later_actions_keeping_their_spacing() {
        let mut card = blank_card();
        card.power_on(1, false);
        let due = card.operator[1].0;
        let before: Vec<u64> = card.operator.iter().skip(2).map(|o| o.0.ns()).collect();
        card.operator.drain(..2);
        let now = due.after(5);
        card.press_now(due, now, Key::SelectUp, Operator::ToFunction { function: 2, tries: 3 });
        assert_eq!(card.operator[0], (now, Operator::Press(Key::SelectUp)));
        assert_eq!(card.operator[1], (now.after(PRESS_NS), Operator::Release(Key::SelectUp)));
        assert_eq!(card.operator[2], (now.after(BETWEEN_NS), Operator::ToFunction { function: 2, tries: 3 }));
        let after: Vec<u64> = card.operator.iter().skip(3).map(|o| o.0.ns()).collect();
        assert_eq!(after, before.iter().map(|t| t + 5 + BETWEEN_NS).collect::<Vec<_>>());
        assert_eq!(shown_function("02       D      "), Some(2));
        assert_eq!(shown_function("24     FFFF     "), Some(24));
        assert_eq!(shown_function("                "), None);
        assert_eq!(type_letter(3), 'D');
    }

    #[test]
    fn the_cards_time_converts_to_the_machines_at_its_rate() {
        let us = TOD_HZ / 1_000_000;
        assert_eq!(machine_time(1_000, NS_PER_SECOND), us, "1 µs of the card's time at its own pace");
        assert_eq!(machine_time(4_000, 4 * NS_PER_SECOND), us, "4 µs at rate 4 is 1 µs of the machine's");
        let r = 4 * NS_PER_SECOND;
        let t = machine_time(1, r);
        assert!(u128::from(t) * u128::from(r) >= u128::from(TOD_HZ) && u128::from(t - 1) * u128::from(r) < u128::from(TOD_HZ), "a part of a unit rounds up");
        let mut card = blank_card();
        assert_eq!(card.rate(), 1);
        card.set_rate(4);
        assert_eq!(card.rate(), 4);
        // the clock owes the card four times the machine's time
        assert_eq!(card.clock.due(1_000 * us), 0, "the first look starts the card's time");
        assert_eq!(card.clock.due(2_000 * us), 4_000_000, "a millisecond of the machine's is 4 ms of the card's");
        // the real-time clock keeps the machine's time: 4 s of the card's are 1 s of the chip's
        card.set_clock(clock_time(2000, 1, 1, 0, 0, 0));
        let t0 = card.card.now();
        let later = Time::from_ns(t0.ns() + 4_000_000_000);
        assert_eq!(card.card.board.dev406.time(later).second, 1);
    }

    #[test]
    fn the_systems_record_carries_serial_type_and_the_model_behind_a_zero() {
        let serial = [0, 0, 0, 0x10, 0x01, 0, 0, 0x01];
        let r = system_record(Some(serial), "B10");
        let b = r.bytes();
        assert_eq!(&b[8..16], &serial);
        assert_eq!(&b[29..33], &[0xF9, 0xF4, 0xF0, 0xF4], "9404");
        assert_eq!(&b[33..37], &[0x00, 0xC2, 0xF1, 0xF0], "\\0B10, as the system writes its record");
        assert_eq!(system_record(None, "B10").serial, [0; 8]);
        assert_eq!(card_record().bytes()[..8], [0x25, 0x07, 0x00, 0x01, 0x81, 0x74, 0x07, 0x02]);
    }

    #[test]
    fn the_clock_takes_the_date_and_counts_weekdays_from_sunday() {
        let t = clock_time(1970, 1, 1, 9, 30, 15);
        assert_eq!((t.month, t.day, t.weekday, t.hour, t.minute, t.second), (1, 1, 5, 9, 30, 15), "1970-01-01 was a Thursday");
        assert_eq!(clock_time(2000, 3, 1, 0, 0, 0).weekday, 4, "2000-03-01 was a Wednesday");
        assert_eq!(clock_time(1988, 6, 19, 0, 0, 0).weekday, 1, "1988-06-19 was a Sunday");
        let leap = clock_time(1988, 2, 29, 0, 0, 0);
        assert_eq!((leap.month, leap.day, leap.weekday), (2, 31, 2), "29 February as the card's program writes it: a Monday");
        assert_eq!(leap.later(86_400_000).day, 1, "and the chip goes on to 1 March");
    }

    #[test]
    fn the_hosts_date_leaves_the_card_owing_no_leap_day() {
        let mut card = blank_card();
        card.set_clock(clock_time(2026, 12, 22, 23, 4, 48));
        let now = card.card.now();
        let held = card.card.board.dev406.read(LEAP_FLAG_REGISTER, solstice_cpu_m68k::Size::Byte, now).unwrap() as u8;
        assert_eq!(held & LEAP_DAY_SETTLED, LEAP_DAY_SETTLED);
    }

    #[test]
    fn the_nonvolatile_storage_is_built_kept_on_a_store_and_read_back() {
        let dir = std::env::temp_dir().join(format!("solstice-2507-nv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mfiop-2507.nvram");
        let _ = std::fs::remove_file(&path);
        let records = (card_record(), system_record(Some([0, 0, 0, 0x10, 0x01, 0, 0, 0x01]), "B10"));
        let mut card = blank_card();
        let line = card.keep_nonvolatile(&path, (&records.0, &records.1)).unwrap();
        assert!(line.contains("built from the machine's"), "{line}");
        assert_eq!(card.keep_stored(), None, "nothing stored yet, nothing written");
        assert!(!path.exists());
        // the card's code changes a cell of bank 2 and stores
        card.card.board.nvram.write(0x40_5200 + 2 * 10, Size::Byte, 0x0A).unwrap();
        card.card.board.nvram.write(STORE, Size::Byte, 0xFF).unwrap();
        let stored = card.card.board.nvram.copy().to_vec();
        assert!(card.keep_stored().is_some_and(|l| l.contains("kept in")));
        assert_eq!(std::fs::read(&path).unwrap(), stored);
        // the next power-on: the kept copy, not the records
        let mut again = blank_card();
        let line = again.keep_nonvolatile(&path, (&records.0, &records.1)).unwrap();
        assert!(line.contains("as kept in"), "{line}");
        assert_eq!(again.card.board.nvram.copy(), &stored[..]);
        // a file of another length is refused
        std::fs::write(&path, [0u8; 10]).unwrap();
        assert!(blank_card().keep_nonvolatile(&path, (&records.0, &records.1)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
