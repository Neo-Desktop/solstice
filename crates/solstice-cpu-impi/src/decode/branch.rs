//! Branch and linkage: the instructions that set the IAR (and B0), SC21-9037-03 ch. 10.

use super::types::{ByteReg, Imm8, Jump, Mask, PointerType, Reg, Storage, Target};
use super::{Insn, Name, Status};

/// A decoded branch or linkage instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch {
    /// `1E` BI: branch internal, to the address in B(b) (same segment group as B0).
    Bi { b: Reg },
    /// `2E` BR: IAR <- R(r).
    Br { r: Reg },
    /// `2F` BRL: IAR <- R(r), B0 <- B(b).
    Brl { r: Reg, b: Reg },
    /// `4E` JC: jump `jump` bytes on when the CC is in `mask`.
    Jc { mask: Mask, jump: Jump },
    /// `4F` BAL: R(link) <- the next IAR, then branch.
    Bal { link: Reg, target: Target },
    /// `5E` JBN: jump when every bit of `bits` is on in byte register `r` (a zero mask never jumps).
    Jbn { r: ByteReg, bits: Imm8, jump: Jump },
    /// `5F` JBF: jump when every bit of `bits` is off in byte register `r` (a zero mask never jumps).
    Jbf { r: ByteReg, bits: Imm8, jump: Jump },
    /// `6E` BC: branch when the CC is in `mask`.
    Bc { mask: Mask, target: Target },
    /// `6F` BU: branch.
    Bu { target: Target },
    /// `7E` EX: execute the instruction at `subject`, its byte 1 ORed with byte register `r`
    /// (r0: unchanged).
    Ex { r: ByteReg, subject: Storage },
    /// `7F` BCNX: branch via the halfword at `table` + R(index) when the CC is in `mask`.
    Bcnx { index: Reg, mask: Mask, table: Storage },
    /// `8E` BCT: R(count) -= 1; branch while it is not zero.
    Bct { count: Reg, target: Target },
    /// `8F` BALL: R(link) <- the next IAR, B(save) <- B0, then IAR and B0 from the 8 bytes at `op`.
    Ball { link: Reg, save: Reg, op: Storage },
    /// `9E` BCN: branch via the halfword at `op` when the CC is in `mask`.
    Bcn { mask: Mask, op: Storage },
    /// `9F e0` BALTN: an AS/400 form with BAL's operands (the link register and a B0-relative
    /// target), linking to a trace routine only while the task's trace mode is on.  On the
    /// System/38 the bytes are ALHBL with mask 0.
    Baltn { link: Reg, target: Target },
    /// `9F e1` BTF: an AS/400 form, branch to the B0-relative target unless the task's trace
    /// mode is on; byte 1's high nibble `r` is reserved.  On the System/38 the bytes are ALHBL
    /// with mask 1.
    Btf { r: Reg, target: Target },
    /// `9F` ALHBL, the System/38's form for extenders 2-F (the AS/400 assigns them nothing, and
    /// the named listing prints them as unknown):
    /// R(r) += halfword(op); branch to halfword(op+4) when the compare of R(r) with
    /// halfword(op+2) is in `mask`.
    Alhbl { r: Reg, mask: Mask, op: Storage },
    /// `D0` CBIBE: branch when the byte at `op` equals `byte`.
    Cbibe { op: Storage, byte: Imm8, target: Target },
    /// `D1` CBIBN: branch when the byte at `op` differs from `byte`.
    Cbibn { op: Storage, byte: Imm8, target: Target },
    /// `E0` TMBIBZ: branch when the bits of `mask` are all zero in the byte at `op`.
    Tmbibz { op: Storage, mask: Imm8, target: Target },
    /// `E1` TMBIBO: branch when the bits of `mask` are all one in the byte at `op` (a zero mask
    /// never branches).
    Tmbibo { op: Storage, mask: Imm8, target: Target },
    /// `EF` CALLI: an instruction pointer of type `kind` to the next instruction stored at
    /// `pointer`, then branch.
    Calli { pointer: Storage, kind: PointerType, target: Target },
}

