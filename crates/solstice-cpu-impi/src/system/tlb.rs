//! The translation cache: the pages the translator found present, remembered so the next
//! access to one does not walk its hash chain again -- the AS/400's translator (32-byte PD
//! entries, the directory's origin at real 0x1A) and the S/38's (`s38vat.rs`: 16-byte entries,
//! the tables latched at IMPL).
//!
//! The processor's lookaside buffer (SC21-9037-03 p.8-2, p.8-10) is not modelled as such: its
//! reference and change bits are kept as they were (`storage.rs`, `translate.rs`), and this
//! cache gives the same answer a walk of main store would, however main store was changed.
//!
//! * **Filled** from a walk that found the page present ([`Lookup::Present`]); a missing page or
//!   one in transit is walked again every time.
//! * **Checked on every hit** against main store, so an entry rewritten or marked not valid by
//!   any store is never answered from the cache.  The AS/400: the page directory's origin at
//!   real 0x1A, and the entry's page and status (+8..+0D).  The S/38: the entry's SID (+0),
//!   PID (+4) and valid bit (+5 X'80'); its tables do not move after IMPL (SC21 p.8-4).
//! * **Flushed whole** (the generation moves) on what can take a page off its hash chain without
//!   rewriting its entry: an instruction of the translation family (RRCRR, LPDEA, LHTEA, EPDE,
//!   RPDE, IPDE, HWA, NPDESI, OPDESI and the frame-list moves -- the lookaside buffer's purge
//!   points among them), a store or DMA into the hash table, the page directory or the
//!   directory's origin, a host write there, and a restored state.  On the S/38 "the page
//!   directory" is the entries the cache's walks read (a chain's entries before the page's and
//!   its own), and a store there or into the hash table flushes only when it changes what a walk
//!   reads: a hash table entry, an entry's SID, PID or chain link, or its valid bit.  The
//!   reference and change bits the translator sets on every access, and the pin count and the
//!   VMC's bytes (+8..+F), are not read by a walk.  The S/38's translation instructions do not
//!   flush of themselves: each changes the tables by stores, which are compared like any other.
//!
//! In verify mode every hit is walked again and compared; the walk's answer is the one taken,
//! and a disagreement is recorded.

use super::storage::{Lookup, PdEntry};
use super::{real, Cpu, M32, R};
use crate::address::{Arch, Frame, RealAddress, VirtualAddress};

/// Entries: direct-mapped by page.
const ENTRIES: usize = 512;

/// Where the page directory's origin is (6 bytes; the low 32 bits name it).
const PD_POINTER: RealAddress = RealAddress::new(0x1A);

#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    /// The generation the entry was filled in; 0 never matches.
    gen: u32,
    /// The virtual page, `va >> 9`.
    page: u64,
    /// The walk's hash index, as [`Lookup::Present`] gives it.
    hash: u64,
    /// The frame and its PD entry's first byte.
    frame: u32,
    at: u32,
}

/// What a flush was for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flush {
    /// An instruction of the translation family.
    Instruction,
    /// A store or DMA by the machine into the hash table, the page directory or its origin.
    Store,
    /// A host write there ([`solstice_processor::Processor::foreign_wrote`]).
    Foreign,
    /// A state restored.
    Restore,
    /// The S/38's tables latched again (at IMPL), or found elsewhere than the live entries'.
    Latch,
}

/// The translation cache.
#[derive(Clone, Debug)]
pub struct Tlb {
    entries: Vec<Entry>,
    gen: u32,
    /// Whether any entry was filled since the last flush: a store need not be compared with the
    /// tables while none was.
    live: bool,
    /// The page directory's origin and length the live entries were filled under (the S/38:
    /// the length its walks read).
    pd: u32,
    pd_len: u32,
    /// The S/38's hash table and its length in bytes, as latched (the AS/400's is the HLIC's).
    ht: u32,
    ht_len: u32,
    /// Off, every access walks.
    pub on: bool,
    /// Check a hit against main store (the directory's origin, the entry's page and status);
    /// off, a hit is answered from the cache alone and the flushes keep it right.
    pub check: bool,
    /// On every hit, also walk and compare.
    pub verify: bool,
    pub hits: u64,
    pub misses: u64,
    /// Flushes, by cause ([`Flush`]): an instruction, a store, a host write, a restore, the
    /// S/38's tables latched again.
    pub flushes: [u64; 5],
    /// Hits checked by a walk in verify mode, and those whose answer differed: `(va, cached
    /// real, walked real)`, `u64::MAX` for a walk that found the page absent.  A mismatch is a
    /// hit the cache would have answered wrongly; a stale hit one whose entry no flush dropped,
    /// answered rightly only because [`Tlb::check`] refused it (the first few kept).
    pub verified: u64,
    pub mismatches: Vec<(u64, u64, u64)>,
    pub stale: u64,
    pub stale_seen: Vec<(u64, u64, u64)>,
}

impl Default for Tlb {
    fn default() -> Self {
        Tlb { entries: vec![Entry::default(); ENTRIES], gen: 1, live: false, pd: 0, pd_len: 0, ht: 0, ht_len: 0, on: true, check: true, verify: false, hits: 0, misses: 0, flushes: [0; 5], verified: 0, mismatches: Vec::new(), stale: 0, stale_seen: Vec::new() }
    }
}

