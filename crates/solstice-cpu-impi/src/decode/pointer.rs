//! Addresses and pointers: the instructions that compute an address into a base register, and
//! that store, load, verify and move tagged pointers, SC21-9037-03 ch. 10.

use super::types::{Disp, Imm16, Imm32, Imm4, Length, PointerType, Reg, Storage, TypeMask};
use super::{Insn, Name, Status};

/// A decoded address or pointer instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    /// `0D xD` LSGB: B(b) <- the segment-group base of B(b).
    Lsgb { b: Reg },
    /// `45` STSTS: a space (invocation) pointer to B(b), byte 0 = A0 | x, at the quadword `op`.
    Ststs { b: Reg, x: Imm4, op: Storage },
    /// `4C` CAL: B(b) <- B(base) + the signed word at `op`.
    Cal { b: Reg, base: Reg, op: Storage },
    /// `4D` CALH: B(b) <- B(base) + the signed halfword at `op`.
    Calh { b: Reg, base: Reg, op: Storage },
    /// `53` LA: B(b) <- the address of `op`.
    La { b: Reg, op: Storage },
    /// `5C` CALHI: B(b) <- B(base) + the signed immediate.
    Calhi { b: Reg, base: Reg, imm: Imm16 },
    /// `64` LVT: B(b) <- the address in the tagged pointer at `op`, its type allowed by `mask`;
    /// CC = the type.
    Lvt { b: Reg, mask: TypeMask, op: Storage },
    /// `65` STST: a tagged pointer of type `kind` to B(b) at the quadword `op`.
    Stst { b: Reg, kind: PointerType, op: Storage },
    /// `70` CALWR: B(b) <- B(base) + the signed word W(disp); `d2` is the D2 field (0 where met).
    Calwr { b: Reg, base: Reg, disp: Reg, d2: Disp },
    /// `73` LVTS: LVT of the invocation pointer STSTS stores; `x` is not compared.
    Lvts { b: Reg, x: Imm4, op: Storage },
    /// `7C` LVTNU: LVT taking a null pointer (any untagged quadword loads the null address, CC 1),
    /// the run stopping where LVT's extender check would fail.
    Lvtnu { b: Reg, mask: TypeMask, op: Storage },
    /// `82` CAA: compare the quadword alignment of B(first) and B(second); W(count) <- the bytes
    /// from B(first) to its next quadword boundary; `d2` is the D2 field (0 where met).
    Caa { first: Reg, count: Reg, second: Reg, d2: Disp },
    /// `8A` CALX: B(b) += (R(index) - 1) * size.
    Calx { b: Reg, index: Reg, size: Imm16 },
    /// `8B` CALXW: B(b) += (W(index) - 1) * size.
    Calxw { b: Reg, index: Reg, size: Imm16 },
    /// `8D` CALHIL: B(b) <- B(base) + the immediate (signed, as CALHI's).
    Calhil { b: Reg, base: Reg, imm: Imm16 },
    /// `93` LSOP: B(b) <- B(base)'s segment group | (its space locator + the word at `op`).
    Lsop { b: Reg, base: Reg, op: Storage },
    /// `A4` EXTAG: the halfword `op1` <- one bit per tagged quadword of the `len` bytes at `op2`.
    Extag { len: Length, op1: Storage, op2: Storage },
    /// `A5` INTAG: the quadwords of the `len` bytes at `op1` tagged by the bits of the halfword
    /// `op2`.
    Intag { len: Length, op1: Storage, op2: Storage },
    /// `AD` CSA: B(b) += (the halfword at `op` - 1) * size.
    Csa { b: Reg, op: Storage, size: Imm16 },
    /// `AF` CSACH: B(b) <- B(base) + (the halfword index at `op2` - 1) * size, the limit and size
    /// at `op1`.
    Csach { b: Reg, base: Reg, op1: Storage, op2: Storage },
    /// `B1` CALWI: B(b) <- B(base) + the 32-bit immediate.
    Calwi { b: Reg, base: Reg, imm: Imm32 },
    /// `B4` MVAST: the 16 bytes at `op2` to `op1`, tagged.
    Mvast { op1: Storage, op2: Storage },
    /// `B5` MVCAT: `len` bytes from `op2` to `op1`, the whole quadwords' tags kept.
    Mvcat { len: Length, op1: Storage, op2: Storage },
    /// `BE x0` AHSPOI: the space pointer at `op` advanced by the signed immediate; B(b) <- the
    /// new address (SC21 p.10-12).
    Ahspoi { b: Reg, op: Storage, imm: Imm16 },
    /// `BE x1` AHSPO: the same by the signed halfword at `disp` (p.10-10).
    Ahspo { b: Reg, op: Storage, disp: Storage },
    /// `BE x2` AFSPO: the same by the signed word at `disp` (p.10-4).
    Afspo { b: Reg, op: Storage, disp: Storage },
    /// `BF` CSAC: CSACH with a word index.
    Csac { b: Reg, base: Reg, op1: Storage, op2: Storage },
    /// `79 e8` ST2: the translator's save set (B1 B2 B4 B5 B6, R14, BF) at `op`; r = 1 where met.
    St2 { r: Reg, op: Storage },
    /// `79 eB`: the tags of the frame B(frame) names into the sector header at `header` and the
    /// page.
    TagsToHeader { frame: Reg, header: Storage },
    /// `79 eC`: the tags of the frame B(frame) names from the sector header at `header` and the
    /// page.
    TagsFromHeader { frame: Reg, header: Storage },
    /// `79 eD` TPTAG: CC <- the tag of the quadword holding `op` (r 0 where met).
    Tptag { r: Reg, op: Storage },
    /// `83 e7`: B(b) <- the V=R address of the real address in the word at `op`.
    VrOfWord7 { b: Reg, op: Storage },
    /// `83 e8`: B(b) <- the V=R address of the real address in the word at `op` (as e7).
    VrOfWord8 { b: Reg, op: Storage },
    /// `83 e9` STSOP: the word at `op` <- B(b)'s offset above its space locator.
    Stsop { b: Reg, op: Storage },
    /// `83 eB`: the 8-byte pointer `[the PD entry's +0E halfword][B(b)]` at `op`.
    PdePointer { b: Reg, op: Storage },
    /// `83 eC`: the word at `op` <- B(b)'s offset from its LSGB base.
    StoreOffset { b: Reg, op: Storage },
}

