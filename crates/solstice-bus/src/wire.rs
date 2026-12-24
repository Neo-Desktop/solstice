//! The direct-store wire: the adapter's register window and the doorbell.
//!
//! Nothing here reads guest memory; a register write is the whole input.

/// A direct-store I/O address:
/// `0x8010 << 48 | (high & 0x7f) << 41 | (bus & 0x1ff) << 32 | offset32`.
pub const VIO_TAG: u64 = 0x8010;

/// `bus` is the number of the SPD bus whose register window the address is in:
/// measured, the field follows the bus number the system was given (0, 1 and 2)
/// while the bus unit the system built stayed unit 1.  `high` is zero in every
/// address measured and is not decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VioAddress {
    pub high: u8,
    pub bus: u16,
    pub register: u32,
}

impl VioAddress {
    pub fn compose(bus: u8, register: u32) -> u64 {
        (VIO_TAG << 48) | ((bus as u64 & 0x1ff) << 32) | register as u64
    }
    /// Decode an effective address the guest stored to.  `None` if it is not in
    /// the direct-store I/O band at all.
    pub fn decode(ea: u64) -> Option<VioAddress> {
        if ea >> 48 != VIO_TAG {
            return None;
        }
        Some(VioAddress {
            high: ((ea >> 41) & 0x7f) as u8,
            bus: ((ea >> 32) & 0x1ff) as u16,
            register: (ea & 0xffff_ffff) as u32,
        })
    }
}

/// The registers of the window the guest writes or reads (all writes but the
/// SBSR).
pub mod reg {
    /// End of interrupt.
    pub const EOI: u32 = 0x0001_0400;
    /// End of interrupt, the second form.
    pub const EOI_WRITE: u32 = 0x0001_0458;
    /// Bus init, written ONCE before the bus is created; meaning not decoded.
    pub const INIT_A: u32 = 0x0003_0008;
    /// Bus init, written ONCE; meaning not decoded.
    pub const INIT_B: u32 = 0x0003_0010;
    /// The **interrupt-stack base**, written once at bus init, before the first
    /// doorbell.  This is how the IOP is told where to post.
    pub const STACK_BASE: u32 = 0x0003_0018;
    /// Cursor update: the host consumed a record, MORE are pending.
    pub const CURSOR_MORE: u32 = 0x0003_0200;
    /// Cursor update: the host consumed a record, the stack is DRAINED.
    pub const CURSOR_DRAINED: u32 = 0x0003_0208;
    /// The SBA status register (Sbsr), read by the bus's code and its time-out recovery.
    pub const SBSR: u32 = 0x0030_0b00;
    /// The Sbsr's AND port: a store clears the bits its value leaves out.
    pub const SBSR_AND: u32 = 0x0031_0b00;
    /// The Sbsr's OR port: a store sets the bits of its value.
    pub const SBSR_OR: u32 = 0x0032_0b00;
    /// The bus status word, polled by the time-out recovery until byte 0 bit `0x10` reads valid.
    pub const BSW: u32 = 0x0030_0b08;
    /// The bus status word's valid bit, the only one the recovery tests.
    pub const BSW_VALID: u64 = 0x1000_0000_0000_0000;
    /// The stuck-fault test register, read by the time-out recovery.
    pub const SFT: u32 = 0x0030_1708;
    /// Doorbell, for a message of length `0x28`.
    pub const DOORBELL_SHORT: u32 = 0x0030_0c00;
    /// Doorbell, for a message of any other length -- the one every command uses.
    pub const DOORBELL: u32 = 0x0030_0d00;
}

/// Offsets inside the twelve wire bytes (the 4-byte bus header of word0 plus
/// word1), i.e. message page `+0x00..+0x0b`.
pub mod wire_off {
    pub const RRCBLEN: usize = 0x01; // u16: total RRCB length, the walk's bound
    pub const FORM: usize = 0x03; // the form discriminator
    pub const TOKEN: usize = 0x04; // u32: the IO token of this request's RRCB
    pub const CONN: usize = 0x08; // u32: the BTM connection id
}

