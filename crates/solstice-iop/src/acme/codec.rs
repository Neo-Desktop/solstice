//! The Acme LAP/LLC records: the lower interface an IOP task speaks to the LLC `a1000040` and the
//! Ethernet MAC/LAP `a1000049`, operations `0x0390`-`0x0394` at record `+0x06`.
//!
//! These are not Bali records: no Acme record ever reaches `crate::lan`'s decoder.  The layouts
//! are the minimum extents the guest task's builders and handlers touch; a field not named
//! there is not read, and none is given a meaning the evidence does not carry.  Every
//! multi-byte field is big-endian, read through [`RecordView`], never through a host struct.

use super::guest::{slice, GuestAddr, GuestFault, GuestMemory, Record, RecordView};

/// An Acme operation (record `+0x06`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    LapInit,
    Transmit,
    Receive,
    OpenSap,
    CloseSap,
}

impl Op {
    pub const fn code(self) -> u16 {
        match self {
            Op::LapInit => 0x0390,
            Op::Transmit => 0x0391,
            Op::Receive => 0x0392,
            Op::OpenSap => 0x0393,
            Op::CloseSap => 0x0394,
        }
    }
    pub fn of(code: u16) -> Option<Op> {
        [Op::LapInit, Op::Transmit, Op::Receive, Op::OpenSap, Op::CloseSap].into_iter().find(|o| o.code() == code)
    }
    pub const fn name(self) -> &'static str {
        match self {
            Op::LapInit => "LAP initialize",
            Op::Transmit => "LAP transmit",
            Op::Receive => "LAP receive indication",
            Op::OpenSap => "open SAP",
            Op::CloseSap => "close SAP",
        }
    }
    /// The least extent the builder (or, for a receive, the handler) touches.
    pub const fn minimum(self) -> u32 {
        match self {
            Op::LapInit => 0x12,
            Op::Transmit => 0x2c,
            Op::Receive => 0x26,
            Op::OpenSap | Op::CloseSap => 0x1c,
        }
    }
}

/// The common head: `+0x04` the caller's tag, `+0x06` the operation.
pub mod off {
    pub const TAG: u32 = 0x04;
    pub const OP: u32 = 0x06;
    pub const CONNECTION: u32 = 0x08;
    pub const CONTEXT: u32 = 0x0c;
    pub const CORRELATOR: u32 = 0x10;
}

/// Why a record was not decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodecError {
    Guest(GuestFault),
    /// A `0x03xx` (or any other) operation Acme does not define: a structured refusal, never a
    /// fall-through to another protocol's decoder.
    Unsupported { op: u16, record: GuestAddr },
    /// An operation only the IOP originates (`0x0392`) arrived as a request.
    NotARequest { op: Op, record: GuestAddr },
}

impl From<GuestFault> for CodecError {
    fn from(f: GuestFault) -> CodecError {
        CodecError::Guest(f)
    }
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CodecError::Guest(g) => write!(f, "{g}"),
            CodecError::Unsupported { op, record } => write!(f, "Acme operation {op:#06x} at {record:#010x} is not one Acme defines (not decoded as Bali either)"),
            CodecError::NotARequest { op, record } => write!(f, "{} ({:#06x}) at {record:#010x} is an indication the IOP sends, not a request", op.name(), op.code()),
        }
    }
}

/// `0x0390` LAP initialize (minimum `0x12`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LapInit {
    pub tag: u16,
    pub connection: u32,
    pub correlation: u32,
    pub correlator: u16,
}

/// `0x0391` LAP transmit (minimum `0x2c`), its frame and address copied out of guest storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transmit {
    pub tag: u16,
    /// `+0x08`: the datagram's field `+0x04` (its meaning not established).
    pub datagram: u32,
    /// `+0x0c`: the frame buffer's guest address.
    pub frame_at: GuestAddr,
    /// `+0x10`: the frame's length (the caller's offset plus a derived count).
    pub frame_len: u16,
    /// `+0x12`, `+0x14`, `+0x1c`, `+0x20`, `+0x22`: not decoded beyond being carried.
    pub derived: u16,
    pub caller_value: u32,
    pub routing: u32,
    pub optional_count: u8,
    pub caller_byte: u8,
    /// `+0x18`: the guest address of the inline address bytes (normally `record + 0x26`).
    pub address_at: GuestAddr,
    /// The six address bytes at `+0x18` (a destination MAC by their use).
    pub destination: [u8; 6],
    /// The frame's bytes, copied before the exchange completes.
    pub frame: Vec<u8>,
}

