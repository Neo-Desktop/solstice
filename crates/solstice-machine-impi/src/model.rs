//! `ImpiModel`: what is particular to the IMPI machine, as `solstice-machine` asks it.
//!
//! **Concepts.**  `solstice_machine::Machine<P, M>` runs any processor in laps and asks its
//! family's model at each crossing (`solstice_processor::MachineModel`).  For the CISC
//! machine:
//!
//! * **Traps.**  The system processor (`solstice_cpu_impi::system::SysImpi`) serves VLIC's own
//!   exceptions, SVLs and task switches itself (they are HLIC's, horizontal microcode the
//!   processor stands in for), so what reaches the model is a halt: an unimplemented form, `TI`
//!   (terminate immediately in machine check mode: the check stop), a state the
//!   hardware takes as a machine check, or a wait no event can end.  Each is handed back
//!   ([`ImpiRecord`]); the system stops with the panel showing the last SRC.
//! * **The wait state.**  An empty TDQ with no bus event pending is the machine's idle: the
//!   processor returns `Exit::Idle { deadline }` (the next timer, TOD units) and the machine's
//!   idle service raises the clock to it: the wait state jumps to the timer.
//! * **The bus.**  Not a `Verdict::BusStore`: `0D r,8` hands the bus a 64-byte operation block
//!   whose completion VLIC reads in the very next instruction, so the bus is the processor's own
//!   crossing (`SysImpi<B: Bus>`, the bridge [`crate::CiscBus`]), as the PowerPC processor's MMIO
//!   dispatch is.  What arrives later is the processor's posted queue (`Processor::post`).
//! * **The external line.**  The machine's line is the RISC platform's presentation controller,
//!   which nothing raises on this machine (there is no SPD bus).  Should a declared raise present
//!   it, the processor takes it as HLIC takes an I/O event: every posted bus event due by now is
//!   delivered (a receive buffer from CAT+0xB8, `EQM` on the I/O register table, `SENDC`).

use solstice_cpu_impi::system::observe::Observer;
use solstice_cpu_impi::system::{Bus, Halt, SysImpi};
use solstice_processor::{MachineModel, Processor, RealStore, StatePart, Verdict};

/// A halt handed back to the system: what, where, and the stop's text (its prefix classifies
/// it, `solstice-system`'s `stops.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImpiRecord {
    /// The halt as the processor gave it.
    pub halt: Halt,
    /// The instruction address `(B0 & ~0xFFFF) | IAR`.
    pub pc: u64,
    /// The steps retired.
    pub steps: u64,
    /// The task running (TDE+0xF2), or "(wait)".
    pub task: String,
}

impl ImpiRecord {
    /// The stop's one line, prefixed as the system classifies it: `GUEST TERMINATED THE
    /// MACHINE` (TI), `MACHINE CHECK`, `UNIMPLEMENTED INSTRUCTION`, `OPERATOR` (an observer
    /// stopped it), `no progress` (a wait no event can end), `NOT MODELLED` (a path the
    /// architecture followed does not have).
    pub fn stop_text(&self) -> String {
        match &self.halt {
            Halt::Terminate { reg, code } => format!(
                "GUEST TERMINATED THE MACHINE: TI (0D e4) with R{reg:X} = {code:04X} at {:012X} in task {} (the check stop; the panel keeps its SRC)",
                self.pc, self.task
            ),
            // the bus model could not answer: the emulator's stop, not the guest's
            Halt::Check(why) if why.starts_with("BUS: ") => format!("{why} (at {:012X}, task {})", self.pc, self.task),
            Halt::Check(why) => format!("MACHINE CHECK: {why} (at {:012X}, task {})", self.pc, self.task),
            Halt::Unknown { what, .. } => format!("UNIMPLEMENTED INSTRUCTION: {what} at {:012X} in task {}: {}", self.pc, self.task, self.halt),
            Halt::WaitForever => "no progress: the wait state with the TDQ empty, no timer armed and no bus event pending".to_string(),
            // the operator armed what stopped it: an observer's stop
            Halt::Observed(why) => format!("OPERATOR: {why} (at {:012X}, task {})", self.pc, self.task),
            // the program reached what the machine modelled does not have: the emulator's stop
            Halt::NotInArch { .. } => format!("NOT MODELLED: {} (at {:012X}, task {})", self.halt, self.pc, self.task),
        }
    }
}