impl Tlb {
    #[inline(always)]
    fn slot(page: u64) -> usize {
        ((page ^ (page >> 9) ^ (page >> 18)) as usize) & (ENTRIES - 1)
    }

    /// Drop every entry: O(1), the generation moves.
    pub fn flush(&mut self, why: Flush) {
        if !self.live {
            return;
        }
        self.flushes[why as usize] += 1;
        self.live = false;
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.gen = 1;
            self.entries.iter_mut().for_each(|e| e.gen = 0);
        }
    }

    /// The live entries.
    pub fn len(&self) -> usize {
        self.entries.iter().filter(|e| e.gen == self.gen).count()
    }

    /// Whether no entry is live.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether a write to real `[at, at + len)` may change a translation the cache holds: it
    /// meets the hash table (`ht`, `ht_len` bytes), the page directory, or its origin.
    #[inline(always)]
    pub(crate) fn touched_by(&self, at: u64, len: u64, ht: u64, ht_len: u64) -> bool {
        let meets = |base: u64, n: u64| at < base + n && base < at + len;
        self.live && (meets(ht, ht_len) || meets(u64::from(self.pd), u64::from(self.pd_len)) || meets(u64::from(PD_POINTER.bits()), 6))
    }

    /// Whether a store of `new` over `old` at real `at` may change a translation the S/38's
    /// cache holds: it changes a byte of the hash table, or a byte a walk reads in the PD entries
    /// the walks read (SID +0..+3, PID +4, the valid bit of +5, the chain link +6..+7).
    #[inline]
    fn s38_touched_by(&self, at: u64, old: &[u8], new: &[u8]) -> bool {
        let len = new.len() as u64;
        let (ht, pd, pd_end) = (u64::from(self.ht), u64::from(self.pd), u64::from(self.pd) + u64::from(self.pd_len));
        if !self.live || at >= pd_end.max(ht + u64::from(self.ht_len)) || at + len <= pd.min(ht) {
            return false;
        }
        let (ht_from, ht_to) = (at.max(ht), (at + len).min(ht + u64::from(self.ht_len)));
        if (ht_from..ht_to).any(|a| old[(a - at) as usize] != new[(a - at) as usize]) {
            return true;
        }
        let from = at.max(pd);
        let to = (at + len).min(pd_end);
        (from..to).any(|a| {
            let k = (a - at) as usize;
            match (a - pd) % 16 {
                5 => (old[k] ^ new[k]) & super::s38vat::VALID != 0,
                8.. => false,
                _ => old[k] != new[k],
            }
        })
    }
}

impl Cpu {
    /// [`Cpu::lookup`] through the translation cache.
    #[inline]
    pub(crate) fn lookup_cached(&mut self, va: VirtualAddress) -> R<Lookup> {
        if !self.tlb.on || self.as_vr(va).is_some() {
            return self.lookup(va);
        }
        if self.arch == Arch::S38 {
            return self.s38_lookup_cached(va);
        }
        if self.arch != Arch::As400 {
            return self.lookup(va);
        }
        let page = va.bits() >> 9;
        let e = self.tlb.entries[Tlb::slot(page)];
        if e.gen == self.tlb.gen && e.page == page {
            if self.tlb.verify {
                return self.verify_hit(va, e);
            }
            let hit = if self.tlb.check { self.still_holds(e, va) } else { Some(Self::answer(e, va)) };
            if let Some(hit) = hit {
                self.tlb.hits += 1;
                return Ok(hit);
            }
        }
        self.tlb.misses += 1;
        let found = self.lookup(va)?;
        if let Lookup::Present { hash, entry, .. } = found {
            if let Some(pd) = self.page_directory() {
                self.tlb.pd = pd.bits();
                self.tlb.pd_len = self.frames() * PdEntry::BYTES;
                self.tlb.live = true;
                let at = entry.address().bits();
                self.tlb.entries[Tlb::slot(page)] = Entry { gen: self.tlb.gen, page, hash, frame: entry.frame().number(), at };
            }
        }
        Ok(found)
    }

    /// [`Cpu::lookup_cached`] on the S/38 (`va` not V=R): a hit checked as [`Cpu::still_holds`]
    /// checks it, a miss walked ([`Cpu::s38_walk`]) and a page found present cached, with the
    /// PD entries the walk read added to those a store must be compared with.
    fn s38_lookup_cached(&mut self, va: VirtualAddress) -> R<Lookup> {
        let Some(v) = self.s38_vat else { return self.lookup(va) };
        let page = va.bits() >> 9;
        let e = self.tlb.entries[Tlb::slot(page)];
        if e.gen == self.tlb.gen && e.page == page {
            if self.tlb.verify {
                return self.verify_hit(va, e);
            }
            let hit = if self.tlb.check { self.still_holds(e, va) } else { Some(Self::answer(e, va)) };
            if let Some(hit) = hit {
                self.tlb.hits += 1;
                return Ok(hit);
            }
        }
        self.tlb.misses += 1;
        let (found, end) = self.s38_walk(va)?;
        if let Lookup::Present { hash, entry, .. } = found {
            let (pd, read) = (v.pd.bits(), end.saturating_sub(v.pd.bits()));
            if self.tlb.live && self.tlb.pd != pd {
                // entries filled under another directory: the stores into the chains they were
                // found on are no longer compared, so they go
                self.tlb.flush(Flush::Latch);
            }
            if !self.tlb.live {
                (self.tlb.pd, self.tlb.pd_len) = (pd, 0);
            }
            self.tlb.pd_len = self.tlb.pd_len.max(read);
            (self.tlb.ht, self.tlb.ht_len) = (v.ht.bits(), (u32::from(v.ht_mask) + 1) * 2);
            self.tlb.live = true;
            self.tlb.entries[Tlb::slot(page)] = Entry { gen: self.tlb.gen, page, hash, frame: entry.frame().number(), at: entry.address().bits() };
        }
        Ok(found)
    }