/// `page+0x03`.  Only `Token` puts an IO token at `+0x04`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// The ordinary request: `+0x04` is the token of an RRCB.
    Token,
    /// The guest's RESPONSE to an inbound record we posted: rrcblen 0, token 0,
    /// conn 0.  Nothing to DMA and no op-end owed — it is TAKEN.  `0x02`, or `0x42`: the
    /// same completed response, whose `+2` 0x80 (extended status stored) the unit does not
    /// act on -- the unit reads the extended status for `0x02` only, and the reply data for
    /// both ([`Doorbell::ext_stored`]).
    Response,
    /// `0xc2`, an ERROR COMPLETION of an inbound record we posted: `+4` the id its header
    /// named it by, `+8` the status.  No extended status or reply is stored for it.  The
    /// record is done with, as for a response.  The system sends it when it ends a request
    /// it will not answer, as for a record pending on a connection it is closing.
    ErrorResponse,
    /// `0x82`, the system's BUS ERROR CONDITION: it did NOT take a request this unit
    /// posted.  `+0x04` is the word at `+0x0c` of that request's buffer header -- the id
    /// the bus names every request by -- and `+0x08..+0x0b` the condition ([`Refusal`]).
    /// The system sends it when the request's connection group has no receive request
    /// free; the group then refuses every request until it has said so
    /// ([`Form::QueueAvailable`]) and the unit has answered with a RestartQ.
    Refused,
    /// `0x0f`, QUEUE SPACE AVAILABLE: a group that refused requests ([`Form::Refused`]) has
    /// a receive request free again.  `+0x07` is the group.  The unit answers with a
    /// RestartQ ([`RESTART_Q`], `+0x07` the group) and only then sends again.
    QueueAvailable,
    /// `0x07`, STORAGE AVAILABLE: the system's answer to the unit's storage request
    /// ([`STORAGE_REQUEST`]).  `+0x01` the requester id echoed, `+0x02` the status (0 the
    /// storage is given, 1 none to give, 2 the request was invalid), `+0x04` the token of
    /// the storage-list control block (SLCB) naming the pages, `+0x0a` its length.
    StorageAvailable,
    /// Any other form: `+0x04` is not a token and the correlator is not known.
    /// Say nothing.
    Other(u8),
}

/// The class of a message: the byte an inbound record carries at `+0x09`.  The bus
/// transport's own messages are class `0xc0`, and every [`Form`] is one of them.  A doorbell
/// carries the class in `word0` bits 51..57 (the class less its top bit), under the target
/// unit's number from bit 58: a request to unit 1 has `0x06` in `word0`'s top byte, class
/// `0xc0`.
pub use crate::ring::BTM_CLASS;

use crate::iommu::IoAddress;
use crate::spunit::SpAddress;

/// The number of a unit on an SPD bus: five bits, 0..31.  A doorbell's `word0` (and a DMA
/// request's) carries it in bits 1..5, the five bits under the top bit; a card holds the one a
/// direct-select `WriteAddress` assigned it, and reads it back at a direct-select completion's
/// `+0x0a`; a record the unit posts names its sender by it at `+0x08`.  The system numbers the
/// units it builds from 1; units 0 and 1 of the service processor's bus are the service
/// processor's own ([`crate::spunit::SpUnit`]).
///
/// `Display` and `Debug` print the bare number, as the trace always has.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct BusUnit(u8);

impl BusUnit {
    /// The five bits a unit number has.
    const BITS: u8 = 0x1f;

    /// Unit `n`; `None` past the five bits, 31.
    pub const fn new(n: u8) -> Option<BusUnit> {
        if n <= BusUnit::BITS {
            Some(BusUnit(n))
        } else {
            None
        }
    }

    /// The unit `word0` names: bits 1..5.  Every value of the five bits is a unit.
    pub fn of_word0(word0: u64) -> BusUnit {
        BusUnit(((word0 >> 58) & u64::from(BusUnit::BITS)) as u8)
    }

    /// The number, as the wire carries it.
    pub fn number(self) -> u8 {
        self.0
    }
}

impl core::fmt::Display for BusUnit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&self.0, f)
    }
}

impl core::fmt::Debug for BusUnit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(&self.0, f)
    }
}

impl solstice_formats::state::State for BusUnit {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.u8(self.0);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let n = r.u8()?;
        BusUnit::new(n).ok_or_else(|| r.error(&format!("bus unit {n} is past the five bits a unit number has")))
    }
}

/// A DMA request to a bus unit: the 0x28-byte message the system writes as five doublewords
/// to [`reg::DOORBELL_SHORT`] (one store per word; the fifth ends it).  The short doorbell
/// carries nothing else.  The completion the system waits for is an SSOPC record
/// ([`crate::ring::OPCODE_SSOPC`]) in either direction.
///
/// `word0` is not a doorbell's unit-and-class word: bits 0..5 are the unit (byte 0 `& 0x7c` =
/// the unit's number `<< 2`), bit 6 ([`DMA_TO_SP_BIT`]) the direction, bits 7..9 a three-bit
/// field ([`DmaRequest::field`], traced, not interpreted), byte 1 bit `0x01` a 64-bit system
/// address, bytes 5..7 the length.  `word1` is the system's I/O address (TCE-mapped), `word2`
/// the service processor's storage address; words 3 and 4 are zero.  The SP communication
/// area's read rings `0100000000000080 0000000000021000 0 0 0` (0x80 bytes FROM the SP); a VPD
/// write rings `0300000000000064 0000000000021000 0 0 0` (0x64 bytes TO the SP).
pub const DMA_TO_SP_BIT: u64 = 1 << 57;
/// The doublewords of a message on [`reg::DOORBELL_SHORT`].
pub const SHORT_MESSAGE_WORDS: usize = 5;

