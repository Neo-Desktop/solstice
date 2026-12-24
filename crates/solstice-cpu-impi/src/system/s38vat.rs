//! The System/38's virtual address translator (`Arch::S38`; SC21-9037-03 ch.8, p.8-2..8-10) and
//! the page-directory instructions in their S/38 operand forms (ch.10: HVVA p.10-237, IPDE
//! p.10-242, LHTEA p.10-261, LPDEA p.10-265, LPDEAR p.10-266, EPDE p.10-198, RPDE p.10-319, RRCRR
//! p.10-310).
//!
//! **The tables.**  The control address table gives the hash table (CAT+10: entries - 1, a
//! halfword; CAT+12: its address) and the primary directory (CAT+18: entries - 1; CAT+1A: its
//! address), both V=R; the processor latches them at IMPL ("changes do not affect the address
//! translation process", p.8-4): here at the hand-over ([`S38Vat::latch`]).
//!
//! **A hash table entry** is 16 bits: a PD index, 0 = the end of the chain.  **A PD entry** is 16
//! bytes, one per frame (frame = PD index; the real address is the index and the BID, p.8-8):
//! +0 SID (4), +4 the PID in bits 0-6 (bit 7, VA bit 39, zero), +5 status (X'80' valid, X'40'
//! reference, X'20' change, X'10' X'08' the I/O use bits), +6 the next index, +8 PINCNT, +9 the
//! VMC's status (bit 73 = X'40' the purge indicator, bits 75-79 = X'1F' storage management's pin,
//! as EPDE's diagram names them), +B the usage code (bit 90 = X'20').
//!
//! **The hash** (p.8-4/8-5): SID bytes 1-2 XOR SID bytes 2-3, XOR the PID's 7 bits in reverse
//! order aligned with the most significant bit of the hash-table-size mask, ANDed with the mask;
//! times 2 = the entry's offset.  The alignment follows the figure ("shift control to align
//! reverse-ordered bits with most significant bit of hash table size register mask data"); the
//! text's "shifted right once for each zero bit ..., plus one" is read as that alignment
//! (chosen here: the worked example under HVVA does not give its table size).  The VMC computes
//! hashes with HVVA and LHTEA, which use this same function, so a table SM1 builds is consistent
//! with the translator whatever the exact reading.
//!
//! **Not modelled:** the lookaside buffer (the reference bit is set on every translated access,
//! the change bit on every store through a virtual address: the buffer's effects without its
//! timing), the I/O use bits' effect on the I/O RARs.  The models 3-5 index masking applies to the
//! translator and the instructions alike ([`S38Vat::narrow`]).  The translation cache (`tlb.rs`)
//! keeps the pages walks found present, each hit checked against its PD entry: it changes no
//! answer, only how often a chain is walked.

use super::observe::Observer;
use super::storage::Lookup;
use super::{prog, real, Bus, Cpu, SysImpi, R};
use crate::address::{Arch, Frame, RealAddress, VirtualAddress};
use crate::decode::translate::Translate;
use crate::decode::types::{Cc, Storage};

/// The PD entry's status bits (byte +5) and the VMC's (+9, +B).
pub(crate) const VALID: u8 = 0x80;
pub(crate) const REFERENCE: u8 = 0x40;
pub(crate) const CHANGE: u8 = 0x20;
const IO_USE: u8 = 0x08;
const PURGE: u8 = 0x40;
const SM_PIN: u8 = 0x1F;
const USAGE: u8 = 0x20;

/// The translator's tables, latched from the CAT at IMPL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct S38Vat {
    /// The hash table's V=R address and real address, and its size mask (entries - 1).
    pub ht_va: VirtualAddress,
    pub ht: RealAddress,
    pub ht_mask: u16,
    /// The primary directory's V=R address and real address, and its entries - 1.
    pub pd_va: VirtualAddress,
    pub pd: RealAddress,
    pub pd_last: u16,
    /// Models 3, 4 and 5's narrower indexes: the HT index's bit 0 and the PD index's bits 0-3
    /// ignored (SC21 p.8-5, 8-6, "Models 3, 4, and 5 only").  Models 6-8 use all 16 bits (a PD of
    /// up to 65,536 entries).  Latched from the PD's size: more than 4,096 entries is a model 6-8
    /// (chosen here: the models 3-5 index reaches 4,096 frames).
    pub narrow: bool,
}