impl Branch {
    /// The branch instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Branch> {
        let r = &i.raw;
        let hi = Reg::new(r[1] >> 4);
        let lo = r[1] & 15;
        let op23 = || Storage::from_bytes(r[2], r[3]);
        let d16_23 = || Target::new(u16::from_be_bytes([r[2], r[3]]));
        let d16_45 = || Target::new(u16::from_be_bytes([r[4], r[5]]));
        Some(match r[0] {
            0x1E => Branch::Bi { b: hi },
            0x2E => Branch::Br { r: hi },
            0x2F => Branch::Brl { r: hi, b: Reg::new(lo) },
            0x4E => Branch::Jc { mask: Mask::new(lo), jump: Jump::new(r[3]) },
            0x4F => Branch::Bal { link: hi, target: d16_23() },
            0x5E => Branch::Jbn { r: ByteReg::new(r[1] >> 4), bits: Imm8::new(r[2]), jump: Jump::new(r[3]) },
            0x5F => Branch::Jbf { r: ByteReg::new(r[1] >> 4), bits: Imm8::new(r[2]), jump: Jump::new(r[3]) },
            0x6E => Branch::Bc { mask: Mask::new(lo), target: d16_23() },
            0x6F => Branch::Bu { target: d16_23() },
            0x7E => Branch::Ex { r: ByteReg::new(r[1] >> 4), subject: op23() },
            0x7F => Branch::Bcnx { index: hi, mask: Mask::new(lo), table: op23() },
            0x8E => Branch::Bct { count: hi, target: d16_23() },
            0x8F => Branch::Ball { link: hi, save: Reg::new(lo), op: op23() },
            0x9E => Branch::Bcn { mask: Mask::new(lo), op: op23() },
            // the extender is byte 1's low nibble
            0x9F => match lo {
                0x0 => Branch::Baltn { link: hi, target: d16_23() },
                0x1 => Branch::Btf { r: hi, target: d16_23() },
                _ => Branch::Alhbl { r: hi, mask: Mask::new(lo), op: op23() },
            },
            0xD0 => Branch::Cbibe { op: op23(), byte: Imm8::new(r[1]), target: d16_45() },
            0xD1 => Branch::Cbibn { op: op23(), byte: Imm8::new(r[1]), target: d16_45() },
            0xE0 => Branch::Tmbibz { op: op23(), mask: Imm8::new(r[1]), target: d16_45() },
            0xE1 => Branch::Tmbibo { op: op23(), mask: Imm8::new(r[1]), target: d16_45() },
            0xEF => Branch::Calli { pointer: op23(), kind: PointerType::from_bits(r[1] >> 6), target: d16_45() },
            _ => return None,
        })
    }

    /// The name, and its status: every branch but BALTN and BTF is the S/38's, documented.
    pub fn name(self) -> Name {
        let mnemonic = match self {
            Branch::Bi { .. } => "BI",
            Branch::Br { .. } => "BR",
            Branch::Brl { .. } => "BRL",
            Branch::Jc { .. } => "JC",
            Branch::Bal { .. } => "BAL",
            Branch::Jbn { .. } => "JBN",
            Branch::Jbf { .. } => "JBF",
            Branch::Bc { .. } => "BC",
            Branch::Bu { .. } => "BU",
            Branch::Ex { .. } => "EX",
            Branch::Bcnx { .. } => "BCNX",
            Branch::Bct { .. } => "BCT",
            Branch::Ball { .. } => "BALL",
            Branch::Bcn { .. } => "BCN",
            Branch::Baltn { .. } => "BALTN",
            Branch::Btf { .. } => "BTF",
            Branch::Alhbl { .. } => "ALHBL",
            Branch::Cbibe { .. } => "CBIBE",
            Branch::Cbibn { .. } => "CBIBN",
            Branch::Tmbibz { .. } => "TMBIBZ",
            Branch::Tmbibo { .. } => "TMBIBO",
            Branch::Calli { .. } => "CALLI",
        };
        let status = match self {
            Branch::Baltn { .. } | Branch::Btf { .. } => Status::Undocumented,
            _ => Status::Documented,
        };
        Name { mnemonic, status }
    }

    /// The operands as text, in the named style.
    pub fn operands(self) -> String {
        match self {
            Branch::Bi { b } => format!("B{b}"),
            Branch::Br { r } => format!("R{r}"),
            Branch::Brl { r, b } => format!("R{r},B{b}"),
            Branch::Jc { mask, jump } => format!("{mask},{jump}"),
            Branch::Bal { link, target } => format!("R{link},{target}"),
            Branch::Jbn { r, bits, jump } | Branch::Jbf { r, bits, jump } => format!("{r},mask {bits},{jump}"),
            Branch::Bc { mask, target } => format!("{mask},{target}"),
            Branch::Bu { target } => format!("{target}"),
            Branch::Ex { r, subject } => format!("{r},{subject}"),
            Branch::Bcnx { index, mask, table } => format!("R{index},{mask},{table}"),
            Branch::Bct { count, target } => format!("R{count},{target}"),
            Branch::Ball { link, save, op } => format!("R{link},B{save},{op}"),
            Branch::Bcn { mask, op } => format!("{mask},{op}"),
            Branch::Alhbl { r, mask, op } => format!("R{r},{mask},{op}"),
            Branch::Baltn { link, target } => format!("R{link},{target}"),
            Branch::Btf { r, target } if r.is_zero() => format!("{target}"),
            Branch::Btf { r, target } => format!("{target},R{r}"),
            Branch::Cbibe { op, byte, target } | Branch::Cbibn { op, byte, target } => format!("{op},{byte},{target}"),
            Branch::Tmbibz { op, mask, target } | Branch::Tmbibo { op, mask, target } => format!("{op},{mask},{target}"),
            Branch::Calli { pointer, kind, target } => format!("{pointer},{target},type {}", kind.bits()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, ilen};

    /// Every branch opcode decodes to the family, `Insn::name` names it by the family's
    /// mnemonic, and it prints; no other opcode decodes to it.
    #[test]
    fn the_branch_opcodes_and_only_they_decode_to_the_family() {
        let ours = [0x1E, 0x2E, 0x2F, 0x4E, 0x4F, 0x5E, 0x5F, 0x6E, 0x6F, 0x7E, 0x7F, 0x8E, 0x8F, 0x9E, 0x9F, 0xD0, 0xD1, 0xE0, 0xE1, 0xEF];
        for op in 0..=255u8 {
            for second in [0x00u8, 0x11, 0x3F, 0xA5] {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Branch::decode(&i) {
                    // 9F's extenders 2-F: the System/38's ALHBL, unnamed on the AS/400
                    Some(Branch::Alhbl { .. }) => assert_eq!((op, i.name()), (0x9F, None), "{second:02X}"),
                    Some(br) => {
                        assert!(ours.contains(&op), "{op:02X} is not a branch");
                        assert_eq!(br.name().mnemonic, i.name().unwrap().mnemonic, "{op:02X} {second:02X}");
                        assert!(!br.operands().is_empty());
                    }
                    None => assert!(!ours.contains(&op), "{op:02X} {second:02X} did not decode"),
                }
            }
        }
    }

    #[test]
    fn operands_are_the_bytes_the_formats_give() {
        let i = decode(&[0xD0, 0x5C, 0x20, 0x34, 0x10, 0x56], 0).unwrap();
        assert_eq!(
            Branch::decode(&i),
            Some(Branch::Cbibe { op: Storage::from_bytes(0x20, 0x34), byte: Imm8::new(0x5C), target: Target::new(0x1056) })
        );
        assert_eq!(Branch::decode(&i).unwrap().operands(), "034(B2),5C,@1056");
        let i = decode(&[0xEF, 0x40, 0x20, 0x00, 0x10, 0x10], 0).unwrap();
        assert_eq!(
            Branch::decode(&i),
            Some(Branch::Calli { pointer: Storage::from_bytes(0x20, 0x00), kind: PointerType::Instruction, target: Target::new(0x1010) })
        );
    }

    /// `9F` is dispatched by byte 1's low nibble: 0 BALTN (the high nibble its link register), 1
    /// BTF (the high nibble kept), 2-F the System/38's ALHBL; for every high nibble.
    #[test]
    fn nine_f_is_dispatched_by_the_low_nibble() {
        for hi in 0..16u8 {
            for lo in 0..16u8 {
                let i = decode(&[0x9F, hi << 4 | lo, 0x12, 0x34], 0).unwrap();
                let want = match lo {
                    0 => Branch::Baltn { link: Reg::new(hi), target: Target::new(0x1234) },
                    1 => Branch::Btf { r: Reg::new(hi), target: Target::new(0x1234) },
                    _ => Branch::Alhbl { r: Reg::new(hi), mask: Mask::new(lo), op: Storage::from_bytes(0x12, 0x34) },
                };
                assert_eq!(Branch::decode(&i), Some(want), "9F {hi:X}{lo:X}");
            }
        }
    }

    /// The names and operands of the 9F forms, in the layouts of BAL (BALTN) and BU (BTF), as
    /// the licensed internal code uses them; the extenders 2-F are unknown in the named listing.
    #[test]
    fn the_9f_forms_print_as_bal_and_bu_do() {
        use crate::disasm::{text, Style};
        for (bytes, named) in [
            ([0x9Fu8, 0x01, 0x00, 0xB2], "BTF     @00B2"),
            ([0x9F, 0x01, 0x01, 0x5C], "BTF     @015C"),
            ([0x9F, 0x01, 0x02, 0x62], "BTF     @0262"),
            ([0x9F, 0x10, 0x00, 0x00], "BALTN   R1,@0000"),
            ([0x9F, 0x31, 0x00, 0xB2], "BTF     @00B2,R3"),
            ([0x9F, 0x52, 0x12, 0x34], "UNKNOWN(9f521234)"),
            ([0x9F, 0xFC, 0x00, 0x00], "UNKNOWN(9ffc0000)"),
        ] {
            assert_eq!(text(&decode(&bytes, 0).unwrap(), Style::Named), named);
        }
        let btf = Branch::decode(&decode(&[0x9F, 0x01, 0x00, 0xB2], 0).unwrap()).unwrap();
        assert_eq!(btf.name(), Name { mnemonic: "BTF", status: Status::Undocumented });
        let baltn = Branch::decode(&decode(&[0x9F, 0x10, 0x00, 0x00], 0).unwrap()).unwrap();
        assert_eq!(baltn.name(), Name { mnemonic: "BALTN", status: Status::Undocumented });
        // the architected listing keeps the System/38's ALHBL for every 9F
        for b1 in [0x01u8, 0x10, 0x52] {
            assert!(text(&decode(&[0x9F, b1, 0x00, 0xB2], 0).unwrap(), Style::Architected).starts_with("ALHBL"));
        }
    }
}
