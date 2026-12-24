//! The service processor as a bus unit: units 0 and 1 of its bus.
//!
//! Under the hardware environment the service processor is not reached through a register block of
//! its own: it is a unit of an ordinary SPD bus, and a CE message (12 bytes) is the data of a
//! 16-byte message doorbell of class [`crate::wire::MAINT_CLASS`] to its unit, acknowledged by
//! an inbound message of the same class whose type low byte is `0x80 | (request & 0x7f)` and
//! whose byte 2 is the caller's return code.  The bus owns that mechanics; what a CE message
//! MEANS stays with the service processor behind [`ServiceProcessorUnit`].

use crate::wire::BusUnit;

/// The two unit slots the system files its one service-processor unit at.  The system's
/// interface traffic (every CE message) addresses [`SpUnit::Unit0`]; its IPL-time requests --
/// the ReadAddress/WriteAddress of the unit's card and the service-processor unit IPL message
/// (type 0x57, which the bus takes with its completion alone) -- address
/// [`SpUnit::Unit1`].  One device answers both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpUnit {
    Unit0,
    Unit1,
}

impl SpUnit {
    /// The service processor's slot `unit` is; `None` for a unit that is not one of its two.
    pub fn of(unit: BusUnit) -> Option<SpUnit> {
        match unit.number() {
            0 => Some(SpUnit::Unit0),
            1 => Some(SpUnit::Unit1),
            _ => None,
        }
    }

    /// The bus unit the slot is.
    pub fn unit(self) -> BusUnit {
        // Both within a unit number's five bits, checked when this compiles.
        const UNIT0: BusUnit = match BusUnit::new(0) {
            Some(u) => u,
            None => panic!(),
        };
        const UNIT1: BusUnit = match BusUnit::new(1) {
            Some(u) => u,
            None => panic!(),
        };
        match self {
            SpUnit::Unit0 => UNIT0,
            SpUnit::Unit1 => UNIT1,
        }
    }
}

/// A CE message as the bus carries it: the 12 data bytes of a class-[`crate::wire::MAINT_CLASS`]
/// doorbell to the service processor's unit 0, and the same shape for its acknowledgement.
/// `+0x00` is the type word, whose byte 3 ([`CeMessageBytes::type_byte`]) the system's router
/// matches a waiter by; `+0x04` and `+0x08` are the two payload words, all big-endian.  What a
/// type means is the service processor's, behind [`ServiceProcessorUnit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CeMessageBytes([u8; 12]);

impl CeMessageBytes {
    pub fn bytes(&self) -> &[u8; 12] {
        &self.0
    }

    /// The three big-endian words: the type word, then the payload words `+0x04` and `+0x08`.
    pub fn words(&self) -> [u32; 3] {
        let w = |o: usize| u32::from_be_bytes([self.0[o], self.0[o + 1], self.0[o + 2], self.0[o + 3]]);
        [w(0), w(4), w(8)]
    }

    /// `+0x00`, the type word.
    pub fn type_word(&self) -> u32 {
        self.words()[0]
    }

    /// `+0x03`, the type word's low byte: the byte the system's router matches a waiter by.
    pub fn type_byte(&self) -> u8 {
        self.0[3]
    }

    /// The acknowledgement of this message carrying `ack`: the request's type halfword, byte 2
    /// the return code and byte 3 `0x80 | (type & 0x7f)`, and `+0x04`/`+0x08` the payload.
    pub fn acknowledgement(&self, ack: CeAck) -> CeMessageBytes {
        let mut a = [0u8; 12];
        a[0..2].copy_from_slice(&self.0[0..2]);
        a[2] = ack.rc;
        a[3] = 0x80 | (self.0[3] & 0x7f);
        a[4..8].copy_from_slice(&ack.w4.to_be_bytes());
        a[8..12].copy_from_slice(&ack.w8.to_be_bytes());
        CeMessageBytes(a)
    }
}

/// A CE message as a doorbell's data bytes carry it.
impl From<[u8; 12]> for CeMessageBytes {
    fn from(bytes: [u8; 12]) -> CeMessageBytes {
        CeMessageBytes(bytes)
    }
}

/// An address in the service processor's own storage: the address a DMA request names the
/// service processor's side of the transfer by (its `word2`, a whole doubleword).  The system's
/// performance recorder reads the SP communication area at address 0.
///
/// `{:#x}` prints the number, as the trace always has.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SpAddress(u64);

impl SpAddress {
    pub fn get(self) -> u64 {
        self.0
    }
}

/// An SP storage address as the wire carries it.
impl From<u64> for SpAddress {
    fn from(a: u64) -> SpAddress {
        SpAddress(a)
    }
}

impl core::fmt::Debug for SpAddress {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "sp {:#x}", self.0)
    }
}

impl core::fmt::LowerHex for SpAddress {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::LowerHex::fmt(&self.0, f)
    }
}

/// The acknowledgement of a CE message, as the service processor gives it: `rc` is byte 2 of
/// the ack's type word (the caller's return code: 0 performed), `w4`/`w8` its payload words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CeAck {
    pub rc: u8,
    pub w4: u32,
    pub w8: u32,
}

/// What the service processor does with a CE message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CeAnswer {
    /// It acknowledges it: the bus posts the ack.
    Ack(CeAck),
    /// It takes the machine away from the processor -- the system's IPL request (the `0x4e`
    /// family, e.g. `0x14e` directed programmed IPL) or its power-off: no acknowledgement and no
    /// return, nothing of this IPL runs after it (as under the simulator environment, where the
    /// call never returns).  The bus posts nothing and tells the machine.
    Takes(SpTakes),
}

/// What the service processor does when it takes the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpTakes {
    /// It removes the processor's power.
    PowerOff,
    /// It cycles the processor's power and starts the IPL the system asked for.
    Ipl,
}

/// The service processor behind the bus unit: given the 12 bytes of a CE message the system
/// sent its unit, it answers with the acknowledgement the bus posts back.  Implemented outside
/// this crate, over the service processor's own message table.
pub trait ServiceProcessorUnit {
    fn ce_message(&mut self, ce: CeMessageBytes, step: u64) -> CeAnswer;
    /// A DMA into the service processor's storage ([`crate::wire::DmaDirection::ToSp`] to
    /// unit 0): the bus has read the bytes out of the system's storage; the service processor
    /// takes them, for `sp_addr`.  The rc is the service processor's (0 moved); the bus
    /// completes the request either way.
    fn dma_to_sp(&mut self, bytes: &[u8], sp_addr: SpAddress, step: u64) -> u32;
    /// A DMA out of the service processor's storage ([`crate::wire::DmaDirection::FromSp`] to
    /// unit 0): the `len` bytes at `sp_addr`, which the bus writes into the system's storage.
    fn dma_from_sp(&mut self, sp_addr: SpAddress, len: usize, step: u64) -> SpStorageRead;
}

/// What the service processor gives for a DMA out of its storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpStorageRead {
    /// The bytes its storage holds there.
    Bytes(Vec<u8>),
    /// Its storage there is not modelled: the bus supplies zeros and names it.  The reason is
    /// printed with the request.
    NotModelled(&'static str),
}
