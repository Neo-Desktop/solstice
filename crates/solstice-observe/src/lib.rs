//! **solstice-observe** -- the observer API: what an instrument may arm, what it is told when an
//! armed thing happens, and the machine as it may see it -- read-only.
//!
//! An [`Observer`] is handed to the system before the machine runs.  Once the image is placed and
//! before the first instruction it is asked to [`Observer::arm`]: execute sites by symbol, by
//! effective address or by real address, with a budget ([`ExecuteArm`]); every held callout
//! ([`Ctx::sample`]); a per-instruction stream ([`StreamArm`]); loads and stores in a range
//! ([`WatchArm`]); the external interrupts delivered ([`Ctx::interrupts`]); a step deadline
//! ([`Deadline`]).  Then the system calls it where the processor hands control back, at the
//! stop and at the end of the run.
//!
//! Three rules hold by construction:
//!
//! * **An observer reads; it never writes.**  It is handed a [`Probe`], which holds the machine
//!   privately and hands out reads only: registers, storage, a translation that is a fresh
//!   search writing nothing, and the processor's ledgers as plain data ([`Ledgers`]).  Neither
//!   the machine nor the processor is reachable through it, so no register, storage, arm or
//!   shared cell of the machine's can be changed.  The only writers stay the environment's
//!   declared patches.
//! * **Arming and retiring are requests.**  What an observer asks while it runs ([`Ctx`]) is
//!   queued and applied by the system after it returns: a callback that arms or retires sees the
//!   tables change at the NEXT delivery.
//! * **Coverage is structural.**  Every arm is reported at the end of the run -- the sites it
//!   resolved and the specs it could not, the executions the processor counted, how many were
//!   delivered and how many left silent ([`Coverage`]) -- by the system, so no instrument can
//!   forget to say it was blind.
//!
//! The crate knows no operating-system image: an observer is given addresses, symbol specs and
//! windows by whoever builds it.

use solstice_machine_ppcas::PowerPcMachine;
use solstice_machine_ppcas::machine::Machine;
pub use solstice_machine_ppcas::machine::{Register, TrapRecord};
pub use solstice_machine_ppcas::Ledgers;
use solstice_media::symbols::PlacedSymbols;

// ---- the arms --------------------------------------------------------------------------------

/// One observer's handle on one thing it armed.  Issued by the system, owned by the observer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ArmId(pub u32);

impl std::fmt::Display for ArmId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// How many times an armed site calls the observer.  Executions past it are still counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Budget {
    Every,
    Calls(u32),
}

/// Where an execute arm sits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Site {
    /// Every effective address the placed image's symbol (or `symbol+0xoff`) may execute under.
    Symbol(String),
    /// One effective address.
    Ea(u64),
    /// One real address: a frame at one moment -- for the static regions only.
    Real(u64),
}

impl std::fmt::Display for Site {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Site::Symbol(s) => f.write_str(s),
            Site::Ea(ea) => write!(f, "EA {ea:#x}"),
            Site::Real(r) => write!(f, "real {r:#x}"),
        }
    }
}

/// Instructions to call out at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecuteArm {
    pub label: String,
    /// Single sites.
    pub sites: Vec<Site>,
    /// `(start, length in bytes)`: each word of a range is a site.
    pub ranges: Vec<(Site, u64)>,
    pub budget: Budget,
    /// Call out at the instruction after each delivery too: when it is outside the arm, the
    /// observer is told it left (`Hit::leaving`).
    pub follow: bool,
    /// This arm is a CONTROL: when it never fires, the observer's other silences are void.
    pub control: bool,
}

impl ExecuteArm {
    /// An arm named `label` with no site yet, every execution delivered, no follow.
    pub fn new(label: &str) -> ExecuteArm {
        ExecuteArm { label: label.to_string(), sites: Vec::new(), ranges: Vec::new(), budget: Budget::Every, follow: false, control: false }
    }

    pub fn site(mut self, s: Site) -> ExecuteArm {
        self.sites.push(s);
        self
    }

