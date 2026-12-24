//! Instruments: observation points the machine can arm without changing what the guest
//! sees.
//!
//! Each instrument is off unless armed, and the cost of an unarmed instrument on the
//! interpreter's hot path is one predictable branch.  Events are recorded here, in
//! bounded logs, rather than called out to the host per hit: a callout per event would
//! cost the speed that makes a native interpreter worth having, and a log with an exact
//! count of what it dropped can never be mistaken for a complete one.
//!
//! * [`EaWatch`]: loads and stores landing in a watched range, reported with BOTH the
//!   effective address and the frame it was in at that step.  Each range says which of the
//!   two it is keyed on.  An effective address is the stable name of a datum once pages
//!   move under the guest, and is the right key for almost everything; a real address is
//!   only that datum's frame at one moment, but it is the ONLY key available when the
//!   frame is what you know -- a PTEG the page-table walker reports, a zero page, a
//!   buffer the bus DMAs into.
//!
//!   The key is a per-range flag, so a real-keyed range has everything an EA-keyed one
//!   has: a label, the old value beside the new, the pc's own frame at the fetch, the
//!   load/store kind filter, and one report.
//! * [`DebugRange`]: the host debugger's own ranges on the same watch, kept apart from the
//!   observers' (which re-arm theirs wholesale): each records its accesses into its own log,
//!   and a stopping range also asks the processor to return before the next instruction, so a
//!   debugger pauses right after the accessing instruction.  Never in the state file: they are
//!   the host's, and the debugger arms them again after a state is loaded.
//! * [`TagLedger`]: every tag test the guest makes (`sel` and `txer` on the tag and
//!   pointer-type bits, `lq`).  It only counts: nothing in this crate can change the
//!   answer the tag store gives.
//! * [`RfiWatch`]: the first return into problem state inside a chosen segment.
//! * [`SystemCalls`]: every `sc` the guest issued, by its call code, and what each call
//!   returned.  Always on: one map update per `sc`, and a return is looked for only while a
//!   call is outstanding.

use std::collections::{BTreeMap, HashMap, VecDeque};

/// One recorded access on an effective-address watch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EaEvent {
    pub step: u64,
    /// The effective address of the accessing instruction.
    pub pc: u64,
    /// The frame the instruction was fetched from at that step.
    pub pc_real: u64,
    /// 0 for a load, 1 for a store.
    pub kind: u8,
    pub ea: u64,
    /// The frame `ea` was in at that step.
    pub real: u64,
    pub size: u32,
    /// For a store, the value overwritten; for a load, the value read.
    pub old: u64,
    /// For a store, the value written; for a load, the value read.
    pub new: u64,
    /// Which armed range fired.
    pub watch: u32,
}

/// The kind of a recorded access: a load, a store, an `icbi` on the address, a host write
/// (a DMA or another host write into real memory; `pc` 0, `real` the address).
pub mod access {
    pub const LOAD: u8 = 0;
    pub const STORE: u8 = 1;
    pub const ICBI: u8 = 2;
    pub const HOST: u8 = 3;
}

/// What a debugger range does with an access it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnHit {
    /// Stop the processor after the access.  Only the processor's own accesses: a host write is
    /// no instruction's, so a stopping range never takes one.
    Stop,
    /// Record the access; `host`: the host writes landing in a real range too.
    Record { host: bool },
}

/// A range the host debugger watches: keyed on the effective or the real address, taking
/// loads, stores or both (`kind`) and the `icbi`s landing in it when `icbi`, and stopping the
/// processor after the access or recording it ([`OnHit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DebugRange {
    /// The debugger's number for the range (its events carry it in `watch`).
    pub id: u32,
    pub lo: u64,
    pub hi: u64,
    pub on_real: bool,
    /// `Some(LOAD)` or `Some(STORE)`; `None` both.
    pub kind: Option<u8>,
    pub icbi: bool,
    pub on_hit: OnHit,
}

impl DebugRange {
    #[inline(always)]
    fn takes(&self, kind: u8, ea: u64, real: u64, size: u32) -> bool {
        let a = if self.on_real { real } else { ea };
        let wanted = match kind {
            access::ICBI => self.icbi,
            access::HOST => self.on_hit == OnHit::Record { host: true } && self.on_real,
            k => self.kind.map_or(true, |w| w == k),
        };
        wanted && a < self.hi && a.wrapping_add(u64::from(size.max(1))) > self.lo
    }
}

/// The most debugger events kept between two takes; more are counted in `debug_dropped`.
pub const DEBUG_LOG_CAP: usize = 4096;

