//! The card as its processor sees it: storage, the ROM, the device registers and the slots.
//!
//! The map (24-bit addresses):
//!
//! | range | what |
//! |---|---|
//! | `000000-1FFFFF` | storage, 2 MB with check bits; the first twelve bytes (the reset vectors and the bus-error vector) and the level-7 vector (`00007C`) read from the ROM, so an error read from storage always finds the ROM's handler |
//! | `200000-3FFFFF` | not fitted: a bus error, cause "no storage" |
//! | `400000-41FFFF` | the device registers |
//! | `420000-7FFFFF` | the slots of the adapter cards (32 KB each from `600000`); where no card answers, a bus error, cause "no device" |
//! | `800000-80FFFF` | the ROM, from a caller-supplied image |
//! | `C00000` | a read the ROM makes and does not use; a stand-in's choice: it reads 0 |
//!
//! The device registers:
//!
//! | range | device |
//! |---|---|
//! | `400000-400006`, `403000-403003` | request bytes ([`crate::attention`]) |
//! | `401000-4010FF` | board control: the bytes below, the check bits ([`crate::ecc`]), the timer ([`crate::timer`]), the attention and the bus-error cause |
//! | `404001-404005` | the control panel's link ([`crate::panel`]) |
//! | `406000-407FFF` | the real-time clock, on level 2, and the diskette's status ([`crate::dev406`]) |
//! | `408000-40841F` | the bus adapter ([`crate::mailbox`]); `40841D` and the high byte of `40841E` show the DMA channels' events ([`crate::dma`]) |
//! | `408420-4084B7` | the DMA channels ([`crate::dma`]) |
//! | `410000-4180FF` | the SCSI controller ([`crate::scsi`]) |
//! | `405000-405403` | the nonvolatile storage ([`crate::nvram`]) |
//!
//! Board control bytes that hold what is written, under a mask: `401001` (five bits; bit 4
//! makes the processor's writes to the adapter cards and to the bus adapter's buffer storage
//! carry wrong parity; bits 0-3 say how storage's check bits are made and checked,
//! [`crate::ecc`]) and `4010FF`.  `401003-401011` (odd bytes) are the check bits' registers.
//!
//! An access to anything not named here is not answered: the board records it as the named
//! stop [`Access`] and the processor takes a bus error.
//!
//! Interrupt levels: 7 an error read from storage ([`crate::ecc`]), 6 the adapter cards (their own vectors), 5 their attention, 4 the SCSI
//! controller and the bus adapter, 3 the panel's link, 2 the level-2 device, 1 the timer; the
//! others autovectored.

use crate::adapter6152::{self, Adapter};
use crate::attention::{Attention, BusErrorCause, LEVEL2, LINK_COUNT, PANEL};
use crate::dev406::Dev406;
use crate::dma::{self, Dma};
use crate::ecc::{self, CheckBits};
use crate::mailbox::Mailbox;
use crate::nvram::{self, Nvram};
use crate::panel::{self, Panel};
use crate::scsi::{self, Controller};
use crate::timer::{self, Timer};
use crate::{NotModelled, System, Time};
use solstice_cpu_m68k::{Bus, BusError, Size, Vector};

pub const RAM_LEN: u32 = 0x20_0000;
pub const ROM_BASE: u32 = 0x80_0000;
pub const ROM_LEN: u32 = 0x1_0000;
const NO_STORAGE: std::ops::Range<u32> = 0x20_0000..0x40_0000;
const DEVICES: std::ops::Range<u32> = 0x40_0000..0x42_0000;
const SLOTS: std::ops::Range<u32> = 0x42_0000..0x80_0000;
const ROM_AT_ZERO: u32 = 0xC;
const LEVEL_7_VECTOR: std::ops::Range<u32> = 0x7C..0x80;
const STROBE: u32 = 0xC0_0000;
const CONTROL_BLOCK: std::ops::Range<u32> = 0x40_1000..0x40_1100;
/// Board control bytes: (address, the bits that hold).
const CONTROL_BYTES: [(u32, u8); 2] = [(0x40_1001, 0x1F), (0x40_10FF, 0xFF)];
const FORCE_PARITY: u8 = 1 << 4;
/// The bus adapter's byte for the DMA channels' events ([`crate::dma`]); a write changes nothing.
const CHANNEL_EVENT: u32 = 0x40_841D;
const DEV406: std::ops::Range<u32> = 0x40_6000..0x40_8000;