/// Which way a DMA request moves the bytes: to the service processor (the system copies its
/// buffer into a bounce buffer before the request) or from it (the system copies the bounce
/// buffer back after the completion).  The system counts each direction's completions apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaDirection {
    /// The service processor's storage is read into the system's (the SP communication area).
    FromSp,
    /// The system's storage is written into the service processor's (a VPD write's record).
    ToSp,
}

/// A DMA request, decoded from the five doublewords of [`reg::DOORBELL_SHORT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaRequest {
    /// The bus unit `word0` addresses (bits 1..5, as a doorbell's).
    pub unit: BusUnit,
    pub direction: DmaDirection,
    pub len: u32,
    /// The system's I/O address (`word1`), translated by the unit's TCE window.
    pub io_addr: IoAddress,
    /// The service processor's storage address (`word2`).
    pub sp_addr: SpAddress,
    pub words: [u64; SHORT_MESSAGE_WORDS],
}

impl DmaRequest {
    pub fn decode(words: [u64; SHORT_MESSAGE_WORDS]) -> DmaRequest {
        DmaRequest {
            unit: BusUnit::of_word0(words[0]),
            direction: if words[0] & DMA_TO_SP_BIT != 0 { DmaDirection::ToSp } else { DmaDirection::FromSp },
            len: (words[0] & 0xff_ffff) as u32,
            io_addr: IoAddress::from(words[1]),
            sp_addr: SpAddress::from(words[2]),
            words,
        }
    }

    /// `word0` bits 7..9: a field the system builds from the bus's and the target unit's state
    /// (4 on every request seen); traced, not interpreted.
    pub fn field(&self) -> u8 {
        ((self.words[0] >> 54) & 7) as u8
    }
}

/// Class `0xce`: a maintenance message to the unit, outside the bus transport.  `+0x03` is
/// its kind; the unit's answers are the same class.
pub const MAINT_CLASS: u8 = 0xce;

/// Class `0xcf`: the SPD bus's IPL message class, 12 data bytes whose `+0x03` is the message
/// type ([`IplMessage`]).  Two senders use it at IPL: the system's service-processor unit sends
/// its own unit 0 the OLC request (data `00000071 F0F0F0F0 0F0F0F0F`), answered by an inbound
/// class-[`MAINT_CLASS`] message whose `+0x03` is [`OLC_ANSWER`] (the continue message); and the
/// install of a walked IOP sends the IOP a GLD, then an ISL, each answered by the IOP with an
/// inbound message of THIS class ([`IplMessage::GldAck`], [`IplMessage::IslAck`]), after which
/// the IOP announces its own load with [`IplMessage::Olc`].
pub const IPL_CLASS: u8 = 0xcf;
/// The same class, under the name the service processor's exchange is known by.
pub const OLC_CLASS: u8 = IPL_CLASS;
/// `+0x03` of the SP's OLC request (`00000071 …`): [`IplMessage::Olc`].
pub const OLC_REQUEST: u8 = 0x71;
/// `+0x03` of the OLC answer: the continue message (class [`MAINT_CLASS`], type `0x70`).
pub const OLC_ANSWER: u8 = 0x70;

/// The IPL messages (class [`IPL_CLASS`]) by their type byte `+0x03`, as the system's IOP
/// router dispatches them and its senders build them.  The system sends an IOP the first
/// four; an IOP sends the system the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IplMessage {
    /// `0x02`, GLD -- "get LID": the system asks a freshly walked IOP which load (LID) it
    /// needs.  Byte `+0x02` carries two flag bits from the install parameters (`0x04` in every
    /// IPL seen); `+0x04..` zero.  Answered by [`IplMessage::GldAck`] within 64 s.
    Gld,
    /// `0x20`, ISL -- the load order: `+0x02` flags, `+0x04` the load-source unit-address
    /// size, `+0x06..` the unit address, `+0x08` the LID the IOP named.
    /// Answered by [`IplMessage::IslAck`]; then the IOP loads and sends [`IplMessage::Olc`].
    Isl,
    /// `0x72`, RT -- reset type.
    Rt,
    /// `0x03`, LFS -- a host-driven load step: the system moves a load into an IOP whose GLD
    /// named an m68k IOP program (a 2617's), one step at a time, `+0x04` and `+0x08` the step's
    /// words (not decoded).  Answered by [`IplMessage::LfsAck`].
    Lfs,
    /// `0x01`, a message whose name is not known: the CISC system sends it to an IOP before
    /// the GLD of its install, and again on its own, and takes the answer
    /// [`IplMessage::Cf01Ack`] with `+0x02` `0x00` as success.  The RISC system sends it to an IOP of its own beside the load source's (a 2617), not to that IOP.
    Cf01,
    /// `0x82`, the IOP's answer to a GLD: `+0x02` `0x00` and `+0x04` the LID it needs; `0x30`
    /// "already loaded" (taken only from a remote processor); `0x35` "ask again".
    GldAck,
    /// `0xa0`, the IOP's answer to an ISL: `+0x02` `0x00` accepted, `0x30` already loaded (a
    /// remote processor only), `0x33` busy, ask again.
    IslAck,
    /// `0x83`, the IOP's answer to an LFS (a host-driven load step).
    LfsAck,
    /// `0x80`, the IOP's answer to a message wrap (bus test).
    MwAck,
    /// `0x81`, the IOP's answer to [`IplMessage::Cf01`]: `+0x02` `0x00`, the rest zero.
    Cf01Ack,
    /// `0x70`, RL -- the IOP asks the system to load it after all (`+0x04` the LID).
    Rl,
    /// `0x71`, OLC -- "operational load complete": the sender announces it is loaded and
    /// running.  The service-processor unit's IPL sends it to the SP (unit 0); an IOP sends
    /// it to the system once its ISL is done.
    Olc,
}

