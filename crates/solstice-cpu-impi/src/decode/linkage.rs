//! Supervisor linkage and the exception forms: the stack, the supervisor links (SVL, the
//! implicit SVLs of PPR, MPL and DPL) and their exit, the function call through the FRAT,
//! SC21-9037-03 ch. 6 and ch. 10, and the AS/400's mode forms of `6D` and `EE` trace hooks.

use super::types::{Imm16, Imm4, Imm8, Mask, Reg, Storage};
use super::{Insn, Name, Status};

/// A decoded supervisor-linkage instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Linkage {
    /// `1B` STACK: push a stack entry of R(size) bytes on the stack B(stack) addresses; R(stack)
    /// <- the new entry's offset.
    Stack { stack: Reg, size: Reg },
    /// `2B` UNSTK: R(stack) <- the previous entry's offset, from the entry B(stack) addresses.
    Unstk { stack: Reg },
    /// `1F` SVLM: SVL `index` when the task's SVL-monitored mode bit is on.
    Svlm { index: Imm8 },
    /// `3E` SVX: supervisor link exit.
    Svx,
    /// `3F` SVL0: supervisor link through SVL table entry `index`.
    Svl0 { index: Imm8 },
    /// `5B` SVLM1: SVL1 when the task's mode bit 10 is on.
    Svlm1 { index: Imm8, op: Storage },
    /// `5D` SVL1: SVL `index`, B1 <- the address of `op`.
    Svl1 { index: Imm8, op: Storage },
    /// `6B` SVL0C: SVL0 to `index` when the condition code is in `mask` (meaning from its use).
    Svl0c { mask: Mask, index: Imm8 },
    /// `DF` SVL2: SVL `index`, B1 / B2 <- the addresses of `op1` / `op2`.
    Svl2 { index: Imm8, op1: Storage, op2: Storage },
    /// `A8` FNC2: function call double through FRAT entry `index`, B1 / B2 <- the addresses of
    /// `op1` / `op2`.
    Fnc2 { index: Imm8, op1: Storage, op2: Storage },
    /// `E8` PPR: perform paging request (SC21-9037-03 p.10-306), an implicit SVL with index E8; `ibyte` -> rE.
    Ppr { ibyte: Imm8, op1: Storage, op2: Storage },
    /// `F9` MPL: multiply packed long, an implicit SVL with index F9; `ibyte` -> rE.
    Mpl { ibyte: Imm8, op1: Storage, op2: Storage },
    /// `FA` DPL: divide packed long, an implicit SVL with index FA; `ibyte` -> rE.
    Dpl { ibyte: Imm8, op1: Storage, op2: Storage },
    /// `6D e9`: a no-op reading its halfword operand (unnamed extender).
    Form6d9 { op: Storage },
    /// `6D eB`: a processor mode set (`flag` 1) or reset (0), a no-op here (unnamed extender;
    /// the operand unused).
    ModeSet { flag: Imm4, op: Storage },
    /// `6D eD` SETPEM: set the program-event-monitoring controls (meaning from its use; PEM not
    /// modelled).
    Setpem { half: Reg, op: Storage },
    /// `6D eF` TRYLK (this crate's name; an unnamed AS/400 extender): receive the counter at
    /// `lock` without waiting, with function 2 taking it as a lock.  `function` is the high
    /// nibble of the second byte; the licensed internal code uses 0 and 2.
    Trylk { function: Imm4, lock: Storage },
    /// `EE`: a trace hook, `kind` the byte after the opcode, `hook` the hook id, `word` the
    /// trailing halfword (meaning from its use).
    Trace { kind: Imm8, hook: Imm16, word: Imm16 },
}

