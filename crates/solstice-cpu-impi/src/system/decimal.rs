//! Decimal on the processor: the instructions of [`Decimal`] and EDPD's edit.  The digit
//! routines are `crate::decimal`'s.

use crate::decode::types::Reg;
use crate::decode::types::ByteReg;
use super::observe::Observer;
use crate::decode::types::Cc;
use super::{prog, sx, Access, Bus, Fault, SysImpi, R};
use crate::address::VirtualAddress;
use crate::decimal::{self, Check, DataError, Leading};
use crate::decode::decimal::Decimal;
use crate::decode::types::Length;

fn data(e: DataError) -> Fault {
    Fault::Prog(Access { code: 0x1E, why: format!("decimal data: {e:?}"), nullify: false, va: None })
}
fn ovf<T>(what: &str) -> R<T> {
    // decimal overflow is 'completed' (SC21 p.2-20): the result is already stored
    prog(0x24, format!("decimal overflow ({what})"))
}
fn sign_cc(v: i128) -> Cc {
    Cc::compare(v, 0)
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    pub(crate) fn exec_decimal(&mut self, insn: Decimal) -> R<()> {
        match insn {
            // ---- decimal (SC21 ch.10; preferred signs F/D, no data checking)
            Decimal::Cvbp { op1, op2, .. } => {
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let v = sx(self.u32_(a2)?, 32) as i128;
                self.wr(a1, &decimal::pack(v, 8).0)?;
            }
            Decimal::Cvpb { op1, op2, .. } => {
                // outside the 32-bit signed range: the rightmost 32 bits stored and a binary
                // overflow, completed; CC unchanged (SC21 p.10-139)
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let v = decimal::unpack(&self.rd(a2, 8)?, Leading::Digit, Check::Lenient).map_err(data)?;
                self.w32(a1, v as u64)?;
                if !(i32::MIN as i128..=i32::MAX as i128).contains(&v) {
                    self.binary_overflow("CVPB")?;
                }
            }
            // CVPZ (SC21 p.10-141): digits and sign copied UNCHECKED, so a hex value can be
            // turned into its hex text (0E02 -> "0E02"); a decimal reading would make it "0402".
            Decimal::Cvpz { op1, op2, len } => {
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let (n1, n2) = (len.first(), len.second());
                let p = self.rd(a2, n2)?;
                let mut nib: Vec<u8> = Vec::with_capacity(2 * n2);
                for &c in &p {
                    nib.push(c >> 4);
                    nib.push(c & 15);
                }
                let sign = nib.pop().unwrap_or(0xF);
                let mut z = vec![0xF0u8; n1];
                let mut lost = false;
                for k in 0..nib.len() {
                    let d = nib[nib.len() - 1 - k];
                    if k < n1 {
                        z[n1 - 1 - k] = 0xF0 | d;
                    } else if d != 0 {
                        lost = true;
                    }
                }
                z[n1 - 1] = (sign << 4) | (z[n1 - 1] & 15);
                self.wr(a1, &z)?;
                if lost {
                    return prog(0x24, "decimal overflow (CVPZ)".into());
                }
            }
            // CVZP (SC21 p.10-161): lengths in bytes, UNCHECKED: the zones are dropped, the digit
            // nibbles move as they are and the last byte's zone becomes the sign, so hex text
            // converts back to its value ('0E01' -> 0E01); a decimal reading would make it 0401.
            Decimal::Cvzp { op1, op2, len } => {
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let (n1, n2) = (len.first(), len.second());
                let z = self.rd(a2, n2)?;
                let mut digits: Vec<u8> = z.iter().map(|b| b & 15).collect();
                let sign = z[n2 - 1] >> 4;
                let mut out = vec![0u8; n1];
                let last = digits.pop().unwrap_or(0);
                out[n1 - 1] = (last << 4) | sign;
                let (mut k, mut hi, mut lost) = (n1 - 1, false, false);
                while let Some(d) = digits.pop() {
                    if !hi {
                        if k == 0 {
                            lost |= d != 0;
                            continue;
                        }
                        k -= 1;
                        out[k] = d;
                    } else {
                        out[k] |= d << 4;
                    }
                    hi = !hi;
                }
                self.wr(a1, &out)?;
                if lost {
                    return prog(0x24, "decimal overflow (CVZP)".into());
                }
            }
            Decimal::Ap { op1, op2, len } | Decimal::Sp { op1, op2, len } => {
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let (n1, n2) = (len.first(), len.second());
                let a = decimal::unpack(&self.rd(a1, n1)?, Leading::Digit, Check::Lenient).map_err(data)?;
                let b = decimal::unpack(&self.rd(a2, n2)?, Leading::Digit, Check::Lenient).map_err(data)?;
                let v = if matches!(insn, Decimal::Ap { .. }) { a + b } else { a - b };
                let (bytes, ov) = decimal::pack(v, n1);
                self.wr(a1, &bytes)?;
                self.cpu.cc = Cc::new(if ov {
                    3
                } else if v == 0 {
                    0
                } else if v < 0 {
                    1
                } else {
                    2
                });
            }
            Decimal::Cp { op1, op2, len } => {
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let (n1, n2) = (len.first(), len.second());
                let a = decimal::unpack(&self.rd(a1, n1)?, Leading::Digit, Check::Lenient).map_err(data)?;
                let b = decimal::unpack(&self.rd(a2, n2)?, Leading::Digit, Check::Lenient).map_err(data)?;
                self.cpu.cc = Cc::compare(a, b);
            }
            Decimal::Edpd { mask, len } => {
                let ea = self.ea_of(mask);
                self.edpd(len, ea)?;
            }
            Decimal::Cvzpx { op1, op2, len } => {
                // CVZPX: zoned (checked) to packed, byte lengths
                let (e1, e2) = (self.ea_of(op1), self.ea_of(op2));
                let (l1, l2) = (len.first(), len.second());
                let v = decimal::unzone(&self.rd(e2, l2)?).map_err(data)?;
                let (p, o) = decimal::pack(v, l1);
                self.wr(e1, &p)?;
                if o {
                    return ovf("CVZPX");
                }
            }
            Decimal::Srpx { op1, op2, len } | Decimal::Mvps { op1, op2, len } | Decimal::Mvpsz { op1, op2, len } => {
                // MVPS / MVPSZ (SC21 p.10-282) and SRPX (D3, taken to shift the same way):
                // shift by the byte register F (bit 20 = right), FC with a zero count
                let (e1, e2) = (self.ea_of(op1), self.ea_of(op2));
                let (l1, l2) = (len.first(), len.second());
                if matches!(insn, Decimal::Mvpsz { .. }) {
                    self.set_rb(ByteReg::new(0xF), 0);
                }
                let c = self.rb(ByteReg::new(0xF)) as u32;
                let v = decimal::unpack(&self.rd(e2, l2)?, Leading::Digit, Check::Strict).map_err(data)?;
                let n = c & 0x1F;
                // a left shift past 38 digits has no i128: the result keeps the low digits
                // (the ones a destination can hold) and overflows
                let (s, past) = if c & 0x20 != 0 {
                    (v / decimal::pow10(n), false)
                } else {
                    match v.checked_mul(decimal::pow10(n)) {
                        Some(s) => (s, false),
                        None => ((v % decimal::pow10(31 - n)) * decimal::pow10(n), true),
                    }
                };
                let (p, o) = decimal::pack(s, l1);
                self.cpu.cc = sign_cc(s);
                self.wr(e1, &p)?;
                if o || past {
                    return ovf("MVPS");
                }
            }
            Decimal::Zapx { op1, op2, len } => {
                // ZAPX
                let (e1, e2) = (self.ea_of(op1), self.ea_of(op2));
                let (l1, l2) = (len.first(), len.second());
                let v = decimal::unpack(&self.rd(e2, l2)?, Leading::Digit, Check::Strict).map_err(data)?;
                let (p, o) = decimal::pack(v, l1);
                self.wr(e1, &p)?;
                if o {
                    return ovf("ZAPX");
                }
            }
            Decimal::Cvzpb { op1, op2, len } | Decimal::Cvzpc { op1, op2, len } => {
                // CVZPB / CVZPC: lengths in digits, checked, preferred signs (SC21 p.10-162.1)
                let (e1, e2) = (self.ea_of(op1), self.ea_of(op2));
                let (pd, zd) = (len.first(), len.second());
                let mut z = self.rd(e2, zd)?;
                if matches!(insn, Decimal::Cvzpb { .. }) && z.last() == Some(&0x40) {
                    *z.last_mut().expect("nonempty") = 0xF0;
                }
                let v = decimal::unzone(&z).map_err(data)?;
                let pb = (pd + 2) / 2;
                let (mut p, mut o) = decimal::pack(v, pb);
                if pd % 2 == 0 {
                    o |= v.unsigned_abs() >= decimal::pow10(pd as u32) as u128;
                    p[0] &= 0x0F;
                }
                self.wr(e1, &p)?;
                if o {
                    return ovf("CVZPB/CVZPC");
                }
            }
            Decimal::Cvpzc { op1, op2, len } => {
                // CVPZC: lengths in digits (SC21 p.10-142)
                let (e1, e2) = (self.ea_of(op1), self.ea_of(op2));
                let (zd, pd) = (len.first(), len.second());
                let p = self.rd(e2, (pd + 2) / 2)?;
                let v = decimal::unpack(&p, Leading::of_digits(pd), Check::Strict).map_err(data)?;
                let (z, o) = decimal::zone(v, zd);
                self.wr(e1, &z)?;
                if o {
                    return ovf("CVPZC");
                }
            }
            Decimal::Mp { op1, op2, len } => {
                // MP: multiplicand needs l2 left zero bytes (data exception otherwise)
                let (e1, e2) = (self.ea_of(op1), self.ea_of(op2));
                let (hi, lo) = (len.l1(), len.l2());
                if lo > 7 || lo >= hi {
                    return prog(0x18, "specification (MP lengths)".into());
                }
                let (l1, l2) = (hi + 1, lo + 1);
                let xb = self.rd(e1, l1)?;
                let a = decimal::unpack(&xb, Leading::Digit, Check::Strict).map_err(data)?;
                let b = decimal::unpack(&self.rd(e2, l2)?, Leading::Digit, Check::Strict).map_err(data)?;
                if xb[..l2].iter().any(|&c| c != 0) {
                    return prog(0x1E, "decimal data (MP: insufficient left zeros)".into());
                }
                self.wr(e1, &decimal::pack(a * b, l1).0)?;
            }
            Decimal::Dp { op1, op2, len } => {
                // DP: quotient then remainder in op1
                let (e1, e2) = (self.ea_of(op1), self.ea_of(op2));
                let (hi, lo) = (len.l1(), len.l2());
                if lo > 7 || lo >= hi {
                    return prog(0x18, "specification (DP lengths)".into());
                }
                let (l1, l2) = (hi + 1, lo + 1);
                let a = decimal::unpack(&self.rd(e1, l1)?, Leading::Digit, Check::Strict).map_err(data)?;
                let b = decimal::unpack(&self.rd(e2, l2)?, Leading::Digit, Check::Strict).map_err(data)?;
                if b == 0 {
                    return prog(0x26, "decimal divide by zero".into());
                }
                let (q, o) = decimal::pack(a / b, l1 - l2);
                if o {
                    return prog(0x26, "decimal divide (quotient too large)".into());
                }
                let mut out = q;
                out.extend_from_slice(&decimal::pack(a % b, l2).0);
                self.wr(e1, &out)?;
            }
        }
        Ok(())
    }

    /// EDPD (SC21 p.10-184): edit the packed source at B(F) (RB(B) digits) into the result at
    /// B(E) (RB(A)+1 bytes) under the mask at op (byte 1 + 1 bytes); B(F) <- the address of the
    /// first significant result character (SC21 p.10-184 'base register hex F'); B1 is not
    /// altered (the OS keeps a record base in B1 across it).
    fn edpd(&mut self, len: Length, mask_at: VirtualAddress) -> R<()> {
        let mask = self.rd(mask_at, len.byte() as usize + 1)?;
        let rlen = self.rb(ByteReg::new(0xA)) as usize + 1;
        let nd = self.rb(ByteReg::new(0xB)) as usize;
        if nd > 31 {
            return prog(0x18, "specification (EDPD source digits)".into());
        }
        let sb = nd / 2 + 1;
        let src = self.rd(self.cpu.va(Reg::new(0xF)), sb)?;
        let v = decimal::unpack(&src, Leading::of_digits(nd), Check::Strict).map_err(data)?;
        let sign_nib = src[sb - 1] & 15;
        let neg = v < 0;
        let mut digits: Vec<u8> = Vec::new();
        for (k, &c) in src.iter().enumerate() {
            if !(k == 0 && nd % 2 == 0) {
                digits.push(c >> 4);
            }
            if k + 1 < sb {
                digits.push(c & 15);
            }
        }
        let syntax = || prog::<()>(0x3E, "edit mask syntax".into());
        let count = || Fault::Prog(Access { code: 0x3A, why: "edit digit count".into(), nullify: false, va: None });
        let mut k = 0usize;
        let (eos, mut m) = if mask[0] < 0x40 { (mask[0], 1) } else { (0xAE, 0) };
        let mut fill = 0x40u8;
        let mut sig = false;
        let mut out: Vec<u8> = Vec::with_capacity(rlen);
        let (mut fpos, mut fneg): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
        let mut float_slots = 0usize;
        let mut first_sig: Option<usize> = None;
        let string = |m: &mut usize| -> R<Vec<u8>> {
            let mut s = Vec::new();
            while *m < mask.len() && mask[*m] != eos {
                s.push(mask[*m]);
                *m += 1;
            }
            if *m >= mask.len() {
                return prog(0x3E, "edit mask syntax (unterminated string)".into());
            }
            *m += 1;
            Ok(s)
        };
        fn turn_on(out: &mut [u8], sig: &mut bool, first: &mut Option<usize>, f: &[u8]) {
            if !*sig {
                let start = out.len().saturating_sub(f.len());
                let n = out.len() - start;
                out[start..].copy_from_slice(&f[f.len() - n..]);
                *first = Some(start);
                *sig = true;
            }
        }
        while m < mask.len() {
            let c = mask[m];
            m += 1;
            match c {
                0xAA..=0xAD => {
                    let d = *digits.get(k).ok_or_else(count)?;
                    k += 1;
                    turn_on(&mut out, &mut sig, &mut first_sig, if neg { &fneg } else { &fpos });
                    let zone = match c {
                        0xAA => 0xF,
                        0xAB => if neg { 0xD } else { 0xF },
                        0xAC => if neg { sign_nib } else { 0xF },
                        _ => if neg { 0xD } else { sign_nib },
                    };
                    out.push((zone << 4) | d);
                }
                0xAF => {
                    let p = string(&mut m)?;
                    let n = string(&mut m)?;
                    out.extend_from_slice(if neg { &n } else { &p });
                }
                0xB0 => {
                    let s = string(&mut m)?;
                    if sig {
                        out.extend_from_slice(&s);
                    } else {
                        out.extend(std::iter::repeat(fill).take(s.len()));
                    }
                }
                0xB1 => {
                    if m >= mask.len() {
                        return syntax();
                    }
                    fill = mask[m];
                    m += 1;
                    fpos = string(&mut m)?;
                    fneg = string(&mut m)?;
                    float_slots = fpos.len().max(fneg.len());
                }
                0xB2 => {
                    if float_slots > 0 {
                        float_slots -= 1;
                        out.push(fill);
                        continue;
                    }
                    let d = *digits.get(k).ok_or_else(count)?;
                    k += 1;
                    if !sig && d != 0 {
                        turn_on(&mut out, &mut sig, &mut first_sig, if neg { &fneg } else { &fpos });
                    }
                    out.push(if sig { 0xF0 | d } else { fill });
                }
                0xB3 => {
                    let s = string(&mut m)?;
                    turn_on(&mut out, &mut sig, &mut first_sig, if neg { &fneg } else { &fpos });
                    out.extend_from_slice(&s);
                }
                _ => return syntax(),
            }
        }
        if k != digits.len() {
            return Err(count());
        }
        if out.len() != rlen {
            return prog(0x3C, "length conformance (EDPD result)".into());
        }
        let r0 = self.cpu.va(Reg::new(0xE));
        self.wr(r0, &out)?;
        self.cpu.b[0xF] = (r0 + first_sig.unwrap_or(rlen) as u64).into();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{real, NoBus, VR};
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

    /// CVPZ copies digit nibbles unchecked (0E02 stays 0E02), not each digit mod 10.
    #[test]
    fn cvpz_copies_hex_digit_nibbles() {
        let mut c = sys(0);
        c.cpu.mem.bytes[0x20000..0x20002].copy_from_slice(&[0x0E, 0x02]);
        c.cpu.b[3] = VR | 0x20000;
        c.execute(0xF5, &[0xF5, 0x21, 0x30, 0x10, 0x30, 0x00]).unwrap(); // CVPZ 010(B3),000(B3),L21
        assert_eq!(&c.cpu.mem.bytes[0x20010..0x20013], &[0xF0, 0xFE, 0x20]);
    }

    /// CVZP moves digit nibbles unchecked (the text "0E01" gives 0E01), not each digit mod 10.
    #[test]
    fn cvzp_moves_hex_digit_nibbles() {
        let mut c = sys(0);
        c.cpu.mem.bytes[0x20000..0x20005].copy_from_slice(&[0xF0, 0xFE, 0xF0, 0xF1, 0x00]);
        c.cpu.b[3] = VR | 0x20000;
        c.execute(0xF6, &[0xF6, 0x24, 0x30, 0x05, 0x30, 0x00]).unwrap(); // CVZP 005(B3),000(B3),L24
        assert_eq!(&c.cpu.mem.bytes[0x20005..0x20008], &[0x0E, 0x01, 0x00]);
    }

    /// `63` EDPD puts the first significant character's address in B(F) (SC21-9037-03
    /// p.10-184) and leaves B1 alone. The manual's example (p.10-190): -0000001234567 ->
    /// "$12,345.67DB" right-aligned in 17 bytes.
    #[test]
    fn edpd_marks_in_b15_and_leaves_b1() {
        let mut c = sys(0);
        let mask = [
            0xb1, 0x40, 0x5b, 0xae, 0x5b, 0xae, 0xb2, 0xb2, 0xb2, 0xb2, 0xb0, 0x6b, 0xae, 0xb2, 0xb2, 0xb2, 0xb0,
            0x6b, 0xae, 0xb2, 0xb2, 0xb2, 0xb3, 0x4b, 0xae, 0xaa, 0xaa, 0xaf, 0x40, 0x40, 0xae, 0xc4, 0xc2, 0xae,
        ];
        let vr = |r: u64| VirtualAddress::vr(real(r));
        c.wr(vr(0x100), &mask).unwrap();
        c.wr(vr(0x200), &[0x00, 0x00, 0x12, 0x34, 0x56, 0x7d]).unwrap();
        c.cpu.b[1] = VR + 0x400;
        c.cpu.b[4] = VR + 0x100;
        c.cpu.b[0xE] = VR + 0x300;
        c.cpu.b[0xF] = VR + 0x200;
        c.set_rb(ByteReg::new(0xA), 0x10);
        c.set_rb(ByteReg::new(0xB), 0x0B);
        c.execute(0x63, &[0x63, 0x21, 0x40, 0x00]).unwrap(); // EDPD 0,21,000(B4)
        assert_eq!(
            c.rd(vr(0x300), 17).unwrap(),
            vec![0x40, 0x40, 0x40, 0x40, 0x40, 0x5b, 0xf1, 0xf2, 0x6b, 0xf3, 0xf4, 0xf5, 0x4b, 0xf6, 0xf7, 0xc4, 0xc2]
        );
        assert_eq!(c.cpu.b[0xF], VR + 0x305, "B(F) <- the floating '$'");
        assert_eq!(c.cpu.b[1], VR + 0x400, "B1 untouched");
    }
}

