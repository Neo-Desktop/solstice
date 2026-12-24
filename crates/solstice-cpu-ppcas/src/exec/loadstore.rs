//! Fixed-point storage access: the D, DS, DQ and X forms, the
//! byte-reversed, multiple, string and quadword instructions, the reservation pair, and
//! `dcbz`.
//!
//! Every access goes through [`Cpu::load`] and [`Cpu::store`], which translate, split
//! an access that crosses a page boundary, route device space, keep the tag store honest
//! and feed the watches.  A multi-part instruction checks every byte it will touch before
//! it touches any, so a fault leaves the machine as it was.
//!
//! Model decision: the reservation of `lwarx` / `ldarx` is a value compare, not a
//! reservation granule.  `stwcx.` / `stdcx.` succeed when the reserved location still holds
//! the value that was loaded.  On a single processor the only way to differ from hardware
//! is a location written and restored between the pair, which nothing on this machine
//! does without going through the processor.

use crate::cpu::Cpu;
use crate::regs::{xer, Reservation};
use crate::trap::{Access, Trap};
use crate::word::Word;

impl Cpu {
    /// Primary opcodes 32 through 47: the D-form loads and stores and `lmw` / `stmw`.
    pub(super) fn dform_fixed_storage(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let opcd = w.opcd();
        let update = opcd & 1 == 1 && opcd < 46;
        let ea = if update {
            self.regs.gpr[w.ra()].wrapping_add(w.d()) & self.regs.ea_mask()
        } else {
            self.ea_displaced(w, w.d())
        };
        match opcd {
            // lwz lwzu lbz lbzu lhz lhzu lha lhau
            32 | 33 | 34 | 35 | 40 | 41 | 42 | 43 => {
                if update && (w.ra() == 0 || w.ra() == w.rt()) {
                    return Err(Trap::Illegal { pc, word: w.bits() });
                }
                let v = match opcd {
                    32 | 33 => self.load(pc, ea, 4)?,
                    34 | 35 => self.load(pc, ea, 1)?,
                    40 | 41 => self.load(pc, ea, 2)?,
                    _ => self.load(pc, ea, 2)? as u16 as i16 as i64 as u64,
                };
                self.regs.gpr[w.rt()] = v;
                if update {
                    self.regs.gpr[w.ra()] = ea;
                }
            }
            // stw stwu stb stbu sth sthu
            36 | 37 | 38 | 39 | 44 | 45 => {
                if update && w.ra() == 0 {
                    return Err(Trap::Illegal { pc, word: w.bits() });
                }
                let size = match opcd {
                    36 | 37 => 4,
                    38 | 39 => 1,
                    _ => 2,
                };
                self.store(pc, ea, size, self.regs.gpr[w.rt()])?;
                if update {
                    self.regs.gpr[w.ra()] = ea;
                }
            }
            // lmw
            46 => {
                let n = 32 - w.rt();
                self.precheck(pc, ea, 4 * n as u64, Access::Load)?;
                for (i, r) in (w.rt()..32).enumerate() {
                    self.regs.gpr[r] = self.load(pc, ea.wrapping_add(4 * i as u64), 4)?;
                }
            }
            // stmw
            _ => {
                let n = 32 - w.rt();
                self.precheck(pc, ea, 4 * n as u64, Access::Store)?;
                for (i, r) in (w.rt()..32).enumerate() {
                    self.store(pc, ea.wrapping_add(4 * i as u64), 4, self.regs.gpr[r])?;
                }
            }
        }
        Ok(())
    }