/// A watch on ranges of addresses, each keyed on the effective address or on the real.
#[derive(Clone, Debug)]
pub struct EaWatch {
    pub ranges: Vec<(u64, u64)>,
    /// One label per range.
    pub labels: Vec<String>,
    /// One per range: `true` keys that range on the REAL address, `false` on the EA.
    pub on_real: Vec<bool>,
    /// Record only this kind of access (0 loads, 1 stores), or both when `None`.  A byte the
    /// guest reads on every pass would otherwise bury its writers and spend the cap on them.
    pub kind: Option<u8>,
    pub log: Vec<EaEvent>,
    pub cap: usize,
    pub dropped: u64,
    /// One per range: the accesses the cap dropped, charged to the range each would have
    /// been recorded against.  Sums to `dropped` since the last `clear`.
    pub dropped_by: Vec<u64>,
    /// One per range: its own kind of access and step window `(kind, from, to)`, applied on
    /// top of the watch's -- so ranges with different owners do not fill the one log with
    /// accesses only another range wanted.  `(None, 0, u64::MAX)` for a range `add` armed.
    pub filters: Vec<(Option<u8>, u64, u64)>,
    pub from: u64,
    pub to: u64,
    /// The host debugger's ranges ([`DebugRange`]); not in the state file.
    pub debug: Vec<DebugRange>,
    /// Accesses on the debugger's ranges since it last took them, `watch` the range's `id`.
    pub debug_log: Vec<EaEvent>,
    pub debug_dropped: u64,
    /// A stopping debugger range took an access: the processor returns before the next
    /// instruction (it moves this into its stop request).
    pub stop_due: bool,
    /// Whether any range, the observers' or the debugger's, is armed: the one test the load
    /// and store paths make.
    armed: bool,
}

impl Default for EaWatch {
    fn default() -> Self {
        EaWatch {
            ranges: Vec::new(),
            labels: Vec::new(),
            on_real: Vec::new(),
            kind: None,
            log: Vec::new(),
            cap: 4096,
            dropped: 0,
            dropped_by: Vec::new(),
            filters: Vec::new(),
            from: 0,
            to: u64::MAX,
            debug: Vec::new(),
            debug_log: Vec::new(),
            debug_dropped: 0,
            stop_due: false,
            armed: false,
        }
    }
}

impl EaWatch {
    #[inline(always)]
    pub fn is_armed(&self) -> bool {
        self.armed
    }

    fn rearm(&mut self) {
        self.armed = !self.ranges.is_empty() || !self.debug.is_empty();
    }

    /// Arm a debugger range (one with the same `id` is replaced).
    pub fn debug_add(&mut self, r: DebugRange) {
        self.debug.retain(|d| d.id != r.id);
        self.debug.push(r);
        self.rearm();
    }

    /// Retire the debugger's range `id`; true when it was armed.
    pub fn debug_remove(&mut self, id: u32) -> bool {
        let before = self.debug.len();
        self.debug.retain(|d| d.id != id);
        self.rearm();
        before != self.debug.len()
    }

    /// Retire every debugger range (the log is kept until taken).
    pub fn debug_clear(&mut self) {
        self.debug.clear();
        self.stop_due = false;
        self.rearm();
    }

    /// The debugger's events since the last take, and how many the cap dropped.
    pub fn debug_take(&mut self) -> (Vec<EaEvent>, u64) {
        (std::mem::take(&mut self.debug_log), std::mem::replace(&mut self.debug_dropped, 0))
    }

    /// Whether a debugger range takes an access of `kind`.
    #[inline(always)]
    fn debug_hits(&self, kind: u8, ea: u64, real: u64, size: u32) -> bool {
        self.debug.iter().any(|d| d.takes(kind, ea, real, size))
    }

    /// Record an access in every debugger range that takes it (one event per range).
    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub fn note_debug(&mut self, step: u64, pc: u64, pc_real: u64, kind: u8, ea: u64, real: u64, size: u32, old: u64, new: u64) {
        for i in 0..self.debug.len() {
            let d = self.debug[i];
            if !d.takes(kind, ea, real, size) {
                continue;
            }
            if self.debug_log.len() < DEBUG_LOG_CAP {
                self.debug_log.push(EaEvent { step, pc, pc_real, kind, ea, real, size, old, new, watch: d.id });
            } else {
                self.debug_dropped += 1;
            }
            self.stop_due |= d.on_hit == OnHit::Stop;
        }
    }

