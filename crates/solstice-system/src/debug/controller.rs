//! The controller: the debugger's state, owned by the chassis and serviced on the emulation
//! thread only -- the breakpoint table and its sites in the processor, the pause asked at a
//! callout, the controlling client, the taint.  Clients reach it through its channel
//! ([`super::DebugHandle`]); nothing here runs on another thread.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_machine_ppcas::PowerPcMachine;
use solstice_processor::BUDGET_EVERY;

use super::handle::{Envelope, SharedDebug};
use super::{
    families, BreakpointId, BreakpointInfo, BreakpointSpec, BreakpointTarget, Command, Compare, Condition, DebugAccess, DebugError,
    DebugHandle, DebugOptions, DebugState, PauseReason, Reply, SiteAddr, StatusInfo, StopRecord,
};
use crate::observers::Observers;
use solstice_environment::Environment;
use crate::system::System;

/// The registers a stop record carries until a client chooses others.
pub const DEFAULT_STOP_REGISTERS: [Register; 8] =
    [Register::Pc, Register::Lr, Register::Ctr, Register::Msr, Register::Cr, Register::Gpr(1), Register::Gpr(2), Register::Gpr(3)];

/// The register a debugger reads for `r`: the SPR numbers of XER (1), LR (8) and CTR (9) name
/// the processor's own registers, not the unused cells of the SPR file.
pub fn register_alias(r: Register) -> Register {
    match r {
        Register::Spr(1) => Register::Xer,
        Register::Spr(8) => Register::Lr,
        Register::Spr(9) => Register::Ctr,
        r => r,
    }
}

/// Register `r` as a debugger reads it ([`register_alias`]).
pub fn read_register(m: &Machine, r: Register) -> u64 {
    m.read(register_alias(r))
}

/// The most bytes one read returns.
pub const READ_MAX: u64 = 1 << 20;

/// A server a debugger endpoint runs (the GDB remote protocol's, the native API's): started
/// when power is applied, shut down when the run ends.
pub trait Frontend: Send {
    fn name(&self) -> &str;
    /// Stop listening and let every connection go.
    fn shutdown(&mut self);
}

/// What the processor's sites are reached through while the controller resolves, arms or
/// retires one: the machine of the IPL (none between IPLs), the observers sharing the sites,
/// and the placed image's environment (its objects and names).
pub struct Sites<'a> {
    pub m: Option<&'a mut Machine>,
    pub observers: Option<&'a mut Observers>,
    pub env: Option<&'a Environment>,
}

impl Sites<'_> {
    fn arm(&mut self, at: SiteAddr) {
        let (real, addr) = match at {
            SiteAddr::Effective(ea) => (false, ea),
            SiteAddr::Real(r) => (true, r),
        };
        if let Some(obs) = self.observers.as_deref_mut() {
            obs.share_site(real, addr, true);
        }
        let Some(m) = self.m.as_deref_mut() else { return };
        if real {
            m.arm_observed(addr, BUDGET_EVERY);
        } else {
            m.hot_ea_arm(addr, BUDGET_EVERY);
        }
    }

    /// Retire the site, unless the observers hold it too: it stays armed, never spent, and
    /// their registry keeps their own budget.
    fn disarm(&mut self, at: SiteAddr) {
        let (real, addr) = match at {
            SiteAddr::Effective(ea) => (false, ea),
            SiteAddr::Real(r) => (true, r),
        };
        if self.observers.as_deref_mut().and_then(|obs| obs.share_site(real, addr, false)).is_some() {
            return;
        }
        let Some(m) = self.m.as_deref_mut() else { return };
        if real {
            m.disarm_observed(addr);
        } else {
            m.hot_ea_disarm(addr);
        }
    }
}

/// The holder of a site held by another facility than a breakpoint (breakpoint numbers start
/// at 1).
pub(crate) const HOLD: BreakpointId = 0;

/// The breakpoint table and the processor sites it holds, each counted by the enabled
/// breakpoints armed at it.
#[derive(Default)]
pub(crate) struct Breakpoints {
    next: BreakpointId,
    pub table: BTreeMap<BreakpointId, BreakpointInfo>,
    armed: BTreeMap<SiteAddr, BTreeSet<BreakpointId>>,
    /// The symbol manifests object-relative targets resolve through.
    pub(crate) names: families::symbols::Manifests,
}