/// `0x0393` open SAP (minimum `0x1c`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenSap {
    pub tag: u16,
    pub connection: u32,
    /// `+0x0c`: the interface's context, an opaque correlation to the lower layer.
    pub context: u32,
    pub correlator: u16,
    /// `+0x12`: the class the builder derived from the SAP byte ([`sap_class`]).
    pub class: u16,
    pub sap: u8,
    pub config_0c: u32,
    pub config_10: u16,
}

/// `0x0394` close SAP (minimum `0x1c`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloseSap {
    pub tag: u16,
    pub connection: u32,
    pub context: u32,
    /// `+0x10`: close-info `+0x00`.
    pub info_00: u32,
    /// `+0x14`: fixed 1 where the guest builds it.
    pub fixed: u8,
    /// `+0x15`: close-info `+0x05` (the SAP byte by its place).
    pub sap: u8,
    pub info_06: u32,
    pub info_0a: u16,
}

/// A decoded Acme request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    LapInit(LapInit),
    Transmit(Transmit),
    OpenSap(OpenSap),
    CloseSap(CloseSap),
}

impl Request {
    pub fn op(&self) -> Op {
        match self {
            Request::LapInit(_) => Op::LapInit,
            Request::Transmit(_) => Op::Transmit,
            Request::OpenSap(_) => Op::OpenSap,
            Request::CloseSap(_) => Op::CloseSap,
        }
    }
}

/// The SAP class `0x0393`'s builder puts at `+0x12`: 2 for SAPs `0x00` and `0xaa`, 1 for `0xe0`
/// and `0xff`, 0 for every other.
pub const fn sap_class(sap: u8) -> u16 {
    match sap {
        0x00 | 0xaa => 2,
        0xe0 | 0xff => 1,
        _ => 0,
    }
}

/// The upper task's error for a nonzero LCS status (as the task's completion handler maps it): 1-6 map to
/// `0x39003210`-`0x39003260`, any other nonzero to `0x39003200`; zero is success (`None`).
pub const fn lcs_upper_error(status: u32) -> Option<u32> {
    match status {
        0 => None,
        1..=6 => Some(0x3900_3200 + status * 0x10),
        _ => Some(0x3900_3200),
    }
}

/// The operation of the record at `at`, read before its body.
pub fn op_of<M: GuestMemory + ?Sized>(mem: &M, at: Record) -> Result<u16, CodecError> {
    Ok(RecordView::of(mem, at, off::OP + 2, "an Acme record's head")?.be16(off::OP)?)
}

/// Decode the request at `at`: its head, then its body at the operation's minimum extent, and
/// for a transmit the frame and the address bytes its pointers name, copied out.
pub fn decode<M: GuestMemory + ?Sized>(mem: &M, at: Record) -> Result<Request, CodecError> {
    let code = op_of(mem, at)?;
    let op = Op::of(code).ok_or(CodecError::Unsupported { op: code, record: at.addr })?;
    let v = RecordView::of(mem, at, op.minimum(), op.name())?;
    let tag = v.be16(off::TAG)?;
    Ok(match op {
        Op::LapInit => Request::LapInit(LapInit { tag, connection: v.be32(off::CONNECTION)?, correlation: v.be32(off::CONTEXT)?, correlator: v.be16(off::CORRELATOR)? }),
        Op::OpenSap => Request::OpenSap(OpenSap {
            tag,
            connection: v.be32(off::CONNECTION)?,
            context: v.be32(off::CONTEXT)?,
            correlator: v.be16(off::CORRELATOR)?,
            class: v.be16(0x12)?,
            sap: v.u8(0x15)?,
            config_0c: v.be32(0x16)?,
            config_10: v.be16(0x1a)?,
        }),
        Op::CloseSap => Request::CloseSap(CloseSap {
            tag,
            connection: v.be32(off::CONNECTION)?,
            context: v.be32(off::CONTEXT)?,
            info_00: v.be32(0x10)?,
            fixed: v.u8(0x14)?,
            sap: v.u8(0x15)?,
            info_06: v.be32(0x16)?,
            info_0a: v.be16(0x1a)?,
        }),
        Op::Transmit => {
            let frame_at = v.be32(0x0c)?;
            let frame_len = v.be16(0x10)?;
            let address_at = v.be32(0x18)?;
            // both pointers translated and their spans checked before either is copied
            let frame = slice(mem, frame_at, frame_len as u32)?.to_vec();
            let a = slice(mem, address_at, 6)?;
            Request::Transmit(Transmit {
                tag,
                datagram: v.be32(0x08)?,
                frame_at,
                frame_len,
                derived: v.be16(0x12)?,
                caller_value: v.be32(0x14)?,
                address_at,
                routing: v.be32(0x1c)?,
                optional_count: v.u8(0x20)?,
                caller_byte: v.u8(0x22)?,
                destination: [a[0], a[1], a[2], a[3], a[4], a[5]],
                frame,
            })
        }
        Op::Receive => return Err(CodecError::NotARequest { op, record: at.addr }),
    })
}

