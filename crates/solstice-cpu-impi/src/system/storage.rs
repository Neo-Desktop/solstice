//! The storage and translation core of the processor: the hash table and the page directory
//! walk, operand reads and writes through a virtual address, every store into main store, and
//! the change bits a store sets.

use super::observe::{self, Observer};
use super::compare::Accessor;
use super::{check, prog, real, Access, Bus, Cpu, Fault, StoreBy, SysImpi, M32, M48, R};
use crate::address::{Arch, Frame, RealAddress, VirtualAddress, PAGE_BYTES};

/// The exception code of an addressing exception (SC21-9037-03 p.6-15: a real storage location
/// beyond the storage configured).
pub(crate) const ADDRESSING: u8 = 0x1A;

/// One frame's page directory entry: 32 bytes at PD + 32 * frame, in main store.  Made by
/// [`Cpu::pd_entry`] alone, so an entry in hand lies within main store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdEntry {
    frame: Frame,
    at: RealAddress,
}

impl PdEntry {
    /// The entry of `frame` at `at`, as a walk found it (the translation cache keeps the two).
    pub(crate) const fn of(frame: Frame, at: RealAddress) -> PdEntry {
        PdEntry { frame, at }
    }

    /// The S/38's 16-byte entry of `frame` at `at` (`s38vat.rs`).
    pub(crate) const fn s38(frame: Frame, at: RealAddress) -> PdEntry {
        PdEntry { frame, at }
    }

    /// An entry's length.
    pub const BYTES: u32 = 32;

    /// The frame the entry describes.
    pub const fn frame(self) -> Frame {
        self.frame
    }

    /// The entry's first byte.
    pub const fn address(self) -> RealAddress {
        self.at
    }

    /// The pin count, byte 4 (the count HWA's pin bits keep, SC21 p.10-237).
    pub const fn pin_count(self) -> RealAddress {
        self.at.offset(4)
    }

    /// The hash-chain link, bytes 5-7: the next frame on the page's chain, 0 at the end.
    pub const fn link(self) -> RealAddress {
        self.at.offset(5)
    }

    /// The page the frame holds, bytes 8-13: a 6-byte virtual address whose low byte is the
    /// status.
    pub const fn page(self) -> RealAddress {
        self.at.offset(8)
    }

    /// The status byte, +0x0D: valid 0x80, reference 0x40, change 0x20, I/O 0x18 (SC21 p.8-6:
    /// the PD entry's bits 40-47).
    pub const fn status(self) -> RealAddress {
        self.at.offset(0x0D)
    }

    /// The frame list's links: the previous frame (+0x19) and the next (+0x1D), 3-byte real
    /// addresses.
    pub const fn previous(self) -> RealAddress {
        self.at.offset(0x19)
    }

    pub const fn next(self) -> RealAddress {
        self.at.offset(0x1D)
    }
}

/// How a 3-byte frame word names a frame: in the hash table's entries, the PD entries' chain
/// and frame-list links, the operands of LPDEA, LPDEAR, EPDE, IPDE, RPDE, RRCRR and
/// NPDESI/OPDESI, and HWA's result.  `RealAddress`: the frame's real address (frame x 512),
/// OS/400 V2's and V3's.  `DirectoryOffset`: the offset of the frame's entry in the primary
/// directory (frame x 32), OS/400 V1's (from its licensed internal code's use: the IPL builds
/// the directory stepping the word by 0x20 for each frame, and the page-fault handler links
/// those words into the hash chains).  As the system declares it, else `RealAddress`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameWord {
    /// frame x 512 (V2, V3)
    #[default]
    RealAddress,
    /// frame x 32 (V1)
    DirectoryOffset,
}

impl FrameWord {
    /// The shift from a frame number to its word.
    pub const fn shift(self) -> u32 {
        match self {
            FrameWord::RealAddress => 9,
            FrameWord::DirectoryOffset => 5,
        }
    }
}