impl S38Vat {
    /// The tables CAT+10..1F name, when both are V=R addresses in main store; `None` for an
    /// image without them (the toys: every address V=R).
    pub fn latch(cpu: &Cpu) -> Option<S38Vat> {
        let m = &cpu.mem;
        let (ht_va, pd_va) = (VirtualAddress::new(m.u48(real(0x12))), VirtualAddress::new(m.u48(real(0x1A))));
        let (ht, pd) = (Arch::S38.as_vr(ht_va)?, Arch::S38.as_vr(pd_va)?);
        if pd.bits() == 0 || u64::from(pd.bits()) >= cpu.ms || u64::from(ht.bits()) >= cpu.ms {
            return None;
        }
        let pd_last = m.u16(real(0x18));
        Some(S38Vat { ht_va, ht, ht_mask: m.u16(real(0x10)), pd_va, pd, pd_last, narrow: pd_last < 0x1000 })
    }

    /// The hash table index of `va` (p.8-4/8-5).
    pub fn hash(&self, va: VirtualAddress) -> u16 {
        let sid = (va.bits() >> 16) as u32;
        let b = sid.to_be_bytes();
        let x = u16::from_be_bytes([b[1], b[2]]) ^ u16::from_be_bytes([b[2], b[3]]);
        let pid = ((va.bits() >> 9) & 0x7F) as u16;
        let rev = (0..7).fold(0u16, |r, k| r | ((pid >> k) & 1) << (6 - k));
        let z = self.ht_mask.leading_zeros();
        let p = (rev << 9) >> z;
        (x ^ p) & self.ht_mask
    }

    /// A hash table index as the model uses it: bit 0 ignored on models 3-5 (p.8-5, 10-261).
    pub fn ht_index(&self, index: u16) -> u16 {
        if self.narrow { index & 0x7FFF } else { index }
    }

    /// A PD index as the model uses it: bits 0-3 ignored on models 3-5 (p.8-5, 8-6).  The
    /// instruction pages (LPDEA p.10-265, LPDEAR p.10-266) state the masking with no model; the
    /// VMC built for a model 8 (16,384 frames) uses LPDEAR with indexes from 4,096 up and expects
    /// distinct entries, so they follow chapter 8.
    pub fn pd_index(&self, index: u16) -> u16 {
        if self.narrow { index & 0x0FFF } else { index }
    }

    /// The real address of hash table entry `index`.
    pub fn ht_entry(&self, index: u16) -> RealAddress {
        self.ht + ((self.ht_index(index) as u32) << 1)
    }

    /// The real address of PD entry `index`.
    pub fn pd_entry(&self, index: u16) -> RealAddress {
        self.pd + ((self.pd_index(index) as u32) << 4)
    }
}

impl Cpu {
    /// What the S/38 translator finds for the virtual (not V=R) address `va`.
    pub(crate) fn s38_lookup(&self, va: VirtualAddress) -> R<Lookup> {
        self.s38_walk(va).map(|(found, _)| found)
    }