    pub fn range(mut self, start: Site, len: u64) -> ExecuteArm {
        self.ranges.push((start, len));
        self
    }

    pub fn budget(mut self, b: Budget) -> ExecuteArm {
        self.budget = b;
        self
    }

    pub fn follow(mut self) -> ExecuteArm {
        self.follow = true;
        self
    }

    pub fn control(mut self) -> ExecuteArm {
        self.control = true;
        self
    }
}

/// Which instructions a stream delivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    /// Every instruction.
    All,
    /// Every instruction whose stack pointer (r1) lies in this 16 MB-aligned segment.
    StackSegment(u64),
}

/// A per-instruction stream over the step window `[from, to]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamArm {
    pub label: String,
    pub stream: Stream,
    pub from: u64,
    pub to: u64,
}

/// What a data watch is keyed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// The effective address: the stable name of a datum once pages move.
    Ea,
    /// The real address: the frame, when the frame is what is known.
    Real,
}

/// Which accesses a data watch records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accesses {
    Loads,
    Stores,
    Both,
}

/// Loads and stores the guest issues in `[lo, lo + len)`, over the step window `[from, to]`,
/// at most `cap` delivered (the rest counted as dropped).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchArm {
    pub label: String,
    pub lo: u64,
    pub len: u64,
    pub key: Key,
    pub accesses: Accesses,
    pub from: u64,
    pub to: u64,
    pub cap: usize,
}

/// When a deadline arm calls the observer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deadline {
    /// Once, at this step.
    At(u64),
    /// Every `period` steps, the first at `first` (default: one period from now).
    Every { period: u64, first: Option<u64> },
}

// ---- what an observer is told ----------------------------------------------------------------

/// An execute arm fired (or a sampled callout, or the instruction after a followed delivery).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub arm: ArmId,
    /// The instruction's step: instructions retired, counting this one (the step an event at
    /// it carries).
    pub step: u64,
    pub ea: u64,
    pub real: u64,
    /// Why the processor called out: `hot_real`, `hot_ea`, `hot_prev`, `deadline`, ...
    pub reason: &'static str,
    /// 1-based, per site: the how-many-th delivery at this site this is (0 for a leave).
    pub delivery: u32,
    /// The instruction after a followed delivery, outside the arm: the range was left.
    pub leaving: bool,
}

/// One instruction of a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insn {
    pub arm: ArmId,
    /// As [`Hit::step`].
    pub step: u64,
    pub ea: u64,
    pub real: u64,
    pub word: u32,
    pub r1: u64,
}

/// One load or store on a data watch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub arm: ArmId,
    pub step: u64,
    /// The accessing instruction, and the frame it was fetched from.
    pub pc: u64,
    pub pc_real: u64,
    pub store: bool,
    pub ea: u64,
    pub real: u64,
    pub size: u32,
    /// For a store, the value overwritten; for a load, the value read.
    pub old: u64,
    /// For a store, the value written; for a load, the value read.
    pub new: u64,
}

/// One external interrupt the processor took.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivery {
    pub step: u64,
    pub pc: u64,
    pub xisr: u32,
    pub msr: u64,
    pub why: String,
}

/// The run's stop, as the observers see it.
#[derive(Clone, Copy, Debug)]
pub struct Stop<'a> {
    /// The stop's class (`cap`, `guest`, `emulator`, ...).
    pub class: &'a str,
    /// The stop's one line.
    pub text: &'a str,
    pub step: u64,
    /// `(ea, real)` of the instruction the processor last crossed at.
    pub pc: Option<(u64, u64)>,
    /// The trap behind the stop.
    pub trap: Option<&'a TrapRecord>,
}