/// Which HWA immediate asks for the I/O form (word 1 = the real address of the byte): `Bits81`,
/// bits 0x80 and 0x01 together, OS/400 V2's and V3's (HWA 81/A1/C1/E1); `Bit80`, bit 0x80
/// whatever the other bits, OS/400 V1's (from its licensed internal code's use: it sends word 1
/// of an HWA 80 to the bus as a request message's real address).  V1R1's code issues HWA with
/// bit 0x80 as 80, A0, C0 and E0 only -- never with a pin (88, 8C) or with bit 0x01 -- so no
/// caller of an 8x form reads a hash index or a frame word from it.  As the system declares
/// it, else `Bits81`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HwaIo {
    /// 0x80, whatever the other bits (V1)
    Bit80,
    /// 0x80 and 0x01 (V2, V3)
    #[default]
    Bits81,
}

/// What the translator finds for a virtual address ([`Cpu::lookup`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// A V=R address in main store: its own real address.
    Real(RealAddress),
    /// A V=R address beyond main store: the addressing exception (SC21 p.6-15).
    Beyond,
    /// The page is in main store and available: its entry and the byte's real address.
    Present { hash: u64, entry: PdEntry, real: RealAddress },
    /// No entry for the page on its hash chain: the address translation exception (SC21
    /// p.6-14).
    Missing { hash: u64 },
    /// The page's entry is on its chain but neither valid nor changed (`status`): in transit,
    /// the address translation exception (SC21 p.8-7).
    InTransit { hash: u64, entry: PdEntry, status: u8 },
}

impl Cpu {
    /// The hash: chosen here by default (the AS/400's is not documented; V3R2's VLIC never computes it,
    /// so any works): `(page ^ page >> 14 ^ page >> 28) & (entries - 1)`.
    #[inline]
    pub fn ht_hash(&self, va: VirtualAddress) -> u64 {
        let pg = va.bits() >> 9;
        (pg ^ (pg >> 14) ^ (pg >> 28)) & (self.hlic.hash_entries - 1)
    }

    /// The frames of main store.
    #[inline]
    pub fn frames(&self) -> u32 {
        (self.ms / u64::from(PAGE_BYTES)) as u32
    }

    /// How far a frame word is shifted right from its form's ([`FrameWord`]): the count the
    /// hand-over set for main store ([`super::HlicLayout::frame_word_shift`]) under the frame's
    /// real address (V2, V3), 0 under a primary-directory offset (V1, which runs to 255 MB with
    /// its own word and takes no shift).
    #[inline]
    pub fn frame_word_shift(&self) -> u32 {
        match self.frame_word {
            FrameWord::RealAddress => self.hlic.frame_word_shift,
            FrameWord::DirectoryOffset => 0,
        }
    }

    /// The frame a 3- or 4-byte frame word names ([`FrameWord`]: a hash entry's or chain link's
    /// bytes 1-3, an instruction's operand word); bits below a frame are ignored.
    #[inline]
    pub(crate) fn frame_of_word(&self, word: u64) -> Frame {
        Frame::new(((word & M32) >> (self.frame_word.shift() - self.frame_word_shift())) as u32)
    }

    /// The frame word that names frame `f` ([`FrameWord`]): what HWA stores for it.
    #[inline]
    pub(crate) fn word_of_frame(&self, f: Frame) -> u64 {
        u64::from(f.number()) << (self.frame_word.shift() - self.frame_word_shift())
    }

    /// The page directory's origin: the 6-byte pointer at real 0x1A, once the program has set
    /// it.  A pointer below 0x1000 lies in the processor's own area and names no directory.
    #[inline]
    pub fn page_directory(&self) -> Option<RealAddress> {
        let pd = self.mem.u48(real(0x1A)) & M32;
        (pd >= 0x1000).then(|| real(pd))
    }

    /// Frame `f`'s page directory entry, PD + 32 * f: the one rule for where an entry is.
    /// `None` when there is no directory, when `f` is not a frame of main store, or when the
    /// entry does not lie whole in main store -- for an instruction that fetches the entry, the
    /// addressing exception (SC21-9037-03 p.6-15: a storage location beyond the storage
    /// configured); for the processor's own bookkeeping, nothing to keep.
    #[inline]
    pub fn pd_entry(&self, f: Frame) -> Option<PdEntry> {
        let pd = u64::from(self.page_directory()?);
        let at = pd + u64::from(PdEntry::BYTES) * u64::from(f.number());
        (f.number() < self.frames() && at + u64::from(PdEntry::BYTES) <= self.ms).then(|| PdEntry { frame: f, at: real(at) })
    }