    /// [`Cpu::s38_lookup`], and the end of the PD entries its walk read (the real address past
    /// the furthest): a store below it may change what the walk would find again
    /// (the translation cache, `tlb.rs`).
    pub(crate) fn s38_walk(&self, va: VirtualAddress) -> R<(Lookup, u32)> {
        let Some(v) = self.s38_vat else {
            return super::not_in_arch(self.arch, format!("V=V address {va:012X}: the image's CAT names no primary directory and hash table (CAT+10..1F) for S/38 translation"));
        };
        let hash = v.hash(va);
        let (sid, pid) = ((va.bits() >> 16) as u32, (((va.bits() >> 9) & 0x7F) as u8) << 1);
        let mut idx = self.mem.u16(v.ht_entry(hash));
        let mut n = 0;
        let mut end = 0u32;
        while idx != 0 {
            let e = v.pd_entry(idx);
            if u64::from(e.bits()) + 16 > self.ms {
                return prog(0x1A, format!("addressing: the hash chain of {va:012X} names PD entry {idx:#x} at {e}, past main store"));
            }
            end = end.max(e.bits() + 16);
            if self.mem.u32(e) == sid && self.mem.bytes[(e + 4).index()] & 0xFE == pid {
                let status = self.mem.bytes[(e + 5).index()];
                let entry = super::storage::PdEntry::s38(Frame::new(idx as u32), e);
                if status & VALID == 0 {
                    return Ok((Lookup::InTransit { hash: hash as u64, entry, status }, end));
                }
                let r = Frame::new(idx as u32).base() + va.page_offset();
                if u64::from(r.bits()) >= self.ms {
                    return Ok((Lookup::Beyond, end));
                }
                return Ok((Lookup::Present { hash: hash as u64, entry, real: r }, end));
            }
            idx = self.mem.u16(e + 6);
            n += 1;
            if n > 70_000 {
                return super::check(format!("S/38 hash chain loop for {va:012X} (hash {hash:#x})"));
            }
        }
        Ok((Lookup::Missing { hash: hash as u64 }, end))
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    fn vat(&mut self, what: &str) -> R<S38Vat> {
        match self.cpu.s38_vat {
            Some(v) => Ok(v),
            None => self.stop_not_in_arch(format!("{what}: the image's CAT names no primary directory and hash table (CAT+10..1F)")),
        }
    }

    /// Bits `bits` of the S/38 PD entry of `frame` set (the reference bit on a translated access,
    /// the change bit on a store through a virtual address).
    pub(crate) fn s38_mark(&mut self, frame: Frame, bits: u8) {
        let Some(v) = self.cpu.s38_vat else { return };
        if frame.number() > v.pd_last as u32 {
            return;
        }
        let at = v.pd_entry(frame.number() as u16) + 5;
        let s = self.m8(at);
        if s & bits != bits {
            self.put_noted(at, &[s | bits]);
        }
    }

    /// The halfword PD index an operand names (halfword aligned, else specification).
    fn pd_index_at(&mut self, op: Storage, what: &str) -> R<u16> {
        let ad = self.ea_of(op);
        if !ad.is_aligned(2) {
            return prog(0x18, format!("{what}: the operand is not halfword aligned"));
        }
        Ok(self.u16_(ad)? as u16)
    }

    /// The virtual page PD entry `e` (real) names: SID (bytes 0-3) and PID (byte 4, X'FE').
    fn entry_page(&self, e: RealAddress) -> VirtualAddress {
        VirtualAddress::new((self.cpu.mem.u32(e) as u64) << 16 | ((self.cpu.mem.bytes[e.index() + 4] as u64 >> 1) << 9))
    }

    /// A trace line for a PD entry an instruction took out of translation.
    fn note_pd(&mut self, what: &str, idx: u16, page: VirtualAddress) {
        if self.tracing() {
            self.emit(&format!("S38 {what}: PD entry {idx:#05x} ({page}) out of translation"));
        }
    }

    /// Whether PD entry `e` (real) holds a V=R address.
    fn entry_is_vr(&self, e: RealAddress) -> bool {
        let va = VirtualAddress::new((self.cpu.mem.u32(e) as u64) << 16);
        self.is_vr(va)
    }

    /// Unlink PD entry `idx` from the chain of hash index `hash`; whether it was on it.
    fn s38_unlink(&mut self, v: S38Vat, hash: u16, idx: u16) -> R<bool> {
        let he = v.ht_entry(hash);
        let mut prev: Option<RealAddress> = None;
        let mut cur = self.cpu.mem.u16(he);
        let mut n = 0;
        while cur != 0 {
            let e = v.pd_entry(cur);
            let next = self.cpu.mem.u16(e + 6);
            if v.pd_index(cur) == v.pd_index(idx) {
                match prev {
                    None => self.put_noted(he, &next.to_be_bytes()),
                    Some(p) => self.put_noted(p + 6, &next.to_be_bytes()),
                }
                return Ok(true);
            }
            prev = Some(e);
            cur = next;
            n += 1;
            if n > 70_000 {
                return super::check(format!("S/38 hash chain loop at hash {hash:#x}"));
            }
        }
        Ok(false)
    }

    /// An entry taken out of the directory (RPDE, EPDE's reuse): SID/PID <- 00 0001 and the
    /// index shifted left one, bits 40-63 (status, next index) zero.  That is the frame's own
    /// V=R address, X'0000 0100 0000' plus the index times 512, and it is added, not ORed: from
    /// frame X'8000' (16 MB) on, the index's top bit carries into the SID, which becomes
    /// 0000 02xx.  The VMC reads it that way: `#SMMSIT` +0A5C takes an entry's frame from its
    /// SID and PID and sets X'8000' when the SID's third byte is 02.
    fn s38_free_entry(&mut self, e: RealAddress, idx: u16) {
        let idx = self.cpu.s38_vat.map_or(idx & 0x0FFF, |v| v.pd_index(idx));
        let va = 0x0100_0000u64 + ((idx as u64) << 9);
        let mut b = [0u8; 8];
        b[..4].copy_from_slice(&((va >> 16) as u32).to_be_bytes());
        b[4] = (((va >> 9) & 0x7F) as u8) << 1;
        self.put_noted(e, &b);
    }

    /// The translation family on the S/38 (`exec_translate` sends it here under `Arch::S38`).
    pub(crate) fn exec_translate_s38(&mut self, insn: Translate) -> R<()> {
        match insn {
            Translate::Lpdear { b, w } => {
                // LPDEAR (p.10-266): B1 <- PD + R2 * 16 (R2 & 0FFF on models 3-5)
                let v = self.vat("LPDEAR")?;
                let idx = self.r(w) as u16;
                self.cpu.b[b.index()] = u64::from(v.pd_va) + ((v.pd_index(idx) as u64) << 4);
            }
            Translate::Lpdea { b, frame } => {
                // LPDEA (p.10-265): B1 <- PD + the halfword * 16 (& 0FFF on models 3-5)
                let v = self.vat("LPDEA")?;
                let idx = self.pd_index_at(frame, "LPDEA")?;
                self.cpu.b[b.index()] = u64::from(v.pd_va) + ((v.pd_index(idx) as u64) << 4);
            }
            Translate::Lhtea { b, index } => {
                // LHTEA (p.10-261): B1 <- HT + the halfword * 2 (& 7FFF on models 3-5)
                let v = self.vat("LHTEA")?;
                let idx = self.pd_index_at(index, "LHTEA")?;
                self.cpu.b[b.index()] = u64::from(v.ht_va) + ((v.ht_index(idx) as u64) << 1);
            }
            Translate::Hwa { result, address, imm } => self.hvva(result, address, imm.value())?,
            Translate::Ipde { frame } => {
                // IPDE (p.10-242): pin count 0 -> the valid bit reset, CC 0; else CC 1, no change
                let v = self.vat("IPDE")?;
                let idx = self.pd_index_at(frame, "IPDE")?;
                let e = v.pd_entry(idx);
                if self.entry_is_vr(e) {
                    return prog(0x18, format!("IPDE: PD entry {idx:#x} holds a V=R address"));
                }
                if self.m8(e + 8) != 0 {
                    self.cpu.cc = Cc::new(1);
                } else {
                    let s = self.m8(e + 5);
                    self.put_noted(e + 5, &[s & !VALID]);
                    self.cpu.cc = Cc::new(0);
                    let page = self.entry_page(e);
                    self.note_pd("IPDE", idx, page);
                }
            }
            Translate::Rrcrr { frame } => {
                // RRCRR (p.10-310): CC = reference*2 + change; the reference bit reset
                let v = self.vat("RRCRR")?;
                let idx = self.pd_index_at(frame, "RRCRR")?;
                let e = v.pd_entry(idx);
                if self.entry_is_vr(e) {
                    return prog(0x18, format!("RRCRR: PD entry {idx:#x} holds a V=R address"));
                }
                let s = self.m8(e + 5);
                self.cpu.cc = Cc::new(u8::from(s & REFERENCE != 0) * 2 + u8::from(s & CHANGE != 0));
                if s & REFERENCE != 0 {
                    self.put_noted(e + 5, &[s & !REFERENCE]);
                }
            }
            Translate::Rpoe { entry } => {
                // RPDE (p.10-319): the word = hash index, PD index; the entry off its chain
                // (specification when it is not on it), rewritten free
                let v = self.vat("RPDE")?;
                let ad = self.ea_of(entry);
                if !ad.is_aligned(4) {
                    return prog(0x18, "RPDE: the operand is not word aligned".into());
                }
                let w = self.u32_(ad)? as u32;
                let (hash, idx) = ((w >> 16) as u16, w as u16);
                if !self.s38_unlink(v, hash, idx)? {
                    return prog(0x18, format!("RPDE: PD entry {idx:#x} is not on the chain of hash index {hash:#x}"));
                }
                let e = v.pd_entry(idx);
                let page = self.entry_page(e);
                self.s38_free_entry(e, idx);
                self.note_pd("RPDE", idx, page);
            }
            Translate::Epde { frame } => self.epde(frame)?,
            Translate::Sacm { .. } | Translate::Racm => unreachable!("the address compare facility is the S/38's own: exec_translate keeps it"),
            other => {
                return self.stop_not_in_arch(format!("{other:?}: an AS/400 addition (not in SC21-9037 Fig. B-2)"));
            }
        }
        Ok(())
    }

    /// HVVA (p.10-237): the word at `result` <- hash index, PD index; CC 3 a V=R address, 2 not
    /// in the PD, 1 invalid, 0 valid (and then the pin count incremented with I X'08',
    /// decremented with X'0C').
    fn hvva(&mut self, result: Storage, address: Storage, i: u8) -> R<()> {
        let v = self.vat("HVVA")?;
        let (r1, a2) = (self.ea_of(result), self.ea_of(address));
        if !r1.is_aligned(4) || !a2.is_aligned(2) {
            return prog(0x18, "HVVA: operand alignment".into());
        }
        let va = VirtualAddress::new(self.rd(a2, 6)?.iter().fold(0u64, |a, b| a << 8 | *b as u64));
        if self.is_vr(va) {
            self.cpu.cc = Cc::new(3);
            return Ok(());
        }
        let hash = v.hash(va);
        self.wr(r1, &hash.to_be_bytes())?;
        match self.cpu.s38_lookup(va)? {
            Lookup::Missing { .. } => self.cpu.cc = Cc::new(2),
            Lookup::InTransit { entry, .. } => {
                self.wr(r1 + 2, &(entry.frame().number() as u16).to_be_bytes())?;
                self.cpu.cc = Cc::new(1);
            }
            Lookup::Present { entry, .. } => {
                self.wr(r1 + 2, &(entry.frame().number() as u16).to_be_bytes())?;
                let pin = entry.address() + 8;
                let old = self.m8(pin);
                let new = match i & 0x0C {
                    0x08 => Some(old.checked_add(1).ok_or(()).or_else(|_| super::check("HVVA: pin count overflow = machine check (p.10-237)".into()))?),
                    0x0C => Some(old.checked_sub(1).ok_or(()).or_else(|_| {
                        super::check(format!("HVVA: pin count underflow = machine check (p.10-237): {va} (PD entry {:06X})", entry.address()))
                    })?),
                    _ => None,
                };
                if let Some(n) = new {
                    self.put_noted(pin, &[n]);
                    if self.tracing() {
                        self.emit(&format!("HVVA {} {va} (PD entry {:06X}): pin count {old} -> {n}", if n > old { "pin" } else { "unpin" }, entry.address()));
                    }
                }
                self.cpu.cc = Cc::new(0);
            }
            Lookup::Real(_) | Lookup::Beyond => self.cpu.cc = Cc::new(3),
        }
        Ok(())
    }

    /// EPDE (p.10-198..10-200, its operation diagram).
    fn epde(&mut self, frame: Storage) -> R<()> {
        let v = self.vat("EPDE")?;
        let idx = self.pd_index_at(frame, "EPDE")?;
        let e = v.pd_entry(idx);
        let (s, pin, vmc, usage) = (self.m8(e + 5), self.m8(e + 8), self.m8(e + 9), self.m8(e + 0xB));
        let cc = if s & VALID != 0 {
            if pin != 0 || vmc & SM_PIN != 0 {
                2
            } else if s & REFERENCE == 0 {
                if vmc & PURGE != 0 || usage & USAGE != 0 {
                    if s & CHANGE != 0 {
                        3
                    } else {
                        if s & IO_USE != 0 {
                            let page = VirtualAddress::new((self.cpu.mem.u32(e) as u64) << 16 | ((self.m8(e + 4) as u64 >> 1) << 9));
                            for r in self.cpu.io_rars.iter_mut() {
                                if r.is_some_and(|x| x.page() == page.page()) {
                                    *r = None;
                                }
                            }
                        }
                        let va = VirtualAddress::new((self.cpu.mem.u32(e) as u64) << 16 | ((self.m8(e + 4) as u64 >> 1) << 9));
                        if !self.s38_unlink(v, v.hash(va), idx)? {
                            return prog(0x18, format!("EPDE: PD entry {idx:#x} is not on its hash chain"));
                        }
                        self.s38_free_entry(e, idx);
                        self.note_pd("EPDE", idx, va);
                        1
                    }
                } else {
                    self.put_noted(e + 9, &[vmc | PURGE]);
                    0
                }
            } else {
                self.put_noted(e + 9, &[vmc & !PURGE]);
                self.put_noted(e + 5, &[s & !REFERENCE]);
                if self.entry_is_vr(e) {
                    return prog(0x18, format!("EPDE: PD entry {idx:#x} holds a V=R address"));
                }
                0
            }
        } else if vmc & SM_PIN == 0 {
            if self.entry_is_vr(e) {
                1
            } else {
                0
            }
        } else {
            2
        };
        self.cpu.cc = Cc::new(cc);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::{Fault, NoBus};

    /// SM1's tables (as SM1's CAT names them): HT 1,024 entries at 0000 0102 0000, PD 1,024
    /// entries at 0000 0103 0000.
    fn sm1_vat() -> SysImpi<NoBus> {
        let mut c = SysImpi::from_image(vec![0; 1 << 20], crate::system::test_hlic(0, 1, 0), NoBus);
        c.set_arch(Arch::S38);
        let p = |c: &mut SysImpi<NoBus>, at: usize, b: &[u8]| c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(b);
        p(&mut c, 0x10, &[0x03, 0xFF, 0, 0, 0x01, 0x02, 0, 0]);
        p(&mut c, 0x18, &[0x03, 0xFF, 0, 0, 0x01, 0x03, 0, 0]);
        c.cpu.s38_vat = S38Vat::latch(&c.cpu);
        c
    }

    /// Map page `va` to frame `idx`: a valid PD entry put at the head of its hash chain.
    fn map(c: &mut SysImpi<NoBus>, va: u64, idx: u16) {
        let v = c.cpu.s38_vat.unwrap();
        let he = v.ht_entry(v.hash(VirtualAddress::new(va))).index();
        let e = v.pd_entry(idx).index();
        let next = [c.cpu.mem.bytes[he], c.cpu.mem.bytes[he + 1]];
        c.cpu.mem.bytes[e..e + 4].copy_from_slice(&((va >> 16) as u32).to_be_bytes());
        c.cpu.mem.bytes[e + 4] = (((va >> 9) & 0x7F) as u8) << 1;
        c.cpu.mem.bytes[e + 5] = VALID;
        c.cpu.mem.bytes[e + 6..e + 8].copy_from_slice(&next);
        c.cpu.mem.bytes[he..he + 2].copy_from_slice(&idx.to_be_bytes());
    }

    #[test]
    fn sm1s_tables_are_latched_from_its_cat() {
        let c = sm1_vat();
        let v = c.cpu.s38_vat.unwrap();
        assert_eq!((v.ht, v.ht_mask, v.pd, v.pd_last), (RealAddress::new(0x2_0000), 0x3FF, RealAddress::new(0x3_0000), 0x3FF));
        assert_eq!(v.ht_va.bits(), 0x0000_0102_0000);
    }

    #[test]
    fn a_v_eq_v_page_translates_through_its_chain_and_marks_reference_and_change() {
        let mut c = sm1_vat();
        // the I/O event stack's page (segment 00D9) and the MCR copy's (00DB) in frames 0x200 and 0x201
        map(&mut c, 0x0000_00D9_0000, 0x200);
        map(&mut c, 0x0000_00DB_0200, 0x201);
        assert_eq!(c.xlate(VirtualAddress::new(0x0000_00D9_0010), 1).unwrap(), RealAddress::new(0x200 * 512 + 0x10));
        assert_eq!(c.xlate(VirtualAddress::new(0x0000_00DB_03FF), 1).unwrap(), RealAddress::new(0x201 * 512 + 0x1FF));
        let e = c.cpu.s38_vat.unwrap().pd_entry(0x200).index();
        assert_eq!(c.cpu.mem.bytes[e + 5], VALID | REFERENCE, "referenced");
        c.wr(VirtualAddress::new(0x0000_00D9_0020), &[1]).unwrap();
        assert_eq!(c.cpu.mem.bytes[e + 5] & CHANGE, CHANGE, "changed by a store");
        // not mapped: an address translation exception (12), nullified
        match c.xlate(VirtualAddress::new(0x0000_00DA_0000), 1) {
            Err(Fault::Prog(a)) => assert_eq!((a.code, a.nullify), (0x12, true)),
            other => panic!("{other:?}"),
        }
        // invalid: also 12
        c.cpu.mem.bytes[e + 5] &= !VALID;
        assert!(matches!(c.xlate(VirtualAddress::new(0x0000_00D9_0010), 1), Err(Fault::Prog(_))));
    }

    #[test]
    fn the_hash_spreads_the_pid_and_stays_in_the_table() {
        let c = sm1_vat();
        let v = c.cpu.s38_vat.unwrap();
        let hs: std::collections::BTreeSet<u16> = (0..128u64).map(|p| v.hash(VirtualAddress::new(0x0000_00DA_0000 | p << 9))).collect();
        assert_eq!(hs.len(), 128, "the 128 pages of a segment hash to 128 classes");
        assert!(hs.iter().all(|&h| h <= 0x3FF));
    }

    #[test]
    fn lhtea_lpdea_and_lpdear_give_sc21s_example_addresses() {
        let mut c = sm1_vat();
        // LPDEA's example (p.10-265, PD at 0000 0101 0000 there): index 0082 -> PD + 0820
        c.cpu.mem.bytes[0x5000..0x5002].copy_from_slice(&[0x00, 0x82]);
        c.cpu.b[4] = 0x0000_0100_5000;
        c.execute(0x83, &[0x83, 0x61, 0x40, 0x00]).unwrap();
        assert_eq!(c.cpu.b[6], 0x0000_0103_0820);
        // LHTEA's example (p.10-261): index 0621 -> HT + 0C42
        c.cpu.mem.bytes[0x5000..0x5002].copy_from_slice(&[0x06, 0x21]);
        c.execute(0x83, &[0x83, 0x82, 0x40, 0x00]).unwrap();
        assert_eq!(c.cpu.b[8], 0x0000_0102_0C42);
        // LPDEAR (p.10-266): R(8) = 0082
        c.cpu.b[8] = 0x82;
        c.execute(0x25, &[0x25, 0x68]).unwrap();
        assert_eq!(c.cpu.b[6], 0x0000_0103_0820);
    }

    #[test]
    fn hvva_reports_v_eq_r_missing_invalid_and_valid_and_pins() {
        let mut c = sm1_vat();
        map(&mut c, 0x0000_00DC_0000, 0x210);
        let p = |c: &mut SysImpi<NoBus>, at: usize, b: &[u8]| c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(b);
        c.cpu.b[4] = 0x0000_0100_6000;
        c.cpu.b[5] = 0x0000_0100_6010;
        let hvva = |c: &mut SysImpi<NoBus>, i: u8| {
            c.execute(0xD8, &[0xD8, i, 0x40, 0x00, 0x50, 0x00]).unwrap();
            (c.cpu.cc.bits(), c.cpu.mem.u32(RealAddress::new(0x6000)))
        };
        p(&mut c, 0x6010, &[0, 0, 1, 0, 0, 0]);
        assert_eq!(hvva(&mut c, 0).0, 3, "V=R");
        p(&mut c, 0x6010, &[0, 0, 0, 0xDD, 0, 0]);
        assert_eq!(hvva(&mut c, 0).0, 2, "not in the PD");
        p(&mut c, 0x6010, &[0, 0, 0, 0xDC, 0, 0x40]);
        let (cc, w) = hvva(&mut c, 0x08);
        let h = c.cpu.s38_vat.unwrap().hash(VirtualAddress::new(0x0000_00DC_0040));
        assert_eq!((cc, w), (0, (h as u32) << 16 | 0x210));
        let e = c.cpu.s38_vat.unwrap().pd_entry(0x210).index();
        assert_eq!(c.cpu.mem.bytes[e + 8], 1, "pinned");
        hvva(&mut c, 0x0C);
        assert_eq!(c.cpu.mem.bytes[e + 8], 0, "unpinned");
        // IPDE: pinned -> CC 1, unpinned -> invalidated, CC 0; then HVVA says 1
        c.cpu.mem.bytes[e + 8] = 1;
        p(&mut c, 0x6020, &[0x02, 0x10]);
        c.execute(0x83, &[0x83, 0x05, 0x40, 0x20]).unwrap();
        assert_eq!(c.cpu.cc.bits(), 1);
        c.cpu.mem.bytes[e + 8] = 0;
        c.execute(0x83, &[0x83, 0x05, 0x40, 0x20]).unwrap();
        assert_eq!((c.cpu.cc.bits(), c.cpu.mem.bytes[e + 5] & VALID), (0, 0));
        assert_eq!(hvva(&mut c, 0).0, 1, "invalid");
    }

    /// A busy SRQ's page is pinned while an instruction is suspended on it (and the VMC's handler
    /// unpins it): on the S/38 the count is byte 8 of the 16-byte PD entry, HVVA's, not the
    /// AS/400 entry's byte 4 (else the unpin underflows and machine-checks).
    #[test]
    fn an_s38_busy_srq_pins_its_pages_pd_entry_byte_8() {
        let mut c = sm1_vat();
        map(&mut c, 0x8001_4100_0000, 0x211);
        let e = c.cpu.s38_vat.unwrap().pd_entry(0x211).index();
        let (q, va) = (RealAddress::new(0x211 * 512 + 0xA0), VirtualAddress::new(0x8001_4100_00A0));
        c.srq_pin(q, va, true, "test");
        assert_eq!(c.cpu.mem.bytes[e + 8], 1, "pinned in byte 8");
        assert_eq!(c.cpu.mem.bytes[e + 4], 0x00, "the PID byte untouched");
        c.srq_pin(q, va, false, "test");
        assert_eq!(c.cpu.mem.bytes[e + 8], 0, "unpinned");
    }

    #[test]
    fn rrcrr_epde_and_rpde_follow_sc21() {
        let mut c = sm1_vat();
        map(&mut c, 0x0000_00DE_0000, 0x220);
        let v = c.cpu.s38_vat.unwrap();
        let e = v.pd_entry(0x220).index();
        let p = |c: &mut SysImpi<NoBus>, at: usize, b: &[u8]| c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(b);
        c.cpu.b[4] = 0x0000_0100_6000;
        p(&mut c, 0x6000, &[0x02, 0x20]);
        // RRCRR: reference and change both on -> CC 3, the reference bit reset
        c.cpu.mem.bytes[e + 5] = VALID | REFERENCE | CHANGE;
        c.execute(0x83, &[0x83, 0x00, 0x40, 0x00]).unwrap();
        assert_eq!((c.cpu.cc.bits(), c.cpu.mem.bytes[e + 5]), (3, VALID | CHANGE));
        // EPDE: valid, unpinned, not referenced, no purge indicator -> it is set, CC 0
        c.execute(0x83, &[0x83, 0x03, 0x40, 0x00]).unwrap();
        assert_eq!((c.cpu.cc.bits(), c.cpu.mem.bytes[e + 9] & PURGE), (0, PURGE));
        // ... and again: changed -> CC 3
        c.execute(0x83, &[0x83, 0x03, 0x40, 0x00]).unwrap();
        assert_eq!(c.cpu.cc.bits(), 3);
        // ... unchanged -> removed from its chain, rewritten free, CC 1
        c.cpu.mem.bytes[e + 5] = VALID;
        c.execute(0x83, &[0x83, 0x03, 0x40, 0x00]).unwrap();
        assert_eq!(c.cpu.cc.bits(), 1);
        assert_eq!(&c.cpu.mem.bytes[e..e + 8], &[0, 0, 1, 0x04, 0x40, 0, 0, 0]);
        assert!(matches!(c.xlate(VirtualAddress::new(0x0000_00DE_0000), 1), Err(Fault::Prog(_))));
        // RPDE: map again, remove by (hash, index)
        map(&mut c, 0x0000_00DE_0000, 0x220);
        let h = v.hash(VirtualAddress::new(0x0000_00DE_0000));
        p(&mut c, 0x6004, &[(h >> 8) as u8, h as u8, 0x02, 0x20]);
        c.execute(0x83, &[0x83, 0x04, 0x40, 0x04]).unwrap();
        assert!(matches!(c.xlate(VirtualAddress::new(0x0000_00DE_0000), 1), Err(Fault::Prog(_))));
        // RPDE of an entry not on the chain: specification
        assert!(matches!(c.execute(0x83, &[0x83, 0x04, 0x40, 0x04]), Err(Fault::Prog(a)) if a.code == 0x18));
    }

    /// A 32 MB directory (65,536 frames, the 5382's V=R window): an entry freed above 16 MB names
    /// its frame's V=R address, SID 0000 02xx, as the VMC's `#SMMSIT` reads it back (X'8000'
    /// when the SID's third byte is 02).  ORing the index's carry into 01 named the frame 16 MB
    /// lower, and a page the VMC brought into such a frame was never found again.
    #[test]
    fn an_entry_freed_above_16_mb_names_its_frame_in_sid_02xx() {
        let mut c = SysImpi::from_image(vec![0; 4 << 20], crate::system::test_hlic(0, 1, 0), NoBus);
        c.set_arch(Arch::S38);
        let p = |c: &mut SysImpi<NoBus>, at: usize, b: &[u8]| c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(b);
        p(&mut c, 0x10, &[0xFF, 0xFF, 0, 0, 0x01, 0x20, 0, 0]);
        p(&mut c, 0x18, &[0xFF, 0xFF, 0, 0, 0x01, 0x10, 0, 0]);
        c.cpu.s38_vat = S38Vat::latch(&c.cpu);
        let v = c.cpu.s38_vat.unwrap();
        assert!(!v.narrow);
        for (idx, free) in [(0x1A20u16, [0, 0, 0x01, 0x34, 0x40]), (0x9A20, [0, 0, 0x02, 0x34, 0x40]), (0xFFFF, [0, 0, 0x02, 0xFF, 0xFE])] {
            map(&mut c, 0x0000_00DE_0000, idx);
            let h = v.hash(VirtualAddress::new(0x0000_00DE_0000));
            p(&mut c, 0x6004, &[(h >> 8) as u8, h as u8, (idx >> 8) as u8, idx as u8]);
            c.cpu.b[4] = 0x0000_0100_6000;
            c.execute(0x83, &[0x83, 0x04, 0x40, 0x04]).unwrap();
            let e = v.pd_entry(idx).index();
            assert_eq!(&c.cpu.mem.bytes[e..e + 8], &[free[0], free[1], free[2], free[3], free[4], 0, 0, 0], "frame {idx:#x}");
        }
    }
}
