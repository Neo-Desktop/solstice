//! Character strings: the storage-to-storage moves, compares, logic, translates and scans of
//! byte strings, the signed binary character arithmetic and CVTSC, SC21-9037-03 ch. 10, and
//! the AS/400's register-length string forms.

use super::types::{ByteReg, Imm4, Imm8, Length, Lengths, Mask, Reg, Storage, Target};
use super::{Insn, Name, Status};

/// A decoded character-string instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Character {
    // ---- moves of nibbles
    /// `BA` MVNN: op1's numeric half <- op2's numeric half (one byte).
    Mvnn { op1: Storage, op2: Storage },
    /// `BB` MVNZ: op1's zone half <- op2's numeric half (one byte).
    Mvnz { op1: Storage, op2: Storage },
    /// `BC` MVZN: op1's numeric half <- op2's zone half (one byte).
    Mvzn { op1: Storage, op2: Storage },
    /// `BD` MVZZ: op1's zone half <- op2's zone half (one byte).
    Mvzz { op1: Storage, op2: Storage },

    // ---- signed binary characters (`len`'s nibbles: op1's and op2's lengths - 1)
    /// `C0` AC: op1 += op2.
    Ac { op1: Storage, op2: Storage, len: Lengths },
    /// `C1` SC: op1 -= op2.
    Sc { op1: Storage, op2: Storage, len: Lengths },
    /// `C2` CC: compare op1 with op2.
    Cc { op1: Storage, op2: Storage, len: Lengths },
    /// `C6` ZAC: op1 <- op2, sign-extended.
    Zac { op1: Storage, op2: Storage, len: Lengths },

    // ---- logical characters (`len` + 1 bytes)
    /// `C3` ALC: op1 += op2 (logical).
    Alc { op1: Storage, op2: Storage, len: Length },
    /// `C4` SLC: op1 -= op2 (logical).
    Slc { op1: Storage, op2: Storage, len: Length },
    /// `C5` CLC: compare op1 with op2 (logical).
    Clc { op1: Storage, op2: Storage, len: Length },
    /// `C8` NC: op1 &= op2.
    Nc { op1: Storage, op2: Storage, len: Length },
    /// `C9` OC: op1 |= op2.
    Oc { op1: Storage, op2: Storage, len: Length },
    /// `CA` XC: op1 ^= op2.
    Xc { op1: Storage, op2: Storage, len: Length },
    /// `CB` MVC: op1 <- op2, left to right.
    Mvc { op1: Storage, op2: Storage, len: Length },
    /// `CC` TR: each byte of op1 <- the byte at op2 + it.
    Tr { op1: Storage, op2: Storage, len: Length },
    /// `CD` TRT: the first byte of op1 whose function byte at op2 + it is not zero.
    Trt { op1: Storage, op2: Storage, len: Length },

    // ---- register lengths (the byte register + 1)
    /// `A9` SCANR: scan r + 1 bytes at `op1` for the byte in `byte`; r <- its offset (`op2`
    /// unused, refused unless 0).
    Scanr { r: ByteReg, byte: ByteReg, op1: Storage, op2: Storage },
    /// `AA` FILLR: the `count` + 1 bytes at `op1` <- the byte in `fill`.
    Fillr { count: ByteReg, fill: ByteReg, op1: Storage },
    /// `DB` MVCR: op1 <- op2, r + 1 bytes.
    Mvcr { r: ByteReg, op1: Storage, op2: Storage },
    /// `E9` CLCR: compare op1 with op2, r + 1 bytes; `form` 1 (AS/400) advances the operands'
    /// base registers to the first difference.
    Clcr { r: ByteReg, form: Imm4, op1: Storage, op2: Storage },
    /// `BE e3` TRR: TR of r + 1 bytes.
    Trr { op1: Storage, op2: Storage, r: ByteReg },

    // ---- long strings and scans
    /// `EA` CLCL: compare the strings the descriptors at op1 and op2 describe, the shorter
    /// padded with `pad`.
    Clcl { op1: Storage, op2: Storage, pad: Imm8 },
    /// `EB` MVCL: move the string op2's descriptor describes into op1's, padded with `pad`.
    Mvcl { op1: Storage, op2: Storage, pad: Imm8 },
    /// `CF` SCAN: scan from B(D) under the controls at `controls`; the results in `mask` stop
    /// it; an escape branches to `target`.
    Scan { controls: Storage, modifiers: Imm4, mask: Mask, target: Target },
    /// `BE e7` CVTSC: convert SNA to character, op1 the receiver, op2 the source, the controls
    /// at B(controls).
    Cvtsc { op1: Storage, op2: Storage, controls: Reg },
    /// `BE e6` CVTCS: convert character to SNA, op1 the receiver, op2 the source, the controls
    /// at B(controls).
    Cvtcs { op1: Storage, op2: Storage, controls: Reg },
    /// `BE e4` CVTCM: convert character to MULTI-LEAVING remote job entry, op1 the receiver,
    /// op2 the source, the controls at B(controls).
    Cvtcm { op1: Storage, op2: Storage, controls: Reg },
    /// `BE e5` CVTMC: convert MULTI-LEAVING remote job entry to character, op1 the receiver,
    /// op2 the source, the controls at B(controls).
    Cvtmc { op1: Storage, op2: Storage, controls: Reg },

    // ---- the AS/400's unnamed forms
    /// `A7`: op1 <- op2, `len` + 1 bytes (unnamed opcode, read as a move of L+1 bytes from its use).
    MoveLengthPlusOne { op1: Storage, op2: Storage, len: Length },
    /// `BE eE`: an index-search assist, modelled 'not performed' (unnamed extender, meaning from its use;
    /// `x` the B3 nibble, unused).
    IndexSearchAssist { op1: Storage, op2: Storage, x: Imm4 },
}