impl Breakpoints {
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// Add `spec`: resolved now (a target that does not resolve is kept pending) and armed when
    /// enabled.
    pub fn add(&mut self, spec: BreakpointSpec, sites: &mut Sites<'_>) -> BreakpointInfo {
        self.next += 1;
        let id = self.next;
        let info = BreakpointInfo { id, spec, hits: 0, stops: 0, sites: Vec::new(), pending: None };
        self.table.insert(id, info);
        self.resolve(id, sites);
        self.table[&id].clone()
    }

    /// Resolve `id` again and arm it where it resolves now (its old sites retired first).
    pub fn resolve(&mut self, id: BreakpointId, sites: &mut Sites<'_>) {
        self.unarm(id, sites);
        let Some(info) = self.table.get_mut(&id) else { return };
        match resolve_target(&info.spec.target, &self.names, sites.env, sites.m.as_deref()) {
            Ok(at) => {
                info.sites = at;
                info.pending = None;
            }
            Err(why) => {
                info.sites.clear();
                info.pending = Some(why);
            }
        }
        if info.spec.enabled {
            let at = info.sites.clone();
            for a in at {
                let holders = self.armed.entry(a).or_default();
                if holders.is_empty() {
                    sites.arm(a);
                }
                holders.insert(id);
            }
        }
    }

    /// Retire `id`'s sites (the table keeps it).
    fn unarm(&mut self, id: BreakpointId, sites: &mut Sites<'_>) {
        let Some(info) = self.table.get(&id) else { return };
        for a in &info.sites {
            if let Some(holders) = self.armed.get_mut(a) {
                holders.remove(&id);
                if holders.is_empty() {
                    self.armed.remove(a);
                    sites.disarm(*a);
                }
            }
        }
    }

    pub fn remove(&mut self, id: BreakpointId, sites: &mut Sites<'_>) -> Option<BreakpointInfo> {
        self.unarm(id, sites);
        self.table.remove(&id)
    }

    pub fn enable(&mut self, id: BreakpointId, enabled: bool, sites: &mut Sites<'_>) -> Option<BreakpointInfo> {
        self.table.get_mut(&id)?.spec.enabled = enabled;
        self.resolve(id, sites);
        self.table.get(&id).cloned()
    }

    /// Every site retired (the table keeps the breakpoints): the machine's state is saved
    /// without them.  [`Breakpoints::rearm_all`] puts them back.
    pub fn disarm_all(&mut self, sites: &mut Sites<'_>) {
        let ids: Vec<BreakpointId> = self.table.keys().copied().collect();
        for id in ids {
            self.unarm(id, sites);
            if let Some(info) = self.table.get_mut(&id) {
                info.sites.clear();
            }
        }
        let held: Vec<SiteAddr> = self.armed.keys().copied().collect();
        for at in held {
            self.release(at, sites);
        }
        self.armed.clear();
    }

    /// Hold `at` for another of the debugger's facilities (the watch family's execution trace),
    /// under the holder no breakpoint has ([`HOLD`]): armed while held, whatever the
    /// breakpoints there do.
    pub(crate) fn hold(&mut self, at: SiteAddr, sites: &mut Sites<'_>) {
        let holders = self.armed.entry(at).or_default();
        if holders.is_empty() {
            sites.arm(at);
        }
        holders.insert(HOLD);
    }

    /// Let go of `at` ([`Breakpoints::hold`]): retired unless a breakpoint holds it.
    pub(crate) fn release(&mut self, at: SiteAddr, sites: &mut Sites<'_>) {
        if let Some(holders) = self.armed.get_mut(&at) {
            if holders.remove(&HOLD) && holders.is_empty() {
                self.armed.remove(&at);
                sites.disarm(at);
            }
        }
    }

    /// Every breakpoint resolved and armed again: a new IPL's machine, a mapping changed.
    pub fn rearm_all(&mut self, sites: &mut Sites<'_>) {
        self.armed.clear();
        let ids: Vec<BreakpointId> = self.table.keys().copied().collect();
        for id in ids {
            if let Some(info) = self.table.get_mut(&id) {
                info.sites.clear();
            }
            self.resolve(id, sites);
        }
    }

