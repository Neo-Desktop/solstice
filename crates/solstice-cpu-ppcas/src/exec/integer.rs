//! The fixed-point processor: arithmetic, compares, traps, logic,
//! rotates and shifts.
//!
//! Model decisions where the architecture leaves a result undefined:
//!
//! * A divide by zero, or the most negative dividend by -1, leaves the dividend in the
//!   target register (the architecture says the result is undefined); with `OE = 1` it sets
//!   `OV`.
//! * `mfocrf` with other than exactly one `FXM` bit set leaves the target register
//!   unchanged (the architecture says the contents are undefined).

use crate::cpu::Cpu;
use crate::regs::xer;
use crate::trap::Trap;
use crate::word::{mask, word_pair, Word};

impl Cpu {
    /// The D-form arithmetic, compare and logical instructions and the word rotates
    /// (primary opcodes 7 through 15 and 20 through 29).
    pub(super) fn dform_integer(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let opcd = w.opcd();
        match opcd {
            // mulli
            7 => {
                self.regs.gpr[w.rt()] = (self.regs.gpr[w.ra()] as i64).wrapping_mul(w.d() as i64) as u64;
            }
            // subfic: RT = SI - (RA), CA = SI >=u (RA); OC is undefined in tags
            // active mode and cleared here so a later txer cannot fire on a stale add.
            8 => {
                let a = self.regs.gpr[w.ra()];
                let (res, ca) = self.subtract_carrying(w.d(), a);
                self.regs.gpr[w.rt()] = res;
                self.set_ca(ca);
                self.clear_offset_carry();
            }
            // cmpli
            10 => {
                let a = self.regs.gpr[w.ra()];
                let imm = w.ui();
                if w.l() {
                    self.compare_unsigned(w.bf(), a, imm);
                } else {
                    self.compare_unsigned(w.bf(), a as u32 as u64, imm);
                }
            }
            // cmpi
            11 => {
                let a = self.regs.gpr[w.ra()];
                let imm = w.d() as i64;
                if w.l() {
                    self.compare_signed(w.bf(), a as i64, imm);
                } else {
                    self.compare_signed(w.bf(), a as u32 as i32 as i64, imm);
                }
            }
            // addic / addic.: CA, and in tags active mode the offset carry
            12 | 13 => {
                let a = self.regs.gpr[w.ra()];
                let (res, ca) = self.add_carrying(a, w.d(), 0);
                self.regs.gpr[w.rt()] = res;
                self.set_ca(ca);
                self.set_offset_carry(a, w.d());
                if opcd == 13 {
                    self.record(res);
                }
            }
            // addi / addis
            14 => self.regs.gpr[w.rt()] = self.ra_or_zero(w).wrapping_add(w.d()),
            15 => self.regs.gpr[w.rt()] = self.ra_or_zero(w).wrapping_add(w.d() << 16),
            // rlwimi / rlwinm / rlwnm: a 32-bit rotate is a 64-bit rotate of the
            // low word duplicated into both halves, masked with MASK(MB+32, ME+32)
            20 | 21 | 23 => {
                let sh = if opcd == 23 { (self.regs.gpr[w.rb()] & 31) as u32 } else { w.sh5() };
                let m = mask(w.mb5() + 32, w.me5() + 32);
                let r = word_pair(self.regs.gpr[w.rt()]).rotate_left(sh);
                let v = if opcd == 20 { (r & m) | (self.regs.gpr[w.ra()] & !m) } else { r & m };
                self.regs.gpr[w.ra()] = v;
                if w.rc() {
                    self.record(v);
                }
            }
            // ori / oris / xori / xoris / andi. / andis.
            24 => self.regs.gpr[w.ra()] = self.regs.gpr[w.rt()] | w.ui(),
            25 => self.regs.gpr[w.ra()] = self.regs.gpr[w.rt()] | (w.ui() << 16),
            26 => self.regs.gpr[w.ra()] = self.regs.gpr[w.rt()] ^ w.ui(),
            27 => self.regs.gpr[w.ra()] = self.regs.gpr[w.rt()] ^ (w.ui() << 16),
            28 | 29 => {
                let v = self.regs.gpr[w.rt()] & if opcd == 28 { w.ui() } else { w.ui() << 16 };
                self.regs.gpr[w.ra()] = v;
                self.record(v);
            }
            _ => return Err(Trap::Illegal { pc, word: w.bits() }),
        }
        Ok(())
    }