impl Linkage {
    /// The supervisor-linkage instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Linkage> {
        let r = &i.raw;
        let hi = Reg::new(r[1] >> 4);
        let lo = r[1] & 15;
        let op23 = || Storage::from_bytes(r[2], r[3]);
        let op45 = || Storage::from_bytes(r[4], r[5]);
        Some(match r[0] {
            0x1B => Linkage::Stack { stack: hi, size: Reg::new(lo) },
            0x2B => Linkage::Unstk { stack: hi },
            0x1F => Linkage::Svlm { index: Imm8::new(r[1]) },
            0x3E => Linkage::Svx,
            0x3F => Linkage::Svl0 { index: Imm8::new(r[1]) },
            0x5B => Linkage::Svlm1 { index: Imm8::new(r[1]), op: op23() },
            0x5D => Linkage::Svl1 { index: Imm8::new(r[1]), op: op23() },
            0x6B => Linkage::Svl0c { mask: Mask::new(lo), index: Imm8::new(r[2]) },
            0xDF => Linkage::Svl2 { index: Imm8::new(r[1]), op1: op23(), op2: op45() },
            0xA8 => Linkage::Fnc2 { index: Imm8::new(r[1]), op1: op23(), op2: op45() },
            0xE8 => Linkage::Ppr { ibyte: Imm8::new(r[1]), op1: op23(), op2: op45() },
            0xF9 => Linkage::Mpl { ibyte: Imm8::new(r[1]), op1: op23(), op2: op45() },
            0xFA => Linkage::Dpl { ibyte: Imm8::new(r[1]), op1: op23(), op2: op45() },
            0x6D => match lo {
                0x9 => Linkage::Form6d9 { op: op23() },
                0xB => Linkage::ModeSet { flag: Imm4::new(r[1] >> 4), op: op23() },
                0xD => Linkage::Setpem { half: hi, op: op23() },
                0xF => Linkage::Trylk { function: Imm4::new(r[1] >> 4), lock: op23() },
                _ => return None,
            },
            0xEE => Linkage::Trace {
                kind: Imm8::new(r[1]),
                hook: Imm16::new(u16::from_be_bytes([r[2], r[3]])),
                word: Imm16::new(u16::from_be_bytes([r[4], r[5]])),
            },
            _ => return None,
        })
    }

    /// The name: this crate's name (SVL0C, SETPEM for AS/400 additions), or for the forms
    /// it leaves unnamed the dotted opcode.extender (`6D.9`) or the opcode alone (`EE`).
    /// The status: the S/38's are documented, the AS/400 additions undocumented.
    pub fn name(self) -> Name {
        use Status::*;
        let (mnemonic, status) = match self {
            Linkage::Stack { .. } => ("STACK", Documented),
            Linkage::Unstk { .. } => ("UNSTK", Documented),
            Linkage::Svlm { .. } => ("SVLM", Documented),
            Linkage::Svx => ("SVX", Documented),
            Linkage::Svl0 { .. } => ("SVL0", Documented),
            Linkage::Svlm1 { .. } => ("SVLM1", Documented),
            Linkage::Svl1 { .. } => ("SVL1", Documented),
            Linkage::Svl0c { .. } => ("SVL0C", Undocumented),
            Linkage::Svl2 { .. } => ("SVL2", Documented),
            Linkage::Fnc2 { .. } => ("FNC2", Documented),
            Linkage::Ppr { .. } => ("PPR", Documented),
            Linkage::Mpl { .. } => ("MPL", Documented),
            Linkage::Dpl { .. } => ("DPL", Documented),
            Linkage::Form6d9 { .. } => ("6D.9", Undocumented),
            Linkage::ModeSet { .. } => ("6D.B", Undocumented),
            Linkage::Setpem { .. } => ("SETPEM", Undocumented),
            Linkage::Trylk { .. } => ("TRYLK", Undocumented),
            Linkage::Trace { .. } => ("EE", Undocumented),
        };
        Name { mnemonic, status }
    }

    /// The operands as text, in the named style (empty for SVX).
    pub fn operands(self) -> String {
        match self {
            Linkage::Stack { stack, size } => format!("B{stack},R{size}"),
            Linkage::Unstk { stack } => format!("B{stack}"),
            Linkage::Svlm { index } | Linkage::Svl0 { index } => format!("{index}"),
            Linkage::Svx => String::new(),
            Linkage::Svlm1 { index, op } | Linkage::Svl1 { index, op } => format!("{index},{op}"),
            Linkage::Svl0c { mask, index } => format!("{index},{mask}"),
            Linkage::Svl2 { index, op1, op2 } | Linkage::Fnc2 { index, op1, op2 } => format!("{index},{op1},{op2}"),
            Linkage::Ppr { ibyte, op1, op2 } | Linkage::Mpl { ibyte, op1, op2 } | Linkage::Dpl { ibyte, op1, op2 } => {
                format!("{op1},{op2},{ibyte}")
            }
            Linkage::Form6d9 { op } => format!("{op}"),
            Linkage::ModeSet { flag, op } => format!("{flag},{op}"),
            Linkage::Setpem { half, op } => format!("H{half},{op}"),
            Linkage::Trylk { function, lock } => format!("{function},{lock}"),
            Linkage::Trace { kind, hook, word } => format!("{kind},{hook},{word}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, ilen};

    /// Whether opcode `op` with second byte `second` is one of the family's forms.
    fn ours(op: u8, second: u8) -> bool {
        match op {
            0x1B | 0x2B | 0x1F | 0x3E | 0x3F | 0x5B | 0x5D | 0x6B | 0xDF | 0xA8 | 0xE8 | 0xF9 | 0xFA | 0xEE => true,
            0x6D => matches!(second & 15, 0x9 | 0xB | 0xD | 0xF),
            _ => false,
        }
    }

    /// Every supervisor-linkage form decodes to the family, `Insn::name` names it by the
    /// family's mnemonic, and it prints; no other form decodes to it.
    #[test]
    fn the_linkage_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0x00u8, 0xA5].into_iter().chain((0..16).map(|e| 0x10 | e)).collect();
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Linkage::decode(&i) {
                    Some(l) => {
                        assert!(ours(op, second), "{op:02X} {second:02X} is not a linkage form");
                        assert_eq!(l.name().mnemonic, i.name().unwrap().mnemonic, "{op:02X} {second:02X}");
                        assert!(!l.name().mnemonic.is_empty());
                        assert_eq!(l.operands().is_empty(), l == Linkage::Svx, "{op:02X} {second:02X}");
                    }
                    None => assert!(!ours(op, second), "{op:02X} {second:02X} did not decode"),
                }
            }
        }
    }

    #[test]
    fn operands_are_the_bytes_the_formats_give() {
        let i = decode(&[0x1B, 0x3F], 0).unwrap();
        assert_eq!(Linkage::decode(&i), Some(Linkage::Stack { stack: Reg::new(3), size: Reg::new(0xF) }));
        assert_eq!(Linkage::decode(&i).unwrap().operands(), "B3,RF");
        let i = decode(&[0x6B, 0x04, 0x11, 0x04], 0).unwrap();
        assert_eq!(Linkage::decode(&i), Some(Linkage::Svl0c { mask: Mask::new(4), index: Imm8::new(0x11) }));
        let i = decode(&[0x5D, 0x42, 0x30, 0x18], 0).unwrap();
        assert_eq!(Linkage::decode(&i), Some(Linkage::Svl1 { index: Imm8::new(0x42), op: Storage::from_bytes(0x30, 0x18) }));
        assert_eq!(Linkage::decode(&i).unwrap().operands(), "42,018(B3)");
        let i = decode(&[0xE8, 0x07, 0x10, 0x20, 0x30, 0x40], 0).unwrap();
        assert_eq!(
            Linkage::decode(&i),
            Some(Linkage::Ppr { ibyte: Imm8::new(7), op1: Storage::from_bytes(0x10, 0x20), op2: Storage::from_bytes(0x30, 0x40) })
        );
        let i = decode(&[0xEE, 0x02, 0x41, 0x23, 0x00, 0x00], 0).unwrap();
        assert_eq!(Linkage::decode(&i), Some(Linkage::Trace { kind: Imm8::new(2), hook: Imm16::new(0x4123), word: Imm16::new(0) }));
        assert_eq!(Linkage::decode(&i).unwrap().operands(), "02,4123,0000");
        let i = decode(&[0x6D, 0x2F, 0x30, 0x00], 0).unwrap();
        assert_eq!(Linkage::decode(&i), Some(Linkage::Trylk { function: Imm4::new(2), lock: Storage::from_bytes(0x30, 0) }));
        assert_eq!(Linkage::decode(&i).unwrap().operands(), "2,000(B3)");
        let i = decode(&[0x6D, 0x07, 0x00, 0x00], 0).unwrap();
        assert_eq!(Linkage::decode(&i), None);
    }
}
