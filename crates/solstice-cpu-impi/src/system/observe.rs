//! The processor's observer: what an instrument is told as the machine runs.
//!
//! An [`Observer`] is called at points of the processor's work -- an instruction about to run
//! and run, a read, a store, an exception, the wait state, a halt -- with a [`View`] of the
//! machine and a typed event. It reads the machine and never changes it. A hook may ask for
//! the run to pause ([`Flow::Trap`]): the processor then hands the observer the machine itself
//! ([`Observer::trapped`]), the one place an observer may change it, and goes on as the
//! observer answers ([`Resume`]). A hook may also end the run ([`Flow::Stop`]).
//!
//! `()` observes nothing and costs nothing: every hook is a default method, and the processor's
//! calls to it compile away.

use crate::address::{Frame, RealAddress, Step, Tde, VirtualAddress, VirtualPage};
use crate::decode::types::Reg;
use crate::system::ring::Ring;
use crate::system::{Cpu, Halt, HoldLayout, StoreBy};

pub use crate::system::bus::DiskIo;

/// The machine as an observer sees it: its state, the instructions last started, and the
/// address of the instruction executing (`at`: between instructions, the one about to run).
#[derive(Clone, Copy)]
pub struct View<'a> {
    pub cpu: &'a Cpu,
    pub ring: &'a Ring,
    pub at: VirtualAddress,
}

/// What a hook asks of the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Run,
    /// Pause at this point and hand the machine to the observer ([`Observer::trapped`]).
    Trap,
    /// End the run here.
    Stop(StopReason),
}

impl Flow {
    /// Both asks as one: a stop before a pause before running on.
    pub fn and(self, other: Flow) -> Flow {
        match (self, other) {
            (Flow::Stop(r), _) | (_, Flow::Stop(r)) => Flow::Stop(r),
            (Flow::Trap, _) | (_, Flow::Trap) => Flow::Trap,
            _ => Flow::Run,
        }
    }
}

/// Why an observer ended the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// An observer's pause answered [`Resume::Quit`].
    Quit,
    /// An instrument outside this crate, by its name.
    Instrument(&'static str),
}

impl std::fmt::Display for StopReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StopReason::Quit => write!(f, "quit (an observer's pause)"),
            StopReason::Instrument(name) => write!(f, "stopped by {name}"),
        }
    }
}

/// How the run goes on after a pause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resume {
    Run,
    /// At an exception: do not deliver it; execute the instruction again.
    Retry,
    /// End the run.
    Quit,
}

impl Resume {
    /// Both answers as one: quit before retry before running on.
    fn and(self, other: Resume) -> Resume {
        match (self, other) {
            (Resume::Quit, _) | (_, Resume::Quit) => Resume::Quit,
            (Resume::Retry, _) | (_, Resume::Retry) => Resume::Retry,
            _ => Resume::Run,
        }
    }
}

/// An instruction, fetched.
#[derive(Clone, Copy, Debug)]
pub struct Instruction<'a> {
    /// The step it counts as.
    pub step: Step,
    pub at: VirtualAddress,
    pub bytes: &'a [u8],
    /// The task it runs in.
    pub task: Option<Tde>,
}

/// Bytes read from main store on the processor's behalf.
#[derive(Clone, Copy, Debug)]
pub struct Read<'a> {
    pub at: RealAddress,
    /// The address the read named, when it named a virtual one.
    pub va: Option<VirtualAddress>,
    pub bytes: &'a [u8],
}

/// Bytes stored into main store.
#[derive(Clone, Copy, Debug)]
pub struct Store<'a> {
    pub at: RealAddress,
    /// What was there: given only to an observer that [watches stores](Observer::watches_stores).
    pub old: Option<&'a [u8]>,
    pub new: &'a [u8],
    pub by: StoreBy,
}

/// A quadword's tag set or reset, its bytes unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tag {
    pub at: RealAddress,
    pub on: bool,
}