    /// Whether the PD entry at real `at` still names `va`'s page, available: the AS/400's
    /// with the directory where the cache found it, its page (+8) and status (+0D valid or
    /// changed); the S/38's by its SID (+0), PID (+4, X'FE') and valid bit (+5).
    #[inline(always)]
    fn entry_holds(&self, at: RealAddress, va: VirtualAddress) -> bool {
        if self.arch == Arch::S38 {
            return self.mem.u32(at) == (va.bits() >> 16) as u32
                && self.mem.bytes[at.index() + 4] & 0xFE == (((va.bits() >> 9) & 0x7F) as u8) << 1
                && self.mem.bytes[at.index() + 5] & super::s38vat::VALID != 0;
        }
        self.mem.u48(PD_POINTER) & M32 == u64::from(self.tlb.pd)
            && VirtualAddress::new(self.mem.u48(at.offset(8))).page() == va.page()
            && self.mem.bytes[at.offset(0x0D).index()] & 0xA0 != 0
    }

    /// A hit for `va`: its frame and real address, counted, without building a [`Lookup`]
    /// (`None` = ask [`Cpu::lookup_cached`], which walks, verifies, or answers a V=R address).
    #[inline(always)]
    pub(crate) fn tlb_hit(&mut self, va: VirtualAddress) -> Option<(Frame, RealAddress)> {
        if !self.tlb.on || self.tlb.verify || !matches!(self.arch, Arch::As400 | Arch::S38) {
            return None;
        }
        let page = va.bits() >> 9;
        let e = self.tlb.entries[Tlb::slot(page)];
        if e.gen != self.tlb.gen || e.page != page {
            return None;
        }
        if self.tlb.check && !self.entry_holds(RealAddress::new(e.at), va) {
            return None;
        }
        self.tlb.hits += 1;
        let frame = Frame::new(e.frame);
        Some((frame, frame.base() + va.page_offset()))
    }

    /// The cached entry's answer for `va` if main store still gives it: the directory where it
    /// was, the entry naming the page, and the page available (valid or changed, as
    /// [`Cpu::lookup`] asks).
    #[inline(always)]
    fn still_holds(&self, e: Entry, va: VirtualAddress) -> Option<Lookup> {
        self.entry_holds(RealAddress::new(e.at), va).then(|| Self::answer(e, va))
    }

    /// The cached entry's answer for `va`, as its walk gave it.
    #[inline(always)]
    fn answer(e: Entry, va: VirtualAddress) -> Lookup {
        let entry = PdEntry::of(Frame::new(e.frame), real(u64::from(e.at)));
        Lookup::Present { hash: e.hash, entry, real: entry.frame().base() + va.page_offset() }
    }

    /// Verify mode: walk for `va` as well and take the walk's answer; record a hit the cache
    /// would have answered wrongly, and one only the main-store check answered rightly.
    #[cold]
    fn verify_hit(&mut self, va: VirtualAddress, e: Entry) -> R<Lookup> {
        let checked = self.still_holds(e, va);
        let walked = self.lookup(va);
        self.tlb.verified += 1;
        let real_of = |l: &Lookup| match *l {
            Lookup::Present { real, .. } | Lookup::Real(real) => u64::from(real.bits()),
            _ => u64::MAX,
        };
        let w = walked.as_ref().map_or(u64::MAX, real_of);
        let raw = Self::answer(e, va);
        if walked.as_ref().ok() != Some(&raw) {
            self.tlb.stale += 1;
            if self.tlb.stale_seen.len() < 64 {
                self.tlb.stale_seen.push((va.bits(), real_of(&raw), w));
            }
        }
        let answered = if self.tlb.check { checked } else { Some(raw) };
        match answered {
            Some(hit) => {
                self.tlb.hits += 1;
                if walked.as_ref().ok() != Some(&hit) {
                    self.tlb.mismatches.push((va.bits(), real_of(&hit), w));
                }
            }
            None => self.tlb.misses += 1,
        }
        walked
    }

    /// A write to real `[at, at + len)`: flush the cache if it may have changed a translation
    /// the cache holds.
    #[inline]
    pub(crate) fn tlb_wrote(&mut self, at: u64, len: u64, why: Flush) {
        let (ht, ht_len) = match self.arch {
            Arch::S38 => (u64::from(self.tlb.ht), u64::from(self.tlb.ht_len)),
            _ => (u64::from(self.hlic.hash_table.bits()), 4 * self.hlic.hash_entries),
        };
        if self.tlb.touched_by(at, len, ht, ht_len) {
            self.tlb.flush(why);
        }
    }

