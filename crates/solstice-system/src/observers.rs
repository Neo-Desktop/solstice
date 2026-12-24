//! The observers of one run: the registry of what each armed, the arming into the machine, and
//! the delivery at each crossing (`solstice_observe`).
//!
//! An observer is called; what it asks is queued and applied here after it returns.  Its execute
//! sites go into the processor's own sets as OBSERVATION sites (a budget that is not the
//! machine's mark, so a site the machine depends on stays the machine's), never into the system's
//! callout set: at a callout only an observer asked for, the system runs none of its site work,
//! so observation cannot move the machine.
//!
//! **Several arms, one processor site.**  The processor keeps one site per address; the registry
//! counts how many live arms hold each address it armed and retires the processor's site only
//! when the last one goes.  The processor's budget at a site is a rate limiter, raised to the
//! largest any live arm asked; the budget an arm asked for is kept exactly here, per instruction:
//! a symbol's every effective-address form of one instruction is one site.
//!
//! **Exact counts.**  The processor counts an execution at a site only when its own test for the
//! site was reached -- a callout is charged to the FIRST test that fires.  At every callout the
//! registry adds the execution to each armed address whose test was not reached (a real site
//! below `hot_real`, an effective-address site below `hot_ea`), so an arm's `executed` is every
//! execution of its sites while it was live.
//!
//! Every arm is reported at the end of the run: the sites it resolved and the specs it could
//! not, the executions counted, how many were delivered.

use solstice_machine_ppcas::PowerPcMachine;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use solstice_processor::BUDGET_EVERY;
use solstice_environment::Environment;
use solstice_machine::icp::DeliveryRow;
use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_observe::{
    Access, Accesses, ArmId, Budget, ContextNamer, Coverage, Ctx, Deadline, Delivery, ExecuteArm, Hit, Insn, Key, Ledger, Observer,
    Probe, Request, Requests, Site, Stop, Stream, StreamArm, WatchArm,
};

use crate::run::{Ea, Real, Step};

/// The processor's data-watch log between two laps.
const WATCH_LAP_CAP: usize = 1 << 16;
/// No registered deadline.
const NEVER: u64 = 1 << 62;

/// What the system does on an observer's behalf once the observer has returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// An event, its source the observer's name.
    Emit { source: String, kind: String, text: String },
    Say(String),
    Stop(String),
}

/// One address armed in the processor: a real site or an effective-address site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Addr {
    Real(u64),
    Ea(u64),
}

/// One instruction an execute arm counts its budget on: a real address (a `Site::Real`, and every
/// form of a `Site::Symbol` word), or an effective address (a `Site::Ea`).
type SiteKey = (bool, u64);

/// What one execute arm keeps.
struct ExecuteSites {
    /// Every address armed for it: the instruction it stands for, and the processor's hit count
    /// at that address when the arm took it.
    addrs: BTreeMap<Addr, (SiteKey, u64)>,
    budget: Budget,
    follow: bool,
    control: bool,
    /// Deliveries per instruction.
    per_site: HashMap<SiteKey, u32>,
}

enum Kind {
    Execute(ExecuteSites),
    Sample,
    /// A stream and whether the processor's stream is on for it (inside its window).
    Stream(StreamArm, bool),
    Watch(WatchArm),
    Interrupts,
    Deadline { next: u64, period: Option<u64> },
}

impl Kind {
    fn name(&self) -> &'static str {
        match self {
            Kind::Execute(_) => "execute",
            Kind::Sample => "sample",
            Kind::Stream(..) => "stream",
            Kind::Watch(_) => "watch",
            Kind::Interrupts => "interrupts",
            Kind::Deadline { .. } => "deadline",
        }
    }
}

struct Arm {
    owner: usize,
    label: String,
    kind: Kind,
    live: bool,
    sites: u64,
    unresolved: Vec<String>,
    /// Executions the processor did not count itself (a callout charged to an earlier test), and,
    /// for addresses no longer armed for it, everything they had counted.
    extra: u64,
    delivered: u64,
    /// The followed instructions outside the arm (its leaves).
    leaves: u64,
    /// A data watch's accesses past its cap.
    dropped: u64,
    /// A data watch's accesses the processor's log lost before any arm saw them.
    lost: u64,
}

struct Slot {
    obs: Box<dyn Observer>,
    name: String,
}

/// One thing to tell one observer.
enum Message {
    Hit(Hit),
    Insn(Insn),
    Access(Access),
    Delivery(Delivery),
    Deadline(ArmId, u64),
}

/// The arms as the ledger an observer reads while it is called.
struct View<'a> {
    m: &'a Machine,
    arms: &'a BTreeMap<ArmId, Arm>,
    serviced: &'a HashSet<u64>,
}