    /// The doubleword rotates of primary opcode 30: the MD form
    /// (`rldicl`, `rldicr`, `rldic`, `rldimi`) and the MDS form (`rldcl`, `rldcr`).
    pub(super) fn rotate_doubleword(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let rs = self.regs.gpr[w.rt()];
        let mb = w.mb6();
        let v = if w.mds_xo() == 8 || w.mds_xo() == 9 {
            let sh = (self.regs.gpr[w.rb()] & 63) as u32;
            let r = rs.rotate_left(sh);
            if w.mds_xo() == 8 {
                r & mask(mb, 63)
            } else {
                r & mask(0, mb)
            }
        } else {
            let sh = w.sh6();
            let r = rs.rotate_left(sh);
            match w.md_xo() {
                0 => r & mask(mb, 63),
                1 => r & mask(0, mb),
                2 => r & mask(mb, 63 - sh),
                3 => {
                    let m = mask(mb, 63 - sh);
                    (r & m) | (self.regs.gpr[w.ra()] & !m)
                }
                _ => return Err(Trap::Illegal { pc, word: w.bits() }),
            }
        };
        self.regs.gpr[w.ra()] = v;
        if w.rc() {
            self.record(v);
        }
        Ok(())
    }

    /// `cmp` and `cmpl`.
    pub(super) fn compare(&mut self, w: Word) -> Result<(), Trap> {
        let a = self.regs.gpr[w.ra()];
        let b = self.regs.gpr[w.rb()];
        let bf = w.bf();
        match (w.xo(), w.l()) {
            (0, true) => self.compare_signed(bf, a as i64, b as i64),
            (0, false) => self.compare_signed(bf, a as u32 as i32 as i64, b as u32 as i32 as i64),
            (_, true) => self.compare_unsigned(bf, a, b),
            (_, false) => self.compare_unsigned(bf, a as u32 as u64, b as u32 as u64),
        }
        Ok(())
    }

    /// `twi` and `tdi`.
    pub(super) fn trap_immediate(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let a = self.regs.gpr[w.ra()];
        let imm = w.d();
        let hit = if w.opcd() == 2 {
            self.trap_condition_doubleword(w.to(), a, imm)
        } else {
            trap_condition(w.to(), a as u32 as i32 as i64, imm as u32 as i32 as i64, a as u32 as u64, imm as u32 as u64)
        };
        if hit {
            Err(Trap::TrapInstruction { pc })
        } else {
            Ok(())
        }
    }

    /// `tw` and `td`.
    pub(super) fn trap_register(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let a = self.regs.gpr[w.ra()];
        let b = self.regs.gpr[w.rb()];
        let hit = if w.xo() == 68 {
            self.trap_condition_doubleword(w.to(), a, b)
        } else {
            trap_condition(w.to(), a as u32 as i32 as i64, b as u32 as i32 as i64, a as u32 as u64, b as u32 as u64)
        };
        if hit {
            Err(Trap::TrapInstruction { pc })
        } else {
            Ok(())
        }
    }