impl IplMessage {
    pub fn of(kind: u8) -> Option<IplMessage> {
        Some(match kind {
            0x02 => IplMessage::Gld,
            0x20 => IplMessage::Isl,
            0x72 => IplMessage::Rt,
            0x03 => IplMessage::Lfs,
            0x01 => IplMessage::Cf01,
            0x82 => IplMessage::GldAck,
            0xa0 => IplMessage::IslAck,
            0x83 => IplMessage::LfsAck,
            0x80 => IplMessage::MwAck,
            0x81 => IplMessage::Cf01Ack,
            0x70 => IplMessage::Rl,
            0x71 => IplMessage::Olc,
            _ => return None,
        })
    }

    pub fn kind(self) -> u8 {
        match self {
            IplMessage::Gld => 0x02,
            IplMessage::Isl => 0x20,
            IplMessage::Rt => 0x72,
            IplMessage::Lfs => 0x03,
            IplMessage::Cf01 => 0x01,
            IplMessage::GldAck => 0x82,
            IplMessage::IslAck => 0xa0,
            IplMessage::LfsAck => 0x83,
            IplMessage::MwAck => 0x80,
            IplMessage::Cf01Ack => 0x81,
            IplMessage::Rl => 0x70,
            IplMessage::Olc => 0x71,
        }
    }

    /// The IOP's answer to a message the system sends it, where it has one.
    pub fn ack(self) -> Option<IplMessage> {
        match self {
            IplMessage::Gld => Some(IplMessage::GldAck),
            IplMessage::Isl => Some(IplMessage::IslAck),
            IplMessage::Cf01 => Some(IplMessage::Cf01Ack),
            IplMessage::Lfs => Some(IplMessage::LfsAck),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            IplMessage::Gld => "GLD (get LID)",
            IplMessage::Isl => "ISL (load order)",
            IplMessage::Rt => "RT (reset type)",
            IplMessage::Lfs => "LFS (load step)",
            IplMessage::Cf01 => "IPL message 0x01",
            IplMessage::GldAck => "GLD ack",
            IplMessage::IslAck => "ISL ack",
            IplMessage::LfsAck => "LFS ack",
            IplMessage::MwAck => "message-wrap ack",
            IplMessage::Cf01Ack => "IPL message 0x01 ack",
            IplMessage::Rl => "RL (request load)",
            IplMessage::Olc => "OLC (operational load complete)",
        }
    }
}

/// A direct-select command: a bus message the controller itself answers, addressed to a CARD
/// (one-hot in data bytes 0..1, `0x4000 >> (card-1)`) and a board (bytes 2..3) rather than to a
/// unit.  The class bits of `word0` carry the command.  The system's slot walk probes every
/// card with one and the service-processor IPL addresses its unit with two.  Each completes
/// with ONE flow-control record whose status bytes say present or absent
/// ([`crate::ring::DirectSelectStatus`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectSelect {
    /// `0xb1`: is a card there, and acknowledged?  The walk's first probe of every card.
    ReadImmStatus,
    /// `0xb0`: the unit number the card holds, read back in the record's `+0x0a`.
    ReadAddress,
    /// `0xff`: reset the card; the walk's second probe of a card whose status was bad.
    UnitReset,
    /// `0xf0`: assign the card the unit number in `word0`'s unit field (bits 1..5).
    WriteAddress,
    /// `0xf2`: enable the card (its unit's install sequence; not the walk's).
    Enable,
}