/// Which way an access went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Read,
    Write(u32),
}

/// An access nothing on the card answers: where, how wide, which way, and the instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub addr: u32,
    pub size: Size,
    pub direction: Direction,
    pub pc: u32,
}

/// A ROM image that is not one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RomError(pub String);

pub struct Board {
    ram: Vec<u8>,
    rom: Vec<u8>,
    /// The ROM's range holds the stand-in's landing addresses ([`crate::rom_standin`]), not an image.
    rom_stand_in: bool,
    /// What the stand-in keeps between two arrivals at a landing that waits.
    pub(crate) rom_state: crate::rom_standin::State,
    pub check: CheckBits,
    pub timer: Timer,
    pub attention: Attention,
    pub dev406: Dev406,
    pub mailbox: Mailbox,
    pub dma: Dma,
    pub scsi: Controller,
    pub adapters: Vec<Adapter>,
    pub panel: Panel,
    pub nvram: Nvram,
    control: [u8; 2],
    /// The card's time, and the instruction running.
    pub(crate) now: Time,
    pub(crate) pc: u32,
    /// The access that stops the card.
    pub(crate) unanswered: Option<Access>,
    /// The processor executed `RESET` ([`crate::card::Stop::ResetLine`]).
    pub(crate) reset_line: bool,
    /// The SCSI controller is to look at its channels.
    scsi_looks: bool,
    /// Channels 0-7 whose buffer holds bytes no transfer has taken or overwritten since: the
    /// card's processor wrote them, or a fill from storage fetched them.
    filled: [bool; 8],
    /// The stretch in which [`crate::card::Card::step_quietly`] needs neither the devices nor
    /// the panel advanced; not state, made again after any access to a device.
    pub(crate) quiet: Option<Quiet>,
    /// The panel has not been run up to [`Board::now`]: in a quiet stretch it has nothing due.
    pub(crate) panel_behind: bool,
}

/// A stretch of the card's time in which no device and not the panel has an event due and the
/// processor has touched no device: advancing them would change nothing, and the interrupt
/// level stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Quiet {
    /// The stretch ends here (the first event due).
    pub until: Time,
    /// The interrupt level throughout.
    pub level: u8,
}

/// The channel (0-7) whose 64-byte buffer holds `addr`, if one does.
fn buffer_of(addr: u32) -> Option<usize> {
    match addr {
        0x40_8000..=0x40_81BF => Some(((addr - 0x40_8000) / 0x40) as usize),
        0x40_8200..=0x40_823F => Some(7),
        _ => None,
    }
}

fn get(m: &[u8], at: usize, size: Size) -> u32 {
    m[at..at + size.bytes() as usize].iter().fold(0, |v, &b| v << 8 | u32::from(b))
}

impl Board {
    /// The board with this ROM image (64 KB) and this panel.
    pub fn new(rom: &[u8], panel: Panel) -> Result<Board, RomError> {
        if rom.len() != ROM_LEN as usize {
            return Err(RomError(format!("the card's ROM is 64 KB; this image is {:#x} bytes", rom.len())));
        }
        Ok(Board { ram: vec![0; RAM_LEN as usize], rom: rom.to_vec(), rom_stand_in: false, rom_state: Default::default(), check: CheckBits::new(RAM_LEN), timer: Timer::default(), attention: Attention::default(), dev406: Dev406::default(), mailbox: Mailbox::default(), dma: Dma::default(), scsi: Controller::default(), adapters: Vec::new(), panel, nvram: Nvram::default(), control: [0; 2], now: Time::ZERO, pc: 0, unanswered: None, reset_line: false, scsi_looks: false, filled: [false; 8], quiet: None, panel_behind: false })
    }