/// A program exception, recognised before it is delivered.
#[derive(Clone, Copy, Debug)]
pub struct Exception<'a> {
    pub code: u8,
    pub why: &'a str,
    /// The instruction that raised it.
    pub at: VirtualAddress,
    /// The address that did not translate, for an address translation exception.
    pub va: Option<VirtualAddress>,
    /// Raised fetching the instruction (not executing it).
    pub fetch: bool,
    /// The instruction is nullified: retried after the handler.
    pub nullify: bool,
}

/// What happened to a page-directory entry.
#[derive(Clone, Copy, Debug)]
pub enum PageEvent<'a> {
    /// EPDE (CC 1) took the entry of `frame`, naming `page`, off its hash chain; `entry` is the
    /// 32-byte entry as EPDE found it.
    Dropped { frame: Frame, page: VirtualPage, entry: &'a [u8; 32] },
    /// RPDE took the entry of `frame`, naming `page`, off its hash chain.
    Removed { frame: Frame, page: VirtualPage },
    /// EPDE examined the entry of `frame`, naming `page`: the condition code it answered, and why.
    Examined { frame: Frame, page: VirtualPage, cc: crate::decode::types::Cc, why: &'a str },
    /// IPDE, its operand at `operand`.
    Ipde { operand: VirtualAddress },
    /// HWA asked for `page`'s entry into the result area at `result`: the condition code, and
    /// `frame_word`, the byte's real address it wrote in word 2 (CC 0 with immediate bit 01).
    /// That is a real address whatever the system declares; it is not a `FrameWord`.
    Hwa { result: VirtualAddress, page: VirtualAddress, cc: crate::decode::types::Cc, frame_word: Option<u64> },
    /// The pin count of `frame` (its PD entry's byte 4), holding `page`, went from `before` to
    /// `after`: HWA's L08/L0C, or the processor pinning an SRQ's page on a suspended access (`by`).
    Pinned { frame: Frame, page: VirtualAddress, before: u8, after: u8, by: &'a str },
}

/// A bus request ended: its request end block and the reply it carries.
#[derive(Clone, Copy, Debug)]
pub struct RequestEnd {
    pub id: u32,
    pub status: u32,
    /// The request end block (real).
    pub block: RealAddress,
    /// Where the 16 reply bytes landed: the request message's reply area (real), when the
    /// block names one; else the request itself (virtual).
    pub reply: Option<RealAddress>,
    pub bytes: [u8; 16],
}

/// A queue's element moved.  `named` = the address the instruction named the queue by, when it
/// named one (a pageable queue moves between frames; SVL/SVX name none).
#[derive(Clone, Copy, Debug)]
pub enum QueueEvent {
    /// `element` enqueued on `queue` (a send, or SVX returning a CRE to the ACQ).
    Enqueued { queue: RealAddress, element: RealAddress, named: Option<VirtualAddress> },
    /// `element` taken from `queue` (a receive or dequeue, or SVL taking a CRE from the ACQ).
    Taken { queue: RealAddress, element: RealAddress, named: Option<VirtualAddress> },
    /// The processor stored a V=R link to `element` (the `index`th of the list at `queue` +
    /// `head`), whose frame holds a virtual page; `remembered` = the address the guest last named
    /// the element by.  Only for an observer that [watches queues](Observer::watches_queues).
    LinkStoredVr { queue: RealAddress, list: super::view::List, index: usize, element: RealAddress, remembered: Option<VirtualAddress> },
}

/// A hold instruction that takes or frees a hold record (SCB, RAHR and RCB are not told).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldOp {
    Ghrf,
    Ghr,
    Fhrf,
    Fhr,
}

impl HoldOp {
    pub const fn mnemonic(self) -> &'static str {
        match self {
            HoldOp::Ghrf => "GHRF",
            HoldOp::Ghr => "GHR",
            HoldOp::Fhrf => "FHRF",
            HoldOp::Fhr => "FHR",
        }
    }
}

