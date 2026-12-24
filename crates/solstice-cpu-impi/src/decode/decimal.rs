//! Decimal: the packed and zoned arithmetic, compares, conversions and shifts, and EDPD,
//! SC21-9037-03 ch. 10, and the AS/400's checked and register-shifted forms.

use super::types::{Length, Lengths, Storage};
use super::{Insn, Name, Status};

/// A decoded decimal instruction.  The SS forms' `len` holds the operands' two lengths
/// ([`Lengths`]: op1's in the high nibble, op2's in the low), in bytes or digits as the
/// instruction says; CVPB and CVBP work on a fixed 8-byte packed operand and a word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decimal {
    /// `63` EDPD: edit the packed source at B(F) into the result at B(E) under the mask at
    /// `mask`, `len` + 1 bytes.
    Edpd { mask: Storage, len: Length },
    /// `D2` CVZPX: op1 (packed) <- op2 (zoned, checked), lengths in bytes.
    Cvzpx { op1: Storage, op2: Storage, len: Lengths },
    /// `D3` SRPX: op1 <- op2 (packed) shifted by byte register F.
    Srpx { op1: Storage, op2: Storage, len: Lengths },
    /// `D4` ZAPX: op1 <- op2 (packed), zero-extended.
    Zapx { op1: Storage, op2: Storage, len: Lengths },
    /// `D6` CVZPB: op1 (packed) <- op2 (zoned, checked, a trailing blank as zero), lengths in
    /// digits.
    Cvzpb { op1: Storage, op2: Storage, len: Lengths },
    /// `E5` CVPZC: op1 (zoned) <- op2 (packed, checked), lengths in digits.
    Cvpzc { op1: Storage, op2: Storage, len: Lengths },
    /// `E6` CVZPC: op1 (packed) <- op2 (zoned, checked), lengths in digits.
    Cvzpc { op1: Storage, op2: Storage, len: Lengths },
    /// `F0` AP: op1 += op2.
    Ap { op1: Storage, op2: Storage, len: Lengths },
    /// `F1` SP: op1 -= op2.
    Sp { op1: Storage, op2: Storage, len: Lengths },
    /// `F2` CP: compare op1 with op2.
    Cp { op1: Storage, op2: Storage, len: Lengths },
    /// `F3` MP: op1 *= op2.
    Mp { op1: Storage, op2: Storage, len: Lengths },
    /// `F4` DP: op1 <- op1 / op2, quotient then remainder.
    Dp { op1: Storage, op2: Storage, len: Lengths },
    /// `F5` CVPZ: op1 (zoned) <- op2 (packed).
    Cvpz { op1: Storage, op2: Storage, len: Lengths },
    /// `F6` CVZP: op1 (packed) <- op2 (zoned).
    Cvzp { op1: Storage, op2: Storage, len: Lengths },
    /// `F7` CVPB: the word at op1 <- the 8-byte packed op2.
    Cvpb { op1: Storage, op2: Storage, len: Length },
    /// `F8` CVBP: the 8-byte packed op1 <- the word at op2.
    Cvbp { op1: Storage, op2: Storage, len: Length },
    /// `FB` MVPS: op1 <- op2 (packed) shifted by byte register F.
    Mvps { op1: Storage, op2: Storage, len: Lengths },
    /// `FC` MVPSZ: MVPS with a zero shift count (byte register F <- 0).
    Mvpsz { op1: Storage, op2: Storage, len: Lengths },
}

