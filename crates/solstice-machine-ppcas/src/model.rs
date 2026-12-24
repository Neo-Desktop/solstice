//! The PowerPC AS machine's model: [`PowerPcAs`], what the generic machine asks at every
//! crossing (`solstice_processor::MachineModel`), and [`TrapRecord`], a trap as the system reads
//! it.
//!
//! A trap the processor hands back is, in order: a reserved-opcode word (counted by site, and
//! every word but the halt and the log record answered here -- the idle request by the
//! machine's idle service, `Verdict::Idle`); a direct-store access (routed by the direct-store
//! service: a read answered, a write handed to the bus, `Verdict::BusStore`); a system call
//! issued with the declared stop code (handed back); anything else classified and decided by
//! the policy -- delivered to the guest, or handed back.  Every decision is the one the machine
//! made before the model was a separate thing, in the same order, with the same ledgers.

use solstice_cpu_ppcas::mmu::Real;
use solstice_cpu_ppcas::regs::{msr, spr};
use solstice_cpu_ppcas::{Access, Cpu, Interrupt, Trap};
use solstice_formats::state::{Reader, StateError, Writer};
use solstice_processor::{MachineModel, Processor, StatePart, Verdict};

use crate::services::{Dir, Escape, Route, DS_SEGMENT};

/// The PowerPC AS machine's model: the stop policy, the in-place services (direct store, the
/// reserved-opcode words) and their ledgers.  Declared by the system through
/// [`crate::PowerPcMachine`].
#[derive(Clone, Debug, Default)]
pub struct PowerPcAs {
    /// The stop policy the system declares (`configure_stops`).
    pub policy: crate::Policy,
    /// `(delivered, excused, handed back)`: interrupts delivered to the guest here, and traps
    /// returned to the system because the policy's verdict was not a delivery.
    pub native_stats: (u64, u64, u64),
    /// An `sc` issued with this code in r3 is handed back instead of delivered.
    pub stop_on_call: Option<u64>,
    /// The direct-store service: an E=DS access answered in place (`crate::services`).
    pub ds: crate::DirectStore,
    /// The reserved-opcode service's census (`crate::services`).
    pub esc: crate::EscapeCensus,
}

impl PowerPcAs {
    /// An E=DS access trapped at effective address `pc`, for `ea`: route it.
    ///
    /// The access leaves `ea` in DAR and DSISR clear whatever happens next -- a later handler
    /// saves DAR, so that is part of what the machine does at a direct-store access.  Then the
    /// service decides (`crate::services`): a write goes to the bus and a declared read is
    /// answered, and the processor steps past the instruction; anything else goes back to the
    /// system.  The access is not counted as a retired instruction a second time.
    fn direct_store(&mut self, cpu: &mut Cpu, t: &Trap, pc: u64, ea: u64, position: &mut Option<(u64, u64)>) -> Verdict<TrapRecord> {
        cpu.regs.spr[spr::DAR as usize] = ea;
        cpu.regs.spr[spr::DSISR as usize] = 0;
        let decided = 'route: {
            if !self.ds.model || ea >> 52 != DS_SEGMENT {
                break 'route None;
            }
            let fetched = cpu.fetched.addr();
            let Ok(word) = cpu.mem.read_u32(fetched) else {
                break 'route None;
            };
            let steps = cpu.steps;
            let gpr = cpu.regs.gpr;
            let tod = cpu.tod();
            match self.ds.route(word, &gpr, fetched, steps, tod) {
                Route::NotServiced => None,
                Route::Fail(a) => Some(("fail", a)),
                Route::Refused(a) => Some(("refused", a)),
                Route::Read { access, value } => {
                    cpu.regs.gpr[access.rt] = value;
                    cpu.regs.pc = pc.wrapping_add(4);
                    return Verdict::Resume;
                }
                Route::Write { access, value } => {
                    cpu.regs.pc = pc.wrapping_add(4);
                    return Verdict::BusStore { pc, origin: cpu.fetched.addr(), ea: access.ea, value, size: access.size as u8 };
                }
                Route::ClockSet { access: _, value } => {
                    // the time of day from now on reads `value` + the time since: the base moves
                    // by the difference (the rate is untouched)
                    let now = cpu.tod();
                    cpu.clock.tod_base = cpu.clock.tod_base.wrapping_add(value.wrapping_sub(now));
                    cpu.regs.pc = pc.wrapping_add(4);
                    return Verdict::Resume;
                }
            }
        };
        let r = cpu.fetched;
        *position = Some((pc, r.addr()));
        let mut rec = TrapRecord::new(t, r);
        if let Some((what, a)) = decided {
            rec.what = Some(what.to_string());
            rec.ea = Some(a.ea);
            rec.size = Some(a.size);
            rec.access = Some(match a.dir {
                Dir::Read => "load",
                Dir::Write => "store",
            }.to_string());
        }
        self.native_stats.2 += 1;
        Verdict::HandBack(rec)
    }
}

