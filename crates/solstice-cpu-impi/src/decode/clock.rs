//! Timers and the time of day: the interval timers, the clock comparator, the TOD clock and the
//! wait-state time, SC21-9037-03 ch. 10 (STWST an AS/400 addition).

use super::types::{Imm8, Reg, Storage};
use super::{Insn, Name, Status};

/// A decoded timer or time-of-day instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// `6A` SETIT: the interval timer `timer` names (0 the task's, 1 / 2 interval timer 2, 2
    /// repeating) <- the doubleword at `op`.
    Setit { timer: Imm8, op: Storage },
    /// `8C` STIT: the doubleword at `op` <- the interval timer `timer` names.
    Stit { timer: Imm8, op: Storage },
    /// `6D e2` SETCC: the clock comparator <- the doubleword at `op`.
    Setcc { op: Storage },
    /// `6D e3` STCC: the doubleword at `op` <- the clock comparator.
    Stcc { op: Storage },
    /// `6D e4` SETTOD: the TOD clock <- the doubleword at `op`.
    Settod { op: Storage },
    /// `6D e5` STTOD: the doubleword at `op` <- the TOD clock.
    Sttod { op: Storage },
    /// `6D eA` STWST: the doubleword at `op` <- the wait-state time of processor R(processor).
    Stwst { processor: Reg, op: Storage },
}

impl Clock {
    /// The timer or time-of-day instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Clock> {
        let r = &i.raw;
        let op23 = || Storage::from_bytes(r[2], r[3]);
        Some(match r[0] {
            0x6A => Clock::Setit { timer: Imm8::new(r[1]), op: op23() },
            0x8C => Clock::Stit { timer: Imm8::new(r[1]), op: op23() },
            0x6D => match r[1] & 15 {
                0x2 => Clock::Setcc { op: op23() },
                0x3 => Clock::Stcc { op: op23() },
                0x4 => Clock::Settod { op: op23() },
                0x5 => Clock::Sttod { op: op23() },
                0xA => Clock::Stwst { processor: Reg::new(r[1] >> 4), op: op23() },
                _ => return None,
            },
            _ => return None,
        })
    }

    /// The name: this crate's name (STWST for 6D eA, an AS/400 addition).
    /// The status: the S/38's are documented, the AS/400 additions undocumented.
    pub fn name(self) -> Name {
        use Status::*;
        let (mnemonic, status) = match self {
            Clock::Setit { .. } => ("SETIT", Documented),
            Clock::Stit { .. } => ("STIT", Documented),
            Clock::Setcc { .. } => ("SETCC", Documented),
            Clock::Stcc { .. } => ("STCC", Documented),
            Clock::Settod { .. } => ("SETTOD", Documented),
            Clock::Sttod { .. } => ("STTOD", Documented),
            Clock::Stwst { .. } => ("STWST", Undocumented),
        };
        Name { mnemonic, status }
    }

    /// The operands as text, in the named style.
    pub fn operands(self) -> String {
        match self {
            Clock::Setit { timer, op } | Clock::Stit { timer, op } => format!("{op},{timer}"),
            Clock::Setcc { op } | Clock::Stcc { op } | Clock::Settod { op } | Clock::Sttod { op } => format!("{op}"),
            Clock::Stwst { processor, op } => format!("{op},R{processor}"),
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
            0x6A | 0x8C => true,
            0x6D => matches!(second & 15, 0x2 | 0x3 | 0x4 | 0x5 | 0xA),
            _ => false,
        }
    }

    /// Every timer and time-of-day form decodes to the family, `Insn::name` names it by the
    /// family's mnemonic, and it prints; no other form decodes to it.
    #[test]
    fn the_clock_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0x00u8, 0xA5].into_iter().chain((0..16).map(|e| 0x10 | e)).collect();
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Clock::decode(&i) {
                    Some(c) => {
                        assert!(ours(op, second), "{op:02X} {second:02X} is not a clock form");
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
        let i = decode(&[0x6A, 0x02, 0x50, 0x10], 0).unwrap();
        assert_eq!(Clock::decode(&i), Some(Clock::Setit { timer: Imm8::new(2), op: Storage::from_bytes(0x50, 0x10) }));
        assert_eq!(Clock::decode(&i).unwrap().operands(), "010(B5),02");
        let i = decode(&[0x6D, 0x14, 0x30, 0x08], 0).unwrap();
        assert_eq!(Clock::decode(&i), Some(Clock::Settod { op: Storage::from_bytes(0x30, 0x08) }));
        let i = decode(&[0x6D, 0x3A, 0x20, 0x00], 0).unwrap();
        assert_eq!(Clock::decode(&i), Some(Clock::Stwst { processor: Reg::new(3), op: Storage::from_bytes(0x20, 0x00) }));
        assert_eq!(Clock::decode(&i).unwrap().operands(), "000(B2),R3");
        let i = decode(&[0x6D, 0x16, 0x00, 0x00], 0).unwrap();
        assert_eq!(Clock::decode(&i), None);
    }
}