    /// Primary opcode 58: `ld`, `ldu`, `lwa`, and the PowerPC AS `lmd`.
    pub(super) fn ds58(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        match w.ds_xo() {
            0 => {
                let ea = self.ea_displaced(w, w.ds());
                self.regs.gpr[w.rt()] = self.load(pc, ea, 8)?;
            }
            1 => {
                if w.ra() == 0 || w.ra() == w.rt() {
                    return Err(Trap::Illegal { pc, word: w.bits() });
                }
                let ea = self.regs.gpr[w.ra()].wrapping_add(w.ds()) & self.regs.ea_mask();
                self.regs.gpr[w.rt()] = self.load(pc, ea, 8)?;
                self.regs.gpr[w.ra()] = ea;
            }
            2 => {
                let ea = self.ea_displaced(w, w.ds());
                self.regs.gpr[w.rt()] = self.load(pc, ea, 4)? as u32 as i32 as i64 as u64;
            }
            _ => {
                let ea = self.ea_displaced(w, w.ds());
                let n = 32 - w.rt();
                self.precheck(pc, ea, 8 * n as u64, Access::Load)?;
                for (i, r) in (w.rt()..32).enumerate() {
                    self.regs.gpr[r] = self.load(pc, ea.wrapping_add(8 * i as u64), 8)?;
                }
                self.lmd_accumulate_tagr(pc, ea, n as u64)?;
            }
        }
        Ok(())
    }

    /// `lmd`'s tag register: each quadword-aligned doubleword `lmd` loads shifts its
    /// quadword's tag into `TAGR` (SPR 281, 32 bits), so after an `lmd` of eight quadwords
    /// the low byte holds their tags, the first quadword's in bit `0x80`.
    ///
    /// This is the architecture's earlier `lmd`; its later definition makes TAGR optional and
    /// has `lmd` alter no special register.  V4R3's and V4R4's licensed internal code use it:
    /// the code that builds a page's sector headers harvests the page's tags as
    /// `lmd r16,0x180(r5); mfspr r6,TAGR; lmd r16,0x100(r5); mfspr r7,TAGR; ...`, four
    /// 128-byte loads per sector placed MSB-first, when the processor-features byte (V4R3
    /// [BCB+0x108], V4R4 [NACA+0x108]) has bit 0x08 clear, and a `lq` sweep when it is set.
    /// Nothing else reads TAGR and nothing writes it.  The shift (rather than a replacement
    /// per `lmd`) is inferred: the register accumulates; the low byte is the same either way.
    fn lmd_accumulate_tagr(&mut self, pc: u64, ea: u64, n: u64) -> Result<(), Trap> {
        if !self.regs.tags_active() {
            return Ok(());
        }
        let mut tagr = self.regs.spr[crate::regs::spr::TAGR as usize] as u32;
        let mut page = (u64::MAX, 0u64);
        for i in 0..n {
            let a = ea.wrapping_add(8 * i);
            if a & 0xF != 0 {
                continue;
            }
            if a >> 12 != page.0 {
                page = (a >> 12, self.translate(pc, a & !0xFFF, Access::Load)?);
            }
            let tagged = self.tags.get(page.1 | (a & 0xFFF));
            tagr = (tagr << 1) | tagged as u32;
        }
        self.regs.spr[crate::regs::spr::TAGR as usize] = tagr as u64;
        Ok(())
    }

    /// Primary opcode 62: `std`, `stdu`, and the PowerPC AS `stq` and `stmd`.
    pub(super) fn ds62(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        match w.ds_xo() {
            0 => {
                let ea = self.ea_displaced(w, w.ds());
                self.store(pc, ea, 8, self.regs.gpr[w.rt()])
            }
            1 => {
                if w.ra() == 0 {
                    return Err(Trap::Illegal { pc, word: w.bits() });
                }
                let ea = self.regs.gpr[w.ra()].wrapping_add(w.ds()) & self.regs.ea_mask();
                self.store(pc, ea, 8, self.regs.gpr[w.rt()])?;
                self.regs.gpr[w.ra()] = ea;
                Ok(())
            }
            2 => self.store_quadword(pc, w),
            _ => {
                let ea = self.ea_displaced(w, w.ds());
                let n = 32 - w.rt();
                self.precheck(pc, ea, 8 * n as u64, Access::Store)?;
                for (i, r) in (w.rt()..32).enumerate() {
                    self.store(pc, ea.wrapping_add(8 * i as u64), 8, self.regs.gpr[r])?;
                }
                Ok(())
            }
        }
    }

