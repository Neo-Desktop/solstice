//! Translation and frames: the primary directory (PD) entry, hash table and frame-list
//! operations, HWA and the page-present and real-address forms (SC21-9037-03 ch. 8 and 10, and
//! the AS/400's additions).  The translation itself is the processor's (`system::xlate`).

use super::types::{Imm8, Reg, Storage};
use super::{Insn, Name, Status};

/// A decoded translation or frame instruction.  On the AS/400 a PD entry is named by a frame
/// word, its frame's real address shifted right by the frame-word shift (entry = PD + ((word <<
/// shift) >> 9) * 32; OS/400 V1's word is frame x 32 and takes no shift), inferred from the
/// licensed internal code's use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Translate {
    /// `25` LPDEAR: B(b) <- the PD entry address of the frame the frame word W(w) names.
    Lpdear { b: Reg, w: Reg },
    /// `7A` NPDESI: the status byte (+0x0D) of the entry named at `entry` &= `mask`.
    Npdesi { entry: Storage, mask: Imm8 },
    /// `7B` OPDESI: the status byte (+0x0D) of the entry named at `entry` |= `bits`.
    Opdesi { entry: Storage, bits: Imm8 },
    /// `83 e0` RRCRR: CC <- the change bit of the entry named at `frame`.
    Rrcrr { frame: Storage },
    /// `83 e1` LPDEA: B(b) <- the PD entry address of the frame named at `frame`.
    Lpdea { b: Reg, frame: Storage },
    /// `83 e2` LHTEA: B(b) <- the hash table entry address for the word hash index at `index`.
    Lhtea { b: Reg, index: Storage },
    /// `83 e3` EPDE: may the frame named at `frame` be reused (CC 0-3)?
    Epde { frame: Storage },
    /// `83 e4` RPOE (RPDE): remove the entry the 8 bytes at `entry` name (hash index, frame)
    /// from its hash chain.
    Rpoe { entry: Storage },
    /// `83 e5` IPDE: purge the lookaside copy of the entry named at `frame`.
    Ipde { frame: Storage },
    /// `83 e6`: move the frame W(w) into the PD frame list before the anchor frame at `anchor`.
    InsertFrame { w: Reg, anchor: Storage },
    /// `83 eA`: CAT+1B4 |= 4000, then exception 4C (the licensed internal code's handler does
    /// the work); `op` 8-byte aligned.
    Form83a { op: Storage },
    /// `0D xB`: is the page B(b) addresses in main storage (CC 3 = no)?
    PagePresent { b: Reg },
    /// `0D xC` LPRAR: the frame word of B(r)'s real address: W(r) <- it when B(r) is V=R, else
    /// (W(r) holding the real address) B(r) <- V=R | the word.
    RealAddress { r: Reg },
    /// `4B` SACM: set address compare mode, the compare address and character in the 8 bytes at
    /// `op`, the compare type in `kind` (bits 12-15).
    Sacm { op: Storage, kind: Imm8 },
    /// `0D x3` RACM: reset address compare mode.
    Racm,
    /// `D8` HWA: hash and verify the 6-byte address at `address`; the words at `result` <- the
    /// hash index and frame; `imm` the I/O-form and pin-count bits.
    Hwa { result: Storage, address: Storage, imm: Imm8 },
}

