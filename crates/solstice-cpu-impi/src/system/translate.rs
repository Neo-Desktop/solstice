//! Translation and frames on the processor: the instructions of [`Translate`] -- the PD entry,
//! hash table and frame-list operations, HWA, page present -- on the translation machinery
//! of `storage.rs` (`xlate`, `vat_lookup`, the frame lists).

use super::observe::Observer;
use crate::decode::types::Cc;
use super::storage::{HwaIo, PdEntry, ADDRESSING};
use super::{prog, real, Bus, Fault, SysImpi, M32, M48, R, VR};
use super::compare::CompareOn;
use crate::address::{Frame, RealAddress, VirtualAddress};
use crate::decode::translate::Translate;
use crate::decode::types::{Imm8, Storage};

impl<B: Bus, O: Observer> SysImpi<B, O> {
    pub(crate) fn exec_translate(&mut self, insn: Translate) -> R<()> {
        if self.cpu.arch == crate::address::Arch::S38 && !matches!(insn, Translate::Sacm { .. } | Translate::Racm) {
            return self.exec_translate_s38(insn);
        }
        match insn {
            Translate::Lpdear { b, w } => {
                // LPDEAR.  S/38 (SC21 p.10-266): B1 <- PD origin + R2*16.  AS/400 (its semantics
                // from the licensed internal code's use): W(r2) holds the frame's WORD (storage.rs
                // `FrameWord`: its real address, or as the system declares) and entries are 32
                // bytes: B1 <- PD + frame * 32.
                let (a, b) = (b, w);
                self.cpu.b[a.index()] = (self.ra6(real(0x1A)) + u64::from(self.cpu.frame_of_word(self.w(b)).number()) * 32) & M48;
            }
            // S/38 Fig.B-2: e0 RRCRR e1 LPDEA e2 LHTEA e3 EPDE e4 RPDE e5 IPDE e9 STSOP
            Translate::Lhtea { b, index } => {
                // LHTEA: B1 <- hash table entry address for the word hash index at op2
                let (a, ad) = (b, self.ea_of(index));
                let v = self.u32_(ad)?;
                self.cpu.b[a.index()] = u64::from(self.vr(self.cpu.hlic.hash_entry(v & (self.cpu.hlic.hash_entries - 1))));
            }
            Translate::Lpdea { b, frame } => {
                // LPDEA: AS/400 (from the licensed internal code's use): the operand is a
                // frame's word (`FrameWord`), entries are 32 bytes (cf. LPDEAR)
                let (a, ad) = (b, self.ea_of(frame));
                let v = self.u32_(ad)?;
                self.cpu.b[a.index()] = (self.ra6(real(0x1A)) + u64::from(self.cpu.frame_of_word(v).number()) * 32) & M48;
            }
            Translate::Ipde { frame } => {
                // IPDE (SC21 p.10-242..244): a pinned entry is not invalidated -- a non-zero pin
                // count (PD entry byte 4) sets CC 1 and ends the instruction, the entry left
                // alone.  Otherwise CC 0; the valid bit and the lookaside buffer are not modelled
                // (but the purge merges the lookaside buffer's change bit).
                let ad = self.ea_of(frame);
                let word = self.u32_(ad)?;
                let fr = self.cpu.frame_of_word(word);
                if self.cpu.pd_entry(fr).is_some_and(|e| self.m8(e.pin_count()) != 0) {
                    self.cpu.cc = Cc::new(1);
                    return Ok(());
                }
                self.cpu.cc = Cc::new(0);
                self.lb_merge(fr);
                // a compare address in the frame is purged from the address compare facility
                // and kept as a virtual address (SC21 p.9-43)
                self.compare_purged(fr);
                self.observer.page(&view!(self), &super::observe::PageEvent::Ipde { operand: ad });
            }
            Translate::Rpoe { entry } => {
                // RPDE (SC21 p.10-319): remove the PD entry from its hash chain; AS/400 operand
                // (from the licensed internal code's use) = the 8 bytes HWA stores (word hash
                // index, word frame)
                let ad = self.ea_of(entry);
                let hidx = self.u32_(ad)? & (self.cpu.hlic.hash_entries - 1);
                let word = self.u32_(ad + 4)?;
                let frame = self.cpu.frame_of_word(word);
                let Some(found) = self.unchain(hidx, frame)? else {
                    return prog(
                        0x18,
                        format!("RPDE: frame {frame} not on hash chain {hidx:X}"),
                    );
                };
                self.observer.page(&view!(self), &super::observe::PageEvent::Removed { frame, page: self.va6(found.page()).page() });
                self.free_form(found);
            }
            Translate::Epde { frame } => {
                // EPDE, Examine Primary Directory Entry (SC21 p.10-198..199): may the frame be
                // reused?  AS/400 operand (from the licensed internal code's use) = the frame's
                // word (`FrameWord`, as LPDEA): entry = PD + frame * 32.  A mapped
                // frame's byte 0 is 00 on the AS/400, so 'valid' = on the hash chain of the
                // virtual address at +8, the translator's own test, and the valid bit (below).
                // Then (SC21 p.10-199): a referenced frame has its reference bit reset, CC 0; an
                // unreferenced one is answered at this look -- CC 3 if the processor stored into
                // it since the IOP last filled it (the change bit, as RRCRR), else the entry
                // leaves its hash chain, +8 := the frame's own V=R address (a stand-in for S/38's
                // frame-index form: the caller hashes that address to find the frame), CC 1.
                // Pinned: CC 2.  Not valid: CC 1 for a V=R entry, else 0 -- a frame whose page-in
                // is still pending is not valid (+0x0D 00), so it is never taken.  A frame is
                // released at its first unreferenced look, not a later one: a caller that looks
                // at each frame once must find one to take.
                let ad = self.ea_of(frame);
                let word = self.u32_(ad)?;
                let fr = self.cpu.frame_of_word(word);
                let e = self.entry_of(fr, "EPDE")?;
                let fl0d = self.m8(e.status());
                let va = self.ra6(e.page());
                let vr = (va >> 32) & 0xFFFF == 0x8000;
                let mut h = 0;
                // Valid = on its hash chain AND the valid bit, +0x0D 0x80.  SC21-9037-03
                // p.10-200 (EPDE's operation diagram): an entry that is not valid (bit 40), not
                // pinned and not V=R gets CC 0 -- it is never removed.  The AS/400 valid bit is
                // +0x0D 0x80 (with SC21 p.10-237: HWA CC 1 on valid off), the position as the
                // licensed internal code uses it (OPDESI 80 makes a page valid); S/38 bit 40 =
                // this bit is not documented.  Needed: the pager allocates a frame for a page-in, puts the
                // entry on its chain with +0x0D 00 and the disk address at +0x15, and may issue
                // the read much later; a chain-only test lets EPDE drop that frame meanwhile, the
                // frame goes to another page, and the late read lands on that page.
                let valid = !vr && {
                    let (h_, found) = self.cpu.vat_lookup(VirtualAddress::new(va).page().address())?;
                    h = h_;
                    found == Some(e)
                } && fl0d & 0x80 != 0;
                // pinned (SC21 p.10-199..200): a non-zero pin count, PD entry byte 4 (HWA's
                // 08/0C), or 'pinned by storage management' -- the entry's status bits 75-79,
                // on this 32-byte entry byte 0's low five bits, which the pager sets for a
                // page-out until its write ends (inferred from the licensed internal code's
                // use).  Without it a frame whose page-out task waits for the write is valid
                // and unreferenced, and EPDE gives it away under the write.
                let pincnt = self.m8(e.pin_count()) != 0 || self.m8(e.address()) & 0x1F != 0;
                let why: &str;
                self.cpu.cc = Cc::new(if pincnt {
                    why = "pinned";
                    2
                } else if !valid {
                    if vr && fl0d & 0x80 != 0 && self.cpu.epde_frees_valid_vr {
                        // OS/400 V1: a V=R frame its licensed internal code marked valid (the
                        // pager's I/O frames, whose valid bit it never resets itself) is dropped
                        // as a valid unreferenced page is: the free form, its status cleared.
                        // The pager then takes the entry's +8, six bytes, for the frame's
                        // address.  The rest is the clean drop's: should the entry stand on
                        // the hash chain of its address it leaves the chain first (whether V1
                        // chains these entries is not known; cleared in place, its link would
                        // cut off the entries behind it), a change the lookaside buffer holds
                        // for the frame is forgotten (there is no page to write out, and merged
                        // later it would land in the address's last byte), and the observer is
                        // told.  The reference and change bits are not tested: the frame holds
                        // no page.
                        why = "V=R, valid (V1): the free form, status cleared";
                        let before: [u8; 32] = self.cpu.mem.bytes[e.address().index()..e.next().index() + 3].try_into().unwrap();
                        let (h_, found) = self.cpu.vat_lookup(VirtualAddress::new(va).page().address())?;
                        if found == Some(e) {
                            self.unchain(h_, fr)?;
                        }
                        self.free_form(e);
                        self.cpu.lbchg.remove(fr);
                        self.observer.page(&view!(self), &super::observe::PageEvent::Dropped { frame: fr, page: VirtualAddress::new(va & M48).page(), entry: &before });
                        1
                    } else if vr {
                        why = "V=R";
                        1
                    } else {
                        why = "not valid (off its hash chain, or +0D 80 off)";
                        0
                    }
                } else if self.take_ref(fr) {
                    // SC21 p.10-199: referenced -> reference bit reset, CC 0
                    why = "referenced: reference bit reset";
                    0
                } else {
                    // EPDE purges the lookaside buffer copy too (SC21 p.8-7, p.8-10: EPDE is
                    // one of the purges) and its change test is bit 42 (+0x0D 0x20, SC21
                    // p.10-199) as well as this model's byte 0 bit 0x20.  Without it a store during
                    // a page-out (byte 0 0x20 then reset by the pager at the write's end, the LB
                    // copy not yet merged) leaves the frame clean to EPDE.
                    let lbc = {
                        self.lb_merge(fr);
                        self.m8(e.status()) & 0x20 != 0
                    };
                    if self.changed(fr) || lbc {
                        why = "unreferenced, changed: to be written out first";
                        3
                    } else {
                        why = "unreferenced, clean: dropped (off its hash chain, +8 := V=R)";
                        // for the observer: the whole entry as EPDE found it
                        let before: [u8; 32] = self.cpu.mem.bytes[e.address().index()..e.next().index() + 3].try_into().unwrap();
                        // unchain (as RPDE), then the frame-index stand-in
                        self.unchain(h, fr)?;
                        self.free_form(e);
                        self.cpu.lbchg.remove(fr);
                        self.observer.page(&view!(self), &super::observe::PageEvent::Dropped { frame: fr, page: VirtualAddress::new(va & M48).page(), entry: &before });
                        1
                    }
                });
                self.observer.page(&view!(self), &super::observe::PageEvent::Examined { frame: fr, page: VirtualAddress::new(va & M48).page(), cc: self.cpu.cc, why });
            }
            Translate::Rrcrr { frame } => {
                // RRCRR (SC21 p.10-310): CC = reference bit * 2 + change bit of the PD entry,
                // the reference bit then reset.  AS/400 operand (from the licensed internal code's
                // use) = the frame WORD (as EPDE/IPDE; changed pages are written out).  Model: the
                // change bit = the frame was stored into by the
                // processor since the IOP last filled it whole; the reference bit (`refb`) is
                // EPDE's alone to read and reset.
                let ad = self.ea_of(frame);
                let word = self.u32_(ad)?;
                let fr = self.cpu.frame_of_word(word);
                let e = self.entry_of(fr, "RRCRR")?;
                self.lb_merge(fr);
                // SC21 p.10-310: CC = reference bit * 2 + change bit, the reference bit reset.
                // Here the CC is the change bit alone (the AS/400's callers test it as the
                // change bit; the full form would misreport a referenced clean frame).
                self.cpu.cc = Cc::new({
                    // the change bit as EPDE tests it: this model's byte 0 bit 0x20 OR bit 42
                    // (+0x0D 0x20), the lookaside copy just merged into it (SC21 p.10-310).
                    // A frame stored into while it is being written ends with byte 0
                    // 0x20 reset by the pager and +0x0D 0x20 set by the merge; a
                    // byte-0-only CC calls it clean and the frame goes back unwritten.
                    if self.changed(fr) || self.m8(e.status()) & 0x20 != 0 { 1 } else { 0 }
                });
            }
            Translate::InsertFrame { w, anchor } => {
                // Not in S/38 Fig.B-2; read as: MOVE the frame W(r1) into a circular doubly
                // linked FRAME LIST threaded through the PD entries (+0x19 previous, +0x1D next:
                // 3-byte frame words, `FrameWord`), just before the anchor frame named by the low 3 bytes of
                // the word at op2 -- unlinked first from the list it is on (needed: without
                // it the replacement walk cycles for ever).  An AS/400 addition; its semantics
                // from the licensed internal code's use.  CC unchanged.
                let (a, ad) = (w, self.ea_of(anchor));
                let f = self.w(a) & 0xFF_FFFF;
                let anc = self.u32_(ad)? & 0xFF_FFFF;
                let fe = self.entry_of(self.cpu.frame_of_word(f), "frame list")?;
                let ae = self.entry_of(self.cpu.frame_of_word(anc), "frame list")?;
                let (fp, fnx) = (self.cpu.mem.u24(fe.previous()), self.cpu.mem.u24(fe.next()));
                if fnx != f && fnx != 0 && fp != 0 {
                    let (pe, ne) = (self.entry_of(self.cpu.frame_of_word(fp), "frame list")?, self.entry_of(self.cpu.frame_of_word(fnx), "frame list")?);
                    self.put_noted(pe.next(), &(fnx as u32).to_be_bytes()[1..]);
                    self.put_noted(ne.previous(), &(fp as u32).to_be_bytes()[1..]);
                }
                let prev = self.cpu.mem.u24(ae.previous());
                let pe = self.entry_of(self.cpu.frame_of_word(prev), "frame list")?;
                for (at, v) in [(fe.next(), anc), (fe.previous(), prev), (pe.next(), f), (ae.previous(), f)] {
                    self.put_noted(at, &(v as u32).to_be_bytes()[1..]);
                }
            }
            Translate::Form83a { op } => {
                // Not in S/38 Fig.B-2 (e0-e5 and e9 STSOP there).  An AS/400 form (its semantics
                // from the licensed internal code's use): exception 4C for an 8-byte aligned
                // operand (18 otherwise); the licensed internal code's 4C handler does the work.
                // The mark at real 0x1B4 (bit 0x4000: eA ran in software) is that handler's,
                // not the processor's: storage management's initialization issues one eA and
                // reads the mark to choose how it numbers temporary segments.
                let ad = self.ea_of(op);
                if ad.bits() & 7 != 0 {
                    return prog(0x18, "83 eA operand not 8-byte aligned".into());
                }
                return prog(0x4C, "83 eA: the exception handler performs it".into());
            }
            Translate::Npdesi { entry, mask: imm } | Translate::Opdesi { entry, bits: imm } => {
                // 7A NPDESI / 7B OPDESI, AND / OR PD entry status immediate (an AS/400 addition;
                // its semantics from the licensed internal code's use: the immediate is
                // instruction byte 1, the operand base+displacement; CC unchanged).  The operand
                // names the entry as LPDEA/EPDE/RRCRR do: by the frame's word (`FrameWord`),
                // entry = PD + frame * 32.  The status byte is the entry's +0x0D,
                // the low byte of the page-aligned VA field = the S/38 PD entry's byte 5 (valid
                // 80, reference 40, change 20, I/O 18; SC21-9037 p.8-6..8-7).  NPDESI DF resets
                // the change bit, OPDESI 80 sets the valid bit, OPDESI 40 the reference bit.  The
                // lookaside buffer's copy is purged first (its change bit merged, SC21 p.8-10), so
                // the operation acts on the current status.
                let or = matches!(insn, Translate::Opdesi { .. });
                let ad = self.ea_of(entry);
                let word = self.u32_(ad)?;
                let fr = self.cpu.frame_of_word(word);
                let e = self.entry_of(fr, if or { "OPDESI" } else { "NPDESI" })?;
                self.lb_merge(fr);
                let old = self.m8(e.status());
                let v = if !or { old & imm.value() } else { old | imm.value() };
                if v != old {
                    self.put_noted(e.status(), &[v]);
                }
            }
            // S/38 Fig.B-2: 0 ETD 1 DTD 2 RMCM 3 RACM 4 TI 5 RAHR 6 RCB
            Translate::RealAddress { r } => {
                // An AS/400 addition (LPRAR); its semantics from the licensed internal code's
                // use: the frame word of a real address, for the instructions that name a frame
                // by its word (LPDEA, EPDE, ...).  B(a) V=R: W(a) <- its real address shifted
                // right by the frame-word shift (the real address itself up to 16 MB).  B(a) not
                // V=R: W(a) already holds a real address and B(a)'s high bytes are left over
                // from earlier use; B(a) <- V=R | that address shifted -- the same word, so the
                // caller's word is the same either way (translating B(a) as a virtual address
                // would fault).  The caller measured on this path loads the real address into
                // W(a), stores the word and names the frame by it with LPDEA: it uses the word,
                // not B(a) as an address.  A frame word names a frame: the bits the shift drops
                // lie within it.  No storage reference, no bounds check (an exclusive end
                // address past main store converts too).
                let a = r;
                let va = self.cpu.b[a.index()];
                let k = self.cpu.frame_word_shift();
                if self.is_vr(VirtualAddress::new(va)) {
                    self.set_w(a, (va & M32) >> k);
                } else {
                    self.cpu.b[a.index()] = VR | ((va & M32) >> k);
                }
            }
            Translate::PagePresent { b } => {
                // Not in S/38 Fig.B-2 (an AS/400 addition; its semantics from the licensed internal
                // code's use): the state of the page B(a) addresses.  CC 0 in main storage, CC 2
                // in main storage and pinned (a non-zero pin count, PD entry byte 4, as EPDE
                // answers a pinned frame), CC 3 not in main storage; V=R is CC 0.
                let va = self.cpu.va(b);
                self.cpu.cc = Cc::new(if self.is_vr(va) {
                    0
                } else {
                    match self.cpu.vat_lookup(va)?.1 {
                        Some(e) if self.m8(e.pin_count()) != 0 => 2,
                        Some(_) => 0,
                        None => 3,
                    }
                });
            }
            Translate::Hwa { result, address, imm } => self.hwa(imm, result, address)?,
            Translate::Sacm { op, kind } => {
                // SACM (SC21-9037 p.10-346): the 8-byte first operand, fullword aligned (else a
                // specification exception, suppressed), holds the character in byte 0 and the
                // compare address in bytes 2-7; the immediate's bits 12-15 the compare type.
                // No console holds the facility: the mode is set, CC 0.
                let ad = self.ea_of(op);
                if ad.bits() & 3 != 0 {
                    return prog(0x18, format!("specification (SACM operand {ad:012X} not fullword aligned)"));
                }
                let b = self.rd(ad, 8)?;
                let va = VirtualAddress::new(u64::from_be_bytes([0, 0, b[2], b[3], b[4], b[5], b[6], b[7]]));
                self.set_address_compare(va, CompareOn::of(kind.value() & 0x0F, b[0]));
                self.cpu.cc = Cc::new(0);
            }
            Translate::Racm => {
                // RACM (SC21-9037 p.10-320): the address compare mode reset, CC 0 (also when none
                // was set)
                self.reset_address_compare();
                self.cpu.cc = Cc::new(0);
            }
        }
        Ok(())
    }

