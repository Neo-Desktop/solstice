//! Branch and linkage on the processor: the instructions of [`Branch`].

use crate::decode::types::Reg;
use super::observe::Observer;
use crate::decode::types::Cc;
use super::{prog, Bus, SysImpi, M48, R};
use crate::decode::branch::Branch;
use crate::decode::types::{Jump, Mask, Target};
use crate::address::VirtualAddress;
use crate::decode::Instruction;
use crate::address::Arch;
use crate::decode::types::Storage;
use super::Fault;

/// The task control mode bits (TDE byte X'0C', latched at dispatch) that make the task's trace
/// mode, which BTF and BALTN test: X'20' (task trace) and X'10' (SVLM1 hooks).  Which of the two
/// each form tests is not known, so either one on stops the run.
const TRACE_MODE: u8 = 0x30;

/// A target's 16 bits read as the storage operand they are on the System/38 (ALHBL's).
fn target_operand(t: Target) -> Storage {
    let [hi, lo] = t.offset().to_be_bytes();
    Storage::from_bytes(hi, lo)
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// Branch to a B0-relative target.
    #[inline]
    pub(crate) fn branch_to(&mut self, target: Target) {
        self.cpu.iar = (self.r(Reg::new(0)) as u16).wrapping_add(target.offset());
    }

    /// Jump: the IAR, already past this instruction, moves on by the jump byte.
    #[inline]
    fn jump(&mut self, jump: Jump) {
        self.cpu.iar = self.cpu.iar.wrapping_add(jump.bytes() as u16);
    }

    /// ALHBL (SC21 p.10-20): R(r) += halfword(op); branch to halfword(op+4) when the compare of
    /// R(r) with halfword(op+2) is in `mask`.
    fn alhbl(&mut self, r: Reg, mask: Mask, op: Storage) -> R<()> {
        let at = self.ea_of(op);
        let inc = self.u16_(at)?;
        let cmpd = self.u16_(at + 2)?;
        let disp = self.u16_(at + 4)?;
        let v = (self.r(r) + inc) & 0xFFFF;
        self.set_r(r, v);
        if mask.admits(Cc::compare(v, cmpd)) {
            self.branch_to(Target::new(disp as u16));
        }
        Ok(())
    }

    /// Whether the condition code is in the mask.
    #[inline]
    pub(crate) fn cc_in(&self, mask: Mask) -> bool {
        mask.admits(self.cpu.cc)
    }

    pub(crate) fn exec_branch(&mut self, op: Branch) -> R<()> {
        match op {
            Branch::Bi { b } => {
                // BI: the target stays in B0's segment group (SC21 p.10-43)
                let tgt = self.cpu.b[b.index()];
                if tgt >> 24 != self.cpu.b[0] >> 24 {
                    return prog(0x40, "invalid segment group address (BI)".into());
                }
                self.cpu.b[0] = tgt & !0xFFFF & M48;
                self.cpu.iar = (tgt & 0xFFFF) as u16;
            }
            Branch::Br { r } => self.cpu.iar = self.r(r) as u16,
            Branch::Brl { r, b } => {
                self.cpu.iar = self.r(r) as u16;
                self.cpu.b[0] = self.cpu.b[b.index()];
            }
            Branch::Jc { mask, jump } => {
                if self.cc_in(mask) {
                    self.jump(jump);
                }
            }
            Branch::Bal { link, target } => {
                self.set_r(link, self.cpu.iar as u64);
                self.branch_to(target);
            }
            Branch::Jbn { r, bits, jump } => {
                let m = bits.value() as u64;
                if m != 0 && self.rb(r) & m == m {
                    self.jump(jump);
                }
            }
            Branch::Jbf { r, bits, jump } => {
                let m = bits.value() as u64;
                if m != 0 && self.rb(r) & m == 0 {
                    self.jump(jump);
                }
            }
            Branch::Bc { mask, target } => {
                if self.cc_in(mask) {
                    self.branch_to(target);
                }
            }
            Branch::Bu { target } => self.branch_to(target),
            Branch::Ex { r, subject } => {
                // EX (SC21 p.10-210): the subject's byte 1 ORed with r(r1) (r0: unchanged)
                let at = self.ea_of(subject);
                let op2 = self.u8_(at)? as u8;
                let n = crate::decode::ilen(op2);
                let mut sub = self.rd(at, n)?;
                if op2 == 0x7E {
                    return prog(0x16, "execute of EX".into());
                }
                if !r.is_zero() {
                    sub[1] |= self.rb(r) as u8;
                }
                let insn = Instruction::decode(&sub, at.bits()).expect("length checked");
                self.execute_insn(&insn)?;
            }
            Branch::Bcnx { index, mask, table } => {
                // BCNX (SC21 p.10-45): branch via the halfword at the table + R(index)
                if self.cc_in(mask) {
                    let at = self.ea_of(table) + self.r(index);
                    let t = self.u16_(at)?;
                    self.branch_to(Target::new(t as u16));
                }
            }
            Branch::Bct { count, target } => {
                let v = self.r(count).wrapping_sub(1) & 0xFFFF;
                self.set_r(count, v);
                if v != 0 {
                    self.branch_to(target);
                }
            }
            Branch::Ball { link, save, op } => {
                // BALL (SC21 p.10-41)
                let at = self.ea_of(op);
                let niar = self.u16_(at)?;
                let nb0 = self.a6(at + 2)?;
                self.set_r(link, self.cpu.iar as u64);
                self.cpu.b[save.index()] = self.cpu.b[0];
                self.cpu.b[0] = nb0;
                self.cpu.iar = niar as u16;
            }
            Branch::Bcn { mask, op } => {
                if self.cc_in(mask) {
                    let at = self.ea_of(op);
                    let t = self.u16_(at)?;
                    self.branch_to(Target::new(t as u16));
                }
            }
            Branch::Baltn { link, target } => match self.cpu.arch {
                Arch::S38 => self.alhbl(link, Mask::new(0), target_operand(target))?,
                Arch::As400 => {
                    if self.cpu.ctl & TRACE_MODE != 0 {
                        // the trace routine it would link to: not implemented
                        return Err(Fault::NotImpl(format!("9F {:X}0 BALTN R{link},{target} with the task's trace mode on (control mode {:02X})", link.number(), self.cpu.ctl)));
                    }
                    // trace mode off: no link, no branch
                }
            },
            Branch::Btf { r, target } => match self.cpu.arch {
                Arch::S38 => self.alhbl(r, Mask::new(1), target_operand(target))?,
                Arch::As400 => {
                    if !r.is_zero() {
                        return Err(Fault::NotImpl(format!("9F {:X}1 BTF {target}: byte 1's high nibble not zero", r.number())));
                    }
                    if self.cpu.ctl & TRACE_MODE != 0 {
                        // the trace call the branch goes around: not implemented
                        return Err(Fault::NotImpl(format!("9F 01 BTF {target} with the task's trace mode on (control mode {:02X})", self.cpu.ctl)));
                    }
                    self.branch_to(target);
                }
            },
            Branch::Alhbl { r, mask, op } => match self.cpu.arch {
                Arch::S38 => self.alhbl(r, mask, op)?,
                // the AS/400 assigns 9F's extenders 2-F nothing
                Arch::As400 => return Err(Fault::NotImpl(format!("9F e{:X}", mask.bits()))),
            },
            Branch::Cbibe { op, byte, target } => {
                let at = self.ea_of(op);
                if self.u8_(at)? == byte.value() as u64 {
                    self.branch_to(target);
                }
            }
            Branch::Cbibn { op, byte, target } => {
                let at = self.ea_of(op);
                if self.u8_(at)? != byte.value() as u64 {
                    self.branch_to(target);
                }
            }
            Branch::Tmbibz { op, mask, target } => {
                let at = self.ea_of(op);
                if self.u8_(at)? & mask.value() as u64 == 0 {
                    self.branch_to(target);
                }
            }
            Branch::Tmbibo { op, mask, target } => {
                let at = self.ea_of(op);
                let m = mask.value() as u64;
                if m != 0 && self.u8_(at)? & m == m {
                    self.branch_to(target);
                }
            }
            Branch::Calli { pointer, kind, target } => {
                // CALLI (SC21 p.10-50): an instruction pointer to the next instruction at op1,
                // then branch B0-relative
                let at = self.ea_of(pointer);
                let ret = VirtualAddress::new((self.cpu.b[0] & !0xFFFF) | self.cpu.iar as u64);
                self.store_ptr(at, kind.bits() as u64, ret, "CALLI")?;
                self.branch_to(target);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NoBus, VR};
    use super::*;
    use crate::address::{Arch, RealAddress};

    /// A 1 MB store, B0 = the architecture's V=R 0 (so R0 = 0 and a B0-relative target is the
    /// IAR it names), the IAR past a 4-byte instruction at 0x1000, CC 2, and R1-R3 holding marks.
    fn sys(arch: Arch) -> SysImpi<NoBus> {
        let mut c = SysImpi::from_image(vec![0u8; 1 << 20], super::super::test_hlic(0x9000, 0x100, 0xA000), NoBus);
        c.set_arch(arch);
        c.cpu.b[0] = arch.vr(RealAddress::new(0)).bits();
        c.cpu.iar = 0x1004;
        c.cpu.cc = Cc::new(2);
        for n in 1..4 {
            c.set_r(Reg::new(n), 0x1110 * n as u64);
        }
        c
    }

    /// The base registers and the CC, to see an instruction changed none of them.
    fn regs(c: &SysImpi<NoBus>) -> ([u64; 16], Cc) {
        (c.cpu.b, c.cpu.cc)
    }

    fn not_implemented(r: R<()>) -> String {
        match r {
            Err(Fault::NotImpl(s)) => s,
            other => panic!("expected a not-implemented stop, got {other:?}"),
        }
    }

    /// BTF with the task's trace mode off branches B0-relative and changes no register and not
    /// the CC (`9F 01 00B2`, a branch around a trace call; code at such a target reads the CC
    /// set before the BTF).
    #[test]
    fn btf_with_trace_mode_off_branches_and_leaves_the_registers_and_cc() {
        let mut c = sys(Arch::As400);
        c.cpu.ctl = !TRACE_MODE;
        let before = regs(&c);
        c.execute(0x9F, &[0x9F, 0x01, 0x00, 0xB2]).unwrap();
        assert_eq!(c.cpu.iar, 0x00B2);
        assert_eq!(regs(&c), before);
    }

    /// The target is B0-relative: R0 (B0's low halfword) plus the 16 bits, not halfword-scaled.
    #[test]
    fn btf_targets_are_b0_relative() {
        let mut c = sys(Arch::As400);
        c.cpu.b[0] |= 0x0400;
        c.execute(0x9F, &[0x9F, 0x01, 0x22, 0x60]).unwrap();
        assert_eq!(c.cpu.iar, 0x2660);
        assert_eq!(c.cpu.b[0], VR | 0x0400, "B0 unchanged");
    }

    /// With the trace mode on, the trace call the branch goes around is not implemented: the run
    /// stops before anything changes.
    #[test]
    fn btf_with_trace_mode_on_stops() {
        for ctl in [0x20u8, 0x10, 0x2C, 0x1D] {
            let mut c = sys(Arch::As400);
            c.cpu.ctl = ctl;
            let before = regs(&c);
            let s = not_implemented(c.execute(0x9F, &[0x9F, 0x01, 0x00, 0xB2]));
            assert!(s.contains("BTF") && s.contains("trace mode"), "{s}");
            assert_eq!((c.cpu.iar, regs(&c)), (0x1004, before), "control mode {ctl:02X}");
        }
    }

    /// BTF with a non-zero high nibble in byte 1 (a shape the licensed internal code does not
    /// use) stops.
    #[test]
    fn btf_with_a_high_nibble_stops() {
        for hi in 1..16u8 {
            let mut c = sys(Arch::As400);
            let s = not_implemented(c.execute(0x9F, &[0x9F, hi << 4 | 1, 0x00, 0xB2]));
            assert!(s.contains("high nibble"), "{s}");
            assert_eq!(c.cpu.iar, 0x1004);
        }
    }

    /// BALTN with the task's trace mode off neither links nor branches, and leaves the CC
    /// (`9F E0 2CEA`, the shape the licensed internal code uses).
    #[test]
    fn baltn_with_trace_mode_off_does_nothing() {
        for b1 in [0xE0u8, 0x10] {
            let mut c = sys(Arch::As400);
            c.cpu.ctl = !TRACE_MODE;
            let before = regs(&c);
            c.execute(0x9F, &[0x9F, b1, 0x2C, 0xEA]).unwrap();
            assert_eq!((c.cpu.iar, regs(&c)), (0x1004, before), "9F {b1:02X}");
        }
    }

    /// With the trace mode on, the routine BALTN would link to is not implemented: the run stops
    /// before anything changes.
    #[test]
    fn baltn_with_trace_mode_on_stops() {
        for ctl in [0x20u8, 0x10] {
            let mut c = sys(Arch::As400);
            c.cpu.ctl = ctl;
            let before = regs(&c);
            let s = not_implemented(c.execute(0x9F, &[0x9F, 0xE0, 0x2C, 0xEA]));
            assert!(s.starts_with("9F E0 BALTN RE,@2CEA") && s.contains("trace mode"), "{s}");
            assert_eq!((c.cpu.iar, regs(&c)), (0x1004, before), "control mode {ctl:02X}");
        }
    }

    /// On the AS/400 the extenders 2-F stop rather than executing as ALHBL: no register is added
    /// to, no branch taken.
    #[test]
    fn the_unassigned_extenders_stop_on_the_as400() {
        for e in 2..16u8 {
            for hi in [0u8, 1, 0xF] {
                let mut c = sys(Arch::As400);
                let before = regs(&c);
                let s = not_implemented(c.execute(0x9F, &[0x9F, hi << 4 | e, 0x01, 0x00]));
                assert_eq!(s, format!("9F e{e:X}"));
                assert_eq!((c.cpu.iar, regs(&c)), (0x1004, before), "9F {hi:X}{e:X}");
            }
        }
    }

    /// The operand of the System/38's ALHBL at V=R 0x100: the increment, the comparand and the
    /// branch displacement.
    fn alhbl_operand(c: &mut SysImpi<NoBus>, inc: u16, cmp: u16, disp: u16) {
        for (k, v) in [inc, cmp, disp].into_iter().enumerate() {
            c.cpu.mem.bytes[0x100 + 2 * k..0x102 + 2 * k].copy_from_slice(&v.to_be_bytes());
        }
    }

    /// On the System/38 every 9F is ALHBL, extenders 0 and 1 (the AS/400's BALTN and BTF)
    /// included: R(r) += the increment, and the branch is taken when the compare with the
    /// comparand is in the mask.
    #[test]
    fn every_9f_is_alhbl_on_the_s38() {
        // mask 0 never branches; mask 1 is CC 3 (never from a compare); m4 = CC 1 (low),
        // m8 = CC 0 (equal), m2 = CC 2 (high)
        for (b1, start, taken) in [(0x10u8, 0x0010u64, false), (0x11, 0x0010, false), (0x24, 0x0010, true), (0x28, 0x0030, true), (0x22, 0x0050, true), (0x22, 0x0010, false)] {
            let mut c = sys(Arch::S38);
            let r = Reg::new(b1 >> 4);
            c.set_r(r, start);
            alhbl_operand(&mut c, 0x0010, 0x0040, 0x0222);
            c.execute(0x9F, &[0x9F, b1, 0x01, 0x00]).unwrap();
            assert_eq!(c.r(r), start + 0x10, "9F {b1:02X}");
            assert_eq!(c.cpu.iar, if taken { 0x0222 } else { 0x1004 }, "9F {b1:02X}");
        }
    }

    /// On the System/38, ALHBL's sum is 16 bits: it wraps.
    #[test]
    fn alhbl_wraps_at_16_bits() {
        let mut c = sys(Arch::S38);
        c.set_r(Reg::new(2), 0xFFF8);
        alhbl_operand(&mut c, 0x0010, 0x0008, 0x0222);
        c.execute(0x9F, &[0x9F, 0x28, 0x01, 0x00]).unwrap();
        assert_eq!((c.r(Reg::new(2)), c.cpu.iar), (0x0008, 0x0222));
    }

    /// The neighbouring branches still behave: BU and BAL branch B0-relative, BAL links.
    #[test]
    fn bu_and_bal_are_unchanged() {
        let mut c = sys(Arch::As400);
        c.execute(0x6F, &[0x6F, 0x00, 0x00, 0xB2]).unwrap();
        assert_eq!(c.cpu.iar, 0x00B2);
        let mut c = sys(Arch::As400);
        c.execute(0x4F, &[0x4F, 0xE0, 0x01, 0x0A]).unwrap();
        assert_eq!((c.cpu.iar, c.r(Reg::new(0xE))), (0x010A, 0x1004));
    }
}