/// The IMPI machine's model.
#[derive(Clone, Debug, Default)]
pub struct ImpiModel {
    /// Halts handed back.
    pub handed_back: u64,
    /// Idles the machine served (counted) or not (the bus's owed completion answered it).
    pub idles: u64,
    pub idles_uncounted: u64,
    /// External-line presentations taken (none expected: nothing raises the line).
    pub lines_taken: u64,
}

impl<B: Bus, O: Observer> MachineModel<SysImpi<B, O>> for ImpiModel {
    type Record = ImpiRecord;

    fn on_trap(&mut self, cpu: &mut SysImpi<B, O>, trap: Halt, position: &mut Option<(u64, u64)>) -> Verdict<ImpiRecord> {
        let pc = Processor::pc(cpu);
        *position = Some((pc, cpu.probe_real(pc).unwrap_or(0)));
        self.handed_back += 1;
        let task = cpu.tname();
        Verdict::HandBack(ImpiRecord { halt: trap, pc, steps: cpu.cpu.steps, task })
    }

    fn idle_served(&mut self, counted: bool) {
        if counted {
            self.idles += 1;
        } else {
            self.idles_uncounted += 1;
        }
    }

    fn bus_crossing(&mut self, cpu: &SysImpi<B, O>, pc: u64, position: &mut Option<(u64, u64)>) -> ImpiRecord {
        // never asked: the model asks for no `Verdict::BusStore`
        *position = Some((pc, cpu.probe_real(pc).unwrap_or(0)));
        ImpiRecord { halt: Halt::Check("a bus store crossing on the IMPI machine".into()), pc, steps: cpu.cpu.steps, task: String::new() }
    }

    /// HLIC takes an I/O event whatever task runs; the status word is the dispatch flag.
    fn line_open(&self, cpu: &SysImpi<B, O>) -> (bool, u64) {
        (true, cpu.cpu.disp_enabled as u64)
    }

    fn external_line(&mut self, cpu: &mut SysImpi<B, O>, _at: u64) {
        self.lines_taken += 1;
        if let Err(h) = cpu.deliver_due() {
            // a delivery that fails is the processor's machine check at its next step
            cpu.halt_at_next_step(h);
        }
    }

    fn instrumented(&self, _cpu: &SysImpi<B, O>, _ea: u64, _real: u64) -> bool {
        false
    }

    /// The doubleword at virtual (or V=R) `ea`, by the processor's translation (the PD and the
    /// hash chain), without effects.
    fn guest_u64(&self, cpu: &SysImpi<B, O>, ea: u64) -> Option<Option<u64>> {
        let Some(r) = cpu.probe_real(ea) else { return Some(None) };
        let mut b = [0u8; 8];
        Some(cpu.store().read(r, &mut b).ok().map(|_| u64::from_be_bytes(b)))
    }

    fn save_part(&self, w: &mut solstice_formats::state::Writer, part: StatePart) {
        if part == StatePart::Head {
            w.put(&(self.handed_back, self.idles, self.idles_uncounted, self.lines_taken));
        }
    }

    fn load_part(&mut self, r: &mut solstice_formats::state::Reader<'_>, part: StatePart) -> Result<(), solstice_formats::state::StateError> {
        if part == StatePart::Head {
            (self.handed_back, self.idles, self.idles_uncounted, self.lines_taken) = r.get()?;
        }
        Ok(())
    }
}