impl Pointer {
    /// The address or pointer instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Pointer> {
        let r = &i.raw;
        let hi = Reg::new(r[1] >> 4);
        let lo = r[1] & 15;
        let op23 = || Storage::from_bytes(r[2], r[3]);
        let op45 = || Storage::from_bytes(r[4], r[5]);
        let i16_23 = || Imm16::new(u16::from_be_bytes([r[2], r[3]]));
        Some(match r[0] {
            0x0D if lo == 0xD => Pointer::Lsgb { b: hi },
            0x45 => Pointer::Ststs { b: hi, x: Imm4::new(lo), op: op23() },
            0x4C => Pointer::Cal { b: hi, base: Reg::new(lo), op: op23() },
            0x4D => Pointer::Calh { b: hi, base: Reg::new(lo), op: op23() },
            0x53 => Pointer::La { b: hi, op: op23() },
            0x5C => Pointer::Calhi { b: hi, base: Reg::new(lo), imm: i16_23() },
            0x64 => Pointer::Lvt { b: hi, mask: TypeMask::new(lo), op: op23() },
            0x65 => Pointer::Stst { b: hi, kind: PointerType::from_bits(lo >> 2), op: op23() },
            0x70 => {
                let s = op23();
                Pointer::Calwr { b: hi, base: Reg::new(lo), disp: s.base, d2: s.disp }
            }
            0x73 => Pointer::Lvts { b: hi, x: Imm4::new(lo), op: op23() },
            0x7C => Pointer::Lvtnu { b: hi, mask: TypeMask::new(lo), op: op23() },
            0x82 => {
                let s = op23();
                Pointer::Caa { first: hi, count: Reg::new(lo), second: s.base, d2: s.disp }
            }
            0x8A => Pointer::Calx { b: hi, index: Reg::new(lo), size: i16_23() },
            0x8B => Pointer::Calxw { b: hi, index: Reg::new(lo), size: i16_23() },
            0x8D => Pointer::Calhil { b: hi, base: Reg::new(lo), imm: i16_23() },
            0x93 => Pointer::Lsop { b: hi, base: Reg::new(lo), op: op23() },
            0xA4 => Pointer::Extag { len: Length::new(r[1]), op1: op23(), op2: op45() },
            0xA5 => Pointer::Intag { len: Length::new(r[1]), op1: op23(), op2: op45() },
            0xAD => Pointer::Csa { b: hi, op: op23(), size: Imm16::new(u16::from_be_bytes([r[4], r[5]])) },
            0xAF => Pointer::Csach { b: hi, base: Reg::new(lo), op1: op23(), op2: op45() },
            0xB1 => Pointer::Calwi { b: hi, base: Reg::new(lo), imm: Imm32::new(u32::from_be_bytes([r[2], r[3], r[4], r[5]])) },
            0xB4 => Pointer::Mvast { op1: op23(), op2: op45() },
            0xB5 => Pointer::Mvcat { len: Length::new(r[1]), op1: op23(), op2: op45() },
            0xBF => Pointer::Csac { b: hi, base: Reg::new(lo), op1: op23(), op2: op45() },
            0xBE => match lo {
                0x0 => Pointer::Ahspoi { b: hi, op: op23(), imm: Imm16::new(u16::from_be_bytes([r[4], r[5]])) },
                0x1 => Pointer::Ahspo { b: hi, op: op23(), disp: op45() },
                0x2 => Pointer::Afspo { b: hi, op: op23(), disp: op45() },
                _ => return None,
            },
            0x79 => match lo {
                0x8 => Pointer::St2 { r: hi, op: op23() },
                0xB => Pointer::TagsToHeader { frame: hi, header: op23() },
                0xC => Pointer::TagsFromHeader { frame: hi, header: op23() },
                0xD => Pointer::Tptag { r: hi, op: op23() },
                _ => return None,
            },
            0x83 => match lo {
                0x7 => Pointer::VrOfWord7 { b: hi, op: op23() },
                0x8 => Pointer::VrOfWord8 { b: hi, op: op23() },
                0x9 => Pointer::Stsop { b: hi, op: op23() },
                0xB => Pointer::PdePointer { b: hi, op: op23() },
                0xC => Pointer::StoreOffset { b: hi, op: op23() },
                _ => return None,
            },
            _ => return None,
        })
    }

    /// The name: this crate's name, or for a form it leaves unnamed the dotted
    /// opcode.extender (`79.B`: opcode 79, extender B).
    /// The status: the S/38's are documented, the AS/400 additions undocumented.
    pub fn name(self) -> Name {
        use Status::*;
        let (mnemonic, status) = match self {
            Pointer::Lsgb { .. } => ("LSGB", Undocumented),
            Pointer::Ststs { .. } => ("STSTS", Undocumented),
            Pointer::Cal { .. } => ("CAL", Documented),
            Pointer::Calh { .. } => ("CALH", Documented),
            Pointer::La { .. } => ("LA", Documented),
            Pointer::Calhi { .. } => ("CALHI", Documented),
            Pointer::Lvt { .. } => ("LVT", Documented),
            Pointer::Ahspoi { .. } => ("AHSPOI", Documented),
            Pointer::Ahspo { .. } => ("AHSPO", Documented),
            Pointer::Afspo { .. } => ("AFSPO", Documented),
            Pointer::Stst { .. } => ("STST", Documented),
            Pointer::Calwr { .. } => ("CALWR", Undocumented),
            Pointer::Lvts { .. } => ("LVTS", Undocumented),
            Pointer::Lvtnu { .. } => ("LVTNU", Undocumented),
            Pointer::Caa { .. } => ("CAA", Undocumented),
            Pointer::Calx { .. } => ("CALX", Undocumented),
            Pointer::Calxw { .. } => ("CALXW", Undocumented),
            Pointer::Calhil { .. } => ("CALHIL", Undocumented),
            Pointer::Lsop { .. } => ("LSOP", Documented),
            Pointer::Extag { .. } => ("EXTAG", Documented),
            Pointer::Intag { .. } => ("INTAG", Documented),
            Pointer::Csa { .. } => ("CSA", Documented),
            Pointer::Csach { .. } => ("CSACH", Documented),
            Pointer::Calwi { .. } => ("CALWI", Undocumented),
            Pointer::Mvast { .. } => ("MVAST", Documented),
            Pointer::Mvcat { .. } => ("MVCAT", Documented),
            Pointer::Csac { .. } => ("CSAC", Documented),
            Pointer::St2 { .. } => ("ST2", Undocumented),
            Pointer::TagsToHeader { .. } => ("79.B", Undocumented),
            Pointer::TagsFromHeader { .. } => ("79.C", Undocumented),
            Pointer::Tptag { .. } => ("TPTAG", Undocumented),
            Pointer::VrOfWord7 { .. } => ("83.7", Undocumented),
            Pointer::VrOfWord8 { .. } => ("83.8", Undocumented),
            Pointer::Stsop { .. } => ("STSOP", Documented),
            Pointer::PdePointer { .. } => ("83.B", Undocumented),
            Pointer::StoreOffset { .. } => ("83.C", Undocumented),
        };
        Name { mnemonic, status }
    }

    /// The operands as text, in the named style.
    pub fn operands(self) -> String {
        match self {
            Pointer::Lsgb { b } => format!("B{b}"),
            Pointer::Ststs { b, x, op } | Pointer::Lvts { b, x, op } => format!("B{b},{op},x{x}"),
            Pointer::Cal { b, base, op } | Pointer::Calh { b, base, op } | Pointer::Lsop { b, base, op } => {
                format!("B{b},B{base},{op}")
            }
            Pointer::La { b, op } => format!("B{b},{op}"),
            Pointer::Calhi { b, base, imm } | Pointer::Calhil { b, base, imm } => format!("B{b},B{base},{imm}"),
            Pointer::Lvt { b, mask, op } | Pointer::Lvtnu { b, mask, op } => format!("B{b},{op},{mask}"),
            Pointer::Stst { b, kind, op } => format!("B{b},{op},type {}", kind.bits()),
            Pointer::Calwr { b, base, disp, d2 } => {
                if d2.bits() == 0 {
                    format!("B{b},B{base},W{disp}")
                } else {
                    format!("B{b},B{base},W{disp},{d2}")
                }
            }
            Pointer::Caa { first, count, second, d2 } => {
                if d2.bits() == 0 {
                    format!("B{first},W{count},B{second}")
                } else {
                    format!("B{first},W{count},B{second},{d2}")
                }
            }
            Pointer::Calx { b, index, size } => format!("B{b},R{index},{size}"),
            Pointer::Calxw { b, index, size } => format!("B{b},W{index},{size}"),
            Pointer::Extag { len, op1, op2 } | Pointer::Intag { len, op1, op2 } | Pointer::Mvcat { len, op1, op2 } => {
                format!("{op1},{op2},{len}")
            }
            Pointer::Csa { b, op, size } => format!("B{b},{op},{size}"),
            Pointer::Csach { b, base, op1, op2 } | Pointer::Csac { b, base, op1, op2 } => format!("B{b},B{base},{op1},{op2}"),
            Pointer::Calwi { b, base, imm } => format!("B{b},B{base},{imm}"),
            Pointer::Mvast { op1, op2 } => format!("{op1},{op2}"),
            Pointer::Ahspoi { b, op, imm } => format!("B{b},{op},{imm}"),
            Pointer::Ahspo { b, op, disp } | Pointer::Afspo { b, op, disp } => format!("B{b},{op},{disp}"),
            Pointer::St2 { r, op } | Pointer::Tptag { r, op } => format!("{r},{op}"),
            Pointer::TagsToHeader { frame, header } | Pointer::TagsFromHeader { frame, header } => format!("B{frame},{header}"),
            Pointer::VrOfWord7 { b, op }
            | Pointer::VrOfWord8 { b, op }
            | Pointer::Stsop { b, op }
            | Pointer::PdePointer { b, op }
            | Pointer::StoreOffset { b, op } => format!("B{b},{op}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, ilen};

    /// Whether opcode `op` with second byte `second` is one of the family's forms.
    fn ours(op: u8, second: u8) -> bool {
        let e = second & 15;
        match op {
            0x0D => e == 0xD,
            0x79 => matches!(e, 0x8 | 0xB | 0xC | 0xD),
            0x83 => matches!(e, 0x7 | 0x8 | 0x9 | 0xB | 0xC),
            0xBE => e <= 0x2,
            _ => [
                0x45, 0x4C, 0x4D, 0x53, 0x5C, 0x64, 0x65, 0x70, 0x73, 0x7C, 0x82, 0x8A, 0x8B, 0x8D, 0x93, 0xA4, 0xA5, 0xAD, 0xAF, 0xB1, 0xB4,
                0xB5, 0xBF,
            ]
            .contains(&op),
        }
    }

    /// Every address and pointer form decodes to the family, `Insn::name` names it by the
    /// family's mnemonic, and it prints; no other form decodes to it.
    #[test]
    fn the_pointer_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0x00u8, 0xA5].into_iter().chain((0..16).map(|e| 0x10 | e)).collect();
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Pointer::decode(&i) {
                    Some(p) => {
                        assert!(ours(op, second), "{op:02X} {second:02X} is not a pointer form");
                        assert_eq!(p.name().mnemonic, i.name().unwrap().mnemonic, "{op:02X} {second:02X}");
                        assert!(!p.name().mnemonic.is_empty());
                        assert!(!p.operands().is_empty());
                    }
                    None => assert!(!ours(op, second), "{op:02X} {second:02X} did not decode"),
                }
            }
        }
    }

    #[test]
    fn operands_are_the_bytes_the_formats_give() {
        let i = decode(&[0x65, 0x38, 0x50, 0x10], 0).unwrap();
        assert_eq!(
            Pointer::decode(&i),
            Some(Pointer::Stst { b: Reg::new(3), kind: PointerType::Space, op: Storage::from_bytes(0x50, 0x10) })
        );
        assert_eq!(Pointer::decode(&i).unwrap().operands(), "B3,010(B5),type 2");
        let i = decode(&[0x70, 0x12, 0x30, 0x00], 0).unwrap();
        assert_eq!(
            Pointer::decode(&i),
            Some(Pointer::Calwr { b: Reg::new(1), base: Reg::new(2), disp: Reg::new(3), d2: Disp::new(0) })
        );
        let i = decode(&[0xB1, 0x46, 0x00, 0x00, 0x81, 0x10], 0).unwrap();
        assert_eq!(Pointer::decode(&i), Some(Pointer::Calwi { b: Reg::new(4), base: Reg::new(6), imm: Imm32::new(0x8110) }));
        assert_eq!(Pointer::decode(&i).unwrap().operands(), "B4,B6,00008110");
        let i = decode(&[0xB5, 0x0F, 0x20, 0x00, 0x30, 0x08], 0).unwrap();
        assert_eq!(
            Pointer::decode(&i),
            Some(Pointer::Mvcat { len: Length::new(0x0F), op1: Storage::from_bytes(0x20, 0x00), op2: Storage::from_bytes(0x30, 0x08) })
        );
        assert_eq!(Pointer::decode(&i).unwrap().operands(), "000(B2),008(B3),L0F");
        let i = decode(&[0x0D, 0x7D], 0).unwrap();
        assert_eq!(Pointer::decode(&i), Some(Pointer::Lsgb { b: Reg::new(7) }));
        let i = decode(&[0x79, 0x5E, 0x00, 0x00], 0).unwrap();
        assert_eq!(Pointer::decode(&i), None);
    }
}