impl DirectSelect {
    pub fn of(class: u8) -> Option<DirectSelect> {
        Some(match class {
            0xb1 => DirectSelect::ReadImmStatus,
            0xb0 => DirectSelect::ReadAddress,
            0xff => DirectSelect::UnitReset,
            0xf0 => DirectSelect::WriteAddress,
            0xf2 => DirectSelect::Enable,
            _ => return None,
        })
    }

    pub fn class(self) -> u8 {
        match self {
            DirectSelect::ReadImmStatus => 0xb1,
            DirectSelect::ReadAddress => 0xb0,
            DirectSelect::UnitReset => 0xff,
            DirectSelect::WriteAddress => 0xf0,
            DirectSelect::Enable => 0xf2,
        }
    }

    /// Data length 4: the doorbell is `word0` ALONE (8 bytes), and the first store rings.
    /// The others carry 12 data bytes and ring on the second word as every message does.
    pub fn short(self) -> bool {
        matches!(self, DirectSelect::ReadImmStatus | DirectSelect::ReadAddress)
    }

    pub fn name(self) -> &'static str {
        match self {
            DirectSelect::ReadImmStatus => "ReadImmStatus",
            DirectSelect::ReadAddress => "ReadAddress",
            DirectSelect::UnitReset => "UnitReset",
            DirectSelect::WriteAddress => "WriteAddress",
            DirectSelect::Enable => "Enable",
        }
    }
}

/// The card a direct-select's one-hot mask names (`0x4000 >> (card-1)`, cards 1..15); `None`
/// for a mask with no bit set, which is how the service-processor unit resets its own unit 0.
pub fn card_of(mask: u16) -> Option<u8> {
    let mask = mask & 0x7fff;
    (mask != 0).then(|| (15 - mask.trailing_zeros()) as u8)
}

/// The maintenance kinds the bus knows.
pub mod maint {
    /// `0x00`, GET DATA: the system asks the unit for a block of its maintenance data
    /// (`+0x0a` the bytes wanted).  The system sends it to a unit that has left a request
    /// unanswered for a long while.
    pub const GET_DATA: u8 = 0x00;
    /// `0x80`, the GET DATA ACK: `+0x02` the status, `+0x04` (u16) the bytes this answer gave.
    /// Status 0 is a block given with more to follow, 1 the last block; 1 with 0 bytes says
    /// the data ends and there is none.
    pub const GET_DATA_ACK: u8 = 0x80;
    /// The status of the last block.
    pub const LAST_BLOCK: u8 = 0x01;
}

impl Form {
    pub fn of(b: u8) -> Form {
        match b {
            0x01 => Form::Token,
            0x02 | 0x42 => Form::Response,
            0xc2 => Form::ErrorResponse,
            0x82 => Form::Refused,
            0x0f => Form::QueueAvailable,
            0x07 => Form::StorageAvailable,
            other => Form::Other(other),
        }
    }
}

/// `+0x08..+0x0b` of a [`Form::Refused`]: `+0x08` the high nibble the kind of request
/// refused (1 a server opstart, whose RRCB is in the system's storage; 3 a requestor
/// opstart), its low nibble and `+0x09` the condition, `+0x0a` the group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// `10 01 gg 00` (`30 01 gg 00` for a requestor opstart): the group has no receive
    /// request free (queue full).  The request is the unit's still, to send again once the
    /// group is restarted.
    QueueFull { group: u8 },
    /// `11 cc ..`/`31 cc ..`: the request's RRCB failed to activate (`cc` = 0x22 a bad
    /// token or TCE, 0x16 a bad length, 0x11/0x12/0x13/0x25 a bad descriptor).  Sending it
    /// again fails again.
    Failed { code: u8 },
    /// Anything else, kept whole.
    Other(u32),
}

impl Refusal {
    pub fn of(word: u32) -> Refusal {
        let b = word.to_be_bytes();
        match (b[0], b[1]) {
            (0x10 | 0x30, 0x01) => Refusal::QueueFull { group: b[2] },
            (0x11 | 0x31, code) => Refusal::Failed { code },
            _ => Refusal::Other(word),
        }
    }
}

/// The form of the unit's STORAGE REQUEST: `+0x01` a requester id, `+0x02` flags (0),
/// `+0x06` the bytes wanted (u16), `+0x0a` the size of one buffer (u16), which divides it
/// and is at most a page.  The system answers with storage mapped into the unit's window
/// for the unit to write, its pages named in an SLCB ([`Form::StorageAvailable`]).  They
/// are the unit's until it returns them.
pub const STORAGE_REQUEST: u8 = 0x06;

/// The form of the system's BUIP (bus unit initialization) to a unit: its transport bytes,
/// which the unit echoes with the protocols it offers.
pub const BUIP: u8 = 0x0e;

/// An SLCB, as the system builds it: `+0x04` the count of pages (u16, at most 16), `+0x06`
/// the page size, and from `+0x08` one u32 token per page.
pub mod slcb {
    pub const COUNT: usize = 0x04;
    pub const TOKENS: usize = 0x08;
    pub const MAX: usize = 16;
}

