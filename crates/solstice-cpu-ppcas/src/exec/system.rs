//! The system registers, the storage-control instructions, the barriers and cache
//! management.
//!
//! Model decisions:
//!
//! * `mfspr` / `mtspr` of an SPR number the model does not define, in privileged state,
//!   is a no-op: the target register or the SPR is left unchanged.  The architecture leaves
//!   the choice between a no-op and an illegal-instruction interrupt to the implementation.
//!   SPR numbers 0, 4, 5 and 6 are illegal on read and 0 on write.
//! * CTRL is stored at `CTRL_READ`; its undefined reverse transfers are no-ops except
//!   that reading SPR 152 in problem state raises a privileged-instruction interrupt.
//! * The time base cannot be written: `mtspr 284` / `285` are accepted and ignored.  The
//!   time base is the instruction count (see [`crate::clock`]), which nothing alters.
//! * The cache management instructions and the barriers are no-ops: the interpreter has
//!   no cache and executes in order.
//! * `tlbie`, `tlbiel` and `tlbsync` flush the whole translation cache.
//! * The SLB instructions (`slbmte`, `slbie`, `slbia`, and the segment-register bridge `mtsr`,
//!   `mtsrin`) and a write that changes the ASR also flush the whole translation cache.
//! * An SLB index beyond the model's [`crate::slb::SLB_ENTRIES`] is an illegal instruction.
//! * In 32-bit mode the high 32 bits of `slbie`'s and `slbmte`'s `RB` are taken as zero, as an
//!   effective address's are.  The bridge instructions execute in 64-bit mode too.

use crate::clock::{Clock, ClockEventKind};
use crate::cpu::Cpu;
use crate::mmu::SegmentFlush;
use crate::regs::{msr, spr, xer};
use crate::trap::Trap;
use crate::word::Word;

impl Cpu {
    /// The SPRs the model keeps as plain 64-bit cells with no side effect on read or
    /// write.
    #[inline(always)]
    fn spr_is_plain_cell(n: u32) -> bool {
        matches!(n, 16 | 137..=142 | 153..=158 | 281 | 287 | 973 | 1023)
    }

    /// The SPR numbers the model defines: a read or write reaches a register.  Anything
    /// else is undefined, and in privileged state a no-op.
    pub fn spr_defined(n: u32) -> bool {
        matches!(n,
            1 | 8 | 9 | 18 | 19 | 22 | 25 | 26 | 27 | 136 | 152 | 256 | 259 | 268 | 269 | 272..=275 | 280 | 284 | 285 | 287 | 311
            | 528..=543 | 1008 | 1009 | 1012 | 1013 | 1014 | 1015
            | 771..=782 | 786..=798)
            || Self::spr_is_plain_cell(n)
    }

    /// `mfmsr`: privileged.
    pub(super) fn move_from_msr(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if self.regs.problem_state() {
            return Err(Trap::Privileged { pc, word: w.bits() });
        }
        self.regs.gpr[w.rt()] = self.regs.msr;
        Ok(())
    }

    /// `mtmsr` and `mtmsrd`: privileged.  `mtmsrd` with `L = 1` writes
    /// only `EE` and `RI`; `mtmsr` writes the low 32 bits and keeps the high 32.
    pub(super) fn move_to_msr(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if self.regs.problem_state() {
            return Err(Trap::Privileged { pc, word: w.bits() });
        }
        let s = self.regs.gpr[w.rt()];
        if w.l15() {
            let m = msr::RI | msr::EE;
            self.regs.msr = (self.regs.msr & !m) | (s & m);
            self.fast_until = 0;
        } else if w.xo() == 178 {
            self.write_msr(s);
        } else {
            let v = (self.regs.msr & 0xFFFF_FFFF_0000_0000) | (s & 0xFFFF_FFFF);
            self.write_msr(v);
        }
        Ok(())
    }

