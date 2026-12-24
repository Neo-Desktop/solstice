//! The debugger's stop-on-access data watchpoints and the mapping diagnostics: its commands, its
//! state, and its hooks in the run.
//!
//! **Watchpoints** are ranges on the processor's data watch, the debugger's own beside the
//! observers' ((`solstice_cpu_ppcas::probes::DebugRange`)): a load or a store of the kind watched,
//! keyed on the effective or the real address, makes the processor return right after the
//! instruction (its mailbox stop, which ends the lap only -- not the run's stop); the lap ends
//! there and the pause is taken.  A watchpoint therefore stops AFTER the accessing
//! instruction, as hardware watchpoints do: the stop record's PC is the next instruction, and
//! its `watchpoint` names the accessing one (its PC, its fetched frame, its word and text), the
//! access (effective and real address, width, the bytes before and after a store), the code
//! and object at the PC, the return addresses up the back chain and the registers the address
//! was formed from.  With no watchpoint the load and store paths make the one test they made
//! before.
//!
//! **Mapping diagnostics** (`mapping.rs`): a translation's detail (the map, the page-table
//! entry, what a load, a store and a fetch would be answered now, the translation cache's
//! copy), the object at an address, the mappings of an effective range or the effective pages
//! mapping a real range (a search of the page table), the mapping history of selected ranges
//! (sampled at the service tick when the translation generation moved, and at least every
//! 65536 steps), the translation cache's statistics.  **Provenance**: the last writers -- guest stores and host writes (DMA)
//! -- of tracked real ranges.  **The mapping trace**: for selected ranges only, the events
//! `MAP`, `FETCH`, `EXEC`, `LOAD`, `STORE`, `ICBI`, `HOST` as trace lines (`DEBUG| TRACE ...`)
//! and records; off, it arms nothing.

mod mapping;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use solstice_machine_ppcas::cpu::probes::{access, DebugRange, EaEvent, OnHit};
use solstice_formats::json::{Object, Value};
use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_machine_ppcas::PowerPcMachine;

use crate::debug::controller::{condition_holds, Sites};
use crate::debug::native::args;
use crate::debug::{hex, Condition, Cx, DebugController, DebugError, PauseReason, Reply, SiteAddr, WatchpointHit};
use crate::system::System;

pub use mapping::reverse_mappings;

/// What a watchpoint stops on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchAccess {
    /// Loads (GDB's `rwatch`, `Z3`).
    Read,
    /// Stores (GDB's `watch`, `Z2`).
    Write,
    /// Either (GDB's `awatch`, `Z4`).
    Access,
}

impl WatchAccess {
    pub fn name(self) -> &'static str {
        match self {
            WatchAccess::Read => "read",
            WatchAccess::Write => "write",
            WatchAccess::Access => "access",
        }
    }

    pub fn parse(s: &str) -> Option<WatchAccess> {
        Some(match s {
            "read" | "r" | "rwatch" => WatchAccess::Read,
            "write" | "w" | "watch" => WatchAccess::Write,
            "access" | "a" | "rw" | "awatch" => WatchAccess::Access,
            _ => return None,
        })
    }

    /// The processor's kind filter.
    fn kind(self) -> Option<u8> {
        match self {
            WatchAccess::Read => Some(access::LOAD),
            WatchAccess::Write => Some(access::STORE),
            WatchAccess::Access => None,
        }
    }
}

/// A watchpoint as a client asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchSpec {
    /// `[addr, addr + len)`, effective or (`real`) real.
    pub addr: u64,
    pub len: u64,
    pub real: bool,
    pub access: WatchAccess,
    /// Evaluated after the access (the registers as the instruction left them): the hit
    /// pauses only when it holds.
    pub condition: Option<Condition>,
}

/// A watchpoint as the family holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchInfo {
    pub id: u32,
    pub spec: WatchSpec,
    /// Accesses that landed in it.
    pub hits: u64,
    /// The pauses it caused.
    pub stops: u64,
}

impl WatchInfo {
    pub fn to_json(&self) -> Object {
        Object::new()
            .with("id", u64::from(self.id))
            .with(if self.spec.real { "real" } else { "ea" }, hex(self.spec.addr))
            .with("len", self.spec.len)
            .with("access", self.spec.access.name())
            .with("conditional", self.spec.condition.is_some())
            .with("hits", self.hits)
            .with("stops", self.stops)
            .with("after", "a watchpoint pauses after the accessing instruction has executed")
    }
}

/// The mapping trace's event kinds (a set of bits).
pub mod trace_kind {
    pub const MAP: u32 = 1;
    pub const FETCH: u32 = 2;
    pub const EXEC: u32 = 4;
    pub const LOAD: u32 = 8;
    pub const STORE: u32 = 16;
    pub const ICBI: u32 = 32;
    pub const HOST: u32 = 64;
    pub const ALL: u32 = 127;
    pub const NAMES: [(&str, u32); 7] =
        [("map", MAP), ("fetch", FETCH), ("exec", EXEC), ("load", LOAD), ("store", STORE), ("icbi", ICBI), ("host", HOST)];