    /// A store of `data` at real `at` by the machine, before it is made: flush the cache if it
    /// may change a translation the cache holds (on the S/38, by the bytes it changes).
    #[inline]
    pub(crate) fn tlb_stored(&mut self, at: u64, data: &[u8]) {
        if !self.tlb.live {
            return;
        }
        if self.arch != Arch::S38 {
            return self.tlb_wrote(at, data.len() as u64, Flush::Store);
        }
        let old = &self.mem.bytes[at as usize..at as usize + data.len()];
        if self.tlb.s38_touched_by(at, old, data) {
            self.tlb.flush(Flush::Store);
        }
    }

    /// The S/38's tables latched again (at IMPL): what the cache holds was found in the old ones.
    pub(crate) fn tlb_latched(&mut self) {
        self.tlb.flush(Flush::Latch);
    }
}

#[cfg(test)]
mod tests {
    use super::super::speed::map;
    use super::super::{real, NoBus, SysImpi};
    use super::*;

    const SEG: u64 = 0xB001_2E00_0000;
    const PD: u64 = 0x10000;

    /// A 1 MB store with a page directory at 0x10000 and SEG+0x1000 in frame 8, SEG+0x2000 in
    /// frame 0x10.
    fn machine() -> SysImpi<NoBus> {
        let mut m = vec![0u8; 1 << 20];
        m[0x1A..0x20].copy_from_slice(&PD.to_be_bytes()[2..]);
        let mut c = SysImpi::from_image(m, super::super::test_hlic(0x80000, 0x100, 0x90000), NoBus);
        map(&mut c, SEG + 0x1000, 0x08);
        map(&mut c, SEG + 0x2000, 0x10);
        c
    }

    fn va(x: u64) -> VirtualAddress {
        VirtualAddress::new(x)
    }

    /// CAT+0x4A's current TDE: V=R on V2/V3, the enqueued (virtual) address on V1.
    #[test]
    fn the_current_tde_is_named_virtually_on_v1() {
        let mut c = machine();
        let t = real(0x10 * 0x200);
        c.set_tde_va(t, va(SEG + 0x2000));
        assert_eq!(c.current_tde_name(t), VirtualAddress::vr(t), "V2/V3: V=R");
        c.cpu.current_tde_virtual = true;
        assert_eq!(c.current_tde_name(t), va(SEG + 0x2000), "V1: the TDE's own address");
    }

    /// One declaration gives the processor every V1 form, so the system cannot set some and
    /// leave others at V2/V3's.
    #[test]
    fn declaring_v1_sets_every_v1_form() {
        use crate::system::{FratEntry, FrameWord, HoldLayout, HwaIo};
        let mut c = machine();
        c.cpu.declare_v1();
        assert_eq!(c.cpu.frame_word, FrameWord::DirectoryOffset);
        assert_eq!(c.cpu.hwa_io, HwaIo::Bit80);
        assert!(c.cpu.epde_frees_valid_vr && c.cpu.io_enables_dispatching);
        assert_eq!(c.cpu.frat_entry, FratEntry::Ten);
        assert_eq!(c.cpu.hold_layout, HoldLayout::S38);
        assert!(c.cpu.current_tde_virtual);
        assert_eq!(c.cpu.ti_code_at, 0x22);
    }

    /// TI logs its code in the machine check log where the handler reads it: +0x44 on V2/V3,
    /// +0x22 on V1 (V1R1's #MCIMCH, after QINSTALL's TI FFFF).
    #[test]
    fn ti_logs_its_code_at_44_on_v2_and_22_on_v1() {
        for (at, other) in [(0x44usize, 0x22usize), (0x22, 0x44)] {
            let mut c = machine();
            c.cpu.ti_code_at = at as u32;
            let (log, handler) = (0x6000usize, 0x7000u64);
            c.cpu.mem.bytes[0x3A..0x40].copy_from_slice(&VirtualAddress::vr(real(log as u64)).bits().to_be_bytes()[2..]);
            c.cpu.mem.bytes[0x42..0x48].copy_from_slice(&VirtualAddress::vr(real(handler)).bits().to_be_bytes()[2..]);
            c.set_r(crate::system::Reg::new(1), 0xFFFF);
            c.execute(0x0D, &[0x0D, 0x14]).unwrap();
            let half = |o: usize| u16::from_be_bytes(c.cpu.mem.bytes[log + o..log + o + 2].try_into().unwrap());
            assert_eq!(half(at), 0xFFFF, "code at +{at:x}");
            assert_eq!(half(other), 0, "nothing at +{other:x}");
            assert_eq!(c.cpu.mem.bytes[log + 2], 0x23, "designation");
        }
    }