/// The form of the unit's RestartQ, its answer to [`Form::QueueAvailable`]: `+0x07` the
/// group.  The system sends the same message when it is the one answering a queue-available.
pub const RESTART_Q: u8 = 0x0d;

/// The default (unassigned) connection: `page+0x08 == 0xffffffff` means this
/// message is an IPCF **open**.
pub const DEFAULT_CONN: u32 = 0xffff_ffff;

/// What a doorbell's `word0` addresses: a bus unit, with a message of a class, or -- a
/// direct-select -- a card, with a command the controller itself answers.
///
/// The class bits (51..57, the class less its top bit) say which: a direct-select's command
/// code is a class of its own ([`DirectSelect::of`]).  A message's unit is bits 1..5.  A
/// direct-select names its card in the data bytes instead ([`Doorbell::card`],
/// [`Doorbell::board`]), and on the wire bit 5 carries the command's high bit (the unit-0
/// UnitReset rings as `0x07f8…`, bit 58 set over `0x7f << 51`), so the unit field reads 1 for
/// one; a `WriteAddress`'s unit field is the unit number being ASSIGNED.  How the two share
/// bit 5 is not modelled, and only unit 1 is assigned here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addressee {
    /// A message to the bus unit `unit`, of the class `class` ([`BTM_CLASS`] unless `word0`
    /// says otherwise).  [`Doorbell::form`] means something only for the bus transport's class.
    Unit { unit: BusUnit, class: u8 },
    /// A direct-select `command`, to the card the data bytes name.  `unit_field` is `word0`'s
    /// bits 1..5 as the wire carries them: a `WriteAddress`'s unit to assign
    /// ([`Addressee::assigns`]); for any other command its low bit is the command's high bit.
    Card { command: DirectSelect, unit_field: BusUnit },
}

impl Addressee {
    /// What `word0` addresses.
    pub fn of(word0: u64) -> Addressee {
        let (class, unit) = (Doorbell::class_of(word0), BusUnit::of_word0(word0));
        match DirectSelect::of(class) {
            Some(command) => Addressee::Card { command, unit_field: unit },
            None => Addressee::Unit { unit, class },
        }
    }

    /// `word0`'s class bits, with the top bit set: a message's class, or a direct-select's
    /// command code ([`DirectSelect::class`]).
    pub fn class(self) -> u8 {
        match self {
            Addressee::Unit { class, .. } => class,
            Addressee::Card { command, .. } => command.class(),
        }
    }

    /// The unit number a direct-select `WriteAddress` assigns its card; `None` for any other.
    pub fn assigns(self) -> Option<BusUnit> {
        match self {
            Addressee::Card { command: DirectSelect::WriteAddress, unit_field } => Some(unit_field),
            _ => None,
        }
    }
}

/// A decoded doorbell.  The whole input of an exchange; no memory read yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Doorbell {
    pub wire: [u8; 12],
    /// What `word0` addresses: a bus unit, or a card.
    pub to: Addressee,
    pub form: Form,
    pub token: u32,
    pub conn: u32,
    pub rrcb_len: u16,
}

impl Doorbell {
    /// The two words the adapter is given: the guest stores `word0` then `word1`
    /// to the doorbell register, and the SECOND store is the one that rings.
    /// `word0`'s low four bytes are the bus header.
    pub fn decode(word0: u64, word1: u64) -> Doorbell {
        let mut wire = [0u8; 12];
        wire[0..4].copy_from_slice(&word0.to_be_bytes()[4..8]);
        wire[4..12].copy_from_slice(&word1.to_be_bytes());
        Doorbell { to: Addressee::of(word0), ..Doorbell::from_wire(wire) }
    }

    /// The class `word0` names: bits 51..57, with the top bit set.  A `word0` with none of
    /// those bits, which names only the doorbell's first four wire bytes, is the bus
    /// transport's.
    fn class_of(word0: u64) -> u8 {
        match ((word0 >> 51) & 0x7f) as u8 {
            0 => BTM_CLASS,
            c => c | 0x80,
        }
    }

    pub fn from_wire(wire: [u8; 12]) -> Doorbell {
        let g16 = |o: usize| u16::from_be_bytes([wire[o], wire[o + 1]]);
        let g32 = |o: usize| u32::from_be_bytes([wire[o], wire[o + 1], wire[o + 2], wire[o + 3]]);
        Doorbell {
            wire,
            to: Addressee::Unit { unit: BusUnit::default(), class: BTM_CLASS },
            form: Form::of(wire[wire_off::FORM]),
            token: g32(wire_off::TOKEN),
            conn: g32(wire_off::CONN),
            rrcb_len: g16(wire_off::RRCBLEN),
            }
    }

