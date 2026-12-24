//! What tags active mode adds to the fixed-point processor: the select instructions, `txer`,
//! `settag`, `cmpla`, `mcrxrt`, the decimal assists, and the XER fields that feed them.  The
//! architecture makes every one of them an illegal instruction in tags inactive mode; this
//! model enforces that for `cmpla`, `mcrxrt` and the decimal assists, and lets the selects,
//! `txer` and `settag` execute in either mode (a model decision listed in the crate
//! documentation).
//!
//! The tag bit tests (`sel` and `txer` on `XER[43]`, and the pointer-type bits `lq`
//! computes) are answered from the tag store, and from nothing else: there is no override,
//! global or per site.  Every test is counted by site ([`crate::probes::TagLedger`]) --
//! the ledger observes, it does not answer.

use crate::cpu::Cpu;
use crate::regs::xer;
use crate::trap::Trap;
use crate::word::{sext, Word};

impl Cpu {
    // ------------------------------------------------------------ the XER fields

    /// `XER[16:31]`, the decimal carries of `a + b + cin`: bit n is the
    /// carry out of decimal digit n, digit 0 being the high nibble; and `XER[40]`, the
    /// decimal summary, their OR.  Tags inactive: untouched.
    #[inline(always)]
    pub(super) fn set_decimal_carries(&mut self, a: u64, b: u64, cin: u64) {
        if !self.regs.tags_active() {
            return;
        }
        let sum = a as u128 + b as u128 + cin as u128;
        // bit j of `carries` is the carry INTO bit j
        let carries = sum ^ a as u128 ^ b as u128;
        let mut dc = 0u64;
        for n in 0..16u32 {
            if (carries >> (64 - 4 * n)) & 1 != 0 {
                dc |= 1 << (15 - n);
            }
        }
        self.regs.xer = (self.regs.xer & !(xer::DC | xer::DS)) | (dc << 32) | if dc != 0 { xer::DS } else { 0 };
    }

    /// `XER[35]`, the offset carry of an add-carrying of `(RA) = a` and `b`: a carry out of
    /// bit 16 when `(RA)[0:15] = 0`, out of bit 40 otherwise.
    /// Tags inactive: untouched.
    #[inline(always)]
    pub(super) fn set_offset_carry(&mut self, a: u64, b: u64) {
        if !self.regs.tags_active() {
            return;
        }
        let carries = (a as u128 + b as u128) ^ a as u128 ^ b as u128;
        let oc = if a >> 48 == 0 { (carries >> 48) & 1 != 0 } else { (carries >> 24) & 1 != 0 };
        self.regs.xer = if oc { self.regs.xer | xer::OC } else { self.regs.xer & !xer::OC };
    }

    /// Subtract-from-carrying leaves the offset carry undefined; the model
    /// clears it so a later `txer` cannot fire on a stale value.
    #[inline(always)]
    pub(super) fn clear_offset_carry(&mut self) {
        if self.regs.tags_active() {
            self.regs.xer &= !xer::OC;
        }
    }

    // ------------------------------------------------------------ the tag tests

    /// The tag bit for a test at the current site, from the store, via `XER[43]`.  For a
    /// select (`ledger_sel`) an untagged answer is recorded: it is the one worth keeping.
    #[inline(always)]
    fn tag_bit_answer(&mut self, pc: u64, ledger_sel: bool) -> bool {
        let bit = self.regs.xer & xer::TAG != 0;
        if ledger_sel && !bit {
            let (site, step) = (self.fetched.addr(), self.steps);
            self.probes.tags.note_untagged(site, pc, step);
        }
        bit
    }