    /// The virtual address translator: hash -> chain of frames, comparing PD entry +8 with the
    /// page.  A hash entry's bytes 1-3 name the chain's first frame, 0 = the end; the entry's
    /// +5..7 the next frame (the AS/400 shapes as VLIC's fault handler uses them).  `(hash
    /// index, the page's entry)`; a chain naming a frame past main store is an addressing
    /// exception (SC21 p.6-15), a chain that closes on itself a machine check.
    pub(crate) fn vat_lookup(&self, va: VirtualAddress) -> R<(u64, Option<PdEntry>)> {
        let h = self.ht_hash(va);
        let mut idx = self.mem.u24(self.hlic.hash_entry(h) + 1);
        let page = va.page();
        let mut n = 0;
        while idx != 0 {
            let fr = self.frame_of_word(idx);
            let Some(e) = self.pd_entry(fr) else {
                return prog(ADDRESSING, format!("addressing: the hash chain of {va:012X} names frame {fr} (frame word {idx:06X}), whose directory entry is not in main store"));
            };
            if VirtualAddress::new(self.mem.u48(e.page())).page() == page {
                return Ok((h, Some(e)));
            }
            idx = self.mem.u24(e.link());
            n += 1;
            if n > 100_000 {
                return check(format!("hash chain loop for {va:012X}: {}", self.chain_text(h)));
            }
        }
        Ok((h, None))
    }

    /// A hash chain as a stop shows it: the hash index, its frames in order (each with its PD
    /// entry's address field), and where it closes on itself.  A frame is shown as everywhere
    /// else, by its real address, whatever the form of the word that names it ([`FrameWord`]).
    pub fn chain_text(&self, h: u64) -> String {
        let mut seen: Vec<u64> = Vec::new();
        let he = self.hlic.hash_entry(h);
        let mut idx = self.mem.u24(he + 1);
        let mut out = format!("hash {h:#x} (HT entry {he:#x}):");
        while idx != 0 && seen.len() < 12 {
            if let Some(k) = seen.iter().position(|&f| f == idx) {
                out.push_str(&format!(" -> back to frame {} (#{k})", self.frame_of_word(idx)));
                return out;
            }
            let fr = self.frame_of_word(idx);
            let Some(e) = self.pd_entry(fr) else {
                out.push_str(&format!(" -> frame {fr} (frame word {idx:06X}, past main store)"));
                return out;
            };
            let b = &self.mem.bytes[e.address().index()..e.previous().index()];
            out.push_str(&format!(" -> frame {fr} [PD {:06X}: {}]", e.address(), super::hex(b)));
            seen.push(idx);
            idx = self.mem.u24(e.link());
        }
        out
    }

    /// What the translator finds for `va`, changing nothing: a hash chain naming a frame with
    /// no entry in main store is the addressing exception (SC21 p.6-15), a chain that closes on
    /// itself a machine check.  [`SysImpi::xlate`] adds the effects of an access to it.
    #[inline]
    pub(crate) fn lookup(&self, va: VirtualAddress) -> R<Lookup> {
        if let Some(real) = self.as_vr(va) {
            return Ok(if u64::from(real.bits()) < self.ms { Lookup::Real(real) } else { Lookup::Beyond });
        }
        if self.arch == Arch::S38 {
            // the S/38's hash table (16-bit entries) and 16-byte PD entries (SC21 p.8-4..8-7)
            return self.s38_lookup(va);
        }
        let (hash, entry) = self.vat_lookup(va)?;
        let Some(entry) = entry else { return Ok(Lookup::Missing { hash }) };
        // The page is available when its entry is valid (status 0x80; SC21 p.8-7: a match with
        // the valid bit 0 is an address translation exception, the operation nullified) or the
        // processor has stored into it since the program built the entry (0x20: a zero-filled
        // page the program never marks valid); anything else -- 00, an I/O bit alone (08/10/18)
        // -- is in transit.
        let status = self.mem.bytes[entry.status().index()];
        if status & 0xA0 == 0 {
            return Ok(Lookup::InTransit { hash, entry, status });
        }
        Ok(Lookup::Present { hash, entry, real: entry.frame().base() + va.page_offset() })
    }