    /// The XO-form add and subtract family.  Tags active mode adds the
    /// decimal carries and the offset carry to the carrying forms.
    pub(super) fn add_subtract(&mut self, w: Word) -> Result<(), Trap> {
        let oe = w.oe();
        let a = self.regs.gpr[w.ra()];
        let b = self.regs.gpr[w.rb()];
        let ca_in = self.regs.ca();
        let res = match w.xo() & 0x1FF {
            // add
            266 => {
                let res = a.wrapping_add(b);
                if oe {
                    let ov = self.overflow_add(res, a, b);
                    self.set_ov(ov);
                }
                res
            }
            // addc
            10 => {
                let (res, ca) = self.add_carrying(a, b, 0);
                self.set_ca(ca);
                self.set_decimal_carries(a, b, 0);
                self.set_offset_carry(a, b);
                if oe {
                    let ov = self.overflow_add(res, a, b);
                    self.set_ov(ov);
                }
                res
            }
            // adde
            138 => {
                let (res, ca) = self.add_carrying(a, b, ca_in);
                self.set_ca(ca);
                if oe {
                    let ov = self.overflow_add(res, a, b);
                    self.set_ov(ov);
                }
                res
            }
            // addze
            202 => {
                let (res, ca) = self.add_carrying(a, 0, ca_in);
                self.set_ca(ca);
                if oe {
                    let ov = self.overflow_add(res, a, 0);
                    self.set_ov(ov);
                }
                res
            }
            // addme
            234 => {
                let (res, ca) = self.add_carrying(a, u64::MAX, ca_in);
                self.set_ca(ca);
                if oe {
                    let ov = self.overflow_add(res, a, u64::MAX);
                    self.set_ov(ov);
                }
                res
            }
            // subf
            40 => {
                let res = b.wrapping_sub(a);
                if oe {
                    let ov = self.overflow_sub(res, a, b);
                    self.set_ov(ov);
                }
                res
            }
            // subfc: the decimal carries of (~a) + b + 1; the offset carry is undefined
            8 => {
                let (res, ca) = self.subtract_carrying(b, a);
                self.set_ca(ca);
                self.set_decimal_carries(!a, b, 1);
                self.clear_offset_carry();
                if oe {
                    let ov = self.overflow_sub(res, a, b);
                    self.set_ov(ov);
                }
                res
            }
            // subfe
            136 => {
                let (res, ca) = self.add_carrying(b, !a, ca_in);
                self.set_ca(ca);
                if oe {
                    let ov = self.overflow_sub(res, a, b);
                    self.set_ov(ov);
                }
                res
            }
            // subfze
            200 => {
                let (res, ca) = self.add_carrying(0, !a, ca_in);
                self.set_ca(ca);
                if oe {
                    let ov = self.overflow_sub(res, a, 0);
                    self.set_ov(ov);
                }
                res
            }
            // subfme
            232 => {
                let (res, ca) = self.add_carrying(u64::MAX, !a, ca_in);
                self.set_ca(ca);
                if oe {
                    let ov = self.overflow_sub(res, a, u64::MAX);
                    self.set_ov(ov);
                }
                res
            }
            _ => unreachable!("add_subtract is dispatched on its own extended opcodes"),
        };
        self.regs.gpr[w.rt()] = res;
        if w.rc() {
            self.record(res);
        }
        Ok(())
    }

    /// `neg`: overflow when negating the most negative number.
    pub(super) fn negate(&mut self, w: Word) -> Result<(), Trap> {
        let a = self.regs.gpr[w.ra()];
        let res = a.wrapping_neg();
        if w.oe() {
            let ov = if self.narrow() { a as u32 == 0x8000_0000 } else { a == 0x8000_0000_0000_0000 };
            self.set_ov(ov);
        }
        self.regs.gpr[w.rt()] = res;
        if w.rc() {
            self.record(res);
        }
        Ok(())
    }

    /// The multiplies.
    pub(super) fn multiply(&mut self, w: Word) -> Result<(), Trap> {
        let a = self.regs.gpr[w.ra()];
        let b = self.regs.gpr[w.rb()];
        let res = match w.xo() {
            // mullw / mullwo
            235 | 747 => {
                let res = (a as u32 as i32 as i64).wrapping_mul(b as u32 as i32 as i64) as u64;
                if w.oe() {
                    let ov = (res as i64) != (res as i32 as i64);
                    self.set_ov(ov);
                }
                res
            }
            // mulhw
            75 => (((a as u32 as i32 as i64) * (b as u32 as i32 as i64)) >> 32) as i32 as i64 as u64,
            // mulhwu
            11 => (((a as u32 as u64) * (b as u32 as u64)) >> 32) as u32 as u64,
            // mulld / mulldo
            233 | 745 => {
                let full = (a as i64 as i128) * (b as i64 as i128);
                let res = full as u64;
                if w.oe() {
                    let ov = full != (res as i64 as i128);
                    self.set_ov(ov);
                }
                res
            }
            // mulhd
            73 => (((a as i64 as i128) * (b as i64 as i128)) >> 64) as u64,
            // mulhdu
            _ => (((a as u128) * (b as u128)) >> 64) as u64,
        };
        self.regs.gpr[w.rt()] = res;
        if w.rc() {
            self.record(res);
        }
        Ok(())
    }