    fn hwa(&mut self, imm: Imm8, op1: Storage, op2: Storage) -> R<()> {
        // HWA (SC21 p.10-237): op2 = a 6-byte address; V=R -> CC 3.  AS/400 result (from the
        // licensed internal code's use): word hash index at op1, the frame's word (storage.rs
        // `FrameWord`, the form the system declares) at op1+4 when found (CC 0) else CC 2.  The
        // real addresses below (the I/O form's, word 2's) are real addresses under either form:
        // they name a byte for an I/O processor, not a frame for the page directory.  An
        // I/O-address request gives instead the REAL address of the byte in the first word,
        // for use as a DMA address, and leaves op1+4 alone; on a V=R page it still stores the
        // real address.  Which immediate asks for the I/O form is the system's to declare
        // (storage.rs `HwaIo`): `i & 0x81 == 0x81` for V2 and V3, bit 0x80 whatever the other
        // bits for V1.  0x20 alone is not it (that form needs word 1 = the frame).
        let (i, a1, a2) = (imm.value(), self.ea_of(op1), self.ea_of(op2));
        let va = self.a6(a2)?;
        // OS/400 V1 asks for the I/O form with bit 0x80, whatever the other bits (`HwaIo`)
        let io = match self.cpu.hwa_io {
            HwaIo::Bit80 => i & 0x80 != 0,
            HwaIo::Bits81 => i & 0x81 == 0x81,
        };
        if self.is_vr(VirtualAddress::new(va)) {
            self.cpu.cc = Cc::new(3);
            if io {
                self.w32(a1, va & M32)?;
            }
            return Ok(());
        }
        let (h, entry) = self.cpu.vat_lookup(VirtualAddress::new(va))?;
        self.w32(a1, h)?;
        match entry {
            None => {
                self.cpu.cc = Cc::new(2);
                self.observer.page(&view!(self), &super::observe::PageEvent::Hwa { result: a1, page: VirtualAddress::new(va), cc: Cc::new(2), frame_word: None });
            }
            Some(e) if self.m8(e.status()) & 0x80 == 0 => {
                // SC21 p.10-237: with the PD entry's valid bit off, HWA sets CC 1, ignores
                // the immediate and stores the PD entry identifier in the result (here word 2, the
                // frame, as at CC 0): no pin, no I/O form, no third word.  The caller can then
                // mark the entry valid (OPDESI 80) instead of zeroing the page through its VA.
                self.w32(a1 + 4, self.cpu.word_of_frame(e.frame()))?;
                self.cpu.cc = Cc::new(1);
                self.observer.page(&view!(self), &super::observe::PageEvent::Hwa { result: a1, page: VirtualAddress::new(va), cc: Cc::new(1), frame_word: None });
                return Ok(());
            }
            Some(e) => {
                let idx = u64::from(e.frame().base());
                if io {
                    self.w32(a1, (idx & !0x1FF) | (va & 0x1FF))?;
                } else {
                    self.w32(a1 + 4, self.cpu.word_of_frame(e.frame()))?;
                    // Word 2 = the byte's real address too (never a `FrameWord`): a caller may
                    // take the I/O list's frame from word 2 while it marks the PDE from word 1;
                    // left stale, a page-out would move one frame and leave another's I/O bit
                    // set for ever.
                    // Only with immediate bit 0x01: a result area without that bit may be only
                    // 8 bytes long, and a third word would overwrite what follows it.
                    // V1 drops bit 0x01 here as in its I/O forms: V1R1's pager (#SVE8PPR) issues
                    // HWA 32 and copies word 2 (+8) into the page I/O descriptor's address, where V2
                    // and V3 issue 33.  Left stale, a page-out writes the last HWA's frame (V1R1
                    // wrote another page over #RMCMBTC's code at the first IPL).
                    let third = match self.cpu.hwa_io {
                        HwaIo::Bits81 => i & 0x01 != 0,
                        HwaIo::Bit80 => i & 0x32 == 0x32,
                    };
                    if third {
                        // word 2 = the REAL ADDRESS OF THE BYTE (frame | offset in the page), so
                        // a DMA descriptor built from it names the byte, not the page start.  For
                        // a page-aligned VA the two readings agree.
                        self.w32(a1 + 8, (idx & !0x1FF) | (va & 0x1FF))?;
                        self.observer.page(&view!(self), &super::observe::PageEvent::Hwa { result: a1, page: VirtualAddress::new(va), cc: Cc::new(0), frame_word: Some((idx & !0x1FF) | (va & 0x1FF)) });
                    }
                }
                // The pin count (SC21 p.10-237: immediate bits 12-13 = 00 unchanged, 10
                // increment, 11 decrement; overflow or underflow is a machine check).  Where the
                // AS/400 keeps it: PD entry BYTE 4 (S/38: byte 8 of a 16-byte entry), the position
                // from the licensed internal code's use (the pager zeroes it when it assigns a
                // frame).
                if i & 0x08 != 0 {
                    let at = e.pin_count();
                    let n = self.m8(at);
                    let m = if i & 0x04 == 0 { n.checked_add(1) } else { n.checked_sub(1) };
                    if m.is_none() {
                        // an unbalanced pin count is said in the operator log, whatever follows
                        let w = self.where_(self.ipc);
                        self.operator_notes.push(format!(
                            "UNBALANCED PIN: HWA {} of frame {:06X} (VA {va:012X}) at a pin count of {n}, by {w} in task {:06X} (step {}){}",
                            if i & 0x04 == 0 { "pin" } else { "unpin" },
                            idx & !0x1FF,
                            self.cpu.cur.map_or(0, u64::from),
                            self.cpu.steps,
                            "; SC21 p.10-237: a machine check"
                        ));
                    }
                    let Some(m) = m else {
                        return Err(Fault::Halt(super::Halt::Check(format!(
                            "HWA pin count {} of frame {:06X} (VA {va:012X}): {n} (SC21 p.10-237: machine check)",
                            if i & 0x04 == 0 { "overflow" } else { "underflow" },
                            idx & !0x1FF
                        ))));
                    };
                    self.put_noted(at, &[m]);
                    self.observer.page(&view!(self), &super::observe::PageEvent::Pinned { frame: e.frame(), page: VirtualAddress::new(va & M48), before: n, after: m, by: "HWA" });
                }
                self.cpu.cc = Cc::new(0);
            }
        }
        Ok(())
    }

