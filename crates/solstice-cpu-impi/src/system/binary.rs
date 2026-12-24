//! Binary arithmetic and logic on the processor: the instructions of [`Binary`], and the
//! condition-code helpers only they use (`_logadd`, `_logsub`, `_arith`, `_tm`, `_wcmp`,
//! `_div`...).

use super::observe::Observer;
use crate::decode::types::{ByteReg, Cc, Reg};
use super::{prog, sx, Bus, Fault, SysImpi, M32, M48, R};
use crate::address::Arch;
use crate::decode::binary::Binary;

/// SETCA / LCA's field select: bit k of the nibble selects byte k (low byte first) of the
/// computational-attributes word.
fn ca_mask(x: u8) -> u32 {
    let mut m = 0u32;
    for k in 0..4 {
        if x & (1 << k) != 0 {
            m |= 0xFF << (8 * k);
        }
    }
    m
}

/// How a word compare reads its operands: as two's-complement integers or as unsigned ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signedness {
    Signed,
    Logical,
}

/// The binary overflow exception's code (SC21-9037-03 p.2-20): completed, the result stored.
const BINARY_OVERFLOW: u8 = 0x20;

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// A signed result that overflowed, its value and condition code already set.  On the
    /// System/38 (SC21-9037-03 p.2-20, p.5-6, p.6-14): with the binary overflow bit of the
    /// task's exception mask on (TDE byte +14, 0x80) the binary overflow exception, the
    /// instruction completed; with it off, the occurrence recorded in the TDE's exception
    /// occurrence field (byte +1C, 0x80) and no exception.  The AS/400 is left as it was: no
    /// exception, nothing recorded -- but OS/400 V1 (`Cpu::binary_overflow_by_mask`), which takes
    /// the exception by the same mask bit.
    pub(crate) fn binary_overflow(&mut self, what: &str) -> R<()> {
        if self.cpu.arch != Arch::S38 && !self.cpu.binary_overflow_by_mask {
            return Ok(());
        }
        let Some(t) = self.cpu.cur else {
            return Ok(());
        };
        let t = t.address();
        if self.m8(t + 0x14) & 0x80 != 0 {
            return prog(BINARY_OVERFLOW, format!("binary overflow ({what})"));
        }
        if self.cpu.arch != Arch::S38 {
            // OS/400 V1 (declared): the exception by the mask; the masked occurrence is not
            // recorded: a cautious choice -- no V1 code that reads the TDE's occurrence field (the
            // System/38's +1C) is known, and only the unmasked case has been seen on V1
            return Ok(());
        }
        let occurred = self.m8(t + 0x1C) | 0x80;
        self.w8(self.vr(t + 0x1C), occurred as u64)
    }
    /// After a halfword signed add or subtract, its result stored and its CC set by the sign
    /// of the exact result (`arith`; SC21-9037-03, the AH, AHI, AHR, AHRI, SH and SHR pages):
    /// a binary overflow when the exact result does not fit in 16 bits.
    fn overflow16(&mut self, v: i64, what: &str) -> R<()> {
        if (-0x8000..=0x7FFF).contains(&v) {
            return Ok(());
        }
        self.binary_overflow(what)
    }
    #[inline]
    pub(crate) fn bytelogic(&mut self, a: ByteReg, v: u64) {
        self.set_rb(a, v);
        self.cpu.cc = Cc::new((v & 0xFF != 0) as u8);
    }
    #[inline]
    fn logadd(&mut self, a: u64, b: u64, bits: u32) -> u64 {
        let m = (1u64 << bits) - 1;
        let t = (a & m) + (b & m);
        let r = t & m;
        self.cpu.cc = Cc::logical(t >> bits != 0, r != 0);
        r
    }
    #[inline]
    fn logsub(&mut self, a: u64, b: u64, bits: u32) -> u64 {
        let m = (1u64 << bits) - 1;
        let t = (a & m) + ((!b) & m) + 1;
        let r = t & m;
        self.cpu.cc = Cc::logical(t >> bits != 0, r != 0);
        r
    }
    /// `_arith`: CC by the sign the exact result has; the value masked.
    #[inline]
    fn arith(&mut self, v: i64, bits: u32) -> u64 {
        self.cpu.cc = Cc::new(if v == 0 {
            0
        } else if v < 0 {
            1
        } else {
            2
        });
        (v as u64) & ((1u64 << bits) - 1)
    }
    #[inline]
    fn tm(&mut self, v: u64, m: u64) {
        let sel = v & m;
        self.cpu.cc = Cc::new(if sel == 0 || m == 0 {
            0
        } else if sel == m {
            3
        } else {
            1
        });
    }
    #[inline]
    fn hlogic(&mut self, a: Reg, v: u64) {
        self.set_r(a, v);
        self.cpu.cc = Cc::new((v & 0xFFFF != 0) as u8);
    }
    /// Word compare, logical or signed (`b` may be a sign-extended immediate).
    #[inline]
    fn wcmp(&mut self, a: u64, b: i64, how: Signedness) {
        self.cpu.cc = match how {
            Signedness::Signed => Cc::compare(sx(a, 32), sx(b as u64, 32)),
            Signedness::Logical => Cc::compare(a & M32, (b as u64) & M32),
        };
    }
    #[inline]
    fn wsign(&mut self, v: u64) {
        self.cpu.cc = Cc::new(if v == 0 {
            0
        } else if v >> 31 & 1 == 1 {
            1
        } else {
            2
        });
    }

    /// Compare and swap a halfword: R(r1) against the halfword at `ad`; equal, the halfword
    /// <- R(r3), CC 0; unequal, R(r1) <- the halfword, CC 1, and nothing is stored (SC21-9037
    /// p.10-52).  No other access comes between the fetch and the store: one instruction runs
    /// at a time.
    fn compare_and_swap_halfword(&mut self, r1: crate::decode::types::Reg, r3: crate::decode::types::Reg, ad: crate::address::VirtualAddress) -> R<()> {
        let (r1, r3) = (r1, r3);
        let v = self.u16_(ad)?;
        if v == self.r(r1) {
            self.w16(ad, self.r(r3))?;
            self.cpu.cc = Cc::new(0);
        } else {
            self.set_r(r1, v);
            self.cpu.cc = Cc::new(1);
        }
        Ok(())
    }

    /// `_div`: truncating signed division; `(remainder, quotient)`.
    fn div(dividend: i128, divisor: i128, bits: u32) -> R<(i128, i128)> {
        if divisor == 0 {
            return prog(0x22, "binary divide by zero".into());
        }
        let q = dividend / divisor;
        let r = dividend - q * divisor;
        if !(-(1i128 << (bits - 1)) <= q && q < (1i128 << (bits - 1))) {
            return prog(0x22, "binary divide overflow".into());
        }
        Ok((r, q))
    }

    pub(crate) fn exec_binary(&mut self, insn: Binary) -> R<()> {
        match insn {
            // ---- shifts (RR: count = I + 1; SC21 p.10-358)
            Binary::Sll { r, count } => {
                let (a, i) = (r, count.value() as usize);
                self.set_r(a, self.r(a) << (i + 1));
            }
            Binary::Srl { r, count } => {
                let (a, i) = (r, count.value() as usize);
                self.set_r(a, self.r(a) >> (i + 1));
            }
            Binary::Sla { r, count } => {
                let (a, i) = (r, count.value() as usize);
                let v = sx(self.r(a), 16) << (i + 1);
                let ov = !(-0x8000..=0x7FFF).contains(&v);
                let r = (v as u64 & 0x7FFF) | (self.r(a) & 0x8000);
                self.set_r(a, r);
                let s = sx(r, 16);
                self.cpu.cc = Cc::new(if ov {
                    3
                } else if s == 0 {
                    0
                } else if s < 0 {
                    1
                } else {
                    2
                });
                if ov {
                    // significant bits lost: binary overflow, completed (SC21-9037-03 p.2-20)
                    self.binary_overflow("SLA")?;
                }
            }
            Binary::Sra { r, count } => {
                let (a, i) = (r, count.value() as usize);
                let v = sx(self.r(a), 16) >> (i + 1);
                self.set_r(a, v as u64);
                self.cpu.cc = Cc::new(if v == 0 {
                    0
                } else if v < 0 {
                    1
                } else {
                    2
                });
            }
            // ---- byte registers
            Binary::Albr { r1, r2 } => {
                let (a, b) = (r1, r2);
                let v = self.logadd(self.rb(a), self.rb(b), 8);
                self.set_rb(a, v);
            }
            Binary::Slbr { r1, r2 } => {
                let (a, b) = (r1, r2);
                let v = self.logsub(self.rb(a), self.rb(b), 8);
                self.set_rb(a, v);
            }
            Binary::Clbr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.cpu.cc = Cc::compare(self.rb(a), self.rb(b));
            }
            Binary::Tmbr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.tm(self.rb(a), self.rb(b));
            }
            Binary::Lbr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.set_rb(a, self.rb(b));
            }
            Binary::Lr { b1, b2 } => {
                let (a, b) = (b1, b2);
                self.cpu.b[a.index()] = self.cpu.b[b.index()];
            }
            Binary::Nbr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.bytelogic(a, self.rb(a) & self.rb(b));
            }
            Binary::Obr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.bytelogic(a, self.rb(a) | self.rb(b));
            }
            Binary::Xbr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.bytelogic(a, self.rb(a) ^ self.rb(b));
            }
            // ---- halfword registers
            Binary::Ahr { r1, r2 } => {
                let (a, b) = (r1, r2);
                let v = sx(self.r(a), 16) + sx(self.r(b), 16);
                let r = self.arith(v, 16);
                self.set_r(a, r);
                self.overflow16(v, "AHR")?;
            }
            Binary::Shr { r1, r2 } => {
                let (a, b) = (r1, r2);
                let v = sx(self.r(a), 16) - sx(self.r(b), 16);
                let r = self.arith(v, 16);
                self.set_r(a, r);
                self.overflow16(v, "SHR")?;
            }
            Binary::Chr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.cpu.cc = Cc::compare(sx(self.r(a), 16), sx(self.r(b), 16));
            }
            // SC21-9037 p.10-59: CLAR compares the segment groups (high 3 bytes) first and
            // sets CC 3 when they differ; only within a group are the offsets compared.
            Binary::Clar { b1, b2 } => {
                let (a, b) = (b1, b2);
                let (p, q) = (self.cpu.b[a.index()] & M48, self.cpu.b[b.index()] & M48);
                self.cpu.cc = if p >> 24 != q >> 24 { Cc::new(3) } else { Cc::compare(p & 0xFF_FFFF, q & 0xFF_FFFF) };
            }
            Binary::Lhr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.set_r(a, self.r(b));
            }
            Binary::Nhr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.hlogic(a, self.r(a) & self.r(b));
            }
            Binary::Ohr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.hlogic(a, self.r(a) | self.r(b));
            }
            Binary::Xhr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.hlogic(a, self.r(a) ^ self.r(b));
            }
            Binary::AddWordSigned { w1, w2 } => {
                // Unassigned on S/38; an AS/400 addition, its semantics from the licensed
                // internal code's use: W(r1) <- W(r1) + W(r2), CC by the sign as 07, its
                // subtract.
                let (a, b) = (w1, w2);
                self.set_w(a, self.w(a).wrapping_add(self.w(b)));
                self.wsign(self.w(a));
            }
            Binary::SubtractWordSigned { w1, w2 } => {
                // Unassigned on S/38; an AS/400 addition, its semantics from the licensed
                // internal code's use: W(r1) <- W(r1) - W(r2), CC by the sign (whether logical
                // or arithmetic is undecided).
                let (a, b) = (w1, w2);
                self.set_w(a, self.w(a).wrapping_sub(self.w(b)));
                self.wsign(self.w(a));
            }
            Binary::Mwr { w1, w2 } => {
                // W(r1) <- W(r1) * W(r2), the low 32 bits
                let (a, b) = (w1, w2);
                self.set_w(a, self.w(a).wrapping_mul(self.w(b)));
            }
            Binary::MultiplyWord { w1, w2 } => {
                // Unassigned on S/38, a tentative reading: W(r1) <- W(r1) * W(r2), low 32 bits, CC
                // unchanged.
                let (a, b) = (w1, w2);
                self.set_w(a, self.w(a).wrapping_mul(self.w(b)));
            }
            Binary::Dwr { w1, w2 } => {
                // A register form of DHS (SC21 p.10-171), its semantics from the licensed
                // internal code's use: W(r1) / W(r2), CC unchanged.  The divisor is the WORD
                // W(r2), not the halfword R(r2): a halfword divisor above 0x7FFF read
                // sign-extended would turn negative.
                let (a, b) = (w1, w2);
                let (dvd, dvs) = (sx(self.w(a), 32), sx(self.w(b), 32));
                if dvs == 0 {
                    return prog(0x22, "binary divide (17 by zero)".into());
                }
                let q = dvd / dvs;
                let limit = -0x8000_0000..=0x7FFF_FFFF;
                if !limit.contains(&q) {
                    return prog(0x22, "binary divide (17 quotient overflow)".into());
                }
                {
                    // W(r1) <- the quotient alone, the whole word (the result is used as a word;
                    // a remainder in the high half would corrupt it).  A use that keeps only R
                    // (the low half) reads the same either way.
                    self.set_w(a, q as u64 & M32);
                }
            }
            Binary::Alhr { r1, r2 } => {
                let (a, b) = (r1, r2);
                let v = self.logadd(self.r(a), self.r(b), 16);
                self.set_r(a, v);
            }
            Binary::Slhr { r1, r2 } => {
                let (a, b) = (r1, r2);
                let v = self.logsub(self.r(a), self.r(b), 16);
                self.set_r(a, v);
            }
            Binary::Clhr { r1, r2 } => {
                let (a, b) = (r1, r2);
                self.cpu.cc = Cc::compare(self.r(a), self.r(b));
            }
            // ---- AS/400 word registers (an AS/400 addition; semantics from the licensed
            // internal code's use)
            Binary::Addrw { b: b1, w } => {
                let (a, b) = (b1, w);
                self.cpu.b[a.index()] = (self.cpu.b[a.index()] + self.w(b)) & M48;
            }
            // 33 AWR and 34 SWR add / subtract LOGICAL, the logical CC (0 zero, 1 not zero, plus
            // 2 for a carry out; a sign CC could not report the carry); 06 compares SIGNED,
            // 35 CWR logical.
            Binary::Awr { w1, w2 } | Binary::Swr { w1, w2 } => {
                let (a, b) = (w1, w2);
                let v = if matches!(insn, Binary::Awr { .. }) { self.logadd(self.w(a), self.w(b), 32) } else { self.logsub(self.w(a), self.w(b), 32) };
                self.set_w(a, v);
            }
            Binary::CompareWordSigned { w1, w2 } => {
                let (a, b) = (w1, w2);
                self.wcmp(self.w(a), self.w(b) as i64, Signedness::Signed);
            }
            Binary::Cwr { w1, w2 } => {
                let (a, b) = (w1, w2);
                self.wcmp(self.w(a), self.w(b) as i64, Signedness::Logical);
            }
            Binary::Sxw { r } => {
                let a = r;
                self.set_w(a, sx(self.r(a), 16) as u64)
            }
            // CSBBH Hn (0E.C): byte -> halfword, R(n) <- the sign-extended low byte of R(n), by
            // analogy with eD SXW (halfword -> word, sign-extended) and the byte register
            // rn = R(n)'s low byte (eE).
            Binary::Csbbh { r } => {
                let a = r;
                self.set_r(a, (sx(self.r(a) & 0xFF, 8) as u64) & 0xFFFF)
            }
            // W -> halfword (R is the low half of W): a no-op
            Binary::WordToHalfword { .. } => {}
            // CSBHB Hn (0E.E): halfword -> byte, by analogy with eF (word -> halfword, a no-op:
            // the byte register rn is R(n)'s low byte).
            Binary::Csbhb { .. } => {},
            // OWR / NWR / XWR (1D, 2C, 2D), OR / AND / XOR word register: W(r1) <- W(r1) op
            // W(r2), an AS/400 addition (the AS/400 reuses the S/38's 1D MVMC).  The CC is set
            // as the test-under-mask family sets it (tm()).
            Binary::Owr { w1, w2 } | Binary::Nwr { w1, w2 } | Binary::Xwr { w1, w2 } => {
                let (a, b) = (w1, w2);
                let (l, r) = (self.w(a), self.w(b));
                let v = match insn {
                    Binary::Owr { .. } => l | r,
                    Binary::Nwr { .. } => l & r,
                    _ => l ^ r,
                } & M32;
                self.set_w(a, v);
                self.tm(v, M32);
            }
            // ---- RI / RS / SI
            Binary::Clbri { r, imm } => self.cpu.cc = Cc::compare(self.rb(r), imm.value() as u64),
            Binary::Albri { r, imm } => {
                let a = r;
                let v = self.logadd(self.rb(a), imm.value() as u64, 8);
                self.set_rb(a, v);
            }
            Binary::Lbri { r, imm } => self.set_rb(r, imm.value() as u64),
            Binary::Nbri { r, imm } => {
                let a = r;
                self.bytelogic(a, self.rb(a) & imm.value() as u64);
            }
            Binary::Obri { r, imm } => {
                let a = r;
                self.bytelogic(a, self.rb(a) | imm.value() as u64);
            }
            Binary::Xbri { r, imm } => {
                let a = r;
                self.bytelogic(a, self.rb(a) ^ imm.value() as u64);
            }
            Binary::Ahri { r, imm } => {
                let a = r;
                let v = sx(self.r(a), 16) + sx(imm.value() as u64, 16);
                let r = self.arith(v, 16);
                self.set_r(a, r);
                self.overflow16(v, "AHRI")?;
            }
            Binary::Chri { r, imm } => {
                let a = r;
                self.cpu.cc = Cc::compare(sx(self.r(a), 16), sx(imm.value() as u64, 16));
            }
            Binary::Lhri { r, imm } => self.set_r(r, imm.value() as u64),
            Binary::Nhri { r, imm } => {
                let a = r;
                self.hlogic(a, self.r(a) & imm.value() as u64);
            }
            Binary::Ohri { r, imm } => {
                let a = r;
                self.hlogic(a, self.r(a) | imm.value() as u64);
            }
            Binary::Xhri { r, imm } => {
                let a = r;
                self.hlogic(a, self.r(a) ^ imm.value() as u64)
            }
            Binary::Setind { op, mask } => {
                // SETIND D(B),M (SC21 p.10-352): the byte <- F1 when the
                // CC is in the mask (the r1 nibble), else F0 -- an RPG indicator
                let ad = self.ea_of(op);
                let v = if mask.admits(self.cpu.cc) { 0xF1 } else { 0xF0 };
                self.w8(ad, v)?;
            }
            Binary::AddWordAt { b, op } => {
                // An AS/400 addition; its semantics from the licensed internal code's use:
                // B(r) += the WORD at D2(B2) (not D2 itself), the storage form of e3's
                // halfword.  The word is SIGNED: a negative word steps an address down, where
                // added unsigned it would carry into the segment.
                let (a, ad) = (b, self.ea_of(op));
                let v = self.u32_(ad)? as u32 as i32 as i64;
                self.cpu.b[a.index()] = (self.cpu.b[a.index()] as i64).wrapping_add(v) as u64 & M48;
            }
            Binary::AddHalfwordAt { b, op } => {
                // e2's halfword form: B(r) += the SIGNED halfword at D2(B2), signed as e2's
                // word is (a negative halfword steps an address back; added unsigned it would
                // go 64 KB forward).
                let (a, ad) = (b, self.ea_of(op));
                let v = self.u16_(ad)? as u16 as i16 as i64;
                self.cpu.b[a.index()] = (self.cpu.b[a.index()] as i64).wrapping_add(v) as u64 & M48;
            }
            Binary::AddWordRegister { b: target, w, disp } => {
                // An AS/400 addition; its semantics from the licensed internal code's use:
                // e2's REGISTER form, B(r) += the signed word W(b) of the register the B2
                // field names.
                // A displacement other than 0 is unexplained: the run stops.
                let a = target;
                let b = w;
                let d = disp.bits() as u64;
                if d != 0 {
                    return Err(Fault::NotImpl(format!("5A e4 with displacement {d:#x}")));
                }
                let v = self.w(b) as u32 as i32 as i64;
                self.cpu.b[a.index()] = (self.cpu.b[a.index()] as i64).wrapping_add(v) as u64 & M48;
            }
            Binary::Scanz { r, op } => {
                // An AS/400 addition (a C string scan); its semantics from the licensed
                // internal code's use: scan r(a) + 1 bytes at D2(B2) for a 0x00 byte; found at
                // offset p: byte register r(a) <- p, CC 0; not found: CC 1, r(a) unchanged.
                // The byte register is named as SC21 p.2-1 names them (r1 = R8's low byte).
                // Byte by byte: no access past the NUL.
                let (a, ad) = (r, self.ea_of(op));
                let n = self.rb(a) + 1;
                for j in 0..n {
                    if self.u8_(ad + j)? == 0 {
                        self.set_rb(a, j);
                        self.cpu.cc = Cc::new(0);
                        return Ok(());
                    }
                }
                self.cpu.cc = Cc::new(1);
            }
            Binary::Setb04i { high, op } => {
                // 5A e6 SETB04I X'ddd'(Bn) (this crate's name; an AS/400 addition, its semantics
                // from the licensed internal code's use): take a byte interlock, an atomic OR of
                // X'04' into the byte at the operand.  Registers and the CC are left alone: no
                // site reads the CC after it, and the holder releases the interlock with NBI
                // X'FB' (or overwrites the byte).  Every site has 0 in the high nibble.
                // Unexplained, so they stop the run: a nonzero high nibble, and the interlock
                // already held (whether the processor waits, retries or fails is unknown).
                if high.value() != 0 {
                    return Err(Fault::NotImpl(format!("5A e6 with high nibble {:X}", high.value())));
                }
                let ad = self.ea_of(op);
                let v = self.u8_(ad)?;
                if v & 0x04 != 0 {
                    return Err(Fault::NotImpl(format!(
                        "5A.6 contention: semantics unknown (the interlock at {ad:012X} is held, byte {v:02X})"
                    )));
                }
                self.w8(ad, v | 0x04)?;
            }
            Binary::Alhri { r, imm } => {
                let a = r;
                let v = self.logadd(self.r(a), imm.value() as u64, 16);
                self.set_r(a, v);
            }
            Binary::Clhri { r, imm } => self.cpu.cc = Cc::compare(self.r(r), imm.value() as u64),
            // 51 r,e,i16: AS/400 word immediate (an AS/400 addition; semantics from the licensed
            // internal code's use).
            // e6 LWI sign-extended: a negative step loaded this way must walk backward, where
            // zero-extended it would stride forward.  As NWI (e7) and CWI2 (e8), the
            // non-logical forms, sign-extend.
            Binary::Lwi { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                self.set_w(a, sx(i, 16) as u64 & M32);
            }
            // e4 ZERO-extended: adding +FFFF then shifting rounds a value up to 64 KB, where
            // sign-extended +FFFF would be -1 and the value would round DOWN.
            Binary::Awi { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                // AWI: add logical, the logical CC (0 zero, 1 not zero, plus 2 for a carry)
                let v = self.logadd(w, i, 32);
                self.set_w(a, v);
            }
            Binary::Sllw { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                let sh = (i >> 8) + 1;
                self.set_w(a, if sh >= 32 { 0 } else { w << sh });
            }
            Binary::Srlw { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                let sh = (i >> 8) + 1;
                self.set_w(a, if sh >= 32 { 0 } else { w >> sh });
            }
            // e5 CWI: zero-extended, logical (an immediate of 8000 is +32768)
            Binary::Cwi { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                self.wcmp(w, i as i64, Signedness::Logical)
            }
            // e8 CWI2 SIGNED with the immediate SIGN-extended: a compare against a negative
            // bound such as ED97 (-4713) must find positive values high; zero-extended
            // (+60823) every ordinary value would be low.
            Binary::Cwi2 { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                self.wcmp(w, sx(i, 16), Signedness::Signed)
            }
            // e7 NWI: W += sign-extended i16 (FFFF subtracts 1, FF00 subtracts 256).
            Binary::Nwi { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                let v = (w as i64 + sx(i, 16)) as u64 & M32;
                self.set_w(a, v);
                // The add sets the CC from the result's sign, as the word adds of
                // 91 eC/eE do: a count-down loop branches on it while the count stays positive.
                self.wsign(v);
            }
            // e9 LWIH: W -= i16 (zero-extended, logical).
            // It sets the logical CC as SLHR does, in our logsub numbering: 0 zero borrow
            // (cannot occur), 1 nonzero borrow, 2 zero no borrow, 3 nonzero no borrow.  A
            // length counted down by 0x100 so reads more than 256 left = 3, exactly 256 = 2,
            // less = 1.
            Binary::Lwih { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                let v = self.logsub(w, i, 32);
                self.set_w(a, v);
            }
            // eA SLLWR / eB SRLWR: W shifted left / right (logical) by the count in
            // R(i16 >> 12): the high nibble of the immediate names the count register.
            Binary::Sllwr { r, imm } | Binary::Srlwr { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                let e = if matches!(insn, Binary::Sllwr { .. }) { 0xA } else { 0xB };
                let n = self.r(Reg::new((i >> 12) as u8)) & 0xFFFF;
                let v = if n >= 32 { 0 } else if e == 0xA { w << n } else { w >> n };
                self.set_w(a, v & M32);
            }
            // eC SLWR: W shifted left by the count in R(i16 >> 12), like eA (the count register
            // in the immediate's high nibble).  Whether eC differs from eA on the right-hand
            // twin (eD: arithmetic? rotate?) is not documented.
            // SLWR / 51.D: shift left / right ARITHMETIC by R(i16 >> 12), CC by the sign (the
            // shift count register as eA/eB)
            Binary::Slwr { r, imm } | Binary::Sraw { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                let e = if matches!(insn, Binary::Slwr { .. }) { 0xC } else { 0xD };
                let n = self.r(Reg::new((i >> 12) as u8)) & 0xFFFF;
                let x = w as u32 as i32;
                let v = if e == 0xC {
                    if n >= 32 { 0 } else { ((x as u32) << n) as i32 }
                } else if n >= 32 {
                    x >> 31
                } else {
                    x >> n
                };
                let v = v as u32 as u64;
                self.set_w(a, v);
                self.wsign(v);
            }
            // e1 TWI: test byte (i16 >> 8) of W (0 = high, 3 = low) under the mask i16 & FF.  Read
            // as a 16-bit mask, 0380 could never be all ones in a word loaded from one byte.
            Binary::Twi { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                let b = (i >> 8) & 3;
                self.tm((w >> (8 * (3 - b))) & 0xFF, i & 0xFF);
            }
            // W += i16 pages, W a frame word: a page is 512 bytes in the frame-word unit
            Binary::AddPages { r, imm } => {
                let (a, i) = (r, imm.value() as u64);
                let w = self.w(a);
                self.set_w(a, w + ((i << 9) >> self.cpu.frame_word_shift()))
            }
            // ---- loads / stores
            Binary::Slhct { r, op } => {
                // SLHCT, SHIFT LEFT HALFWORD AND COUNT (SC21 p.10-357): the halfword op2 is
                // shifted left until a 1 bit leaves the leftmost position; the bits shifted out
                // -> byte register r1; a zero halfword: no shift, 0.  CC unchanged.
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u16_(ad)?;
                if v == 0 {
                    self.set_rb(a, 0);
                } else {
                    let n = 16 - (64 - v.leading_zeros() as u64) + 1;
                    self.w16(ad, (v << n) & 0xFFFF)?;
                    self.set_rb(a, n);
                }
            }
            Binary::Lb { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u8_(ad)?;
                self.set_rb(a, v);
            }
            Binary::Stb { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                self.w8(ad, self.rb(a))?;
            }
            Binary::Lh { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u16_(ad)?;
                self.set_r(a, v);
            }
            Binary::Sth { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                self.w16(ad, self.r(a))?;
            }
            Binary::L { b, op } => {
                let (a, ad) = (b, self.ea_of(op));
                self.cpu.b[a.index()] = self.a6(ad)?;
            }
            Binary::St { b, op } => {
                let (a, ad) = (b, self.ea_of(op));
                self.w48(ad, self.cpu.b[a.index()])?;
            }
            Binary::Lm { b, n, op } => {
                let (a, k, ad) = (b, n.value() as usize, self.ea_of(op));
                for j in 0..=k {
                    self.cpu.b[a.offset(j).index()] = self.a6(ad + 6 * j as u64)?;
                }
            }
            Binary::Stm { b, n, op } => {
                let (a, k, ad) = (b, n.value() as usize, self.ea_of(op));
                let mut v = Vec::with_capacity(6 * (k + 1));
                for j in 0..=k {
                    v.extend_from_slice(&self.cpu.b[a.offset(j).index()].to_be_bytes()[2..]);
                }
                self.wr(ad, &v)?;
            }
            Binary::Lmh { r, n, op } => {
                let (a, k, ad) = (r, n.value() as usize, self.ea_of(op));
                for j in 0..=k {
                    let v = self.u16_(ad + 2 * j as u64)?;
                    self.set_r(a.offset(j), v);
                }
            }
            Binary::Stmh { r, n, op } => {
                let (a, k, ad) = (r, n.value() as usize, self.ea_of(op));
                for j in 0..=k {
                    self.w16(ad + 2 * j as u64, self.r(a.offset(j)))?;
                }
            }
            Binary::Lmb { r, n, op } => {
                let (a, k, ad) = (r, n.value() as usize, self.ea_of(op));
                for j in 0..=k {
                    let v = self.u8_(ad + j as u64)?;
                    self.set_rb(a.offset(j), v);
                }
            }
            Binary::Stmb { r, n, op } => {
                let (a, k, ad) = (r, n.value() as usize, self.ea_of(op));
                for j in 0..=k {
                    self.w8(ad + j as u64, self.rb(a.offset(j)))?;
                }
            }
            Binary::Lw3 { w, op } => {
                // W <- 3 bytes
                let (a, ad) = (w, self.ea_of(op));
                let b = self.rd(ad, 3)?;
                self.set_w(a, (b[0] as u64) << 16 | (b[1] as u64) << 8 | b[2] as u64);
            }
            Binary::Stw3 { w, op } => {
                // 3 bytes <- W
                let (a, ad) = (w, self.ea_of(op));
                let w = self.w(a);
                self.wr(ad, &[(w >> 16) as u8, (w >> 8) as u8, w as u8])?;
            }
            Binary::Alh { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let m = self.u16_(ad)?;
                let v = self.logadd(self.r(a), m, 16);
                self.set_r(a, v);
            }
            Binary::Clh { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                self.cpu.cc = Cc::compare(self.r(a), self.u16_(ad)?);
            }
            // ---- storage-immediate
            Binary::Trim { op, byte } => {
                // TRIM (SC21-9037 p.10-427): R15 = the untrimmed length of the string at
                // op1; while the last byte equals I2, R15 -= 1.  Negative R15: specification.
                // No condition code.
                let (i, ad) = (byte.value(), self.ea_of(op));
                let mut n = self.r(Reg::new(15)) as u16 as i16;
                if n < 0 {
                    return prog(0x18, "specification (TRIM length negative)".into());
                }
                while n > 0 && self.u8_(ad + n as u64 - 1)? == i as u64 {
                    n -= 1;
                }
                self.set_r(Reg::new(15), n as u64);
            }
            Binary::Mvbi { op, imm } => {
                let (i, ad) = (imm.value(), self.ea_of(op));
                self.w8(ad, i as u64)?;
            }
            Binary::Nbi { op, imm } | Binary::Obi { op, imm } | Binary::Xbi { op, imm } => {
                let (i, ad) = (imm.value(), self.ea_of(op));
                let m = self.u8_(ad)?;
                let v = match insn {
                    Binary::Nbi { .. } => m & i as u64,
                    Binary::Obi { .. } => m | i as u64,
                    _ => m ^ i as u64,
                };
                self.w8(ad, v)?;
                self.cpu.cc = Cc::new((v != 0) as u8);
            }
            Binary::Clbi { op, imm } => {
                let (i, ad) = (imm.value(), self.ea_of(op));
                self.cpu.cc = Cc::compare(self.u8_(ad)?, i as u64);
            }
            Binary::Tmbi { op, imm } => {
                let (i, ad) = (imm.value(), self.ea_of(op));
                let v = self.u8_(ad)?;
                self.tm(v, i as u64);
            }
            Binary::Lmfc { .. } | Binary::Stmfc { .. } => {
                // 80 e6 LMFC / e7 STMFC X'xxx'(Bn), load / store machine facility control
                // (this crate's names).  Read as a save/restore pair of processor state we do not
                // model: the area STMFC stores is read back only by LMFC, so both leave storage
                // and state alone.  The area's format is not documented.
                return Ok(());
            }
            Binary::Setca { w, select } | Binary::Lca { w, select } => {
                let (a, e) = (w, if matches!(insn, Binary::Setca { .. }) { 8 } else { 9 });
                // 80 e8 SETCA / e9 LCA Wn,X'x' (this crate's names; an AS/400 addition, its
                // semantics from the licensed internal code's use): set / OR-load the selected
                // fields of a computational-attributes word.  Nothing else reads it (floating
                // point is not modelled).
                let m = ca_mask(select.value());
                if e == 8 {
                    self.cpu.ca = (self.cpu.ca & !m) | (self.w(a) as u32 & m);
                } else {
                    let v = self.w(a) | (self.cpu.ca & m) as u64;
                    self.set_w(a, v);
                }
                return Ok(());
            }
            Binary::Lccb { r, .. } => {
                // 80 eA LCCB r,X'xxx'(Bn) (this crate's name; an AS/400 addition, its semantics
                // from the licensed internal code's use): byte register r <- the condition code
                // as one bit of four, the TDE status word's form (CC 0 = 8 ... CC 3 = 1).  The
                // storage operand is not read; the CC is unchanged; no exception.
                self.set_rb(r, self.cpu.cc.to_status() as u64);
                return Ok(());
            }
            // S/38 Fig.B-2: 80 e0 AH, e1 SH, e2 CH, e3 OH, e4 NH, e5 XH
            Binary::Ah { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = sx(self.r(a), 16) + sx(self.u16_(ad)?, 16);
                let r = self.arith(v, 16);
                self.set_r(a, r);
                self.overflow16(v, "AH")?;
            }
            Binary::Sh { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = sx(self.r(a), 16) - sx(self.u16_(ad)?, 16);
                let r = self.arith(v, 16);
                self.set_r(a, r);
                self.overflow16(v, "SH")?;
            }
            Binary::Ch { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u16_(ad)?;
                self.cpu.cc = Cc::compare(sx(self.r(a), 16), sx(v, 16))
            }
            Binary::Oh { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u16_(ad)?;
                self.hlogic(a, self.r(a) | v)
            }
            Binary::Nh { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u16_(ad)?;
                self.hlogic(a, self.r(a) & v)
            }
            Binary::Xh { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u16_(ad)?;
                self.hlogic(a, self.r(a) ^ v)
            }
            // S/38 Fig.B-2: 71 e0 SLB, e1 ALB, e2 CLB
            Binary::Slb { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u8_(ad)?;
                let r = self.logsub(self.rb(a), v, 8);
                self.set_rb(a, r);
            }
            Binary::Alb { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u8_(ad)?;
                let r = self.logadd(self.rb(a), v, 8);
                self.set_rb(a, r);
            }
            Binary::Clb { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u8_(ad)?;
                self.cpu.cc = Cc::compare(self.rb(a), v)
            }
            // S/38 79: e0 OB, e1 NB, e2 XB
            Binary::Ob { r, op } | Binary::Nb { r, op } | Binary::Xb { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                let v = self.u8_(ad)?;
                let r = match insn {
                    Binary::Ob { .. } => self.rb(a) | v,
                    Binary::Nb { .. } => self.rb(a) & v,
                    _ => self.rb(a) ^ v,
                };
                self.bytelogic(a, r);
            }
            Binary::Mvhi { op, imm } => {
                let (ad, i) = (self.ea_of(op), imm.value() as u64);
                self.w16(ad, i)?;
            }
            Binary::Alhi { op, imm } => {
                let (ad, i) = (self.ea_of(op), imm.value() as u64);
                let m = self.u16_(ad)?;
                let v = self.logadd(m, i, 16);
                self.w16(ad, v)?;
            }
            Binary::Ahi { op, imm } => {
                let (ad, i) = (self.ea_of(op), imm.value() as u64);
                let v = sx(self.u16_(ad)?, 16) + sx(i, 16);
                let r = self.arith(v, 16);
                self.w16(ad, r)?;
                // The CC is the sign the sum would have had, overflow or not (SC21-9037-03
                // p.10-6), on both machines: the AS/400's handler is one halfword-add word in
                // the arithmetic CC mode, as AH's and AHR's are (HLIC 80840400 0D00, 1C00, 0900).
                self.overflow16(v, "AHI")?;
            }
            Binary::Chi { op, imm } => {
                let (ad, i) = (self.ea_of(op), imm.value() as u64);
                self.cpu.cc = Cc::compare(sx(self.u16_(ad)?, 16), sx(i, 16));
            }
            Binary::Clhi { op, imm } => {
                let (ad, i) = (self.ea_of(op), imm.value() as u64);
                self.cpu.cc = Cc::compare(self.u16_(ad)?, i);
            }
            Binary::Mvwi { op, imm } => {
                let (ad, i) = (self.ea_of(op), imm.value() as u64);
                // sign-extended i16 (FFFF stores -1)
                self.w32(ad, sx(i, 16) as u64 & M32)?;
            }
            Binary::Awis { op, imm } => {
                let (ad, i) = (self.ea_of(op), imm.value() as u64);
                let v = (self.u32_(ad)? as i64 + sx(i, 16)) as u64 & M32;
                self.w32(ad, v)?;
                self.wsign(v);
            }
            Binary::Cwis { op, imm } => {
                let (ad, i) = (self.ea_of(op), imm.value() as u64);
                let v = self.u32_(ad)?;
                self.wcmp(v, sx(i, 16), Signedness::Signed);
            }
            Binary::Lwi32 { w, imm } => {
                self.set_w(w, imm.value() as u64);
            }
            Binary::Ixw { b, op, imm } => {
                let (r, ad, i) = (b, self.ea_of(op), imm.value() as u64);
                // B(r) += (word - 1) * i16: a 1-BASED index, like CSA (SC21 p.10-94) and the
                // 8A/8B forms (an index equal to the count is the last entry).  The word is a
                // signed binary index, and unlike CSA no zero check: the MI translator emits IXW
                // for an unchecked array subscript, so index 0 is the entry before the first
                // (OS/400 V3R1's QWCSCVDR indexes its month table by the month of a null date,
                // 00, and must read the halfword before the table, not fault 8 GB away).
                let v = self.u32_(ad)? as i32 as i64;
                let step = (v - 1).wrapping_mul(i as i64) as u64;
                self.cpu.b[r.index()] = self.cpu.b[r.index()].wrapping_add(step) & M48;
            }
            Binary::Mvz { op1, op2 } => {
                // An AS/400 addition (a string copy); its semantics from the licensed internal
                // code's use: up to 256 bytes from op2 to op1, byte by byte, stopping after a
                // 0x00 byte is moved (CC 0); 256 moved and no zero byte: CC 1.
                let a1 = self.ea_of(op1);
                let a2 = self.ea_of(op2);
                for j in 0..0x100u64 {
                    let v = self.u8_(a2 + j)?;
                    self.w8(a1 + j, v)?;
                    if v == 0 {
                        self.cpu.cc = Cc::new(0);
                        return Ok(());
                    }
                }
                self.cpu.cc = Cc::new(1);
            }
            Binary::Mvcatr { r, op1, op2 } => {
                // MVCATR (A1.5, this crate's name): MVCAT with the length in a register, as
                // MVCR (DB) takes it: byte register r (r0/r1 = R8's bytes .. rE/rF = RF's) + 1.
                // An AS/400 addition; its semantics from the licensed internal code's use (the
                // tag-preserving counterpart of MVCR).
                let a1 = self.ea_of(op1);
                let a2 = self.ea_of(op2);
                let n = self.rb(r) + 1;
                self.move_with_tags(a1, a2, n)?;
            }
            Binary::Cnt { op1, op2 } => {
                // CNT, compare null-terminated (A1.4, this crate's name; a C string compare, an
                // AS/400 addition with its semantics from the licensed internal code's use):
                // byte by byte, at most 256 bytes, logical.  CC 0 = equal through a zero byte,
                // 1 = op1 low, 2 = op1 high, 3 = 256 equal bytes and no zero byte.
                let a1 = self.ea_of(op1);
                let a2 = self.ea_of(op2);
                self.cpu.cc = Cc::new(3);
                for j in 0..0x100u64 {
                    let (p, q) = (self.u8_(a1 + j)?, self.u8_(a2 + j)?);
                    if p != q {
                        self.cpu.cc = Cc::new(if p < q { 1 } else { 2 });
                        return Ok(());
                    }
                    if p == 0 {
                        self.cpu.cc = Cc::new(0);
                        return Ok(());
                    }
                }
            }
            Binary::Cptr { op1, op2 } => {
                // CPTR, compare pointers (A1.6, this crate's name; an AS/400 addition, its
                // semantics from the licensed internal code's use): a C pointer comparison of
                // two space pointers (STST's layout: type in byte 0, SID extender in bytes 8-9,
                // the address in bytes A-F).  The 8 bytes 8-F (extender + address) are compared
                // as an unsigned number, CC 0 equal, 1 op1 low, 2 op1 high.
                let a1 = self.ea_of(op1);
                let a2 = self.ea_of(op2);
                if (a1.bits() | a2.bits()) & 15 != 0 {
                    return Err(Fault::NotImpl(format!("A1 06 CPTR on a quadword not aligned ({a1:012X}, {a2:012X})")));
                }
                let (p, q) = (self.rd(a1, 16)?, self.rd(a2, 16)?);
                self.cpu.cc = Cc::new(match p[8..].cmp(&q[8..]) {
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Less => 1,
                    std::cmp::Ordering::Greater => 2,
                });
            }
            Binary::Mvbip { op, fill, len } => {
                // MVBIP (SI format, SC21 p.10-271)
                let ad = self.ea_of(op);
                let v = vec![fill.value(); len.byte() as usize + 1];
                self.wr(ad, &v)?;
            }
            // ---- storage-storage
            Binary::Mws { op1, op2 } => {
                // MWS (SC21 p.10-288): op1 (8) <- word(op1+4) * word(op2), signed
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let v = sx(self.u32_(a1 + 4)?, 32) as i128 * sx(self.u32_(a2)?, 32) as i128;
                self.wr(a1, &(v as u64).to_be_bytes())?;
            }
            Binary::Mhs { op1, op2 } => {
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let v = sx(self.u16_(a1 + 2)?, 16) * sx(self.u16_(a2)?, 16);
                self.w32(a1, v as u64)?;
            }
            Binary::Dws { op1, op2 } => {
                // DWS: by analogy with DHS (SC21 p.10-170)
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let d = self.rd(a1, 8)?;
                let dvd = i64::from_be_bytes(d.try_into().unwrap()) as i128;
                let dvs = sx(self.u32_(a2)?, 32) as i128;
                let (r, q) = Self::div(dvd, dvs, 32)?;
                self.w32(a1, r as u64)?;
                self.w32(a1 + 4, q as u64)?;
            }
            Binary::Mlws { op1, op2 } => {
                // MLWS (EC e1): MWS on unsigned words.  The doubleword at op1 <- the word at
                // op1+4 times the word at op2, both unsigned; op1's first word is not read.  The
                // product always fits the doubleword; the CC is unchanged.
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let v = self.u32_(a1 + 4)? * self.u32_(a2)?;
                self.wr(a1, &v.to_be_bytes())?;
            }
            Binary::Dlws { op1, op2 } => {
                // DLWS (ED e1): DWS on unsigned operands.  The doubleword at op1 divided by the
                // word at op2: the remainder to op1's first word, the quotient to its second.  A
                // zero divisor, or a quotient that does not fit a word, is binary divide
                // exception 22, suppressed (op1 unchanged), as for every binary divide (SC21
                // p.2-20).  The CC is unchanged.
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let d = self.rd(a1, 8)?;
                let dvd = u64::from_be_bytes(d.try_into().unwrap());
                let dvs = self.u32_(a2)?;
                if dvs == 0 {
                    return prog(0x22, "binary divide (ED e1 by zero)".into());
                }
                let q = dvd / dvs;
                if q > M32 {
                    return prog(0x22, "binary divide (ED e1 quotient overflow)".into());
                }
                self.w32(a1, dvd % dvs)?;
                self.w32(a1 + 4, q)?;
            }
            Binary::Dhs { op1, op2 } => {
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let dvd = sx(self.u32_(a1)?, 32) as i128;
                let dvs = sx(self.u16_(a2)?, 16) as i128;
                let (r, q) = Self::div(dvd, dvs, 16)?;
                self.w16(a1, r as u64)?;
                self.w16(a1 + 2, q as u64)?;
            }
            // ---- 91 r,e,D2(B2): S/38 SLH and the AS/400 word register-storage group
            Binary::Slh { r, op } => {
                let (a, ad) = (r, self.ea_of(op));
                // SLH (S/38)
                let m = self.u16_(ad)?;
                let v = self.logsub(self.r(a), m, 16);
                self.set_r(a, v);
            }
            Binary::Lw { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                let v = self.u32_(ad)?;
                self.set_w(a, v);
            }
            Binary::Stw { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                self.w32(ad, self.w(a))?
            }
            Binary::Cw { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                let v = self.u32_(ad)?;
                self.wcmp(self.w(a), v as i64, Signedness::Logical);
            }
            Binary::Cw2 { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                let v = self.u32_(ad)?;
                self.wcmp(self.w(a), v as i64, Signedness::Signed);
            }
            // 91.C AW and 91.E SW add / subtract LOGICAL (the logical CC: 0 zero, 1 not zero,
            // plus 2 for a carry); 91.D AWN and 91.F SWN add / subtract signed (CC 0 zero,
            // 1 negative, 2 positive, 3 overflow).
            Binary::Aw { w, op } | Binary::Sw { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                let e = if matches!(insn, Binary::Aw { .. }) { 0xC } else { 0xE };
                let m = self.u32_(ad)?;
                let v = if e == 0xC { self.logadd(self.w(a), m, 32) } else { self.logsub(self.w(a), m, 32) };
                self.set_w(a, v);
            }
            Binary::Awn { w, op } | Binary::Swn { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                let e = if matches!(insn, Binary::Awn { .. }) { 0xD } else { 0xF };
                let m = self.u32_(ad)?;
                let (x, y) = (sx(self.w(a), 32), sx(m, 32));
                let v = self.arith(if e == 0xD { x + y } else { x - y }, 32);
                self.set_w(a, v);
            }
            Binary::Mw { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                let m = self.u32_(ad)?;
                self.set_w(a, self.w(a).wrapping_mul(m));
            }
            Binary::DivideWord { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                // W <- W / word, the QUOTIENT (an AS/400 addition; its semantics from the
                // licensed internal code's use).  DWS leaves the remainder in its first word
                // (as DHS, SC21 p.10-170); this register form keeps the quotient alone.
                // SIGNED, as DHS/DWS (SC21 p.10-170): the quotient is consumed as a signed
                // word.  A zero divisor or a quotient that exceeds the word (the most negative
                // word divided by -1) is binary divide exception 22, suppressed, as for every
                // binary divide (SC21 p.2-20).
                let d = self.u32_(ad)?;
                let (dvd, dvs) = (sx(self.w(a), 32), sx(d, 32));
                if dvs == 0 {
                    return prog(0x22, "binary divide (91 e7 by zero)".into());
                }
                let q = dvd / dvs;
                if !(-0x8000_0000..=0x7FFF_FFFF).contains(&q) {
                    return prog(0x22, "binary divide (91 e7 quotient overflow)".into());
                }
                self.set_w(a, q as u64 & M32);
            }
            Binary::Lhw { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                // LHW (91.5): the halfword SIGN-EXTENDED into W(r), so a negative halfword
                // (a negative return code, say) stays negative as a word.
                let v = self.u16_(ad)?;
                let v = ((v as u16 as i16) as i32 as u32) as u64;
                self.set_w(a, v);
            }
            Binary::Ow { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                // OR a storage word into W(r); CC as e2 (0 zero, 1 not).  e2 is AND
                // and e4 EXCLUSIVE-OR, so e3 = OR is the S/38 order N, O, X (NBR 18, OBR 19,
                // XBR 1A).
                let v = self.w(a) | self.u32_(ad)?;
                self.set_w(a, v);
                self.cpu.cc = Cc::new(if v == 0 { 0 } else { 1 });
            }
            Binary::Nw { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                // AND a storage word into W(r); CC 0 zero, 1 not (as S/38's logical
                // ANDs).
                let v = self.w(a) & self.u32_(ad)?;
                self.set_w(a, v);
                self.cpu.cc = Cc::new(if v == 0 { 0 } else { 1 });
            }
            Binary::Xw { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                // EXCLUSIVE-OR a storage word into W(r); CC as e2 (0 zero, 1 not).  XOR of
                // two equal words is zero, so a multi-word compare can XOR each pair and OR
                // the results.
                let v = self.w(a) ^ self.u32_(ad)?;
                self.set_w(a, v);
                self.cpu.cc = Cc::new(if v == 0 { 0 } else { 1 });
            }
            Binary::Ssca { op1, op2, controls } => {
                // SSCA, STORE AND SET COMPUTATIONAL ATTRIBUTES (SC21-9037 p.10-365..367):
                // 'BE B3 8 B1D1 B2D2'; every operand is 5 bytes: exception mask (2), exception
                // occurrence (2), computational mode (1, bits 1-2 = rounding).  The task's are TDE
                // +14..15 (mask), +1C..1D (occurrence) and +A0 (rounding, bits 1-2) (SC21 ch.5 TDE),
                // their floating-point bits 10-14 (0x003E) only.  Op1 always receives the current
                // attributes; op2 (absent when D2/B2 = 0) sets them, through the controls at B(B3)
                // when B3 != 0 (1 = set from op2); when they are altered and the ICB at B(3) has
                // +06 bit 7 on and +A9 bit 0 off, the old ones go to ICB +E0 and +A9 bit 0 is set.
                // CC not changed.
                const FP: u64 = 0x003E;
                let t = self.task();
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let b3 = controls;
                let mask = (((self.m8(t + 0x14) as u64) << 8) | (self.m8(t + 0x15) as u64)) & FP;
                let occ = (((self.m8(t + 0x1C) as u64) << 8) | (self.m8(t + 0x1D) as u64)) & FP;
                let mode = (self.m8(t + 0xA0) as u64) & 0x60;
                let old = [(mask >> 8) as u8, mask as u8, (occ >> 8) as u8, occ as u8, mode as u8];
                self.wr(a1, &old)?;
                if op2.bits() != 0 {
                    let src = self.rd(a2, 5)?;
                    let ctl = if b3 != Reg::new(0) { self.rd(self.cpu.va(b3), 5)? } else { vec![0xFF; 5] };
                    if ctl[4] & 0x60 != 0 && ctl[4] & 0x60 != 0x60 {
                        return prog(0x18, "SSCA rounding-mode controls mixed (specification)".into());
                    }
                    let h = |b: &[u8], k: usize| ((b[k] as u64) << 8) | b[k + 1] as u64;
                    let (cm, co) = (h(&ctl, 0) & FP, h(&ctl, 2) & FP);
                    let nmask = (mask & !cm) | (h(&src, 0) & cm);
                    let nocc = (occ & !co) | (h(&src, 2) & co);
                    let nmode = (mode & !(ctl[4] as u64 & 0x60)) | (src[4] as u64 & ctl[4] as u64 & 0x60);
                    let icb = self.cpu.va(Reg::new(3));
                    if self.u8_(icb + 6)? & 0x01 != 0 && self.u8_(icb + 0xA9)? & 0x80 == 0 {
                        self.wr(icb + 0xE0, &old)?;
                        let v = self.u8_(icb + 0xA9)? | 0x80;
                        self.w8(icb + 0xA9, v)?;
                    }
                    let m14 = ((self.m8(t + 0x14) as u64) & !((FP >> 8) & 0xFF)) | (nmask >> 8);
                    let m15 = ((self.m8(t + 0x15) as u64) & !(FP & 0xFF)) | (nmask & 0xFF);
                    let o1c = ((self.m8(t + 0x1C) as u64) & !((FP >> 8) & 0xFF)) | (nocc >> 8);
                    let o1d = ((self.m8(t + 0x1D) as u64) & !(FP & 0xFF)) | (nocc & 0xFF);
                    let a0 = ((self.m8(t + 0xA0) as u64) & !0x60) | nmode;
                    self.put_noted(t + 0x14, &[m14 as u8, m15 as u8]);
                    self.put_noted(t + 0x1C, &[o1c as u8, o1d as u8]);
                    self.put_noted(t + 0xA0, &[a0 as u8]);
                }
            }
            // BE e0-e2 (AHSPOI, AHSPO, AFSPO) are pointer instructions (pointer.rs).  AS/400 e9
            // (an AS/400 addition, its semantics from the licensed internal code's use): COMPARE
            // AND SWAP BYTE 'BE 09 r1r3 00 D2(B2)'; eA/eB halfword/word by analogy (tentative)
            Binary::CompareAndSwapByte { r1, r3, op } => {
                let (r1, r3, ad) = (r1, r3, self.ea_of(op));
                let v = self.u8_(ad)?;
                if v == self.rb(r1) {
                    self.w8(ad, self.rb(r3))?;
                    self.cpu.cc = Cc::new(0);
                } else {
                    self.set_rb(r1, v);
                    self.cpu.cc = Cc::new(1);
                }
            }
            Binary::CompareAndSwapHalfword { r1, r3, op } => {
                let ad = self.ea_of(op);
                self.compare_and_swap_halfword(r1, r3, ad)?;
            }
            Binary::Csh { r1, r3, op } => {
                // CSH, COMPARE AND SWAP HALFWORD (SC21-9037 p.10-52): the second operand off a
                // halfword boundary is a specification exception, the operation suppressed.
                let ad = self.ea_of(op);
                if ad.bits() & 1 != 0 {
                    return prog(0x18, format!("specification (CSH operand {ad:012X} not halfword aligned)"));
                }
                self.compare_and_swap_halfword(r1, r3, ad)?;
            }
            Binary::CompareAndSwapWord { w1, w3, op } => {
                let (r1, r3, ad) = (w1, w3, self.ea_of(op));
                let v = self.u32_(ad)?;
                if v == self.w(r1) {
                    self.w32(ad, self.w(r3))?;
                    self.cpu.cc = Cc::new(0);
                } else {
                    self.set_w(r1, v);
                    self.cpu.cc = Cc::new(1);
                }
            }
            Binary::CompareAndSwapDoubleword { b1, b3, op } => {
                let (r1, r3, ad) = (b1, b3, self.ea_of(op));
                // COMPARE AND SWAP DOUBLEWORD, the e9/eA/eB series doubled (1, 2, 4,
                // 8 bytes): an 8-byte field holding a 6-byte address right-aligned, so a field
                // cleared by a 6-byte store at +2 compares as free (a 6-byte swap at +0 would
                // leave two bytes behind).
                let v = u64::from_be_bytes(self.rd(ad, 8)?.try_into().unwrap());
                if v == self.cpu.b[r1.index()] & M48 {
                    self.wr(ad, &(self.cpu.b[r3.index()] & M48).to_be_bytes())?;
                    self.cpu.cc = Cc::new(0);
                } else {
                    self.cpu.b[r1.index()] = v & M48;
                    self.cpu.cc = Cc::new(1);
                }
            }
            // AS/400 79 e6 multiply by a storage word, e7 W(r1) / W(r2) with r2 in the B2 field
            // (AS/400 additions; semantics from the licensed internal code's use)
            Binary::DivideWordRegister { w1, w2 } => {
                // W(r1) <- W(r1) / W(r2), the quotient, UNSIGNED: nothing yet distinguishes a
                // signed from a logical quotient for this form, so the logical reading is
                // kept.  A zero divisor is binary divide exception 22, suppressed (SC21 p.2-20).
                let a = w1;
                let d = self.w(w2);
                if d == 0 {
                    return prog(0x22, "binary divide (79 e7)".into());
                }
                self.set_w(a, self.w(a) / d);
            }
            Binary::MultiplyWordAt { w, op } => {
                let (a, ad) = (w, self.ea_of(op));
                let m = self.u32_(ad)?;
                self.set_w(a, self.w(a).wrapping_mul(m));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NoBus, VR};
    use super::*;
    use crate::address::VirtualAddress;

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

    /// `5A e6` SETB04I: a free interlock is taken (bit X'04' ORed into the byte, the other bits,
    /// the registers and the CC kept); a held one, or a nonzero high nibble, stops the run with
    /// the byte unchanged.
    #[test]
    fn setb04i_takes_a_free_byte_interlock_and_stops_on_a_held_one() {
        let mut c = sys(0);
        c.cpu.b[0xD] = VR | 0x20060;
        c.cpu.mem.bytes[0x20060] = 0x40;
        c.cpu.cc = Cc::new(1);
        let i = [0x5A, 0x06, 0xD0, 0x00]; // SETB04I 0,000(BD)
        c.execute(0x5A, &i).unwrap();
        assert_eq!(c.cpu.mem.bytes[0x20060], 0x44, "40 -> 44");
        assert_eq!(c.cpu.cc.bits(), 1, "the CC is kept");
        assert_eq!(c.cpu.b[0xD], VR | 0x20060, "the base register is kept");
        assert_eq!(c.cpu.mem.bytes[0x20061], 0, "only the one byte is written");
        match c.execute(0x5A, &i) {
            Err(Fault::NotImpl(t)) => {
                assert!(t.starts_with("5A.6 contention: semantics unknown"), "{t}");
                assert!(t.contains("byte 44"), "{t}");
            }
            r => panic!("a held interlock: {}", if r.is_ok() { "taken again" } else { "stopped otherwise" }),
        }
        assert_eq!(c.cpu.mem.bytes[0x20060], 0x44, "a held interlock is not written");
        c.cpu.mem.bytes[0x20060] = 0x40;
        match c.execute(0x5A, &[0x5A, 0x16, 0xD0, 0x00]) {
            Err(Fault::NotImpl(t)) => assert_eq!(t, "5A e6 with high nibble 1"),
            r => panic!("high nibble 1: {}", if r.is_ok() { "executed" } else { "stopped otherwise" }),
        }
        assert_eq!(c.cpu.mem.bytes[0x20060], 0x40, "not written under an unknown high nibble");
    }

    /// CPTR (A1 06): two space pointers in STST's layout compared by bytes 8-F.
    #[test]
    fn cptr_compares_the_extender_and_address_of_two_pointers() {
        let mut c = sys(0);
        let ptr = |c: &mut SysImpi<NoBus>, at: usize, ty: u8, va: u64| {
            c.cpu.mem.bytes[at..at + 16].fill(0);
            c.cpu.mem.bytes[at] = ty;
            c.cpu.mem.bytes[at + 8..at + 10].copy_from_slice(&1u16.to_be_bytes());
            c.cpu.mem.bytes[at + 10..at + 16].copy_from_slice(&va.to_be_bytes()[2..]);
        };
        c.cpu.b[5] = VR | 0x20000;
        c.cpu.b[3] = VR | 0x20000;
        let i = [0xA1, 0x06, 0x50, 0x00, 0x30, 0x10]; // CPTR 000(B5),010(B3)
        ptr(&mut c, 0x20000, 0x80, 0xC000_0D00_3D50);
        ptr(&mut c, 0x20010, 0x80, 0xC000_0D00_3D50);
        c.execute(0xA1, &i).unwrap();
        assert_eq!(c.cpu.cc.bits(), 0, "equal");
        ptr(&mut c, 0x20010, 0x80, 0xC000_0D00_3D60);
        c.execute(0xA1, &i).unwrap();
        assert_eq!(c.cpu.cc.bits(), 1, "op1 low");
        ptr(&mut c, 0x20010, 0x80, 0xC000_0D00_3D40);
        c.execute(0xA1, &i).unwrap();
        assert_eq!(c.cpu.cc.bits(), 2, "op1 high");
        // a different type byte with the same address: equal (bytes 8-F are compared)
        ptr(&mut c, 0x20010, 0x00, 0xC000_0D00_3D50);
        c.execute(0xA1, &i).unwrap();
        assert_eq!(c.cpu.cc.bits(), 0);
        // a null (all-zero) operand is lower than any pointer
        c.cpu.mem.bytes[0x20010..0x20020].fill(0);
        c.execute(0xA1, &i).unwrap();
        assert_eq!(c.cpu.cc.bits(), 2);
    }

    /// IXW (A1 rD): a signed, 1-based word index; index 0 (an unchecked MI subscript) steps
    /// back one entry and stays in the segment.
    #[test]
    fn ixw_takes_a_signed_one_based_index() {
        let mut c = sys(0);
        let i = [0xA1, 0xFD, 0x20, 0x98, 0x00, 0x02]; // IXW BF,098(B2),0002
        c.cpu.b[2] = VR | 0x20000;
        let run = |c: &mut SysImpi<NoBus>, word: u32| {
            c.cpu.mem.bytes[0x20098..0x2009C].copy_from_slice(&word.to_be_bytes());
            c.cpu.b[15] = 0xC002_6601_4FC6;
            c.execute(0xA1, &i).unwrap();
            c.cpu.b[15]
        };
        assert_eq!(run(&mut c, 1), 0xC002_6601_4FC6, "the first entry");
        assert_eq!(run(&mut c, 12), 0xC002_6601_4FDC, "the twelfth");
        assert_eq!(run(&mut c, 0), 0xC002_6601_4FC4, "index 0: the entry before, same segment");
        assert_eq!(run(&mut c, 0xFFFF_FFFF), 0xC002_6601_4FC2, "index -1");
    }

    /// The doubleword at real `at`, big-endian.
    fn dw(c: &SysImpi<NoBus>, at: usize) -> u64 {
        u64::from_be_bytes(c.cpu.mem.bytes[at..at + 8].try_into().unwrap())
    }

    /// Store the doubleword `v` at real `at`.
    fn set_dw(c: &mut SysImpi<NoBus>, at: usize, v: u64) {
        c.cpu.mem.bytes[at..at + 8].copy_from_slice(&v.to_be_bytes());
    }

    /// Store the word `v` at real `at`.
    fn set_word(c: &mut SysImpi<NoBus>, at: usize, v: u32) {
        c.cpu.mem.bytes[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }

    /// `EC e1` MLWS: the word at op1+4 times the word at op2, both unsigned, into the
    /// doubleword at op1; op1's first word is not read and the CC does not change.  `EC e0` MWS
    /// on the same bytes multiplies signed.
    #[test]
    fn mlws_multiplies_two_unsigned_words_into_the_doubleword() {
        let mut c = sys(0);
        c.cpu.b[3] = VR | 0x20000;
        let mlws = [0xEC, 0x01, 0x30, 0x88, 0x30, 0x90]; // MLWS 088(B3),090(B3)
        let mws = [0xEC, 0x00, 0x30, 0x88, 0x30, 0x90]; // MWS  088(B3),090(B3)
        // op1's first word, its second, op2, the product logical, the product signed
        for (hi, lo, m, logical, signed) in [
            (0u32, 7u32, 9u32, 63u64, 63u64),
            (0xDEAD_BEEF, 0xFFFF_FFFF, 2, 0x1_FFFF_FFFE, 0xFFFF_FFFF_FFFF_FFFE),
            (0, 0xFFFF_FFFF, 0xFFFF_FFFF, 0xFFFF_FFFE_0000_0001, 1),
            (0, 0x8000_0000, 0x8000_0000, 0x4000_0000_0000_0000, 0x4000_0000_0000_0000),
            (0x1234_5678, 0x8000_0000, 3, 0x1_8000_0000, 0xFFFF_FFFE_8000_0000),
            (0, 0x1234_5678, 0, 0, 0),
        ] {
            for (insn, want) in [(mlws, logical), (mws, signed)] {
                set_word(&mut c, 0x20088, hi);
                set_word(&mut c, 0x2008C, lo);
                set_word(&mut c, 0x20090, m);
                c.cpu.cc = Cc::new(3);
                c.execute(0xEC, &insn).unwrap();
                assert_eq!(dw(&c, 0x20088), want, "{:02X}: {hi:X}:{lo:X} * {m:X}", insn[1]);
                assert_eq!(c.cpu.cc.bits(), 3, "CC unchanged");
                assert_eq!(c.cpu.mem.bytes[0x20090..0x20094], m.to_be_bytes(), "op2 unchanged");
            }
        }
    }

    /// MLWS scales a 32-bit hash into a bucket number: the product's first word is the hash
    /// taken as a fraction times the bucket count, so it must be unsigned (a hash with its top bit
    /// on would give a negative bucket signed).  op1's first word holds the previous product.
    #[test]
    fn mlws_scales_a_hash_with_its_top_bit_on_into_a_bucket() {
        let mut c = sys(0);
        c.cpu.b[3] = VR | 0x20000;
        let mlws = [0xEC, 0x01, 0x3C, 0xE8, 0x31, 0x20]; // MLWS CE8(B3),120(B3)
        set_word(&mut c, 0x20120, 0x59B); // 1435 buckets
        for (stale, hash, bucket) in [(0u32, 0x9BA1_FCCCu32, 0x368u32), (0xFFFF_FFFE, 0xFFFF_FFFF, 0x59A), (0x368, 0x430F_61F9, 0x177)] {
            set_word(&mut c, 0x20CE8, stale);
            set_word(&mut c, 0x20CEC, hash);
            c.execute(0xEC, &mlws).unwrap();
            assert_eq!(dw(&c, 0x20CE8), hash as u64 * 0x59B, "{hash:X}");
            assert_eq!((dw(&c, 0x20CE8) >> 32) as u32, bucket, "{hash:X}");
        }
    }

    /// MLWS reads both words before it stores: op2 may be op1's own second word (a square) or
    /// its first word.
    #[test]
    fn mlws_reads_its_operands_before_it_stores() {
        let mut c = sys(0);
        c.cpu.b[3] = VR | 0x20000;
        set_dw(&mut c, 0x20088, 0x0000_0003_FFFF_FFFF);
        c.execute(0xEC, &[0xEC, 0x01, 0x30, 0x88, 0x30, 0x8C]).unwrap(); // MLWS 088(B3),08C(B3)
        assert_eq!(dw(&c, 0x20088), 0xFFFF_FFFE_0000_0001, "FFFFFFFF squared");
        set_dw(&mut c, 0x20088, 0x0000_0003_FFFF_FFFF);
        c.execute(0xEC, &[0xEC, 0x01, 0x30, 0x88, 0x30, 0x88]).unwrap(); // MLWS 088(B3),088(B3)
        assert_eq!(dw(&c, 0x20088), 0x2_FFFF_FFFD, "FFFFFFFF times 3");
    }

    /// `A0` AHI and `80 e0` AH on the AS/400: the same halfword add, so the same CC, overflow or
    /// not: the sign the exact sum would have had (SC21-9037-03 p.10-6; HLIC 80840400 0D00 and
    /// 1C00 are each one halfword-add word in the arithmetic CC mode).  No exception.
    #[test]
    fn ahi_sets_the_cc_as_ah_does_on_overflow() {
        // a, b, the stored 16 bits, the CC
        let cases: [(u16, u16, u16, u8); 5] = [
            (0x7FFF, 0x0001, 0x8000, 2), // over the top: the sum 32768 is positive
            (0x8000, 0xFFFF, 0x7FFF, 1), // under the bottom: -32769 is negative
            (0x8000, 0x8000, 0x0000, 1), // -65536: negative, its low 16 bits zero
            (0x0005, 0xFFFB, 0x0000, 0),
            (0x1234, 0x0001, 0x1235, 2),
        ];
        for (a, b, sum, cc) in cases {
            // AHI 098(B3),X'b'
            let mut c = sys(0);
            c.cpu.b[3] = VR | 0x20000;
            c.cpu.mem.bytes[0x20098..0x2009A].copy_from_slice(&a.to_be_bytes());
            let bb = b.to_be_bytes();
            c.execute(0xA0, &[0xA0, 0x00, 0x30, 0x98, bb[0], bb[1]]).unwrap();
            let got = u16::from_be_bytes([c.cpu.mem.bytes[0x20098], c.cpu.mem.bytes[0x20099]]);
            assert_eq!((got, c.cpu.cc.bits()), (sum, cc), "AHI {a:04X} + {b:04X}");
            // AH R1,098(B3)
            let mut c = sys(0);
            c.cpu.b[3] = VR | 0x20000;
            c.cpu.b[1] = a as u64;
            c.cpu.mem.bytes[0x20098..0x2009A].copy_from_slice(&b.to_be_bytes());
            c.execute(0x80, &[0x80, 0x10, 0x30, 0x98]).unwrap();
            assert_eq!((c.cpu.b[1] & 0xFFFF, c.cpu.cc.bits()), (sum as u64, cc), "AH {a:04X} + {b:04X}");
        }
    }

    /// `ED e1` DLWS: the unsigned doubleword at op1 divided by the unsigned word at op2, the
    /// remainder to op1's first word and the quotient to its second; the CC does not change.
    /// `ED e0` DWS on the same bytes divides signed (`None`: binary divide exception 22).
    #[test]
    fn dlws_divides_the_unsigned_doubleword_by_an_unsigned_word() {
        let mut c = sys(0);
        c.cpu.b[3] = VR | 0x20000;
        let dlws = [0xED, 0x01, 0x30, 0x98, 0x30, 0xA0]; // DLWS 098(B3),0A0(B3)
        let dws = [0xED, 0x00, 0x30, 0x98, 0x30, 0xA0]; // DWS  098(B3),0A0(B3)
        // dividend, divisor, (remainder, quotient) logical, the same signed
        type Quotient = Option<(u32, u32)>;
        let cases: [(u64, u32, Quotient, Quotient); 6] = [
            (100, 7, Some((2, 14)), Some((2, 14))),
            (0x1_FFFF_FFFE, 0x1000, Some((0xFFE, 0x1F_FFFF)), Some((0xFFE, 0x1F_FFFF))),
            (0xFFFF_FFFF, 0x8000_0000, Some((0x7FFF_FFFF, 1)), Some((0x7FFF_FFFF, 0xFFFF_FFFF))),
            (0xFFFF_FFFE_0000_0001, 0xFFFF_FFFF, Some((0, 0xFFFF_FFFF)), None),
            (0xFFFF_FFFF, 1, Some((0, 0xFFFF_FFFF)), None),
            (0xFFFF_FFFF_FFFF_FFF5, 0x200, None, Some((0xFFFF_FFF5, 0))),
        ];
        for (dvd, dvs, logical, signed) in cases {
            for (insn, want) in [(dlws, logical), (dws, signed)] {
                set_dw(&mut c, 0x20098, dvd);
                set_word(&mut c, 0x200A0, dvs);
                c.cpu.cc = Cc::new(2);
                let r = c.execute(0xED, &insn);
                let what = format!("{:02X}: {dvd:X} / {dvs:X}", insn[1]);
                match want {
                    Some((rem, quo)) => {
                        r.unwrap();
                        assert_eq!(dw(&c, 0x20098), (rem as u64) << 32 | quo as u64, "{what}");
                    }
                    None => {
                        assert!(matches!(r, Err(Fault::Prog(ref a)) if a.code == 0x22), "{what}: {r:?}");
                        assert_eq!(dw(&c, 0x20098), dvd, "{what}: op1 unchanged");
                    }
                }
                assert_eq!(c.cpu.cc.bits(), 2, "{what}: CC unchanged");
            }
        }
    }

    /// DLWS: a zero divisor, or a quotient wider than a word, is binary divide exception 22
    /// and leaves op1 as it was; the largest quotient that fits is stored.
    #[test]
    fn dlws_traps_a_zero_divisor_and_a_quotient_that_does_not_fit() {
        let mut c = sys(0);
        c.cpu.b[3] = VR | 0x20000;
        let dlws = [0xED, 0x01, 0x30, 0x98, 0x30, 0xA0]; // DLWS 098(B3),0A0(B3)
        for (dvd, dvs) in [(5u64, 0u32), (0, 0), (0x1_0000_0000, 1), (0xFFFF_FFFF_0000_0000, 0xFFFF_FFFF), (u64::MAX, 2)] {
            set_dw(&mut c, 0x20098, dvd);
            set_word(&mut c, 0x200A0, dvs);
            c.cpu.cc = Cc::new(1);
            match c.execute(0xED, &dlws) {
                Err(Fault::Prog(a)) => assert_eq!(a.code, 0x22, "{dvd:X} / {dvs:X}"),
                r => panic!("{dvd:X} / {dvs:X}: {r:?}"),
            }
            assert_eq!(dw(&c, 0x20098), dvd, "op1 unchanged");
            assert_eq!(c.cpu.cc.bits(), 1, "CC unchanged");
        }
        set_dw(&mut c, 0x20098, 0xFFFF_FFFE_FFFF_FFFF);
        set_word(&mut c, 0x200A0, 0xFFFF_FFFF);
        c.execute(0xED, &dlws).unwrap();
        assert_eq!(dw(&c, 0x20098), 0xFFFF_FFFE_FFFF_FFFF, "remainder FFFFFFFE, quotient FFFFFFFF");
    }

    /// A scale and unscale pair: a word zero-extended into a doubleword, MLWS by a size, the
    /// product copied, DLWS by a page size, then the quotient plus one (the pages the bytes take).
    #[test]
    fn mlws_then_dlws_scale_and_unscale() {
        let mut c = sys(0);
        c.cpu.b[3] = VR | 0x20000;
        c.cpu.b[0] = VR | 0x30000;
        for (n, size, page, pages) in [(1000u32, 0x30u32, 0x200u32, 94u32), (0x0100_0000, 0x200, 0x1000, 0x20_0001), (0xFFFF_FFFF, 0xFFFF_FFFF, 0xFFFF_FFFF, 0)] {
            set_word(&mut c, 0x20088, 0); // MVWI 088(B3),0000
            set_word(&mut c, 0x2008C, n);
            set_word(&mut c, 0x20090, size);
            c.execute(0xEC, &[0xEC, 0x01, 0x30, 0x88, 0x30, 0x90]).unwrap(); // MLWS 088(B3),090(B3)
            let product = dw(&c, 0x20088);
            assert_eq!(product, n as u64 * size as u64);
            set_dw(&mut c, 0x20098, product); // MVC 098(B3),088(B3),L07
            set_word(&mut c, 0x200A0, page);
            c.execute(0xED, &[0xED, 0x01, 0x30, 0x98, 0x30, 0xA0]).unwrap(); // DLWS 098(B3),0A0(B3)
            let (r, q) = ((dw(&c, 0x20098) >> 32) as u32, dw(&c, 0x20098) as u32);
            assert_eq!((r as u64, q as u64), (product % page as u64, product / page as u64));
            assert_eq!(q.wrapping_add(1), pages);
        }
        // DLWS by a constant at B0 (ED0130B001CC): a word zero-extended, divided
        set_dw(&mut c, 0x200B0, 0x0000_0000_0000_1234);
        set_word(&mut c, 0x301CC, 0x10);
        c.execute(0xED, &[0xED, 0x01, 0x30, 0xB0, 0x01, 0xCC]).unwrap(); // DLWS 0B0(B3),1CC(B0)
        assert_eq!(dw(&c, 0x200B0), 0x0000_0004_0000_0123);
    }

    /// EC and ED with an extender other than 0 and 1 stop the run as not implemented, before
    /// they touch storage.
    #[test]
    fn ec_and_ed_with_extenders_2_to_f_stop() {
        let mut c = sys(0);
        c.cpu.b[3] = VR | 0x20000;
        set_dw(&mut c, 0x20088, 0x0000_0000_0000_0007);
        set_word(&mut c, 0x20090, 9);
        for op in [0xECu8, 0xED] {
            for e in 2..16u8 {
                match c.execute(op, &[op, e, 0x30, 0x88, 0x30, 0x90]) {
                    Err(Fault::NotImpl(t)) => assert_eq!(t, format!("{op:02X} e{e:X}")),
                    r => panic!("{op:02X} {e:02X}: {r:?}"),
                }
                assert_eq!(dw(&c, 0x20088), 7, "{op:02X} {e:02X} left op1 alone");
            }
        }
    }

    /// SETCA / LCA round-trip: set two fields of the computational attributes, read three back.
    #[test]
    fn setca_lca_round_trip() {
        let mut c = sys(0);
        c.set_w(Reg::new(0xD), 0x3A00_0060);
        c.execute(0x80, &[0x80, 0xD8, 0x10, 0x00]).unwrap(); // SETCA WD,1
        c.execute(0x80, &[0x80, 0xD8, 0x40, 0x00]).unwrap(); // SETCA WD,4
        c.set_w(Reg::new(0xD), 0);
        for x in [0x10, 0x20, 0x40] {
            c.execute(0x80, &[0x80, 0xD9, x, 0x00]).unwrap(); // LCA WD,x
        }
        assert_eq!(c.w(Reg::new(0xD)), 0x60, "bytes 3 and 1 of 3A000060");
        assert_eq!(c.cpu.ca, 0x60);
    }

    /// `80 eA` LCCB: the byte register gets the CC as one bit of four; the rest of the
    /// register, the CC and storage stay as they were.
    #[test]
    fn lccb_loads_the_condition_code_as_a_status_bit() {
        let mut c = sys(0);
        for (cc, bit) in [(0u8, 8u64), (1, 4), (2, 2), (3, 1)] {
            c.cpu.b[8] = 0x1234_5678_9ABC;
            c.cpu.cc = Cc::new(cc);
            c.execute(0x80, &[0x80, 0x1A, 0x00, 0x00]).unwrap(); // LCCB 1,000(B0): r(1), W8's low byte
            assert_eq!(c.cpu.b[8], 0x1234_5678_9A00 | bit, "CC {cc}");
            assert_eq!(c.cpu.cc.bits(), cc, "the CC is kept");
            c.execute(0x80, &[0x80, 0x0A, 0x00, 0x00]).unwrap(); // LCCB 0,000(B0): r(0), the next byte up
            assert_eq!(c.cpu.b[8], 0x1234_5678_0000 | bit << 8 | bit, "CC {cc}");
        }
        assert!(c.cpu.mem.bytes[..0x1A].iter().all(|&b| b == 0), "storage at 000(B0) is not written");
    }

    /// `51 e9` LWIH subtracts and sets the logical CC a count-down by 0x100 branches on:
    /// 3 more than 256 left, 2 exactly 256, 1 less (borrow).
    #[test]
    fn lwih_sets_the_logical_cc_of_a_count_down() {
        let mut c = sys(0);
        for (w, v, cc) in [(0x215u64, 0x115u64, 3u8), (0x100, 0, 2), (0x15, 0xFFFF_FF15, 1)] {
            c.set_w(Reg::new(0xF), w);
            c.cpu.cc = Cc::new(0);
            c.execute(0x51, &[0x51, 0xF9, 0x01, 0x00]).unwrap(); // LWIH F,0100
            assert_eq!((c.w(Reg::new(0xF)), c.cpu.cc.bits()), (v, cc), "W {w:X}");
        }
    }

    /// SC21-9037 p.10-365: `BE8` SSCA stores the task's float attributes (TDE +14 mask, +1C
    /// occurrence, +A0 rounding) and sets them from op2 under the controls at B(B3).
    #[test]
    fn ssca_stores_and_sets_the_computational_attributes() {
        let mut c = sys(0);
        let t = 0x40000u64;
        c.cpu.cur = crate::system::test_tde(t);
        c.cpu.mem.bytes[t as usize + 0x15] = 0x0A; // FP zero divide + invalid allowed (+ bit 15)
        c.cpu.mem.bytes[t as usize + 0xA0] = 0x60; // round to nearest
        c.cpu.b[2] = VR;
        c.cpu.b[3] = VR + 0x800; // an ICB with +06 bit 7 off: no store there
        c.cpu.b[0xF] = VR + 0x300; // the controls: set the mask only
        let vr = |r: u64| VirtualAddress::vr(crate::system::real(r));
        c.wr(vr(0x300), &[0x00, 0x3E, 0, 0, 0]).unwrap();
        c.wr(vr(0x200), &[0x00, 0x20, 0x00, 0x3E, 0x00]).unwrap(); // the source
        c.execute(0xBE, &[0xBE, 0xF8, 0x21, 0x00, 0x22, 0x00]).unwrap(); // SSCA 100(B2),200(B2),BF
        assert_eq!(c.rd(vr(0x100), 5).unwrap(), vec![0x00, 0x0A, 0x00, 0x00, 0x60], "the old ones");
        assert_eq!(c.cpu.mem.bytes[t as usize + 0x15], 0x20, "mask set from the source");
        assert_eq!(c.cpu.mem.bytes[t as usize + 0x1D], 0x00, "occurrence not controlled");
        assert_eq!(c.cpu.mem.bytes[t as usize + 0xA0], 0x60, "mode not controlled");
    }

    /// `0E eC` CSBBH sign-extends R(n)'s low byte into R(n) (by analogy with eD
    /// SXW), leaving B(n) above the halfword alone: 0x7F stays, 0x80 -> 0xFF80, 0xFE -> 0xFFFE.
    #[test]
    fn csbbh_sign_extends_a_byte_into_its_halfword() {
        let mut c = sys(0);
        for (r, want) in [(0x12_007Fu64, 0x12_007Fu64), (0x12_0080, 0x12_FF80), (0x12_ABFE, 0x12_FFFE)] {
            c.cpu.b[0xF] = r;
            c.execute(0x0E, &[0x0E, 0xFC]).unwrap(); // CSBBH F
            assert_eq!(c.cpu.b[0xF], want, "B(F) {r:X}");
        }
    }

    /// `51 e8` CWI2 compares signed with the immediate sign-extended: against ED97 (-4713)
    /// it finds 2026 high, as it finds -5000 low (zero-extended, +60823, would find 2026 low).
    #[test]
    fn cwi2_sign_extends_its_immediate() {
        let mut c = sys(0);
        for (w, cc) in [(2026u64, 2u8), (0xFFFF_EC78, 1), (0xFFFF_ED97, 0), (0, 2)] {
            c.set_w(Reg::new(0xF), w);
            c.execute(0x51, &[0x51, 0xF8, 0xED, 0x97]).unwrap(); // CWI2 F,ED97
            assert_eq!(c.cpu.cc.bits(), cc, "W {w:X}");
        }
        c.set_w(Reg::new(0xF), 24);
        c.execute(0x51, &[0x51, 0xF8, 0x00, 0x18]).unwrap(); // CWI2 F,0018: equal
        assert_eq!(c.cpu.cc.bits(), 0);
    }

    /// BE eC compares and swaps a doubleword holding the address right-aligned: an owner
    /// at +08 is cleared by a 6-byte store at +0A.
    #[test]
    fn compare_and_swap_doubleword_keeps_the_address_right_aligned() {
        let mut c = sys(0);
        c.cpu.b[2] = VR | 0x20000;
        c.cpu.b[11] = 0xC000_0200_0200;
        c.cpu.b[12] = 0;
        c.execute(0xBE, &[0xBE, 0x0C, 0xCB, 0x00, 0x20, 0x08]).unwrap(); // 008(B2): 0 -> B(B)
        assert_eq!(c.cpu.cc.bits(), 0);
        assert_eq!(&c.cpu.mem.bytes[0x20008..0x20010], &[0, 0, 0xC0, 0, 0x02, 0, 0x02, 0]);
        c.execute(0xBE, &[0xBE, 0x0C, 0xCB, 0x00, 0x20, 0x08]).unwrap(); // owned: B(C) <- the owner
        assert_eq!((c.cpu.cc.bits(), c.cpu.b[12]), (1, 0xC000_0200_0200));
        c.cpu.mem.bytes[0x2000A..0x20010].fill(0); // the release: MVC 00A(..),null,L05
        c.cpu.b[12] = 0;
        c.execute(0xBE, &[0xBE, 0x0C, 0xCB, 0x00, 0x20, 0x08]).unwrap();
        assert_eq!(c.cpu.cc.bits(), 0, "free again");
    }

    /// OS/400 V1 (declared, `Cpu::binary_overflow_by_mask`): a halfword add that overflows is the
    /// binary overflow exception X'20' when the task's exception mask allows it (TDE +14, 0x80),
    /// as on the System/38, the sum stored; masked, no exception and nothing recorded.  Undeclared
    /// (V2 and later), no exception whatever the mask.
    #[test]
    fn os400_v1_takes_the_binary_overflow_exception_by_the_tasks_mask() {
        let t = 0x40000u64;
        // declared, mask, the exception
        for (declared, mask, raised) in [(true, 0x80u8, true), (true, 0x00, false), (false, 0x80, false)] {
            let mut c = sys(0);
            c.cpu.binary_overflow_by_mask = declared;
            c.cpu.cur = crate::system::test_tde(t);
            c.cpu.mem.bytes[t as usize + 0x14] = mask;
            c.cpu.b[1] = 0x4000;
            let r = c.execute(0x20, &[0x20, 0x11]); // AHR R1,R1: 4000 + 4000
            assert_eq!(c.cpu.b[1] & 0xFFFF, 0x8000, "the sum stored ({declared}, {mask:02X})");
            assert_eq!(matches!(r, Err(Fault::Prog(ref a)) if a.code == 0x20), raised, "{declared}, {mask:02X}: {r:?}");
            assert!(raised || r.is_ok(), "{r:?}");
            assert_eq!(c.cpu.mem.bytes[t as usize + 0x1C], 0, "no occurrence recorded");
        }
    }
}