    /// `mfspr`.  The clocks are served from
    /// [`crate::clock`]; the rest are cells.
    pub(super) fn move_from_spr(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let n = w.spr();
        self.clock.spr_reads[(n & 1023) as usize] += 1;
        let v = match n {
            spr::CTRL_READ => self.regs.spr[spr::CTRL_READ as usize] & 0xffff_ffff,
            spr::CTRL_WRITE => {
                // Book III v2.00, p. 20: an undefined spr0=1 read in problem state
                // must interrupt, even when privileged-state reads are no-ops.
                if self.regs.problem_state() {
                    return Err(Trap::Privileged { pc, word: w.bits() });
                }
                return Ok(());
            }
            spr::XER => self.regs.xer,
            spr::LR => self.regs.lr,
            spr::CTR => self.regs.ctr,
            spr::TBL_READ => {
                self.clock.stats.tb_reads += 1;
                self.tb()
            }
            spr::TBU_READ => self.tb() >> 32,
            spr::DEC => {
                self.clock.stats.dec_reads += 1;
                self.dec()
            }
            spr::TOD => {
                self.clock.stats.tod_reads += 1;
                self.tod()
            }
            spr::SIT => {
                let s = self.sit();
                if s == 0 && self.clock.trace.enabled {
                    let (lr, steps) = (self.regs.lr, self.steps);
                    self.clock.note_sit_expired(pc, lr, steps);
                }
                s
            }
            n if Self::spr_is_plain_cell(n) => self.regs.spr[n as usize],
            259 => self.regs.spr[spr::SPRG3 as usize],
            _ => {
                if self.regs.problem_state() && n != spr::VRSAVE && !(771..=782).contains(&n) {
                    return Err(Trap::Privileged { pc, word: w.bits() });
                }
                if !Self::spr_defined(n) {
                    if matches!(n, 0 | 4 | 5 | 6) {
                        return Err(Trap::Illegal { pc, word: w.bits() });
                    }
                    return Ok(());
                }
                self.regs.spr[n as usize]
            }
        };
        self.regs.gpr[w.rt()] = v;
        Ok(())
    }

    /// `mtspr`.  A write to the XER drops its reserved
    /// positions; a write to `SDR1` moves the page table and flushes the translation
    /// cache; the timers are armed through [`crate::clock`].
    pub(super) fn move_to_spr(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let n = w.spr();
        self.clock.spr_writes[(n & 1023) as usize] += 1;
        let v = self.regs.gpr[w.rt()];
        match n {
            // PowerPC AS Book III v2.00, 3.3.4 and Figures 11-12: one 32-bit CTRL,
            // read as SPR 136 and written (privileged) as SPR 152.
            spr::CTRL_WRITE => {
                if self.regs.problem_state() {
                    return Err(Trap::Privileged { pc, word: w.bits() });
                }
                self.regs.spr[spr::CTRL_READ as usize] = v & 0xffff_ffff;
            }
            spr::CTRL_READ => {}
            spr::XER => self.regs.xer = v & !xer::RESERVED_ON_WRITE,
            spr::LR => self.regs.lr = v,
            spr::CTR => self.regs.ctr = v,
            spr::DEC => {
                self.arm_dec(v);
                if self.clock.trace.enabled {
                    let (lr, steps) = (self.regs.lr, self.steps);
                    self.clock.note(ClockEventKind::DecArmed, v, pc, lr, steps);
                }
            }
            spr::SIT => {
                self.arm_sit(v);
                if self.clock.trace.enabled {
                    let kind = if Clock::sit_write_disarms(v) { ClockEventKind::SitDisarmed } else { ClockEventKind::SitArmed };
                    let (lr, steps) = (self.regs.lr, self.steps);
                    self.clock.note(kind, v, pc, lr, steps);
                }
            }
            spr::TBL_WRITE | spr::TBU_WRITE => {}
            n if Self::spr_is_plain_cell(n) => self.regs.spr[n as usize] = v,
            _ => {
                if self.regs.problem_state() && n != spr::VRSAVE {
                    return Err(Trap::Privileged { pc, word: w.bits() });
                }
                if !Self::spr_defined(n) {
                    if n == 0 {
                        return Err(Trap::Illegal { pc, word: w.bits() });
                    }
                    return Ok(());
                }
                let was = self.regs.spr[n as usize];
                match n {
                    spr::TBL_READ | spr::TBU_READ | 259 => {}
                    _ => self.regs.spr[n as usize] = v,
                }
                if n == spr::SDR1 {
                    self.tlb.flush_for_sdr1();
                } else if n == spr::ASR {
                    // another segment table: no translation made through the old one stands
                    if v != was {
                        self.tlb.flush_for_segments(SegmentFlush::Asr);
                    }
                    self.regs.slb.stats.asr_writes += 1;
                }
            }
        }
        Ok(())
    }

    /// `mftb` and `mftbu`: the time base, low half as all 64 bits, high half
    /// as bits 0:31.
    pub(super) fn move_from_time_base(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        match w.spr() {
            spr::TBL_READ => {
                self.clock.stats.tb_reads += 1;
                self.regs.gpr[w.rt()] = self.tb();
            }
            spr::TBU_READ => self.regs.gpr[w.rt()] = self.tb() >> 32,
            _ => return Err(Trap::Illegal { pc, word: w.bits() }),
        }
        Ok(())
    }