    /// Did the guest store an extended status for this [`Form::Response`]?  `+2` 0x80 on a
    /// form `0x02`; a form `0x42` never has the unit fetch one, whatever `+2` says.
    pub fn ext_stored(&self) -> bool {
        self.wire[wire_off::FORM] == 0x02 && self.wire[2] & 0x80 != 0
    }

    /// `+0x07`: the connection group a [`Form::QueueAvailable`] names.
    pub fn group(&self) -> u8 {
        self.wire[7]
    }

    /// `+0x01` and `+0x02` of a [`Form::StorageAvailable`]: the requester id and the status.
    pub fn storage_status(&self) -> (u8, u8) {
        (self.wire[1], self.wire[2])
    }

    /// `+0x08..+0x0b` of a [`Form::ErrorResponse`]: the status the system ended the record
    /// with.  The same word a request names its connection by ([`Doorbell::conn`]).
    pub fn status(&self) -> u32 {
        self.conn
    }

    /// `+0x08..+0x0b` of a [`Form::Refused`].
    pub fn refusal(&self) -> Refusal {
        Refusal::of(self.conn)
    }

    pub fn is_open(&self) -> bool {
        self.conn == DEFAULT_CONN
    }

    /// A direct-select's card: the one-hot mask in data bytes 0..1 ([`card_of`]).
    pub fn card(&self) -> Option<u8> {
        card_of(u16::from_be_bytes([self.wire[0], self.wire[1]]))
    }

