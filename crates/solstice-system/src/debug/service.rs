//! The controller in the run: installed in each IPL's machine, told at every callout the system
//! holds, serviced at the service tick and between laps while the machine runs, and while it is
//! paused, the pause itself -- a loop that answers the clients and the control port and runs no
//! instruction.
//!
//! **What a pause freezes.**  The processor executes nothing and its instruction clock does not
//! move, so the guest's time does not either (a declared clock that follows the host's wall
//! catches up once the machine runs on, as after any host stall).  The bus and its controllers
//! are not ticked: nothing is posted to the guest, and no device's guest-visible state changes.
//! What lives on host threads stays up: the TN5250 listeners and their clients (a keystroke is
//! queued, and reaches the guest once it runs), the LAN port's reader (its queue holds at most
//! 1024 frames; more are lost and counted, as on a busy wire), the front panel's port and the
//! control port, whose requests are answered while paused (a stop or a power-off ends the
//! pause and the run as it would end a running one; a snapshot is taken where the pause
//! stands).

use std::time::Duration;

use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_machine_ppcas::PowerPcMachine;
use solstice_processor::{Processor, Style};

use super::controller::{execute, pause_line, Cx, DebugController, Outcome, Sites};
use super::{DebugState, InstructionInfo, PauseReason, Reply, StopRecord};
use crate::run::Ea;
use crate::system::{Ipl, System};

/// How long the pause loop waits for a command before it looks at the control port again.
const PAUSE_POLL: Duration = Duration::from_millis(20);

/// The instruction at effective address `at`: the real it is fetched from (the frame of the
/// last callout when it is pending there), its word, its text (the processor's disassembler's,
/// one space between its parts).
pub(crate) fn instruction_at(m: &Machine, at: u64) -> InstructionInfo {
    let pending = m.pending_callout() && m.read(Register::Pc) == at;
    let real = match m.position() {
        Some((ea, real)) if pending && ea == at => Some(real),
        _ => m.translate(at, false),
    };
    let word = real.and_then(|r| m.read_real(r, 4).ok()).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let disassembly = word.and_then(|w| <solstice_machine_ppcas::Cpu as Processor>::disassemble(&w.to_be_bytes(), at, Style::Simplified)).map(|(t, _)| t.split_whitespace().collect::<Vec<_>>().join(" "));
    InstructionInfo { ea: at, real, word, disassembly }
}

/// The instructions retired before the PC's: the instruction clock, less the pending
/// instruction a callout counted before it executed.  A step of `n` moves it by `n`.
pub fn retired(m: &Machine) -> u64 {
    m.instructions_retired() - u64::from(m.pending_callout())
}

/// The record of a pause for `reason`, as the machine stands.
pub(crate) fn stop_record(m: &Machine, sys: &System, dbg: &DebugController, reason: PauseReason) -> StopRecord {
    let pc = m.read(Register::Pc);
    let insn = instruction_at(m, pc);
    let at = super::families::symbols::object_at(&sys.environment, pc, insn.real);
    let label = at.as_ref().and_then(|(o, off)| dbg.breakpoints.names.name_at(o, *off));
    StopRecord {
        reason,
        step: retired(m),
        pc,
        real: insn.real,
        instruction: insn.word,
        disassembly: insn.disassembly,
        location: Some(label.unwrap_or_else(|| sys.environment.name_code(pc))),
        object: at.as_ref().map(|(o, _)| o.clone()),
        offset: at.map(|(_, off)| off),
        registers: dbg.stop_registers.iter().map(|r| (*r, super::controller::read_register(m, *r))).collect(),
        ipl: dbg.ipl,
    }
}

