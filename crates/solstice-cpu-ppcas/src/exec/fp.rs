//! The floating-point processor: the subset the guest uses, computed
//! in the host's IEEE double arithmetic.
//!
//! Rounding is round-to-nearest-even, the reset value of `FPSCR[RN]`.  `FPRF` and the
//! compare field are kept because compares and `mffs` read them; the exception summary
//! and enable bits are stored by `mtfsf` and friends but no exception is ever raised
//! from arithmetic.  NaN handling follows the architecture: a NaN operand is propagated, the
//! first of `FRA`, `FRB`, `FRC` in that order, quieted; an invalid operation with no NaN
//! operand produces the default quiet NaN `0x7FF8_0000_0000_0000`.
//!
//! Loads and stores go through the same storage paths as the fixed-point unit, so device
//! space, page-crossing accesses, tags and watches behave alike.

use crate::cpu::Cpu;
use crate::regs::msr;
use crate::trap::Trap;
use crate::word::Word;

const DEFAULT_QNAN: u64 = 0x7FF8_0000_0000_0000;
const QUIET_BIT: u64 = 0x0008_0000_0000_0000;

#[inline(always)]
fn is_nan(v: u64) -> bool {
    (v & 0x7FF0_0000_0000_0000) == 0x7FF0_0000_0000_0000 && (v & 0x000F_FFFF_FFFF_FFFF) != 0
}

#[inline(always)]
fn is_inf(v: u64) -> bool {
    (v & 0x7FFF_FFFF_FFFF_FFFF) == 0x7FF0_0000_0000_0000
}

#[inline(always)]
fn is_zero(v: u64) -> bool {
    (v & 0x7FFF_FFFF_FFFF_FFFF) == 0
}

/// The result NaN for an operation whose operands are `ops` in `FRA`, `FRB`, `FRC` order,
/// or `None` if no operand is a NaN.
fn propagated_nan(ops: &[u64]) -> Option<u64> {
    ops.iter().find(|&&v| is_nan(v)).map(|&v| v | QUIET_BIT)
}

/// The `FPRF` field (bits 15:19) for a double: class and sign.
fn fprf(v: u64) -> u32 {
    let neg = (v >> 63) != 0;
    if is_nan(v) {
        0b10001
    } else if is_inf(v) {
        if neg {
            0b01001
        } else {
            0b00101
        }
    } else if is_zero(v) {
        if neg {
            0b10010
        } else {
            0b00010
        }
    } else if (v & 0x7FF0_0000_0000_0000) == 0 {
        if neg {
            0b11000
        } else {
            0b10100
        }
    } else if neg {
        0b01000
    } else {
        0b00100
    }
}

/// The single-precision value a double stores as.
#[inline(always)]
fn to_single(v: u64) -> u32 {
    (f64::from_bits(v) as f32).to_bits()
}

#[inline(always)]
fn from_single(v: u32) -> u64 {
    (f32::from_bits(v) as f64).to_bits()
}

/// Round half to even.
fn round_even(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 && r % 2.0 != 0.0 {
        r - x.signum()
    } else {
        r
    }
}

impl Cpu {
    #[inline(always)]
    fn set_fprf(&mut self, v: u64) {
        self.regs.fpscr = (self.regs.fpscr & !(0x1F << 12)) | (fprf(v) << 12);
    }

    /// The record form of a floating-point instruction: CR1 from `FPSCR[0:3]`.
    #[inline(always)]
    fn float_record(&mut self, w: Word) {
        if w.rc() {
            let v = self.regs.fpscr >> 28;
            self.regs.set_crf(1, v);
        }
    }

    /// The floating-point unavailable check.
    #[inline(always)]
    fn require_fp(&self, pc: u64) -> Result<(), Trap> {
        if self.regs.msr & msr::FP == 0 {
            return Err(Trap::FpUnavailable { pc });
        }
        Ok(())
    }