    /// The real address `va` names, without touching the machine: a V=R address is its own;
    /// a translated one is looked up in the hash table and the page directory, and its frame's
    /// reference bit is left as it was. `None`: the page is not in main store, or not available.
    pub fn translate(&self, va: VirtualAddress) -> Option<RealAddress> {
        match self.lookup(va).ok()? {
            Lookup::Real(r) | Lookup::Present { real: r, .. } => Some(r),
            Lookup::Missing { .. } | Lookup::InTransit { .. } | Lookup::Beyond => None,
        }
    }

    /// `n` bytes at `va`, page by page, without touching the machine. `None`: a page of them is
    /// not in main store.
    pub fn peek(&self, va: VirtualAddress, n: usize) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(n);
        let mut at = va;
        while out.len() < n {
            let real = self.translate(at)?;
            let in_page = (crate::address::PAGE_BYTES - at.page_offset()) as usize;
            let take = in_page.min(n - out.len());
            out.extend_from_slice(self.mem.bytes.get(real.index()..real.index() + take)?);
            at = at.offset(take as u64);
        }
        Some(out)
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    // ------------------------------------------------------------------ storage
    pub(crate) fn ra6(&self, r: RealAddress) -> u64 {
        self.cpu.mem.u48(r)
    }
    /// The 6-byte address stored at real `r`.
    #[inline]
    pub(crate) fn va6(&self, r: RealAddress) -> VirtualAddress {
        VirtualAddress::new(self.ra6(r))
    }
    #[inline]
    pub(crate) fn m8(&self, r: RealAddress) -> u8 {
        self.cpu.mem.bytes[r.index()]
    }

    /// Translate `va` for an access of `n` bytes: [`Cpu::lookup`] plus the access's effects --
    /// the frame's reference bit, the address compare facility's real address, and for an
    /// address translation exception the span of pages the access covers past the faulting one
    /// (loaded into R(C) by the exception SVL), the exception nullified so the program's fault
    /// path can wait.
    pub(crate) fn xlate(&mut self, va: VirtualAddress, n: u64) -> R<RealAddress> {
        // V=R and a cache hit, the common cases, without a Lookup (as Cpu::lookup answers them)
        if let Some(r) = self.cpu.as_vr(va) {
            if u64::from(r.bits()) + n <= self.cpu.ms {
                return Ok(r);
            }
            return prog(ADDRESSING, format!("addressing: V=R {va:012X} beyond main store"));
        }
        let (frame, r) = match self.cpu.tlb_hit(va) {
            Some(hit) => hit,
            None => self.xlate_walked(va, n)?,
        };
        self.cpu.refb.insert(frame);
        if self.cpu.arch == Arch::S38 {
            self.s38_mark(frame, super::s38vat::REFERENCE);
        }
        self.compare_translated(va, frame);
        if va.page_offset() as u64 + n > 512 {
            let r2 = self.xlate(va.page().address() + 512, 1)?;
            if r2 != r - va.page_offset() + 512 {
                return prog(
                    0x12,
                    format!("access crosses a non-contiguous page: {va:012X}+{n}"),
                );
            }
        }
        Ok(r)
    }