    /// The divides.  An undefined quotient (divide by zero, or the most
    /// negative dividend by -1) leaves the dividend in `RT`; with `OE = 1` it sets `OV`.
    pub(super) fn divide(&mut self, w: Word) -> Result<(), Trap> {
        let a = self.regs.gpr[w.ra()];
        let b = self.regs.gpr[w.rb()];
        let (res, undefined) = match w.xo() & 0x1FF {
            // divw
            491 => {
                let (a, b) = (a as u32 as i32, b as u32 as i32);
                let bad = b == 0 || (a == i32::MIN && b == -1);
                ((if bad { a } else { a / b }) as i64 as u64, bad)
            }
            // divwu
            459 => {
                let (a, b) = (a as u32, b as u32);
                let bad = b == 0;
                ((if bad { a } else { a / b }) as u64, bad)
            }
            // divd
            489 => {
                let (a, b) = (a as i64, b as i64);
                let bad = b == 0 || (a == i64::MIN && b == -1);
                ((if bad { a } else { a / b }) as u64, bad)
            }
            // divdu
            _ => {
                let bad = b == 0;
                (if bad { a } else { a / b }, bad)
            }
        };
        if w.oe() {
            self.set_ov(undefined);
        }
        self.regs.gpr[w.rt()] = res;
        if w.rc() {
            self.record(res);
        }
        Ok(())
    }

    /// The X-form logical instructions.
    pub(super) fn logical(&mut self, w: Word) -> Result<(), Trap> {
        let s = self.regs.gpr[w.rt()];
        let b = self.regs.gpr[w.rb()];
        let v = match w.xo() {
            28 => s & b,     // and
            60 => s & !b,    // andc
            124 => !(s | b), // nor
            284 => !(s ^ b), // eqv
            316 => s ^ b,    // xor
            412 => s | !b,   // orc
            444 => s | b,    // or
            _ => !(s & b),   // nand
        };
        self.regs.gpr[w.ra()] = v;
        if w.rc() {
            self.record(v);
        }
        Ok(())
    }

    /// `extsb`, `extsh`, `extsw`.
    pub(super) fn extend_sign(&mut self, w: Word) -> Result<(), Trap> {
        let s = self.regs.gpr[w.rt()];
        let v = match w.xo() {
            954 => s as i8 as i64 as u64,
            922 => s as i16 as i64 as u64,
            _ => s as i32 as i64 as u64,
        };
        self.regs.gpr[w.ra()] = v;
        if w.rc() {
            self.record(v);
        }
        Ok(())
    }

    /// `cntlzw`, `cntlzd`.
    pub(super) fn count_leading_zeros(&mut self, w: Word) -> Result<(), Trap> {
        let s = self.regs.gpr[w.rt()];
        let v = if w.xo() == 26 { (s as u32).leading_zeros() as u64 } else { s.leading_zeros() as u64 };
        self.regs.gpr[w.ra()] = v;
        if w.rc() {
            self.record(v);
        }
        Ok(())
    }

    /// `popcntb`, `popcntw`, `popcntd`.
    pub(super) fn population_count(&mut self, w: Word) -> Result<(), Trap> {
        let s = self.regs.gpr[w.rt()];
        let v = match w.xo() {
            122 => (0..8).fold(0u64, |v, i| v | (((s >> (8 * i)) & 0xFF).count_ones() as u64) << (8 * i)),
            378 => ((s as u32).count_ones() as u64) | (((s >> 32) as u32).count_ones() as u64) << 32,
            _ => s.count_ones() as u64,
        };
        self.regs.gpr[w.ra()] = v;
        Ok(())
    }

    /// `cmpb`: each byte of `RA` becomes 0xFF where `RS` and `RB` agree.
    pub(super) fn compare_bytes(&mut self, w: Word) -> Result<(), Trap> {
        let s = self.regs.gpr[w.rt()];
        let b = self.regs.gpr[w.rb()];
        let mut v = 0u64;
        for i in 0..8 {
            if ((s >> (8 * i)) & 0xFF) == ((b >> (8 * i)) & 0xFF) {
                v |= 0xFFu64 << (8 * i);
            }
        }
        self.regs.gpr[w.ra()] = v;
        Ok(())
    }