    /// Primary opcodes 48 through 55: `lfs` `lfsu` `lfd` `lfdu` `stfs` `stfsu` `stfd`
    /// `stfdu`.
    pub(super) fn dform_float_storage(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        self.require_fp(pc)?;
        let opcd = w.opcd();
        let update = opcd & 1 == 1;
        if update && w.ra() == 0 {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let ea = if update {
            self.regs.gpr[w.ra()].wrapping_add(w.d()) & self.regs.ea_mask()
        } else {
            self.ea_displaced(w, w.d())
        };
        match opcd {
            48 | 49 => {
                let v = self.load(pc, ea, 4)? as u32;
                self.regs.fpr[w.rt()] = from_single(v);
            }
            50 | 51 => self.regs.fpr[w.rt()] = self.load(pc, ea, 8)?,
            52 | 53 => {
                let v = to_single(self.regs.fpr[w.rt()]) as u64;
                self.store(pc, ea, 4, v)?;
            }
            _ => self.store(pc, ea, 8, self.regs.fpr[w.rt()])?,
        }
        if update {
            self.regs.gpr[w.ra()] = ea;
        }
        Ok(())
    }

    /// The X-form floating-point loads and stores: `lfsx`
    /// `lfsux` `lfdx` `lfdux` `stfsx` `stfsux` `stfdx` `stfdux` `stfiwx`.
    pub(super) fn xform_float_storage(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let (load, size, update) = match w.xo() {
            535 => (true, 4, false),
            567 => (true, 4, true),
            599 => (true, 8, false),
            631 => (true, 8, true),
            663 => (false, 4, false),
            695 => (false, 4, true),
            727 => (false, 8, false),
            759 => (false, 8, true),
            _ => (false, 0, false), // stfiwx
        };
        self.require_fp(pc)?;
        if update && w.ra() == 0 {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let ea = self.ea_indexed(w);
        if load {
            let v = self.load(pc, ea, size)?;
            self.regs.fpr[w.rt()] = if size == 4 { from_single(v as u32) } else { v };
        } else if size == 0 {
            self.store(pc, ea, 4, self.regs.fpr[w.rt()] & 0xFFFF_FFFF)?;
        } else if size == 4 {
            self.store(pc, ea, 4, to_single(self.regs.fpr[w.rt()]) as u64)?;
        } else {
            self.store(pc, ea, 8, self.regs.fpr[w.rt()])?;
        }
        if update {
            self.regs.gpr[w.ra()] = ea;
        }
        Ok(())
    }

    /// Primary opcodes 59 (single) and 63 (double): the arithmetic, rounding, conversion,
    /// compare and status instructions.
    pub(super) fn float_op(&mut self, pc: u64, w: Word, single: bool) -> Result<(), Trap> {
        self.require_fp(pc)?;
        let a = self.regs.fpr[w.ra()];
        let b = self.regs.fpr[w.rb()];
        let c = self.regs.fpr[w.frc()];
        let (fa, fb, fc) = (f64::from_bits(a), f64::from_bits(b), f64::from_bits(c));
        let arith: Option<u64> = match w.xo5() {
            // fdiv
            18 => Some(self.arith2(a, b, fa / fb, is_zero(a) && is_zero(b) || is_inf(a) && is_inf(b))),
            // fsub
            20 => Some(self.arith2(a, b, fa - fb, is_inf(a) && is_inf(b) && (a >> 63) == (b >> 63))),
            // fadd
            21 => Some(self.arith2(a, b, fa + fb, is_inf(a) && is_inf(b) && (a >> 63) != (b >> 63))),
            // fsqrt
            22 => Some(match propagated_nan(&[b]) {
                Some(n) => n,
                None => {
                    if fb < 0.0 {
                        DEFAULT_QNAN
                    } else {
                        fb.sqrt().to_bits()
                    }
                }
            }),
            // fre
            24 => Some(match propagated_nan(&[b]) {
                Some(n) => n,
                None => (1.0 / fb).to_bits(),
            }),
            // fmul
            25 => Some(self.arith2(a, c, fa * fc, is_zero(a) && is_inf(c) || is_inf(a) && is_zero(c))),
            // frsqrte
            26 => Some(match propagated_nan(&[b]) {
                Some(n) => n,
                None => {
                    if fb < 0.0 {
                        DEFAULT_QNAN
                    } else {
                        (1.0 / fb.sqrt()).to_bits()
                    }
                }
            }),
            // fmsub 28: a*c - b ; fmadd 29: a*c + b ; fnmsub 30: -(a*c - b) ; fnmadd 31: -(a*c + b)
            28..=31 => {
                let xo5 = w.xo5();
                let sub = xo5 == 28 || xo5 == 30;
                let neg = xo5 >= 30;
                let inf_times_zero = (is_inf(a) && is_zero(c)) || (is_zero(a) && is_inf(c));
                let r = if inf_times_zero {
                    DEFAULT_QNAN
                } else if let Some(n) = propagated_nan(&[a, b, c]) {
                    n
                } else {
                    let addend = if sub { -fb } else { fb };
                    let v = fa.mul_add(fc, addend);
                    let v = if v.is_nan() { DEFAULT_QNAN } else { v.to_bits() };
                    if neg && !is_nan(v) {
                        v ^ (1 << 63)
                    } else {
                        v
                    }
                };
                Some(r)
            }
            // fsel: FRT = (FRA >= 0) ? FRC : FRB, a NaN selecting FRB
            23 => {
                let v = if !is_nan(a) && fa >= 0.0 { c } else { b };
                self.regs.fpr[w.rt()] = v;
                self.float_record(w);
                return Ok(());
            }
            _ => None,
        };
        if let Some(mut v) = arith {
            if single {
                v = from_single(to_single(v));
            }
            self.regs.fpr[w.rt()] = v;
            self.set_fprf(v);
            self.float_record(w);
            return Ok(());
        }
        if single {
            return Err(Trap::Unimplemented { pc, word: w.bits(), what: "primary opcode 59 extended opcode" });
        }
        match w.xo() {
            // fcmpu / fcmpo: CR field BF and FPSCR[FPCC]
            0 | 32 => {
                let c = if is_nan(a) || is_nan(b) {
                    1
                } else if fa < fb {
                    8
                } else if fa > fb {
                    4
                } else {
                    2
                };
                self.regs.set_crf(w.bf(), c);
                self.regs.fpscr = (self.regs.fpscr & !(0xF << 12)) | (c << 12);
            }
            // fneg fmr fnabs fabs fcpsgn
            40 => {
                self.regs.fpr[w.rt()] = b ^ (1 << 63);
                self.float_record(w);
            }
            72 => {
                self.regs.fpr[w.rt()] = b;
                self.float_record(w);
            }
            136 => {
                self.regs.fpr[w.rt()] = b | (1 << 63);
                self.float_record(w);
            }
            264 => {
                self.regs.fpr[w.rt()] = b & !(1 << 63);
                self.float_record(w);
            }
            8 => {
                self.regs.fpr[w.rt()] = (b & !(1 << 63)) | (a & (1 << 63));
                self.float_record(w);
            }
            // frsp
            12 => {
                let v = match propagated_nan(&[b]) {
                    Some(n) => n,
                    None => from_single(to_single(b)),
                };
                self.regs.fpr[w.rt()] = v;
                self.set_fprf(v);
                self.float_record(w);
            }
            // fctiw / fctiwz: saturating; a NaN converts to the most negative
            14 | 15 => {
                let v = if is_nan(b) {
                    0x8000_0000u32 as i32 as i64 as u64
                } else {
                    let r = if w.xo() == 15 { fb.trunc() } else { round_even(fb) };
                    let i = if r >= 2147483647.0 {
                        i32::MAX
                    } else if r <= -2147483648.0 {
                        i32::MIN
                    } else {
                        r as i32
                    };
                    i as i64 as u64
                };
                self.regs.fpr[w.rt()] = v;
                self.float_record(w);
            }
            // fctid / fctidz
            814 | 815 => {
                let v = if is_nan(b) {
                    0x8000_0000_0000_0000
                } else {
                    let r = if w.xo() == 815 { fb.trunc() } else { round_even(fb) };
                    if r >= 9223372036854775807.0 {
                        i64::MAX as u64
                    } else if r <= -9223372036854775808.0 {
                        i64::MIN as u64
                    } else {
                        (r as i64) as u64
                    }
                };
                self.regs.fpr[w.rt()] = v;
                self.float_record(w);
            }
            // fcfid
            846 => {
                let v = ((b as i64) as f64).to_bits();
                self.regs.fpr[w.rt()] = v;
                self.set_fprf(v);
                self.float_record(w);
            }
            // mffs
            583 => {
                self.regs.fpr[w.rt()] = self.regs.fpscr as u64;
                self.float_record(w);
            }
            // mtfsf
            711 => {
                let mask = if w.flm_all() {
                    0xFFFF_FFFF
                } else {
                    (0..8).filter(|i| w.flm() & (1 << i) != 0).fold(0u32, |m, i| m | (0xF << (4 * i)))
                };
                self.regs.fpscr = (self.regs.fpscr & !mask) | ((b as u32) & mask);
                self.float_record(w);
            }
            // mtfsfi
            134 => {
                let sh = 4 * (7 - w.bf() as u32);
                self.regs.fpscr = (self.regs.fpscr & !(0xF << sh)) | (w.fpscr_imm() << sh);
                self.float_record(w);
            }
            // mtfsb1 / mtfsb0
            38 | 70 => {
                let bit = 31 - w.rt() as u32;
                if w.xo() == 38 {
                    self.regs.fpscr |= 1 << bit;
                } else {
                    self.regs.fpscr &= !(1 << bit);
                }
                self.float_record(w);
            }
            // mcrfs: copy FPSCR field BFA into CR field BF, clearing the exception bits
            // of the copied field (FEX and VX, which are summaries, excepted)
            64 => {
                let bfa = w.bfa() as u32;
                let sh = 4 * (7 - bfa);
                let v = (self.regs.fpscr >> sh) & 0xF;
                self.regs.set_crf(w.bf(), v);
                let keep = if bfa == 0 { 0x6 } else { 0 };
                self.regs.fpscr &= !((0xF & !keep) << sh);
            }
            _ => return Err(Trap::Unimplemented { pc, word: w.bits(), what: "primary opcode 63 extended opcode" }),
        }
        Ok(())
    }

    /// A two-operand result: the default NaN for an invalid operation, a propagated NaN
    /// operand, else the host's result.
    #[inline(always)]
    fn arith2(&mut self, a: u64, b: u64, host: f64, invalid: bool) -> u64 {
        if invalid {
            return DEFAULT_QNAN;
        }
        if let Some(n) = propagated_nan(&[a, b]) {
            return n;
        }
        if host.is_nan() {
            DEFAULT_QNAN
        } else {
            host.to_bits()
        }
    }
}