    /// `map,store,...` (or `all`) as bits.
    pub fn parse(text: &str) -> Result<u32, String> {
        let mut bits = 0;
        for w in text.split(|c: char| c == ',' || c.is_whitespace()).filter(|w| !w.is_empty()) {
            bits |= match w {
                "all" => ALL,
                w => NAMES.iter().find(|(n, _)| *n == w).map(|(_, b)| *b).ok_or_else(|| format!("{w:?}: not a trace kind (map fetch exec load store icbi host all)"))?,
            };
        }
        Ok(bits)
    }

    pub fn names(bits: u32) -> Vec<&'static str> {
        NAMES.iter().filter(|(_, b)| bits & b != 0).map(|(n, _)| *n).collect()
    }
}

/// A range the trace or the mapping history selects: effective, or real.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Range {
    pub addr: u64,
    pub len: u64,
    pub real: bool,
}

impl Range {
    fn to_json(&self) -> Object {
        Object::new().with(if self.real { "real" } else { "ea" }, hex(self.addr)).with("len", self.len)
    }
}

/// The family's commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// A stop-on-access watchpoint.
    Add(WatchSpec),
    Remove(u32),
    List,
    /// An effective address's translation in detail: now and forced, the page-table entry, the
    /// answers per access, the cached copy, the object.
    Translate { ea: u64 },
    /// The object and the code at an address.
    ObjectAt { addr: u64, real: bool },
    /// An effective range's mappings page by page, or (`real`) the effective pages the page
    /// table maps into a real range.
    Mappings { addr: u64, len: u64, real: bool },
    /// Keep the mapping history of a range (`object`: the placed object's real range).
    HistorySelect { range: Option<Range>, object: Option<String> },
    HistoryUnselect(u32),
    /// The mapping history: every change recorded, or those touching `addr`.
    History { addr: Option<u64> },
    /// Record the writers of a real range (guest stores and host writes).
    ProvenanceTrack { real: u64, len: u64 },
    ProvenanceUntrack(u32),
    /// The last writer of each doubleword of a real range, and the recent writes there.
    Provenance { real: u64, len: u64 },
    /// The translation cache's statistics.
    CacheStats,
    /// Trace the selected events of the selected ranges.
    TraceStart { ranges: Vec<Range>, kinds: u32 },
    TraceStop,
    /// The trace's state and its events (taken from the buffer when `take`).
    TraceStatus { take: bool },
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::Add(_) => "watch.add",
            Command::Remove(_) => "watch.remove",
            Command::List => "watch.list",
            Command::Translate { .. } => "translate.detail",
            Command::ObjectAt { .. } => "object-at",
            Command::Mappings { .. } => "mappings",
            Command::HistorySelect { .. } => "mapping-history.select",
            Command::HistoryUnselect(_) => "mapping-history.unselect",
            Command::History { .. } => "mapping-history",
            Command::ProvenanceTrack { .. } => "provenance.track",
            Command::ProvenanceUntrack(_) => "provenance.untrack",
            Command::Provenance { .. } => "provenance",
            Command::CacheStats => "translation-cache",
            Command::TraceStart { .. } => "trace.start",
            Command::TraceStop => "trace.stop",
            Command::TraceStatus { .. } => "trace.status",
        }
    }

    /// Whether the command is answered while the machine runs: arming and the family's own
    /// records are; reading the machine's translation state needs the pause.
    pub fn answered_running(&self) -> bool {
        !matches!(self, Command::Translate { .. } | Command::ObjectAt { .. } | Command::Mappings { .. } | Command::CacheStats)
    }

    /// The command a native request names (`op` and its arguments), `None` when `op` is not
    /// the family's.  Numbers are JSON integers or hex strings; a range's length is `length`
    /// (or `len`).  `trace.*` is the selective mapping trace (also `mapping-trace.*`).
    pub fn from_op(op: &str, a: &Object) -> Option<Result<Command, DebugError>> {
        const OPS: [&str; 19] = [
            "watch.add", "watch.remove", "watch.list", "translate.detail", "object-at", "mappings", "mapping-history.select",
            "mapping-history.unselect", "mapping-history", "provenance.track", "provenance.untrack", "provenance", "translation-cache",
            "trace.start", "trace.stop", "trace.status", "mapping-trace.start", "mapping-trace.stop", "mapping-trace.status",
        ];
        if !OPS.contains(&op) {
            return None;
        }
        let len = |d: u64| -> Result<u64, DebugError> { Ok(args::opt_u64(a, "length")?.or(args::opt_u64(a, "len")?).unwrap_or(d)) };
        Some((|| -> Result<Command, DebugError> {
            Ok(match op.strip_prefix("mapping-").filter(|o| o.starts_with("trace.")).unwrap_or(op) {
                "watch.add" => {
                    let (addr, real) = ea_or_real(a)?;
                    let access = match args::opt_str(a, "access")? {
                        None => WatchAccess::Write,
                        Some(s) => WatchAccess::parse(s).ok_or_else(|| bad(format!("access: {s:?} is read, write or access")))?,
                    };
                    let condition = args::opt_str(a, "condition")?.map(|c| super::conditions::parse_condition(c).map_err(bad)).transpose()?;
                    Command::Add(WatchSpec { addr, len: len(8)?, real, access, condition })
                }
                // the id's field is the op's own ("watchpoint"), not "id": the native server
                // strips "id" (the request envelope's) from a request's arguments.
                "watch.remove" => Command::Remove(args::u64_of(a, "watchpoint")? as u32),
                "watch.list" => Command::List,
                "translate.detail" => Command::Translate { ea: args::u64_of(a, "ea")? },
                "object-at" => {
                    let (addr, real) = ea_or_real(a)?;
                    Command::ObjectAt { addr, real }
                }
                "mappings" => {
                    let (addr, real) = ea_or_real(a)?;
                    Command::Mappings { addr, len: len(0x1000)?, real }
                }
                "mapping-history.select" => match args::opt_str(a, "object")? {
                    Some(o) => Command::HistorySelect { range: None, object: Some(o.to_string()) },
                    None => {
                        let (addr, real) = ea_or_real(a)?;
                        Command::HistorySelect { range: Some(Range { addr, len: len(0x1000)?, real }), object: None }
                    }
                },
                "mapping-history.unselect" => Command::HistoryUnselect(args::u64_of(a, "selection")? as u32),
                "mapping-history" => Command::History { addr: args::opt_u64(a, "ea")?.or(args::opt_u64(a, "real")?) },
                "provenance.track" => Command::ProvenanceTrack { real: real_of(a)?, len: len(8)? },
                "provenance.untrack" => Command::ProvenanceUntrack(args::u64_of(a, "track")? as u32),
                "provenance" => Command::Provenance { real: real_of(a)?, len: len(8)? },
                "translation-cache" => Command::CacheStats,
                "trace.start" => {
                    let kinds = match args::opt_str(a, "kinds")? {
                        Some(k) => trace_kind::parse(k).map_err(bad)?,
                        None => trace_kind::ALL,
                    };
                    let (addr, real) = ea_or_real(a)?;
                    Command::TraceStart { ranges: vec![Range { addr, len: len(0x1000)?, real }], kinds }
                }
                "trace.stop" => Command::TraceStop,
                _ => Command::TraceStatus { take: args::flag(a, "take")? },
            })
        })())
    }
}