    /// HWA's word 2 (the frame's real address, for an I/O descriptor): V2/V3 ask for it with
    /// immediate bit 0x01 (33); V1, which drops that bit, with 32 (V1R1's pager #SVE8PPR).
    #[test]
    fn hwa_word_2_is_bit_01_on_v2_and_32_on_v1() {
        use super::super::storage::HwaIo;
        for (form, imm, third) in [(HwaIo::Bit80, 0x32u8, true), (HwaIo::Bits81, 0x32, false), (HwaIo::Bits81, 0x33, true), (HwaIo::Bit80, 0x02, false)] {
            let mut c = machine();
            c.cpu.hwa_io = form;
            let (res, src) = (0x5000usize, 0x5100usize);
            c.cpu.mem.bytes[src..src + 6].copy_from_slice(&(SEG + 0x2010).to_be_bytes()[2..]);
            c.cpu.mem.bytes[res + 8..res + 12].fill(0xEE);
            c.cpu.b[1] = VirtualAddress::vr(real(res as u64)).bits();
            c.cpu.b[2] = VirtualAddress::vr(real(src as u64)).bits();
            c.execute(0xD8, &[0xD8, imm, 0x10, 0x00, 0x20, 0x00]).unwrap();
            assert_eq!(c.cpu.cc.bits(), 0, "{form:?} {imm:02x}: found");
            let w2 = u32::from_be_bytes(c.cpu.mem.bytes[res + 8..res + 12].try_into().unwrap());
            assert_eq!(w2, if third { 0x10 * 0x200 + 0x10 } else { 0xEEEE_EEEE }, "{form:?} HWA {imm:02x}");
        }
    }

    #[test]
    fn a_second_translation_of_a_page_is_a_hit_with_the_walks_answer() {
        let mut c = machine();
        let walked = c.cpu.lookup(va(SEG + 0x1010)).unwrap();
        assert_eq!(c.cpu.lookup_cached(va(SEG + 0x1010)).unwrap(), walked);
        assert_eq!((c.cpu.tlb.hits, c.cpu.tlb.misses), (0, 1));
        assert_eq!(c.cpu.lookup_cached(va(SEG + 0x1010)).unwrap(), walked);
        assert_eq!(c.cpu.lookup_cached(va(SEG + 0x11FF)).unwrap(), c.cpu.lookup(va(SEG + 0x11FF)).unwrap());
        assert_eq!((c.cpu.tlb.hits, c.cpu.tlb.misses), (2, 1));
    }

    /// A hit through xlate is a translation like a walk: the frame is referenced, and the
    /// real address is the walk's.
    #[test]
    fn a_hit_through_xlate_references_the_frame() {
        let mut c = machine();
        let walked = c.xlate(va(SEG + 0x2010), 2).unwrap();
        assert!(c.take_ref(Frame::new(0x10)), "referenced by the walk");
        assert!(!c.take_ref(Frame::new(0x10)));
        assert_eq!(c.xlate(va(SEG + 0x2010), 2).unwrap(), walked);
        assert_eq!(c.cpu.tlb.hits, 1);
        assert!(c.take_ref(Frame::new(0x10)), "referenced by the hit");
    }

    #[test]
    fn a_page_absent_or_vr_is_not_cached() {
        let mut c = machine();
        for _ in 0..2 {
            assert!(matches!(c.cpu.lookup_cached(va(SEG + 0x3000)).unwrap(), Lookup::Missing { .. }));
            assert!(matches!(c.cpu.lookup_cached(VirtualAddress::vr(real(0x4000))).unwrap(), Lookup::Real(_)));
        }
        assert_eq!((c.cpu.tlb.hits, c.cpu.tlb.misses, c.cpu.tlb.len()), (0, 2, 0));
    }

    /// An entry rewritten by a store the cache is not told of is not answered from it.
    #[test]
    fn a_hit_is_checked_against_the_entry_in_main_store() {
        let mut c = machine();
        c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap();
        let e = (PD + 32 * 8) as usize;
        // not valid, not changed: in transit
        c.cpu.mem.bytes[e + 0x0D] = 0x00;
        assert!(matches!(c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap(), Lookup::InTransit { .. }));
        // valid again, but naming another page
        c.cpu.mem.bytes[e + 0x0D] = 0x80;
        c.cpu.mem.bytes[e + 0x0B] ^= 0x10;
        assert!(matches!(c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap(), Lookup::Missing { .. }));
        assert_eq!(c.cpu.tlb.hits, 0);
        // the directory moved
        c.cpu.mem.bytes[e + 0x0B] ^= 0x10;
        assert!(matches!(c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap(), Lookup::Present { .. }));
        assert_eq!(c.cpu.tlb.hits, 1, "the entry as it was: answered from the cache");
        c.cpu.mem.bytes[0x1D] = 0x02; // the directory at 0x20000, where no entry names the page
        assert!(matches!(c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap(), Lookup::Missing { .. }));
        assert_eq!(c.cpu.tlb.hits, 1);
    }

