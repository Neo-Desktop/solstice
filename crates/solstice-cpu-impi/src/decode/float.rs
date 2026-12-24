//! Floating point: the short and long float storage groups (AE, CE; SC21-9037-03 ch. 10) and
//! the AS/400's float register forms (register to register, the 0E register forms and the 78
//! register-storage group; this crate's names).

use super::types::{FloatReg, Imm4, Reg, Storage};
use super::{Insn, Name, Status};

/// A decoded floating-point instruction.  F(n) holds a long float; the short register forms
/// round their results to single.  In the AE and CE groups the byte-1 high nibble is B3 (the
/// third operand's base, or ignored), the conversion options or a length code, as each form
/// says; `x` is that nibble where the form ignores it (kept for the listing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Float {
    // ---- register to register: F(f1) <- F(f1) op F(f2)
    /// `08` CSFR: compare F(f1) with F(f2) (short).
    Csfr { f1: FloatReg, f2: FloatReg },
    /// `09` ASFR: add (short).
    Asfr { f1: FloatReg, f2: FloatReg },
    /// `0A` SSFR: subtract (short).
    Ssfr { f1: FloatReg, f2: FloatReg },
    /// `0B` MSFR: multiply (short).
    Msfr { f1: FloatReg, f2: FloatReg },
    /// `0C` DSFR: divide (short).
    Dsfr { f1: FloatReg, f2: FloatReg },
    /// `1C` LFR: F(f1) <- F(f2).
    Lfr { f1: FloatReg, f2: FloatReg },
    /// `38` CLFR: compare F(f1) with F(f2) (long).
    Clfr { f1: FloatReg, f2: FloatReg },
    /// `39` ALFR: add (long).
    Alfr { f1: FloatReg, f2: FloatReg },
    /// `3A` SLFR: subtract (long).
    Slfr { f1: FloatReg, f2: FloatReg },
    /// `3B` MLFR: multiply (long).
    Mlfr { f1: FloatReg, f2: FloatReg },
    /// `3C` DLFR: divide (long).
    Dlfr { f1: FloatReg, f2: FloatReg },

    // ---- one register (0E)
    /// `0E e0` SQRLFR: F(f) <- the square root of F(f).
    Sqrlfr { f: FloatReg },
    /// `0E e1` SQRSFR: SQRLFR rounded to single.
    Sqrsfr { f: FloatReg },
    /// `0E e2` TLFR: the CC from F(f) against zero; F(f) unchanged.
    Tlfr { f: FloatReg },
    /// `0E e3` TSFR: TLFR on a short value in F(f).
    Tsfr { f: FloatReg },
    /// `0E e4` CPLFR: F(f) <- -F(f).
    Cplfr { f: FloatReg },
    /// `0E e5` CPSFR: CPLFR rounded to single.
    Cpsfr { f: FloatReg },
    /// `0E e6` SPLFR: F(f) <- |F(f)|.
    Splfr { f: FloatReg },
    /// `0E e8` LXSFR: F(f) <- the short value in F(f), extended to long.
    Lxsfr { f: FloatReg },

    // ---- register and storage (78): F(f) against the float at `op`
    /// `78 e0` CSFRS: compare with the short float at `op`.
    Csfrs { f: FloatReg, op: Storage },
    /// `78 e1` ASFRS: add the short float at `op`.
    Asfrs { f: FloatReg, op: Storage },
    /// `78 e2` SSFRS: subtract the short float at `op`.
    Ssfrs { f: FloatReg, op: Storage },
    /// `78 e3` MSFRS: multiply by the short float at `op`.
    Msfrs { f: FloatReg, op: Storage },
    /// `78 e4` DSFRS: divide by the short float at `op`.
    Dsfrs { f: FloatReg, op: Storage },
    /// `78 e5` LSF: F(f) <- the short float at `op`, widened.
    Lsf { f: FloatReg, op: Storage },
    /// `78 e6` STSF: the short float at `op` <- F(f), rounded.
    Stsf { f: FloatReg, op: Storage },
    /// `78 e7` LXSF: F(f) <- the short float at `op`, extended to long.
    Lxsf { f: FloatReg, op: Storage },
    /// `78 e8` CLFRS: compare with the long float at `op`.
    Clfrs { f: FloatReg, op: Storage },
    /// `78 e9` ALFRS: add the long float at `op`.
    Alfrs { f: FloatReg, op: Storage },
    /// `78 eA` SLFRS: subtract the long float at `op`.
    Slfrs { f: FloatReg, op: Storage },
    /// `78 eB` MLFRS: multiply by the long float at `op`.
    Mlfrs { f: FloatReg, op: Storage },
    /// `78 eC` DLFRS: divide by the long float at `op`.
    Dlfrs { f: FloatReg, op: Storage },
    /// `78 eD` LLF: F(f) <- the long float at `op`.
    Llf { f: FloatReg, op: Storage },
    /// `78 eE` STLF: the long float at `op` <- F(f).
    Stlf { f: FloatReg, op: Storage },
    /// `78 eF` STRF: the short float at `op` <- F(f), rounded to short.
    Strf { f: FloatReg, op: Storage },

    // ---- the short float storage group (AE)
    /// `AE e0` CSF: compare the short floats op1 and op2.
    Csf { op1: Storage, op2: Storage, x: Imm4 },
    /// `AE e1` ASF: op1 += op2, or op1 <- op2 + the short float at B(b3) when b3 is not 0.
    Asf { op1: Storage, op2: Storage, b3: Reg },
    /// `AE e2` SSF: subtract, as ASF.
    Ssf { op1: Storage, op2: Storage, b3: Reg },
    /// `AE e3` MSF: multiply, as ASF.
    Msf { op1: Storage, op2: Storage, b3: Reg },
    /// `AE e4` DSF: divide, as ASF.
    Dsf { op1: Storage, op2: Storage, b3: Reg },
    /// `AE e6` CVSFBT: the integer op1 <- the short float op2 truncated, `options` as CVLFBT's.
    Cvsfbt { op1: Storage, op2: Storage, options: Imm4 },
    /// `AE e7` CVSLF: the long float op1 <- the short float op2.
    Cvslf { op1: Storage, op2: Storage, x: Imm4 },
    /// `AE e8` CVSFB: the integer op1 <- the short float op2, under `options` (round, length).
    Cvsfb { op1: Storage, op2: Storage, options: Imm4 },
    /// `AE e9` CVBSF: the short float op1 <- the integer op2 of `length` (code 3 or 7).
    Cvbsf { op1: Storage, op2: Storage, length: Imm4 },
    /// `AE eA` CVSFPD: the packed op1 <- the short float op2, under `options` (bit 8 round).
    Cvsfpd { op1: Storage, op2: Storage, options: Imm4 },
    /// `AE eB` CVPDSF: the short float op1 <- the packed op2.
    Cvpdsf { op1: Storage, op2: Storage, x: Imm4 },
    /// `AE eC` CVSFDF: the packed decimal exponent op1 and significand op2 <- the short float at
    /// B(E), R(F) the two digit counts, `options` bit 8 decimal round.
    Cvsfdf { op1: Storage, op2: Storage, options: Imm4 },
    /// `AE eD` CVDFSF: the short float op1 <- the packed significand at B(E) times ten to the
    /// packed exponent op2, R(F) the two digit counts.
    Cvdfsf { op1: Storage, op2: Storage, x: Imm4 },
    /// `AE eE` CSFMF1: op1 <- the function in R(F) of the short float op2.
    Csfmf1 { op1: Storage, op2: Storage, x: Imm4 },
    /// `AE eF` CSFMF2: op1 <- the function in R(F) of op2 and the short float at B(b3).
    Csfmf2 { op1: Storage, op2: Storage, b3: Reg },

    // ---- the long float storage group (CE)
    /// `CE e0` CLF: compare the long floats op1 and op2.
    Clf { op1: Storage, op2: Storage, x: Imm4 },
    /// `CE e1` ALF: op1 += op2, or op1 <- op2 + the long float at B(b3) when b3 is not 0.
    Alf { op1: Storage, op2: Storage, b3: Reg },
    /// `CE e2` SLF: subtract, as ALF.
    Slf { op1: Storage, op2: Storage, b3: Reg },
    /// `CE e3` MLF: multiply, as ALF.
    Mlf { op1: Storage, op2: Storage, b3: Reg },
    /// `CE e4` DLF: divide, as ALF.
    Dlf { op1: Storage, op2: Storage, b3: Reg },
    /// `CE e6` CVLFBT: the integer op1 <- the long float op2 truncated, `options` as CVLFB's.
    Cvlfbt { op1: Storage, op2: Storage, options: Imm4 },
    /// `CE e7` CVLSF: the short float op1 <- the long float op2, rounded.
    Cvlsf { op1: Storage, op2: Storage, x: Imm4 },
    /// `CE e8` CVLFB: the integer op1 <- the long float op2, under `options` (round, length).
    Cvlfb { op1: Storage, op2: Storage, options: Imm4 },
    /// `CE e9` CVBLF: the long float op1 <- the integer op2 of `length` (code 3 or 7).
    Cvblf { op1: Storage, op2: Storage, length: Imm4 },
    /// `CE eA` CVLFPD: the packed op1 <- the long float op2, under `options` (bit 8 round).
    Cvlfpd { op1: Storage, op2: Storage, options: Imm4 },
    /// `CE eB` CVPDLF: the long float op1 <- the packed op2.
    Cvpdlf { op1: Storage, op2: Storage, x: Imm4 },
    /// `CE eC` CVLFDF: CVSFDF from the long float at B(E).
    Cvlfdf { op1: Storage, op2: Storage, options: Imm4 },
    /// `CE eD` CVDFLF: CVDFSF to the long float op1.
    Cvdflf { op1: Storage, op2: Storage, x: Imm4 },
    /// `CE eE` CLFMF1: op1 <- the function in R(F) of the long float op2.
    Clfmf1 { op1: Storage, op2: Storage, x: Imm4 },
    /// `CE eF` CLFMF2: op1 <- the function in R(F) of op2 and the long float at B(b3).
    Clfmf2 { op1: Storage, op2: Storage, b3: Reg },
}