/// The LAP initialization's result (the least the task's handler reads, `0x24` bytes): `+0x0c`
/// status, `+0x10`/`+0x14` two words the task stores (their meaning not established), `+0x1d`
/// the media byte, `+0x1e` the station address.
pub fn lap_init_result(tag: u16, status: u32, word_10: u32, word_14: u32, media: u8, mac: [u8; 6]) -> [u8; 0x24] {
    let mut r = [0u8; 0x24];
    r[0x04..0x06].copy_from_slice(&tag.to_be_bytes());
    r[0x06..0x08].copy_from_slice(&Op::LapInit.code().to_be_bytes());
    r[0x0c..0x10].copy_from_slice(&status.to_be_bytes());
    r[0x10..0x14].copy_from_slice(&word_10.to_be_bytes());
    r[0x14..0x18].copy_from_slice(&word_14.to_be_bytes());
    r[0x1d] = media;
    r[0x1e..0x24].copy_from_slice(&mac);
    r
}

/// The common LCS completion of an open or close (the least its handler reads, `0x14`):
/// `+0x0c` status, `+0x10` the correlation the pending operation is found by.
pub fn lcs_completion(tag: u16, op: Op, status: u32, correlation: u32) -> [u8; 0x14] {
    let mut r = [0u8; 0x14];
    r[0x04..0x06].copy_from_slice(&tag.to_be_bytes());
    r[0x06..0x08].copy_from_slice(&op.code().to_be_bytes());
    r[0x0c..0x10].copy_from_slice(&status.to_be_bytes());
    r[0x10..0x14].copy_from_slice(&correlation.to_be_bytes());
    r
}

/// A receive indication (`0x0392`, the least its handler reads, `0x26`): `+0x14` the word
/// copied to the receive area, `+0x18` the optional bytes' guest address and `+0x1c` their
/// count, `+0x1d`/`+0x1e` the receive metadata bytes, `+0x20` the source station address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReceiveIndication {
    pub word_14: u32,
    pub optional_at: GuestAddr,
    pub optional_len: u8,
    pub meta_1d: u8,
    pub meta_1e: u8,
    pub source: [u8; 6],
}

impl ReceiveIndication {
    pub fn encode(&self) -> [u8; 0x26] {
        let mut r = [0u8; 0x26];
        r[0x06..0x08].copy_from_slice(&Op::Receive.code().to_be_bytes());
        r[0x14..0x18].copy_from_slice(&self.word_14.to_be_bytes());
        r[0x18..0x1c].copy_from_slice(&self.optional_at.to_be_bytes());
        r[0x1c] = self.optional_len;
        r[0x1d] = self.meta_1d;
        r[0x1e] = self.meta_1e;
        r[0x20..0x26].copy_from_slice(&self.source);
        r
    }

    /// The indication at `r`, as the handler reads it: the optional bytes' span checked against
    /// the guest's mapping, their count capped by `cap`.
    pub fn decode<M: GuestMemory + ?Sized>(mem: &M, r: Record, cap: u8) -> Result<(ReceiveIndication, Vec<u8>), CodecError> {
        let v = RecordView::of(mem, r, Op::Receive.minimum(), Op::Receive.name())?;
        let ind = ReceiveIndication {
            word_14: v.be32(0x14)?,
            optional_at: v.be32(0x18)?,
            optional_len: v.u8(0x1c)?.min(cap),
            meta_1d: v.u8(0x1d)?,
            meta_1e: v.u8(0x1e)?,
            source: v.mac(0x20)?,
        };
        let bytes = slice(mem, ind.optional_at, ind.optional_len as u32)?.to_vec();
        Ok((ind, bytes))
    }
}

solstice_formats::state_enum!(Op { LapInit, Transmit, Receive, OpenSap, CloseSap });