/// What a hold instruction read before it acted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoldRequest {
    /// The HRB's test bits (0 for a free).
    pub test: u16,
    pub hold: u16,
    /// The first available hold record (the AHR field's address +2).
    pub ahr: VirtualAddress,
    /// The object's HHT entry: the first HR's offset in the area (0: no chain).
    pub entry: u64,
    /// The task's TDE id (TDE+94).
    pub tde_id: u16,
}

/// How a hold instruction ended.
#[derive(Clone, Copy, Debug)]
pub enum HoldOutcome<'a> {
    /// Completed: the condition code and B1 (`register`) after.
    Ok { cc: crate::decode::types::Cc, register: Reg, b1: u64 },
    Exception { code: u8, why: &'a str },
    Nullified,
    NotImplemented(&'a str),
    Halt,
}

/// A hold instruction executed (told only to an observer that [watches holds](Observer::watches_holds)).
#[derive(Clone, Copy, Debug)]
pub struct HoldEvent<'a> {
    pub op: HoldOp,
    /// The object (B3, 48 bits) as the instruction began.
    pub object: VirtualAddress,
    /// The hold hash table (B(D)) and the AHR field (B(E)).
    pub hht: VirtualAddress,
    pub ahr_field: VirtualAddress,
    /// The hold record area's base after it (the AHR & ~FFFFF): `None` when the AHR field is
    /// not in main store.
    pub area: Option<VirtualAddress>,
    pub layout: HoldLayout,
    /// What it read before acting: `None` when it ended first (its operands not readable).
    pub request: Option<HoldRequest>,
    /// The task's hold count after (`None`: no task, or beyond main store).
    pub count: Option<u64>,
    pub outcome: HoldOutcome<'a>,
}

/// The current task's receive found nothing: its TDE goes to the object's wait list and the
/// instruction is nullified (re-executed when a send moves it back).
#[derive(Clone, Copy, Debug)]
pub struct Waiting<'a> {
    pub tde: Tde,
    /// The queue or counter waited on (real).
    pub queue: RealAddress,
    /// The address the instruction named the object by (V=R when it named none).
    pub named: VirtualAddress,
    /// The waiting instruction (`RECM`, `RECC`, `SVL (ACQ empty)`).
    pub instruction: &'a str,
    /// A RECM's search: its type bits and the key searched for.
    pub key: Option<(u8, &'a [u8])>,
}

/// A send or a receive on a queue or counter completed by the processor.
#[derive(Clone, Copy, Debug)]
pub struct Traffic {
    /// The object (real).
    pub object: RealAddress,
    /// The address the instruction named it by (V=R when it named none).
    pub named: VirtualAddress,
    pub send: bool,
}

/// A timer the wait state waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timer {
    /// Interval timer 2 (SETIT 1/2).
    IntervalTimer2,
    /// The clock comparator (SETCC).
    ClockComparator,
}

impl Timer {
    pub const fn name(self) -> &'static str {
        match self {
            Timer::IntervalTimer2 => "interval timer 2",
            Timer::ClockComparator => "the clock comparator",
        }
    }
}

/// What ended a task's wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Wake {
    /// Another task's send.
    Task,
    /// A timer.
    Timer,
    /// The bus: an op-end, a message.
    Bus,
}

/// The machine handed to an observer that asked for a pause: the one place it may change it.
pub struct Trapped<'a> {
    pub cpu: &'a mut Cpu,
    pub ring: &'a Ring,
    pub at: VirtualAddress,
    /// The pause is at an exception, which may be retried ([`Resume::Retry`]).
    pub at_exception: bool,
    written: Vec<(RealAddress, Option<VirtualAddress>, Vec<u8>)>,
}