impl System<'_> {
    /// The controller, taken out of the chassis while `f` runs with the system.
    pub(crate) fn with_debug<R>(&mut self, f: impl FnOnce(&mut DebugController, &mut System) -> R) -> Option<R> {
        let mut dbg = self.chassis.debug.take()?;
        let r = f(&mut dbg, self);
        self.chassis.debug = Some(dbg);
        Some(r)
    }

    /// A callout the system held at `ea` (fetched from `real`, step `step` counted), after the
    /// system's own work there: a breakpoint whose instruction is still the next to execute
    /// pauses the machine before it (the lap ends at once).
    #[inline]
    pub(crate) fn debug_callout(&mut self, m: &mut Machine, ea: Ea, real: u64, step: u64) {
        let Some(dbg) = self.chassis.debug.as_mut() else { return };
        if super::families::watch::on_callout(dbg, ea.0, real, step) {
            m.request_stop();
            return;
        }
        if m.read(Register::Pc) == ea.0 && dbg.on_callout(m, ea.0, real, step, Some(&self.environment)) {
            m.request_stop();
        }
    }

    /// While the machine runs (the service tick, between laps): the commands queued that are
    /// answered running; a pause asked ends the lap.
    pub(crate) fn debug_serve_running(&mut self, m: &mut Machine) {
        if self.chassis.debug.is_none() {
            return;
        }
        self.with_debug(|dbg, sys| {
            while let Some(env) = dbg.try_next() {
                let mut cx = Cx { m: Some(&mut *m), sys: Some(&mut *sys), dbg: &mut *dbg, paused: false };
                match execute(env.cmd, env.client, &env.reply, &mut cx) {
                    Outcome::Answer(a) | Outcome::Resume(a) => {
                        let _ = env.reply.send(a);
                    }
                    Outcome::Step(_) => {
                        let _ = env.reply.send(Err(super::DebugError::new("not-paused", "step: the machine runs; pause it first")));
                    }
                    Outcome::Owed => {}
                }
            }
            super::families::watch::on_service(dbg, m, sys);
            {
                // a page-table change re-resolves a real-fallback or pending object breakpoint
                let mut sites = Sites { m: Some(&mut *m), observers: sys.observers.as_deref_mut(), env: Some(&sys.environment) };
                dbg.reresolve_on_mapping_change(&mut sites);
            }
            if dbg.due() {
                m.request_stop();
            }
        });
    }

    /// After the processor ran (a lap, a step's run): the accesses on the debugger's ranges
    /// taken -- a watchpoint's hit asks for the pause (the run returned right after it).
    #[inline]
    pub(crate) fn debug_after_run(&mut self, m: &mut Machine) {
        if self.chassis.debug.is_none() {
            return;
        }
        self.with_debug(|dbg, sys| super::families::watch::after_run(dbg, m, sys));
    }
}

impl DebugController {
    /// Between IPLs (standby): the commands queued, answered with no machine.  No pause is
    /// taken here, so the nap's wake a pausing command raised is lowered before it is answered
    /// (else every nap of the next IPL would end at once) -- unless a pause is still due (an
    /// attach with a pause, an interrupt), which the next IPL takes at its first instruction.
    pub fn serve_standby(&mut self) {
        while let Some(env) = self.try_next() {
            let mut cx = Cx { m: None, sys: None, dbg: &mut *self, paused: false };
            let outcome = execute(env.cmd, env.client, &env.reply, &mut cx);
            if !self.due() {
                self.shared.woken();
            }
            match outcome {
                Outcome::Answer(a) | Outcome::Resume(a) => {
                    let _ = env.reply.send(a);
                }
                Outcome::Step(_) | Outcome::Owed => {
                    let _ = env.reply.send(Err(super::DebugError::new("no-processor", "the processor has no power")));
                }
            }
        }
    }
}

/// The instruction clock's value a step of `n` (at least 1) from `start` ends at, `None` past
/// its end: a pending instruction is counted already, it executes first and `n - 1` more.
fn step_target(start: u64, n: u64, pending: bool) -> Option<u64> {
    start.checked_add(n - u64::from(pending))
}

/// How a pause ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PauseEnd {
    /// The machine runs on.
    Run,
    /// The run stops (the operator, a signal, a stop under the pause).
    Stop,
}