    /// Watch `[addr, addr + len)` under `label`, keyed on the REAL address when
    /// `on_real`, otherwise on the effective address; returns the range's index.
    pub fn add(&mut self, addr: u64, len: u64, label: String, on_real: bool) -> usize {
        self.add_filtered(addr, len, label, on_real, None, 0, u64::MAX)
    }

    /// As [`EaWatch::add`], the range recording only `kind` (0 loads, 1 stores; `None` both)
    /// over the steps `[from, to]`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_filtered(&mut self, addr: u64, len: u64, label: String, on_real: bool, kind: Option<u8>, from: u64, to: u64) -> usize {
        self.ranges.push((addr, addr.wrapping_add(len)));
        self.labels.push(label);
        self.on_real.push(on_real);
        self.dropped_by.push(0);
        self.filters.push((kind, from, to));
        self.armed = true;
        self.ranges.len() - 1
    }

    /// Drop every range, label and event (the debugger's ranges stay: they are not the
    /// observers').
    pub fn clear(&mut self) {
        self.ranges.clear();
        self.labels.clear();
        self.on_real.clear();
        self.log.clear();
        self.dropped = 0;
        self.dropped_by.clear();
        self.filters.clear();
        self.rearm();
    }

    /// The address range `i` is keyed on.
    #[inline(always)]
    fn key(&self, i: usize, ea: u64, real: u64) -> u64 {
        if self.on_real[i] {
            real
        } else {
            ea
        }
    }

    /// Whether range `i` takes an access of `kind` at `step` of `size` bytes at `ea` / `real`.
    #[inline(always)]
    fn takes(&self, i: usize, step: u64, kind: u8, ea: u64, real: u64, size: u32) -> bool {
        let (lo, hi) = self.ranges[i];
        let a = self.key(i, ea, real);
        let (k, from, to) = self.filters.get(i).copied().unwrap_or((None, 0, u64::MAX));
        a < hi && a.wrapping_add(size as u64) > lo && step >= from && step <= to && k.map_or(true, |k| k == kind)
    }

    /// Whether an access of `kind` would be recorded (so a store path can skip reading the
    /// old value for the overwhelming majority of stores that touch nothing watched).
    #[cold]
    pub fn hits(&self, step: u64, kind: u8, ea: u64, real: u64, size: u32) -> bool {
        if !self.debug.is_empty() && self.debug_hits(kind, ea, real, size) {
            return true;
        }
        if step < self.from || step > self.to || self.kind.is_some_and(|k| k != kind) {
            return false;
        }
        (0..self.ranges.len()).any(|i| self.takes(i, step, kind, ea, real, size))
    }

    /// Record an access against the first range that takes it.
    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub fn note(&mut self, step: u64, pc: u64, pc_real: u64, kind: u8, ea: u64, real: u64, size: u32, old: u64, new: u64) {
        if !self.debug.is_empty() {
            self.note_debug(step, pc, pc_real, kind, ea, real, size, old, new);
        }
        if step < self.from || step > self.to || self.kind.is_some_and(|k| k != kind) {
            return;
        }
        for i in 0..self.ranges.len() {
            if self.takes(i, step, kind, ea, real, size) {
                if self.log.len() < self.cap {
                    self.log.push(EaEvent { step, pc, pc_real, kind, ea, real, size, old, new, watch: i as u32 });
                } else {
                    self.dropped += 1;
                    self.dropped_by[i] += 1;
                }
                return;
            }
        }
    }
}

/// One site that executed `sel` on the tag bit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelSite {
    pub count: u64,
    pub first_step: u64,
    pub last_step: u64,
    /// Executions inside the ledger's step window.
    pub in_window: u64,
}

/// How many of the most recent untagged answers the ledger keeps.
pub const RECENT_UNTAGGED: usize = 4096;