impl Ledger for View<'_> {
    fn serviced(&self, real: u64) -> bool {
        self.serviced.contains(&real)
    }

    fn coverage(&self, arm: ArmId) -> Option<Coverage> {
        self.arms.get(&arm).map(|a| coverage_of(self.m, a))
    }
}

/// The processor's executions at `a` since an arm took it with `base` counted.
fn hits_since(m: &Machine, a: Addr, base: u64) -> u64 {
    let now = match a {
        Addr::Real(r) => m.site_hits(r),
        Addr::Ea(e) => m.ea_site_hits(e),
    };
    now.map_or(0, |s| s.hits.saturating_sub(base))
}

fn coverage_of(m: &Machine, a: &Arm) -> Coverage {
    let executed = match &a.kind {
        Kind::Execute(x) => a.extra + x.addrs.iter().map(|(addr, (_, base))| hits_since(m, *addr, *base)).sum::<u64>(),
        Kind::Watch(_) => a.delivered + a.dropped + a.lost,
        _ => a.delivered,
    };
    Coverage {
        sites: a.sites,
        unresolved: a.unresolved.clone(),
        executed,
        delivered: a.delivered,
        silent: executed.saturating_sub(a.delivered + a.dropped + a.lost),
        dropped: a.dropped + a.lost,
        armed: a.live,
    }
}

/// The processor's name for why it called out, as a static string.
fn reason_of(reason: &str) -> &'static str {
    match reason {
        "deadline" => "deadline",
        "hot_real" => "hot_real",
        "hot_ea" => "hot_ea",
        "hot_prev" => "hot_prev",
        "hot_prev_hot" => "hot_prev_hot",
        "ext_armed" => "ext_armed",
        "trace_all" => "trace_all",
        "trace_r1" => "trace_r1",
        _ => "other",
    }
}

/// Every observer of the run, and what each armed.
pub struct Observers {
    slots: Vec<Slot>,
    namers: Vec<Box<dyn ContextNamer>>,
    arms: BTreeMap<ArmId, Arm>,
    /// The live arms holding each address armed in the processor, and the processor budget it
    /// was armed with (the largest any of them asked).
    by_addr: HashMap<Addr, (Vec<ArmId>, u32)>,
    samplers: Vec<ArmId>,
    streams: Vec<ArmId>,
    watches: Vec<ArmId>,
    /// The processor's watch ranges, by index: which arm each is.
    watch_index: Vec<ArmId>,
    interrupts: Vec<ArmId>,
    deadlines: Vec<ArmId>,
    /// The arms that asked to follow their last delivery.
    following: Vec<ArmId>,
    requests: Requests,
    /// The machine's own real sites (S7).
    serviced: HashSet<u64>,
    /// Addresses another owner of observation sites (the debugger) holds in the processor: an
    /// arm letting go of one leaves the processor's site armed.
    shared_sites: HashSet<Addr>,
}

impl Default for Observers {
    fn default() -> Self {
        Observers::new()
    }
}

impl Observers {
    pub fn new() -> Observers {
        Observers {
            slots: Vec::new(),
            namers: Vec::new(),
            arms: BTreeMap::new(),
            by_addr: HashMap::new(),
            samplers: Vec::new(),
            streams: Vec::new(),
            watches: Vec::new(),
            watch_index: Vec::new(),
            interrupts: Vec::new(),
            deadlines: Vec::new(),
            following: Vec::new(),
            requests: Requests::new(),
            serviced: HashSet::new(),
            shared_sites: HashSet::new(),
        }
    }

    /// Another owner of observation sites (the debugger) takes (`held`) or lets go of the
    /// address `addr` (a real address when `real`).  Returns the budget the observers hold it
    /// with, when they do: the other owner, letting go, leaves the site armed with it.
    pub fn share_site(&mut self, real: bool, addr: u64, held: bool) -> Option<u32> {
        let a = if real { Addr::Real(addr) } else { Addr::Ea(addr) };
        if held {
            self.shared_sites.insert(a);
        } else {
            self.shared_sites.remove(&a);
        }
        self.by_addr.get(&a).map(|(_, budget)| *budget)
    }

    /// Register an observer: it is asked to arm once the image is placed.
    pub fn observe(&mut self, o: Box<dyn Observer>) {
        let name = o.name().to_string();
        self.slots.push(Slot { obs: o, name });
    }