    /// `XER[XBI + 32]` for the select and `txer` instructions.  For a select
    /// (`ledger_sel`), indices 9, 10 and 11 -- the pointer-type and tag bits -- are
    /// ledgered by site.
    #[inline(always)]
    fn xer_bit(&mut self, pc: u64, w: Word, xbi: u32, ledger_sel: bool) -> Result<bool, Trap> {
        Ok(match xbi {
            0 => self.regs.xer & xer::SO != 0,
            1 => self.regs.xer & xer::OV != 0,
            2 => self.regs.xer & xer::CA != 0,
            3 => self.regs.xer & xer::OC != 0,
            4..=7 => self.regs.xer & (1u64 << (31 - xbi)) != 0,
            8 => self.regs.xer & xer::DS != 0,
            9 | 10 => {
                let b = self.regs.xer & (1u64 << (31 - xbi)) != 0;
                if ledger_sel {
                    let (site, step) = (self.fetched.addr(), self.steps);
                    self.probes.tags.note_sel_type(site, xbi, b, step);
                }
                b
            }
            11 => {
                if ledger_sel {
                    let (site, step) = (self.fetched.addr(), self.steps);
                    self.probes.tags.note_sel(site, step);
                }
                self.tag_bit_answer(pc, ledger_sel)
            }
            _ => return Err(Trap::Illegal { pc, word: w.bits() }),
        })
    }

    /// The select instructions (MDS form): `selii`, `selir`, `selri`,
    /// `selrr`, each with a record form.  `RA` receives the first operand if
    /// `XER[XBI + 32]` is set, else the second; an immediate operand is a five-bit signed
    /// value, sign-extended to 64 bits.
    ///
    /// Model decision: the book makes the selects illegal in tags inactive mode; this
    /// model executes them in either mode (see the crate documentation).
    pub(super) fn select(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let form = (w.bits() & 0x6) >> 1;
        let cond = self.xer_bit(pc, w, w.xbi(), true)?;
        let first_field = w.rt() as u32;
        let second_field = w.rb() as u32;
        let first = if form & 2 != 0 { self.regs.gpr[first_field as usize] } else { sext(first_field as u64, 5) };
        let second = if form & 1 != 0 { self.regs.gpr[second_field as usize] } else { sext(second_field as u64, 5) };
        let v = if cond { first } else { second };
        self.regs.gpr[w.ra()] = v;
        if w.rc() {
            self.record(v);
        }
        Ok(())
    }