    /// The ids of the enabled object or symbol breakpoints whose arming depends on the mapping:
    /// pending, or armed at a real address because the image gave no effective form (a page-table
    /// change may now give one, or move what a pending one needs).  Effective and real targets do
    /// not depend on the mapping.
    fn mapping_sensitive(&self) -> Vec<BreakpointId> {
        self.table
            .values()
            .filter(|b| b.spec.enabled && matches!(b.spec.target, BreakpointTarget::ObjectOffset { .. } | BreakpointTarget::Symbol(_)))
            .filter(|b| b.pending.is_some() || b.sites.iter().any(|s| matches!(s, SiteAddr::Real(_))))
            .map(|b| b.id)
            .collect()
    }

    /// Resolve and arm again every mapping-sensitive breakpoint ([`Breakpoints::mapping_sensitive`]).
    fn resolve_mapping_sensitive(&mut self, sites: &mut Sites<'_>) {
        for id in self.mapping_sensitive() {
            self.resolve(id, sites);
        }
    }

    /// The breakpoints armed at `ea` or `real`, in id order.
    fn at(&self, ea: u64, real: u64) -> Vec<BreakpointId> {
        let mut ids: Vec<BreakpointId> = Vec::new();
        for a in [SiteAddr::Effective(ea), SiteAddr::Real(real)] {
            if let Some(h) = self.armed.get(&a) {
                ids.extend(h.iter().copied());
            }
        }
        ids.sort_unstable();
        ids.dedup();
        ids
    }
}

/// Where a target is armed now.  The core resolves effective and real addresses; an object or
/// symbol goes to the symbols' family, with the manifests, the placed image and the machine as
/// they stand.
pub(crate) fn resolve_target(
    target: &BreakpointTarget, names: &families::symbols::Manifests, env: Option<&Environment>, m: Option<&Machine>,
) -> Result<Vec<SiteAddr>, String> {
    match target {
        BreakpointTarget::Effective(ea) => Ok(vec![SiteAddr::Effective(*ea)]),
        BreakpointTarget::Real(real) => Ok(vec![SiteAddr::Real(*real)]),
        other => families::symbols::resolve(other, names, env, m),
    }
}

/// Whether `c` holds now, at a breakpoint arrived at `hits` times (this one counted), with no
/// placed image (an object condition fails): [`families::conditions::holds`].
pub fn condition_holds(c: &Condition, m: &Machine, hits: u64) -> bool {
    families::conditions::holds(c, m, hits, None)
}

/// The debugger of one run.
pub struct DebugController {
    pub options: DebugOptions,
    rx: Receiver<Envelope>,
    tx: Sender<Envelope>,
    pub(crate) shared: Arc<SharedDebug>,
    pub(crate) state: DebugState,
    /// A pause asked at a callout (a breakpoint's): taken when the lap returns.
    pub(crate) pending: Option<PauseReason>,
    pub(crate) breakpoints: Breakpoints,
    pub(crate) stop_registers: Vec<Register>,
    /// Resuming at this PC from this step: a breakpoint there is not hit by the first
    /// instruction (it is the instruction the pause stood at).
    skip: Option<(u64, u64)>,
    /// The controlling client: its number and name.
    pub(crate) client: Option<(u64, String)>,
    /// Answers owed at the next pause (an attach that pauses).
    pub(crate) waiters: Vec<Sender<Result<Reply, DebugError>>>,
    /// Why the run is tainted, once a debugger write changed the guest.
    pub tainted: Option<String>,
    /// Every mutation, as the trace recorded it.
    pub audit: Vec<String>,
    /// The native API's token.
    pub token: Option<String>,
    pub(crate) frontends: Vec<Box<dyn Frontend>>,
    /// The IPL the machine is in (1 is the run's first).
    pub ipl: u32,
    /// The named patches applied (the mutation family).
    pub(crate) patches: families::mutation::Patches,
    /// The session directory the discovery files are in.
    pub(crate) session_dir: Option<PathBuf>,
    /// The record of the pause the machine stands at.
    pub(crate) last_stop: Option<StopRecord>,
    /// The translation cache's flush count as the mapping was last checked against: when it
    /// moves (the page table changed), a real-fallback or pending object breakpoint is resolved
    /// again.  Checked at the service tick, so no per-instruction cost.
    mapping_flushes: u64,
    /// The run's checkpoints and DASD overlays.
    pub(crate) checkpoints: families::checkpoint::Checkpoints,
    /// The display pipeline's provenance trace (the screen family).
    pub(crate) screen: families::screen::Tracer,
    /// The watch family's state: data watchpoints, the mapping history, provenance, the trace.
    pub(crate) watch: families::watch::WatchState,
}