    /// `lq` (DQ form): `RT` and `RT + 1` from the quadword at `EA`, and
    /// `XER[41:43]` from the quadword's tag and its high byte:
    ///
    /// * `XER[41]` when the quadword is tagged, bit 2 of its first byte is 0, and
    ///   `DECODE(bits 0:1) & PT` is non-zero;
    /// * `XER[42]` when the quadword is tagged and its first byte is `0b1010 || PT`;
    /// * `XER[43]` when the quadword is tagged.
    ///
    /// Each also requires `EA[60:63] = 0`.  An odd `RT` is an invalid form.  Not
    /// privileged.  In tags inactive mode, illegal.
    pub(super) fn load_quadword(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let rt = w.rt();
        if rt & 1 != 0 || !self.regs.tags_active() {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let pt = w.pt();
        let ea = self.ea_displaced(w, w.dq());
        self.precheck(pc, ea, 16, Access::Load)?;
        let hi = self.load(pc, ea, 8)?;
        let lo = self.load(pc, ea.wrapping_add(8), 8)?;
        self.regs.gpr[rt] = hi;
        self.regs.gpr[rt + 1] = lo;
        let real = self.translate(pc, ea, Access::Load)?;
        let tagged = self.loaded_quadword_tag(pc, ea, real, pt);
        let ok = tagged && ea & 0xF == 0;
        let decode = 0b1000u32 >> ((hi >> 62) as u32);
        let x41 = ok && (hi >> 61) & 1 == 0 && decode & pt != 0;
        let x42 = ok && (hi >> 56) as u32 == (0b1010 << 4 | pt);
        let mut x = self.regs.xer & !(xer::PT_DECODE | xer::PT_EXACT | xer::TAG);
        if x41 {
            x |= xer::PT_DECODE;
        }
        if x42 {
            x |= xer::PT_EXACT;
        }
        if ok {
            x |= xer::TAG;
        }
        self.regs.xer = x;
        Ok(())
    }

    /// `stq` (DS form): `RS` and `RS + 1` to the quadword at `EA`, whose
    /// tag becomes `XER[43]`.  An unaligned `EA` takes the alignment handler and stores
    /// nothing.  An odd `RS` is an invalid form.  In tags inactive mode, illegal.
    fn store_quadword(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let rs = w.rt();
        if rs & 1 != 0 || !self.regs.tags_active() {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let ea = self.ea_displaced(w, w.ds());
        if ea & 0xF != 0 {
            return Err(Trap::Alignment { pc, ea });
        }
        self.tags.stq_count += 1;
        let tagged = self.regs.xer & xer::TAG != 0;
        if tagged {
            self.tags.stq_tagged_count += 1;
        }
        self.precheck(pc, ea, 16, Access::Store)?;
        self.store(pc, ea, 8, self.regs.gpr[rs])?;
        self.store(pc, ea.wrapping_add(8), 8, self.regs.gpr[rs + 1])?;
        // both halves went through the ordinary store path, which cleared the tag; the
        // quadword's tag is settled last, from XER[43]
        let real = self.translate(pc, ea, Access::Store)?;
        let (step, site) = (self.steps, self.fetched.addr());
        self.tags.finish_stq(real, tagged, step, site);
        if tagged
            && self.tags.record_tag_set
            && crate::mmu::record_tag_set(&self.regs, &mut self.mem, &mut self.tlb, ea)
        {
            self.tags.tag_set_recorded += 1;
        }
        Ok(())
    }

    /// The X-form loads: `lwzx` `lwzux` `lbzx` `lbzux` `lhzx` `lhzux`
    /// `lhax` `lhaux` `ldx` `ldux` `lwax` `lwaux`.
    pub(super) fn xform_load(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let (size, signed, update) = match w.xo() {
            23 => (4, false, false),
            55 => (4, false, true),
            87 => (1, false, false),
            119 => (1, false, true),
            279 => (2, false, false),
            311 => (2, false, true),
            343 => (2, true, false),
            375 => (2, true, true),
            21 => (8, false, false),
            53 => (8, false, true),
            341 => (4, true, false),
            _ => (4, true, true),
        };
        if update && (w.ra() == 0 || w.ra() == w.rt()) {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let ea = self.ea_indexed(w);
        let mut v = self.load(pc, ea, size)?;
        if signed {
            v = match size {
                2 => v as u16 as i16 as i64 as u64,
                _ => v as u32 as i32 as i64 as u64,
            };
        }
        self.regs.gpr[w.rt()] = v;
        if update {
            self.regs.gpr[w.ra()] = ea;
        }
        Ok(())
    }

    /// The X-form stores: `stwx` `stwux` `stbx` `stbux` `sthx` `sthux`
    /// `stdx` `stdux`.
    pub(super) fn xform_store(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let (size, update) = match w.xo() {
            151 => (4, false),
            183 => (4, true),
            215 => (1, false),
            247 => (1, true),
            407 => (2, false),
            439 => (2, true),
            149 => (8, false),
            _ => (8, true),
        };
        if update && w.ra() == 0 {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let ea = self.ea_indexed(w);
        self.store(pc, ea, size, self.regs.gpr[w.rt()])?;
        if update {
            self.regs.gpr[w.ra()] = ea;
        }
        Ok(())
    }

    /// `lhbrx`, `lwbrx`, `ldbrx`.
    pub(super) fn load_byte_reversed(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let ea = self.ea_indexed(w);
        let v = match w.xo() {
            790 => (self.load(pc, ea, 2)? as u16).swap_bytes() as u64,
            534 => (self.load(pc, ea, 4)? as u32).swap_bytes() as u64,
            _ => self.load(pc, ea, 8)?.swap_bytes(),
        };
        self.regs.gpr[w.rt()] = v;
        Ok(())
    }

    /// `sthbrx`, `stwbrx`, `stdbrx`.
    pub(super) fn store_byte_reversed(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let ea = self.ea_indexed(w);
        let s = self.regs.gpr[w.rt()];
        match w.xo() {
            918 => self.store(pc, ea, 2, (s as u16).swap_bytes() as u64),
            662 => self.store(pc, ea, 4, (s as u32).swap_bytes() as u64),
            _ => self.store(pc, ea, 8, s.swap_bytes()),
        }
    }

    /// `lwarx`, `ldarx`: an aligned load that makes a reservation.
    pub(super) fn load_and_reserve(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let size = if w.xo() == 20 { 4 } else { 8 };
        let ea = self.ea_indexed(w);
        if ea & (size as u64 - 1) != 0 {
            return Err(Trap::Alignment { pc, ea });
        }
        let v = self.load(pc, ea, size)?;
        self.regs.gpr[w.rt()] = v;
        self.regs.reservation = Some(Reservation { ea, value: v, len: size as u8 });
        Ok(())
    }

    /// `stwcx.`, `stdcx.`: store if the reservation stands, set CR0's `EQ`
    /// accordingly, and clear the reservation either way.  Tags active mode mirrors CR0
    /// into the FXCC.
    pub(super) fn store_conditional(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let size = if w.xo() == 150 { 4 } else { 8 };
        let ea = self.ea_indexed(w);
        if ea & (size as u64 - 1) != 0 {
            return Err(Trap::Alignment { pc, ea });
        }
        let mut crf = ((self.regs.xer & xer::SO) != 0) as u32;
        if let Some(res) = self.regs.reservation {
            if res.ea == ea {
                let current = self.load(pc, ea, size)?;
                let expected = if size == 4 { res.value as u32 as u64 } else { res.value };
                if current == expected {
                    self.store(pc, ea, size, self.regs.gpr[w.rt()])?;
                    crf |= 2;
                }
            }
        }
        self.regs.set_crf(0, crf);
        self.regs.reservation = None;
        self.fxcc_from_cr0();
        Ok(())
    }

    /// The word string instructions: `lswi`, `lswx`, `stswi`, `stswx`.
    /// Bytes are moved to consecutive registers from the high byte down, wrapping from
    /// `r31` to `r0`; the indexed forms take their count from `XER[57:63]`.
    pub(super) fn string_word(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let xo = w.xo();
        let immediate = xo == 597 || xo == 725;
        let load = xo == 597 || xo == 533;
        let (nb, ea) = if immediate {
            let nb = w.nb();
            (if nb == 0 { 32 } else { nb }, self.ra_or_zero(w) & self.regs.ea_mask())
        } else {
            ((self.regs.xer & xer::COUNT) as u32, self.ea_indexed(w))
        };
        let reg = w.rt();
        let nr = (nb + 3) / 4;
        if nb > 0 && load {
            // a load that would overwrite its own address registers is an invalid form
            let in_range = |r: usize| (0..nr as usize).any(|i| (reg + i) % 32 == r);
            if in_range(w.ra()) || (!immediate && in_range(w.rb())) {
                return Err(Trap::Illegal { pc, word: w.bits() });
            }
        }
        if nb == 0 {
            return Ok(());
        }
        self.precheck(pc, ea, nb as u64, if load { Access::Load } else { Access::Store })?;
        let mut bytes = [0u8; 128];
        let bytes = &mut bytes[..nb as usize];
        if load {
            self.load_bytes(pc, ea, bytes)?;
            for (i, word) in bytes.chunks(4).enumerate() {
                let v = word.iter().enumerate().fold(0u64, |v, (j, &b)| v | (b as u64) << (24 - 8 * j));
                self.regs.gpr[(reg + i) % 32] = v;
            }
        } else {
            for (i, word) in bytes.chunks_mut(4).enumerate() {
                let v = self.regs.gpr[(reg + i) % 32];
                for (j, b) in word.iter_mut().enumerate() {
                    *b = (v >> (24 - 8 * j)) as u8;
                }
            }
            self.store_bytes(pc, ea, bytes)?;
        }
        Ok(())
    }

    /// The PowerPC AS doubleword string instructions: `lsdi`, `lsdx`,
    /// `stsdi`, `stsdx`.  Bytes fill each register from its high byte down; a partial
    /// last register is left-justified with zeros below.
    pub(super) fn string_doubleword(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let xo = w.xo();
        let immediate = xo == 629 || xo == 757;
        let load = xo == 629 || xo == 565;
        let (nb, ea) = if immediate {
            let nb = w.nb();
            (if nb == 0 { 32 } else { nb }, self.ra_or_zero(w) & self.regs.ea_mask())
        } else {
            ((self.regs.xer & xer::COUNT) as u32, self.ea_indexed(w))
        };
        if nb == 0 {
            return Ok(());
        }
        self.precheck(pc, ea, nb as u64, if load { Access::Load } else { Access::Store })?;
        let reg = w.rt();
        let mut bytes = [0u8; 128];
        let bytes = &mut bytes[..nb as usize];
        if load {
            self.load_bytes(pc, ea, bytes)?;
            for (i, dword) in bytes.chunks(8).enumerate() {
                let v = dword.iter().enumerate().fold(0u64, |v, (j, &b)| v | (b as u64) << (56 - 8 * j));
                self.regs.gpr[(reg + i) % 32] = v;
            }
        } else {
            for (i, dword) in bytes.chunks_mut(8).enumerate() {
                let v = self.regs.gpr[(reg + i) % 32];
                for (j, b) in dword.iter_mut().enumerate() {
                    *b = (v >> (56 - 8 * j)) as u8;
                }
            }
            self.store_bytes(pc, ea, bytes)?;
        }
        Ok(())
    }

    /// `dcbz`: zero the cache line containing `EA`.  The line size is the
    /// machine's ([`Cpu::dcbz_line`]).
    pub(super) fn data_cache_block_zero(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let ea = self.ea_indexed(w) & !(self.dcbz_line - 1);
        self.precheck(pc, ea, self.dcbz_line, Access::Store)?;
        for i in (0..self.dcbz_line).step_by(8) {
            self.store(pc, ea + i, 8, 0)?;
        }
        Ok(())
    }
}