    /// A page taken off its hash chain (its entry left as it was) is gone once the store that
    /// unchains it is made through the machine.
    #[test]
    fn a_store_into_the_hash_table_flushes() {
        let mut c = machine();
        c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap();
        let he = c.cpu.hlic.hash_entry(c.cpu.ht_hash(va(SEG + 0x1000)));
        c.store(he, &[0, 0, 0, 0], super::super::StoreBy::Processor);
        assert_eq!(c.cpu.tlb.flushes[Flush::Store as usize], 1);
        assert!(matches!(c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap(), Lookup::Missing { .. }));
        // a store elsewhere leaves the cache alone
        c.cpu.lookup_cached(va(SEG + 0x2000)).unwrap();
        c.store(real(0x5000), &[1, 2, 3, 4], super::super::StoreBy::Dma);
        c.cpu.lookup_cached(va(SEG + 0x2000)).unwrap();
        assert_eq!((c.cpu.tlb.flushes[Flush::Store as usize], c.cpu.tlb.hits), (1, 1));
    }

    #[test]
    fn verify_mode_takes_the_walk_and_records_a_disagreement() {
        let mut c = machine();
        c.cpu.tlb.verify = true;
        c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap();
        c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap();
        assert_eq!((c.cpu.tlb.verified, c.cpu.tlb.mismatches.len()), (1, 0));
        // unchained behind the cache's back: the walk says missing, the hit is recorded
        let he = c.cpu.hlic.hash_entry(c.cpu.ht_hash(va(SEG + 0x1000))).index();
        c.cpu.mem.bytes[he..he + 4].fill(0);
        assert!(matches!(c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap(), Lookup::Missing { .. }));
        assert_eq!(c.cpu.tlb.mismatches, [(SEG + 0x1000, 0x1000, u64::MAX)]);
        assert_eq!(c.cpu.tlb.stale, 1);
    }

    /// An entry rewritten behind the cache's back: refused by the check (a stale hit, not a
    /// mismatch), answered wrongly without it.
    #[test]
    fn verify_mode_tells_a_stale_entry_from_a_wrong_answer() {
        for check in [true, false] {
            let mut c = machine();
            (c.cpu.tlb.verify, c.cpu.tlb.check) = (true, check);
            c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap();
            c.cpu.mem.bytes[(PD + 32 * 8) as usize + 0x0D] = 0x00;
            assert!(matches!(c.cpu.lookup_cached(va(SEG + 0x1000)).unwrap(), Lookup::InTransit { .. }), "the walk's answer is taken");
            assert_eq!((c.cpu.tlb.stale, c.cpu.tlb.mismatches.len()), (1, usize::from(!check)), "check {check}");
        }
    }

    /// The S/38's tables as SM1's CAT names them (`s38vat.rs`): HT 1,024 entries at real
    /// 0x20000, PD 1,024 entries at real 0x30000.
    fn s38() -> SysImpi<NoBus> {
        use super::super::s38vat::S38Vat;
        let mut c = SysImpi::from_image(vec![0; 1 << 20], super::super::test_hlic(0, 1, 0), NoBus);
        c.set_arch(Arch::S38);
        c.cpu.mem.bytes[0x10..0x18].copy_from_slice(&[0x03, 0xFF, 0, 0, 0x01, 0x02, 0, 0]);
        c.cpu.mem.bytes[0x18..0x20].copy_from_slice(&[0x03, 0xFF, 0, 0, 0x01, 0x03, 0, 0]);
        c.cpu.s38_vat = S38Vat::latch(&c.cpu);
        c
    }

    /// Page `va` in frame `idx`: a valid PD entry put at the head of its hash chain, written
    /// straight into main store (the cache is not told).
    fn s38_map(c: &mut SysImpi<NoBus>, va: u64, idx: u16) {
        let v = c.cpu.s38_vat.unwrap();
        let he = v.ht_entry(v.hash(VirtualAddress::new(va))).index();
        let e = v.pd_entry(idx).index();
        let next = [c.cpu.mem.bytes[he], c.cpu.mem.bytes[he + 1]];
        c.cpu.mem.bytes[e..e + 4].copy_from_slice(&((va >> 16) as u32).to_be_bytes());
        c.cpu.mem.bytes[e + 4] = (((va >> 9) & 0x7F) as u8) << 1;
        c.cpu.mem.bytes[e + 5] = super::super::s38vat::VALID;
        c.cpu.mem.bytes[e + 6..e + 8].copy_from_slice(&next);
        c.cpu.mem.bytes[he..he + 2].copy_from_slice(&idx.to_be_bytes());
    }

    /// Two pages of segment 00D9 that share a hash chain.
    fn s38_chained_pair(c: &SysImpi<NoBus>) -> (u64, u64) {
        let v = c.cpu.s38_vat.unwrap();
        let a = 0x0000_00D9_0000u64;
        let h = v.hash(VirtualAddress::new(a));
        let b = (1..0x10000u64).map(|s| (0x0000_00D9_0000 + (s << 16)) & 0xFFFF_FFFF_FE00).find(|&b| v.hash(VirtualAddress::new(b)) == h).unwrap();
        (a, b)
    }

