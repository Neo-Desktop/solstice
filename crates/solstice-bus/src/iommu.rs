//! The IOMMU: an IO token to a real address, through the guest's own TCE table.
//!
//! The arithmetic is the TCE table's own: an entry's frame, and the token's low
//! 12 bits riding through.  The window selector comes from the caller, and
//! the `entry[7] & 1` check is applied; neither can be exercised until a second
//! bus unit exists, so both are covered by unit tests rather than by the corpus.
//!
//! No direct-store write carries the table's address, so it reaches the model
//! as an interface-boundary value (the table the machine is told the bus uses)
//! or as a declaration.  [`Iommu::program`] is that entry point, and it is the
//! ONLY way a table base enters this crate.

use crate::mem::{GuestMemory, Real};

/// The bytes of one page of the IOMMU window: an inbound buffer is written at a page's base
/// ([`Iommu::inbound_page`]), so it holds at most this many.
pub const PAGE_LEN: usize = 0x1000;

/// The system's I/O address: an address in the I/O space a bus unit's TCE window maps, which
/// the IOMMU translates to a real address ([`Iommu::resolve`]) -- the address a DMA request
/// names the system's side of the transfer by (its `word1`, a whole doubleword).  The token the
/// window translates is its low 32 bits ([`IoAddress::token`]): bits 12..30 the table index,
/// the low 12 bits the byte in the page.
///
/// `{:#x}` prints the number, as the trace always has.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IoAddress(u64);

impl IoAddress {
    pub fn get(self) -> u64 {
        self.0
    }

    /// The address `by` bytes on.
    pub fn offset(self, by: u64) -> IoAddress {
        IoAddress(self.0.wrapping_add(by))
    }

    /// The byte in its page: the low 12 bits, which ride through the translation.
    pub fn in_page(self) -> u64 {
        self.0 & (PAGE_LEN as u64 - 1)
    }

    /// The token the TCE window translates: the low 32 bits.
    pub fn token(self) -> u32 {
        self.0 as u32
    }
}

/// An I/O address as the wire carries it.
impl From<u64> for IoAddress {
    fn from(a: u64) -> IoAddress {
        IoAddress(a)
    }
}

impl core::fmt::Debug for IoAddress {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "io {:#x}", self.0)
    }
}

impl core::fmt::LowerHex for IoAddress {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::LowerHex::fmt(&self.0, f)
    }
}

/// The real storage one span of I/O bytes occupies, in order: (address, length) per piece.  A
/// span whose I/O pages are contiguous in real storage is one piece.
pub type Pieces = Vec<(Real, usize)>;

/// [`Iommu::pieces`]: the span's pieces, or the pieces before the page that did not translate
/// and why it did not.
pub type Span = Result<Pieces, (Pieces, IommuFault)>;

/// A TCE window: one table, and the slice of index space this bus unit owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub table: u64,
    pub start: u32,
    /// The entry count is `size << SIZE_SHIFT`.
    pub size: u32,
}

/// `size << 9` = the entry count.
pub const SIZE_SHIFT: u32 = 9;
/// The token's index field: `(token >> 12) & 0x7ffff`.
pub const INDEX_MASK: u32 = 0x7_ffff;