    /// [`Self::xlate`]'s walk (through the translation cache when it misses): the page's frame
    /// and the byte's real address, or the exception.
    #[inline(never)]
    fn xlate_walked(&mut self, va: VirtualAddress, n: u64) -> R<(Frame, RealAddress)> {
        match self.cpu.lookup_cached(va)? {
            // a V=R address is answered by xlate before it walks
            Lookup::Real(_) | Lookup::Beyond => prog(ADDRESSING, format!("addressing: V=R {va:012X} beyond main store")),
            Lookup::Missing { .. } => {
                self.cpu.fault_span = ((va.page_offset() as u64 + n.max(1) - 1) >> 9) as u16;
                Err(Fault::Prog(Access {
                    code: 0x12,
                    why: format!("address translation: {va:012X} not in the PD"),
                    nullify: true,
                    va: Some(va),
                }))
            }
            Lookup::InTransit { status, .. } => {
                self.cpu.fault_span = ((va.page_offset() as u64 + n.max(1) - 1) >> 9) as u16;
                Err(Fault::Prog(Access {
                    code: 0x12,
                    why: format!("address translation: {va:012X} chained with +0D {status:02X} (neither valid nor changed)"),
                    nullify: true,
                    va: Some(va),
                }))
            }
            Lookup::Present { entry, real, .. } => Ok((entry.frame(), real)),
        }
    }

    #[inline]
    pub(crate) fn obj(&mut self, va: VirtualAddress) -> R<RealAddress> {
        self.xlate(va, 1)
    }

    /// `obj` for a queue or counter, remembering the address it was named by (`q_va`).
    pub(crate) fn obj_q(&mut self, va: VirtualAddress) -> R<RealAddress> {
        let r = self.xlate(va, 1)?;
        if !self.is_vr(va) {
            self.cpu.q_va.insert(r.into(), va.into());
        }
        Ok(r)
    }

    /// A piece at `a` of the page-crossing access `va`+`n` faulted with `r`: an address
    /// translation exception reports the pages of the whole access past the faulting one in R(C).
    fn whole_span<T>(&mut self, r: &R<T>, a: VirtualAddress, va: VirtualAddress, n: usize) {
        if let Err(Fault::Prog(x)) = r {
            if x.code == 0x12 {
                let last = (va.bits() + n as u64 - 1) >> 9;
                self.cpu.fault_span = last.saturating_sub(a.bits() >> 9) as u16;
            }
        }
    }

    #[inline]
    fn crosses(&self, va: VirtualAddress, n: usize) -> bool {
        !self.is_vr(va) && va.page_offset() as u64 + n as u64 > 512
    }

    /// Read operand bytes: a virtual operand crossing a 512-byte page is translated page by page
    /// (one translation plus a contiguity check would raise a page fault with no address).
    pub(crate) fn rd_into(&mut self, va: VirtualAddress, buf: &mut [u8]) -> R<()> {
        let n = buf.len();
        if self.crosses(va, n) {
            let (mut a, mut off) = (va, 0);
            while off < n {
                let k = (n - off).min(512 - a.page_offset() as usize);
                let r = self.rd_into(a, &mut buf[off..off + k]);
                self.whole_span(&r, a, va, n);
                r?;
                a = a + k as u64;
                off += k;
            }
            return Ok(());
        }
        let r = self.xlate(va, n as u64)?;
        buf.copy_from_slice(&self.cpu.mem.bytes[r.index()..r.index() + n]);
        self.compare_access(r, n, Accessor::Processor, false);
        if self.observer.watches_reads() {
            let read = observe::Read { at: r, va: (!self.is_vr(va)).then_some(va), bytes: buf };
            self.observer.read(&view!(self), &read);
        }
        Ok(())
    }

    pub(crate) fn rd(&mut self, va: VirtualAddress, n: usize) -> R<Vec<u8>> {
        let mut v = vec![0u8; n];
        self.rd_into(va, &mut v)?;
        Ok(v)
    }

    #[inline]
    pub(crate) fn u8_(&mut self, va: VirtualAddress) -> R<u64> {
        let r = self.xlate(va, 1)?;
        let b = [self.cpu.mem.bytes[r.index()]];
        self.compare_access(r, 1, Accessor::Processor, false);
        if self.observer.watches_reads() {
            let read = observe::Read { at: r, va: (!self.is_vr(va)).then_some(va), bytes: &b };
            self.observer.read(&view!(self), &read);
        }
        Ok(b[0] as u64)
    }
    #[inline]
    pub(crate) fn u16_(&mut self, va: VirtualAddress) -> R<u64> {
        let mut b = [0u8; 2];
        self.rd_into(va, &mut b)?;
        Ok(u16::from_be_bytes(b) as u64)
    }
    #[inline]
    pub(crate) fn u32_(&mut self, va: VirtualAddress) -> R<u64> {
        let mut b = [0u8; 4];
        self.rd_into(va, &mut b)?;
        Ok(u32::from_be_bytes(b) as u64)
    }
    #[inline]
    pub(crate) fn a6(&mut self, va: VirtualAddress) -> R<u64> {
        let mut b = [0u8; 6];
        self.rd_into(va, &mut b)?;
        Ok(u64::from_be_bytes([
            0, 0, b[0], b[1], b[2], b[3], b[4], b[5],
        ]))
    }