impl MachineModel<Cpu> for PowerPcAs {
    type Record = TrapRecord;

    fn on_trap(&mut self, cpu: &mut Cpu, t: Trap, position: &mut Option<(u64, u64)>) -> Verdict<TrapRecord> {
        let retired = cpu.steps;
        if let Trap::Escape { pc, word } = t {
            //  the reserved-opcode service: counted by site, and every word but the halt and the
            //  log record answered here, the processor stepped past it
            let real = cpu.fetched.addr();
            *position = Some((pc, real));
            let kind = crate::escape_of(word).unwrap_or(Escape::Other);
            self.esc.note(real, word, retired);
            if !kind.handed_back() {
                cpu.regs.pc = pc.wrapping_add(4);
                if kind == Escape::Idle {
                    //  counted when served (`idle_served`)
                    return Verdict::Idle { until: cpu.regs.gpr[3] };
                }
                self.esc.serviced += 1;
                return Verdict::Resume;
            }
            if kind == Escape::Log {
                self.esc.serviced += 1;
            }
        }
        if let Trap::DirectStore { pc, ea, .. } = t {
            return self.direct_store(cpu, &t, pc, ea, position);
        }
        let declared_stop = matches!(t, Trap::SystemCall { .. }) && self.stop_on_call == Some(cpu.regs.gpr[3]);
        if !declared_stop {
            let (v, c) = crate::decide(&t, &self.policy);
            if let (crate::Verdict::Deliver, Some(c)) = (v, c) {
                cpu.post((c.interrupt, c.srr0));
                self.native_stats.0 += 1;
                if matches!(t, Trap::Illegal { .. } | Trap::Privileged { .. }) {
                    return Verdict::Delivered(TrapRecord::new(&t, cpu.fetched));
                }
                return Verdict::Resume;
            }
            self.native_stats.2 += 1;
        }
        let r = cpu.fetched;
        if !matches!(t, Trap::Unmapped { .. } | Trap::Attn { .. } | Trap::Slb { .. }) {
            //  the three the system answers without moving its "where am I"
            *position = Some((t.pc(), r.addr()));
        }
        Verdict::HandBack(TrapRecord::new(&t, r))
    }

    fn idle_served(&mut self, counted: bool) {
        if counted {
            self.esc.serviced += 1;
        }
    }

    fn bus_register_set(&mut self, ea: u64, bits: u64) {
        self.ds.set_bits(ea, bits);
    }

    fn bus_crossing(&mut self, cpu: &Cpu, pc: u64, position: &mut Option<(u64, u64)>) -> TrapRecord {
        let r = cpu.fetched;
        *position = Some((pc, r.addr()));
        self.native_stats.2 += 1;
        TrapRecord::bus(pc, r)
    }

    /// `MSR[EE]`, and the MSR.
    #[inline]
    fn line_open(&self, cpu: &Cpu) -> (bool, u64) {
        let m = cpu.regs.msr;
        (m & msr::EE != 0, m)
    }

    /// The external interrupt, `SRR0` = `at`; the instruction after a hot one no longer calls
    /// out (the guest is in the handler).
    fn external_line(&mut self, cpu: &mut Cpu, at: u64) {
        cpu.post((Interrupt::External, at));
        cpu.host.hot_prev = false;
    }

    /// A site armed at `real` or `ea`, the instruction after a hot one, the per-instruction
    /// stream, or the stack-segment stream with r1 in its segment.
    #[inline]
    fn instrumented(&self, cpu: &Cpu, ea: u64, real: u64) -> bool {
        let h = &cpu.host;
        h.hot_prev
            || h.trace_all
            || h.hot.contains_key(&real)
            || h.hot_ea.contains(&ea)
            || (h.trace_r1_seg != 0 && cpu.steps >= h.trace_r1_from
                && (cpu.regs.gpr[1] & 0xFFFF_FFFF_FF00_0000) == h.trace_r1_seg)
    }

    /// Read only with `MSR[IR]` and `MSR[DR]` both on; translated as a host probe does.
    fn guest_u64(&self, cpu: &Cpu, ea: u64) -> Option<Option<u64>> {
        let translated = cpu.regs.msr & (msr::IR | msr::DR) == (msr::IR | msr::DR);
        translated.then(|| solstice_cpu_ppcas::mmu::probe(&cpu.regs, &cpu.mem, ea, false).and_then(|r| cpu.mem.read_u64(r).ok()))
    }