impl DebugController {
    /// A controller for `options`, with no client.
    pub fn new(options: DebugOptions) -> DebugController {
        let (tx, rx) = mpsc::channel();
        let pending = options.waits_for_client().then_some(PauseReason::Attached);
        let shared = SharedDebug::new();
        *super::handle::lock(&shared.access) = options.access;
        DebugController {
            options,
            rx,
            tx,
            shared,
            state: DebugState::Running,
            pending,
            breakpoints: Breakpoints::default(),
            stop_registers: DEFAULT_STOP_REGISTERS.to_vec(),
            skip: None,
            client: None,
            waiters: Vec::new(),
            tainted: None,
            audit: Vec::new(),
            token: None,
            frontends: Vec::new(),
            ipl: 0,
            patches: Default::default(),
            session_dir: None,
            last_stop: None,
            mapping_flushes: 0,
            checkpoints: Default::default(),
            screen: Default::default(),
            watch: families::watch::WatchState::default(),
        }
    }

    /// The page table changed since the last check (the translation cache flushed): resolve
    /// every mapping-sensitive breakpoint again, so a real-address fallback picks up an effective
    /// form the new mapping gives and a pending object breakpoint arms where it moved.  Nothing
    /// is rearmed when no such breakpoint is set or the cache has not flushed.  Called at the
    /// service tick and between laps -- not per instruction.
    pub(crate) fn reresolve_on_mapping_change(&mut self, sites: &mut Sites<'_>) {
        let flushes = sites.m.as_deref().map_or(0, |m| m.tlb_stats().2);
        if flushes == self.mapping_flushes {
            return;
        }
        self.mapping_flushes = flushes;
        self.breakpoints.resolve_mapping_sensitive(sites);
    }

    /// The run's taint for the STOP block and the packages: `DEBUG-TAINTED: ...`, once a
    /// debugger write changed the guest.
    pub fn taint_line(&self) -> Option<String> {
        let first = self.tainted.as_ref()?;
        Some(format!("DEBUG-TAINTED: {} debugger mutation(s); the first: {first}", self.audit.len()))
    }

    /// The audit list as a package keeps it, once the run is tainted.
    pub fn audit_text(&self) -> Option<String> {
        self.taint_line().map(|l| format!("{l}\n\n{}\n", self.audit.join("\n")))
    }

    /// A frontend's way in.
    pub fn handle(&self) -> DebugHandle {
        DebugHandle { tx: self.tx.clone(), shared: self.shared.clone() }
    }

    pub fn access(&self) -> DebugAccess {
        self.options.access
    }

    /// Refused unless the run's access is at least `need`.
    pub fn require(&self, need: DebugAccess, what: &str) -> Result<(), DebugError> {
        let ok = match need {
            DebugAccess::Read => true,
            DebugAccess::Checkpoint => self.options.access != DebugAccess::Read,
            DebugAccess::Write => self.options.access == DebugAccess::Write,
        };
        if ok {
            return Ok(());
        }
        Err(DebugError::new(
            "refused",
            format!("{what}: the debugger's access is {}; it needs [debug] access = \"{}\"", self.options.access.name(), need.name()),
        ))
    }

    /// Whether a pause is due: asked at a callout, or the interrupt raised.
    #[inline]
    pub fn due(&self) -> bool {
        self.pending.is_some() || self.shared.interrupt.load(Ordering::Relaxed)
    }

    /// Ask for a pause at the next instruction boundary, from inside a lap (a hook at a callout:
    /// a watchpoint, a condition).  The caller ends the lap (`Machine::request_stop`).
    pub fn request_pause(&mut self, reason: PauseReason) {
        if self.pending.is_none() {
            self.pending = Some(reason);
        }
    }

    /// The pause due, taken: its reason, the interrupt lowered.
    pub(crate) fn take_pause(&mut self) -> PauseReason {
        self.shared.interrupt.store(false, Ordering::Relaxed);
        self.shared.woken();
        self.pending.take().unwrap_or(PauseReason::Interrupt)
    }