impl Window {
    pub fn entries(&self) -> u64 {
        (self.size as u64) << SIZE_SHIFT
    }
    pub fn contains(&self, idx: u32) -> bool {
        (idx as u64) >= self.start as u64 && (idx as u64) < self.start as u64 + self.entries()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IommuFault {
    /// No window has been programmed for this selector.
    NoWindow { selector: u8 },
    /// The token's index is outside the window the unit owns.
    OutOfWindow { index: u32, start: u32, entries: u64 },
    /// The entry is there and its valid bit is clear: the guest released the
    /// page.  On real hardware the adapter rejects the DMA and raises a DSEI.
    Invalid { index: u32, entry: [u8; 8] },
    /// The entry's byte 7 low bit does not match the requested direction/use.
    WrongUse { index: u32, entry: [u8; 8], want: u8 },
    /// The table page itself is not readable.
    Unreadable { at: u64 },
}

impl core::fmt::Display for IommuFault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            IommuFault::NoWindow { selector } => write!(f, "no TCE window programmed for selector {selector}"),
            IommuFault::OutOfWindow { index, start, entries } => write!(
                f,
                "index {index:#x} out of the table window [{start:#x}, {:#x})",
                *start as u64 + entries
            ),
            IommuFault::Invalid { index, entry } => {
                write!(f, "TCE entry {index:#x} invalid (entry {})", hex(entry))
            }
            IommuFault::WrongUse { index, entry, want } => write!(
                f,
                "TCE entry {index:#x} byte7&1 != {want} (entry {})",
                hex(entry)
            ),
            IommuFault::Unreadable { at } => write!(f, "TCE entry at real {at:#x} unmapped"),
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The translation unit.  One per bus unit; `selector` indexes its windows.
#[derive(Debug, Default, Clone)]
pub struct Iommu {
    windows: Vec<Option<Window>>,
    /// Indices the run is permitted to take a fault on without halting.
    /// Read at `bus.rs`'s fault arm; nothing outside this crate writes it, so it
    /// is empty on every run: an unimplemented IOMMU fault halts.
    pub fault_allow: Vec<u32>,
}

impl Iommu {
    pub fn new() -> Self {
        Iommu::default()
    }

    /// The ONLY way a table base enters the bus crate.  `why` names the source
    /// so the declaration table can print it.
    pub fn program(&mut self, selector: u8, window: Window) {
        let i = selector as usize;
        if self.windows.len() <= i {
            self.windows.resize(i + 1, None);
        }
        self.windows[i] = Some(window);
    }

    pub fn window(&self, selector: u8) -> Option<Window> {
        self.windows.get(selector as usize).copied().flatten()
    }

    pub fn programmed(&self) -> bool {
        self.windows.iter().any(|w| w.is_some())
    }

    /// Resolve one token.  `want_use` is the `entry[7] & 1` the caller expects.
    pub fn resolve(
        &self,
        mem: &mut dyn GuestMemory,
        selector: u8,
        token: u32,
        want_use: Option<u8>,
    ) -> Result<Real, IommuFault> {
        let w = self.window(selector).ok_or(IommuFault::NoWindow { selector })?;
        let idx = (token >> 12) & INDEX_MASK;
        if !w.contains(idx) {
            return Err(IommuFault::OutOfWindow {
                index: idx,
                start: w.start,
                entries: w.entries(),
            });
        }
        let at = w.table + idx as u64 * 8;
        let mut e = [0u8; 8];
        mem.read(Real::new(at), &mut e)
            .map_err(|_| IommuFault::Unreadable { at })?;
        if (e[6] >> 3) & 1 == 0 {
            return Err(IommuFault::Invalid { index: idx, entry: e });
        }
        if let Some(want) = want_use {
            if e[7] & 1 != want {
                return Err(IommuFault::WrongUse { index: idx, entry: e, want });
            }
        }
        let v48 = u64::from_be_bytes([0, 0, e[1], e[2], e[3], e[4], e[5], e[6]]);
        Ok(Real::new(((v48 >> 4) << 12) | (token as u64 & 0xfff)))
    }

    /// The real storage a span of `len` I/O bytes from `token` occupies: each 4 KB I/O page
    /// through its own TCE entry, since consecutive I/O pages need not be consecutive in real
    /// storage.  Pieces that do continue each other are joined, so a span whose entries are
    /// contiguous is one piece, the same as [`Iommu::resolve`] and the length.
    ///
    /// `Err((done, fault))` when a page does not translate: `done` holds the pieces of the
    /// pages before it, which a caller may use as a shorter span, never more.
    pub fn pieces(
        &self,
        mem: &mut dyn GuestMemory,
        selector: u8,
        token: u32,
        len: usize,
    ) -> Span {
        let mut out: Pieces = Vec::new();
        let mut done = 0usize;
        while done < len {
            let here = token.wrapping_add(done as u32);
            let n = (PAGE_LEN - (here as usize & (PAGE_LEN - 1))).min(len - done);
            let real = match self.resolve(mem, selector, here, None) {
                Ok(r) => r,
                Err(f) => return Err((out, f)),
            };
            match out.last_mut() {
                Some((base, held)) if base.get() + *held as u64 == real.get() => *held += n,
                _ => out.push((real, n)),
            }
            done += n;
        }
        Ok(out)
    }

    /// **The page-crossing count.**
    ///
    /// For a span of `len` bytes from `token` this says how many 4 KB
    /// boundaries the span crosses, and how many of those crossings land on a
    /// TCE entry that does NOT continue the previous page: a span the bus must
    /// move in more than one piece ([`Iommu::pieces`]), where one [`resolve`]
    /// and the length would put the bytes past that boundary at the wrong real
    /// address.  `(crossings, discontiguous)`; a span that does not leave its
    /// page costs one compare.  It is an instrument: the transfer itself goes
    /// through [`Iommu::pieces`].
    ///
    /// [`resolve`]: Iommu::resolve
    pub fn span_crossings(
        &self,
        mem: &mut dyn GuestMemory,
        selector: u8,
        token: u32,
        len: usize,
    ) -> (u32, u32) {
        if len == 0 {
            return (0, 0);
        }
        let last = (token as usize & 0xfff) + len - 1;
        let pages = (last >> 12) as u32;
        if pages == 0 {
            return (0, 0);
        }
        let Ok(base) = self.resolve(mem, selector, token, None) else {
            return (0, 0);
        };
        let base0 = base.get() & !0xfff;
        let mut bad = 0;
        for k in 1..=pages {
            let t = (token & !0xfff).wrapping_add(k << 12);
            match self.resolve(mem, selector, t, None) {
                Ok(r) if r.get() == base0 + k as u64 * 0x1000 => {}
                _ => bad += 1,
            }
        }
        (pages, bad)
    }

    /// A page of this window the adapter may write an INBOUND buffer into, when the system
    /// has given it none ([`Iommu::page_among`] the pages it has given): the fallback.  The
    /// system knows nothing of a page taken this way, and may map or write it for itself.
    ///
    /// The pages the system hands the unit for I/O are pages of this same TCE
    /// table, whose first entries read as an EBCDIC eyecatcher,
    /// "TCE TABLE START 0/15".  So the window the
    /// adapter writes a buffer into is the window it already translates outbound
    /// tokens through, and the token is simply an entry's index.
    ///
    /// Returns `(index, token, base)`.  The eyecatcher entries exclude
    /// themselves by failing the valid bit.  `owned` are pages this adapter has
    /// already taken and may reuse; `outstanding` are the subset whose records
    /// the guest has not consumed.
    ///
    /// A page being MAPPED does not make it free.  The window is the guest's,
    /// and most of its valid entries are pages the guest is using; writing a
    /// buffer into one corrupts whatever lives there.  So a page is acquired
    /// only when its head reads as unused, and thereafter it stays ours and is
    /// recycled: a page this adapter has used no longer reads as unused, and
    /// re-scanning for one would walk forward until the pool ran out.
    pub fn inbound_page(
        &self,
        mem: &mut dyn GuestMemory,
        selector: u8,
        owned: &[u32],
        outstanding: &[u32],
    ) -> Option<(u32, u32, Real)> {
        // A page we already own and the guest has finished with.
        for idx in owned {
            if outstanding.contains(idx) {
                continue;
            }
            if let Some(v) = self.page_of(mem, selector, *idx) {
                return Some(v);
            }
        }
        // Otherwise acquire one: valid, not already ours, and UNUSED.
        let w = self.window(selector)?;
        let n = w.entries().min(0x1_0000);
        for i in 0..n {
            let Some(idx) = w.start.checked_add(i as u32) else { break };
            if owned.contains(&idx) {
                continue;
            }
            let Some((idx, token, base)) = self.page_of(mem, selector, idx) else { continue };
            let mut head = [0u8; 0x80];
            if mem.read(base, &mut head).is_ok() && head.iter().all(|b| *b == 0) {
                return Some((idx, token, base));
            }
        }
        None
    }

    /// A page of `pool` -- pages the system GAVE this unit, by its storage-list exchange --
    /// that no record is out in and whose entry still maps it.  `(index, token, base)`.
    pub fn page_among(
        &self,
        mem: &mut dyn GuestMemory,
        selector: u8,
        pool: &[u32],
        outstanding: &[u32],
    ) -> Option<(u32, u32, Real)> {
        pool.iter()
            .filter(|idx| !outstanding.contains(idx))
            .find_map(|idx| self.page_of(mem, selector, *idx))
    }

    fn page_of(&self, mem: &mut dyn GuestMemory, selector: u8, idx: u32) -> Option<(u32, u32, Real)> {
        let token = idx.checked_shl(12)?;
        self.resolve(mem, selector, token, None).ok().map(|base| (idx, token, base))
    }

}


// -- the state file (`solstice_formats::state`)
impl solstice_formats::state::State for IoAddress {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.u64(self.0);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(IoAddress(r.u64()?))
    }
}
solstice_formats::state_struct!(Window { table, start, size });
solstice_formats::state_struct!(Iommu { windows, fault_allow });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::FlatMemory;