    /// Write operand bytes: page by page when a virtual operand crosses, every page translated
    /// before any byte is stored.
    pub(crate) fn wr(&mut self, va: VirtualAddress, data: &[u8]) -> R<()> {
        let n = data.len();
        if self.crosses(va, n) {
            let mut chunks = Vec::new();
            let (mut a, mut off) = (va, 0);
            while off < n {
                let k = (n - off).min(512 - a.page_offset() as usize);
                chunks.push((a, off, k));
                a = a + k as u64;
                off += k;
            }
            for &(a, _, k) in &chunks {
                let r = self.xlate(a, k as u64);
                self.whole_span(&r, a, va, n);
                r?;
            }
            for &(a, off, k) in &chunks {
                self.wr(a, &data[off..off + k])?;
            }
            return Ok(());
        }
        let r = self.xlate(va, n as u64)?;
        self.store(r, data, StoreBy::Instruction { va, from: None });
        Ok(())
    }

    /// Every store into main store: `data` at real `r`, made `by`.
    pub(crate) fn store(&mut self, r: RealAddress, data: &[u8], by: StoreBy) {
        self.cpu.tlb_stored(u64::from(r.bits()), data);
        match by {
            StoreBy::Instruction { .. } | StoreBy::Processor | StoreBy::Observer { .. } => self.store_by_processor(r, data, by),
            StoreBy::Dma => self.store_by_iop(r, data),
        }
    }

    fn store_by_iop(&mut self, r: RealAddress, data: &[u8]) {
        let n = data.len();
        let observed_old = self.observer.watches_stores().then(|| self.cpu.mem.bytes[r.index()..r.index() + n].to_vec());
        self.cpu.mem.put(r, data);
        self.compare_access(r, n, Accessor::Io, true);
        self.observe_store(r, observed_old.as_deref(), data, StoreBy::Dma);
    }

    fn observe_store(&mut self, r: RealAddress, old: Option<&[u8]>, new: &[u8], by: StoreBy) {
        let store = observe::Store { at: r, old, new, by };
        self.observer.store(&view!(self), &store);
    }

    /// The tag of the quadword at real `r` set (`on`) or reset.
    pub(crate) fn set_tag(&mut self, r: RealAddress, on: bool) {
        self.cpu.mem.set_tag(r, on);
        self.observer.tag(&view!(self), &observe::Tag { at: r, on });
    }

    /// An instruction's store or the processor's own.
    fn store_by_processor(&mut self, r: RealAddress, data: &[u8], by: StoreBy) {
        let n = data.len();
        let instruction = match by {
            StoreBy::Instruction { va, from } => Some((va, from)),
            StoreBy::Processor | StoreBy::Dma | StoreBy::Observer { .. } => None,
        };
        let observed_old = self.observer.watches_stores().then(|| self.cpu.mem.bytes[r.index()..r.index() + n].to_vec());
        self.cpu.mem.put(r, data);
        if !matches!(by, StoreBy::Observer { .. }) {
            self.compare_access(r, n, Accessor::Processor, true);
        }
        if let Some((va, _)) = instruction {
            self.mark_changed(r, n as u64, self.as_vr(va).is_none());
        }
        if let StoreBy::Observer { va } = by {
            self.mark_changed(r, n as u64, va.is_some_and(|v| self.as_vr(v).is_none()));
        }
        self.observe_store(r, observed_old.as_deref(), data, by);
    }

