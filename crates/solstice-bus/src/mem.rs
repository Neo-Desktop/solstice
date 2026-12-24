//! Guest memory, and the one type that may name an address in it.
//!
//! The bus is handed a `GuestMemory` per call and never stores it, and a
//! [`Real`] — the only thing
//! `GuestMemory` accepts — can be constructed **only inside this crate**, from
//! one of four sources:
//!
//!   1. [`crate::iommu::Iommu::resolve`], a TCE-translated token;
//!   2. a ring slot inside the interrupt stack whose base the host programmed
//!      through the adapter's register window;
//!   3. a descriptor buffer derived from (1);
//!   4. on the CISC machine's bus (no IOMMU), the real address VLIC wrote into a
//!      request's descriptor ([`crate::cisc`]).
//!
//! A controller or a device therefore cannot read any address inside the
//! guest's own objects: it does not compile.  That is the mechanical half of the
//! bus's independence from any particular image.

use core::fmt;

/// A real (physical) address the bus is entitled to touch.
///
/// The field is private on purpose; see the module note.  `get` exists for the
/// *implementor* of [`GuestMemory`] (the machine), which must turn it back into
/// an index — reading is not the restricted operation, naming is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Real(u64);

impl Real {
    /// In-crate only.
    pub(crate) fn new(v: u64) -> Self {
        Real(v)
    }
    pub fn get(self) -> u64 {
        self.0
    }
    pub(crate) fn offset(self, by: u64) -> Self {
        Real(self.0.wrapping_add(by))
    }
}

impl fmt::Debug for Real {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "real {:#x}", self.0)
    }
}
impl fmt::Display for Real {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemError {
    pub real: u64,
    pub len: usize,
    pub what: &'static str,
}

impl fmt::Display for MemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at real {:#x} for {:#x} bytes", self.what, self.real, self.len)
    }
}

/// The machine's memory, as the bus sees it.
///
/// Both directions are the emulated adapter's DMA: they bypass the CPU MMU,
/// exactly as the real one does (it is handed a real address by the guest's own
/// IOMMU table).  The implementor is responsible for whatever the host side
/// owes — the TLB generation, the tag store, and the page table's
/// reference/change bits.
pub trait GuestMemory {
    fn read(&mut self, at: Real, into: &mut [u8]) -> Result<(), MemError>;
    fn write(&mut self, at: Real, from: &[u8]) -> Result<(), MemError>;

    /// What the NEXT writes are for, in one word: `"record"` (a record into the
    /// interrupt ring), `"inbound"` (a device-originated record's buffer),
    /// `"data-in"` (a controller's reply bytes).
    ///
    /// The bus does its own DMA; the memory a machine hands the bus may record
    /// every write it makes, and can say WHY only if the bus says so — the
    /// write itself carries an address and a length and nothing else.  A
    /// default no-op: a `FlatMemory` in a test does not care.
    fn note(&mut self, _kind: &'static str) {}

    fn read_vec(&mut self, at: Real, len: usize) -> Result<Vec<u8>, MemError> {
        let mut v = vec![0u8; len];
        self.read(at, &mut v)?;
        Ok(v)
    }
    fn read_u8(&mut self, at: Real) -> Result<u8, MemError> {
        let mut b = [0u8; 1];
        self.read(at, &mut b)?;
        Ok(b[0])
    }
    fn read_u16(&mut self, at: Real) -> Result<u16, MemError> {
        let mut b = [0u8; 2];
        self.read(at, &mut b)?;
        Ok(u16::from_be_bytes(b))
    }
    fn read_u32(&mut self, at: Real) -> Result<u32, MemError> {
        let mut b = [0u8; 4];
        self.read(at, &mut b)?;
        Ok(u32::from_be_bytes(b))
    }
    fn read_u64(&mut self, at: Real) -> Result<u64, MemError> {
        let mut b = [0u8; 8];
        self.read(at, &mut b)?;
        Ok(u64::from_be_bytes(b))
    }
}

/// A plain byte-vector memory: what `cargo test` runs the whole bus against,
/// with no CPU anywhere.  Sparse, page-granular.
#[derive(Default)]
pub struct FlatMemory {
    pages: std::collections::HashMap<u64, Box<[u8; 4096]>>,
}

impl FlatMemory {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn place(&mut self, at: u64, bytes: &[u8]) {
        let r = Real(at);
        self.write(r, bytes).expect("FlatMemory never fails");
    }
    pub fn snapshot(&mut self, at: u64, len: usize) -> Vec<u8> {
        self.read_vec(Real(at), len).expect("FlatMemory never fails")
    }
    /// For tests only: name any address.  Not available to other crates through
    /// `Real`, because this constructor is what they would have to call.
    pub fn addr(&self, at: u64) -> Real {
        let _ = self;
        Real(at)
    }
}

impl GuestMemory for FlatMemory {
    fn read(&mut self, at: Real, into: &mut [u8]) -> Result<(), MemError> {
        let mut a = at.0;
        for b in into.iter_mut() {
            let pg = self.pages.get(&(a >> 12));
            *b = pg.map(|p| p[(a & 0xfff) as usize]).unwrap_or(0);
            a = a.wrapping_add(1);
        }
        Ok(())
    }
    fn write(&mut self, at: Real, from: &[u8]) -> Result<(), MemError> {
        let mut a = at.0;
        for b in from {
            let pg = self
                .pages
                .entry(a >> 12)
                .or_insert_with(|| Box::new([0u8; 4096]));
            pg[(a & 0xfff) as usize] = *b;
            a = a.wrapping_add(1);
        }
        Ok(())
    }
}

// -- the state file (`solstice_formats::state`)
/// A real address the state file kept: it was minted here when it was saved.
impl solstice_formats::state::State for Real {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.u64(self.0);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(Real(r.u64()?))
    }
}