    /// The board with the ROM's stand-in ([`crate::rom_standin`]) in the ROM's place.
    pub fn with_rom_stand_in(panel: Panel) -> Board {
        let mut b = Board::new(&crate::rom_standin::image(), panel).expect("the stand-in's image is 64 KB");
        b.rom_stand_in = true;
        b
    }

    pub fn rom_stand_in(&self) -> bool {
        self.rom_stand_in
    }

    /// The card's storage from `addr`: up to `len` bytes.
    pub fn storage(&self, addr: u32, len: usize) -> &[u8] {
        let from = (addr as usize).min(self.ram.len());
        &self.ram[from..(from + len).min(self.ram.len())]
    }

    pub fn storage_mut(&mut self) -> &mut [u8] {
        &mut self.ram
    }

    /// A message from the system into the inbound ring; `false` when the card has not laid it
    /// out.
    pub fn deliver(&mut self, message: [u32; 4]) -> bool {
        self.settle();
        self.mailbox.deliver(message, &mut self.ram)
    }

    /// The board's state for a snapshot: storage, every device, the panel, the nonvolatile
    /// storage and the events due (not the ROM image or the panel's firmware, which the caller
    /// gives again, nor the logs).
    pub fn save(&self, w: &mut solstice_formats::state::Writer) {
        w.bytes(&self.ram);
        self.check.save(w);
        w.put(&(self.timer.clone(), self.attention.clone(), self.dev406.clone()));
        w.put(&self.mailbox);
        w.put(&self.dma);
        self.scsi.save(w);
        w.put(&self.adapters);
        self.panel.save(w);
        w.put(&self.nvram);
        w.put(&(self.control, self.now, self.pc, self.scsi_looks, self.filled));
        if self.rom_stand_in {
            w.put(&self.rom_state);
        }
    }

    /// The state [`Board::save`] wrote, into a board with the same ROM, panel firmware, SCSI
    /// targets and stores.
    pub fn load(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        (self.quiet, self.panel_behind) = (None, false);
        let ram = r.bytes()?;
        if ram.len() != self.ram.len() {
            return Err(r.error("the snapshot's storage is not this board's size"));
        }
        self.ram.copy_from_slice(ram);
        self.check.load(r)?;
        (self.timer, self.attention, self.dev406) = r.get()?;
        let logged = std::mem::take(&mut self.mailbox.sent);
        self.mailbox = r.get()?;
        self.mailbox.sent = logged;
        self.dma = r.get()?;
        self.scsi.load(r)?;
        self.adapters = r.get()?;
        self.panel.load(r)?;
        self.nvram = r.get()?;
        (self.control, self.now, self.pc, self.scsi_looks, self.filled) = r.get()?;
        if self.rom_stand_in {
            self.rom_state = r.get()?;
        }
        self.unanswered = None;
        Ok(())
    }

    /// When the next device event is due.
    pub fn next_event(&self) -> Option<Time> {
        let a = self.adapters.iter().filter_map(Adapter::next_event).min();
        [self.timer.next_event(), self.dev406.next_event(), self.mailbox.next_event(), self.scsi.next_event(), a].into_iter().flatten().min()
    }

    /// Where the quiet stretch from `now` ends: at the first event of a device or the panel, or
    /// where the panel's link asks for level 3 by its time-out count alone.  `None`: no stretch
    /// (the panel runs its firmware, or something is due now).
    pub(crate) fn quiet_until(&self, now: Time) -> Option<Time> {
        if self.scsi_looks {
            return None;
        }
        let panel = self.panel.quiet_until(now)?;
        let until = self.next_event().map_or(panel, |t| t.min(panel));
        (until > now).then_some(until)
    }

    /// The quiet stretch is over: the panel run up to the card's time (it has nothing due in
    /// the stretch, so that only moves its clock), the stretch dropped.
    pub(crate) fn settle(&mut self) {
        self.quiet = None;
        if std::mem::take(&mut self.panel_behind) {
            let done = self.panel.run_to(self.now);
            debug_assert!(done.is_ok(), "the panel had nothing due in the quiet stretch");
        }
    }