    /// The machine resumes at `pc`, from step `step`: a breakpoint at `pc` is not hit by the
    /// first instruction, unless that instruction is pending (it does not call out again).
    pub(crate) fn resuming(&mut self, pc: u64, step: u64, pending: bool) {
        self.shared.interrupt.store(false, Ordering::Relaxed);
        self.shared.woken();
        self.skip = (!pending).then_some((pc, step));
        self.state = DebugState::Running;
        self.shared.post(|b| b.state = DebugState::Running);
    }

    /// The machine paused: its record published, then every answer owed given (so a client
    /// answered sees the pause on the board).
    pub(crate) fn paused(&mut self, record: StopRecord) {
        self.state = DebugState::Paused(record.reason.clone());
        self.last_stop = Some(record.clone());
        let rec = record.clone();
        self.shared.post(move |b| {
            b.epoch += 1;
            b.state = DebugState::Paused(rec.reason.clone());
            b.stop = Some(rec);
        });
        for w in self.waiters.drain(..) {
            let _ = w.send(Ok(Reply::Stopped(record.clone())));
        }
    }

    /// A callout the system held, at the instruction at `ea` fetched from `real`, with the step
    /// counted (`step`) and the placed image `env`: whether a breakpoint pauses the machine
    /// here.  Its arrivals are counted, its condition evaluated; the caller ends the lap when it
    /// does.
    pub fn on_callout(&mut self, m: &Machine, ea: u64, real: u64, step: u64, env: Option<&Environment>) -> bool {
        if let Some((pc, from)) = self.skip {
            if step > from {
                self.skip = None;
                if pc == ea && step == from + 1 {
                    return false;
                }
            }
        }
        if self.breakpoints.is_empty() || self.pending.is_some() {
            return false;
        }
        for id in self.breakpoints.at(ea, real) {
            let Some(b) = self.breakpoints.table.get_mut(&id) else { continue };
            if !b.spec.enabled {
                continue;
            }
            b.hits += 1;
            let at = families::conditions::At { ea, real, env };
            if b.spec.condition.as_ref().map_or(true, |c| families::conditions::holds(c, m, b.hits, Some(&at))) {
                b.stops += 1;
                self.pending = Some(PauseReason::Breakpoint(id));
                return true;
            }
        }
        false
    }

    /// A temporary breakpoint that paused the machine goes.
    pub(crate) fn retire_temporary(&mut self, reason: &PauseReason, sites: &mut Sites<'_>) {
        if let PauseReason::Breakpoint(id) = reason {
            if self.breakpoints.table.get(id).is_some_and(|b| b.spec.temporary) {
                self.breakpoints.remove(*id, sites);
            }
        }
    }

    /// The next command queued, if any.
    pub(crate) fn try_next(&self) -> Option<Envelope> {
        self.rx.try_recv().ok()
    }

    /// The next command, waiting at most `wait`.
    pub(crate) fn next_within(&self, wait: std::time::Duration) -> Option<Envelope> {
        self.rx.recv_timeout(wait).ok()
    }

    /// The status, as the machine stands (`m`: none between IPLs).
    pub(crate) fn status(&self, m: Option<&Machine>) -> StatusInfo {
        StatusInfo {
            state: self.state.clone(),
            step: m.map_or(0, super::service::retired),
            pc: m.map_or(0, |m| m.read(Register::Pc)),
            client: self.client.as_ref().map(|(_, n)| n.clone()),
            access: self.options.access,
            breakpoints: self.breakpoints.table.len(),
            tainted: self.tainted.clone(),
            ipl: self.ipl,
            pause_pending: self.due(),
        }
    }

    /// The run ends: posted first, then the frontends shut down, the discovery files withdrawn,
    /// the clients told.  A connection whose reading side the shutdown closes tells its client
    /// the run's end only when it finds the run ended, so the end is posted before.
    pub fn shutdown(&mut self) {
        self.shared.post(|b| b.gone = true);
        for f in &mut self.frontends {
            f.shutdown();
        }
        self.frontends.clear();
        if let Some(dir) = &self.session_dir {
            super::discovery::withdraw(dir);
        }
        for w in self.waiters.drain(..) {
            let _ = w.send(Err(DebugError::new("gone", "the run ended")));
        }
        // answer what is queued: the run will not
        while let Ok(env) = self.rx.try_recv() {
            let _ = env.reply.send(Err(DebugError::new("gone", "the run ended")));
        }
    }
}