impl Ipl<'_> {
    /// At an IPL's first lap: every breakpoint resolved and armed again in the IPL's machine
    /// (the IPL boundary).
    pub(crate) fn debug_install(&mut self) {
        let Some(mut dbg) = self.system.chassis.debug.take() else { return };
        dbg.ipl = self.system.chassis.ipl_number;
        {
            let mut sites = Sites { m: Some(&mut self.machine), observers: self.system.observers.as_deref_mut(), env: Some(&self.system.environment) };
            dbg.breakpoints.rearm_all(&mut sites);
            super::families::watch::rearm(&mut dbg, &mut sites);
        }
        if let Some(line) = dbg.checkpoints.on_ipl(&mut self.machine) {
            self.system.say(&format!("DEBUG| {line}"));
        }
        let armed = dbg.breakpoints.table.values().filter(|b| !b.sites.is_empty()).count();
        let pending = dbg.breakpoints.table.len() - armed;
        {
            // the objects are placed again: the patches checked, those made to follow reapplied
            let mut cx = Cx { m: Some(&mut self.machine), sys: Some(&mut self.system), dbg: &mut dbg, paused: false };
            super::families::mutation::on_ipl(&mut cx);
        }
        super::families::screen::on_ipl(&mut self.machine, &mut dbg);
        self.system.say(&format!(
            "DEBUG| IPL {}: the debugger is installed ({} access); {armed} breakpoint(s) armed, {pending} pending{}",
            dbg.ipl,
            dbg.options.access.name(),
            if dbg.pending == Some(PauseReason::Attached) { "; the first instruction waits for the client" } else { "" }
        ));
        self.system.chassis.debug = Some(dbg);
    }

    /// Whether a pause is due.
    #[inline]
    pub(crate) fn debug_due(&self) -> bool {
        self.system.chassis.debug.as_ref().is_some_and(|d| d.due())
    }

    /// The pause: taken where the machine stands, between laps.  The clients and the control
    /// port are answered until a client resumes the machine (`Run`) or the run stops (`Stop`).
    pub(crate) fn debug_pause(&mut self) -> PauseEnd {
        self.pause_serving(false)
    }

    /// The pause, `held` at a fatal stop ([`Self::debug_hold_fatal`]): a step is refused
    /// (`held`), since it would run the machine on past the stop the run ends in and rewrite
    /// that stop's record; continue or detach lets the run end.
    fn pause_serving(&mut self, held: bool) -> PauseEnd {
        let reason = match self.system.chassis.debug.as_mut() {
            Some(dbg) => dbg.take_pause(),
            None => return PauseEnd::Run,
        };
        self.enter_pause(reason);
        loop {
            if let Some(signal) = crate::sys::take_signal() {
                self.system.stop_signal(&mut self.machine, signal);
            }
            self.system.poll_control(&mut self.machine, false);
            self.system.flush_deferred();
            if let Some(req) = self.system.snapshot_due.take() {
                self.take(req);
            }
            if self.system.stopped_by().is_some() {
                self.leave_pause(None);
                return PauseEnd::Stop;
            }
            let Some(env) = self.system.chassis.debug.as_ref().and_then(|d| d.next_within(PAUSE_POLL)) else { continue };
            let Some(mut dbg) = self.system.chassis.debug.take() else { return PauseEnd::Run };
            let outcome = {
                let mut cx = Cx { m: Some(&mut self.machine), sys: Some(&mut self.system), dbg: &mut dbg, paused: true };
                execute(env.cmd, env.client, &env.reply, &mut cx)
            };
            self.system.chassis.debug = Some(dbg);
            match outcome {
                Outcome::Answer(a) => {
                    let _ = env.reply.send(a);
                }
                Outcome::Owed => {}
                Outcome::Resume(a) => {
                    self.leave_pause(Some("continue"));
                    let _ = env.reply.send(a);
                    return PauseEnd::Run;
                }
                Outcome::Step(_) if held => {
                    let why = "step: the machine is held at its fatal stop, which stays the run's record; continue or detach ends the run";
                    let _ = env.reply.send(Err(super::DebugError::new("held", why)));
                }
                Outcome::Step(n) => {
                    let (start, pending) = (self.machine.instructions_retired(), self.machine.pending_callout());
                    let Some(target) = step_target(start, n, pending) else {
                        let why = format!("step: {n} instructions from step {start} pass the end of the instruction clock");
                        let _ = env.reply.send(Err(super::DebugError::new("bad-request", why)));
                        continue;
                    };
                    let reason = self.debug_step(n, target);
                    if self.system.stopped_by().is_some() {
                        let _ = env.reply.send(Err(super::DebugError::new("stopped", "the run stopped during the step")));
                        self.leave_pause(None);
                        return PauseEnd::Stop;
                    }
                    self.enter_pause(reason);
                    let rec = self.system.chassis.debug.as_ref().and_then(|d| d.last_stop.clone());
                    let _ = env.reply.send(rec.map(Reply::Stopped).ok_or_else(|| super::DebugError::new("gone", "no record")));
                }
            }
        }
    }

    /// The machine pauses for `reason`: a temporary breakpoint retired, the record made and
    /// published, the trace's line.
    fn enter_pause(&mut self, reason: PauseReason) {
        let Some(mut dbg) = self.system.chassis.debug.take() else { return };
        {
            let mut sites = Sites { m: Some(&mut self.machine), observers: self.system.observers.as_deref_mut(), env: Some(&self.system.environment) };
            dbg.retire_temporary(&reason, &mut sites);
        }
        let rec = stop_record(&self.machine, &self.system, &dbg, reason);
        self.system.say(&format!("DEBUG| {}", pause_line(&rec)));
        dbg.paused(rec);
        self.system.chassis.debug = Some(dbg);
    }

    /// The pause ends: the machine runs on from where it stands (`why`), or the run stops.
    fn leave_pause(&mut self, why: Option<&str>) {
        let pending = self.machine.pending_callout();
        let (pc, step) = (self.machine.read(Register::Pc), self.machine.instructions_retired());
        if let Some(why) = why {
            self.system.say(&format!("DEBUG| {why}: runs on from step {} pc {pc:#x}", retired(&self.machine)));
        }
        if let Some(dbg) = self.system.chassis.debug.as_mut() {
            dbg.resuming(pc, step, pending);
            if why.is_none() {
                dbg.state = DebugState::Running;
            }
        }
    }

    /// Retire `n` instructions from the pause, or fewer when a breakpoint, the interrupt, a
    /// trap the system cannot service or the run's stop comes first.  A step is a count of the
    /// instruction clock: an instruction retired, or an interrupt's entry taken in its place.
    /// Returns why the machine pauses again.
    fn debug_step(&mut self, n: u64, target: u64) -> PauseReason {
        let pending = self.machine.pending_callout();
        let pc = self.machine.read(Register::Pc);
        let start = self.machine.instructions_retired();
        self.system.say(&format!("DEBUG| step {n} from step {} pc {pc:#x}", retired(&self.machine)));
        if let Some(dbg) = self.system.chassis.debug.as_mut() {
            dbg.resuming(pc, start, pending);
        }
        let mut first = true;
        let reason = loop {
            let left = target.saturating_sub(self.machine.instructions_retired());
            if left == 0 && !first {
                break PauseReason::SingleStep;
            }
            first = false;
            let at = self.machine.read(Register::Pc);
            let exit = match self.machine.run(at, left, &mut self.system) {
                Ok(exit) => exit,
                Err(e) => break PauseReason::Fault(e.message),
            };
            self.system.debug_after_run(&mut self.machine);
            if let Some(trap) = exit.trap {
                if !self.system.service_trap(&mut self.machine, &trap) {
                    break PauseReason::Fault(format!("unserviced {} at pc {:#x}", trap.kind, trap.pc));
                }
            }
            if self.system.stopped_by().is_some() {
                break PauseReason::Fault("the run stopped".to_string());
            }
            if self.debug_due() {
                break self.system.chassis.debug.as_mut().map_or(PauseReason::Interrupt, |d| d.take_pause());
            }
            if exit.reason == "done" {
                break PauseReason::SingleStep;
            }
        };
        self.system.after_lap(&mut self.machine);
        reason
    }

    /// The run loop's pause point (`Ipl::run`, between laps): the commands answered running;
    /// when a pause is due, the pause.  Returns whether the run goes on.
    pub(crate) fn debug_between_laps(&mut self, pc: &mut Ea) -> bool {
        if self.system.chassis.debug.is_none() {
            return true;
        }
        self.system.debug_serve_running(&mut self.machine);
        if !self.debug_due() {
            return true;
        }
        let end = self.debug_pause();
        *pc = Ea(self.machine.read(Register::Pc));
        end == PauseEnd::Run
    }
}