    /// Frame `fr`'s page directory entry for the instruction `who`, which fetches it: a frame
    /// with no entry in main store is the addressing exception (SC21-9037-03 p.6-15).
    pub(crate) fn entry_of(&self, fr: Frame, who: &str) -> R<PdEntry> {
        match self.cpu.pd_entry(fr) {
            Some(e) => Ok(e),
            None => prog(ADDRESSING, format!("addressing: {who}: frame {fr} has no directory entry in main store")),
        }
    }

    /// Frame `fr` taken off hash chain `h` (RPDE, EPDE's CC 1): its entry, or `None` when the
    /// chain does not name it.  The link that named it takes the entry's own link.
    fn unchain(&mut self, h: u64, fr: Frame) -> R<Option<PdEntry>> {
        let he = self.cpu.hlic.hash_entry(h) + 1;
        let mut from: RealAddress = he;
        let mut cur = self.cpu.mem.u24(he);
        while cur != 0 {
            let e = self.entry_of(self.cpu.frame_of_word(cur), "hash chain")?;
            if e.frame() == fr {
                let next: [u8; 3] = self.cpu.mem.bytes[e.link().index()..e.link().index() + 3].try_into().unwrap();
                self.put_noted(from, &next);
                return Ok(Some(e));
            }
            from = e.link();
            cur = self.cpu.mem.u24(from);
        }
        Ok(None)
    }