fn bad(why: String) -> DebugError {
    DebugError::new("bad-request", why)
}

/// A real address: `real` (or `ea`, as the CLI's positional address is sent).
fn real_of(a: &Object) -> Result<u64, DebugError> {
    args::opt_u64(a, "real")?.or(args::opt_u64(a, "ea")?).ok_or_else(|| bad("real: required".to_string()))
}

/// `ea` or `real`, exactly one.
fn ea_or_real(a: &Object) -> Result<(u64, bool), DebugError> {
    match (args::opt_u64(a, "ea")?, args::opt_u64(a, "real")?) {
        (Some(ea), None) => Ok((ea, false)),
        (None, Some(r)) => Ok((r, true)),
        _ => Err(bad("one of ea or real".to_string())),
    }
}

/// The most bytes one watchpoint, trace range or tracked range covers.
pub const RANGE_MAX: u64 = 1 << 20;
/// The most instruction sites an execution trace holds per range.
pub const EXEC_SITES_MAX: u64 = 4096;
/// The most trace events kept for `trace.status`; the trace log has every one.
pub const TRACE_KEEP: usize = 4096;
/// The most writes kept per tracked range.
pub const PROVENANCE_KEEP: usize = 1024;
/// The most mapping changes kept.
pub const HISTORY_KEEP: usize = 4096;

/// One write recorded on a tracked range: a guest store (its PC and frame) or a host write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    pub step: u64,
    /// `store` or `host`.
    pub by: &'static str,
    pub pc: u64,
    pub pc_real: u64,
    pub ea: u64,
    pub real: u64,
    pub size: u32,
    /// A store's bytes before and after; a host write's tag source in `old`.
    pub old: u64,
    pub new: u64,
    /// The code at the PC, named.
    pub name: Option<String>,
}

impl Write {
    fn to_json(&self) -> Object {
        let o = Object::new().with("step", self.step).with("by", self.by).with("real", hex(self.real)).with("size", u64::from(self.size));
        if self.by == "store" {
            o.with("pc", hex(self.pc))
                .with("pc_real", hex(self.pc_real))
                .with("ea", hex(self.ea))
                .with("old", hex(self.old))
                .with("new", hex(self.new))
                .with("code", self.name.clone())
        } else {
            o.with("source", host_source(self.old as u8))
        }
    }
}

/// A host write's tag source, named (`solstice_processor::loss`).
fn host_source(s: u8) -> &'static str {
    match s {
        3 => "dma",
        4 => "object placer",
        _ => "host",
    }
}

/// A tracked real range and its writers.
#[derive(Clone, Debug, Default)]
pub struct Tracked {
    pub real: u64,
    pub len: u64,
    pub writes: VecDeque<Write>,
    pub dropped: u64,
}

/// A mapping change seen by the sampler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapChange {
    /// The selection that saw it.
    pub selection: u32,
    /// Seen at `step`; the previous sample was at `since` (the change is in between).
    pub step: u64,
    pub since: u64,
    pub ea: u64,
    pub from: Option<u64>,
    pub to: Option<u64>,
}