/// What a command's execution leaves the pause loop to do.
pub(crate) enum Outcome {
    /// Answer it.
    Answer(Result<Reply, DebugError>),
    /// Answer it once the machine runs on (`Continue`, a paused `Detach`).
    Resume(Result<Reply, DebugError>),
    /// Step `n` instructions, then answer with the stop record.
    Step(u64),
    /// The answer is owed at the next pause (the controller holds the sender).
    Owed,
}

/// The context a command executes in, on the emulation thread: the machine (`None` between
/// IPLs), the system around it, and the controller (taken out of the chassis while it runs).
pub struct Cx<'a, 'r> {
    pub m: Option<&'a mut Machine>,
    pub sys: Option<&'a mut System<'r>>,
    pub dbg: &'a mut DebugController,
    /// The machine stands paused (else it runs, or there is none).
    pub paused: bool,
}

impl Cx<'_, '_> {
    /// A line in the session's trace (`DEBUG| ...`).
    pub fn say(&mut self, line: &str) {
        if let Some(sys) = self.sys.as_deref_mut() {
            sys.say(&format!("DEBUG| {line}"));
        }
    }

    /// The machine, or the refusal: there is none between IPLs.
    pub fn machine(&mut self) -> Result<&mut Machine, DebugError> {
        self.m.as_deref_mut().ok_or_else(|| DebugError::new("no-processor", "the processor has no power"))
    }

    /// A debugger write changed the guest: the audit line in the trace, and the run tainted
    /// (said once).  The mutation family calls it for every write.
    pub fn mutated(&mut self, audit: &str) {
        let step = self.m.as_deref().map_or(0, super::service::retired);
        let line = format!("MUTATION step {step}: {audit}");
        self.say(&line);
        self.dbg.audit.push(line);
        if self.dbg.tainted.is_none() {
            self.dbg.tainted = Some(audit.to_string());
            self.say("DEBUG-TAINTED: register or memory state was changed by the host debugger");
        }
    }
}