/// The tag-test ledger: it observes, and answers nothing.
#[derive(Clone, Debug)]
pub struct TagLedger {
    /// Every site that executed `sel` on the tag bit, by the site's real address.
    pub sel_sites: HashMap<u64, SelSite>,
    /// The step window `in_window` counts inside.
    pub sel_window: (u64, u64),
    /// Tag tests the real store answered "untagged": `(site real, step)`, capped.
    pub divergent: Vec<(u64, u64)>,
    pub divergent_cap: usize,
    pub divergent_dropped: u64,
    /// The most recent untagged answers: `(sel pc, step, last lq ea, last lq real)`.
    pub recent: VecDeque<(u64, u64, u64, u64)>,
    /// The first 32 untagged answers, same shape.
    pub first: Vec<(u64, u64, u64, u64)>,
    /// `sel` on the pointer-type bits (`XBI` 9 and 10): by `(site real, xbi)`,
    /// `(count, count answering 0, first step answering 0)`.
    pub sel_type_sites: HashMap<(u64, u32), (u64, u64, u64)>,
    /// `txer` executions by XER bit index.
    pub txer_exec: [u64; 16],
    /// `txer` traps by XER bit index.
    pub txer_trap: [u64; 16],
    /// The first trapping `txer`s: `(pc, xbi, to, step)`.
    pub txer_trap_log: Vec<(u64, u32, u32, u64)>,
    /// Record every `lq` of an untagged quadword with a non-zero pointer type.
    pub lq_untagged_on: bool,
    /// `(pc, ea, real, pt, step)`.
    pub lq_untagged_log: Vec<(u64, u64, u64, u32, u64)>,
    /// The last `lq`: `(pc, ea, real, tag)`.
    pub last_lq: (u64, u64, u64, bool),
}

impl Default for TagLedger {
    fn default() -> Self {
        TagLedger {
            sel_sites: HashMap::new(),
            sel_window: (0, u64::MAX),
            divergent: Vec::new(),
            divergent_cap: 8192,
            divergent_dropped: 0,
            recent: VecDeque::with_capacity(RECENT_UNTAGGED),
            first: Vec::new(),
            sel_type_sites: HashMap::new(),
            txer_exec: [0; 16],
            txer_trap: [0; 16],
            txer_trap_log: Vec::new(),
            lq_untagged_on: false,
            lq_untagged_log: Vec::new(),
            last_lq: (0, 0, 0, false),
        }
    }
}

impl TagLedger {
    /// Count one `sel` on the tag bit at `site`.
    pub fn note_sel(&mut self, site: u64, step: u64) {
        let in_window = step >= self.sel_window.0 && step <= self.sel_window.1;
        let e = self.sel_sites.entry(site).or_insert(SelSite { count: 0, first_step: step, last_step: step, in_window: 0 });
        e.count += 1;
        e.last_step = step;
        e.in_window += in_window as u64;
    }

    /// Record an "untagged" answer at `site` for the instruction at `pc`.
    pub fn note_untagged(&mut self, site: u64, pc: u64, step: u64) {
        if self.divergent.len() < self.divergent_cap {
            self.divergent.push((site, step));
        } else {
            self.divergent_dropped += 1;
        }
        let entry = (pc, step, self.last_lq.1, self.last_lq.2);
        if self.first.len() < 32 {
            self.first.push(entry);
        }
        if self.recent.len() == RECENT_UNTAGGED {
            self.recent.pop_front();
        }
        self.recent.push_back(entry);
    }

    /// Count one `sel` on a pointer-type bit.
    pub fn note_sel_type(&mut self, site: u64, xbi: u32, answer: bool, step: u64) {
        let e = self.sel_type_sites.entry((site, xbi)).or_insert((0, 0, 0));
        e.0 += 1;
        if !answer {
            if e.1 == 0 {
                e.2 = step;
            }
            e.1 += 1;
        }
    }

    /// Count one `txer`, and its trap if it took one.
    pub fn note_txer(&mut self, pc: u64, xbi: u32, to: u32, trapped: bool, step: u64) {
        self.txer_exec[(xbi & 0xF) as usize] += 1;
        if trapped {
            self.txer_trap[(xbi & 0xF) as usize] += 1;
            if self.txer_trap_log.len() < 2048 {
                self.txer_trap_log.push((pc, xbi, to, step));
            }
        }
    }
}

/// The first return into problem state inside an armed 16 MB segment.
#[derive(Clone, Copy, Debug, Default)]
pub struct RfiWatch {
    /// `EA >> 24` of the armed segment.
    pub segment: Option<u64>,
    /// `(step, pc, msr)` of the return, taken once.
    pub hit: Option<(u64, u64, u64)>,
}

impl RfiWatch {
    /// Arm on a segment, forgetting any earlier hit.
    pub fn arm(&mut self, segment: u64) {
        self.segment = Some(segment);
        self.hit = None;
    }

    /// A return-from-interrupt to `pc` with `msr`: record and disarm if it matches.
    #[inline(always)]
    pub fn note_return(&mut self, step: u64, pc: u64, msr: u64) {
        if let Some(seg) = self.segment {
            if msr & crate::regs::msr::PR != 0 && (pc >> 24) == seg {
                self.hit = Some((step, pc, msr));
                self.segment = None;
            }
        }
    }
}