    pub fn name_contexts(&mut self, n: Box<dyn ContextNamer>) {
        self.namers.push(n);
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn names(&self) -> Vec<String> {
        self.slots.iter().map(|s| s.name.clone()).collect()
    }

    /// Once, after placement and the machine's own sites: every observer arms.  `serviced` is
    /// the reals the image placed the machine's own sites at (which the machine arms by their
    /// effective addresses, never by these).  An observer that refuses to arm refuses the boot.
    pub fn install(&mut self, m: &mut Machine, env: &Environment, serviced: impl IntoIterator<Item = u64>) -> Result<Vec<Effect>, String> {
        self.serviced = serviced.into_iter().collect();
        let mut queued = Vec::new();
        for i in 0..self.slots.len() {
            let got = {
                let Observers { slots, namers, arms, requests, serviced, .. } = self;
                let probe = Probe::new(m, env.symbols.as_ref(), &env.placement.objects, namers);
                let view = View { m, arms, serviced };
                let mut cx = Ctx::new(probe, requests, &view);
                slots[i].obs.arm(&mut cx)
            };
            got.map_err(|e| format!("the observer {} could not arm: {e}", self.slots[i].name))?;
            queued.push((i, self.requests.take()));
        }
        Ok(self.apply(m, env, queued))
    }

    // ---- applying what the observers asked ------------------------------------------------

    fn apply(&mut self, m: &mut Machine, env: &Environment, queued: Vec<(usize, Vec<Request>)>) -> Vec<Effect> {
        let mut out = Vec::new();
        let mut resync_deadline = false;
        for (owner, reqs) in queued {
            let source = self.slots[owner].name.clone();
            for r in reqs {
                match r {
                    Request::Execute(id, a) => self.arm_execute(m, env, owner, id, a),
                    Request::Sample(id, label) => {
                        self.new_arm(owner, id, label, Kind::Sample, 0);
                        self.samplers.push(id);
                    }
                    Request::Stream(id, a) => {
                        let label = a.label.clone();
                        self.new_arm(owner, id, label, Kind::Stream(a, false), 1);
                        self.streams.push(id);
                        resync_deadline = true;
                    }
                    Request::Watch(id, a) => {
                        let label = a.label.clone();
                        self.new_arm(owner, id, label, Kind::Watch(a), 1);
                        self.watches.push(id);
                        self.sync_watches(m);
                    }
                    Request::Interrupts(id, label) => {
                        self.new_arm(owner, id, label, Kind::Interrupts, 0);
                        self.interrupts.push(id);
                    }
                    Request::Deadline(id, label, d) => {
                        let now = m.instructions_retired();
                        let (next, period) = match d {
                            Deadline::At(s) => (s, None),
                            Deadline::Every { period, first } => {
                                let p = period.max(1);
                                (first.unwrap_or(now + p), Some(p))
                            }
                        };
                        self.new_arm(owner, id, label, Kind::Deadline { next, period }, 1);
                        self.deadlines.push(id);
                        resync_deadline = true;
                    }
                    Request::Retire(id) => {
                        if self.arms.get(&id).is_some_and(|a| a.owner == owner) {
                            self.retire(m, id);
                            resync_deadline = true;
                        }
                    }
                    Request::RetireRange(id, lo, hi) => {
                        if self.arms.get(&id).is_some_and(|a| a.owner == owner) {
                            self.retire_range(m, id, lo, hi);
                        }
                    }
                    Request::Emit(kind, text) => out.push(Effect::Emit { source: source.clone(), kind, text }),
                    Request::Say(line) => out.push(Effect::Say(line)),
                    Request::Stop(text) => out.push(Effect::Stop(text)),
                }
            }
        }
        if resync_deadline {
            self.streams_due(m, None);
            m.set_deadline(self.next_due());
        }
        out
    }

    fn new_arm(&mut self, owner: usize, id: ArmId, label: String, kind: Kind, sites: u64) {
        self.arms.insert(
            id,
            Arm { owner, label, kind, live: true, sites, unresolved: Vec::new(), extra: 0, delivered: 0, leaves: 0, dropped: 0, lost: 0 },
        );
    }

    fn arm_execute(&mut self, m: &mut Machine, env: &Environment, owner: usize, id: ArmId, a: ExecuteArm) {
        let symbols = env.symbols.as_ref();
        let mut addrs: BTreeMap<Addr, SiteKey> = BTreeMap::new();
        let mut unresolved = Vec::new();
        let words = |len: u64| (0..len.max(4) / 4).map(|i| i * 4);
        for (site, len) in a.sites.iter().map(|s| (s, 4)).chain(a.ranges.iter().map(|(s, n)| (s, *n))) {
            match site {
                Site::Real(r) => {
                    for o in words(len) {
                        addrs.insert(Addr::Real(r + o), (false, r + o));
                    }
                }
                Site::Ea(e) => {
                    for o in words(len) {
                        let ea = e.wrapping_add(o);
                        addrs.insert(Addr::Ea(ea), (true, ea));
                    }
                }
                Site::Symbol(spec) => match symbols.and_then(|s| s.forms(spec)) {
                    Some((real, forms)) if !forms.is_empty() => {
                        for o in words(len) {
                            for f in &forms {
                                addrs.insert(Addr::Ea(f.wrapping_add(o)), (false, real + o));
                            }
                        }
                    }
                    _ => unresolved.push(spec.clone()),
                },
            }
        }
        let budget = match a.budget {
            Budget::Every => BUDGET_EVERY,
            Budget::Calls(n) => n.min(BUDGET_EVERY - 1),
        };
        let sites = addrs.values().collect::<BTreeSet<_>>().len() as u64;
        let mut held = BTreeMap::new();
        for (addr, key) in addrs {
            let base = self.take_addr(m, addr, id, budget);
            held.insert(addr, (key, base));
        }
        let x = ExecuteSites { addrs: held, budget: a.budget, follow: a.follow, control: a.control, per_site: HashMap::new() };
        self.new_arm(owner, id, a.label, Kind::Execute(x), sites);
        if let Some(arm) = self.arms.get_mut(&id) {
            arm.unresolved = unresolved;
        }
    }

    /// Arm `addr` in the processor for `id` with `budget` (raised to it when another arm holds it
    /// with less); returns the processor's hit count there now, the arm's base.
    fn take_addr(&mut self, m: &mut Machine, addr: Addr, id: ArmId, budget: u32) -> u64 {
        let e = self.by_addr.entry(addr).or_insert_with(|| (Vec::new(), 0));
        if !e.0.contains(&id) {
            e.0.push(id);
        }
        e.1 = e.1.max(budget);
        match addr {
            Addr::Real(r) => {
                m.arm_observed(r, budget);
                m.site_hits(r).map_or(0, |s| s.hits)
            }
            Addr::Ea(ea) => {
                m.hot_ea_arm(ea, budget);
                m.ea_site_hits(ea).map_or(0, |s| s.hits)
            }
        }
    }

    /// `id` lets go of `addr`: the processor's site is retired when no live arm holds it.
    fn drop_addr(&mut self, m: &mut Machine, addr: Addr, id: ArmId) {
        let Some(e) = self.by_addr.get_mut(&addr) else { return };
        e.0.retain(|a| *a != id);
        if e.0.is_empty() {
            self.by_addr.remove(&addr);
            if self.shared_sites.contains(&addr) {
                return;
            }
            match addr {
                Addr::Real(r) => m.disarm_observed(r),
                Addr::Ea(ea) => m.hot_ea_disarm(ea),
            }
        }
    }

    /// Retire `id` whole: its addresses let go, its counts kept as they stand.
    fn retire(&mut self, m: &mut Machine, id: ArmId) {
        let Some(mut arm) = self.arms.remove(&id) else { return };
        if !arm.live {
            self.arms.insert(id, arm);
            return;
        }
        let executed = coverage_of(m, &arm).executed;
        arm.live = false;
        match &mut arm.kind {
            Kind::Execute(x) => {
                arm.extra = executed;
                let addrs: Vec<Addr> = std::mem::take(&mut x.addrs).into_keys().collect();
                for a in addrs {
                    self.drop_addr(m, a, id);
                }
            }
            Kind::Sample => self.samplers.retain(|a| *a != id),
            Kind::Stream(..) => self.streams.retain(|a| *a != id),
            Kind::Watch(_) => self.watches.retain(|a| *a != id),
            Kind::Interrupts => self.interrupts.retain(|a| *a != id),
            Kind::Deadline { .. } => self.deadlines.retain(|a| *a != id),
        }
        let (stream, watch) = (matches!(arm.kind, Kind::Stream(..)), matches!(arm.kind, Kind::Watch(_)));
        self.following.retain(|a| *a != id);
        self.arms.insert(id, arm);
        if stream {
            self.sync_stream(m);
        }
        if watch {
            self.sync_watches(m);
        }
    }

    /// Retire the addresses of `id` in `[lo, hi)` (by the address each was armed under).
    fn retire_range(&mut self, m: &mut Machine, id: ArmId, lo: u64, hi: u64) {
        let gone: Vec<(Addr, u64)> = match self.arms.get_mut(&id) {
            Some(Arm { kind: Kind::Execute(x), live: true, .. }) => {
                let hit: Vec<Addr> = x.addrs.keys().copied().filter(|a| matches!(a, Addr::Real(v) | Addr::Ea(v) if (lo..hi).contains(v))).collect();
                hit.into_iter().filter_map(|a| x.addrs.remove(&a).map(|(_, base)| (a, base))).collect()
            }
            _ => return,
        };
        let mut counted = 0;
        for (a, base) in &gone {
            counted += hits_since(m, *a, *base);
            self.drop_addr(m, *a, id);
        }
        if let Some(arm) = self.arms.get_mut(&id) {
            arm.extra += counted;
        }
    }

    /// Turn each stream on inside its window and retire it past it; `at` = the instruction about
    /// to execute, `(step, ea, real, r1, word)`, when called at a deadline.  Returns the streams
    /// that came on at this instruction.
    fn streams_due(&mut self, m: &mut Machine, at: Option<u64>) -> Vec<ArmId> {
        let step = at.unwrap_or_else(|| m.instructions_retired());
        let mut on = Vec::new();
        let mut done = Vec::new();
        for id in &self.streams {
            let Some(Arm { kind: Kind::Stream(s, live_on), live: true, .. }) = self.arms.get_mut(id) else { continue };
            if step > s.to {
                done.push(*id);
            } else if !*live_on && step >= s.from {
                *live_on = true;
                on.push(*id);
            }
        }
        for id in done {
            self.retire(m, id);
        }
        self.sync_stream(m);
        on
    }

    /// The processor's stream: every instruction while an `All` arm is on; the first segment arm
    /// that is on, its segment.
    fn sync_stream(&mut self, m: &mut Machine) {
        let mut all = false;
        let mut seg = (0u64, 0u64);
        for id in &self.streams {
            if let Some(Arm { kind: Kind::Stream(s, true), live: true, .. }) = self.arms.get(id) {
                match s.stream {
                    Stream::All => all = true,
                    Stream::StackSegment(g) if seg.0 == 0 => seg = (g, s.from),
                    Stream::StackSegment(_) => {}
                }
            }
        }
        m.set_stream(all, seg.0, seg.1);
    }

    /// The processor's watch: every live arm's range with the arm's own filters (the processor
    /// charges an access to the first range that takes it; the registry tells every arm it
    /// lands in).
    fn sync_watches(&mut self, m: &mut Machine) {
        m.watch_clear();
        self.watch_index.clear();
        for id in &self.watches {
            if let Some(Arm { kind: Kind::Watch(w), live: true, .. }) = self.arms.get(id) {
                let kind = match w.accesses {
                    Accesses::Loads => Some(0u8),
                    Accesses::Stores => Some(1),
                    Accesses::Both => None,
                };
                m.watch_add_filtered(w.lo, w.len, id.to_string(), w.key == Key::Real, kind, w.from, w.to);
                self.watch_index.push(*id);
            }
        }
        m.watch_filter(None, 0, u64::MAX, WATCH_LAP_CAP);
    }

    /// The next step a deadline arm, or a stream's window edge, is due.
    fn next_due(&self) -> u64 {
        let mut due = NEVER;
        for id in self.deadlines.iter().chain(&self.streams) {
            let at = match self.arms.get(id) {
                Some(Arm { kind: Kind::Deadline { next, .. }, live: true, .. }) => *next,
                Some(Arm { kind: Kind::Stream(s, on), live: true, .. }) => {
                    if *on {
                        s.to.saturating_add(1)
                    } else {
                        s.from
                    }
                }
                _ => continue,
            };
            due = due.min(at);
        }
        due
    }

    // ---- delivering -------------------------------------------------------------------------

    /// Call each observer with its messages, in registration order then arm order; what they
    /// ask is applied after the last returns.
    fn deliver(&mut self, m: &mut Machine, env: &Environment, mut msgs: Vec<(usize, ArmId, Message)>) -> Vec<Effect> {
        if msgs.is_empty() {
            return Vec::new();
        }
        msgs.sort_by_key(|(owner, id, _)| (*owner, *id));
        for (_, id, msg) in &msgs {
            if let Some(a) = self.arms.get_mut(id) {
                match msg {
                    Message::Hit(h) if h.leaving => a.leaves += 1,
                    _ => a.delivered += 1,
                }
            }
        }
        let mut queued: Vec<(usize, Vec<Request>)> = Vec::new();
        {
            let Observers { slots, namers, arms, requests, serviced, .. } = self;
            let probe = Probe::new(m, env.symbols.as_ref(), &env.placement.objects, namers);
            let view = View { m, arms, serviced };
            for (owner, _id, msg) in &msgs {
                {
                    let mut cx = Ctx::new(probe, requests, &view);
                    let o = &mut slots[*owner].obs;
                    match msg {
                        Message::Hit(h) => o.execute(&mut cx, h),
                        Message::Insn(i) => o.instruction(&mut cx, i),
                        Message::Access(a) => o.access(&mut cx, a),
                        Message::Delivery(d) => o.interrupt(&mut cx, d),
                        Message::Deadline(arm, due) => o.deadline(&mut cx, *arm, *due),
                    }
                }
                if !requests.is_empty() {
                    queued.push((*owner, requests.take()));
                }
            }
        }
        self.apply(m, env, queued)
    }

    /// A callout the system holds, at the instruction at `ea` (fetched from `real`), `reason` the
    /// processor's.  Returns what the observers asked, and whether one of them wants the next
    /// instruction too.
    pub fn on_callout(&mut self, m: &mut Machine, env: &Environment, ea: Ea, real: Real, reason: &str) -> (Vec<Effect>, bool) {
        // an observer's records carry the addresses as numbers
        let (ea, real) = (ea.0, real.0);
        let step = m.instructions_retired();
        let why = reason_of(reason);
        // which of this instruction's armed addresses the processor's own tests reached
        let real_counted = matches!(why, "hot_real" | "hot_ea");
        let ea_counted = why == "hot_ea";
        let mut msgs = Vec::new();
        let mut in_site: Vec<ArmId> = Vec::new();
        let mut following = Vec::new();
        let mut ids: Vec<ArmId> = Vec::new();
        for addr in [Addr::Real(real), Addr::Ea(ea)] {
            if let Some((v, _)) = self.by_addr.get(&addr) {
                for id in v {
                    if !ids.contains(id) {
                        ids.push(*id);
                    }
                }
            }
        }
        ids.sort();
        for id in ids {
            let Some(arm) = self.arms.get_mut(&id) else { continue };
            if !arm.live {
                continue;
            }
            let Kind::Execute(x) = &mut arm.kind else { continue };
            let by_real = x.addrs.get(&Addr::Real(real)).map(|(k, _)| *k);
            let by_ea = x.addrs.get(&Addr::Ea(ea)).map(|(k, _)| *k);
            if by_real.is_some() && !real_counted {
                arm.extra += 1;
            }
            if by_ea.is_some() && !ea_counted {
                arm.extra += 1;
            }
            let Some(key) = by_ea.or(by_real) else { continue };
            in_site.push(id);
            let n = x.per_site.entry(key).or_insert(0);
            if let Budget::Calls(c) = x.budget {
                if *n >= c {
                    continue;
                }
            }
            *n += 1;
            if x.follow {
                following.push(id);
            }
            msgs.push((arm.owner, id, Message::Hit(Hit { arm: id, step, ea, real, reason: why, delivery: *n, leaving: false })));
        }
        for id in std::mem::take(&mut self.following) {
            if in_site.contains(&id) {
                continue;
            }
            if let Some(arm) = self.arms.get(&id).filter(|a| a.live) {
                msgs.push((arm.owner, id, Message::Hit(Hit { arm: id, step, ea, real, reason: why, delivery: 0, leaving: true })));
            }
        }
        self.following = following;
        for id in &self.samplers {
            if let Some(arm) = self.arms.get(id).filter(|a| a.live) {
                msgs.push((arm.owner, *id, Message::Hit(Hit { arm: *id, step, ea, real, reason: why, delivery: 0, leaving: false })));
            }
        }
        if !self.streams.is_empty() {
            self.stream_messages(m, &mut msgs, step, ea, real, None);
        }
        let fx = self.deliver(m, env, msgs);
        (fx, !self.following.is_empty())
    }

    /// The instruction at `ea` (`real`) for every stream that is on and wants it; `only` limits
    /// it to these arms.
    fn stream_messages(&self, m: &Machine, msgs: &mut Vec<(usize, ArmId, Message)>, step: u64, ea: u64, real: u64, only: Option<&[ArmId]>) {
        let r1 = m.read(Register::Gpr(1));
        for id in &self.streams {
            if only.is_some_and(|o| !o.contains(id)) {
                continue;
            }
            let Some(Arm { kind: Kind::Stream(s, true), live: true, owner, .. }) = self.arms.get(id) else { continue };
            let wanted = step >= s.from
                && step <= s.to
                && match s.stream {
                    Stream::All => true,
                    Stream::StackSegment(g) => r1 & 0xFFFF_FFFF_FF00_0000 == g & 0xFFFF_FFFF_FF00_0000,
                };
            if wanted {
                let word = m.word_at(real).unwrap_or(0);
                msgs.push((*owner, *id, Message::Insn(Insn { arm: *id, step, ea, real, word, r1 })));
            }
        }
    }

    /// The service tick at the instruction at `ea` (fetched from `real`): the sampled arms.
    pub fn on_service_tick(&mut self, m: &mut Machine, env: &Environment, ea: Ea, real: Real) -> Vec<Effect> {
        let (ea, real) = (ea.0, real.0);
        if self.samplers.is_empty() {
            return Vec::new();
        }
        let step = m.instructions_retired();
        let msgs = self
            .samplers
            .iter()
            .filter_map(|id| self.arms.get(id).filter(|a| a.live).map(|a| (a.owner, *id)))
            .map(|(owner, id)| (owner, id, Message::Hit(Hit { arm: id, step, ea, real, reason: "service", delivery: 0, leaving: false })))
            .collect();
        self.deliver(m, env, msgs)
    }

    /// The registered deadline came due, at the instruction at `ea` (`real`) about to execute
    /// unless `redirected`: every deadline arm due is called, the streams' windows opened or
    /// closed, and the next deadline declared to the machine.
    pub fn on_deadline(&mut self, m: &mut Machine, env: &Environment, ea: Ea, real: Real, redirected: bool) -> Vec<Effect> {
        let (ea, real) = (ea.0, real.0);
        let step = m.instructions_retired();
        let mut msgs = Vec::new();
        let mut once = Vec::new();
        for id in &self.deadlines {
            let Some(arm) = self.arms.get_mut(id) else { continue };
            let owner = arm.owner;
            let live = arm.live;
            if let Kind::Deadline { next, period } = &mut arm.kind {
                if !live || *next > step {
                    continue;
                }
                msgs.push((owner, *id, Message::Deadline(*id, *next)));
                match period {
                    Some(p) => {
                        while *next <= step {
                            *next += *p;
                        }
                    }
                    None => once.push(*id),
                }
            }
        }
        let opened = self.streams_due(m, Some(step));
        if !opened.is_empty() && !redirected {
            // the instruction the deadline stopped before is the window's first
            self.stream_messages(m, &mut msgs, step, ea, real, Some(&opened));
        }
        let fx = self.deliver(m, env, msgs);
        for id in once {
            self.retire(m, id);
        }
        m.set_deadline(self.next_due());
        fx
    }

    /// A lap ended: the external interrupts it delivered and the data watch's accesses.
    pub fn after_lap(&mut self, m: &mut Machine, env: &Environment, rows: &[DeliveryRow]) -> Vec<Effect> {
        let mut msgs = Vec::new();
        for row in rows {
            for id in &self.interrupts {
                if let Some(arm) = self.arms.get(id).filter(|a| a.live) {
                    let d = Delivery { step: row.step, pc: row.pc, xisr: row.xisr, msr: row.msr, why: row.why.clone() };
                    msgs.push((arm.owner, *id, Message::Delivery(d)));
                }
            }
        }
        if !self.watches.is_empty() {
            let (events, lost) = m.watch_take();
            for (i, n) in lost.into_iter().enumerate() {
                if let Some(arm) = self.watch_index.get(i).and_then(|id| self.arms.get_mut(id)) {
                    arm.lost += n;
                }
            }
            let mut taken: HashMap<ArmId, u64> = HashMap::new();
            for e in events {
                let store = e.kind == 1;
                // every live arm the access lands in, not only the first range the processor
                // charged it to
                for id in &self.watches {
                    let Some(arm) = self.arms.get_mut(id) else { continue };
                    let Kind::Watch(w) = &arm.kind else { continue };
                    let kind_ok = match w.accesses {
                        Accesses::Loads => !store,
                        Accesses::Stores => store,
                        Accesses::Both => true,
                    };
                    let a = if w.key == Key::Real { e.real } else { e.ea };
                    let inside = a < w.lo.wrapping_add(w.len) && a.wrapping_add(e.size as u64) > w.lo;
                    if !arm.live || !kind_ok || !inside || e.step < w.from || e.step > w.to {
                        continue;
                    }
                    let n = taken.entry(*id).or_insert(0);
                    if arm.delivered + *n >= w.cap as u64 {
                        arm.dropped += 1;
                        continue;
                    }
                    *n += 1;
                    let access = Access {
                        arm: *id,
                        step: e.step,
                        pc: e.pc,
                        pc_real: e.pc_real,
                        store,
                        ea: e.ea,
                        real: e.real,
                        size: e.size,
                        old: e.old,
                        new: e.new,
                    };
                    msgs.push((arm.owner, *id, Message::Access(access)));
                }
            }
        }
        self.deliver(m, env, msgs)
    }

    /// The data watch's accesses so far, at a service tick: the processor's log is bounded per
    /// drain, and a lap may be long.
    pub fn drain_watches(&mut self, m: &mut Machine, env: &Environment) -> Vec<Effect> {
        if self.watches.is_empty() {
            return Vec::new();
        }
        self.after_lap(m, env, &[])
    }

    /// A machine event is about to be written: the first observer's annotated copy, with its name.
    pub fn annotate(&mut self, step: Step, kind: &str, text: &str) -> Option<(String, String)> {
        for s in &mut self.slots {
            if let Some(copy) = s.obs.annotate(step.0, kind, text) {
                return Some((s.name.clone(), copy));
            }
        }
        None
    }

    /// The stop, before the end-of-run report: every observer's `at_stop` (the system calls it
    /// only when the run did not end at its cap), the data watch drained first.
    pub fn at_stop(&mut self, m: &mut Machine, env: &Environment, stop: &Stop<'_>) -> Vec<Effect> {
        self.stop_phase(m, env, stop, false)
    }

    /// The end of every run: every observer's report, the data watch drained first.
    pub fn report(&mut self, m: &mut Machine, env: &Environment, stop: &Stop<'_>) -> Vec<Effect> {
        self.stop_phase(m, env, stop, true)
    }

    fn stop_phase(&mut self, m: &mut Machine, env: &Environment, stop: &Stop<'_>, report: bool) -> Vec<Effect> {
        let mut fx = self.drain_watches(m, env);
        let mut queued = Vec::new();
        {
            let Observers { slots, namers, arms, requests, serviced, .. } = self;
            let probe = Probe::new(m, env.symbols.as_ref(), &env.placement.objects, namers);
            let view = View { m, arms, serviced };
            for (i, s) in slots.iter_mut().enumerate() {
                {
                    let mut cx = Ctx::new(probe, requests, &view);
                    if report {
                        s.obs.report(&mut cx, stop);
                    } else {
                        s.obs.at_stop(&mut cx, stop);
                    }
                }
                if !requests.is_empty() {
                    queued.push((i, requests.take()));
                }
            }
        }
        fx.extend(self.apply(m, env, queued));
        fx
    }

    // ---- what is said about them --------------------------------------------------------------

    /// The banner's lines: one per observer and per arm.
    pub fn banner_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (i, s) in self.slots.iter().enumerate() {
            let arms: Vec<(&ArmId, &Arm)> = self.arms.iter().filter(|(_, a)| a.owner == i).collect();
            if arms.is_empty() {
                out.push(format!("observer: {} -- nothing armed", s.name));
            }
            for (id, a) in arms {
                let what = match &a.kind {
                    Kind::Execute(x) => format!(
                        "{} site(s) at {} address(es), {}{}{}",
                        a.sites,
                        x.addrs.len(),
                        match x.budget {
                            Budget::Every => "every execution".to_string(),
                            Budget::Calls(n) => format!("{n} call(s) per site"),
                        },
                        if x.follow { ", followed" } else { "" },
                        if x.control { ", the control" } else { "" }
                    ),
                    Kind::Stream(st, _) => format!("{:?} over steps [{}, {}]", st.stream, st.from, st.to),
                    Kind::Watch(w) => format!("{:?} [{:#x}, {:#x}) keyed on {:?}, steps [{}, {}], cap {}", w.accesses, w.lo, w.lo.wrapping_add(w.len), w.key, w.from, w.to, w.cap),
                    Kind::Deadline { next, period } => match period {
                        Some(p) => format!("every {p} steps from {next}"),
                        None => format!("at step {next}"),
                    },
                    Kind::Sample => "every held callout and service tick".to_string(),
                    Kind::Interrupts => "every external interrupt delivered".to_string(),
                };
                let unresolved = if a.unresolved.is_empty() {
                    String::new()
                } else {
                    format!("; {} UNRESOLVED: {}", a.unresolved.len(), a.unresolved.join(", "))
                };
                out.push(format!("observer: {} {id} {} {}: {what}{unresolved}", s.name, a.kind.name(), a.label));
            }
        }
        out
    }