    /// An entry off its chain takes the free form: SC21 p.10-319 rewrites the removed entry's
    /// SID/PID (00 0001, the PD index); here, as the stand-in for that frame-index form, the
    /// chain link is cleared and +8 := the frame's own V=R address (the caller hashes that
    /// address to find the frame).  Needed: left with its virtual address, an entry off its
    /// chain is "not valid, not V=R" to EPDE (CC 0) for ever, and the frame is never reused.
    fn free_form(&mut self, e: PdEntry) {
        self.put_noted(e.link(), &[0, 0, 0]);
        self.put_noted(e.page(), &(VR | u64::from(e.frame().base())).to_be_bytes()[2..]);
    }

    /// The frame leaves the lookaside buffer (RRCRR, IPDE): a change recorded there since the
    /// last merge is ORed into its PD entry's +0x0D bit 0x20 (SC21 p.10-310: the copy's change
    /// bit goes into bit 42 of the PD entry; the byte taken from the S/38 layout, VA bits
    /// 40-47 = valid/reference/change/I-O).
    pub(crate) fn lb_merge(&mut self, fr: Frame) {
        if !self.cpu.lbchg.remove(fr) {
            return;
        }
        if let Some(e) = self.cpu.pd_entry(fr) {
            let v = self.m8(e.status());
            if v & 0x20 == 0 {
                self.put_noted(e.status(), &[v | 0x20]);
            }
        }
    }

    /// Frame `fr`'s reference bit, reset as it is read (EPDE).
    pub(crate) fn take_ref(&mut self, fr: Frame) -> bool {
        self.cpu.refb.remove(fr)
    }