/// Perform `cmd` from client `client`.
pub(crate) fn execute(cmd: Command, client: u64, reply: &Sender<Result<Reply, DebugError>>, cx: &mut Cx<'_, '_>) -> Outcome {
    let attached = cx.dbg.client.as_ref().is_some_and(|(id, _)| *id == client);
    match cmd {
        Command::Attach { client: name, pause } => {
            if cx.dbg.client.as_ref().is_some_and(|(id, _)| *id != client) {
                return Outcome::Answer(Err(DebugError::new("busy", "another client controls the machine")));
            }
            cx.dbg.client = Some((client, name.clone()));
            cx.say(&format!("attach: {name}{}", if pause { ", pausing the machine" } else { "" }));
            if !pause {
                return Outcome::Answer(Ok(Reply::Done));
            }
            match (&cx.dbg.last_stop, cx.paused) {
                (Some(rec), true) => Outcome::Answer(Ok(Reply::Stopped(rec.clone()))),
                // between IPLs: attached at once, the pause pending -- the next IPL waits at its
                // first instruction (status names it pending; a detach takes it back)
                _ if cx.m.is_none() => {
                    cx.dbg.request_pause(PauseReason::Attached);
                    Outcome::Answer(Ok(Reply::Done))
                }
                _ => {
                    cx.dbg.request_pause(PauseReason::Attached);
                    cx.dbg.waiters.push(reply.clone());
                    Outcome::Owed
                }
            }
        }
        _ if !attached => {
            if matches!(cmd, Command::Detach) {
                return Outcome::Answer(Ok(Reply::Done));
            }
            Outcome::Answer(Err(DebugError::new("not-attached", "attach first; one client controls the machine")))
        }
        Command::Detach => {
            let name = cx.dbg.client.take().map(|(_, n)| n).unwrap_or_default();
            let ids: Vec<BreakpointId> = cx.dbg.breakpoints.table.keys().copied().collect();
            let mut sites = cx.sites_split();
            for id in &ids {
                sites.1.breakpoints.remove(*id, &mut sites.0);
            }
            let watches = families::watch::detached(sites.1, sites.0.m.as_deref_mut());
            cx.dbg.stop_registers = DEFAULT_STOP_REGISTERS.to_vec();
            // a pause the client asked and was not taken goes with it (no client would be left to
            // resume the machine), the next IPL's that an attach between IPLs asked among them
            cx.dbg.pending = None;
            cx.dbg.shared.interrupt.store(false, Ordering::Relaxed);
            if !cx.dbg.due() {
                cx.dbg.shared.woken();
            }
            cx.say(&format!("detach: {name}; {} breakpoint(s) and {watches} watchpoint(s) removed{}", ids.len(), if cx.paused { ", the machine runs on" } else { "" }));
            if cx.paused && families::checkpoint::stop_if_broken(cx) {
                return Outcome::Answer(Ok(Reply::Done));
            }
            if cx.paused {
                Outcome::Resume(Ok(Reply::Running))
            } else {
                Outcome::Answer(Ok(Reply::Done))
            }
        }
        cmd if !cx.paused && !cmd.answered_running() => Outcome::Answer(Err(DebugError::new(
            if cx.m.is_none() { "no-processor" } else { "not-paused" },
            format!("{}: the machine {}; pause it first", cmd.name(), if cx.m.is_none() { "has no processor powered" } else { "runs" }),
        ))),
        Command::Status => {
            let st = cx.dbg.status(cx.m.as_deref());
            Outcome::Answer(Ok(Reply::Status(st)))
        }
        Command::Interrupt => {
            if cx.paused {
                return Outcome::Answer(Ok(cx.dbg.last_stop.clone().map_or(Reply::Done, Reply::Stopped)));
            }
            if cx.m.is_some() {
                cx.dbg.request_pause(PauseReason::Interrupt);
            }
            Outcome::Answer(Ok(Reply::Done))
        }
        Command::Continue | Command::Step { .. } if cx.dbg.checkpoints.broken().is_some() => {
            Outcome::Answer(Err(families::checkpoint::broken_refusal(cx.dbg, cmd.name())))
        }
        Command::Continue => {
            cx.say("continue");
            Outcome::Resume(Ok(Reply::Running))
        }
        Command::Step { count: 0 } => Outcome::Answer(Err(DebugError::new("bad-request", "step: the count is at least 1"))),
        Command::Step { count } => Outcome::Step(count),
        Command::StopRecord => Outcome::Answer(cx.dbg.last_stop.clone().map(Reply::Stopped).ok_or_else(|| DebugError::new("not-paused", "no pause"))),
        Command::SetStopRegisters(regs) => {
            cx.dbg.stop_registers = regs;
            Outcome::Answer(Ok(Reply::Done))
        }
        Command::ReadRegisters(regs) => Outcome::Answer(cx.machine().map(|m| Reply::Registers(regs.iter().map(|r| (*r, read_register(m, *r))).collect()))),
        Command::ReadEffective { ea, len } => Outcome::Answer(read_checked(len).and_then(|_| {
            let m = cx.machine()?;
            m.read_ea(ea, len)
                .map(Reply::Bytes)
                .ok_or_else(|| DebugError::new("unmapped", format!("[{ea:#x}, +{len:#x}): a page of the range does not translate")))
        })),
        Command::ReadReal { real, len } => Outcome::Answer(read_checked(len).and_then(|_| {
            let m = cx.machine()?;
            m.read_real(real, len as usize).map(Reply::Bytes).map_err(|e| DebugError::new("unmapped", format!("real [{real:#x}, +{len:#x}): {}", e.message)))
        })),
        Command::Translate { ea, forced } => Outcome::Answer(cx.machine().map(|m| Reply::Translation { ea, forced, real: m.translate(ea, forced) })),
        Command::Instruction { ea } => Outcome::Answer(cx.machine().map(|m| {
            let at = ea.unwrap_or_else(|| m.read(Register::Pc));
            Reply::Instruction(super::service::instruction_at(m, at))
        })),
        Command::BreakAdd(spec) => {
            // a bare numeric `ID+off` is refused unless ID names a placed object (it is not kept
            // pending: it may have been meant as an address)
            if super::families::symbols::numeric_object(&spec.target) {
                let env = cx.sys.as_deref().map(|s| &s.environment);
                if let Err(why) = super::families::symbols::locate(&spec.target, &cx.dbg.breakpoints.names, env) {
                    return Outcome::Answer(Err(DebugError::new("bad-request", why)));
                }
            }
            let mut sites = cx.sites_split();
            let info = sites.1.breakpoints.add(spec, &mut sites.0);
            cx.say(&format!(
                "break.add #{} at {}{}",
                info.id,
                info.spec.target,
                info.pending.as_ref().map_or(String::new(), |why| format!(" (pending: {why})"))
            ));
            Outcome::Answer(Ok(Reply::Breakpoint(info)))
        }
        Command::BreakRemove(id) => {
            let mut sites = cx.sites_split();
            match sites.1.breakpoints.remove(id, &mut sites.0) {
                Some(info) => {
                    cx.say(&format!("break.remove #{id}"));
                    Outcome::Answer(Ok(Reply::Breakpoint(info)))
                }
                None => Outcome::Answer(Err(no_breakpoint(id))),
            }
        }
        Command::BreakEnable { id, enabled } => {
            let mut sites = cx.sites_split();
            match sites.1.breakpoints.enable(id, enabled, &mut sites.0) {
                Some(info) => Outcome::Answer(Ok(Reply::Breakpoint(info))),
                None => Outcome::Answer(Err(no_breakpoint(id))),
            }
        }
        Command::BreakList => Outcome::Answer(Ok(Reply::Breakpoints(cx.dbg.breakpoints.table.values().cloned().collect()))),
        Command::Family(f) => Outcome::Answer(families::execute(f, cx)),
    }
}