    #[test]
    fn an_s38_page_is_a_hit_with_the_walks_answer_and_its_reference_bit_does_not_flush() {
        let mut c = s38();
        s38_map(&mut c, 0x0000_00D9_0000, 0x200);
        let walked = c.cpu.lookup(va(0x0000_00D9_0010)).unwrap();
        assert!(matches!(walked, Lookup::Present { .. }));
        assert_eq!(c.xlate(va(0x0000_00D9_0010), 1).unwrap(), RealAddress::new(0x200 * 512 + 0x10));
        assert_eq!(c.cpu.lookup_cached(va(0x0000_00D9_0010)).unwrap(), walked);
        assert_eq!(c.xlate(va(0x0000_00D9_01FF), 1).unwrap(), RealAddress::new(0x200 * 512 + 0x1FF));
        assert_eq!((c.cpu.tlb.hits, c.cpu.tlb.misses), (2, 1));
        // the walk's reference bit and a store's change bit are set in the entry, and neither
        // flushes: a walk does not read them
        let e = c.cpu.s38_vat.unwrap().pd_entry(0x200).index();
        c.wr(va(0x0000_00D9_0020), &[1]).unwrap();
        assert_eq!(c.cpu.mem.bytes[e + 5], 0x80 | 0x40 | 0x20);
        assert_eq!(c.cpu.tlb.flushes, [0; 5]);
        // nor does the pin count or the VMC's bytes
        c.store(real(e as u64 + 8), &[1, 0x1F, 0, 0x20], super::super::StoreBy::Processor);
        assert_eq!(c.cpu.tlb.flushes, [0; 5]);
        assert_eq!(c.cpu.tlb.hits, 3);
    }

    #[test]
    fn an_s38_hit_is_checked_against_its_entry() {
        let mut c = s38();
        s38_map(&mut c, 0x0000_00D9_0000, 0x200);
        c.cpu.lookup_cached(va(0x0000_00D9_0000)).unwrap();
        let e = c.cpu.s38_vat.unwrap().pd_entry(0x200).index();
        c.cpu.mem.bytes[e + 5] = 0;
        assert!(matches!(c.cpu.lookup_cached(va(0x0000_00D9_0000)).unwrap(), Lookup::InTransit { .. }));
        c.cpu.mem.bytes[e + 5] = 0x80;
        c.cpu.mem.bytes[e + 4] ^= 0x02;
        assert!(matches!(c.cpu.lookup_cached(va(0x0000_00D9_0000)).unwrap(), Lookup::Missing { .. }));
        c.cpu.mem.bytes[e + 4] ^= 0x02;
        c.cpu.mem.bytes[e + 3] ^= 0x01;
        assert!(matches!(c.cpu.lookup_cached(va(0x0000_00D9_0000)).unwrap(), Lookup::Missing { .. }));
        assert_eq!(c.cpu.tlb.hits, 0);
    }

    /// A page taken off its chain by a store into the chain before it, its own entry left as
    /// it was: the store flushes, in the hash table or in an entry the walk read.
    #[test]
    fn an_s38_page_unchained_by_a_store_is_gone() {
        let mut c = s38();
        let (a, b) = s38_chained_pair(&c);
        s38_map(&mut c, a, 0x200);
        s38_map(&mut c, b, 0x201); // the chain: HT -> 0x201 (b) -> 0x200 (a)
        let v = c.cpu.s38_vat.unwrap();
        assert!(matches!(c.cpu.lookup_cached(va(a)).unwrap(), Lookup::Present { .. }));
        // b's link cleared: a is off the chain
        c.store(v.pd_entry(0x201) + 6, &[0, 0], super::super::StoreBy::Processor);
        assert_eq!(c.cpu.tlb.flushes[Flush::Store as usize], 1);
        assert!(matches!(c.cpu.lookup_cached(va(a)).unwrap(), Lookup::Missing { .. }));
        // b cached; the head of the chain cleared in the hash table: b is gone
        assert!(matches!(c.cpu.lookup_cached(va(b)).unwrap(), Lookup::Present { .. }));
        c.store(v.ht_entry(v.hash(va(b))), &[0, 0], super::super::StoreBy::Processor);
        assert_eq!(c.cpu.tlb.flushes[Flush::Store as usize], 2);
        assert!(matches!(c.cpu.lookup_cached(va(b)).unwrap(), Lookup::Missing { .. }));
        // a store into a PD entry no walk read, or the same bytes again, leaves the cache alone
        s38_map(&mut c, b, 0x201);
        c.cpu.lookup_cached(va(b)).unwrap();
        c.store(v.pd_entry(0x300), &[1, 2, 3, 4, 5, 6, 7, 8], super::super::StoreBy::Processor);
        let link = c.cpu.mem.bytes[(v.pd_entry(0x201) + 6).index()..(v.pd_entry(0x201) + 8).index()].to_vec();
        c.store(v.pd_entry(0x201) + 6, &link, super::super::StoreBy::Dma);
        assert_eq!(c.cpu.tlb.flushes[Flush::Store as usize], 2);
        assert!(matches!(c.cpu.lookup_cached(va(b)).unwrap(), Lookup::Present { .. }));
        assert_eq!(c.cpu.tlb.hits, 1);
    }

    #[test]
    fn the_s38s_tables_latched_again_flush() {
        let mut c = s38();
        s38_map(&mut c, 0x0000_00D9_0000, 0x200);
        c.cpu.lookup_cached(va(0x0000_00D9_0000)).unwrap();
        c.cpu.tlb_latched();
        assert_eq!((c.cpu.tlb.len(), c.cpu.tlb.flushes[Flush::Latch as usize], c.cpu.tlb.flushes[Flush::Restore as usize]), (0, 1, 0));
    }