    /// The shifts.  The arithmetic right shifts set `CA` when a negative
    /// value lost one bits.
    pub(super) fn shift(&mut self, w: Word) -> Result<(), Trap> {
        let s = self.regs.gpr[w.rt()];
        let rb = self.regs.gpr[w.rb()];
        let (v, ca) = match w.xo() {
            // slw
            24 => {
                let n = (rb & 0x3F) as u32;
                (if n & 0x20 != 0 { 0 } else { ((s & 0xFFFF_FFFF) << n) & 0xFFFF_FFFF }, None)
            }
            // srw
            536 => {
                let n = (rb & 0x3F) as u32;
                (if n & 0x20 != 0 { 0 } else { (s & 0xFFFF_FFFF) >> n }, None)
            }
            // sld
            27 => {
                let n = (rb & 0x7F) as u32;
                (if n & 0x40 != 0 { 0 } else { s << n }, None)
            }
            // srd
            539 => {
                let n = (rb & 0x7F) as u32;
                (if n & 0x40 != 0 { 0 } else { s >> n }, None)
            }
            // sraw
            792 => {
                let n = (rb & 0x3F) as u32;
                let value = s as u32 as i32 as i64;
                let (r, ca) = if n & 0x20 == 0 {
                    arithmetic_shift(value, n)
                } else {
                    let r = value >> 31;
                    (r, r != 0)
                };
                (r as u64, Some(ca))
            }
            // srawi
            824 => {
                let (r, ca) = arithmetic_shift(s as u32 as i32 as i64, w.sh5());
                (r as u64, Some(ca))
            }
            // srad
            794 => {
                let n = (rb & 0x7F) as u32;
                let value = s as i64;
                let (r, ca) = if n & 0x40 == 0 {
                    arithmetic_shift(value, n)
                } else {
                    let r = value >> 63;
                    (r, r != 0)
                };
                (r as u64, Some(ca))
            }
            // sradi
            _ => {
                let (r, ca) = arithmetic_shift(s as i64, w.sh6());
                (r as u64, Some(ca))
            }
        };
        self.regs.gpr[w.ra()] = v;
        if let Some(ca) = ca {
            self.set_ca(ca);
        }
        if w.rc() {
            self.record(v);
        }
        Ok(())
    }
}

/// `value >> n` arithmetically, and whether a negative value lost one bits (the `CA`
/// of the arithmetic right shifts).
#[inline(always)]
fn arithmetic_shift(value: i64, n: u32) -> (i64, bool) {
    if n == 0 {
        (value, false)
    } else {
        let r = value >> n;
        (r, value < 0 && (value & ((1i64 << n) - 1)) != 0)
    }
}

/// The five-condition trap test: `TO` bits are LT, GT, EQ, LTU, GTU from
/// the most significant.
#[inline(always)]
pub(super) fn trap_condition(to: u32, a: i64, b: i64, ua: u64, ub: u64) -> bool {
    (to & 0x10 != 0 && a < b)
        || (to & 0x08 != 0 && a > b)
        || (to & 0x04 != 0 && a == b)
        || (to & 0x02 != 0 && ua < ub)
        || (to & 0x01 != 0 && ua > ub)
}

impl Cpu {
    /// `mfcr` and `mfocrf`.  `mfocrf` with other than one `FXM` bit set
    /// leaves `RT` unchanged (the book: undefined).
    pub(super) fn move_from_cr(&mut self, w: Word) -> Result<(), Trap> {
        if w.single_field() {
            let crm = w.fxm();
            if crm != 0 && crm & (crm - 1) == 0 {
                let n = crm.trailing_zeros() as usize;
                self.regs.gpr[w.rt()] = (self.regs.crf(7 - n) as u64) << (n * 4);
            }
        } else {
            self.regs.gpr[w.rt()] = self.regs.cr as u64;
        }
        Ok(())
    }

    /// `mtcrf` and `mtocrf`.
    pub(super) fn move_to_cr_fields(&mut self, w: Word) -> Result<(), Trap> {
        let crm = w.fxm();
        let s = self.regs.gpr[w.rt()] as u32;
        if w.single_field() {
            if crm != 0 && crm & (crm - 1) == 0 {
                let n = crm.trailing_zeros() as usize;
                self.regs.set_crf(7 - n, (s >> (n * 4)) & 0xF);
            }
        } else {
            for n in 0..8 {
                if crm & (1 << n) != 0 {
                    self.regs.set_crf(7 - n, (s >> (n * 4)) & 0xF);
                }
            }
        }
        Ok(())
    }

    /// `mcrxr`: CR field `BF` receives `SO || OV || CA || 0`, and those
    /// three XER bits are cleared.
    pub(super) fn move_to_cr_from_xer(&mut self, w: Word) -> Result<(), Trap> {
        let v = ((self.regs.xer >> 28) & 0xE) as u32;
        self.regs.set_crf(w.bf(), v);
        self.regs.xer &= !(xer::SO | xer::OV | xer::CA);
        Ok(())
    }
}