    /// A store the emulator makes on its own behalf (a PD entry's chain, free form, frame-list
    /// links, pin count; a TDE field): to storage as `mem.put`, and to the observers as any
    /// instruction store (a page directory entry changed by EPDE's CC 1 path, for one).
    pub(crate) fn put_noted(&mut self, r: RealAddress, data: &[u8]) {
        self.store(r, data, StoreBy::Processor);
    }

    /// The virtual address real `r` has in the page its frame holds (the page directory's
    /// VA field, its low byte VLIC's flags), or none for a frame holding V=R or nothing.
    pub(crate) fn page_of_frame(&self, r: RealAddress) -> Option<VirtualAddress> {
        self.cpu.page_of_frame(r)
    }

    /// Whether the entry `e` names a virtual page (not V=R, not nothing).
    fn holds_virtual_page(&self, e: PdEntry) -> bool {
        let va = self.va6(e.page());
        !self.is_vr(va) && va.bits() != 0
    }

    /// Bit `bit` of the byte at real `at` set, by the processor itself, when it is not.
    fn set_bit(&mut self, at: RealAddress, bit: u8) {
        let v = self.m8(at);
        if v & bit == 0 {
            self.store(at, &[v | bit], StoreBy::Processor);
        }
    }

    /// Every frame a store of `n` bytes at `r` covers is changed.  The change bit's home in the
    /// entry is byte 0's 0x20 (SC21 p.8-7: set when the processor stores into a page frame that
    /// is not V=R, reset by the program), set here by stores through a virtual address; a
    /// V=R store into a frame holding a virtual page sets the status byte's 0x20 (bit 42) at
    /// once.
    pub(crate) fn mark_changed(&mut self, r: RealAddress, n: u64, virt: bool) {
        if n == 0 {
            return;
        }
        if self.cpu.arch == Arch::S38 {
            // the S/38: a store through a virtual address sets the PD entry's change bit (its
            // lookaside buffer's, merged at once: s38vat.rs)
            if virt {
                let last = r + (n - 1) as u32;
                for f in r.frame().number()..=last.frame().number() {
                    self.s38_mark(Frame::new(f), super::s38vat::CHANGE);
                }
            }
            return;
        }
        let last = r + (n - 1) as u32;
        for f in r.frame().number()..=last.frame().number() {
            let frame = Frame::new(f);
            self.cpu.chg.insert(frame);
            let Some(e) = self.cpu.pd_entry(frame) else { continue };
            // A store through a virtual address sets the lookaside buffer's change bit, merged into
            // the PD entry when the entry leaves the buffer (SC21 p.8-7).  A real-address store into
            // a frame whose PD entry names a virtual page sets the change bit too (a frame that is
            // not V=R), but a V=R address is not translated (SC21 p.8-2) and has no lookaside
            // entry to hold it: the change goes into the PD entry's bit 42 (+0x0D 0x20) at once, as
            // an I/O start's does.  Needed: the pager saves a page's tags into the page through
            // its V=R address and then resets the entry's change bit with a plain store before it
            // writes the page; a change held for a later merge outlives that reset, the next purge
            // marks the page changed again, and the page-out tasks write it for ever.
            if virt {
                self.cpu.lbchg.insert(frame);
                self.set_bit(e.address(), 0x20);
            } else if self.holds_virtual_page(e) {
                self.set_bit(e.status(), 0x20);
            }
        }
    }

    pub(crate) fn w8(&mut self, va: VirtualAddress, v: u64) -> R<()> {
        self.wr(va, &[v as u8])
    }
    pub(crate) fn w16(&mut self, va: VirtualAddress, v: u64) -> R<()> {
        self.wr(va, &(v as u16).to_be_bytes())
    }
    pub(crate) fn w32(&mut self, va: VirtualAddress, v: u64) -> R<()> {
        self.wr(va, &(v as u32).to_be_bytes())
    }
    pub(crate) fn w48(&mut self, va: VirtualAddress, v: u64) -> R<()> {
        self.wr(va, &(v & M48).to_be_bytes()[2..])
    }
    /// A 6-byte address into a V=R HLIC structure (CAT, TDE, queue).
    pub(crate) fn rw6(&mut self, r: RealAddress, v: u64) -> R<()> {
        self.w48(self.vr(r), v)
    }
}
