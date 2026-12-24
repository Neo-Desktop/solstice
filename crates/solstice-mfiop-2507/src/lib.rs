//! **solstice-mfiop-2507** -- the 2507 multifunction I/O processor card as hardware: its 68000
//! ([`solstice_cpu_m68k`]), 2 MB of storage, its ROM, the devices on the card (timer, bus
//! adapter, DMA channels, the SCSI controller with its disk and tape targets, the
//! communications adapter cards) and the control panel.  The card's program comes from the
//! machine's media, read at run time; nothing of it is in this crate.  The card's ROM and the
//! panel's firmware are on no media: [`rom_standin`] and [`panel_standin`] stand in for them,
//! or the card is built on images of the user's ([`card::Card::new`]), the panel's then run
//! by its own 8051 ([`solstice_cpu_mcs51`]).
//!
//! [`card::Card`] is the card with its processor, run on the machine's time by its host:
//! [`card::Card::run_to`].  [`board::Board`] is the card as the processor sees it.  The system
//! side of the bus is a [`System`] the host provides.

pub mod adapter6152;
pub mod attention;
pub mod board;
pub mod card;
pub mod dev406;
pub mod disk;
pub mod dma;
pub mod ecc;
pub mod mailbox;
pub mod nvram;
pub mod panel;
pub mod panel_standin;
pub mod records;
pub mod rom_standin;
pub mod ros6152;
pub mod scsi;
pub mod tape;
pub mod timer;

pub use board::{Access, Board, Direction};
pub use card::{Card, Stop};

/// The card's time: nanoseconds since its power came on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(u64);

impl Time {
    pub const ZERO: Time = Time(0);

    pub const fn from_ns(ns: u64) -> Time {
        Time(ns)
    }

    pub fn ns(self) -> u64 {
        self.0
    }

    /// `ns` nanoseconds later.
    pub fn after(self, ns: u64) -> Time {
        Time(self.0.saturating_add(ns))
    }

    /// Nanoseconds from `earlier` to this (0 if it is not earlier).
    pub fn since(self, earlier: Time) -> u64 {
        self.0.saturating_sub(earlier.0)
    }
}

impl solstice_formats::state::State for Time {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.u64(self.0);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(Time(r.u64()?))
    }
}

/// The most entries a log of the card's ([`mailbox::Mailbox::sent`], [`panel::Panel::frames`],
/// [`scsi::Controller::commands_done`], [`adapter6152::Adapter::sent`]) keeps: past it the
/// oldest quarter goes.  A host that wants them all takes them as they come (the `take_*`
/// methods).
pub const LOG_LIMIT: usize = 4096;

pub(crate) fn log<T>(v: &mut Vec<T>, entry: T) {
    if v.len() >= LOG_LIMIT {
        v.drain(..LOG_LIMIT / 4);
    }
    v.push(entry);
}

/// A device has no behaviour for this access: the board turns it into a named stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotModelled;

/// A message the card sends through its mailbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Send {
    /// The start byte written: 1 for a message, 0 for a direct select.
    pub start: u8,
    pub unit: u16,
    pub port: u16,
    pub function: u32,
    pub data: [u32; 2],
}

/// The system's answer to a send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Taken: the status and the two longs given back.
    Completed { status: u8, reply: [u32; 2] },
    /// No unit answered.
    NoUnit,
}

/// The far side of the bus adapter: the system.
pub trait System {
    fn send(&mut self, send: Send) -> Answer;
    /// Bytes of the system's storage for the card's bus channel; `false` if there are none.
    fn fetch(&mut self, addr: u32, into: &mut [u8]) -> bool;
    /// Bytes from the card's bus channel into the system's storage.
    fn store(&mut self, addr: u32, from: &[u8]) -> bool;
    /// Nanoseconds from a send's start to its answer ([`Answer`]); by default
    /// [`mailbox::SEND_NS`].
    fn answer_ns(&mut self, _send: &Send) -> u64 {
        mailbox::SEND_NS
    }
}

/// A system with nothing on the bus: no unit answers, no storage.
pub struct Absent;

impl System for Absent {
    fn send(&mut self, _: Send) -> Answer {
        Answer::NoUnit
    }
    fn fetch(&mut self, _: u32, _: &mut [u8]) -> bool {
        false
    }
    fn store(&mut self, _: u32, _: &[u8]) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_log_keeps_its_newest_entries() {
        let mut v = Vec::new();
        for k in 0..super::LOG_LIMIT + 10 {
            super::log(&mut v, k);
        }
        assert!(v.len() <= super::LOG_LIMIT);
        assert_eq!(v.last(), Some(&(super::LOG_LIMIT + 9)));
        assert_eq!(v[0], super::LOG_LIMIT / 4);
    }
}