    /// The devices' events due at or before `now`.
    pub fn advance(&mut self, now: Time, system: &mut dyn System) {
        self.now = now;
        self.timer.advance(now);
        if self.dev406.advance(now) {
            self.attention.raise(0x40_3001, LEVEL2);
        }
        if self.mailbox.next_event().is_some_and(|t| t <= now) {
            self.mailbox.advance(now, &mut self.dma.channels[dma::BUS_CHANNEL], &mut self.ram, system);
        }
        if self.scsi_looks || self.scsi.next_event().is_some_and(|t| t <= now) {
            self.scsi_looks = false;
            self.scsi.advance_with(now, &mut self.dma, &mut self.ram, self.mailbox.buffer_mut(), system);
        }
        for a in self.adapters.iter_mut() {
            if a.next_event().is_some_and(|t| t <= now) {
                a.advance(now, &mut self.ram);
            }
            if a.take_attention() {
                self.attention.card(a.slot());
            }
        }
        if self.panel.take_raised() {
            self.attention.raise(0x40_0001, PANEL);
        }
    }

    /// Channel `n` works on its buffer alone ([`Dma::buffer_only`]).
    fn buffer_only(&mut self, n: usize) {
        let mut f = Fetching { check: &mut self.check, parity_forced: self.control[0] & FORCE_PARITY != 0, uncorrectable: false };
        self.dma.buffer_only(n, &mut self.ram, self.mailbox.buffer_mut(), &mut f);
        if f.uncorrectable {
            self.attention.raise_word(crate::attention::STORAGE_ERROR);
        }
        // a fill leaves its bytes in the buffer; emptying it takes them
        self.filled[n] = self.dma.channels[n].control & dma::TO_DEVICE != 0;
    }

    /// The highest interrupt level requested (0 = none).
    pub fn level(&self) -> u8 {
        if self.check.requesting() {
            7
        } else if self.adapters.iter().any(Adapter::requesting) {
            adapter6152::LEVEL
        } else if self.attention.requesting() {
            5
        } else if self.scsi.requesting() || self.mailbox.requesting() || self.channel_event() != 0 {
            4
        } else if self.attention.state(0x40_0001) & PANEL != 0 && self.panel.has_cause(self.now) {
            3
        } else if self.dev406.requesting() {
            2
        } else if self.timer.requesting() {
            1
        } else {
            0
        }
    }

    /// `40841D`: bit 0 = a DMA channel's event not held back by the mask in `408408`, or an
    /// error.
    fn channel_event(&self) -> u8 {
        u8::from(self.dma.events() & !self.mailbox.channel_mask() | self.dma.errors() != 0)
    }

    fn unanswered(&mut self, addr: u32, size: Size, direction: Direction) -> BusError {
        self.unanswered.get_or_insert(Access { addr, size, direction, pc: self.pc });
        BusError
    }

    fn device_read(&mut self, addr: u32, size: Size) -> Result<u32, NotModelled> {
        let now = self.now;
        if crate::attention::PAIRS.iter().any(|p| p.0 == addr || p.1 == addr) {
            return self.attention.read(addr, size);
        }
        if CONTROL_BLOCK.contains(&addr) {
            if let Some(k) = CONTROL_BYTES.iter().position(|c| c.0 == addr).filter(|_| size == Size::Byte) {
                return Ok(u32::from(self.control[k]));
            }
            return match addr {
                a if ecc::REGISTERS.contains(&a) => self.check.read(addr, size),
                timer::COUNT | timer::CONTROL | timer::LIMIT => self.timer.read(addr, size, now),
                _ => self.attention.read(addr, size),
            };
        }
        if [panel::FIFO, panel::STATUS, panel::CONTROL].contains(&addr) && size == Size::Byte {
            return self.panel.read(addr, now).map(u32::from);
        }
        if DEV406.contains(&addr) {
            return self.dev406.read(addr, size, now);
        }
        if nvram::RANGE.contains(&addr) {
            return self.nvram.read(addr, size);
        }
        if addr == CHANNEL_EVENT && size == Size::Byte {
            return Ok(u32::from(self.channel_event()));
        }
        if addr == crate::mailbox::EVENTS && size != Size::Long {
            let v = self.mailbox.read(addr, Size::Word)? | u32::from(self.dma.events()) << 8;
            return Ok(if size == Size::Byte { v >> 8 } else { v });
        }
        if Mailbox::contains(addr) {
            let v = self.mailbox.read(addr, size);
            if self.mailbox.take_parity_error() {
                self.attention.raise_byte(crate::attention::BUFFER_PARITY);
            }
            return v;
        }
        if Dma::contains(addr) {
            return self.dma.read(addr, size);
        }
        if (scsi::SHARED.start..scsi::REGISTERS.end).contains(&addr) {
            return self.scsi.read(addr, size);
        }
        Err(NotModelled)
    }