impl Float {
    /// The floating-point instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Float> {
        let r = &i.raw;
        let (f1, f2) = (FloatReg::new(r[1] >> 4), FloatReg::new(r[1] & 15));
        let f = f1;
        let op = Storage::from_bytes(r[2], r[3]);
        let op1 = op;
        let op2 = Storage::from_bytes(r[4], r[5]);
        let e = r[1] & 15;
        let (x, b3, options, length) = (Imm4::new(r[1] >> 4), Reg::new(r[1] >> 4), Imm4::new(r[1] >> 4), Imm4::new(r[1] >> 4));
        Some(match r[0] {
            0x08 => Float::Csfr { f1, f2 },
            0x09 => Float::Asfr { f1, f2 },
            0x0A => Float::Ssfr { f1, f2 },
            0x0B => Float::Msfr { f1, f2 },
            0x0C => Float::Dsfr { f1, f2 },
            0x1C => Float::Lfr { f1, f2 },
            0x38 => Float::Clfr { f1, f2 },
            0x39 => Float::Alfr { f1, f2 },
            0x3A => Float::Slfr { f1, f2 },
            0x3B => Float::Mlfr { f1, f2 },
            0x3C => Float::Dlfr { f1, f2 },
            0x0E => match e {
                0x0 => Float::Sqrlfr { f },
                0x1 => Float::Sqrsfr { f },
                0x2 => Float::Tlfr { f },
                0x3 => Float::Tsfr { f },
                0x4 => Float::Cplfr { f },
                0x5 => Float::Cpsfr { f },
                0x6 => Float::Splfr { f },
                0x8 => Float::Lxsfr { f },
                _ => return None,
            },
            0x78 => match e {
                0x0 => Float::Csfrs { f, op },
                0x1 => Float::Asfrs { f, op },
                0x2 => Float::Ssfrs { f, op },
                0x3 => Float::Msfrs { f, op },
                0x4 => Float::Dsfrs { f, op },
                0x5 => Float::Lsf { f, op },
                0x6 => Float::Stsf { f, op },
                0x7 => Float::Lxsf { f, op },
                0x8 => Float::Clfrs { f, op },
                0x9 => Float::Alfrs { f, op },
                0xA => Float::Slfrs { f, op },
                0xB => Float::Mlfrs { f, op },
                0xC => Float::Dlfrs { f, op },
                0xD => Float::Llf { f, op },
                0xE => Float::Stlf { f, op },
                0xF => Float::Strf { f, op },
                _ => return None,
            },
            0xAE => match e {
                0x0 => Float::Csf { op1, op2, x },
                0x1 => Float::Asf { op1, op2, b3 },
                0x2 => Float::Ssf { op1, op2, b3 },
                0x3 => Float::Msf { op1, op2, b3 },
                0x4 => Float::Dsf { op1, op2, b3 },
                0x6 => Float::Cvsfbt { op1, op2, options },
                0x7 => Float::Cvslf { op1, op2, x },
                0x8 => Float::Cvsfb { op1, op2, options },
                0x9 => Float::Cvbsf { op1, op2, length },
                0xA => Float::Cvsfpd { op1, op2, options },
                0xB => Float::Cvpdsf { op1, op2, x },
                0xC => Float::Cvsfdf { op1, op2, options },
                0xD => Float::Cvdfsf { op1, op2, x },
                0xE => Float::Csfmf1 { op1, op2, x },
                0xF => Float::Csfmf2 { op1, op2, b3 },
                _ => return None,
            },
            0xCE => match e {
                0x0 => Float::Clf { op1, op2, x },
                0x1 => Float::Alf { op1, op2, b3 },
                0x2 => Float::Slf { op1, op2, b3 },
                0x3 => Float::Mlf { op1, op2, b3 },
                0x4 => Float::Dlf { op1, op2, b3 },
                0x6 => Float::Cvlfbt { op1, op2, options },
                0x7 => Float::Cvlsf { op1, op2, x },
                0x8 => Float::Cvlfb { op1, op2, options },
                0x9 => Float::Cvblf { op1, op2, length },
                0xA => Float::Cvlfpd { op1, op2, options },
                0xB => Float::Cvpdlf { op1, op2, x },
                0xC => Float::Cvlfdf { op1, op2, options },
                0xD => Float::Cvdflf { op1, op2, x },
                0xE => Float::Clfmf1 { op1, op2, x },
                0xF => Float::Clfmf2 { op1, op2, b3 },
                _ => return None,
            },
            _ => return None,
        })
    }

    /// The name: this crate's name (the 0E forms included).
    /// The status: the S/38's are documented, the AS/400 additions undocumented.
    pub fn name(self) -> Name {
        use Status::*;
        use Float::*;
        let (mnemonic, status) = match self {
            Csfr { .. } => ("CSFR", Undocumented),
            Asfr { .. } => ("ASFR", Undocumented),
            Ssfr { .. } => ("SSFR", Undocumented),
            Msfr { .. } => ("MSFR", Undocumented),
            Dsfr { .. } => ("DSFR", Undocumented),
            Lfr { .. } => ("LFR", Undocumented),
            Clfr { .. } => ("CLFR", Undocumented),
            Alfr { .. } => ("ALFR", Undocumented),
            Slfr { .. } => ("SLFR", Undocumented),
            Mlfr { .. } => ("MLFR", Undocumented),
            Dlfr { .. } => ("DLFR", Undocumented),
            Sqrlfr { .. } => ("SQRLFR", Undocumented),
            Sqrsfr { .. } => ("SQRSFR", Undocumented),
            Tlfr { .. } => ("TLFR", Undocumented),
            Tsfr { .. } => ("TSFR", Undocumented),
            Cplfr { .. } => ("CPLFR", Undocumented),
            Cpsfr { .. } => ("CPSFR", Undocumented),
            Splfr { .. } => ("SPLFR", Undocumented),
            Lxsfr { .. } => ("LXSFR", Undocumented),
            Csfrs { .. } => ("CSFRS", Undocumented),
            Asfrs { .. } => ("ASFRS", Undocumented),
            Ssfrs { .. } => ("SSFRS", Undocumented),
            Msfrs { .. } => ("MSFRS", Undocumented),
            Dsfrs { .. } => ("DSFRS", Undocumented),
            Lsf { .. } => ("LSF", Undocumented),
            Stsf { .. } => ("STSF", Undocumented),
            Lxsf { .. } => ("LXSF", Undocumented),
            Clfrs { .. } => ("CLFRS", Undocumented),
            Alfrs { .. } => ("ALFRS", Undocumented),
            Slfrs { .. } => ("SLFRS", Undocumented),
            Mlfrs { .. } => ("MLFRS", Undocumented),
            Dlfrs { .. } => ("DLFRS", Undocumented),
            Llf { .. } => ("LLF", Undocumented),
            Stlf { .. } => ("STLF", Undocumented),
            Strf { .. } => ("STRF", Undocumented),
            Csf { .. } => ("CSF", Documented),
            Asf { .. } => ("ASF", Documented),
            Ssf { .. } => ("SSF", Documented),
            Msf { .. } => ("MSF", Documented),
            Dsf { .. } => ("DSF", Documented),
            Cvsfbt { .. } => ("CVSFBT", Undocumented),
            Cvslf { .. } => ("CVSLF", Documented),
            Cvsfb { .. } => ("CVSFB", Documented),
            Cvbsf { .. } => ("CVBSF", Documented),
            Cvsfpd { .. } => ("CVSFPD", Documented),
            Cvpdsf { .. } => ("CVPDSF", Documented),
            Cvsfdf { .. } => ("CVSFDF", Documented),
            Cvdfsf { .. } => ("CVDFSF", Documented),
            Csfmf1 { .. } => ("CSFMF1", Documented),
            Csfmf2 { .. } => ("CSFMF2", Documented),
            Clf { .. } => ("CLF", Documented),
            Alf { .. } => ("ALF", Documented),
            Slf { .. } => ("SLF", Documented),
            Mlf { .. } => ("MLF", Documented),
            Dlf { .. } => ("DLF", Documented),
            Cvlfbt { .. } => ("CVLFBT", Undocumented),
            Cvlsf { .. } => ("CVLSF", Documented),
            Cvlfb { .. } => ("CVLFB", Documented),
            Cvblf { .. } => ("CVBLF", Documented),
            Cvlfpd { .. } => ("CVLFPD", Documented),
            Cvpdlf { .. } => ("CVPDLF", Documented),
            Cvlfdf { .. } => ("CVLFDF", Documented),
            Cvdflf { .. } => ("CVDFLF", Documented),
            Clfmf1 { .. } => ("CLFMF1", Documented),
            Clfmf2 { .. } => ("CLFMF2", Documented),
        };
        Name { mnemonic, status }
    }

    /// The operands as text, in the named style; the AE and CE groups print both operands and
    /// the B3 nibble as `x`.
    pub fn operands(self) -> String {
        use Float::*;
        match self {
            Csfr { f1, f2 }
            | Asfr { f1, f2 }
            | Ssfr { f1, f2 }
            | Msfr { f1, f2 }
            | Dsfr { f1, f2 }
            | Lfr { f1, f2 }
            | Clfr { f1, f2 }
            | Alfr { f1, f2 }
            | Slfr { f1, f2 }
            | Mlfr { f1, f2 }
            | Dlfr { f1, f2 } => format!("{f1},{f2}"),
            Sqrlfr { f } | Sqrsfr { f } | Tlfr { f } | Tsfr { f } | Cplfr { f } | Cpsfr { f } | Splfr { f } | Lxsfr { f } => {
                format!("{f}")
            }
            Csfrs { f, op }
            | Asfrs { f, op }
            | Ssfrs { f, op }
            | Msfrs { f, op }
            | Dsfrs { f, op }
            | Lsf { f, op }
            | Stsf { f, op }
            | Lxsf { f, op }
            | Clfrs { f, op }
            | Alfrs { f, op }
            | Slfrs { f, op }
            | Mlfrs { f, op }
            | Dlfrs { f, op }
            | Llf { f, op }
            | Stlf { f, op }
            | Strf { f, op } => format!("{f},{op}"),
            Csf { op1, op2, x }
            | Cvslf { op1, op2, x }
            | Cvpdsf { op1, op2, x }
            | Csfmf1 { op1, op2, x }
            | Clf { op1, op2, x }
            | Cvlsf { op1, op2, x }
            | Cvpdlf { op1, op2, x }
            | Clfmf1 { op1, op2, x } => format!("{op1},{op2},x{x}"),
            // no nibble printer: byte 1's high nibble is not an operand
            Cvdfsf { op1, op2, .. } | Cvdflf { op1, op2, .. } => format!("{op1},{op2}"),
            Asf { op1, op2, b3 }
            | Ssf { op1, op2, b3 }
            | Msf { op1, op2, b3 }
            | Dsf { op1, op2, b3 }
            | Csfmf2 { op1, op2, b3 }
            | Alf { op1, op2, b3 }
            | Slf { op1, op2, b3 }
            | Mlf { op1, op2, b3 }
            | Dlf { op1, op2, b3 }
            | Clfmf2 { op1, op2, b3 } => format!("{op1},{op2},x{b3}"),
            Cvsfb { op1, op2, options }
            | Cvsfbt { op1, op2, options }
            | Cvsfdf { op1, op2, options }
            | Cvlfdf { op1, op2, options }
            | Cvsfpd { op1, op2, options }
            | Cvlfbt { op1, op2, options }
            | Cvlfb { op1, op2, options }
            | Cvlfpd { op1, op2, options } => format!("{op1},{op2},x{options}"),
            Cvbsf { op1, op2, length } | Cvblf { op1, op2, length } => format!("{op1},{op2},x{length}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, ilen};
    use crate::disasm::{text, Style};

    /// Whether opcode `op` with second byte `second` is one of the family's forms.
    fn ours(op: u8, second: u8) -> bool {
        let e = second & 15;
        match op {
            0x08..=0x0C | 0x1C | 0x38..=0x3C => true,
            0x0E => matches!(e, 0x0..=0x6 | 0x8),
            0x78 => true,
            0xAE | 0xCE => e != 0x5,
            _ => false,
        }
    }

    /// Every floating-point form decodes to the family, `Insn::name` names it by the family's
    /// mnemonic, and it prints; no other form decodes to it.
    #[test]
    fn the_float_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0x00u8, 0xA5].into_iter().chain((0..16).map(|e| 0x10 | e)).collect();
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Float::decode(&i) {
                    Some(f) => {
                        assert!(ours(op, second), "{op:02X} {second:02X} is not a float form");
                        assert_eq!(f.name().mnemonic, i.name().unwrap().mnemonic, "{op:02X} {second:02X}");
                        assert!(!f.operands().is_empty());
                    }
                    None => assert!(!ours(op, second), "{op:02X} {second:02X} did not decode"),
                }
            }
        }
    }

    #[test]
    fn operands_are_the_bytes_the_formats_give() {
        let d = |b: &[u8]| Float::decode(&decode(b, 0).unwrap());
        assert_eq!(d(&[0x3A, 0x10]), Some(Float::Slfr { f1: FloatReg::new(1), f2: FloatReg::new(0) }));
        assert_eq!(d(&[0x3A, 0x10]).unwrap().operands(), "F1,F0");
        assert_eq!(d(&[0x0E, 0x14]), Some(Float::Cplfr { f: FloatReg::new(1) }));
        assert_eq!(d(&[0x0E, 0x16]), Some(Float::Splfr { f: FloatReg::new(1) }));
        assert_eq!(d(&[0x0E, 0x72]), Some(Float::Tlfr { f: FloatReg::new(7) }));
        assert_eq!(d(&[0x0E, 0x72]).unwrap().operands(), "F7");
        assert_eq!(d(&[0x0E, 0x13]), Some(Float::Tsfr { f: FloatReg::new(1) }));
        assert_eq!(d(&[0x0E, 0x28]), Some(Float::Lxsfr { f: FloatReg::new(2) }));
        for e in [0x7u8, 0x9, 0xA, 0xB] {
            assert_eq!(d(&[0x0E, 0x10 | e]), None, "0E e{e:X} stays unimplemented");
        }
        assert_eq!(d(&[0x0E, 0x1D]), None, "0E eD SXW is a binary form");
        assert_eq!(d(&[0x78, 0x1D, 0x10, 0xF0]), Some(Float::Llf { f: FloatReg::new(1), op: Storage::from_bytes(0x10, 0xF0) }));
        assert_eq!(d(&[0x78, 0x1D, 0x10, 0xF0]).unwrap().operands(), "F1,0F0(B1)");
        assert_eq!(d(&[0x78, 0x17, 0x10, 0xF0]), Some(Float::Lxsf { f: FloatReg::new(1), op: Storage::from_bytes(0x10, 0xF0) }));
        assert_eq!(d(&[0x78, 0x7F, 0x50, 0x04]), Some(Float::Strf { f: FloatReg::new(7), op: Storage::from_bytes(0x50, 0x04) }));
        assert_eq!(d(&[0x78, 0x7F, 0x50, 0x04]).unwrap().operands(), "F7,004(B5)");
        assert_eq!(
            d(&[0xAE, 0x34, 0x40, 0x50, 0x40, 0x60]),
            Some(Float::Dsf { op1: Storage::from_bytes(0x40, 0x50), op2: Storage::from_bytes(0x40, 0x60), b3: Reg::new(3) })
        );
        assert_eq!(
            d(&[0xCE, 0x79, 0x40, 0x50, 0x40, 0x60]),
            Some(Float::Cvblf { op1: Storage::from_bytes(0x40, 0x50), op2: Storage::from_bytes(0x40, 0x60), length: Imm4::new(7) })
        );
        assert_eq!(
            d(&[0xAE, 0x36, 0x31, 0x88, 0x90, 0x04]),
            Some(Float::Cvsfbt { op1: Storage::from_bytes(0x31, 0x88), op2: Storage::from_bytes(0x90, 0x04), options: Imm4::new(3) })
        );
        assert_eq!(
            d(&[0xCE, 0x8C, 0x20, 0x64, 0x20, 0x70]),
            Some(Float::Cvlfdf { op1: Storage::from_bytes(0x20, 0x64), op2: Storage::from_bytes(0x20, 0x70), options: Imm4::new(8) })
        );
        assert_eq!(
            d(&[0xAE, 0x0D, 0x20, 0x58, 0x20, 0x64]),
            Some(Float::Cvdfsf { op1: Storage::from_bytes(0x20, 0x58), op2: Storage::from_bytes(0x20, 0x64), x: Imm4::new(0) })
        );
        assert_eq!(d(&[0xAE, 0x05, 0x40, 0x50, 0x40, 0x60]), None, "AE e5 is no instruction");
        assert_eq!(d(&[0xCE, 0x05, 0x40, 0x50, 0x40, 0x60]), None, "CE e5 is no instruction");
    }

    /// The named listing's text for the one-register 0E forms and 78 e7 / eF: F(n) is byte 1's
    /// high nibble, the storage operand bytes 2-3.
    #[test]
    fn the_named_listing_prints_the_register_forms() {
        let cases = [
            ("0E02", "TLFR    F0"),
            ("0E72", "TLFR    F7"),
            ("0E06", "SPLFR   F0"),
            ("0E16", "SPLFR   F1"),
            ("0E13", "TSFR    F1"),
            ("0E28", "LXSFR   F2"),
            ("78075004", "LXSF    F0,004(B5)"),
            ("787F5004", "STRF    F7,004(B5)"),
        ];
        for (hex, want) in cases {
            let b: Vec<u8> = (0..hex.len() / 2).map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap()).collect();
            let i = decode(&b, 0x1000).unwrap();
            assert!(Float::decode(&i).is_some(), "{hex}");
            assert_eq!(text(&i, Style::Named), want, "{hex}");
        }
    }

    /// The named listing's text for the AE and CE groups.
    #[test]
    fn the_named_listing_prints_the_storage_group_forms() {
        let cases = [
            ("AE006000A0C4", "CSF     000(B6),0C4(BA),x0"),
            ("AE3440504060", "DSF     050(B4),060(B4),x3"),
            ("AE1240504060", "SSF     050(B4),060(B4),x1"),
            ("AE0E4550454C", "CSFMF1  550(B4),54C(B4),x0"),
            ("AE1F4550454C", "CSFMF2  550(B4),54C(B4),x1"),
            ("AE0731403138", "CVSLF   140(B3),138(B3),x0"),
            ("AE0B32B049C5", "CVPDSF  2B0(B3),9C5(B4),x0"),
            ("AE8A32B049C5", "CVSFPD  2B0(B3),9C5(B4),x8"),
            ("AE3832B049C5", "CVSFB   2B0(B3),9C5(B4),x3"),
            ("AE7932B049C5", "CVBSF   2B0(B3),9C5(B4),x7"),
            ("CE7940504060", "CVBLF   050(B4),060(B4),x7"),
            ("CE0140504060", "ALF     050(B4),060(B4),x0"),
            ("CE5340504060", "MLF     050(B4),060(B4),x5"),
            ("CE0040504060", "CLF     050(B4),060(B4),x0"),
            ("CE3840504060", "CVLFB   050(B4),060(B4),x3"),
            ("CEB640504060", "CVLFBT  050(B4),060(B4),xB"),
            ("CE0740504060", "CVLSF   050(B4),060(B4),x0"),
            ("CE8A40504060", "CVLFPD  050(B4),060(B4),x8"),
            ("CE0B40504060", "CVPDLF  050(B4),060(B4),x0"),
            ("CE0E40504060", "CLFMF1  050(B4),060(B4),x0"),
            ("AE3631889004", "CVSFBT  188(B3),004(B9),x3"),
            ("AE3631085004", "CVSFBT  108(B3),004(B5),x3"),
            ("AE0C2064207E", "CVSFDF  064(B2),07E(B2),x0"),
            ("AE8C2064207E", "CVSFDF  064(B2),07E(B2),x8"),
            ("AE0D20582064", "CVDFSF  058(B2),064(B2)"),
            ("AE1D20582064", "CVDFSF  058(B2),064(B2)"),
            ("CE0C20642070", "CVLFDF  064(B2),070(B2),x0"),
            ("CE0D20402064", "CVDFLF  040(B2),064(B2)"),
            ("CE3D20402064", "CVDFLF  040(B2),064(B2)"),
            ("CE2F40504060", "CLFMF2  050(B4),060(B4),x2"),
        ];
        for (hex, want) in cases {
            let b: Vec<u8> = (0..hex.len() / 2).map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap()).collect();
            let i = decode(&b, 0x1000).unwrap();
            assert!(Float::decode(&i).is_some(), "{hex}");
            assert_eq!(text(&i, Style::Named), want, "{hex}");
        }
    }
}