/// What an arm saw, said at the end of the run (and readable at any time by its owner).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    /// The sites (words, addresses, ranges) the arm resolved and armed.
    pub sites: u64,
    /// The specs it could not resolve, each by name.
    pub unresolved: Vec<String>,
    /// Executions (or accesses, deadlines, deliveries) the machine counted at the arm.
    pub executed: u64,
    /// How many were delivered to the observer.
    pub delivered: u64,
    /// `executed - delivered`: past a budget, or counted while quiet.
    pub silent: u64,
    /// Lost to a cap (a data watch's).
    pub dropped: u64,
    /// Still armed (false once retired).
    pub armed: bool,
}

// ---- the guest, read-only ------------------------------------------------------------------

/// S3: names a task by its per-processor context value (SPRG1).  Separate from [`Observer`] so a
/// namer can be asked while an observer is being called.
pub trait ContextNamer {
    fn name(&self, probe: &Probe<'_>, context: u64) -> Option<String>;
}

/// The guest, read-only.  Translation is a fresh search of the page table that writes nothing
/// (no Referenced or Changed bit, no cache fill).
#[derive(Clone, Copy)]
pub struct Probe<'a> {
    m: &'a Machine,
    symbols: Option<&'a PlacedSymbols>,
    placed: &'a [(String, u64, u64, String)],
    namers: &'a [Box<dyn ContextNamer>],
}

impl<'a> Probe<'a> {
    /// The machine as `m` stands, the placed image's symbols and objects, and the context
    /// namers registered.
    pub fn new(
        m: &'a Machine,
        symbols: Option<&'a PlacedSymbols>,
        placed: &'a [(String, u64, u64, String)],
        namers: &'a [Box<dyn ContextNamer>],
    ) -> Probe<'a> {
        Probe { m, symbols, placed, namers }
    }

    /// A probe over a bare machine: no image, no namers.
    pub fn bare(m: &'a Machine) -> Probe<'a> {
        Probe { m, symbols: None, placed: &[], namers: &[] }
    }

    /// Instructions retired.
    pub fn steps(&self) -> u64 {
        self.m.instructions_retired()
    }

    pub fn reg(&self, r: Register) -> u64 {
        self.m.read(r)
    }

    /// `n` bytes at real `real`, or `None` where no storage answers.
    pub fn read_real(&self, real: u64, n: usize) -> Option<Vec<u8>> {
        self.m.read_real(real, n).ok()
    }

    /// `n` bytes at an effective address, each page searched afresh; `None` when a page does not
    /// translate.
    pub fn read_ea(&self, ea: u64, n: u64) -> Option<Vec<u8>> {
        self.m.read_ea(ea, n)
    }

    /// A doubleword at an effective address.
    pub fn read_u64_ea(&self, ea: u64) -> Option<u64> {
        let b = self.read_ea(ea, 8)?;
        Some(u64::from_be_bytes(<[u8; 8]>::try_from(b.as_slice()).ok()?))
    }

    /// A word at an effective address.
    pub fn read_u32_ea(&self, ea: u64) -> Option<u32> {
        let b = self.read_ea(ea, 4)?;
        Some(u32::from_be_bytes(<[u8; 4]>::try_from(b.as_slice()).ok()?))
    }

    /// EA -> real under the processor's state now.
    pub fn translate(&self, ea: u64) -> Option<u64> {
        self.m.translate(ea, false)
    }

    /// EA -> real, the dump form: the page table is walked whatever the MSR says.
    pub fn search(&self, ea: u64) -> Option<u64> {
        self.m.translate(ea, true)
    }

    /// The instruction word at real `real`.
    pub fn word_at(&self, real: u64) -> Option<u32> {
        self.m.word_at(real)
    }

    /// `(ea, real)` where the processor last crossed to the machine.
    pub fn position(&self) -> Option<(u64, u64)> {
        self.m.position()
    }

    /// S2: the placed image's symbols, when an image is placed.
    pub fn symbols(&self) -> Option<&'a PlacedSymbols> {
        self.symbols
    }

    /// The objects as placed: `(object id, real base, size, why)`.
    pub fn placed(&self) -> &'a [(String, u64, u64, String)] {
        self.placed
    }

    /// The name of the code the image placed at real `real`, or "" when the image has none.  A
    /// frame holds what was placed only until the system gives it to other code: where an
    /// effective address is in hand, [`Probe::name_ea`] names the code truly.
    pub fn name_real(&self, real: u64) -> String {
        self.symbols.and_then(|s| s.name_real(real)).unwrap_or_default()
    }

    /// The name of the code at effective address `ea`, through the address's own forms: its
    /// function, else the address by its segment ("?" with no image placed).
    pub fn name_ea(&self, ea: u64) -> String {
        self.symbols.map_or_else(|| "?".to_string(), |s| s.name_code(ea))
    }

    /// S3: a task's name by its context value, from the first namer that knows it.
    pub fn context_name(&self, context: u64) -> Option<String> {
        self.namers.iter().find_map(|n| n.name(self, context))
    }

    /// The processor's ledgers, read-only: what no curated read carries (the tag ledger,
    /// `txer`, the clock trace, the last `lq`, the translation cache, the hot sites' counts).
    /// It hands out plain data only -- no machine, no processor, nothing with a cell.
    pub fn ledgers(&self) -> Ledgers<'a> {
        self.m.ledgers()
    }
}