    #[test]
    fn s38_verify_mode_finds_a_page_unchained_behind_the_caches_back() {
        let mut c = s38();
        c.cpu.tlb.verify = true;
        let (a, b) = s38_chained_pair(&c);
        s38_map(&mut c, a, 0x200);
        s38_map(&mut c, b, 0x201);
        c.cpu.lookup_cached(va(a)).unwrap();
        c.cpu.lookup_cached(va(a)).unwrap();
        assert_eq!((c.cpu.tlb.verified, c.cpu.tlb.mismatches.len()), (1, 0));
        let link = c.cpu.s38_vat.unwrap().pd_entry(0x201).index() + 6;
        c.cpu.mem.bytes[link..link + 2].fill(0);
        assert!(matches!(c.cpu.lookup_cached(va(a)).unwrap(), Lookup::Missing { .. }));
        assert_eq!(c.cpu.tlb.mismatches, [(a, 0x200 * 512, u64::MAX)]);
    }

    /// The S/38's translation instructions flush only by their stores.  HVVA (D8) reads a chain
    /// and changes the pin count, and EPDE setting the purge indicator changes the VMC's byte:
    /// neither is read by a walk, and the cache is kept.  EPDE taking the entry off its chain
    /// and freeing it changes what a walk reads: its stores flush.
    #[test]
    fn s38_translation_instructions_flush_only_by_their_stores() {
        let mut c = s38();
        s38_map(&mut c, 0x0000_00DC_0000, 0x210);
        c.cpu.lookup_cached(va(0x0000_00DC_0000)).unwrap();
        c.cpu.mem.bytes[0x6010..0x6016].copy_from_slice(&[0, 0, 0, 0xDC, 0, 0]);
        (c.cpu.b[4], c.cpu.b[5]) = (0x0000_0100_6000, 0x0000_0100_6010);
        c.execute(0xD8, &[0xD8, 0x08, 0x40, 0x00, 0x50, 0x00]).unwrap();
        assert_eq!(c.cpu.cc.bits(), 0, "valid, and pinned");
        let e = c.cpu.s38_vat.unwrap().pd_entry(0x210).index();
        assert_eq!(c.cpu.mem.bytes[e + 8], 1);
        assert_eq!(c.cpu.tlb.flushes, [0; 5]);
        assert!(matches!(c.cpu.lookup_cached(va(0x0000_00DC_0000)).unwrap(), Lookup::Present { .. }));
        assert_eq!(c.cpu.tlb.hits, 1);
        // EPDE of the entry, unpinned and not referenced: the purge indicator is set, CC 0
        (c.cpu.mem.bytes[e + 5], c.cpu.mem.bytes[e + 8]) = (super::super::s38vat::VALID, 0);
        c.cpu.mem.bytes[0x6020..0x6022].copy_from_slice(&0x210u16.to_be_bytes());
        c.cpu.b[4] = 0x0000_0100_6020;
        c.execute(0x83, &[0x83, 0x03, 0x40, 0x00]).unwrap();
        assert_eq!((c.cpu.cc.bits(), c.cpu.mem.bytes[e + 9] & 0x40), (0, 0x40), "the purge indicator set");
        assert_eq!(c.cpu.tlb.flushes, [0; 5], "a byte no walk reads");
        assert!(matches!(c.cpu.lookup_cached(va(0x0000_00DC_0000)).unwrap(), Lookup::Present { .. }));
        assert_eq!(c.cpu.tlb.hits, 2);
        // EPDE again: off its chain and free, CC 1 -- by stores that change what a walk reads
        c.execute(0x83, &[0x83, 0x03, 0x40, 0x00]).unwrap();
        assert_eq!(c.cpu.cc.bits(), 1, "taken out of translation");
        assert_eq!((c.cpu.tlb.flushes[Flush::Store as usize], c.cpu.tlb.flushes[Flush::Instruction as usize]), (1, 0));
        assert!(matches!(c.cpu.lookup_cached(va(0x0000_00DC_0000)).unwrap(), Lookup::Missing { .. }));
        assert_eq!(c.cpu.tlb.hits, 2);
    }

    /// A store into the hash table of the bytes already there leaves the cache alone.
    #[test]
    fn an_s38_store_of_the_same_bytes_into_the_hash_table_keeps_the_cache() {
        let mut c = s38();
        s38_map(&mut c, 0x0000_00D9_0000, 0x200);
        c.cpu.lookup_cached(va(0x0000_00D9_0000)).unwrap();
        let v = c.cpu.s38_vat.unwrap();
        let head = v.ht_entry(v.hash(va(0x0000_00D9_0000)));
        let same = c.cpu.mem.bytes[head.index()..head.index() + 2].to_vec();
        c.store(head, &same, super::super::StoreBy::Processor);
        assert_eq!(c.cpu.tlb.flushes, [0; 5]);
        assert!(matches!(c.cpu.lookup_cached(va(0x0000_00D9_0000)).unwrap(), Lookup::Present { .. }));
        assert_eq!(c.cpu.tlb.hits, 1);
    }
}