impl MapChange {
    fn to_json(&self) -> Object {
        Object::new()
            .with("selection", u64::from(self.selection))
            .with("step", self.step)
            .with("since", self.since)
            .with("ea", hex(self.ea))
            .with("from", self.from.map(hex))
            .with("to", self.to.map(hex))
    }
}

/// A mapping-history selection: its range and the mappings last seen.
#[derive(Clone, Debug)]
pub struct Selection {
    pub range: Range,
    /// The object it was selected by, if any.
    pub object: Option<String>,
    /// page EA -> real page, as last sampled.
    pub seen: BTreeMap<u64, Option<u64>>,
    pub sampled: Option<u64>,
}

/// One event of the mapping trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceEvent {
    pub step: u64,
    pub kind: &'static str,
    pub text: String,
}

/// The mapping trace: its ranges, its kinds, the execution sites it holds.
#[derive(Clone, Debug, Default)]
pub struct Trace {
    pub ranges: Vec<Range>,
    pub kinds: u32,
    /// The processor ranges armed for it (their ids).
    pub cpu_ranges: Vec<u32>,
    /// The mapping-history selections it made for its `MAP` events.
    pub selections: Vec<u32>,
    /// The effective instruction addresses held for `EXEC`/`FETCH`.
    pub sites: BTreeSet<u64>,
    pub events: VecDeque<TraceEvent>,
    pub count: u64,
    pub dropped: u64,
}

/// An execution-trace arrival, named when the system is at hand.
#[derive(Clone, Copy, Debug)]
struct Arrival {
    step: u64,
    ea: u64,
    real: u64,
}

/// The family's state, in the controller.
#[derive(Default)]
pub struct WatchState {
    next: u32,
    pub(crate) watches: BTreeMap<u32, WatchInfo>,
    pub(crate) tracked: BTreeMap<u32, Tracked>,
    pub(crate) selections: BTreeMap<u32, Selection>,
    pub(crate) history: VecDeque<MapChange>,
    pub(crate) history_dropped: u64,
    /// The translation generation, the table's base and the step of the last sample.
    sampled: Option<(u32, u64, u64)>,
    pub(crate) trace: Option<Trace>,
    arrivals: Vec<Arrival>,
    /// Debugger events the processor's log dropped (its cap).
    pub(crate) lost: u64,
}

impl WatchState {
    fn id(&mut self) -> u32 {
        self.next += 1;
        self.next
    }

    /// Whether any processor range is the family's (else the run's hooks return at once).
    fn ranges(&self) -> bool {
        !self.watches.is_empty() || !self.tracked.is_empty() || self.trace.as_ref().is_some_and(|t| !t.cpu_ranges.is_empty())
    }

    /// Every processor range the family wants armed.
    fn cpu_ranges(&self) -> Vec<DebugRange> {
        let mut out = Vec::new();
        for w in self.watches.values() {
            let s = &w.spec;
            out.push(DebugRange { id: w.id, lo: s.addr, hi: s.addr + s.len, on_real: s.real, kind: s.access.kind(), icbi: false, on_hit: OnHit::Stop });
        }
        for (id, t) in &self.tracked {
            out.push(DebugRange { id: *id, lo: t.real, hi: t.real + t.len, on_real: true, kind: Some(access::STORE), icbi: false, on_hit: OnHit::Record { host: true } });
        }
        if let Some(t) = &self.trace {
            for (id, r) in t.cpu_ranges.iter().zip(&t.ranges) {
                let kind = match (t.kinds & trace_kind::LOAD != 0, t.kinds & trace_kind::STORE != 0) {
                    (true, false) => Some(access::LOAD),
                    (false, true) => Some(access::STORE),
                    // icbi/host only: a filter that no load or store matches is not expressible,
                    // so both are recorded and the unwanted dropped at the take
                    _ => None,
                };
                out.push(DebugRange {
                    id: *id,
                    lo: r.addr,
                    hi: r.addr + r.len,
                    on_real: r.real,
                    kind,
                    icbi: t.kinds & trace_kind::ICBI != 0,
                    on_hit: OnHit::Record { host: t.kinds & trace_kind::HOST != 0 },
                });
            }
        }
        out
    }
}

/// Arm the family's ranges and sites again in the machine `sites` reaches: an IPL's new
/// machine, a state loaded (the processor's debugger ranges are not in a state), the sites
/// retired around a save and armed again.
pub(crate) fn rearm(dbg: &mut DebugController, sites: &mut Sites<'_>) {
    sync(dbg, sites.m.as_deref_mut());
    dbg.watch.sampled = None;
    let held: Vec<u64> = dbg.watch.trace.as_ref().map_or_else(Vec::new, |t| t.sites.iter().copied().collect());
    for ea in held {
        dbg.breakpoints.hold(SiteAddr::Effective(ea), sites);
    }
}

/// The controlling client let go: its watchpoints removed (a pause with no client to answer it
/// would hold the run).  Tracked ranges, selections and the trace stay: they never pause.
/// Returns how many watchpoints went.
pub(crate) fn detached(dbg: &mut DebugController, m: Option<&mut Machine>) -> usize {
    let n = dbg.watch.watches.len();
    dbg.watch.watches.clear();
    sync(dbg, m);
    n
}