    fn device_write(&mut self, addr: u32, size: Size, value: u32, system: &mut dyn System) -> Result<(), NotModelled> {
        let now = self.now;
        if crate::attention::PAIRS.iter().any(|p| p.0 == addr || p.1 == addr) {
            self.attention.write(addr, size, value)?;
            self.panel.set_counting(self.attention.state(0x40_3001) & LINK_COUNT != 0, now);
            return Ok(());
        }
        if CONTROL_BLOCK.contains(&addr) {
            if let Some(k) = CONTROL_BYTES.iter().position(|c| c.0 == addr).filter(|_| size == Size::Byte) {
                self.control[k] = value as u8 & CONTROL_BYTES[k].1;
                self.check.set_mode(self.control[0]);
                let forced = self.control[0] & FORCE_PARITY != 0;
                for a in self.adapters.iter_mut() {
                    a.parity_forced = forced;
                }
                self.mailbox.parity_forced = forced;
                return Ok(());
            }
            return match addr {
                a if ecc::REGISTERS.contains(&a) => self.check.write(&self.ram, addr, size, value),
                timer::COUNT | timer::CONTROL | timer::LIMIT => self.timer.write(addr, size, value, now),
                _ => self.attention.write(addr, size, value),
            };
        }
        if [panel::FIFO, panel::STATUS, panel::CONTROL].contains(&addr) && size == Size::Byte {
            return self.panel.write(addr, value as u8, now);
        }
        if DEV406.contains(&addr) {
            return self.dev406.write(addr, size, value, now);
        }
        if nvram::RANGE.contains(&addr) {
            return self.nvram.write(addr, size, value);
        }
        if addr == CHANNEL_EVENT && size == Size::Byte {
            return Ok(());
        }
        if Mailbox::contains(addr) {
            if let Some(n) = buffer_of(addr) {
                self.filled[n] = true;
            }
            return self.mailbox.write(addr, size, value, now, system);
        }
        if Dma::contains(addr) {
            let started = self.dma.write(addr, size, value)?;
            for n in (0..8).filter(|n| started.local & 1 << n != 0) {
                // On its buffer alone, a channel fills the buffer from the card's own storage, or
                // empties into storage what a fill or the processor left there; else -- a list
                // of the system's storage to fill from, or nothing in the buffer -- it waits
                // for its device (the card's tape and disk modules start the channel before
                // they select the device): a stand-in's reading of the buffer-only bits.
                let to_device = self.dma.channels[n].control & dma::TO_DEVICE != 0;
                if !dma::buffer_only(self.dma.channels[n].control) {
                    // a transfer through the buffer: what a fill left there is gone
                    self.filled[n] = false;
                } else if !self.scsi.busy_at(n) && ((to_device && self.dma.channels[n].control & dma::LOCAL != 0) || (!to_device && self.filled[n])) {
                    self.buffer_only(n);
                }
            }
            if started.local != 0 {
                self.scsi_looks = true;
            }
            if started.bus {
                self.mailbox.start_bus_channel(now);
            }
            // the bus channel's "ended" dropped
            if addr & !1 == 0x40_8494 && !self.dma.channels[dma::BUS_CHANNEL].active && self.dma.channels[dma::BUS_CHANNEL].status & dma::ENDED == 0 {
                self.mailbox.bus_channel_acknowledged();
            }
            return Ok(());
        }
        if (scsi::SHARED.start..scsi::REGISTERS.end).contains(&addr) {
            // a select may start an own operation whose channel is ready
            self.scsi_looks |= scsi::REGISTERS.contains(&addr);
            return self.scsi.write(addr, size, value, now);
        }
        Err(NotModelled)
    }

