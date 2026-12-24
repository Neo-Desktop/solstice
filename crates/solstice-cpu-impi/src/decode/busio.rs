//! Bus I/O: the AS/400 forms of the extended opcode `0D` that hand a 64-byte bus operation
//! block to the bus (as VLIC's bus manager and IOP request paths use them).

use super::types::Reg;
use super::{Insn, Name, Status};

/// A decoded bus I/O instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busio {
    /// `0D x8`: the bus operation whose block B(block) addresses, the processor waiting for it.
    Operate { block: Reg },
    /// `0D x7`: the bus operation whose block B(block) addresses, asynchronous: its end comes
    /// later.
    OperateAsync { block: Reg },
}

impl Busio {
    /// The bus I/O instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Busio> {
        let r = &i.raw;
        let hi = Reg::new(r[1] >> 4);
        Some(match (r[0], r[1] & 15) {
            (0x0D, 0x8) => Busio::Operate { block: hi },
            (0x0D, 0x7) => Busio::OperateAsync { block: hi },
            _ => return None,
        })
    }

    /// The name: this crate names neither form, so `0D.8` (opcode 0D, extender 8).
    /// The status: the S/38's are documented, the AS/400 additions undocumented.
    pub fn name(self) -> Name {
        let mnemonic = match self {
            Busio::Operate { .. } => "0D.8",
            Busio::OperateAsync { .. } => "0D.7",
        };
        Name { mnemonic, status: Status::Undocumented }
    }

    /// The operands as text, in the named style.
    pub fn operands(self) -> String {
        match self {
            Busio::Operate { block } | Busio::OperateAsync { block } => format!("B{block}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, ilen};

    /// Whether opcode `op` with second byte `second` is one of the family's forms.
    fn ours(op: u8, second: u8) -> bool {
        op == 0x0D && matches!(second & 15, 0x7 | 0x8)
    }

    /// Every bus I/O form decodes to the family, `Insn::name` names it by the family's mnemonic,
    /// and it prints; no other form decodes to it.
    #[test]
    fn the_busio_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0x00u8, 0xA5].into_iter().chain((0..16).map(|e| 0x10 | e)).collect();
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Busio::decode(&i) {
                    Some(p) => {
                        assert!(ours(op, second), "{op:02X} {second:02X} is not a bus I/O form");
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
        let i = decode(&[0x0D, 0x38], 0).unwrap();
        assert_eq!(Busio::decode(&i), Some(Busio::Operate { block: Reg::new(3) }));
        assert_eq!(Busio::decode(&i).unwrap().operands(), "B3");
        let i = decode(&[0x0D, 0xA7], 0).unwrap();
        assert_eq!(Busio::decode(&i), Some(Busio::OperateAsync { block: Reg::new(0xA) }));
        assert_eq!(Busio::decode(&i).unwrap().name().mnemonic, "0D.7");
        let i = decode(&[0x0D, 0x39], 0).unwrap();
        assert_eq!(Busio::decode(&i), None);
        let i = decode(&[0x36, 0x12], 0).unwrap();
        assert_eq!(Busio::decode(&i), None);
    }
}