/// The family's processor ranges as they stand now, in `m`.
fn sync(dbg: &mut DebugController, m: Option<&mut Machine>) {
    if let Some(m) = m {
        let w = &mut m.processor_mut().probes.ea;
        w.debug_clear();
        for r in dbg.watch.cpu_ranges() {
            w.debug_add(r);
        }
    }
}

/// At every callout the system holds, before the breakpoints: an execution-trace site's
/// arrival is kept (named and logged once the system is at hand).  Watchpoints do not pause
/// here: their accesses end the processor's run after the instruction ([`after_run`]).
#[inline]
pub(crate) fn on_callout(dbg: &mut DebugController, ea: u64, real: u64, step: u64) -> bool {
    if let Some(t) = &dbg.watch.trace {
        if t.kinds & (trace_kind::EXEC | trace_kind::FETCH) != 0 && t.sites.contains(&ea) && dbg.watch.arrivals.len() < TRACE_KEEP {
            dbg.watch.arrivals.push(Arrival { step, ea, real });
        }
    }
    false
}

/// At the service tick: the recorded accesses taken, the selections' mappings sampled when the
/// translation generation moved (and at least every 65536 steps).
pub(crate) fn on_service(dbg: &mut DebugController, m: &mut Machine, sys: &mut System) {
    if dbg.watch.ranges() || !dbg.watch.arrivals.is_empty() {
        take(dbg, m, sys);
    }
    if !dbg.watch.selections.is_empty() {
        mapping::sample(dbg, m, sys, false);
    }
}

/// After the processor ran: its accesses on the family's ranges taken.  A watchpoint's access
/// (its condition holding) asks for the pause -- the processor returned right after the
/// accessing instruction.
pub(crate) fn after_run(dbg: &mut DebugController, m: &mut Machine, sys: &mut System) {
    if dbg.watch.ranges() || !dbg.watch.arrivals.is_empty() {
        take(dbg, m, sys);
    }
}