// ---- what an observer may ask ----------------------------------------------------------------

/// One request an observer made while it ran, applied by the system after it returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Execute(ArmId, ExecuteArm),
    Sample(ArmId, String),
    Stream(ArmId, StreamArm),
    Watch(ArmId, WatchArm),
    Interrupts(ArmId, String),
    Deadline(ArmId, String, Deadline),
    /// Retire the whole arm.
    Retire(ArmId),
    /// Retire the arm's sites in `[lo, hi)` (by the address each site was armed under).
    RetireRange(ArmId, u64, u64),
    /// An event: kind and text.
    Emit(String, String),
    /// A line of the trace.
    Say(String),
    /// Stop the run, with this line.
    Stop(String),
}

/// The queue the system drains after each call, and the arm numbering it issues from.
#[derive(Debug, Default)]
pub struct Requests {
    next: u32,
    queue: Vec<Request>,
}

impl Requests {
    pub fn new() -> Requests {
        Requests::default()
    }

    fn issue(&mut self) -> ArmId {
        self.next += 1;
        ArmId(self.next)
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Everything asked since the last call, in the order asked.
    pub fn take(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.queue)
    }
}

/// What the system answers an observer about the run while it is called.
pub trait Ledger {
    /// S7: the image placed one of the machine's own sites (an instruction its environment
    /// answers itself) at this real address.
    fn serviced(&self, real: u64) -> bool;
    /// An arm's counts as they stand.
    fn coverage(&self, arm: ArmId) -> Option<Coverage>;
}

/// A ledger that knows nothing: no serviced site, no arm.
pub struct NoLedger;

impl Ledger for NoLedger {
    fn serviced(&self, _real: u64) -> bool {
        false
    }

    fn coverage(&self, _arm: ArmId) -> Option<Coverage> {
        None
    }
}

/// What an observer may do while it is called: read the guest, and ask -- requests applied
/// after it returns.
pub struct Ctx<'a> {
    pub probe: Probe<'a>,
    requests: &'a mut Requests,
    ledger: &'a dyn Ledger,
}