impl Decimal {
    /// The decimal instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Decimal> {
        let r = &i.raw;
        let op1 = Storage::from_bytes(r[2], r[3]);
        let op2 = Storage::from_bytes(r[4], r[5]);
        let len = Length::new(r[1]);
        let lens = Lengths::new(r[1]);
        Some(match r[0] {
            0x63 => Decimal::Edpd { mask: op1, len },
            0xD2 => Decimal::Cvzpx { op1, op2, len: lens },
            0xD3 => Decimal::Srpx { op1, op2, len: lens },
            0xD4 => Decimal::Zapx { op1, op2, len: lens },
            0xD6 => Decimal::Cvzpb { op1, op2, len: lens },
            0xE5 => Decimal::Cvpzc { op1, op2, len: lens },
            0xE6 => Decimal::Cvzpc { op1, op2, len: lens },
            0xF0 => Decimal::Ap { op1, op2, len: lens },
            0xF1 => Decimal::Sp { op1, op2, len: lens },
            0xF2 => Decimal::Cp { op1, op2, len: lens },
            0xF3 => Decimal::Mp { op1, op2, len: lens },
            0xF4 => Decimal::Dp { op1, op2, len: lens },
            0xF5 => Decimal::Cvpz { op1, op2, len: lens },
            0xF6 => Decimal::Cvzp { op1, op2, len: lens },
            0xF7 => Decimal::Cvpb { op1, op2, len },
            0xF8 => Decimal::Cvbp { op1, op2, len },
            0xFB => Decimal::Mvps { op1, op2, len: lens },
            0xFC => Decimal::Mvpsz { op1, op2, len: lens },
            _ => return None,
        })
    }

    /// The name, this crate's name.
    /// The status: the S/38's are documented, the AS/400 additions undocumented.
    pub fn name(self) -> Name {
        use Status::*;
        let (mnemonic, status) = match self {
            Decimal::Edpd { .. } => ("EDPD", Documented),
            Decimal::Cvzpx { .. } => ("CVZPX", Undocumented),
            Decimal::Srpx { .. } => ("SRPX", Undocumented),
            Decimal::Zapx { .. } => ("ZAPX", Undocumented),
            Decimal::Cvzpb { .. } => ("CVZPB", Documented),
            Decimal::Cvpzc { .. } => ("CVPZC", Documented),
            Decimal::Cvzpc { .. } => ("CVZPC", Documented),
            Decimal::Ap { .. } => ("AP", Documented),
            Decimal::Sp { .. } => ("SP", Documented),
            Decimal::Cp { .. } => ("CP", Documented),
            Decimal::Mp { .. } => ("MP", Documented),
            Decimal::Dp { .. } => ("DP", Documented),
            Decimal::Cvpz { .. } => ("CVPZ", Documented),
            Decimal::Cvzp { .. } => ("CVZP", Documented),
            Decimal::Cvpb { .. } => ("CVPB", Documented),
            Decimal::Cvbp { .. } => ("CVBP", Documented),
            Decimal::Mvps { .. } => ("MVPS", Documented),
            Decimal::Mvpsz { .. } => ("MVPSZ", Documented),
        };
        Name { mnemonic, status }
    }

    /// The operands as text, in the named style; the SS forms print both operands and the
    /// length byte as `Lxx`.
    pub fn operands(self) -> String {
        use Decimal::*;
        match self {
            Edpd { mask, len } => format!("{mask},{len}"),
            Cvzpx { op1, op2, len }
            | Srpx { op1, op2, len }
            | Zapx { op1, op2, len }
            | Cvzpb { op1, op2, len }
            | Cvpzc { op1, op2, len }
            | Cvzpc { op1, op2, len }
            | Ap { op1, op2, len }
            | Sp { op1, op2, len }
            | Cp { op1, op2, len }
            | Mp { op1, op2, len }
            | Dp { op1, op2, len }
            | Cvpz { op1, op2, len }
            | Cvzp { op1, op2, len }
            | Mvps { op1, op2, len }
            | Mvpsz { op1, op2, len } => format!("{op1},{op2},{len}"),
            Cvpb { op1, op2, len } | Cvbp { op1, op2, len } => format!("{op1},{op2},{len}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, ilen};
    use crate::disasm::{text, Style};

    /// Whether opcode `op` is one of the family's forms.
    fn ours(op: u8) -> bool {
        matches!(op, 0x63 | 0xD2 | 0xD3 | 0xD4 | 0xD6 | 0xE5 | 0xE6 | 0xF0..=0xF8 | 0xFB | 0xFC)
    }

    /// Every decimal form decodes to the family, `Insn::name` names it by the family's mnemonic,
    /// and it prints; no other form decodes to it.
    #[test]
    fn the_decimal_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0x00u8, 0xA5].into_iter().chain((0..16).map(|e| 0x10 | e)).collect();
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Decimal::decode(&i) {
                    Some(d) => {
                        assert!(ours(op), "{op:02X} {second:02X} is not a decimal form");
                        assert_eq!(d.name().mnemonic, i.name().unwrap().mnemonic, "{op:02X} {second:02X}");
                        assert!(!d.operands().is_empty());
                    }
                    None => assert!(!ours(op), "{op:02X} {second:02X} did not decode"),
                }
            }
        }
    }

    #[test]
    fn operands_are_the_bytes_the_formats_give() {
        let d = |b: &[u8]| Decimal::decode(&decode(b, 0).unwrap());
        assert_eq!(d(&[0x63, 0x21, 0x40, 0x00]), Some(Decimal::Edpd { mask: Storage::from_bytes(0x40, 0), len: Length::new(0x21) }));
        assert_eq!(d(&[0x63, 0x21, 0x40, 0x00]).unwrap().operands(), "000(B4),L21");
        assert_eq!(
            d(&[0xF5, 0x21, 0x30, 0x10, 0x30, 0x00]),
            Some(Decimal::Cvpz { op1: Storage::from_bytes(0x30, 0x10), op2: Storage::from_bytes(0x30, 0), len: Lengths::new(0x21) })
        );
        assert_eq!(
            d(&[0xFC, 0x31, 0x20, 0x00, 0x40, 0x1A]),
            Some(Decimal::Mvpsz { op1: Storage::from_bytes(0x20, 0), op2: Storage::from_bytes(0x40, 0x1A), len: Lengths::new(0x31) })
        );
        assert_eq!(d(&[0xF9, 0x31, 0x20, 0x00, 0x40, 0x1A]), None, "F9 MPL is a linkage form");
        assert_eq!(d(&[0xF7, 0x07, 0x20, 0x00, 0x40, 0x1A]).unwrap().name().mnemonic, "CVPB");
    }

    /// The named listing's text for the SS forms.
    #[test]
    fn the_named_listing_prints_the_length_forms() {
        let cases = [
            ("D2312000401A", "CVZPX   000(B2),01A(B4),L31"),
            ("D3312000401A", "SRPX    000(B2),01A(B4),L31"),
            ("D4312000401A", "ZAPX    000(B2),01A(B4),L31"),
            ("D6312000401A", "CVZPB   000(B2),01A(B4),L31"),
            ("E5312000401A", "CVPZC   000(B2),01A(B4),L31"),
            ("E6312000401A", "CVZPC   000(B2),01A(B4),L31"),
            ("F0312000401A", "AP      000(B2),01A(B4),L31"),
            ("F2312000401A", "CP      000(B2),01A(B4),L31"),
            ("F4312000401A", "DP      000(B2),01A(B4),L31"),
            ("F6312000401A", "CVZP    000(B2),01A(B4),L31"),
            ("F7072000401A", "CVPB    000(B2),01A(B4),L07"),
            ("F8072000401A", "CVBP    000(B2),01A(B4),L07"),
            ("FC312000401A", "MVPSZ   000(B2),01A(B4),L31"),
        ];
        for (hex, want) in cases {
            let b: Vec<u8> = (0..hex.len() / 2).map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap()).collect();
            let i = decode(&b, 0x1000).unwrap();
            assert!(Decimal::decode(&i).is_some(), "{hex}");
            assert_eq!(text(&i, Style::Named), want, "{hex}");
        }
    }
}
