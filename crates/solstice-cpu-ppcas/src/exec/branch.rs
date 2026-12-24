//! The branch processor: branches, the condition-register logical
//! and field instructions, the system calls, and the returns from interrupt.

use crate::cpu::Cpu;
use crate::regs::{msr, spr, vector};
use crate::trap::Trap;
use crate::word::{mask, word_pair, Word};

impl Cpu {
    /// `bccbr` (PowerPC AS reserved instruction): branch conditionally to CTR using the
    /// AS/400 branch-address formation selected by the low BH bit.
    pub(super) fn branch_conditional_cbr(&mut self, _pc: u64, w: Word) -> Result<(), Trap> {
        // The observed forms only establish a CR test.  Treat the CTR-test selector as reserved
        // and force it off: bccbr uses CTR as the target base and must not decrement it.
        let target = self.bccbr_target(w.bh());
        if self.branch_condition(w.bo() | 4, w.bi()) {
            self.regs.pc = target;
        }
        Ok(())
    }

    fn bccbr_target(&self, bh: u32) -> u64 {
        let mut target = self.regs.ctr & !3;
        let rotated = word_pair(self.regs.gpr[31]).rotate_left(if bh & 1 == 0 { 26 } else { 30 });
        let insert = mask(22 + 32, 25 + 32);
        target = (target & !insert) | (rotated & insert);
        target & self.regs.ea_mask()
    }

    /// `b`, `ba`, `bl`, `bla` (I form).
    pub(super) fn branch(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let target = if w.aa() { w.li() } else { pc.wrapping_add(w.li()) };
        if w.lk() {
            self.regs.lr = pc.wrapping_add(4);
        }
        self.regs.pc = target & self.regs.ea_mask();
        Ok(())
    }

    /// `bc`, `bca`, `bcl`, `bcla` (B form).
    pub(super) fn branch_conditional(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let taken = self.branch_condition(w.bo(), w.bi());
        if w.lk() {
            self.regs.lr = pc.wrapping_add(4);
        }
        if taken {
            let target = if w.aa() { w.bd() } else { pc.wrapping_add(w.bd()) };
            self.regs.pc = target & self.regs.ea_mask();
        }
        Ok(())
    }

    /// The `BO` field's test: optionally decrement `CTR` and
    /// test it against zero, optionally test CR bit `bi`.
    #[inline(always)]
    fn branch_condition(&mut self, bo: u32, bi: u32) -> bool {
        let ctr_ok = if bo & 4 != 0 {
            true
        } else {
            self.regs.ctr = self.regs.ctr.wrapping_sub(1);
            let ctr = if self.narrow() { self.regs.ctr as u32 as u64 } else { self.regs.ctr };
            (ctr != 0) ^ ((bo >> 1) & 1 == 1)
        };
        let cond_ok = bo & 0x10 != 0 || self.regs.cr_bit(bi) == ((bo >> 3) & 1 == 1);
        ctr_ok && cond_ok
    }

    /// Primary opcode 19: the XL form.
    pub(super) fn op19(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let xo = w.xo();
        match xo {
            // mcrf
            0 => {
                let v = self.regs.crf(w.bfa());
                self.regs.set_crf(w.bf(), v);
                Ok(())
            }
            // bclr / bcctr.  bcctr with the decrement-CTR form is invalid.
            16 | 528 => {
                let (bo, bi) = (w.bo(), w.bi());
                if xo == 528 && bo & 4 == 0 {
                    return Err(Trap::Illegal { pc, word: w.bits() });
                }
                let target = if xo == 16 { self.regs.lr } else { self.regs.ctr };
                let taken = self.branch_condition(bo, bi);
                if w.lk() {
                    self.regs.lr = pc.wrapping_add(4);
                }
                if taken {
                    self.regs.pc = (target & !3) & self.regs.ea_mask();
                }
                Ok(())
            }
            // rfid: privileged; PC from SRR0, MSR from SRR1.
            18 => {
                if self.regs.problem_state() {
                    return Err(Trap::Privileged { pc, word: w.bits() });
                }
                let (pc, m) = (self.regs.spr[spr::SRR0 as usize], self.regs.spr[spr::SRR1 as usize]);
                self.return_from_interrupt(pc, m);
                Ok(())
            }
            // rfi: not an instruction of the PowerPC AS architecture (the architecture defines
            // rfid, hrfid and rfscv).
            50 => Err(Trap::Illegal { pc, word: w.bits() }),
            // rfscv: privileged; PC from LR, MSR from CTR.
            82 => {
                if self.regs.problem_state() {
                    return Err(Trap::Privileged { pc, word: w.bits() });
                }
                let (pc, m) = (self.regs.lr, self.regs.ctr);
                self.return_from_interrupt(pc, m);
                Ok(())
            }
            // hrfid: privileged; PC from HSRR0, MSR from HSRR1.
            274 => {
                if self.regs.problem_state() {
                    return Err(Trap::Privileged { pc, word: w.bits() });
                }
                let (pc, m) = (self.regs.spr[spr::HSRR0 as usize], self.regs.spr[spr::HSRR1 as usize]);
                self.return_from_interrupt(pc, m);
                Ok(())
            }
            // isync: the interpreter executes in order; nothing to wait for.
            150 => Ok(()),
            // the condition-register logical instructions
            33 | 129 | 193 | 225 | 257 | 289 | 417 | 449 => {
                let a = self.regs.cr_bit(w.ra() as u32);
                let b = self.regs.cr_bit(w.rb() as u32);
                let v = match xo {
                    33 => !(a | b),  // crnor
                    129 => a & !b,   // crandc
                    193 => a ^ b,    // crxor
                    225 => !(a & b), // crnand
                    257 => a & b,    // crand
                    289 => !(a ^ b), // creqv
                    417 => a | !b,   // crorc
                    _ => a | b,      // cror
                };
                self.regs.set_cr_bit(w.rt() as u32, v);
                Ok(())
            }
            _ => Err(Trap::Unimplemented { pc, word: w.bits(), what: "primary opcode 19 extended opcode" }),
        }
    }

    /// `sc` and `scv`.
    ///
    /// `sc` is returned to the machine as a trap, so it can be counted and delivered.
    /// `scv` is taken here: `LR` receives the next instruction, `CTR` the MSR, the MSR
    /// takes the architecture's System Call Vectored row (`IR = DR = SF = 1`; `PR`, `FP`, `BE`,
    /// `SE`, `PMM` cleared; `EE`, `ME`, `TA`, `US`, `LE` unaltered), and execution
    /// continues at the vector, real `0x3000 + LEV * 0x20` ([`vector::SCV_BASE`]).
    pub(super) fn system_call(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if w.bits() & 0x03FF_F01C != 0 {
            return Err(Trap::Illegal { pc, word: w.bits() });
        }
        let lev = w.lev();
        if w.bits() & 1 != 0 {
            self.regs.lr = pc.wrapping_add(4);
            self.regs.ctr = self.regs.msr;
            self.regs.msr = (self.regs.msr | msr::IR | msr::DR | msr::SF) & !(msr::PR | msr::FP | msr::BE | msr::SE | msr::PMM);
            self.fast_until = 0;
            self.regs.pc = vector::SCV_BASE | ((lev as u64) << 5);
            return Ok(());
        }
        let g = &self.regs.gpr;
        let args = [g[4], g[5], g[6], g[7], g[8], g[9], g[10]];
        let (code, r11, site) = (g[3], g[11], self.fetched.addr());
        self.probes.sc.issue(self.steps, code, site, args, r11, pc.wrapping_add(4));
        Err(Trap::SystemCall { pc, lev })
    }
}