    /// A real entry: `00000000031e0825`.
    fn fixture() -> (FlatMemory, Iommu) {
        let mut m = FlatMemory::new();
        let table = 0x10_0000u64;
        // index 0xa1: valid (byte6 bit 3 set), frame 0x031e08 >> 4.
        m.place(table + 0xa1 * 8, &[0x00, 0x00, 0x00, 0x00, 0x03, 0x1e, 0x08, 0x25]);
        // index 0xa2: the valid bit clear.
        m.place(table + 0xa2 * 8, &[0; 8]);
        let mut io = Iommu::new();
        io.program(0, Window { table, start: 0, size: 1 });
        (m, io)
    }

    #[test]
    fn resolves_a_real_entry_and_keeps_the_page_offset() {
        let (mut m, io) = fixture();
        let token = (0xa1 << 12) | 0x123;
        let r = io.resolve(&mut m, 0, token, None).unwrap();
        // entry 00000000031e0825: v48 = bytes[1..7] = 0x31e08, so the frame is
        // 0x31e08 >> 4 = 0x31e0 and the token's low 12 bits ride through.
        assert_eq!(r.get(), 0x031e_0123);
    }

    /// The crossing count, on the three cases that matter: a span inside its page, a
    /// span crossing onto the entry that CONTINUES it, and a span crossing onto
    /// an unrelated frame.
    #[test]
    fn the_page_crossing_count_tells_contiguous_from_not() {
        let mut m = FlatMemory::new();
        let table = 0x10_0000u64;
        // 0x40 -> frame 0x2000, 0x41 -> 0x2001 (contiguous), 0x42 -> 0x9999.
        for (idx, frame) in [(0x40u64, 0x2000u64), (0x41, 0x2001), (0x42, 0x9999)] {
            let v48 = frame << 4 | 0x8; // the valid bit is byte 6 bit 3
            let mut e = [0u8; 8];
            e[1..7].copy_from_slice(&v48.to_be_bytes()[2..8]);
            e[6] |= 0x08;
            m.place(table + idx * 8, &e);
        }
        let mut io = Iommu::new();
        io.program(0, Window { table, start: 0, size: 1 });

        // Inside the page: no crossing, and no extra TCE read.
        assert_eq!(io.span_crossings(&mut m, 0, 0x40 << 12, 0x1000), (0, 0));
        assert_eq!(io.span_crossings(&mut m, 0, (0x40 << 12) | 0x800, 0x800), (0, 0));
        // One boundary, onto the entry that continues the page.
        assert_eq!(io.span_crossings(&mut m, 0, (0x40 << 12) | 0x800, 0x801), (1, 0));
        // Two boundaries: the second lands on 0x42, an unrelated frame.
        assert_eq!(io.span_crossings(&mut m, 0, 0x40 << 12, 0x2001), (2, 1));
        // A zero-length span is not a DMA.
        assert_eq!(io.span_crossings(&mut m, 0, 0x40 << 12, 0), (0, 0));

        // The same spans as real storage: contiguous entries join into one piece, and
        // the page past the discontiguous crossing goes to ITS frame.
        assert_eq!(io.pieces(&mut m, 0, (0x40 << 12) | 0x800, 0x801).unwrap(), vec![(m.addr(0x200_0800), 0x801)]);
        assert_eq!(
            io.pieces(&mut m, 0, (0x40 << 12) | 0x10, 0x2001).unwrap(),
            vec![(m.addr(0x200_0010), 0x1ff0), (m.addr(0x999_9000), 0x11)]
        );
        assert_eq!(io.pieces(&mut m, 0, 0x40 << 12, 0).unwrap(), vec![]);
        // A page that does not translate (0x43 has no valid entry) ends the span there.
        match io.pieces(&mut m, 0, (0x42 << 12) | 0xf00, 0x200) {
            Err((done, IommuFault::Invalid { index, .. })) => {
                assert_eq!(index, 0x43);
                assert_eq!(done, vec![(m.addr(0x999_9f00), 0x100)]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_invalid_entry_is_a_fault_not_a_decline() {
        let (mut m, io) = fixture();
        match io.resolve(&mut m, 0, 0xa2 << 12, None) {
            Err(IommuFault::Invalid { index, .. }) => assert_eq!(index, 0xa2),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn out_of_window_is_reported_with_the_window() {
        let (mut m, io) = fixture();
        // size 1 << 9 = 512 entries, so index 0x200 is one past the end.
        match io.resolve(&mut m, 0, 0x200 << 12, None) {
            Err(IommuFault::OutOfWindow { index, entries, .. }) => {
                assert_eq!((index, entries), (0x200, 512))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_byte7_use_check_is_applied() {
        // Latent until a second bus unit, so a unit test is its only coverage.
        let (mut m, io) = fixture();
        let token = 0xa1 << 12; // entry byte7 = 0x25, low bit 1
        assert!(io.resolve(&mut m, 0, token, Some(1)).is_ok());
        match io.resolve(&mut m, 0, token, Some(0)) {
            Err(IommuFault::WrongUse { want, .. }) => assert_eq!(want, 0),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_selector_with_no_window_faults_rather_than_using_zero() {
        // The window selector is the caller's, not always 0.
        let (mut m, io) = fixture();
        match io.resolve(&mut m, 1, 0xa1 << 12, None) {
            Err(IommuFault::NoWindow { selector }) => assert_eq!(selector, 1),
            other => panic!("{other:?}"),
        }
    }
}