/// A stop `[debug] on_fatal = "debugger"` holds for a postmortem: an emulator fault (an
/// unserviced trap, a lap that could not go on, a held producer), a hang, and the guest's own
/// termination (`attn`, an interrupt with no delivery vector) -- not the budget, the operator's
/// stops, or the guest ending the run on purpose: its power-off, or the environment's halt
/// request (`GUEST HALTED`, how a program under the simulator environment ends).
pub(crate) fn fatal_stop(class: crate::stops::Class, text: &str) -> bool {
    use crate::stops::Class;
    match class {
        Class::Emulator | Class::Hang => true,
        Class::Guest => !crate::stops::powered_off(class, text) && !text.starts_with(crate::stops::HALTED),
        Class::Cap | Class::Operator | Class::Unclassified => false,
    }
}

impl Ipl<'_> {
    /// `[debug] on_fatal = "debugger"`: the run's laps ended in a fatal stop ([`fatal_stop`]),
    /// which the debugger holds -- the machine where it stopped, a `fault` pause served to every
    /// frontend -- until a client lets it go.  The stop stays the run's record whatever happens
    /// in the pause; the run then ends as it would have.
    pub(crate) fn debug_hold_fatal(&mut self) {
        if self.system.chassis.config.debug.on_fatal != "debugger" || self.system.chassis.debug.is_none() {
            return;
        }
        let Some(text) = self.system.stopped_by().map(|t| t.to_string()) else { return };
        if !fatal_stop(self.system.stop_class_now(), &text) {
            return;
        }
        if let Some(dbg) = self.system.chassis.debug.as_mut() {
            dbg.request_pause(PauseReason::Fault(text.clone()));
        }
        let (machine, dir) = (self.system.chassis.session.machine.display().to_string(), self.system.chassis.session.dir.display().to_string());
        let held = format!(
            "the machine is held at the fatal stop ({text}) until a client lets it go: `solstice debug {machine}`, or gdb's `target remote` on the port in {dir}/gdb.port; a step is refused, and continue or detach ends the run as it would have ended"
        );
        eprintln!("DEBUG: {held}");
        self.system.say(&format!("DEBUG| {held}"));
        // the pause leaves at a recorded stop: the fatal one is set aside meanwhile, and kept;
        // a step is refused, so the machine, the PC and the stop dump stay the fatal stop's
        let saved = (self.system.laps.stop.text.take(), self.system.laps.stop.class.take());
        let _ = self.pause_serving(true);
        (self.system.laps.stop.text, self.system.laps.stop.class) = saved;
    }
}