impl Cx<'_, '_> {
    /// The sites and the controller, borrowed apart.
    pub fn sites_split(&mut self) -> (Sites<'_>, &mut DebugController) {
        let (observers, env) = match self.sys.as_deref_mut() {
            Some(s) => (s.observers.as_deref_mut(), Some(&s.environment)),
            None => (None, None),
        };
        (Sites { m: self.m.as_deref_mut(), observers, env }, &mut *self.dbg)
    }

    /// Every breakpoint resolved and armed again: an object placed, a mapping changed, a
    /// checkpoint restored.
    pub fn rearm_breakpoints(&mut self) {
        let (mut sites, dbg) = self.sites_split();
        dbg.breakpoints.rearm_all(&mut sites);
        families::watch::rearm(dbg, &mut sites);
    }
}

fn no_breakpoint(id: BreakpointId) -> DebugError {
    DebugError::new("bad-request", format!("no breakpoint #{id}"))
}

fn read_checked(len: u64) -> Result<(), DebugError> {
    if len == 0 || len > READ_MAX {
        return Err(DebugError::new("bad-request", format!("a read is 1 to {READ_MAX} bytes, not {len}")));
    }
    Ok(())
}

/// Every pause of the trace is a line; the client's name is in the attach line.
pub(crate) fn pause_line(rec: &StopRecord) -> String {
    let what = match &rec.reason {
        PauseReason::Breakpoint(id) => format!("breakpoint #{id}"),
        PauseReason::Watchpoint(w) => format!(
            "watchpoint #{}: {} of {} byte(s) at ea {:#x} real {:#x} by pc {:#x}, after it executed",
            w.watchpoint,
            if w.store { "a store" } else { "a load" },
            w.size,
            w.ea,
            w.real,
            w.pc
        ),
        PauseReason::Condition(why) => format!("condition: {why}"),
        PauseReason::Fault(why) => format!("fault: {why}"),
        r => r.name().to_string(),
    };
    format!(
        "paused at step {} pc {:#x}{} ({what}){}",
        rec.step,
        rec.pc,
        rec.real.map_or(String::new(), |r| format!(" real {r:#x}")),
        rec.disassembly.as_ref().map_or(String::new(), |d| format!(": {d}"))
    )
}

/// Comparisons spelled as a client writes them.
pub fn parse_compare(op: &str) -> Option<Compare> {
    Some(match op {
        "==" => Compare::Eq,
        "!=" => Compare::Ne,
        "<" => Compare::Lt,
        "<=" => Compare::Le,
        ">" => Compare::Gt,
        ">=" => Compare::Ge,
        _ => return None,
    })
}