    /// `Head`: the policy, the delivery counts, the declared stop code; `AfterLine`: the
    /// direct-store service; `AfterLink`: the reserved-opcode census.
    fn save_part(&self, w: &mut Writer, part: StatePart) {
        match part {
            StatePart::Head => {
                w.put(&self.policy);
                w.put(&self.native_stats);
                w.put(&self.stop_on_call);
            }
            StatePart::AfterLine => w.put(&self.ds),
            StatePart::AfterLink => w.put(&self.esc),
        }
    }

    fn load_part(&mut self, r: &mut Reader<'_>, part: StatePart) -> Result<(), StateError> {
        match part {
            StatePart::Head => {
                self.policy = r.get()?;
                self.native_stats = r.get()?;
                self.stop_on_call = r.get()?;
            }
            StatePart::AfterLine => self.ds = r.get()?,
            StatePart::AfterLink => self.esc = r.get()?,
        }
        Ok(())
    }
}

fn access_name(a: &Access) -> &'static str {
    match a {
        Access::Fetch => "fetch",
        Access::Load => "load",
        Access::Store => "store",
    }
}

/// Why an instruction did not complete, as the machine hands it back.  `pc` is the
/// instruction's own effective address; `fetch_real` is the frame it was fetched from, with
/// the translation context that produced it (`fetch_gen`, `fetch_form_bits`), because a later
/// walk of the page table may name a different frame.  The other fields are present for the
/// kinds that carry them and `None` otherwise.
#[derive(Clone, Debug)]
pub struct TrapRecord {
    pub kind: String,
    pub pc: u64,
    pub fetch_real: u64,
    pub fetch_gen: u32,
    pub fetch_form_bits: u8,
    pub ea: Option<u64>,
    pub real: Option<u64>,
    pub access: Option<String>,
    pub lev: Option<u32>,
    pub word: Option<u32>,
    pub what: Option<String>,
    pub size: Option<u32>,
}

impl TrapRecord {
    pub fn new(t: &Trap, cur: Real) -> TrapRecord {
        let mut r = TrapRecord {
            kind: t.kind().to_string(),
            pc: t.pc(),
            fetch_real: cur.addr(),
            fetch_gen: cur.ctx().gen,
            fetch_form_bits: cur.ctx().form_bits,
            ea: None,
            real: None,
            access: None,
            lev: None,
            word: None,
            what: None,
            size: None,
        };
        match t {
            Trap::Unmapped { ea, real, access, .. } => {
                r.ea = Some(*ea);
                r.real = Some(*real);
                r.access = Some(access_name(access).to_string());
            }
            Trap::DirectStore { ea, access, .. }
            | Trap::PageFault { ea, access, .. }
            | Trap::SegmentFault { ea, access, .. }
            | Trap::Protection { ea, access, .. } => {
                r.ea = Some(*ea);
                r.access = Some(access_name(access).to_string());
            }
            Trap::NoExecute { ea, .. } => {
                r.ea = Some(*ea);
                r.access = Some("fetch".to_string());
            }
            Trap::Alignment { ea, .. } => r.ea = Some(*ea),
            Trap::SystemCall { lev, .. } => r.lev = Some(*lev),
            Trap::Illegal { word, .. } | Trap::Privileged { word, .. } | Trap::Escape { word, .. } => {
                r.word = Some(*word)
            }
            Trap::Unimplemented { word, what, .. } => {
                r.word = Some(*word);
                r.what = Some(what.to_string());
            }
            Trap::Slb { ea, access, why, .. } => {
                r.ea = Some(*ea);
                r.access = Some(access_name(access).to_string());
                r.what = Some(why.to_string());
            }
            _ => {}
        }
        r
    }

    /// The machine serviced the direct-store access at `pc` and the bus has events the system
    /// must read before the lap goes on: kind `"bus"`.
    pub fn bus(pc: u64, cur: Real) -> TrapRecord {
        TrapRecord {
            kind: "bus".to_string(),
            pc,
            fetch_real: cur.addr(),
            fetch_gen: cur.ctx().gen,
            fetch_form_bits: cur.ctx().form_bits,
            ea: None,
            real: None,
            access: None,
            lev: None,
            word: None,
            what: None,
            size: None,
        }
    }
}

solstice_formats::state_struct!(TrapRecord {
    kind, pc, fetch_real, fetch_gen, fetch_form_bits, ea, real, access, lev, word, what, size
});
