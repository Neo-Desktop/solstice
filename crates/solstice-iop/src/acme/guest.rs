//! The m68k IOP's storage as the Acme codec reads it: 32-bit big-endian guest addresses,
//! translated and bounds-checked before a byte is touched.
//!
//! An Acme record holds guest pointers (the transmit frame at `+0x0c`, the inline address bytes
//! at `+0x18`, the receive indication's optional bytes at `+0x18`).  The codec never casts a
//! record to a host struct: every field is read through [`GuestView`] with its offset and size,
//! every pointer is translated by the view, and a span that is unmapped, runs past its mapping
//! or wraps the 32-bit space is refused with a [`GuestFault`] that names it.

/// A 32-bit m68k guest address.
pub type GuestAddr = u32;

/// Why a guest access was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestFault {
    /// The span `addr .. addr + len` wraps past `0xffff_ffff`.
    Wraps { addr: GuestAddr, len: u32 },
    /// No mapping holds `addr .. addr + len`.
    Unmapped { addr: GuestAddr, len: u32 },
    /// The record is shorter than the field read from it: `need` bytes, `have` there.
    Truncated { what: &'static str, need: u32, have: u32 },
}

impl std::fmt::Display for GuestFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GuestFault::Wraps { addr, len } => write!(f, "the span {addr:#010x}+{len:#x} wraps the 32-bit address space"),
            GuestFault::Unmapped { addr, len } => write!(f, "the span {addr:#010x}+{len:#x} is not mapped"),
            GuestFault::Truncated { what, need, have } => write!(f, "{what}: {need:#x} bytes needed, {have:#x} there"),
        }
    }
}

/// The guest's storage as one IOP address space.
pub trait GuestMemory {
    /// The bytes at `addr .. addr + len`, when one mapping holds all of them.
    fn bytes(&self, addr: GuestAddr, len: u32) -> Option<&[u8]>;
    /// Write `data` at `addr`, when one mapping holds all of it.
    fn store(&mut self, addr: GuestAddr, data: &[u8]) -> bool;
}

/// The end of a span, refused when it wraps.
pub fn span_end(addr: GuestAddr, len: u32) -> Result<GuestAddr, GuestFault> {
    addr.checked_add(len).ok_or(GuestFault::Wraps { addr, len })
}

/// `len` bytes at `addr`, translated and bounds-checked.
pub fn slice<M: GuestMemory + ?Sized>(mem: &M, addr: GuestAddr, len: u32) -> Result<&[u8], GuestFault> {
    span_end(addr, len)?;
    mem.bytes(addr, len).ok_or(GuestFault::Unmapped { addr, len })
}

/// Write `data` at `addr`, translated and bounds-checked.
pub fn store<M: GuestMemory + ?Sized>(mem: &mut M, addr: GuestAddr, data: &[u8]) -> Result<(), GuestFault> {
    let len = u32::try_from(data.len()).map_err(|_| GuestFault::Wraps { addr, len: u32::MAX })?;
    span_end(addr, len)?;
    if mem.store(addr, data) {
        Ok(())
    } else {
        Err(GuestFault::Unmapped { addr, len })
    }
}

/// A record in guest storage: its address and the extent the exchange gave it.  Every field is
/// read at an offset inside that extent, so a record shorter than a builder's minimum is refused
/// before its storage is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub addr: GuestAddr,
    pub extent: u32,
}

/// A record's bytes, checked once against its extent and its mapping, then read by offset.
#[derive(Clone, Copy, Debug)]
pub struct RecordView<'a> {
    pub at: Record,
    bytes: &'a [u8],
}

impl<'a> RecordView<'a> {
    /// The record at `at`, needing at least `minimum` bytes (`what` names it in the refusal).
    pub fn of<M: GuestMemory + ?Sized>(mem: &'a M, at: Record, minimum: u32, what: &'static str) -> Result<RecordView<'a>, GuestFault> {
        if at.extent < minimum {
            return Err(GuestFault::Truncated { what, need: minimum, have: at.extent });
        }
        Ok(RecordView { at, bytes: slice(mem, at.addr, at.extent)? })
    }

    /// A view over host bytes (a record the controller built, or a test's).
    pub fn of_bytes(bytes: &'a [u8], minimum: u32, what: &'static str) -> Result<RecordView<'a>, GuestFault> {
        let extent = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        if extent < minimum {
            return Err(GuestFault::Truncated { what, need: minimum, have: extent });
        }
        Ok(RecordView { at: Record { addr: 0, extent }, bytes })
    }

    fn field(&self, off: u32, len: u32) -> Result<&'a [u8], GuestFault> {
        let end = off.checked_add(len).ok_or(GuestFault::Wraps { addr: off, len })?;
        if end > self.at.extent {
            return Err(GuestFault::Truncated { what: "a record field", need: end, have: self.at.extent });
        }
        Ok(&self.bytes[off as usize..end as usize])
    }

    pub fn u8(&self, off: u32) -> Result<u8, GuestFault> {
        Ok(self.field(off, 1)?[0])
    }
    pub fn be16(&self, off: u32) -> Result<u16, GuestFault> {
        let b = self.field(off, 2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    pub fn be32(&self, off: u32) -> Result<u32, GuestFault> {
        let b = self.field(off, 4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub fn mac(&self, off: u32) -> Result<[u8; 6], GuestFault> {
        let b = self.field(off, 6)?;
        Ok([b[0], b[1], b[2], b[3], b[4], b[5]])
    }
}

/// A flat test/host memory: one mapping at `base`.
#[derive(Clone, Debug, Default)]
pub struct FlatMemory {
    pub base: GuestAddr,
    pub data: Vec<u8>,
}

impl FlatMemory {
    pub fn new(base: GuestAddr, len: usize) -> FlatMemory {
        FlatMemory { base, data: vec![0; len] }
    }
    fn range(&self, addr: GuestAddr, len: u32) -> Option<std::ops::Range<usize>> {
        let off = addr.checked_sub(self.base)? as usize;
        let end = off.checked_add(len as usize)?;
        (end <= self.data.len()).then_some(off..end)
    }
}

impl GuestMemory for FlatMemory {
    fn bytes(&self, addr: GuestAddr, len: u32) -> Option<&[u8]> {
        self.range(addr, len).map(|r| &self.data[r])
    }
    fn store(&mut self, addr: GuestAddr, data: &[u8]) -> bool {
        match self.range(addr, data.len() as u32) {
            Some(r) => {
                self.data[r].copy_from_slice(data);
                true
            }
            None => false,
        }
    }
}