impl<'a> Trapped<'a> {
    pub(crate) fn new(cpu: &'a mut Cpu, ring: &'a Ring, at: VirtualAddress, at_exception: bool) -> Trapped<'a> {
        Trapped { cpu, ring, at, at_exception, written: Vec::new() }
    }

    pub fn view(&self) -> View<'_> {
        View { cpu: self.cpu, ring: self.ring, at: self.at }
    }

    /// `bytes` into main store at `at` (named by `va`, when a virtual address named it): in
    /// store at once, and stored by the processor -- change bits, observers -- when the pause
    /// ends. False, and nothing written, beyond main store.
    pub fn write(&mut self, at: RealAddress, va: Option<VirtualAddress>, bytes: &[u8]) -> bool {
        let end = at.index() + bytes.len();
        if end > self.cpu.mem.bytes.len() {
            return false;
        }
        let old = self.cpu.mem.bytes[at.index()..end].to_vec();
        self.cpu.mem.put(at, bytes);
        self.written.push((at, va, old));
        true
    }

    /// The writes made, with the bytes each replaced.
    pub(crate) fn into_written(self) -> Vec<(RealAddress, Option<VirtualAddress>, Vec<u8>)> {
        self.written
    }
}

/// An instrument of the processor's run. Every hook does nothing unless implemented.
///
/// Composed as `(A, B)`, both observers are told everything, even after the first asks the
/// run to pause or stop: an observer's record of the run is complete.
pub trait Observer {
    /// The instruction at `at` is about to be fetched.
    fn before(&mut self, _view: &View<'_>, _at: VirtualAddress) -> Flow {
        Flow::Run
    }

    /// An instruction, fetched, about to run.
    fn executing(&mut self, _view: &View<'_>, _insn: &Instruction<'_>) {}

    /// An instruction ran (completed, or ended in an exception already reported).
    fn retired(&mut self, _view: &View<'_>, _insn: &Instruction<'_>) -> Flow {
        Flow::Run
    }

    /// Whether [`Observer::read`] wants the processor's reads (telling them costs).
    fn watches_reads(&self) -> bool {
        false
    }

    fn read(&mut self, _view: &View<'_>, _read: &Read<'_>) {}

    /// Whether [`Observer::store`] wants each store's old bytes (copying them costs).
    fn watches_stores(&self) -> bool {
        false
    }

    /// Bytes stored, the machine as they leave it.
    fn store(&mut self, _view: &View<'_>, _store: &Store<'_>) {}