impl<'a> Ctx<'a> {
    pub fn new(probe: Probe<'a>, requests: &'a mut Requests, ledger: &'a dyn Ledger) -> Ctx<'a> {
        Ctx { probe, requests, ledger }
    }

    fn push(&mut self, r: impl FnOnce(ArmId) -> Request) -> ArmId {
        let id = self.requests.issue();
        self.requests.queue.push(r(id));
        id
    }

    /// H1 (and H2 through the budget): call out at these instructions.
    pub fn execute(&mut self, a: ExecuteArm) -> ArmId {
        self.push(|id| Request::Execute(id, a))
    }

    /// H1s: every callout the system holds, and every service tick.
    pub fn sample(&mut self, label: &str) -> ArmId {
        let label = label.to_string();
        self.push(|id| Request::Sample(id, label))
    }

    /// H3: a per-instruction stream.
    pub fn stream(&mut self, a: StreamArm) -> ArmId {
        self.push(|id| Request::Stream(id, a))
    }

    /// H4: loads and stores in a range, delivered after each lap.
    pub fn watch(&mut self, a: WatchArm) -> ArmId {
        self.push(|id| Request::Watch(id, a))
    }

    /// H6: every external interrupt delivered, after each lap.
    pub fn interrupts(&mut self, label: &str) -> ArmId {
        let label = label.to_string();
        self.push(|id| Request::Interrupts(id, label))
    }

    /// H8: a step deadline.
    pub fn deadline(&mut self, label: &str, d: Deadline) -> ArmId {
        let label = label.to_string();
        self.push(|id| Request::Deadline(id, label, d))
    }

    /// S6: retire an arm whole.
    pub fn retire(&mut self, arm: ArmId) {
        self.requests.queue.push(Request::Retire(arm));
    }

    /// S6: retire an arm's sites in `[lo, hi)`.
    pub fn retire_range(&mut self, arm: ArmId, lo: u64, hi: u64) {
        self.requests.queue.push(Request::RetireRange(arm, lo, hi));
    }

    /// S7: the image placed one of the machine's own sites at `real`.
    pub fn serviced(&self, real: u64) -> bool {
        self.ledger.serviced(real)
    }

    /// S4: an event -- operator.log, events.jsonl and the trace, its source the observer's name.
    pub fn emit(&mut self, kind: &str, text: &str) {
        self.requests.queue.push(Request::Emit(kind.to_string(), text.to_string()));
    }

    /// A line of the trace only.
    pub fn say(&mut self, line: &str) {
        self.requests.queue.push(Request::Say(line.to_string()));
    }

    /// S8: stop the run with this line.
    pub fn stop(&mut self, text: &str) {
        self.requests.queue.push(Request::Stop(text.to_string()));
    }

    /// One of the observer's own arms' counts as they stand.
    pub fn coverage(&self, arm: ArmId) -> Option<Coverage> {
        self.ledger.coverage(arm)
    }
}

// ---- the observer --------------------------------------------------------------------------

/// An observer.  Every method but `name` and `arm` has a no-op default.
#[allow(unused_variables)]
pub trait Observer {
    /// The `source` its events carry, and its name in the banner and the reports.
    fn name(&self) -> &str;
    /// Once: after the image is placed, before the first instruction.  Arm here.
    fn arm(&mut self, cx: &mut Ctx<'_>) -> Result<(), String>;
    /// H1, H1s: an execute arm fired, a sampled callout, or a followed range was left.
    fn execute(&mut self, cx: &mut Ctx<'_>, hit: &Hit) {}
    /// H3: one instruction of a stream.
    fn instruction(&mut self, cx: &mut Ctx<'_>, insn: &Insn) {}
    /// H4: one access on a data watch.
    fn access(&mut self, cx: &mut Ctx<'_>, a: &Access) {}
    /// H6: one external interrupt delivered.
    fn interrupt(&mut self, cx: &mut Ctx<'_>, d: &Delivery) {}
    /// H8: a deadline arm came due at `due`.
    fn deadline(&mut self, cx: &mut Ctx<'_>, arm: ArmId, due: u64) {}
    /// A machine event is about to be written at `step`: the observer's annotated copy, recorded
    /// beside it (the record marked `copy`, its source the observer's name).  First answer wins.
    fn annotate(&mut self, step: u64, kind: &str, text: &str) -> Option<String> {
        None
    }
    /// H9: the run stopped anywhere but its instruction cap.
    fn at_stop(&mut self, cx: &mut Ctx<'_>, stop: &Stop<'_>) {}
    /// H9: the end of every run, after `at_stop`.
    fn report(&mut self, cx: &mut Ctx<'_>, stop: &Stop<'_>) {}
}

pub mod stopdump;
pub use stopdump::StopDump;

#[cfg(test)]
mod tests;