    /// `txer` (TX form): trap if `XER[XBI + 32]` equals `TO`.  `TO`
    /// other than 0 or 1 is an invalid form; the `UI` field is ignored.  Executed in
    /// either tags mode (the same model decision as the selects).
    pub(super) fn trap_on_xer(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let (xbi, to) = (w.xbi(), w.to());
        let bit = self.xer_bit(pc, w, xbi, false)?;
        if to > 1 {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let hit = bit == (to == 1);
        let step = self.steps;
        self.probes.tags.note_txer(pc, xbi, to, hit, step);
        if hit {
            Err(Trap::TrapInstruction { pc })
        } else {
            Ok(())
        }
    }

    /// `settag` (XFX form with `XO2 = 32`): `XER[43] <- 1`.  Executed in
    /// either tags mode (the same model decision as the selects).
    pub(super) fn set_tag(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if w.xo2() != 32 || w.rt() != 0 || w.rc() {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        self.tags.settag_count += 1;
        self.regs.xer |= xer::TAG;
        Ok(())
    }

    /// `cmpla`: compare two addresses that lie in the same space.  They
    /// are comparable when the high 16 bits of `RA` are zero and both agree in bits
    /// 0:15, or the high 16 bits are non-zero and both agree in bits 0:39; then an
    /// unsigned compare into CR field `BF` and the FXCC, with the low bit 0.  Otherwise
    /// the outcome is "incomparable", `0b0001`.
    pub(super) fn compare_logical_addresses(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if !self.regs.tags_active() {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let a = self.regs.gpr[w.ra()];
        let b = self.regs.gpr[w.rb()];
        let comparable = if a >> 48 == 0 { a >> 48 == b >> 48 } else { a >> 24 == b >> 24 };
        let c: u32 = if !comparable {
            0b0001
        } else if a < b {
            0b1000
        } else if a > b {
            0b0100
        } else {
            0b0010
        };
        self.regs.set_crf(w.bf(), c);
        self.regs.xer = (self.regs.xer & !xer::FXCC) | ((c as u64) << 24);
        Ok(())
    }

    /// `mcrxrt`: CR field `BF` receives `0 || XER[41:43]`; the XER is not
    /// altered.
    pub(super) fn move_to_cr_from_xer_tgcc(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if !self.regs.tags_active() {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let v = ((self.regs.xer >> 20) & 0x7) as u32;
        self.regs.set_crf(w.bf(), v);
        Ok(())
    }

    /// `dsixes`: `RA` receives a decimal six in every digit whose decimal
    /// carry is zero and a zero digit where it is one.
    pub(super) fn decimal_sixes(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if !self.regs.tags_active() {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let dc = (self.regs.xer & xer::DC) >> 32;
        let mut carried = 0u64;
        for n in 0..16 {
            if (dc >> (15 - n)) & 1 != 0 {
                carried |= 0xFu64 << (60 - 4 * n);
            }
        }
        self.regs.gpr[w.ra()] = !carried & 0x6666_6666_6666_6666;
        Ok(())
    }

    /// `dtcs.`: CR0 and the FXCC reflect "less than" if the sign nibble
    /// of `RS` is 0xB or 0xD, "greater than" otherwise; `RA` receives `RS` with the sign
    /// nibble cleared; `CA` is cleared.  Only the record form exists.
    pub(super) fn decimal_test_and_clear_sign(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if !self.regs.tags_active() || !w.rc() {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let v = self.regs.gpr[w.rt()];
        let negative = (v >> 3) & 1 != 0 && (((v >> 2) ^ (v >> 1)) & 1) != 0 && v & 1 != 0;
        self.regs.gpr[w.ra()] = v & !0xF;
        self.set_ca(false);
        self.compare_result(0, negative, !negative, false);
        Ok(())
    }

    /// The doubleword trap test (`td`, `tdi`).  In tags active mode two
    /// `TO` values are address checks rather than the five-condition test:
    ///
    /// * `0b11100`: trap if the high 16 bits differ, or the high 16 bits of `RA` are not
    ///   zero and (the high 40 bits differ or `RA < RB` signed);
    /// * `0b11110`: trap if the high 40 bits differ, or `RA < RB` signed, or `RA < RB`
    ///   logically.
    ///
    /// Every other `TO`, and tags inactive mode, is the five-condition test.
    #[inline(always)]
    pub(super) fn trap_condition_doubleword(&self, to: u32, a: u64, b: u64) -> bool {
        if self.regs.tags_active() {
            let (hi16a, hi16b) = (a >> 48, b >> 48);
            let (hi40a, hi40b) = (a >> 24, b >> 24);
            match to {
                0b11100 => return hi16a != hi16b || (hi16a != 0 && (hi40a != hi40b || (a as i64) < (b as i64))),
                0b11110 => return hi40a != hi40b || (a as i64) < (b as i64) || a < b,
                _ => {}
            }
        }
        super::integer::trap_condition(to, a as i64, b as i64, a, b)
    }

    /// The tag of the quadword `lq` just loaded at `ea` (real `real`).
    pub(super) fn loaded_quadword_tag(&mut self, pc: u64, ea: u64, real: u64, pt: u32) -> bool {
        let stored = self.tags.get(real);
        let step = self.steps;
        self.probes.tags.last_lq = (pc, ea, real, stored);
        if self.probes.tags.lq_untagged_on && pt != 0 && !stored && self.probes.tags.lq_untagged_log.len() < 8192 {
            self.probes.tags.lq_untagged_log.push((pc, ea, real, pt, step));
        }
        stored
    }
}