    /// A read by the processor.  Storage and the ROM are read here, in a small
    /// function the processor's step takes in; the rest of the space by
    /// [`Board::read_elsewhere`].
    #[inline(always)]
    pub fn read(&mut self, addr: u32, size: Size) -> Result<u32, BusError> {
        let n = size.bytes();
        if addr + n <= ROM_AT_ZERO || (LEVEL_7_VECTOR.contains(&addr) && addr + n <= LEVEL_7_VECTOR.end) {
            return Ok(get(&self.rom, addr as usize, size));
        }
        if addr + n <= RAM_LEN {
            let v = self.check.read_storage(&mut self.ram, addr, size);
            if self.check.requesting() {
                // an error read: level 7
                self.quiet = None;
            }
            return Ok(v);
        }
        if !self.rom_stand_in && (ROM_BASE..ROM_BASE + ROM_LEN).contains(&addr) && addr + n <= ROM_BASE + ROM_LEN {
            // the ROM, read as below without ending a quiet stretch (the ranges between do not
            // hold it)
            return Ok(get(&self.rom, (addr - ROM_BASE) as usize, size));
        }
        self.read_elsewhere(addr, size)
    }

    /// A read above storage: the ROM, the devices, the slots.
    #[inline(never)]
    fn read_elsewhere(&mut self, addr: u32, size: Size) -> Result<u32, BusError> {
        let n = size.bytes();
        self.settle();
        if NO_STORAGE.contains(&addr) {
            self.attention.bus_error(BusErrorCause::NoStorage);
            return Err(BusError);
        }
        if DEVICES.contains(&addr) {
            return self.device_read(addr, size).map_err(|_| self.unanswered(addr, size, Direction::Read));
        }
        if SLOTS.contains(&addr) {
            let now = self.now;
            return match self.adapters.iter_mut().find(|a| a.window().contains(&addr)).map(|a| a.read(addr, size, now)) {
                Some(Ok(v)) => Ok(v),
                Some(Err(NotModelled)) => Err(self.unanswered(addr, size, Direction::Read)),
                None => {
                    self.attention.bus_error(BusErrorCause::NoDevice);
                    Err(BusError)
                }
            };
        }
        if (ROM_BASE..ROM_BASE + ROM_LEN).contains(&addr) && addr + n <= ROM_BASE + ROM_LEN {
            if self.rom_stand_in && addr + n > ROM_BASE + 8 {
                // the stand-in has no ROM to read past the reset vectors
                return Err(self.unanswered(addr, size, Direction::Read));
            }
            return Ok(get(&self.rom, (addr - ROM_BASE) as usize, size));
        }
        if addr == STROBE && size == Size::Byte {
            return Ok(0);
        }
        Err(self.unanswered(addr, size, Direction::Read))
    }

    pub fn write(&mut self, addr: u32, size: Size, value: u32, system: &mut dyn System) -> Result<(), BusError> {
        let n = size.bytes();
        if addr >= ROM_AT_ZERO && addr + n <= RAM_LEN {
            self.check.write_storage(&mut self.ram, addr, size, value);
            return Ok(());
        }
        self.settle();
        if NO_STORAGE.contains(&addr) {
            self.attention.bus_error(BusErrorCause::NoStorage);
            return Err(BusError);
        }
        if DEVICES.contains(&addr) {
            return self.device_write(addr, size, value, system).map_err(|_| self.unanswered(addr, size, Direction::Write(value)));
        }
        if SLOTS.contains(&addr) {
            let now = self.now;
            return match self.adapters.iter_mut().find(|a| a.window().contains(&addr)).map(|a| a.write(addr, size, value, now)) {
                Some(Ok(())) => Ok(()),
                Some(Err(NotModelled)) => Err(self.unanswered(addr, size, Direction::Write(value))),
                None => {
                    self.attention.bus_error(BusErrorCause::NoDevice);
                    Err(BusError)
                }
            };
        }
        Err(self.unanswered(addr, size, Direction::Write(value)))
    }