impl Ipl<'_> {
    /// The machine's state as a snapshot or a problem package keeps it: without the debugger's
    /// sites in the processor (they are the run's host state, not the machine's), which are
    /// armed again after.
    pub(crate) fn saved_state_file(&mut self) -> Result<solstice_formats::state::File, solstice_formats::state::StateError> {
        let Some(mut dbg) = self.system.chassis.debug.take() else { return self.state_file() };
        {
            let mut sites = Sites { m: Some(&mut self.machine), observers: self.system.observers.as_deref_mut(), env: Some(&self.system.environment) };
            dbg.breakpoints.disarm_all(&mut sites);
        }
        let file = self.state_file();
        {
            let mut sites = Sites { m: Some(&mut self.machine), observers: self.system.observers.as_deref_mut(), env: Some(&self.system.environment) };
            dbg.breakpoints.rearm_all(&mut sites);
            super::families::watch::rearm(&mut dbg, &mut sites);
        }
        self.system.chassis.debug = Some(dbg);
        file
    }
}

impl crate::vm::Chassis {
    /// Power is applied with a debugger: its controller made, the native API's token kept in
    /// the session (mode 0600, and in `[debug] token_file`'s file), its endpoints started.
    pub fn start_debug(&mut self, options: super::DebugOptions) -> Result<(), crate::system::Refused> {
        let refused = |why: String| crate::system::Refused(format!("debugger: {why}"));
        let mut dbg = DebugController::new(options);
        *super::handle::lock(&dbg.shared.waker) = Some(self.shared.clone());
        let dir = self.session.dir.clone();
        dbg.session_dir = Some(dir.clone());
        if dbg.options.api_listen.is_some() {
            let token = super::discovery::load_or_create_token(dbg.options.token_file.as_deref()).map_err(refused)?;
            super::discovery::write_private(&dir.join(super::discovery::TOKEN_FILE), &format!("{token}\n")).map_err(|e| refused(e.to_string()))?;
            *super::handle::lock(&dbg.shared.token) = Some(token.clone());
            dbg.token = Some(token);
        }
        if let Some(why) = dbg.options.disk_writes.refusal(dbg.options.checkpoint_dir.as_deref()) {
            return Err(refused(why));
        }
        if let Some(cow) = &dbg.options.checkpoint_dir {
            std::fs::create_dir_all(cow).map_err(|e| refused(format!("[debug] checkpoints {}: {e}", cow.display())))?;
        }
        let handle = dbg.handle();
        if let Some(port) = self.panel.port.as_ref() {
            port.set_debug(handle.clone());
        }
        let session = &mut self.session;
        session.config_line(&dbg.options.describe());
        if let Some(cow) = &dbg.options.checkpoint_dir {
            session.notice(crate::run::Step(0), "DEBUG", &super::families::checkpoint::cow_notice(cow, &dbg.options.disk_writes));
            if let Some(w) = super::families::unnamed::warning(cow, &session.machine) {
                session.notice(crate::run::Step(0), "DEBUG", &w);
            }
        }
        let started = super::frontends::start(&dbg.options, &handle, &dir, &mut |line| session.say(line));
        match started {
            Ok(f) => dbg.frontends = f,
            Err(why) => {
                dbg.shutdown();
                return Err(refused(why));
            }
        }
        self.debug = Some(Box::new(dbg));
        Ok(())
    }
}