/// One hypervisor call code's record: how often `sc` was issued with it in r3, the first
/// issue's step and arguments (r4..r10), where it was issued from (the real address of the
/// `sc`), r11 at each issue, and the value in r3 each time the call returned.
#[derive(Clone, Debug, Default)]
pub struct SystemCallRecord {
    pub count: u64,
    pub first_step: u64,
    pub first_args: [u64; 7],
    pub sites: BTreeMap<u64, u64>,
    pub r11: BTreeMap<u64, u64>,
    pub results: BTreeMap<u64, u64>,
}

/// Every `sc` the guest issued, by call code, in code order.
///
/// A call's result is the r3 a return from interrupt carries back to the instruction after
/// the `sc`.  Outstanding calls are keyed by that resume address, so a call re-entered from
/// the same site before it returns replaces the earlier one: the results are a profile, not
/// an exact pairing for recursive callers.
#[derive(Clone, Debug, Default)]
pub struct SystemCalls {
    pub by_code: BTreeMap<u64, SystemCallRecord>,
    pending: HashMap<u64, u64>,
}

impl SystemCalls {
    /// An `sc` issued at `step` from real `site` with `code` in r3, `args` in r4..r10 and
    /// `r11`; the call returns to effective address `resume`.
    pub fn issue(&mut self, step: u64, code: u64, site: u64, args: [u64; 7], r11: u64, resume: u64) {
        let r = self.by_code.entry(code).or_default();
        if r.count == 0 {
            r.first_step = step;
            r.first_args = args;
        }
        r.count += 1;
        *r.sites.entry(site).or_insert(0) += 1;
        *r.r11.entry(r11).or_insert(0) += 1;
        self.pending.insert(resume, code);
    }

    /// A return from interrupt to `pc` with `r3`: the result of the call awaited there, if any.
    #[inline(always)]
    pub fn note_return(&mut self, pc: u64, r3: u64) {
        if !self.pending.is_empty() {
            if let Some(code) = self.pending.remove(&pc) {
                *self.by_code.entry(code).or_default().results.entry(r3).or_insert(0) += 1;
            }
        }
    }

    /// How many `sc` were issued in all.
    pub fn total(&self) -> u64 {
        self.by_code.values().map(|r| r.count).sum()
    }
}

/// Every instrument, in one place.
#[derive(Clone, Debug, Default)]
pub struct Probes {
    pub ea: EaWatch,
    pub tags: TagLedger,
    pub rfi: RfiWatch,
    pub sc: SystemCalls,
    /// `slbie` / `slbia` executions (the SLB keeps its own counts: `Regs::slb`).
    pub slb_invalidates: u64,
}

// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(EaEvent { step, pc, pc_real, kind, ea, real, size, old, new, watch });

/// The observers' watch as before; the debugger's ranges and log are the host's and stay out.
impl solstice_formats::state::State for EaWatch {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        solstice_formats::state::State::put(&self.ranges, w);
        solstice_formats::state::State::put(&self.labels, w);
        solstice_formats::state::State::put(&self.on_real, w);
        solstice_formats::state::State::put(&self.kind, w);
        solstice_formats::state::State::put(&self.log, w);
        solstice_formats::state::State::put(&self.cap, w);
        solstice_formats::state::State::put(&self.dropped, w);
        solstice_formats::state::State::put(&self.dropped_by, w);
        solstice_formats::state::State::put(&self.filters, w);
        solstice_formats::state::State::put(&self.from, w);
        solstice_formats::state::State::put(&self.to, w);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let mut e = EaWatch {
            ranges: r.get()?,
            labels: r.get()?,
            on_real: r.get()?,
            kind: r.get()?,
            log: r.get()?,
            cap: r.get()?,
            dropped: r.get()?,
            dropped_by: r.get()?,
            filters: r.get()?,
            from: r.get()?,
            to: r.get()?,
            ..EaWatch::default()
        };
        e.rearm();
        Ok(e)
    }
}
solstice_formats::state_struct!(SelSite { count, first_step, last_step, in_window });
solstice_formats::state_struct!(TagLedger {
    sel_sites, sel_window, divergent, divergent_cap, divergent_dropped, recent, first, sel_type_sites,
    txer_exec, txer_trap, txer_trap_log, lq_untagged_on, lq_untagged_log, last_lq
});
solstice_formats::state_struct!(RfiWatch { segment, hit });
solstice_formats::state_struct!(SystemCallRecord { count, first_step, first_args, sites, r11, results });
solstice_formats::state_struct!(SystemCalls { by_code, pending });
solstice_formats::state_struct!(Probes { ea, tags, rfi, sc, slb_invalidates });