    /// A tag set or reset.
    fn tag(&mut self, _view: &View<'_>, _tag: &Tag) {}

    /// A program exception, before it is delivered.
    fn exception(&mut self, _view: &View<'_>, _exception: &Exception<'_>) -> Flow {
        Flow::Run
    }

    /// The processor is in the wait state: no task to run.
    fn idle(&mut self, _view: &View<'_>) -> Flow {
        Flow::Run
    }

    /// The run is ending in `halt`: a last look (a pause is still served).
    fn halted(&mut self, _view: &View<'_>, _halt: &Halt) -> Flow {
        Flow::Run
    }

    /// The pause a hook asked for. An observer that did not ask answers [`Resume::Run`].
    fn trapped(&mut self, _machine: &mut Trapped<'_>) -> Resume {
        Resume::Run
    }

    /// A disk read or write the IOP has done (its data already moved).
    fn disk(&mut self, _view: &View<'_>, _io: &DiskIo<'_>) {}

    /// A page-directory entry changed hands.
    fn page(&mut self, _view: &View<'_>, _event: &PageEvent<'_>) {}

    /// Whether [`Observer::queue`] wants the costly events too (a V=R link classified at every
    /// list store).
    fn watches_queues(&self) -> bool {
        false
    }

    /// A queue's element moved.
    fn queue(&mut self, _view: &View<'_>, _event: &QueueEvent) {}

    /// A TDE moved between a wait list and a TDQ, or was dispatched; `what` tells (formatted
    /// only if asked).
    fn task(&mut self, _view: &View<'_>, _tde: Tde, _what: &dyn Fn() -> String) {}

    /// The current task's receive is unsatisfied: it waits.
    fn wait(&mut self, _view: &View<'_>, _waiting: &Waiting<'_>) {}

    /// A TDE was taken off `queue`'s list of waiting tasks (a wake, or a dequeue).
    fn dequeued(&mut self, _view: &View<'_>, _tde: Tde, _queue: RealAddress) {}

    /// A waiting task is back on its TDQ, woken `by`.
    fn wake(&mut self, _view: &View<'_>, _tde: Tde, _by: Wake) {}

    /// A send or a receive completed.
    fn traffic(&mut self, _view: &View<'_>, _traffic: &Traffic) {}

    /// The dispatcher switched from `from` to `to` (`None` = the wait state).
    fn dispatch(&mut self, _view: &View<'_>, _from: Option<Tde>, _to: Option<Tde>, _why: &str) {}

    /// A bus request ended (its request end block is built, the reply stored).
    fn request_end(&mut self, _view: &View<'_>, _end: &RequestEnd) {}

    /// The instruction at `view.at` armed `timer` (its new value is the clock's).
    fn timer_armed(&mut self, _view: &View<'_>, _timer: Timer) {}

    /// Whether [`Observer::hold`] wants the hold instructions (gathering them costs).
    fn watches_holds(&self) -> bool {
        false
    }

    /// A hold instruction executed.
    fn hold(&mut self, _view: &View<'_>, _event: &HoldEvent<'_>) {}

    /// Lines for the operator's log, taken as they are made.
    fn notes(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// The observer's part of the stop dump.
    fn report(&self, _view: &View<'_>) -> Vec<String> {
        Vec::new()
    }
}

impl Observer for () {}

impl<O: Observer> Observer for Option<O> {
    fn before(&mut self, view: &View<'_>, at: VirtualAddress) -> Flow {
        self.as_mut().map_or(Flow::Run, |o| o.before(view, at))
    }
    fn executing(&mut self, view: &View<'_>, insn: &Instruction<'_>) {
        if let Some(o) = self.as_mut() {
            o.executing(view, insn)
        }
    }
    fn retired(&mut self, view: &View<'_>, insn: &Instruction<'_>) -> Flow {
        self.as_mut().map_or(Flow::Run, |o| o.retired(view, insn))
    }
    fn watches_reads(&self) -> bool {
        self.as_ref().is_some_and(Observer::watches_reads)
    }
    fn read(&mut self, view: &View<'_>, read: &Read<'_>) {
        if let Some(o) = self.as_mut() {
            o.read(view, read)
        }
    }
    fn watches_stores(&self) -> bool {
        self.as_ref().is_some_and(Observer::watches_stores)
    }
    fn store(&mut self, view: &View<'_>, store: &Store<'_>) {
        if let Some(o) = self.as_mut() {
            o.store(view, store)
        }
    }
    fn tag(&mut self, view: &View<'_>, tag: &Tag) {
        if let Some(o) = self.as_mut() {
            o.tag(view, tag)
        }
    }
    fn exception(&mut self, view: &View<'_>, exception: &Exception<'_>) -> Flow {
        self.as_mut().map_or(Flow::Run, |o| o.exception(view, exception))
    }
    fn idle(&mut self, view: &View<'_>) -> Flow {
        self.as_mut().map_or(Flow::Run, |o| o.idle(view))
    }
    fn halted(&mut self, view: &View<'_>, halt: &Halt) -> Flow {
        self.as_mut().map_or(Flow::Run, |o| o.halted(view, halt))
    }
    fn trapped(&mut self, machine: &mut Trapped<'_>) -> Resume {
        self.as_mut().map_or(Resume::Run, |o| o.trapped(machine))
    }
    fn disk(&mut self, view: &View<'_>, io: &DiskIo<'_>) {
        if let Some(o) = self.as_mut() {
            o.disk(view, io)
        }
    }
    fn page(&mut self, view: &View<'_>, event: &PageEvent<'_>) {
        if let Some(o) = self.as_mut() {
            o.page(view, event)
        }
    }
    fn watches_queues(&self) -> bool {
        self.as_ref().is_some_and(Observer::watches_queues)
    }
    fn queue(&mut self, view: &View<'_>, event: &QueueEvent) {
        if let Some(o) = self.as_mut() {
            o.queue(view, event)
        }
    }
    fn task(&mut self, view: &View<'_>, tde: Tde, what: &dyn Fn() -> String) {
        if let Some(o) = self.as_mut() {
            o.task(view, tde, what)
        }
    }
    fn wait(&mut self, view: &View<'_>, waiting: &Waiting<'_>) {
        if let Some(o) = self.as_mut() {
            o.wait(view, waiting)
        }
    }
    fn dequeued(&mut self, view: &View<'_>, tde: Tde, queue: RealAddress) {
        if let Some(o) = self.as_mut() {
            o.dequeued(view, tde, queue)
        }
    }
    fn wake(&mut self, view: &View<'_>, tde: Tde, by: Wake) {
        if let Some(o) = self.as_mut() {
            o.wake(view, tde, by)
        }
    }
    fn traffic(&mut self, view: &View<'_>, traffic: &Traffic) {
        if let Some(o) = self.as_mut() {
            o.traffic(view, traffic)
        }
    }
    fn dispatch(&mut self, view: &View<'_>, from: Option<Tde>, to: Option<Tde>, why: &str) {
        if let Some(o) = self.as_mut() {
            o.dispatch(view, from, to, why)
        }
    }
    fn request_end(&mut self, view: &View<'_>, end: &RequestEnd) {
        if let Some(o) = self.as_mut() {
            o.request_end(view, end)
        }
    }
    fn timer_armed(&mut self, view: &View<'_>, timer: Timer) {
        if let Some(o) = self.as_mut() {
            o.timer_armed(view, timer)
        }
    }
    fn watches_holds(&self) -> bool {
        self.as_ref().is_some_and(Observer::watches_holds)
    }
    fn hold(&mut self, view: &View<'_>, event: &HoldEvent<'_>) {
        if let Some(o) = self.as_mut() {
            o.hold(view, event)
        }
    }
    fn notes(&mut self) -> Vec<String> {
        self.as_mut().map_or_else(Vec::new, Observer::notes)
    }
    fn report(&self, view: &View<'_>) -> Vec<String> {
        self.as_ref().map_or_else(Vec::new, |o| o.report(view))
    }
}

impl<A: Observer, B: Observer> Observer for (A, B) {
    fn before(&mut self, view: &View<'_>, at: VirtualAddress) -> Flow {
        let a = self.0.before(view, at);
        a.and(self.1.before(view, at))
    }
    fn executing(&mut self, view: &View<'_>, insn: &Instruction<'_>) {
        self.0.executing(view, insn);
        self.1.executing(view, insn);
    }
    fn retired(&mut self, view: &View<'_>, insn: &Instruction<'_>) -> Flow {
        let a = self.0.retired(view, insn);
        a.and(self.1.retired(view, insn))
    }
    fn watches_reads(&self) -> bool {
        self.0.watches_reads() || self.1.watches_reads()
    }
    fn read(&mut self, view: &View<'_>, read: &Read<'_>) {
        self.0.read(view, read);
        self.1.read(view, read);
    }
    fn watches_stores(&self) -> bool {
        self.0.watches_stores() || self.1.watches_stores()
    }
    fn store(&mut self, view: &View<'_>, store: &Store<'_>) {
        self.0.store(view, store);
        self.1.store(view, store);
    }
    fn tag(&mut self, view: &View<'_>, tag: &Tag) {
        self.0.tag(view, tag);
        self.1.tag(view, tag);
    }
    fn exception(&mut self, view: &View<'_>, exception: &Exception<'_>) -> Flow {
        let a = self.0.exception(view, exception);
        a.and(self.1.exception(view, exception))
    }
    fn idle(&mut self, view: &View<'_>) -> Flow {
        let a = self.0.idle(view);
        a.and(self.1.idle(view))
    }
    fn halted(&mut self, view: &View<'_>, halt: &Halt) -> Flow {
        let a = self.0.halted(view, halt);
        a.and(self.1.halted(view, halt))
    }
    fn trapped(&mut self, machine: &mut Trapped<'_>) -> Resume {
        let a = self.0.trapped(machine);
        a.and(self.1.trapped(machine))
    }
    fn disk(&mut self, view: &View<'_>, io: &DiskIo<'_>) {
        self.0.disk(view, io);
        self.1.disk(view, io);
    }
    fn page(&mut self, view: &View<'_>, event: &PageEvent<'_>) {
        self.0.page(view, event);
        self.1.page(view, event);
    }
    fn watches_queues(&self) -> bool {
        self.0.watches_queues() || self.1.watches_queues()
    }
    fn queue(&mut self, view: &View<'_>, event: &QueueEvent) {
        self.0.queue(view, event);
        self.1.queue(view, event);
    }
    fn task(&mut self, view: &View<'_>, tde: Tde, what: &dyn Fn() -> String) {
        self.0.task(view, tde, what);
        self.1.task(view, tde, what);
    }
    fn wait(&mut self, view: &View<'_>, waiting: &Waiting<'_>) {
        self.0.wait(view, waiting);
        self.1.wait(view, waiting);
    }
    fn dequeued(&mut self, view: &View<'_>, tde: Tde, queue: RealAddress) {
        self.0.dequeued(view, tde, queue);
        self.1.dequeued(view, tde, queue);
    }
    fn wake(&mut self, view: &View<'_>, tde: Tde, by: Wake) {
        self.0.wake(view, tde, by);
        self.1.wake(view, tde, by);
    }
    fn traffic(&mut self, view: &View<'_>, traffic: &Traffic) {
        self.0.traffic(view, traffic);
        self.1.traffic(view, traffic);
    }
    fn dispatch(&mut self, view: &View<'_>, from: Option<Tde>, to: Option<Tde>, why: &str) {
        self.0.dispatch(view, from, to, why);
        self.1.dispatch(view, from, to, why);
    }
    fn request_end(&mut self, view: &View<'_>, end: &RequestEnd) {
        self.0.request_end(view, end);
        self.1.request_end(view, end);
    }
    fn timer_armed(&mut self, view: &View<'_>, timer: Timer) {
        self.0.timer_armed(view, timer);
        self.1.timer_armed(view, timer);
    }
    fn watches_holds(&self) -> bool {
        self.0.watches_holds() || self.1.watches_holds()
    }
    fn hold(&mut self, view: &View<'_>, event: &HoldEvent<'_>) {
        self.0.hold(view, event);
        self.1.hold(view, event);
    }
    fn notes(&mut self) -> Vec<String> {
        let mut v = self.0.notes();
        v.extend(self.1.notes());
        v
    }
    fn report(&self, view: &View<'_>) -> Vec<String> {
        let mut v = self.0.report(view);
        v.extend(self.1.report(view));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_outweighs_a_pause_and_a_pause_running_on() {
        let stop = Flow::Stop(StopReason::Quit);
        assert_eq!(Flow::Run.and(Flow::Trap), Flow::Trap);
        assert_eq!(Flow::Trap.and(stop), stop);
        assert_eq!(stop.and(Flow::Run), stop);
        assert_eq!(Flow::Run.and(Flow::Run), Flow::Run);
        assert_eq!(Resume::Retry.and(Resume::Quit), Resume::Quit);
        assert_eq!(Resume::Run.and(Resume::Retry), Resume::Retry);
    }
}
