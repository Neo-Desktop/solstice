//! Hold records: the instructions that grant and free a hold (a lock) on an object through the
//! hold hash table and its chains of hold records, SCB and RCB, which mark a chain busy and
//! reset it, and RAHR, which returns a hold record to the available chain, SC21-9037-03
//! p.9-31..9-35 and ch. 10 (the AS/400 layout in `system/hold.rs`).

use super::types::{Reg, Storage};
use super::{Insn, Name, Status};

/// A decoded hold-record instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// `46` GHRF: grant the hold the hold request block `hrb` gives on the object B(object)
    /// addresses; B(hr) <- the hold record.
    Ghrf { hr: Reg, object: Reg, hrb: Storage },
    /// `47` FHRF: free the hold `hrb` gives on the object B(object) addresses; B(hr) <- the
    /// hold record.
    Fhrf { hr: Reg, object: Reg, hrb: Storage },
    /// `56` GHR: GHRF without the chain-busy test.
    Ghr { hr: Reg, object: Reg, hrb: Storage },
    /// `57` FHR: FHRF without the chain-busy test.
    Fhr { hr: Reg, object: Reg, hrb: Storage },
    /// `36` SCB: B(hr) <- the first hold record of the chain of the object B(object)
    /// addresses, the chain set busy.
    Scb { hr: Reg, object: Reg },
    /// `0D x5` RAHR: return the hold record at the offset in W(hr) (R(hr), a halfword index,
    /// on V2) to the available chain.
    Rahr { hr: Reg },
    /// `0D x6` RCB: reset the busy flag of the chain of the object B(object) addresses.
    Rcb { object: Reg },
}

impl Hold {
    /// The hold-record instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Hold> {
        let r = &i.raw;
        let hr = Reg::new(r[1] >> 4);
        let object = Reg::new(r[1] & 15);
        let op23 = || Storage::from_bytes(r[2], r[3]);
        Some(match r[0] {
            0x46 => Hold::Ghrf { hr, object, hrb: op23() },
            0x47 => Hold::Fhrf { hr, object, hrb: op23() },
            0x56 => Hold::Ghr { hr, object, hrb: op23() },
            0x57 => Hold::Fhr { hr, object, hrb: op23() },
            0x36 => Hold::Scb { hr, object },
            0x0D => match r[1] & 15 {
                0x5 => Hold::Rahr { hr },
                0x6 => Hold::Rcb { object: hr },
                _ => return None,
            },
            _ => return None,
        })
    }

    /// The name, this crate's name.
    /// The status: every hold-record form is the S/38's, documented.
    pub fn name(self) -> Name {
        let mnemonic = match self {
            Hold::Ghrf { .. } => "GHRF",
            Hold::Fhrf { .. } => "FHRF",
            Hold::Ghr { .. } => "GHR",
            Hold::Fhr { .. } => "FHR",
            Hold::Scb { .. } => "SCB",
            Hold::Rahr { .. } => "RAHR",
            Hold::Rcb { .. } => "RCB",
        };
        Name { mnemonic, status: Status::Documented }
    }

    /// The operands as text, in the named style.
    pub fn operands(self) -> String {
        match self {
            Hold::Ghrf { hr, object, hrb }
            | Hold::Fhrf { hr, object, hrb }
            | Hold::Ghr { hr, object, hrb }
            | Hold::Fhr { hr, object, hrb } => format!("B{hr},B{object},{hrb}"),
            Hold::Scb { hr, object } => format!("B{hr},B{object}"),
            Hold::Rahr { hr } => format!("{hr}"),
            Hold::Rcb { object } => format!("B{object}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, ilen};

    /// Whether opcode `op` with second byte `second` is one of the family's forms.
    fn ours(op: u8, second: u8) -> bool {
        matches!(op, 0x36 | 0x46 | 0x47 | 0x56 | 0x57) || op == 0x0D && matches!(second & 15, 0x5 | 0x6)
    }

    /// Every hold-record form decodes to the family, `Insn::name` names it by the family's
    /// mnemonic, and it prints; no other form decodes to it.
    #[test]
    fn the_hold_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0x00u8, 0xA5].into_iter().chain((0..16).map(|e| 0x10 | e)).collect();
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Hold::decode(&i) {
                    Some(h) => {
                        assert!(ours(op, second), "{op:02X} {second:02X} is not a hold form");
                        assert_eq!(h.name().mnemonic, i.name().unwrap().mnemonic, "{op:02X} {second:02X}");
                        assert!(!h.operands().is_empty());
                    }
                    None => assert!(!ours(op, second), "{op:02X} {second:02X} did not decode"),
                }
            }
        }
    }

    #[test]
    fn operands_are_the_bytes_the_formats_give() {
        let i = decode(&[0x46, 0x1C, 0x60, 0xD0], 0).unwrap();
        assert_eq!(
            Hold::decode(&i),
            Some(Hold::Ghrf { hr: Reg::new(1), object: Reg::new(0xC), hrb: Storage::from_bytes(0x60, 0xD0) })
        );
        assert_eq!(Hold::decode(&i).unwrap().operands(), "B1,BC,0D0(B6)");
        let i = decode(&[0x57, 0x23, 0x40, 0x04], 0).unwrap();
        assert_eq!(Hold::decode(&i), Some(Hold::Fhr { hr: Reg::new(2), object: Reg::new(3), hrb: Storage::from_bytes(0x40, 0x04) }));
        let i = decode(&[0x36, 0x45], 0).unwrap();
        assert_eq!(Hold::decode(&i), Some(Hold::Scb { hr: Reg::new(4), object: Reg::new(5) }));
        assert_eq!(Hold::decode(&i).unwrap().operands(), "B4,B5");
        let i = decode(&[0x0D, 0x56], 0).unwrap();
        assert_eq!(Hold::decode(&i), Some(Hold::Rcb { object: Reg::new(5) }));
        assert_eq!(Hold::decode(&i).unwrap().operands(), "B5");
        let i = decode(&[0x0D, 0xC5], 0).unwrap();
        assert_eq!(Hold::decode(&i), Some(Hold::Rahr { hr: Reg::new(0xC) }));
        let i = decode(&[0x0D, 0x57], 0).unwrap();
        assert_eq!(Hold::decode(&i), None);
    }
}