impl Translate {
    /// The translation or frame instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Translate> {
        let r = &i.raw;
        let (hi, e) = (Reg::new(r[1] >> 4), r[1] & 15);
        let op = Storage::from_bytes(r[2], r[3]);
        Some(match r[0] {
            0x25 => Translate::Lpdear { b: hi, w: Reg::new(e) },
            0x7A => Translate::Npdesi { entry: op, mask: Imm8::new(r[1]) },
            0x7B => Translate::Opdesi { entry: op, bits: Imm8::new(r[1]) },
            0x83 => match e {
                0x0 => Translate::Rrcrr { frame: op },
                0x1 => Translate::Lpdea { b: hi, frame: op },
                0x2 => Translate::Lhtea { b: hi, index: op },
                0x3 => Translate::Epde { frame: op },
                0x4 => Translate::Rpoe { entry: op },
                0x5 => Translate::Ipde { frame: op },
                0x6 => Translate::InsertFrame { w: hi, anchor: op },
                0xA => Translate::Form83a { op },
                _ => return None,
            },
            0x4B => Translate::Sacm { op, kind: Imm8::new(r[1]) },
            0x0D => match e {
                0x3 => Translate::Racm,
                0xB => Translate::PagePresent { b: hi },
                0xC => Translate::RealAddress { r: hi },
                _ => return None,
            },
            0xD8 => Translate::Hwa { result: op, address: Storage::from_bytes(r[4], r[5]), imm: Imm8::new(r[1]) },
            _ => return None,
        })
    }

    /// The name: this crate's name, or for a form it leaves unnamed the dotted
    /// opcode.extender (`83.6`: opcode 83, extender 6).
    /// The status: the S/38's are documented, the AS/400 additions undocumented.
    pub fn name(self) -> Name {
        use Status::*;
        let (mnemonic, status) = match self {
            Translate::Lpdear { .. } => ("LPDEAR", Documented),
            Translate::Npdesi { .. } => ("NPDESI", Undocumented),
            Translate::Opdesi { .. } => ("OPDESI", Undocumented),
            Translate::Rrcrr { .. } => ("RRCRR", Documented),
            Translate::Lpdea { .. } => ("LPDEA", Documented),
            Translate::Lhtea { .. } => ("LHTEA", Documented),
            Translate::Epde { .. } => ("EPDE", Documented),
            Translate::Rpoe { .. } => ("RPOE", Documented),
            Translate::Ipde { .. } => ("IPDE", Documented),
            Translate::InsertFrame { .. } => ("83.6", Undocumented),
            Translate::Form83a { .. } => ("83.A", Undocumented),
            Translate::PagePresent { .. } => ("0D.B", Undocumented),
            Translate::RealAddress { .. } => ("0D.C", Undocumented),
            Translate::Hwa { .. } => ("HWA", Documented),
            Translate::Sacm { .. } => ("SACM", Documented),
            Translate::Racm => ("RACM", Documented),
        };
        Name { mnemonic, status }
    }

    /// The operands as text, in the named style; HWA's immediate prints as a length (`L33`),
    /// as an SS-format length prints.
    pub fn operands(self) -> String {
        match self {
            Translate::Lpdear { b, w } => format!("B{b},W{w}"),
            Translate::Npdesi { entry, mask: imm } | Translate::Opdesi { entry, bits: imm } => format!("{entry},{imm}"),
            Translate::Rrcrr { frame } | Translate::Epde { frame } | Translate::Ipde { frame } => format!("{frame}"),
            Translate::Rpoe { entry } => format!("{entry}"),
            Translate::Lpdea { b, frame } => format!("B{b},{frame}"),
            Translate::Lhtea { b, index } => format!("B{b},{index}"),
            Translate::InsertFrame { w, anchor } => format!("W{w},{anchor}"),
            Translate::Form83a { op } => format!("{op}"),
            Translate::PagePresent { b } => format!("B{b}"),
            Translate::RealAddress { r } => format!("{r}"),
            Translate::Hwa { result, address, imm } => format!("{result},{address},L{imm}"),
            Translate::Sacm { op, kind } => format!("{op},{kind}"),
            Translate::Racm => String::new(),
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
            0x25 | 0x4B | 0x7A | 0x7B | 0xD8 => true,
            0x83 => matches!(e, 0x0..=0x6 | 0xA),
            0x0D => matches!(e, 0x3 | 0xB | 0xC),
            _ => false,
        }
    }

    /// Every translation and frame form decodes to the family, `Insn::name` names it by the
    /// family's mnemonic, and it prints; no other form decodes to it.
    #[test]
    fn the_translate_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0x00u8, 0xA5].into_iter().chain((0..16).map(|e| 0x10 | e)).collect();
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Translate::decode(&i) {
                    Some(t) => {
                        assert!(ours(op, second), "{op:02X} {second:02X} is not a translate form");
                        assert_eq!(t.name().mnemonic, i.name().unwrap().mnemonic, "{op:02X} {second:02X}");
                        assert!(!t.name().mnemonic.is_empty());
                        assert_eq!(t.operands().is_empty(), t == Translate::Racm);
                    }
                    None => assert!(!ours(op, second), "{op:02X} {second:02X} did not decode"),
                }
            }
        }
    }

    #[test]
    fn operands_are_the_bytes_the_formats_give() {
        let d = |b: &[u8]| Translate::decode(&decode(b, 0).unwrap());
        assert_eq!(d(&[0x25, 0x65]), Some(Translate::Lpdear { b: Reg::new(6), w: Reg::new(5) }));
        assert_eq!(d(&[0x7A, 0xDF, 0x01, 0xB4]), Some(Translate::Npdesi { entry: Storage::from_bytes(0x01, 0xB4), mask: Imm8::new(0xDF) }));
        assert_eq!(d(&[0x7A, 0xDF, 0x01, 0xB4]).unwrap().operands(), "1B4(B0),DF");
        assert_eq!(d(&[0x83, 0x03, 0x00, 0x04]), Some(Translate::Epde { frame: Storage::from_bytes(0, 4) }));
        assert_eq!(d(&[0x83, 0x66, 0x00, 0x10]), Some(Translate::InsertFrame { w: Reg::new(6), anchor: Storage::from_bytes(0, 0x10) }));
        assert_eq!(d(&[0x83, 0x09, 0x00, 0x10]), None, "83 e9 STSOP is a pointer form");
        assert_eq!(d(&[0x83, 0x0D, 0x00, 0x10]), None, "83 eD has no body");
        assert_eq!(d(&[0x0D, 0x7C]), Some(Translate::RealAddress { r: Reg::new(7) }));
        assert_eq!(d(&[0x4B, 0x08, 0x30, 0x24]), Some(Translate::Sacm { op: Storage::from_bytes(0x30, 0x24), kind: Imm8::new(0x08) }));
        assert_eq!(d(&[0x4B, 0x08, 0x30, 0x24]).unwrap().operands(), "024(B3),08");
        assert_eq!(d(&[0x0D, 0x03]), Some(Translate::Racm));
        assert_eq!(d(&[0x0D, 0x7D]), None, "0D xD LSGB is a pointer form");
        assert_eq!(
            d(&[0xD8, 0x33, 0x01, 0xB0, 0x40, 0x4A]),
            Some(Translate::Hwa { result: Storage::from_bytes(0x01, 0xB0), address: Storage::from_bytes(0x40, 0x4A), imm: Imm8::new(0x33) })
        );
        assert_eq!(d(&[0xB6, 0xA8, 0x02, 0x06, 0x02, 0x00]), None, "B6 is a queue operation, left");
    }

    /// The named listing's text for HWA; the 83 forms drop the r1 nibble where it is unused
    /// and name the register file where it is not.
    #[test]
    fn the_named_listing_prints_the_hwa_form() {
        let cases = [("D8330B0004A4", "HWA     B00(B0),4A4(B0),L33"), ("D8001B0004A4", "HWA     B00(B1),4A4(B0),L00")];
        for (hex, want) in cases {
            let b: Vec<u8> = (0..hex.len() / 2).map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap()).collect();
            let i = decode(&b, 0x1000).unwrap();
            assert!(Translate::decode(&i).is_some(), "{hex}");
            assert_eq!(text(&i, Style::Named), want, "{hex}");
        }
    }
}