    /// The end of the run: every arm's coverage, one line each.  A silent arm of an observer
    /// whose CONTROL never fired is void.
    pub fn coverage_lines(&self, m: &Machine) -> Vec<String> {
        let mut out = Vec::new();
        for (i, s) in self.slots.iter().enumerate() {
            let arms: Vec<(&ArmId, &Arm)> = self.arms.iter().filter(|(_, a)| a.owner == i).collect();
            let void = arms.iter().any(|(_, a)| matches!(&a.kind, Kind::Execute(x) if x.control) && a.delivered == 0);
            for (id, a) in arms {
                let c = coverage_of(m, a);
                let mut line = format!(
                    "-- OBSERVER {} {} {} {}: {} site(s), executed {}, delivered {}, silent {}",
                    s.name,
                    id,
                    a.kind.name(),
                    a.label,
                    c.sites,
                    c.executed,
                    c.delivered,
                    c.silent
                );
                if matches!(&a.kind, Kind::Execute(x) if x.follow) {
                    line.push_str(&format!(", left {}", a.leaves));
                }
                if matches!(a.kind, Kind::Watch(_)) {
                    line.push_str(&format!(", dropped {} past its cap", a.dropped));
                    if a.lost != 0 {
                        line.push_str(&format!(" and {} lost by the processor's log", a.lost));
                    }
                }
                if !c.unresolved.is_empty() {
                    line.push_str(&format!("; {} UNRESOLVED: {}", c.unresolved.len(), c.unresolved.join(", ")));
                }
                if !c.armed {
                    line.push_str("; retired");
                }
                if void && c.delivered == 0 && !matches!(&a.kind, Kind::Execute(x) if x.control) {
                    line.push_str("; VOID -- the observer's control never fired");
                }
                out.push(line);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;