    /// The cache management instructions (`dcbst`, `dcbf`, `dcbtst`, `dcbt`, `icbi`,
    /// `dcbi`, `dcba`) and the barriers (`sync`, `eieio`, and the barrier at extended
    /// opcode 886 the guest executes, which the architecture books do not list): no-ops.
    pub(super) fn cache_or_barrier(&mut self, w: Word) -> Result<(), Trap> {
        if self.probes.ea.is_armed() && w.xo() == 982 && !self.probes.ea.debug.is_empty() {
            // `icbi`: nothing to model, but a debugger's range may want to see it
            let pc = self.regs.pc.wrapping_sub(4) & self.regs.ea_mask();
            let ea = self.ea_indexed(w);
            self.note_icbi(pc, ea);
        }
        Ok(())
    }

    /// `tlbie`, `tlbiel`, `tlbsync`: the translation cache is flushed whole.
    pub(super) fn tlb_invalidate(&mut self, _w: Word) -> Result<(), Trap> {
        self.tlb.flush_for_tlbie();
        Ok(())
    }

    /// `slbie`, `slbia`: privileged.  Invalidate the entry for `RB`'s ESID and class, or every
    /// entry but entry 0, and flush the translation cache.
    pub(super) fn slb_invalidate(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if self.regs.problem_state() {
            return Err(Trap::Privileged { pc, word: w.bits() });
        }
        if w.xo() == 434 {
            let rb = self.regs.gpr[w.rb()] & self.regs.ea_mask();
            self.regs.slb.invalidate_entry(rb);
            self.tlb.flush_for_segments(SegmentFlush::Slbie);
        } else {
            self.regs.slb.invalidate_all();
            self.tlb.flush_for_segments(SegmentFlush::Slbia);
        }
        self.probes.slb_invalidates += 1;
        Ok(())
    }

    /// `slbmte`: privileged.  Install entry `RB[52:63]` from `RS` and `RB`.
    pub(super) fn slb_move_to_entry(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if self.regs.problem_state() {
            return Err(Trap::Privileged { pc, word: w.bits() });
        }
        let (rs, rb) = (self.regs.gpr[w.rt()], self.regs.gpr[w.rb()] & self.regs.ea_mask());
        self.regs.slb.move_to_entry(rs, rb).map_err(|_| Trap::Illegal { pc, word: w.bits() })?;
        self.tlb.flush_for_segments(SegmentFlush::Slbmte);
        Ok(())
    }

    /// `slbmfev`, `slbmfee`: privileged.  Entry `RB[52:63]`'s VSID side or ESID side.
    pub(super) fn slb_move_from_entry(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if self.regs.problem_state() {
            return Err(Trap::Privileged { pc, word: w.bits() });
        }
        let rb = self.regs.gpr[w.rb()];
        let v = if w.xo() == 851 { self.regs.slb.move_from_vsid(rb) } else { self.regs.slb.move_from_esid(rb) };
        self.regs.gpr[w.rt()] = v.map_err(|_| Trap::Illegal { pc, word: w.bits() })?;
        Ok(())
    }

    /// `mtsr`, `mtsrin`: privileged.  SLB entry `SR` or `RB[32:35]` becomes that segment
    /// register ([`crate::slb::Slb::move_to_segment_register`]).
    pub(super) fn move_to_segment_register(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if self.regs.problem_state() {
            return Err(Trap::Privileged { pc, word: w.bits() });
        }
        let sr = if w.xo() == 210 { w.sr() } else { (self.regs.gpr[w.rb()] >> 28) as u32 & 0xF };
        let rs = self.regs.gpr[w.rt()];
        self.regs.slb.move_to_segment_register(sr, rs);
        self.tlb.flush_for_segments(SegmentFlush::Mtsr);
        Ok(())
    }

    /// `mfsr`, `mfsrin`: privileged.  SLB entry `SR` or `RB[32:35]` as a segment register.
    pub(super) fn move_from_segment_register(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        if self.regs.problem_state() {
            return Err(Trap::Privileged { pc, word: w.bits() });
        }
        let sr = if w.xo() == 595 { w.sr() } else { (self.regs.gpr[w.rb()] >> 28) as u32 & 0xF };
        self.regs.gpr[w.rt()] = self.regs.slb.move_from_segment_register(sr);
        Ok(())
    }
}