    /// The change bit of frame `fr`: stored into by the processor since the IOP last filled it
    /// whole -- the entry's byte 0 0x20 once a directory exists, else the processor's own bit.
    #[inline]
    pub(crate) fn changed(&self, fr: Frame) -> bool {
        match self.cpu.pd_entry(fr) {
            Some(e) => self.m8(e.address()) & 0x20 != 0,
            None => self.cpu.chg.contains(fr),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::NoBus;
    use super::*;

    const PD: u64 = 0x10000;
    const OPW: u64 = 0x8000; // the operand word: a frame's real address

    /// A 1 MB store with its PD at real 0x10000 (pointer at 0x1A) and B0 = V=R 0.
    fn sys(frame: u64) -> SysImpi<NoBus> {
        let mut m = vec![0u8; 1 << 20];
        m[0x1A..0x20].copy_from_slice(&PD.to_be_bytes()[2..]);
        m[OPW as usize..OPW as usize + 4].copy_from_slice(&(frame as u32).to_be_bytes());
        let mut c = SysImpi::from_image(m, crate::system::test_hlic(0x9000, 0x100, 0xA000), NoBus);
        c.cpu.b[0] = VR;
        c
    }

    #[test]
    fn npdesi_and_opdesi_act_on_the_entry_status_byte() {
        let fr = 0x2Au64;
        let mut c = sys(fr << 9);
        let at = (PD + 32 * fr + 0x0D) as usize;
        c.cpu.mem.bytes[at] = 0x38;
        c.cpu.cc = Cc::new(2);
        // OPDESI 000(B0),80 with B0 = V=R | the operand word
        c.cpu.b[0] = VR | OPW;
        c.execute(0x7B, &[0x7B, 0x80, 0x00, 0x00]).unwrap();
        assert_eq!(c.cpu.mem.bytes[at], 0xB8, "OPDESI ..,80 sets valid");
        c.execute(0x7A, &[0x7A, 0xDF, 0x00, 0x00]).unwrap();
        assert_eq!(c.cpu.mem.bytes[at], 0x98, "NPDESI ..,DF resets change");
        assert_eq!(c.cpu.cc.bits(), 2, "CC unchanged");
        // only +0x0D of that entry moved
        assert_eq!(c.cpu.mem.bytes[at - 0x0D], 0);
        assert_eq!(c.cpu.mem.bytes[at + 32], 0);
    }

    /// A store of `mb` MB with its PD at real 0x10000, frame words shifted by `shift`, B0 = V=R 0.
    fn wide(mb: usize, shift: u32) -> SysImpi<NoBus> {
        let mut m = vec![0u8; mb << 20];
        m[0x1A..0x20].copy_from_slice(&PD.to_be_bytes()[2..]);
        let hlic = crate::system::HlicLayout { frame_word_shift: shift, ..crate::system::test_hlic(0x9000, 0x100, 0xA000) };
        let mut c = SysImpi::from_image(m, hlic, NoBus);
        c.cpu.b[0] = VR;
        c
    }

    /// The frame word that names real `r` at a shift of 1.
    fn word1(r: u64) -> u32 {
        (r >> 1) as u32
    }

    /// OS/400 V1's frame word (frame x 32) takes no main-store shift: a B10 above 16 MB gets a
    /// hand-over shift like any CISC machine, and V1's forms, declared at the IPL, set it aside.
    #[test]
    fn os400_v1_frame_words_take_no_main_store_shift() {
        let reg = crate::decode::types::Reg::new;
        let mut c = wide(24, 1);
        c.cpu.declare_v1();
        assert_eq!(c.cpu.frame_word_shift(), 0);
        let f = crate::address::Frame::new(0xA000); // at 20 MB
        assert_eq!(c.cpu.word_of_frame(f), 0xA000 * 32);
        assert_eq!(c.cpu.frame_of_word(0xA000 * 32), f);
        // LPRAR and CNPDEI as on main: the real address, and a page of 512
        c.cpu.b[7] = VR | 0x140_0000;
        c.execute(0x0D, &[0x0D, 0x7C]).unwrap();
        assert_eq!(c.w(reg(7)), 0x140_0000);
        c.execute(0x51, &[0x51, 0x7F, 0x00, 0x01]).unwrap();
        assert_eq!(c.w(reg(7)), 0x140_0200);
    }

    #[test]
    fn frame_words_are_in_the_unit_the_hand_over_sets() {
        let reg = crate::decode::types::Reg::new;
        // a 16 MB store with the unit forced to 1: the shift is the hand-over's, not the size's
        for (mb, shift) in [(16, 1), (24, 1)] {
            let mut c = wide(mb, shift);
            assert_eq!(c.cpu.frame_word_shift(), shift);
            c.cpu.mem.bytes[OPW as usize..OPW as usize + 4].copy_from_slice(&0x0040_0000u32.to_be_bytes()); // frame 0x4000's word
            // LPRAR 7: B7 = V=R 0x800000 (8 MB) -> W7 = 0x400000
            c.cpu.b[7] = VR | 0x80_0000;
            c.execute(0x0D, &[0x0D, 0x7C]).unwrap();
            assert_eq!(c.w(reg(7)), 0x40_0000, "{mb} MB");
            // CNPDEI W7,1: one page is 0x100 in this unit
            c.execute(0x51, &[0x51, 0x7F, 0x00, 0x01]).unwrap();
            assert_eq!(c.w(reg(7)), 0x40_0100);
            // LPDEA B6,0(B0) on the word 0x400000: frame 0x4000's entry
            c.cpu.b[0] = VR | OPW;
            c.execute(0x83, &[0x83, 0x61, 0x00, 0x00]).unwrap();
            assert_eq!(c.cpu.b[6], PD + 0x4000 * 32);
            // 83 e8 B5,0(B0): the frame word back to its real address
            c.execute(0x83, &[0x83, 0x58, 0x00, 0x00]).unwrap();
            assert_eq!(c.cpu.b[5], VR | 0x80_0000);
            // LPDEAR B4,W7 on the word of the next frame
            c.execute(0x25, &[0x25, 0x47]).unwrap();
            assert_eq!(c.cpu.b[4], PD + 0x4001 * 32);
            // LPRAR with B7 not V=R (W7 loaded with a real address, B7's high bytes left
            // over): B7 = V=R | the same word, and LPDEA through the stored word names the frame
            c.cpu.b[7] = 0x0012_0080_0400;
            c.execute(0x0D, &[0x0D, 0x7C]).unwrap();
            assert_eq!(c.cpu.b[7], VR | 0x40_0200, "{mb} MB: the word, as on the V=R path");
            c.execute(0x91, &[0x91, 0x79, 0x00, 0x00]).unwrap(); // STW W7,0(B0)
            c.execute(0x83, &[0x83, 0x61, 0x00, 0x00]).unwrap(); // LPDEA B6,0(B0)
            assert_eq!(c.cpu.b[6], PD + 0x4002 * 32, "the frame at real 0x800400");
            assert_eq!(c.cpu.word_of_frame(crate::address::Frame::new(0x4000)), 0x40_0000);
        }
        // no unit: the word is the real address, as on the System/38
        let mut c = wide(16, 0);
        c.cpu.b[7] = VR | 0x80_0000;
        c.execute(0x0D, &[0x0D, 0x7C]).unwrap();
        assert_eq!(c.w(reg(7)), 0x80_0000);
    }

    /// Frames above 16 MB at a shift of 1, through every site that reads or writes a frame
    /// word: the hash walk, HWA's word 2 (CC 0 and CC 1) and its byte address, RPDE's unchain,
    /// the frame list, and the instructions that name an entry by its word.
    #[test]
    fn frame_words_name_frames_above_16_mb_at_every_site() {
        let (f, g) = (0x1400000u64, 0x1400200u64); // frames 0xA000 and 0xA001, at 20 MB
        let (pf, pg) = (PD + 32 * (f >> 9), PD + 32 * (g >> 9));
        let mut c = wide(24, 1);
        // two pages on one hash chain: the entry names F, F's link names G
        let page_f = 0x0052_0B00_7800u64;
        let h = c.cpu.ht_hash(VirtualAddress::new(page_f));
        let page_g = (1..).map(|k| page_f + (k << 9)).find(|&p| c.cpu.ht_hash(VirtualAddress::new(p)) == h).unwrap();
        let he = c.cpu.hlic.hash_entry(h).index();
        c.cpu.mem.bytes[he + 1..he + 4].copy_from_slice(&word1(f).to_be_bytes()[1..]);
        for (e, page, link) in [(pf, page_f, word1(g)), (pg, page_g, 0)] {
            let e = e as usize;
            c.cpu.mem.bytes[e + 8..e + 14].copy_from_slice(&page.to_be_bytes()[2..]);
            c.cpu.mem.bytes[e + 0x0D] |= 0x80; // valid
            c.cpu.mem.bytes[e + 5..e + 8].copy_from_slice(&link.to_be_bytes()[1..]);
        }
        // the translator's walk: F from the hash entry, G through F's link
        let walk = |c: &SysImpi<NoBus>, page: u64| c.cpu.vat_lookup(VirtualAddress::new(page)).unwrap().1.map(|e| u64::from(e.frame().base()));
        assert_eq!((walk(&c, page_f), walk(&c, page_g)), (Some(f), Some(g)));
        // HWA at CC 0, immediate 01: word 2 the frame word, word 3 the byte's real address
        c.cpu.b[0] = VR | OPW;
        let at = OPW as usize;
        c.cpu.mem.bytes[at + 0x10..at + 0x16].copy_from_slice(&(page_f + 0x24).to_be_bytes()[2..]);
        c.execute(0xD8, &[0xD8, 0x01, 0x00, 0x00, 0x00, 0x10]).unwrap();
        assert_eq!(c.cpu.cc.bits(), 0);
        assert_eq!(c.cpu.mem.u32(real(OPW + 4)), word1(f), "word 2: F's frame word");
        assert_eq!(u64::from(c.cpu.mem.u32(real(OPW + 8))), f + 0x24, "word 3: the byte's real address");
        // HWA's I/O form: the byte's real address in word 1
        c.execute(0xD8, &[0xD8, 0x81, 0x00, 0x00, 0x00, 0x10]).unwrap();
        assert_eq!(u64::from(c.cpu.mem.u32(real(OPW))), f + 0x24, "the I/O form's real address");
        // HWA at CC 1 (F not valid): word 2 still F's frame word
        c.cpu.mem.bytes[pf as usize + 0x0D] &= !0x80;
        c.cpu.mem.bytes[at + 4..at + 8].fill(0);
        c.execute(0xD8, &[0xD8, 0x00, 0x00, 0x00, 0x00, 0x10]).unwrap();
        assert_eq!((c.cpu.cc.bits(), c.cpu.mem.u32(real(OPW + 4))), (1, word1(f)));
        c.cpu.mem.bytes[pf as usize + 0x0D] |= 0x80;
        // NPDESI / OPDESI on F's word, RRCRR's change bit, IPDE, EPDE
        c.cpu.mem.bytes[at..at + 4].copy_from_slice(&word1(f).to_be_bytes());
        c.execute(0x7B, &[0x7B, 0x20, 0x00, 0x00]).unwrap(); // OPDESI 20: changed
        assert_eq!(c.cpu.mem.bytes[pf as usize + 0x0D], 0xA0);
        c.execute(0x83, &[0x83, 0x00, 0x00, 0x00]).unwrap(); // RRCRR
        assert_eq!(c.cpu.cc.bits() & 1, 1, "RRCRR reads F's change bit");
        c.execute(0x7A, &[0x7A, 0xDF, 0x00, 0x00]).unwrap(); // NPDESI DF
        assert_eq!(c.cpu.mem.bytes[pf as usize + 0x0D], 0x80);
        c.execute(0x83, &[0x83, 0x05, 0x00, 0x00]).unwrap(); // IPDE
        c.cpu.mem.bytes[pf as usize + 4] = 1; // pinned
        c.execute(0x83, &[0x83, 0x03, 0x00, 0x00]).unwrap(); // EPDE
        assert_eq!(c.cpu.cc.bits(), 2, "EPDE answers F's entry: pinned");
        c.cpu.mem.bytes[pf as usize + 4] = 0;
        // the frame list: F alone on it, then G moved in before the anchor F
        let (lf, lg) = (pf as usize, pg as usize);
        c.cpu.mem.bytes[lf + 0x19..lf + 0x1C].copy_from_slice(&word1(f).to_be_bytes()[1..]);
        c.cpu.mem.bytes[lf + 0x1D..lf + 0x20].copy_from_slice(&word1(f).to_be_bytes()[1..]);
        c.set_w(crate::decode::types::Reg::new(2), u64::from(word1(g)));
        c.cpu.mem.bytes[at..at + 4].copy_from_slice(&word1(f).to_be_bytes());
        c.execute(0x83, &[0x83, 0x26, 0x00, 0x00]).unwrap();
        let link = |c: &SysImpi<NoBus>, at: usize| c.cpu.mem.u24(real(at as u64)) as u32;
        assert_eq!((link(&c, lg + 0x19), link(&c, lg + 0x1D)), (word1(f), word1(f)), "G: previous and next F");
        assert_eq!((link(&c, lf + 0x19), link(&c, lf + 0x1D)), (word1(g), word1(g)), "F: previous and next G");
        // RPDE of G (the 8 bytes HWA stores: hash index, frame word): F's link is cleared
        c.cpu.mem.bytes[at..at + 4].copy_from_slice(&(h as u32).to_be_bytes());
        c.cpu.mem.bytes[at + 4..at + 8].copy_from_slice(&word1(g).to_be_bytes());
        c.execute(0x83, &[0x83, 0x04, 0x00, 0x00]).unwrap();
        assert_eq!(c.cpu.mem.u24(real(pf + 5)), 0, "G off the chain");
        assert_eq!(walk(&c, page_g), None);
    }

    /// A frame on page `page`'s hash chain with +0x0D = `b0d` (EPDE's operand word = the frame).
    fn chained(b0d: u8) -> (SysImpi<NoBus>, u64, u64) {
        let (fr, page) = (0x2Au64, 0x0052_0B00_7800u64);
        let mut c = sys(fr << 9);
        c.cpu.b[0] = VR | OPW;
        let e = (PD + 32 * fr) as usize;
        c.cpu.mem.bytes[e + 8..e + 14].copy_from_slice(&page.to_be_bytes()[2..]);
        c.cpu.mem.bytes[e + 0x0D] = b0d;
        let he = c.cpu.hlic.hash_entry(c.cpu.ht_hash(VirtualAddress::new(page))).index();
        c.cpu.mem.bytes[he + 1..he + 4].copy_from_slice(&((fr << 9) as u32).to_be_bytes()[1..]);
        (c, fr, page)
    }

    /// SC21-9037-03 p.10-200: status bits 75-79 (here byte 0 & 0x1F) = pinned by storage
    /// management, CC 2 whether the entry is valid or not; the pager's page-out mark 0x10.
    #[test]
    fn epde_answers_pinned_for_a_page_storage_management_holds() {
        let epde = |c: &mut SysImpi<NoBus>| {
            c.execute(0x83, &[0x83, 0x03, 0x00, 0x00]).unwrap();
            c.cpu.cc.bits()
        };
        for b0d in [0x80u8, 0x00] {
            let (mut c, fr, page) = chained(b0d);
            let e = (PD + 32 * fr) as usize;
            c.cpu.mem.bytes[e] = 0x10;
            assert_eq!((epde(&mut c), epde(&mut c)), (2, 2), "+0D {b0d:02X}: pinned at every look");
            assert_eq!(c.cpu.vat_lookup(VirtualAddress::new(page)).unwrap().1.map(|e| e.frame()), Some(Frame::new(fr as u32)), "still on its chain");
            c.cpu.mem.bytes[e] = 0x40; // the purge indicator alone is no pin
            assert_ne!(epde(&mut c), 2, "+0D {b0d:02X}: not pinned");
        }
    }

    /// SC21-9037-03 p.10-242..244: IPDE on an entry with a non-zero pin count sets CC 1 and
    /// leaves the entry alone; with the count zero, CC 0.
    #[test]
    fn ipde_answers_cc_1_for_a_pinned_entry() {
        let ipde = |c: &mut SysImpi<NoBus>| {
            c.execute(0x83, &[0x83, 0x05, 0x00, 0x00]).unwrap();
            c.cpu.cc.bits()
        };
        let (mut c, fr, _) = chained(0x80);
        let e = (PD + 32 * fr) as usize;
        c.cpu.mem.bytes[e + 4] = 1;
        let before = c.cpu.mem.bytes[e..e + 32].to_vec();
        assert_eq!(ipde(&mut c), 1, "pinned");
        assert_eq!(c.cpu.mem.bytes[e..e + 32], before[..], "the entry left alone");
        c.cpu.mem.bytes[e + 4] = 0;
        assert_eq!(ipde(&mut c), 0, "not pinned");
    }

    /// SC21-9037-03 p.10-200: EPDE never removes an entry that is not valid -- a
    /// page-in-pending frame (on its chain, +0x0D 00, read not yet issued) gets CC 0 at every
    /// look and stays on its chain; a valid unreferenced clean one is removed at its first look
    /// (CC 1), and a referenced one has its reference bit reset (CC 0) and goes at the next.
    #[test]
    fn epde_never_removes_an_entry_that_is_not_valid() {
        let epde = |c: &mut SysImpi<NoBus>| {
            c.execute(0x83, &[0x83, 0x03, 0x00, 0x00]).unwrap(); // EPDE 000(B0)
            c.cpu.cc.bits()
        };
        let (mut c, fr, page) = chained(0x00);
        assert_eq!((epde(&mut c), epde(&mut c), epde(&mut c)), (0, 0, 0), "not valid: CC 0 every time");
        assert_eq!(c.cpu.vat_lookup(VirtualAddress::new(page)).unwrap().1.map(|e| e.frame()), Some(Frame::new(fr as u32)), "still on its chain");
        let (mut c, fr, page) = chained(0x80);
        assert_eq!(epde(&mut c), 1, "valid, unreferenced, clean: removed at the first look");
        assert_eq!(c.cpu.vat_lookup(VirtualAddress::new(page)).unwrap().1, None, "off its chain");
        // referenced: the reference bit reset, CC 0; then removed
        let (mut r, rfr, rpage) = chained(0x80);
        r.cpu.refb.insert(crate::address::Frame::new(rfr as u32));
        assert_eq!((epde(&mut r), epde(&mut r)), (0, 1), "referenced: reset, then removed");
        assert_eq!(r.cpu.vat_lookup(VirtualAddress::new(rpage)).unwrap().1, None);
        let e = (PD + 32 * fr) as usize;
        assert_eq!(c.cpu.mem.u48(real(e as u64 + 8)) & M48, VR | (fr << 9), "+8 = the frame's V=R address");
    }

    /// A store through a frame's V=R address marks the page changed in its PD entry at once
    /// (bit 42, +0x0D 0x20): a V=R address has no lookaside entry to hold the change.  A page
    /// stored into through the V=R address, its change bit then reset with a plain store and
    /// the page written, is clean -- the next purge (OPDESI) and RRCRR must not find that
    /// store's change again, or the page is written for ever.
    #[test]
    fn a_v_r_store_marks_the_pd_entry_changed_and_a_reset_clears_it() {
        let (mut c, fr, _page) = chained(0x80);
        let e = PD + 32 * fr;
        let at = (e + 0x0D) as usize;
        // MVBI 000(B1),FF through the frame's V=R address
        c.cpu.b[1] = VR | (fr << 9);
        c.execute(0x9B, &[0x9B, 0xFF, 0x10, 0x00]).unwrap();
        assert_eq!(c.cpu.mem.bytes[at] & 0x20, 0x20, "the V=R store sets the entry's change bit");
        // the change bit reset: NBI 00D(B6),DF with B6 = the entry's V=R address
        c.cpu.b[6] = VR | e;
        c.execute(0x98, &[0x98, 0xDF, 0x60, 0x0D]).unwrap();
        assert_eq!(c.cpu.mem.bytes[at], 0x80);
        // OPDESI 000(B0),80 (the write's end) purges the lookaside copy: nothing to merge
        c.execute(0x7B, &[0x7B, 0x80, 0x00, 0x00]).unwrap();
        assert_eq!(c.cpu.mem.bytes[at], 0x80, "the change was reset: the page stays clean");
        // RRCRR 000(B0): unreferenced, unchanged
        c.execute(0x83, &[0x83, 0x00, 0x00, 0x00]).unwrap();
        assert_eq!(c.cpu.cc.bits(), 0, "RRCRR finds the page clean");
    }

    /// The exception code `execute` ends with.
    fn code(r: R<()>) -> u8 {
        match r {
            Err(Fault::Prog(x)) => x.code,
            other => panic!("expected a program exception, got {other:?}"),
        }
    }

    /// 83 eA is the exception handler's to perform: exception 4C for an 8-byte aligned operand,
    /// 18 otherwise, and the halfword at real 0x1B4 untouched -- the 0x4000 there is the mark the
    /// licensed internal code's own opcode-83 handler leaves when it ran eA in software, and
    /// storage management's initialization reads that mark to choose how it numbers temporary
    /// segments.
    #[test]
    fn form_83a_raises_4c_and_leaves_the_software_mark_clear() {
        let mut c = sys(0);
        assert_eq!(code(c.execute(0x83, &[0x83, 0x2A, 0x01, 0x68])), 0x4C, "aligned: 4C");
        assert_eq!(c.cpu.mem.u16(real(0x1B4)), 0, "no mark at 0x1B4");
        assert_eq!(code(c.execute(0x83, &[0x83, 0x2A, 0x01, 0x6A])), 0x18, "not 8-byte aligned: 18");
        assert_eq!(c.cpu.mem.u16(real(0x1B4)), 0, "still no mark");
    }

    /// One rule for where a frame's entry is: none without a directory (the pointer at 0x1A
    /// below 0x1000), none for a frame past main store, none for an entry that runs past main
    /// store; otherwise PD + 32 * frame.
    #[test]
    fn the_pd_entry_rule() {
        let c = sys(0);
        let frames = c.cpu.frames();
        assert_eq!(frames, 2048, "a 1 MB store");
        let last = Frame::new(frames - 1);
        assert_eq!(c.cpu.pd_entry(last).map(|e| e.address()), Some(real(PD + 32 * u64::from(frames - 1))));
        assert_eq!(c.cpu.pd_entry(Frame::new(frames)), None, "the first frame past main store");
        assert_eq!(c.cpu.pd_entry(Frame::new(u32::MAX)), None);
        let e = c.cpu.pd_entry(Frame::new(0x2A)).unwrap();
        assert_eq!((e.pin_count(), e.link(), e.page(), e.status(), e.previous(), e.next()), (real(PD + 0x540 + 4), real(PD + 0x540 + 5), real(PD + 0x540 + 8), real(PD + 0x540 + 0xD), real(PD + 0x540 + 0x19), real(PD + 0x540 + 0x1D)));
        // the directory placed so that its last 100 entries run past main store
        let mut c = sys(0);
        let pd = (1u64 << 20) - 32 * 100;
        c.cpu.mem.bytes[0x1A..0x20].copy_from_slice(&pd.to_be_bytes()[2..]);
        assert!(c.cpu.pd_entry(Frame::new(99)).is_some(), "the last entry that fits");
        assert_eq!(c.cpu.pd_entry(Frame::new(100)), None, "the first entry past main store");
        // no directory yet
        c.cpu.mem.bytes[0x1A..0x20].fill(0);
        assert_eq!(c.cpu.page_directory(), None);
        assert_eq!(c.cpu.pd_entry(Frame::new(0)), None);
    }

    /// Every instruction that fetches a frame's directory entry, given a frame past main store
    /// (the operand word 0010 0000 in a 1 MB store), ends with the addressing exception
    /// (SC21-9037-03 p.6-15), not a host panic: EPDE, RRCRR, NPDESI, OPDESI, the frame-list
    /// insert.
    #[test]
    fn a_frame_past_main_store_is_an_addressing_exception() {
        let past = 1u64 << 20;
        let mut c = sys(past);
        c.cpu.b[0] = VR | OPW;
        assert_eq!(code(c.execute(0x83, &[0x83, 0x03, 0x00, 0x00])), ADDRESSING, "EPDE");
        assert_eq!(code(c.execute(0x83, &[0x83, 0x00, 0x00, 0x00])), ADDRESSING, "RRCRR");
        assert_eq!(code(c.execute(0x7A, &[0x7A, 0xDF, 0x00, 0x00])), ADDRESSING, "NPDESI");
        assert_eq!(code(c.execute(0x7B, &[0x7B, 0x80, 0x00, 0x00])), ADDRESSING, "OPDESI");
        // 83 r6: W(r1) = the frame to move, before the anchor frame at the operand
        c.set_w(crate::decode::types::Reg::new(2), past);
        c.cpu.mem.bytes[OPW as usize..OPW as usize + 4].copy_from_slice(&0x4000u32.to_be_bytes());
        assert_eq!(code(c.execute(0x83, &[0x83, 0x26, 0x00, 0x00])), ADDRESSING, "frame list: the frame moved");
        c.set_w(crate::decode::types::Reg::new(2), 0x4000);
        c.cpu.mem.bytes[OPW as usize..OPW as usize + 4].copy_from_slice(&(past as u32).to_be_bytes());
        assert_eq!(code(c.execute(0x83, &[0x83, 0x26, 0x00, 0x00])), ADDRESSING, "frame list: the anchor");
        assert_eq!(c.cpu.mem.bytes[..0x1000].iter().filter(|&&b| b != 0).count(), 1, "nothing stored in low storage but the directory pointer");
    }

    /// A hash chain naming a frame past main store: every translation that walks it -- an
    /// operand's, HWA's, the page-state and PDE-pointer forms', RPDE's -- ends with the
    /// addressing exception (SC21-9037-03 p.6-15), not a host panic.
    #[test]
    fn a_hash_chain_naming_a_frame_past_main_store_is_an_addressing_exception() {
        let (past, page) = (1u64 << 20, 0x0052_0B00_7800u64);
        let mut c = sys(0);
        let he = c.cpu.hlic.hash_entry(c.cpu.ht_hash(VirtualAddress::new(page))).index();
        c.cpu.mem.bytes[he + 1..he + 4].copy_from_slice(&(past as u32).to_be_bytes()[1..]);
        assert_eq!(code(c.cpu.vat_lookup(VirtualAddress::new(page)).map(|_| ())), ADDRESSING, "the walk itself");
        assert_eq!(c.cpu.translate(VirtualAddress::new(page)), None, "a peek finds nothing");
        // MVBI 000(B1),FF: an operand access through the chain
        c.cpu.b[1] = page;
        assert_eq!(code(c.execute(0x9B, &[0x9B, 0xFF, 0x10, 0x00])), ADDRESSING, "an operand through the chain");
        // HWA: result at OPW, the address at DATA+8 (6 bytes), immediate 08 (pin)
        c.cpu.b[0] = VR | OPW;
        c.cpu.mem.bytes[OPW as usize + 8..OPW as usize + 14].copy_from_slice(&page.to_be_bytes()[2..]);
        assert_eq!(code(c.execute(0xD8, &[0xD8, 0x08, 0x00, 0x00, 0x00, 0x08])), ADDRESSING, "HWA's pin path");
        // 0D 1B: the page state of B1
        assert_eq!(code(c.execute(0x0D, &[0x0D, 0x1B])), ADDRESSING, "the page state");
        // 83 1B: the PDE pointer of B1 at the operand (8-byte aligned)
        assert_eq!(code(c.execute(0x83, &[0x83, 0x1B, 0x00, 0x00])), ADDRESSING, "the PDE pointer");
        // RPDE of the frame word at OPW+4 on the chain named by the hash index at OPW
        let h = c.cpu.ht_hash(VirtualAddress::new(page));
        c.cpu.mem.bytes[OPW as usize..OPW as usize + 4].copy_from_slice(&(h as u32).to_be_bytes());
        c.cpu.mem.bytes[OPW as usize + 4..OPW as usize + 8].copy_from_slice(&0x4000u32.to_be_bytes());
        assert_eq!(code(c.execute(0x83, &[0x83, 0x04, 0x00, 0x00])), ADDRESSING, "RPDE's chain walk");
    }

    /// Frame words as the system declares them (storage.rs `FrameWord`).  Frame 2A's word is
    /// its real address 5400, or its directory offset 540: declared directory offsets, the hash
    /// chain's 540 translates the page into frame 2A, LPDEAR and LPDEA of 540 load the entry's
    /// address (the directory's origin + 540), OPDESI of 540 marks that entry, HWA's result
    /// names the frame as 540 and its I/O form gives the byte's real address all the same.
    /// Read as real addresses, 540 is frame 2 and the page is not found.
    #[test]
    fn a_frame_word_is_a_real_address_or_a_directory_offset_as_declared() {
        use crate::system::FrameWord;
        let (fr, page) = (0x2Au64, 0x0052_0B00_7800u64);
        let entry = PD + 32 * fr;
        let build = |form: FrameWord| {
            let word = fr << form.shift();
            let mut c = sys(word);
            c.cpu.frame_word = form;
            c.cpu.b[0] = VR | OPW;
            let e = entry as usize;
            c.cpu.mem.bytes[e + 8..e + 14].copy_from_slice(&page.to_be_bytes()[2..]);
            c.cpu.mem.bytes[e + 0x0D] = 0x80;
            let he = c.cpu.hlic.hash_entry(c.cpu.ht_hash(VirtualAddress::new(page))).index();
            c.cpu.mem.bytes[he + 1..he + 4].copy_from_slice(&(word as u32).to_be_bytes()[1..]);
            // HWA's operand 2 at OPW+10: the page's byte 1B4
            c.cpu.mem.bytes[OPW as usize + 0x10..OPW as usize + 0x16].copy_from_slice(&(page + 0x1B4).to_be_bytes()[2..]);
            (c, word)
        };
        let word_at = |c: &SysImpi<NoBus>, at: u64| u64::from(c.cpu.mem.u32(real(at)));
        for form in [FrameWord::RealAddress, FrameWord::DirectoryOffset] {
            let (mut c, word) = build(form);
            assert_eq!(word, if form == FrameWord::RealAddress { 0x5400 } else { 0x540 });
            assert_eq!(c.cpu.translate(VirtualAddress::new(page + 0x1B4)), Some(RealAddress::new(0x55B4)), "{form:?}: the chain's word names frame 2A");
            // LPDEAR B6,W5 and LPDEA B7,000(B0)
            c.cpu.set_w(crate::decode::types::Reg::new(5), word);
            c.execute(0x25, &[0x25, 0x65]).unwrap();
            c.execute(0x83, &[0x83, 0x71, 0x00, 0x00]).unwrap();
            assert_eq!((c.cpu.b[6], c.cpu.b[7]), (entry, entry), "{form:?}: the entry's address");
            // OPDESI 000(B0),08
            c.execute(0x7B, &[0x7B, 0x08, 0x00, 0x00]).unwrap();
            assert_eq!(c.cpu.mem.bytes[entry as usize + 0x0D], 0x88, "{form:?}: the entry's status");
            // HWA 020(B0),010(B0),00: the hash index and the frame's word
            c.execute(0xD8, &[0xD8, 0x00, 0x00, 0x20, 0x00, 0x10]).unwrap();
            assert_eq!((c.cpu.cc.bits(), word_at(&c, OPW + 0x24)), (0, word), "{form:?}: HWA's frame word");
            // HWA 030(B0),010(B0),81: the I/O form, the byte's real address
            c.execute(0xD8, &[0xD8, 0x81, 0x00, 0x30, 0x00, 0x10]).unwrap();
            assert_eq!(word_at(&c, OPW + 0x30), 0x55B4, "{form:?}: the I/O form is a real address");
        }
        // the directory offset read as a real address: frame 2, another page's
        let (mut c, _) = build(FrameWord::DirectoryOffset);
        c.cpu.frame_word = FrameWord::RealAddress;
        assert_eq!(c.cpu.translate(VirtualAddress::new(page)), None);
    }

    /// HWA's I/O form as the system declares it (storage.rs `HwaIo`).  The page's byte 1B4 is
    /// in frame 2A: declared bit 0x80 alone, HWA 80 stores the byte's real address 55B4 in word
    /// 1 and leaves word 2, and for a V=R address the address's low word (CC 3); undeclared, HWA
    /// 80 stores the hash index and the frame's word, and for a V=R address nothing, while HWA 81
    /// is the I/O form either way.
    #[test]
    fn hwa_80_is_the_io_form_where_the_system_declares_it() {
        use crate::system::HwaIo;
        let hwa = |form: HwaIo, imm: u8, address: u64| {
            let (mut c, _fr, page) = chained(0x80);
            c.cpu.hwa_io = form;
            let va = if address == 0 { page + 0x1B4 } else { address };
            c.cpu.mem.bytes[OPW as usize + 0x10..OPW as usize + 0x16].copy_from_slice(&va.to_be_bytes()[2..]);
            c.cpu.mem.bytes[OPW as usize + 0x20..OPW as usize + 0x28].copy_from_slice(&[0xEE; 8]);
            // HWA 020(B0),010(B0),imm
            c.execute(0xD8, &[0xD8, imm, 0x00, 0x20, 0x00, 0x10]).unwrap();
            let h = c.cpu.ht_hash(VirtualAddress::new(page));
            (c.cpu.cc.bits(), c.cpu.mem.u32(real(OPW + 0x20)), c.cpu.mem.u32(real(OPW + 0x24)), h as u32)
        };
        let (cc, w1, w2, _) = hwa(HwaIo::Bit80, 0x80, 0);
        assert_eq!((cc, w1, w2), (0, 0x55B4, 0xEEEE_EEEE), "declared: the byte's real address, word 2 left");
        let (cc, w1, w2, h) = hwa(HwaIo::Bits81, 0x80, 0);
        assert_eq!((cc, w1, w2), (0, h, 0x5400), "undeclared: the hash index and the frame's word");
        for form in [HwaIo::Bit80, HwaIo::Bits81] {
            let (cc, w1, w2, _) = hwa(form, 0x81, 0);
            assert_eq!((cc, w1, w2), (0, 0x55B4, 0xEEEE_EEEE), "{form:?}: HWA 81 is the I/O form");
        }
        let (cc, w1, _, _) = hwa(HwaIo::Bit80, 0x80, VR | 0x4321);
        assert_eq!((cc, w1), (3, 0x4321), "declared, V=R: the real address");
        let (cc, w1, _, _) = hwa(HwaIo::Bits81, 0x80, VR | 0x4321);
        assert_eq!((cc, w1), (3, 0xEEEE_EEEE), "undeclared, V=R: nothing stored");
    }

    /// EPDE of a V=R entry whose valid bit is set.  The entry of frame 2A holds the frame's V=R
    /// address at +8 with the valid bit in the status byte, the address's last (+0D 80): the six
    /// bytes read 8000 0000 5480.  Where the system declares it the entry takes the free form,
    /// the status cleared, and +8 reads the frame's address again; undeclared the entry is left
    /// as it is.  CC 1 both ways, and a V=R entry that is not valid is left either way.
    #[test]
    fn epde_frees_a_valid_v_r_entry_where_the_system_declares_it() {
        let fr = 0x2Au64;
        let e = (PD + 32 * fr) as usize;
        let epde = |declared: bool, status: u8| {
            let mut c = sys(fr << 9);
            c.cpu.epde_frees_valid_vr = declared;
            c.cpu.b[0] = VR | OPW;
            c.cpu.mem.bytes[e + 8..e + 14].copy_from_slice(&(VR | (fr << 9) | u64::from(status)).to_be_bytes()[2..]);
            c.cpu.mem.bytes[e + 5..e + 8].copy_from_slice(&[0, 0x12, 0x00]);
            c.execute(0x83, &[0x83, 0x03, 0x00, 0x00]).unwrap(); // EPDE 000(B0)
            (c.cpu.cc.bits(), c.cpu.mem.u48(real(e as u64 + 8)) & M48, c.cpu.mem.u24(real(e as u64 + 5)))
        };
        assert_eq!(epde(true, 0x80), (1, VR | (fr << 9), 0), "declared: the free form, the status cleared");
        assert_eq!(epde(false, 0x80), (1, VR | (fr << 9) | 0x80, 0x1200), "undeclared: left as it is");
        assert_eq!(epde(true, 0x00), (1, VR | (fr << 9), 0x1200), "declared, not valid: left as it is");
    }

    /// The same entry standing on the hash chain of its address, another frame's word (1200)
    /// behind it: freed where the system declares it, the entry leaves the chain as a dropped
    /// page's does, so the hash entry names the frame behind it; a change the lookaside buffer
    /// held for the frame is forgotten, and a later RRCRR leaves the entry's address whole.
    #[test]
    fn epde_takes_a_valid_v_r_entry_off_its_hash_chain_and_out_of_the_lookaside_buffer() {
        let fr = 0x2Au64;
        let e = (PD + 32 * fr) as usize;
        let mut c = sys(fr << 9);
        c.cpu.epde_frees_valid_vr = true;
        c.cpu.b[0] = VR | OPW;
        c.cpu.mem.bytes[e + 8..e + 14].copy_from_slice(&(VR | (fr << 9) | 0x80).to_be_bytes()[2..]);
        c.cpu.mem.bytes[e + 5..e + 8].copy_from_slice(&[0, 0x12, 0x00]);
        let he = c.cpu.hlic.hash_entry(c.cpu.ht_hash(VirtualAddress::new(VR | (fr << 9)))).index();
        c.cpu.mem.bytes[he + 1..he + 4].copy_from_slice(&((fr << 9) as u32).to_be_bytes()[1..]);
        c.cpu.lbchg.insert(Frame::new(fr as u32));
        c.execute(0x83, &[0x83, 0x03, 0x00, 0x00]).unwrap(); // EPDE 000(B0)
        assert_eq!(c.cpu.cc.bits(), 1);
        assert_eq!(c.cpu.mem.u24(real(he as u64 + 1)), 0x1200, "the hash entry names the frame behind it");
        assert_eq!(c.cpu.mem.u24(real(e as u64 + 5)), 0, "the entry's link is cleared");
        assert!(!c.cpu.lbchg.contains(Frame::new(fr as u32)), "no change left in the lookaside buffer");
        c.execute(0x83, &[0x83, 0x00, 0x00, 0x00]).unwrap(); // RRCRR 000(B0)
        assert_eq!(c.cpu.mem.u48(real(e as u64 + 8)) & M48, VR | (fr << 9), "the frame's address, whole");
    }

    /// 0D eB answers a page's state: present, present and pinned, not present.
    #[test]
    fn page_state_tells_a_pinned_page_from_a_present_one() {
        let state = |c: &mut SysImpi<NoBus>, b4: u64| {
            c.cpu.b[4] = b4;
            c.execute(0x0D, &[0x0D, 0x4B]).unwrap(); // 0D eB, B4
            c.cpu.cc.bits()
        };
        let (mut c, fr, page) = chained(0x80);
        assert_eq!(state(&mut c, page), 0, "present");
        c.cpu.mem.bytes[(PD + 32 * fr + 4) as usize] = 1;
        assert_eq!(state(&mut c, page), 2, "present and pinned");
        assert_eq!(state(&mut c, page + 0x200), 3, "the next page is not present");
        assert_eq!(state(&mut c, VR | 0x4000), 0, "V=R");
    }
}