    /// A direct-select's board: data bytes 2..3, the low three bits.
    pub fn board(&self) -> u8 {
        (u16::from_be_bytes([self.wire[2], self.wire[3]]) & 7) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vio_address_round_trips_a_real_doorbell() {
        // every doorbell of a D IPL on bus 1.
        let ea = VioAddress::compose(1, reg::DOORBELL);
        assert_eq!(ea, 0x8010_0001_0030_0d00);
        let d = VioAddress::decode(ea).unwrap();
        assert_eq!((d.high, d.bus, d.register), (0, 1, reg::DOORBELL));
        assert!(VioAddress::decode(0xc000_0000_0000_0000).is_none());
    }

    #[test]
    fn stack_base_register_is_the_one_that_carries_the_ring() {
        // the interrupt-stack base: 0x8010000100030018 = 0x8000000002dad000.
        let ea = VioAddress::compose(1, reg::STACK_BASE);
        assert_eq!(ea, 0x8010_0001_0003_0018);
    }

    #[test]
    fn doorbell_decodes_a_real_open() {
        // form 0x01, token, conn 0xffffffff (the default = an open).
        let wire: [u8; 12] = [0x00, 0x00, 0x28, 0x01, 0x00, 0x0a, 0x10, 0x00, 0xff, 0xff, 0xff, 0xff];
        let d = Doorbell::from_wire(wire);
        assert_eq!(d.form, Form::Token);
        assert_eq!(d.rrcb_len, 0x0028);
        assert_eq!(d.token, 0x000a_1000);
        assert!(d.is_open());
    }

    #[test]
    fn word0_names_the_class_under_the_unit_number() {
        // A request to unit 1 (the bus transport) and a maintenance GET DATA to it.
        let req = Doorbell::decode(0x0600_0000_0000_3801, 0x000b_1010_0000_0003);
        assert_eq!((req.to.class(), req.form), (BTM_CLASS, Form::Token));
        let gd = Doorbell::decode(0x0670_0000_0000_0900, 0x0000_0000_0009_1000);
        assert_eq!(gd.to, Addressee::Unit { unit: BusUnit::new(1).unwrap(), class: MAINT_CLASS });
        assert_eq!(gd.wire, [0, 0, 0x09, maint::GET_DATA, 0, 0, 0, 0, 0, 0x09, 0x10, 0]);
        assert_eq!(Doorbell::decode(0x2, 0).to.class(), BTM_CLASS);
    }

    #[test]
    fn the_class_is_bits_51_to_57_whatever_the_unit_and_the_bits_below() {
        // Unit 3 (bits 58 and up) does not reach the class; neither do bit 50 and below.
        assert_eq!(Doorbell::class_of(0x0e70_0000_0000_0900), MAINT_CLASS);
        assert_eq!(Doorbell::class_of(0x0e00_0000_0000_0000), BTM_CLASS);
        assert_eq!(Doorbell::class_of(0x0604_ffff_ffff_ffff), BTM_CLASS);
        assert_eq!(Doorbell::class_of(0xfe00_0000_0000_0000), BTM_CLASS);
        // Every class bit set.
        assert_eq!(Doorbell::class_of(0x03f8_0000_0000_0000), 0xff);
    }

    #[test]
    fn a_direct_select_names_its_command_card_board_and_unit() {
        // The UnitReset the service-processor unit's IPL sends: command 0x7f in the class bits,
        // card mask 0, board 0, unit 0, as the wire carries it.
        let d = Doorbell::decode(0x07f8_0000_0000_0000, 0);
        let one = BusUnit::new(1).unwrap();
        assert_eq!((d.to.class(), d.to), (0xff, Addressee::Card { command: DirectSelect::UnitReset, unit_field: one }));
        // bit 5 is the command's high bit on the wire, so the unit field reads 1 for unit 0;
        // it assigns nothing.
        assert_eq!((d.to.assigns(), d.card(), d.board()), (None, None, 0));
        // ReadImmStatus of card 1, board 0: 0x31 in the class bits (+ the high bit in bit 5),
        // mask 0x4000; an 8-byte doorbell.
        let d = Doorbell::decode(0x0588_0000_4000_0000, 0);
        assert_eq!(d.to, Addressee::Card { command: DirectSelect::ReadImmStatus, unit_field: one });
        assert!(DirectSelect::ReadImmStatus.short());
        assert_eq!((d.to.assigns(), d.card(), d.board()), (None, Some(1), 0));
        // WriteAddress assigning unit 1 to card 1: unit field 1, command 0x70.
        let d = Doorbell::decode(0x0780_0000_4000_0000, 0);
        assert_eq!(d.to, Addressee::Card { command: DirectSelect::WriteAddress, unit_field: one });
        assert_eq!((d.to.assigns(), d.card()), (Some(one), Some(1)));
        assert!(!DirectSelect::WriteAddress.short());
        // The card mask: card 1 is 0x4000, card 15 is 0x0001, 0 is no card.
        assert_eq!((card_of(0x4000), card_of(0x0001), card_of(0x0400), card_of(0)), (Some(1), Some(15), Some(5), None));
        // The CE message classes are not direct-selects.
        assert_eq!(DirectSelect::of(MAINT_CLASS), None);
        assert_eq!(DirectSelect::of(OLC_CLASS), None);
        // Unit 1 of a maintenance message.
        assert_eq!(Doorbell::decode(0x0670_0000_0000_0900, 0).to, Addressee::Unit { unit: one, class: MAINT_CLASS });
        // A unit number has five bits.
        assert_eq!((BusUnit::new(31).map(BusUnit::number), BusUnit::new(32)), (Some(31), None));
        assert_eq!(BusUnit::of_word0(0xffff_ffff_ffff_ffff).number(), 31);
    }

    #[test]
    fn form_two_is_a_response_and_owes_nothing() {
        let wire = [0u8; 12];
        let mut w = wire;
        w[wire_off::FORM] = 0x02;
        assert_eq!(Doorbell::from_wire(w).form, Form::Response);
        assert_eq!(Doorbell::from_wire(wire).form, Form::Other(0));
    }

    #[test]
    fn forms_0x42_and_0xc2_are_a_plain_and_an_error_response() {
        let mut w = [0u8; 12];
        w[2] = 0x80;
        w[wire_off::FORM] = 0x02;
        assert!(Doorbell::from_wire(w).ext_stored());
        w[wire_off::FORM] = 0x42;
        let d = Doorbell::from_wire(w);
        assert_eq!(d.form, Form::Response);
        assert!(!d.ext_stored(), "a 0x42 has no extended status fetched");
        w[wire_off::FORM] = 0xc2;
        assert_eq!(Doorbell::from_wire(w).form, Form::ErrorResponse);
        w[wire_off::FORM] = 0x82;
        assert_eq!(Doorbell::from_wire(w).form, Form::Refused);
    }

    #[test]
    fn a_refusal_names_the_request_and_why_and_a_queue_available_its_group() {
        // What the system's queue-full refusal is: +3 0x82, +4 the refused RRCB's +0x0c
        // (zero), +8 10 01 gg 00 (30 01 gg 00 for a remote group).
        let d = Doorbell::from_wire([0, 0, 0, 0x82, 0, 0, 0, 0, 0x10, 0x01, 0x07, 0x00]);
        assert_eq!(d.form, Form::Refused);
        assert_eq!(d.refusal(), Refusal::QueueFull { group: 7 });
        assert_eq!(Refusal::of(0x3001_0700), Refusal::QueueFull { group: 7 });
        let failed = Doorbell::from_wire([0, 0, 0, 0x82, 0, 0x05, 0x70, 0, 0x31, 0x22, 0, 0]);
        assert_eq!(failed.refusal(), Refusal::Failed { code: 0x22 });
        assert_eq!(Refusal::of(0x5555_0000), Refusal::Other(0x5555_0000));
        // Queue space available: word +0 = 0x0000000f, +7 the group.
        let q = Doorbell::from_wire([0, 0, 0, 0x0f, 0, 0, 0, 0x07, 0, 0, 0, 0]);
        assert_eq!((q.form, q.group()), (Form::QueueAvailable, 7));
    }
}