impl Character {
    /// The character-string instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Character> {
        let r = &i.raw;
        let op1 = Storage::from_bytes(r[2], r[3]);
        let op2 = Storage::from_bytes(r[4], r[5]);
        let len = Length::new(r[1]);
        let lens = Lengths::new(r[1]);
        let hi = ByteReg::new(r[1] >> 4);
        Some(match r[0] {
            0xA9 => Character::Scanr { r: hi, byte: ByteReg::new(r[1] & 15), op1, op2 },
            0xAA => Character::Fillr { count: hi, fill: ByteReg::new(r[1] & 15), op1 },
            0xBA => Character::Mvnn { op1, op2 },
            0xBB => Character::Mvnz { op1, op2 },
            0xBC => Character::Mvzn { op1, op2 },
            0xBD => Character::Mvzz { op1, op2 },
            0xBE => match r[1] & 15 {
                0x3 => Character::Trr { op1, op2, r: hi },
                0x4 => Character::Cvtcm { op1, op2, controls: Reg::new(r[1] >> 4) },
                0x5 => Character::Cvtmc { op1, op2, controls: Reg::new(r[1] >> 4) },
                0x6 => Character::Cvtcs { op1, op2, controls: Reg::new(r[1] >> 4) },
                0x7 => Character::Cvtsc { op1, op2, controls: Reg::new(r[1] >> 4) },
                0xE => Character::IndexSearchAssist { op1, op2, x: Imm4::new(r[1] >> 4) },
                _ => return None,
            },
            0xA7 => Character::MoveLengthPlusOne { op1, op2, len },
            0xC0 => Character::Ac { op1, op2, len: lens },
            0xC1 => Character::Sc { op1, op2, len: lens },
            0xC2 => Character::Cc { op1, op2, len: lens },
            0xC3 => Character::Alc { op1, op2, len },
            0xC4 => Character::Slc { op1, op2, len },
            0xC5 => Character::Clc { op1, op2, len },
            0xC6 => Character::Zac { op1, op2, len: lens },
            0xC8 => Character::Nc { op1, op2, len },
            0xC9 => Character::Oc { op1, op2, len },
            0xCA => Character::Xc { op1, op2, len },
            0xCB => Character::Mvc { op1, op2, len },
            0xCC => Character::Tr { op1, op2, len },
            0xCD => Character::Trt { op1, op2, len },
            0xCF => Character::Scan {
                controls: op1,
                modifiers: Imm4::new(r[1] >> 4),
                mask: Mask::new(r[1] & 15),
                target: Target::new(u16::from_be_bytes([r[4], r[5]])),
            },
            0xDB => Character::Mvcr { r: hi, op1, op2 },
            0xE9 => Character::Clcr { r: hi, form: Imm4::new(r[1] & 15), op1, op2 },
            0xEA => Character::Clcl { op1, op2, pad: Imm8::new(r[1]) },
            0xEB => Character::Mvcl { op1, op2, pad: Imm8::new(r[1]) },
            _ => return None,
        })
    }

    /// The name: this crate's name, or for the forms it leaves unnamed the opcode alone
    /// (`A7`) or the dotted opcode.extender (`BE.E`).
    /// The status: the S/38's are documented, the AS/400 additions undocumented.
    pub fn name(self) -> Name {
        use Status::*;
        let (mnemonic, status) = match self {
            Character::Mvnn { .. } => ("MVNN", Documented),
            Character::Mvnz { .. } => ("MVNZ", Documented),
            Character::Mvzn { .. } => ("MVZN", Documented),
            Character::Mvzz { .. } => ("MVZZ", Documented),
            Character::Ac { .. } => ("AC", Documented),
            Character::Sc { .. } => ("SC", Documented),
            Character::Cc { .. } => ("CC", Documented),
            Character::Zac { .. } => ("ZAC", Documented),
            Character::Alc { .. } => ("ALC", Documented),
            Character::Slc { .. } => ("SLC", Documented),
            Character::Clc { .. } => ("CLC", Documented),
            Character::Nc { .. } => ("NC", Documented),
            Character::Oc { .. } => ("OC", Documented),
            Character::Xc { .. } => ("XC", Documented),
            Character::Mvc { .. } => ("MVC", Documented),
            Character::Tr { .. } => ("TR", Documented),
            Character::Trt { .. } => ("TRT", Documented),
            Character::Scanr { .. } => ("SCANR", Undocumented),
            Character::Fillr { .. } => ("FILLR", Undocumented),
            Character::Mvcr { .. } => ("MVCR", Documented),
            Character::Clcr { .. } => ("CLCR", Documented),
            Character::Trr { .. } => ("TRR", Documented),
            Character::Clcl { .. } => ("CLCL", Documented),
            Character::Mvcl { .. } => ("MVCL", Documented),
            Character::Scan { .. } => ("SCAN", Documented),
            Character::Cvtsc { .. } => ("CVTSC", Documented),
            Character::Cvtcs { .. } => ("CVTCS", Documented),
            Character::Cvtcm { .. } => ("CVTCM", Documented),
            Character::Cvtmc { .. } => ("CVTMC", Documented),
            Character::MoveLengthPlusOne { .. } => ("A7", Undocumented),
            Character::IndexSearchAssist { .. } => ("BE.E", Undocumented),
        };
        Name { mnemonic, status }
    }

    /// The operands as text, in the named style; the forms with a length byte print it as
    /// `Lxx`, TRR and the conversions print the B3 nibble as `x`.
    pub fn operands(self) -> String {
        use Character::*;
        match self {
            Mvnn { op1, op2 } | Mvnz { op1, op2 } | Mvzn { op1, op2 } | Mvzz { op1, op2 } => format!("{op1},{op2}"),
            Ac { op1, op2, len } | Sc { op1, op2, len } | Cc { op1, op2, len } | Zac { op1, op2, len } => format!("{op1},{op2},{len}"),
            Alc { op1, op2, len }
            | Slc { op1, op2, len }
            | Clc { op1, op2, len }
            | Nc { op1, op2, len }
            | Oc { op1, op2, len }
            | Xc { op1, op2, len }
            | Mvc { op1, op2, len }
            | Tr { op1, op2, len }
            | Trt { op1, op2, len } => format!("{op1},{op2},{len}"),
            Scanr { r, byte, op1, op2 } => format!("{op1},{op2},{r},{byte}"),
            Fillr { count, fill, op1 } => format!("{op1},{count},{fill}"),
            Mvcr { r, op1, op2 } => format!("{op1},{op2},{r}"),
            Clcr { r, form, op1, op2 } => format!("{op1},{op2},{r},{form}"),
            Trr { op1, op2, r } => format!("{op1},{op2},x{:X}", r.number()),
            Clcl { op1, op2, pad } | Mvcl { op1, op2, pad } => format!("{op1},{op2},{pad}"),
            Scan { controls, modifiers, mask, target } => format!("{controls},{target},{modifiers},{mask}"),
            Cvtsc { op1, op2, controls } | Cvtcs { op1, op2, controls } | Cvtcm { op1, op2, controls } | Cvtmc { op1, op2, controls } => {
                format!("{op1},{op2},x{controls}")
            }
            MoveLengthPlusOne { op1, op2, len } => format!("{op1},{op2},{len}"),
            IndexSearchAssist { op1, op2, x } => format!("{op1},{op2},x{x}"),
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
        match op {
            0xA7 | 0xA9 | 0xAA | 0xBA..=0xBD | 0xC0..=0xC6 | 0xC8..=0xCD | 0xCF | 0xDB | 0xE9 | 0xEA | 0xEB => true,
            0xBE => matches!(second & 15, 0x3..=0x7 | 0xE),
            _ => false,
        }
    }

    /// Every character-string form decodes to the family, `Insn::name` names it by the family's
    /// mnemonic, and it prints; no other form decodes to it.
    #[test]
    fn the_character_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0x00u8, 0xA5].into_iter().chain((0..16).map(|e| 0x10 | e)).collect();
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Character::decode(&i) {
                    Some(c) => {
                        assert!(ours(op, second), "{op:02X} {second:02X} is not a character form");
                        assert_eq!(c.name().mnemonic, i.name().unwrap().mnemonic, "{op:02X} {second:02X}");
                        assert!(!c.name().mnemonic.is_empty());
                        assert!(!c.operands().is_empty());
                    }
                    None => assert!(!ours(op, second), "{op:02X} {second:02X} did not decode"),
                }
            }
        }
    }

    #[test]
    fn operands_are_the_bytes_the_formats_give() {
        let d = |b: &[u8]| Character::decode(&decode(b, 0).unwrap());
        assert_eq!(
            d(&[0xCB, 0x06, 0x20, 0x01, 0x20, 0x00]),
            Some(Character::Mvc { op1: Storage::from_bytes(0x20, 0x01), op2: Storage::from_bytes(0x20, 0x00), len: Length::new(6) })
        );
        assert_eq!(
            d(&[0xA9, 0xDF, 0x90, 0x00, 0x00, 0x00]),
            Some(Character::Scanr {
                r: ByteReg::new(0xD),
                byte: ByteReg::new(0xF),
                op1: Storage::from_bytes(0x90, 0),
                op2: Storage::from_bytes(0, 0)
            })
        );
        assert_eq!(
            d(&[0xCF, 0x4E, 0x20, 0x00, 0x01, 0x00]),
            Some(Character::Scan {
                controls: Storage::from_bytes(0x20, 0),
                modifiers: Imm4::new(4),
                mask: Mask::new(0xE),
                target: Target::new(0x0100)
            })
        );
        assert_eq!(
            d(&[0xE9, 0xB1, 0xE0, 0x00, 0x60, 0x00]),
            Some(Character::Clcr { r: ByteReg::new(0xB), form: Imm4::new(1), op1: Storage::from_bytes(0xE0, 0), op2: Storage::from_bytes(0x60, 0) })
        );
        assert_eq!(
            d(&[0xBE, 0x17, 0x20, 0x00, 0x30, 0x40]),
            Some(Character::Cvtsc { op1: Storage::from_bytes(0x20, 0), op2: Storage::from_bytes(0x30, 0x40), controls: Reg::new(1) })
        );
        assert_eq!(
            d(&[0xBE, 0x86, 0x60, 0x00, 0x70, 0x00]),
            Some(Character::Cvtcs { op1: Storage::from_bytes(0x60, 0), op2: Storage::from_bytes(0x70, 0), controls: Reg::new(8) })
        );
        assert_eq!(
            d(&[0xBE, 0x54, 0x4B, 0xC5, 0x35, 0x82]),
            Some(Character::Cvtcm { op1: Storage::from_bytes(0x4B, 0xC5), op2: Storage::from_bytes(0x35, 0x82), controls: Reg::new(5) })
        );
        assert_eq!(
            d(&[0xBE, 0x55, 0x36, 0xA8, 0x46, 0x44]),
            Some(Character::Cvtmc { op1: Storage::from_bytes(0x36, 0xA8), op2: Storage::from_bytes(0x46, 0x44), controls: Reg::new(5) })
        );
        assert_eq!(d(&[0xEA, 0x40, 0x20, 0x00, 0x30, 0x00]).unwrap().operands(), "000(B2),000(B3),40");
        assert_eq!(d(&[0xBE, 0xF8, 0x20, 0x19, 0x87, 0x34]), None, "BE e8 SSCA is a binary form");
        assert_eq!(d(&[0xBE, 0x09, 0xC0, 0x00, 0x20, 0x08]), None, "BE e9 compare and swap is a binary form");
        assert_eq!(
            d(&[0xA7, 0xFF, 0xF0, 0x00, 0x50, 0x00]),
            Some(Character::MoveLengthPlusOne { op1: Storage::from_bytes(0xF0, 0), op2: Storage::from_bytes(0x50, 0), len: Length::new(0xFF) })
        );
        assert_eq!(d(&[0xA7, 0xFF, 0xF0, 0x00, 0x50, 0x00]).unwrap().operands(), "000(BF),000(B5),LFF");
        assert_eq!(
            d(&[0xBE, 0x0E, 0x20, 0x00, 0x30, 0x10]),
            Some(Character::IndexSearchAssist { op1: Storage::from_bytes(0x20, 0), op2: Storage::from_bytes(0x30, 0x10), x: Imm4::new(0) })
        );
    }

    /// The named listing's text for the forms with a length byte, TRR and the conversions.
    #[test]
    fn the_named_listing_prints_the_length_forms() {
        let cases = [
            ("C03120004010", "AC      000(B2),010(B4),L31"),
            ("C23120004010", "CC      000(B2),010(B4),L31"),
            ("C40620002010", "SLC     000(B2),010(B2),L06"),
            ("C50620002010", "CLC     000(B2),010(B2),L06"),
            ("C63120004010", "ZAC     000(B2),010(B4),L31"),
            ("CA0620002010", "XC      000(B2),010(B2),L06"),
            ("CB0620012000", "MVC     001(B2),000(B2),L06"),
            ("CC0620003000", "TR      000(B2),000(B3),L06"),
            ("CD0620003000", "TRT     000(B2),000(B3),L06"),
            ("BEF3D000E000", "TRR     000(BD),000(BE),xF"),
            ("BE1720003040", "CVTSC   000(B2),040(B3),x1"),
            // the conversions to and from SNA and MRJE
            ("BE8660007000", "CVTCS   000(B6),000(B7),x8"),
            ("BED640005000", "CVTCS   000(B4),000(B5),xD"),
            ("BE768AA39541", "CVTCS   AA3(B8),541(B9),x7"),
            ("BE544BC53582", "CVTCM   BC5(B4),582(B3),x5"),
            ("BE5536A84644", "CVTMC   6A8(B3),644(B4),x5"),
            ("BE8760007000", "CVTSC   000(B6),000(B7),x8"),
        ];
        for (hex, want) in cases {
            let b: Vec<u8> = (0..hex.len() / 2).map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap()).collect();
            let i = decode(&b, 0x1000).unwrap();
            assert!(Character::decode(&i).is_some(), "{hex}");
            assert_eq!(text(&i, Style::Named), want, "{hex}");
        }
    }
}