    pub fn acknowledge(&mut self, level: u8) -> Vector {
        self.settle();
        if level == 7 {
            self.check.taken();
        }
        if level == adapter6152::LEVEL {
            return self.adapters.iter().find_map(Adapter::vector).map_or(Vector::Spurious, Vector::Number);
        }
        Vector::Auto
    }
}

/// A DMA channel's fill from storage as the board checks it: bad parity while the board forces
/// it, or storage the check bits cannot correct.
struct Fetching<'a> {
    check: &'a mut CheckBits,
    parity_forced: bool,
    uncorrectable: bool,
}

impl dma::Fetch for Fetching<'_> {
    fn good(&mut self, ram: &[u8], addr: u32, len: usize) -> bool {
        if !self.check.fetch(ram, addr, len) {
            self.uncorrectable = true;
            return false;
        }
        !self.parity_forced
    }
}

/// The board with the system at the far side of its bus adapter: what the processor runs on.
pub struct Wired<'a> {
    pub board: &'a mut Board,
    pub system: &'a mut dyn System,
}

impl Bus for Wired<'_> {
    #[inline(always)]
    fn read(&mut self, addr: u32, size: Size) -> Result<u32, BusError> {
        self.board.read(addr, size)
    }
    #[inline]
    fn write(&mut self, addr: u32, size: Size, value: u32) -> Result<(), BusError> {
        self.board.write(addr, size, value, self.system)
    }
    fn acknowledge(&mut self, level: u8) -> Vector {
        self.board.acknowledge(level)
    }
    fn reset_devices(&mut self) {
        self.board.reset_line = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Absent;

    fn board() -> Board {
        let mut rom = vec![0u8; ROM_LEN as usize];
        rom[..8].copy_from_slice(&[0, 0, 0x10, 0, 0, 0x80, 0, 8]);
        Board::new(&rom, Panel::new(&vec![0x80, 0xFE].into_iter().chain(std::iter::repeat(0)).take(panel::ROM_LEN).collect::<Vec<_>>()).unwrap()).unwrap()
    }

    #[test]
    fn the_map_answers_where_it_should_and_stops_on_the_rest() {
        let mut b = board();
        assert_eq!(b.read(4, Size::Long), Ok(0x0080_0008), "the reset vector from the ROM");
        b.rom[0x7C..0x80].copy_from_slice(&[0, 0x80, 0x12, 0x34]);
        b.write(0x7C, Size::Long, 0, &mut Absent).unwrap();
        assert_eq!(b.read(0x7C, Size::Long), Ok(0x0080_1234), "the level-7 vector from the ROM");
        b.write(0x1000, Size::Long, 0x1234_5678, &mut Absent).unwrap();
        assert_eq!(b.read(0x1000, Size::Long), Ok(0x1234_5678));
        assert_eq!(b.read(0x30_0000, Size::Word), Err(BusError));
        assert_eq!(b.read(0x40_1008, Size::Word), Ok(0x100), "cause: no storage");
        assert_eq!(b.read(0x61_3001, Size::Byte), Err(BusError));
        assert_eq!(b.read(0x40_1008, Size::Word), Ok(0x110));
        assert_eq!(b.unanswered, None, "bus errors are answers");
        b.write(0x40_1001, Size::Byte, 0xFF, &mut Absent).unwrap();
        assert_eq!(b.read(0x40_1001, Size::Byte), Ok(0x1F));
        assert_eq!(b.read(0x40_5800, Size::Word), Err(BusError));
        assert_eq!(b.unanswered, Some(Access { addr: 0x40_5800, size: Size::Word, direction: Direction::Read, pc: 0 }));
        assert_eq!(b.read(STROBE, Size::Byte), Ok(0));
    }

    #[test]
    fn a_channel_toward_storage_on_an_empty_buffer_waits_for_its_device() {
        let mut b = board();
        let start = |b: &mut Board, control: u32| {
            b.write(0x40_84AC, Size::Byte, control, &mut Absent).unwrap();
            b.write(0x40_846C, Size::Word, 0x40, &mut Absent).unwrap();
            b.write(0x40_8438, Size::Long, 0x2000, &mut Absent).unwrap();
            b.write(dma::START, Size::Word, 0x0200, &mut Absent).unwrap();
        };
        // nothing in channel 6's buffer: the channel stays started, storage untouched
        b.write(0x2000, Size::Long, 0x1111_2222, &mut Absent).unwrap();
        start(&mut b, 0x03);
        assert!(b.dma.channels[6].active, "waits for its device");
        assert_eq!(b.read(0x2000, Size::Long), Ok(0x1111_2222));
        // the processor writes the buffer: the next start empties it into storage
        b.dma.channels[6].active = false;
        b.write(0x40_8180, Size::Long, 0xAABB_CCDD, &mut Absent).unwrap();
        start(&mut b, 0x03);
        assert_eq!(b.read(0x2000, Size::Long), Ok(0xAABB_CCDD));
        assert_eq!(b.dma.channels[6].status, dma::ENDED);
        // a transfer through the buffer in between leaves nothing for a later start
        b.write(0x40_8180, Size::Long, 0x5555_6666, &mut Absent).unwrap();
        b.write(0x40_848C, Size::Byte, 0xFF, &mut Absent).unwrap();
        start(&mut b, 0x20);
        b.dma.channels[6].active = false;
        b.write(0x2000, Size::Long, 0, &mut Absent).unwrap();
        start(&mut b, 0x03);
        assert_eq!(b.read(0x2000, Size::Long), Ok(0));
    }

    #[test]
    fn a_timer_interrupt_is_level_1_and_a_link_interrupt_level_3_when_let_through() {
        let mut b = board();
        b.write(timer::LIMIT, Size::Word, 2, &mut Absent).unwrap();
        b.write(timer::CONTROL, Size::Byte, 0x09, &mut Absent).unwrap();
        b.advance(Time::from_ns(2 * timer::COUNT_NS), &mut Absent);
        assert_eq!(b.level(), 1);
        b.attention.raise(0x40_0001, PANEL);
        assert_eq!(b.level(), 1, "the link's interrupt is held back");
        b.write(panel::CONTROL, Size::Byte, 0x20, &mut Absent).unwrap();
        assert_eq!(b.level(), 1, "let through, but the link has nothing for the card");
        // an empty read of the link: an error, which the request follows until the status is read
        let _ = b.read(panel::FIFO, Size::Byte);
        assert_eq!(b.level(), 3);
        let _ = b.read(panel::STATUS, Size::Byte);
        assert_eq!(b.level(), 1, "the status read took the error: no more request");
    }

    #[test]
    fn bad_parity_read_from_the_buffer_storage_is_attention_at_level_5() {
        let mut b = board();
        b.write(0x40_1001, Size::Byte, 0x1A, &mut Absent).unwrap();
        b.write(0x40_8000, Size::Word, 0x1234, &mut Absent).unwrap();
        b.write(0x40_1001, Size::Byte, 0x0A, &mut Absent).unwrap();
        b.write(0x40_1019, Size::Byte, 0xFF, &mut Absent).unwrap();
        assert_eq!(b.read(0x40_1019, Size::Byte), Ok(0));
        assert_eq!(b.read(0x40_8000, Size::Word), Ok(0x1234));
        assert_eq!(b.read(0x40_1019, Size::Byte), Ok(0x08));
        assert_eq!(b.level(), 0);
        b.write(0x40_101F, Size::Byte, 0x08, &mut Absent).unwrap();
        assert_eq!(b.level(), 5);
        b.write(0x40_1019, Size::Byte, 0xFF, &mut Absent).unwrap();
        assert_eq!(b.level(), 0);
    }

    #[test]
    fn a_link_error_requests_level_3_without_the_frame_enable() {
        let mut b = board();
        b.write(panel::CONTROL, Size::Byte, 0, &mut Absent).unwrap();
        b.read(panel::FIFO, Size::Byte).unwrap();
        b.advance(Time::from_ns(1), &mut Absent);
        assert_eq!(b.level(), 3, "the empty read");
        assert_eq!(b.read(panel::STATUS, Size::Byte).map(|s| s & 0x10), Ok(0x10));
        assert_eq!(b.level(), 0, "seen in the status");
    }
}