/// Take the processor's debugger events and the execution arrivals: watchpoint hits counted
/// (the first that pauses builds the hit), writes recorded on tracked ranges, trace events
/// logged.
fn take(dbg: &mut DebugController, m: &mut Machine, sys: &mut System) {
    let (events, dropped) = m.processor_mut().probes.ea.debug_take();
    dbg.watch.lost += dropped;
    let mut stop: Option<(EaEvent, u32)> = None;
    // the trace's events in step order, an instruction's fetch before its accesses
    let mut lines: Vec<(u64, u8, &'static str, String)> = Vec::new();
    for e in &events {
        if let Some(w) = dbg.watch.watches.get_mut(&e.watch) {
            w.hits += 1;
            match &mut stop {
                Some((first, n)) if first.watch == e.watch && first.step == e.step => *n += 1,
                Some(_) => {}
                None => {
                    let holds = w.spec.condition.as_ref().map_or(true, |c| condition_holds(c, m, w.hits));
                    if holds && dbg.pending.is_none() {
                        w.stops += 1;
                        stop = Some((*e, 1));
                    }
                }
            }
            continue;
        }
        if let Some(t) = dbg.watch.tracked.get_mut(&e.watch) {
            let host = e.kind == access::HOST;
            let name = (!host).then(|| sys.environment.name_code(e.pc));
            if t.writes.len() == PROVENANCE_KEEP {
                t.writes.pop_front();
                t.dropped += 1;
            }
            t.writes.push_back(Write {
                step: e.step,
                by: if host { "host" } else { "store" },
                pc: e.pc,
                pc_real: e.pc_real,
                ea: e.ea,
                real: e.real,
                size: e.size,
                old: e.old,
                new: e.new,
                name,
            });
            continue;
        }
        let kinds = dbg.watch.trace.as_ref().filter(|t| t.cpu_ranges.contains(&e.watch)).map_or(0, |t| t.kinds);
        let want = match e.kind {
            access::LOAD => trace_kind::LOAD,
            access::STORE => trace_kind::STORE,
            access::ICBI => trace_kind::ICBI,
            _ => trace_kind::HOST,
        };
        if kinds & want != 0 {
            let (kind, text) = trace_access(e, sys);
            lines.push((e.step, 1, kind, text));
        }
    }
    if !dbg.watch.arrivals.is_empty() {
        let arrivals = std::mem::take(&mut dbg.watch.arrivals);
        let kinds = dbg.watch.trace.as_ref().map_or(0, |t| t.kinds);
        for a in arrivals {
            let name = sys.environment.name_code(a.ea);
            if kinds & trace_kind::FETCH != 0 {
                lines.push((a.step, 0, "FETCH", format!("{name} ({:#x}) from real {:08x}", a.ea, a.real)));
            }
            if kinds & trace_kind::EXEC != 0 {
                let word = m.read_real(a.real, 4).ok().map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
                let text = word.and_then(|w| disassemble(w, a.ea)).unwrap_or_default();
                lines.push((a.step, 0, "EXEC", format!("{name} ({:#x}): {text}", a.ea)));
            }
        }
    }
    lines.sort_by_key(|(step, order, ..)| (*step, *order));
    for (step, _, kind, text) in lines {
        trace_event(dbg, sys, step, kind, text);
    }
    if let Some((e, n)) = stop {
        let w = &dbg.watch.watches[&e.watch];
        let hit = hit_of(&e, w, n, m, sys);
        dbg.request_pause(PauseReason::Watchpoint(Box::new(hit)));
    }
}

/// A recorded access as a trace event.
fn trace_access(e: &EaEvent, sys: &System) -> (&'static str, String) {
    let target = mapping::name_data(sys, e.ea, Some(e.real));
    match e.kind {
        access::LOAD => ("LOAD", format!("{} -> {target} real {:08x} = {:x}", sys.environment.name_code(e.pc), e.real, e.new)),
        access::STORE => ("STORE", format!("{} -> {target} real {:08x} old={:x} new={:x}", sys.environment.name_code(e.pc), e.real, e.old, e.new)),
        access::ICBI => ("ICBI", format!("{target} by {}", sys.environment.name_code(e.pc))),
        _ => ("HOST", format!("{} write of {} byte(s) at real {:08x}", host_source(e.old as u8), e.size, e.real)),
    }
}

/// A trace event: its trace line, and kept for `trace.status`.
fn trace_event(dbg: &mut DebugController, sys: &mut System, step: u64, kind: &'static str, text: String) {
    let Some(t) = dbg.watch.trace.as_mut() else { return };
    t.count += 1;
    sys.say(&format!("DEBUG| TRACE step {step}: {kind} {text}"));
    if t.events.len() == TRACE_KEEP {
        t.events.pop_front();
        t.dropped += 1;
    }
    t.events.push_back(TraceEvent { step, kind, text });
}

/// The instruction's text, as the stop records write it.
pub(crate) fn disassemble(word: u32, ea: u64) -> Option<String> {
    use solstice_processor::{Processor, Style};
    <solstice_machine_ppcas::Cpu as Processor>::disassemble(&word.to_be_bytes(), ea, Style::Simplified).map(|(t, _)| t.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The registers a load or store at `word` formed its address from: `rA` (unless 0 in a form
/// that reads 0 there) and, in the indexed forms, `rB`.
pub fn address_registers(word: u32) -> Vec<Register> {
    let op = word >> 26;
    let ra = ((word >> 16) & 31) as u8;
    let rb = ((word >> 11) & 31) as u8;
    let mut out = Vec::new();
    match op {
        31 => {
            if ra != 0 {
                out.push(Register::Gpr(ra));
            }
            out.push(Register::Gpr(rb));
        }
        32..=63 if ra != 0 => out.push(Register::Gpr(ra)),
        _ => {}
    }
    out
}

/// The return addresses up the back chain from `r1`, the link register first: each frame's
/// first doubleword is its caller's `r1`, and the return address is saved at +0x28 of the
/// caller's frame (the stack ABI the stop dump follows).  At most `depth`, ending at a null,
/// repeating, descending or unreadable link.
pub fn backtrace(m: &Machine, depth: usize) -> Vec<u64> {
    let read = |ea: u64| m.read_ea(ea, 8).map(|b| u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]));
    let mut out = vec![m.read(Register::Lr)];
    let mut cur = m.read(Register::Gpr(1));
    while out.len() < depth {
        let Some(parent) = read(cur) else { break };
        if parent == 0 || parent <= cur {
            break;
        }
        let Some(ret) = read(parent.wrapping_add(0x28)) else { break };
        out.push(ret);
        cur = parent;
    }
    out
}

/// The hit of watchpoint `w` by the access `e` (`n` accesses of the instruction in the range),
/// with the accessing instruction's context.
fn hit_of(e: &EaEvent, w: &WatchInfo, n: u32, m: &Machine, sys: &System) -> WatchpointHit {
    let word = m.read_real(e.pc_real, 4).ok().map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let object = super::symbols::object_at(&sys.environment, e.pc, Some(e.pc_real));
    WatchpointHit {
        watchpoint: w.id,
        store: e.kind == access::STORE,
        pc: e.pc,
        pc_real: e.pc_real,
        ea: e.ea,
        real: e.real,
        size: e.size.min(255) as u8,
        old: e.old,
        new: e.new,
        kind: w.spec.access.name(),
        on_real: w.spec.real,
        instruction: word,
        disassembly: word.and_then(|w| disassemble(w, e.pc)),
        location: Some(sys.environment.name_code(e.pc)),
        object: object.as_ref().map(|(o, _)| o.clone()),
        offset: object.map(|(_, off)| off),
        backtrace: backtrace(m, 8),
        address_registers: word.map(address_registers).unwrap_or_default().into_iter().map(|r| (r, m.read(r))).collect(),
        accesses: n,
    }
}

/// A range of 1 to `RANGE_MAX` bytes that ends below the top of the address space (one that
/// wraps would never be seen).
fn checked_range(what: &str, addr: u64, len: u64) -> Result<(), DebugError> {
    if len == 0 || len > RANGE_MAX {
        return Err(bad(format!("{what}: a range is 1 to {RANGE_MAX:#x} bytes, not {len:#x}")));
    }
    if addr.checked_add(len).is_none() {
        return Err(bad(format!("{what}: [{addr:#x}, +{len:#x}) wraps past the end of the address space")));
    }
    Ok(())
}

/// Take what the processor recorded, when there is a machine and a system.
fn take_now(cx: &mut Cx<'_, '_>) {
    if let (Some(m), Some(sys)) = (cx.m.as_deref_mut(), cx.sys.as_deref_mut()) {
        take(cx.dbg, m, sys);
    }
}

/// Perform `cmd` on the emulation thread.
pub(crate) fn execute(cmd: Command, cx: &mut Cx<'_, '_>) -> Result<Reply, DebugError> {
    match cmd {
        Command::Add(spec) => {
            checked_range("watch.add", spec.addr, spec.len)?;
            let id = cx.dbg.watch.id();
            let info = WatchInfo { id, spec, hits: 0, stops: 0 };
            let s = &info.spec;
            cx.say(&format!(
                "watch.add #{id}: {} of {} [{:#x}, +{:#x}) (pauses after the accessing instruction)",
                s.access.name(),
                if s.real { "real" } else { "ea" },
                s.addr,
                s.len
            ));
            // the id also in the op's own field: a native reply's "id" is the request envelope's
            let json = info.to_json().with("watchpoint", u64::from(id));
            cx.dbg.watch.watches.insert(id, info);
            sync(cx.dbg, cx.m.as_deref_mut());
            Ok(Reply::Value(json.into()))
        }
        Command::Remove(id) => {
            take_now(cx);
            let info = cx.dbg.watch.watches.remove(&id).ok_or_else(|| bad(format!("no watchpoint #{id}")))?;
            sync(cx.dbg, cx.m.as_deref_mut());
            cx.say(&format!("watch.remove #{id}"));
            Ok(Reply::Value(info.to_json().with("watchpoint", u64::from(id)).into()))
        }
        Command::List => Ok(Reply::Value(Value::Array(cx.dbg.watch.watches.values().map(|w| w.to_json().into()).collect()))),
        Command::Translate { ea } => mapping::translate(cx, ea),
        Command::ObjectAt { addr, real } => mapping::object_at(cx, addr, real),
        Command::Mappings { addr, len, real } => mapping::mappings(cx, addr, len, real),
        Command::HistorySelect { range, object } => mapping::select(cx, range, object),
        Command::HistoryUnselect(id) => {
            cx.dbg.watch.selections.remove(&id).ok_or_else(|| bad(format!("no mapping-history selection #{id}")))?;
            Ok(Reply::Done)
        }
        Command::History { addr } => {
            if let (Some(m), Some(sys)) = (cx.m.as_deref_mut(), cx.sys.as_deref_mut()) {
                mapping::sample(cx.dbg, m, sys, true);
            }
            Ok(Reply::Value(mapping::history(cx.dbg, addr).into()))
        }
        Command::ProvenanceTrack { real, len } => {
            checked_range("provenance.track", real, len)?;
            let id = cx.dbg.watch.id();
            cx.dbg.watch.tracked.insert(id, Tracked { real, len, ..Tracked::default() });
            sync(cx.dbg, cx.m.as_deref_mut());
            cx.say(&format!("provenance.track #{id}: real [{real:#x}, +{len:#x})"));
            Ok(Reply::Value(Object::new().with("id", u64::from(id)).with("track", u64::from(id)).with("real", hex(real)).with("len", len).into()))
        }
        Command::ProvenanceUntrack(id) => {
            cx.dbg.watch.tracked.remove(&id).ok_or_else(|| bad(format!("no tracked range #{id}")))?;
            sync(cx.dbg, cx.m.as_deref_mut());
            Ok(Reply::Done)
        }
        Command::Provenance { real, len } => {
            checked_range("provenance", real, len)?;
            take_now(cx);
            provenance(cx.dbg, real, len)
        }
        Command::CacheStats => mapping::cache_stats(cx),
        Command::TraceStart { ranges, kinds } => trace_start(cx, ranges, kinds),
        Command::TraceStop => {
            take_now(cx);
            let status = trace_status(cx.dbg, false);
            trace_stop(cx);
            Ok(Reply::Value(status.into()))
        }
        Command::TraceStatus { take: drain } => {
            take_now(cx);
            Ok(Reply::Value(trace_status(cx.dbg, drain).into()))
        }
    }
}

/// The last writer of each doubleword of `[real, real + len)` and the writes there, from the
/// tracked ranges covering it.
fn provenance(dbg: &DebugController, real: u64, len: u64) -> Result<Reply, DebugError> {
    let end = real + len;
    let covering: Vec<(&u32, &Tracked)> = dbg.watch.tracked.iter().filter(|(_, t)| t.real < end && real < t.real + t.len).collect();
    if covering.is_empty() {
        return Err(bad(format!(
            "provenance: real [{real:#x}, +{len:#x}) is not tracked; provenance.track it first (its writers are recorded from then on)"
        )));
    }
    let mut writes: Vec<&Write> = covering.iter().flat_map(|(_, t)| t.writes.iter()).filter(|w| w.real < end && real < w.real + u64::from(w.size.max(1))).collect();
    writes.sort_by_key(|w| w.step);
    let mut last = Vec::new();
    let mut d = real & !7;
    while d < end && last.len() < 512 {
        let by = writes.iter().rev().find(|w| w.real < d + 8 && d < w.real + u64::from(w.size.max(1)));
        last.push(Object::new().with("real", hex(d)).with("last", by.map(|w| Value::from(w.to_json())).unwrap_or(Value::Null)).into());
        d += 8;
    }
    let recent: Vec<Value> = writes.iter().rev().take(64).map(|w| w.to_json().into()).collect();
    let tracked: Vec<Value> =
        covering.iter().map(|(id, t)| Object::new().with("id", u64::from(**id)).with("real", hex(t.real)).with("len", t.len).with("dropped", t.dropped).into()).collect();
    Ok(Reply::Value(
        Object::new()
            .with("real", hex(real))
            .with("len", len)
            .with("tracked", Value::Array(tracked))
            .with("doublewords", Value::Array(last))
            .with("recent", Value::Array(recent))
            .into(),
    ))
}

fn trace_start(cx: &mut Cx<'_, '_>, ranges: Vec<Range>, kinds: u32) -> Result<Reply, DebugError> {
    if ranges.is_empty() || kinds == 0 {
        return Err(bad("trace.start: at least one range and one kind".to_string()));
    }
    for r in &ranges {
        checked_range("trace.start", r.addr, r.len)?;
        if kinds & (trace_kind::EXEC | trace_kind::FETCH) != 0 && !r.real && r.len / 4 > EXEC_SITES_MAX {
            return Err(bad(format!("trace.start: exec/fetch traces at most {EXEC_SITES_MAX} instructions per range")));
        }
    }
    trace_stop(cx);
    let mut t = Trace { ranges: ranges.clone(), kinds, ..Trace::default() };
    if kinds & (trace_kind::LOAD | trace_kind::STORE | trace_kind::ICBI | trace_kind::HOST) != 0 {
        for _ in &ranges {
            let id = cx.dbg.watch.id();
            t.cpu_ranges.push(id);
        }
    }
    if kinds & (trace_kind::EXEC | trace_kind::FETCH) != 0 {
        for r in ranges.iter().filter(|r| !r.real) {
            t.sites.extend((r.addr & !3..r.addr + r.len).step_by(4));
        }
    }
    if kinds & trace_kind::MAP != 0 {
        for r in ranges.iter().filter(|r| !r.real) {
            let id = cx.dbg.watch.id();
            cx.dbg.watch.selections.insert(id, Selection { range: r.clone(), object: None, seen: BTreeMap::new(), sampled: None });
            t.selections.push(id);
        }
    }
    let sites: Vec<u64> = t.sites.iter().copied().collect();
    cx.dbg.watch.trace = Some(t);
    sync(cx.dbg, cx.m.as_deref_mut());
    {
        let (mut s, dbg) = cx.sites_split();
        for ea in &sites {
            dbg.breakpoints.hold(SiteAddr::Effective(*ea), &mut s);
        }
    }
    cx.dbg.watch.sampled = None;
    let desc: Vec<String> = ranges.iter().map(|r| format!("{} [{:#x}, +{:#x})", if r.real { "real" } else { "ea" }, r.addr, r.len)).collect();
    cx.say(&format!("trace.start (the mapping trace): {} of {}", trace_kind::names(kinds).join(","), desc.join(", ")));
    if let (Some(m), Some(sys)) = (cx.m.as_deref_mut(), cx.sys.as_deref_mut()) {
        mapping::sample(cx.dbg, m, sys, true);
    }
    Ok(Reply::Value(trace_status(cx.dbg, false).into()))
}

fn trace_stop(cx: &mut Cx<'_, '_>) {
    let Some(t) = cx.dbg.watch.trace.take() else { return };
    for id in &t.selections {
        cx.dbg.watch.selections.remove(id);
    }
    sync(cx.dbg, cx.m.as_deref_mut());
    {
        let (mut s, dbg) = cx.sites_split();
        for ea in &t.sites {
            dbg.breakpoints.release(SiteAddr::Effective(*ea), &mut s);
        }
    }
    cx.say(&format!("trace.stop: {} event(s) of the mapping trace", t.count));
}

fn trace_status(dbg: &mut DebugController, drain: bool) -> Object {
    let Some(t) = dbg.watch.trace.as_mut() else {
        return Object::new().with("on", false);
    };
    let events: Vec<Value> = t.events.iter().map(|e| Object::new().with("step", e.step).with("kind", e.kind).with("text", e.text.as_str()).into()).collect();
    let o = Object::new()
        .with("on", true)
        .with("kinds", trace_kind::names(t.kinds))
        .with("ranges", Value::Array(t.ranges.iter().map(|r| r.to_json().into()).collect()))
        .with("exec_sites", t.sites.len() as u64)
        .with("count", t.count)
        .with("dropped", t.dropped)
        .with("events", Value::Array(events));
    if drain {
        t.events.clear();
    }
    o
}
