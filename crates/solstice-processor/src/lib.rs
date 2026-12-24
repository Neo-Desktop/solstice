//! solstice-processor: the processor as the machine sees it.
//!
//! The machine around a processor -- the bus and its DMA into main store, the scheduler's
//! deadlines, the service processor, the observers and the system's commands -- needs only a
//! few things of it: run a budget of steps and say why it stopped, count the steps, hold main
//! store and its tags, keep a clock, take the machine's deadline and stop request, translate an
//! address for the bus and the narration, disassemble, and save and restore its state.
//! [`Processor`] is that, and nothing of any one instruction set: a PowerPC AS processor
//! (`solstice-cpu-ppcas`) implements it, and so can another.
//!
//! What is particular to one processor -- its registers, how it takes an interrupt, what it
//! counts as idle -- stays on the implementing type, and so do the associated types the trait
//! names for it ([`Processor::Trap`], [`Processor::Event`]).
//!
//! The hot path is not here: a machine holds its processor as a concrete type, or as a type
//! parameter `P: Processor`, never as a trait object, so [`Processor::run`] is a direct call
//! the compiler inlines.
//!
//! This crate depends on nothing, so any interpreter can implement the trait without taking
//! on the machine.
//!
//! # Layout
//!
//! * [`Processor`] -- the trait
//! * [`Exit`] -- why a run returned
//! * [`RealStore`], [`TagStore`], [`ProcessorClock`], [`HostMailbox`] -- the parts the machine
//!   reaches through it
//! * [`MachineModel`], [`Verdict`], [`StatePart`] -- what is particular to one processor family's
//!   machine: its traps, its external line, its instruments
//! * [`loss`] -- why a tag was lost, as the tag store's ledger records it
//! * [`Style`] -- the disassembly's mnemonics
//! * [`BUDGET_ALWAYS`], [`BUDGET_EVERY`] -- the callout budgets of a site that never runs out

/// A hot site's callout budget that never runs out.
pub const BUDGET_ALWAYS: u32 = u32::MAX;

/// An OBSERVATION site's budget that never runs out: like [`BUDGET_ALWAYS`] it is never
/// spent, but it is not the machine's mark, so the machine's own arming and retiring, which act
/// only on [`BUDGET_ALWAYS`], leave it alone.
pub const BUDGET_EVERY: u32 = u32::MAX - 1;

/// Why a processor's run returned to the machine.  `T` is the processor's trap
/// ([`Processor::Trap`]).
#[derive(Debug, Clone)]
pub enum Exit<T> {
    /// The step budget was spent.
    Done,
    /// The machine asked to stop ([`HostMailbox::request_stop`]); nothing further executed.
    Stopped,
    /// The machine's code hook must run for the instruction at effective address `ea`, fetched
    /// from real address `real`.  The instruction has NOT executed.
    Callout { ea: u64, real: u64 },
    /// A trap the machine must service; the instruction did not complete.
    Trapped(T),
    /// The processor recognised its own idle: the machine serves it until the processor's clock
    /// ([`ProcessorClock::time`]) reaches `deadline`.  The program counter is `pc`, whose
    /// instruction has NOT executed.  (PowerPC AS: the hint-spin idle loop.)
    Idle { pc: u64, deadline: u64 },
}

/// Main store's extents: the RAM's length at real 0, and each further region `(lo, hi)`.
pub type StoreExtents = (u64, Vec<(u64, u64)>);

/// A real address no storage answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unmapped {
    /// The first unmapped address the access touched.
    pub addr: u64,
}

/// Main store: bytes at real addresses.  Reads and writes here are the machine's and its
/// devices', not the processor's: they translate nothing and set no tag (a write's tag loss is
/// the processor's, [`Processor::foreign_wrote`]).
///
/// (Named for what it is reached by, a real address: `solstice-system`'s `MainStore` is the host's
/// mapping of an IPL's main store, and an interpreter's own store type may well be called that.)
pub trait RealStore {
    /// The bytes of RAM at real address 0.
    fn ram_size(&self) -> u64;
    /// Read `into.len()` bytes at real `real`.
    fn read(&self, real: u64, into: &mut [u8]) -> Result<(), Unmapped>;
    /// Write `from` at real `real`.
    fn write(&mut self, real: u64, from: &[u8]) -> Result<(), Unmapped>;
}

/// Why a quadword's tag was lost: the cause codes the tag store's ledger records.
pub mod loss {
    /// An ordinary guest store (any width but a store of a whole tagged quadword).
    pub const STORE: u8 = 1;
    /// A store of a whole quadword that leaves it untagged (PowerPC AS: `stq` with
    /// `XER[43] = 0`).
    pub const UNTAGGED_QUADWORD: u8 = 2;
    /// A device writing into storage.
    pub const DMA: u8 = 3;
    /// The machine placing objects into storage.
    pub const PLACER: u8 = 4;
    /// Any other host write.
    pub const HOST: u8 = 5;
    /// A host debugger's write (write access).
    pub const DEBUGGER: u8 = 6;
}

/// Why a quadword lost its tag, when, and from where: `(cause` ([`loss`])`, step, storing
/// instruction's real address or 0)`.
pub type Loss = (u8, u64, u64);

/// The tag store: one bit per quadword (16 bytes) of real storage, and the ledger of losses.
pub trait TagStore {
    /// Whether the quadword at real `real` is tagged.
    fn tagged(&self, real: u64) -> bool;
    /// `(quadwords covered, quadwords tagged now)`.
    fn census(&self) -> (u64, u64);
    /// The quadword at `real`: tagged now, its last loss when the ledger is kept, and the last
    /// host write to its page as `(step, source)`.
    fn provenance(&self, real: u64) -> (bool, Option<Loss>, Option<(u64, u8)>);
}

/// The processor's clock, a function of the step count so a run reproduces step for step.
///
/// Its time is what the steps are worth plus what the machine added ([`ProcessorClock::added`]):
/// the machine moves time only by raising that addend (an idle served, the host clock, the
/// guest's own epoch), never by lowering it, so no deadline the guest holds runs backwards.  The
/// machine's scheduler runs in steps; a deadline in the processor's time comes back to it as the
/// first step at which the clock reaches it ([`ProcessorClock::step_reaching`]).  The arithmetic
/// is the processor's: the machine never divides a step count itself.
pub trait ProcessorClock {
    /// The processor's own time at `steps` (PowerPC AS: the time base).
    fn time(&self, steps: u64) -> u64;
    /// The time of day at `steps`, in the processor's time-of-day units.
    fn time_of_day(&self, steps: u64) -> u64;
    /// The time the machine added beyond what the steps are worth (PowerPC AS: the time base's
    /// addend).  `time(steps) - added()` is what the steps alone are worth.
    fn added(&self) -> u64;
    /// Make the added time `to`.  The machine only ever raises it.
    fn set_added(&mut self, to: u64);
    /// The first step at which the clock reads `time` or later, with what is added as it stands:
    /// the step the machine's scheduler looks at for a deadline in the processor's time.  At or
    /// before the steps already retired (or negative) means "due now".
    fn step_reaching(&self, time: i128) -> i64;
    /// How much time `steps` steps are worth, rounded up (a wait of any steps is at least the
    /// tick it ends in); negative distances round toward zero from below.
    fn time_in(&self, steps: i128) -> i128;
    /// When the processor's own timer next falls due, in its time, if it counts this time and is
    /// armed (PowerPC AS: the decrementer's expiry, when it counts time-base ticks).  An idle the
    /// machine serves ends no later.
    fn timer_due(&self) -> Option<u64>;
    /// The host's time, in the processor's time units, as the machine reads it under the host
    /// clock: at its service tick and after each nap.  A processor whose clock follows the host
    /// directly (IMPI: the time of day keeps within its lead of this and never falls below it)
    /// takes it here; one paced by the added time (PowerPC AS) leaves it alone.
    fn host_time(&mut self, _now: u64) {}
    /// Whether this clock follows the host's time itself ([`ProcessorClock::host_time`]): then
    /// the host's time reaches it only that way, and the machine's raise of the added time to
    /// the wall (the time base's rule, anchored at its own first tick) does not apply.
    fn follows_host(&self) -> bool {
        false
    }
}

/// Where the machine leaves word for the run loop: the step at which the processor calls out
/// to it, and a stop request.  Both are read at instruction boundaries only.
pub trait HostMailbox {
    /// The step at which the processor calls out to the machine.
    fn deadline(&self) -> u64;
    /// Call out at step `at` if that is sooner than the deadline already set.
    fn lower_deadline(&mut self, at: u64);
    /// Return from the run at the next instruction boundary without executing it.
    fn request_stop(&mut self);
    /// A stop has been asked and not yet taken.
    fn stop_requested(&self) -> bool;
    /// Forget a stop asked and not taken (a run starts clean).
    fn clear_stop(&mut self);
    /// Call out at step `at`, sooner or later than the deadline set (the machine's scheduler).
    fn set_deadline(&mut self, at: u64);
    /// Why the processor last called out: the first of its tests that fired (PowerPC AS:
    /// `deadline`, `hot_real`, `hot_ea`, `hot_prev`, `hot_prev_hot`, `ext_armed`, `trace_all`,
    /// `trace_r1`).  `deadline` and `ext_armed` are the machine's; the rest are instruments'.
    fn reason(&self) -> &'static str;
}

/// Which mnemonics a disassembly uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// The architecture's simplified mnemonics where one names exactly the instruction.
    Simplified,
    /// The basic mnemonic and every operand.
    Architected,
}

/// A processor as the machine drives it.
///
/// The machine runs it in laps ([`Processor::run`]) and services what each lap returns; between
/// laps it reaches main store, the tags, the clock and the host mailbox through the accessors,
/// and posts what the hardware around the processor raises ([`Processor::post`]).
pub trait Processor {
    /// How a step ends when the instruction did not simply complete, as the machine services it
    /// (PowerPC AS: `solstice_cpu_ppcas::Trap`).
    type Trap;
    /// What the machine posts to the processor (PowerPC AS: an interrupt and the address its
    /// save/restore register receives).
    type Event;
    /// Main store.
    type Store: RealStore;
    /// The tag store.
    type Tags: TagStore;
    /// The clock.
    type Clock: ProcessorClock;
    /// The host mailbox.
    type Host: HostMailbox;
    /// The state file's writer, reader (over a borrowed file) and refusal, which are the
    /// machine's: this crate names no format.
    type StateWriter: ?Sized;
    type StateReader<'a>: ?Sized;
    type StateError;

    /// Run until the machine is needed: up to `budget` steps, or until a callout, a stop
    /// request, a trap or a recognised idle.
    fn run(&mut self, budget: u64) -> Exit<Self::Trap>;
    /// The steps retired since reset.
    fn steps(&self) -> u64;
    /// The effective address of the next instruction.
    fn pc(&self) -> u64;
    /// Continue at effective address `pc`.
    fn set_pc(&mut self, pc: u64);

    /// Main store.
    fn store(&self) -> &Self::Store;
    fn store_mut(&mut self) -> &mut Self::Store;
    /// Something other than the processor wrote real `[real, real + len)` (a device's DMA, the
    /// machine placing an object): forget any translation the write may have changed and clear
    /// the tags it covers, charging the loss to `source` ([`loss`]).  Returns how many tagged
    /// quadwords were cleared.  The writer writes main store itself.
    fn foreign_wrote(&mut self, real: u64, len: u64, source: u8) -> u64;
    /// The tag store.
    fn tags(&self) -> &Self::Tags;
    /// The clock.
    fn clock(&self) -> &Self::Clock;
    fn clock_mut(&mut self) -> &mut Self::Clock;
    /// The host mailbox.
    fn host(&self) -> &Self::Host;
    fn host_mut(&mut self) -> &mut Self::Host;

    /// The machine posts `ev`; the processor decides when it takes effect.
    fn post(&mut self, ev: Self::Event);

    /// The real address effective address `ea` names now, if it is mapped: a fresh search that
    /// changes nothing, for the bus bridge and the narration.
    fn probe_real(&self, ea: u64) -> Option<u64>;

    /// The instruction at the start of `code`, at effective address `at`, as text, and the bytes
    /// it takes; `None` when `code` is shorter than an instruction.
    fn disassemble(code: &[u8], at: u64, style: Style) -> Option<(String, usize)>;

    /// The version of the state [`Processor::save_state`] writes.
    const STATE_VERSION: u16 = 1;
    /// Every version of it [`Processor::load_state_at`] reads.
    const STATE_VERSIONS_READ: &'static [u16] = &[1];

    /// The processor's state, all but main store.
    fn save_state(&self, w: &mut Self::StateWriter);
    /// The processor's state as version `version` (one of [`Processor::STATE_VERSIONS_READ`])
    /// laid it out: a state read at an earlier version is saved again as it was read.
    fn save_state_at(&self, w: &mut Self::StateWriter, version: u16) {
        let _ = version;
        self.save_state(w)
    }
    /// The state [`Processor::save_state`] wrote, read over this processor.
    fn load_state(&mut self, r: &mut Self::StateReader<'_>) -> Result<(), Self::StateError>;
    /// The state [`Processor::save_state`] wrote at `version`, one of
    /// [`Processor::STATE_VERSIONS_READ`].
    fn load_state_at(&mut self, r: &mut Self::StateReader<'_>, version: u16) -> Result<(), Self::StateError> {
        let _ = version;
        self.load_state(r)
    }
    /// Main store's state: its extents and what they hold.
    fn save_store(&self, w: &mut Self::StateWriter);
    /// The store [`Processor::save_store`] wrote, read over this processor's (built with the
    /// same extents: [`Processor::saved_store`]).
    fn load_store(&mut self, r: &mut Self::StateReader<'_>) -> Result<(), Self::StateError>;
    /// The extents a saved main store had, for the machine's builder to attach before
    /// [`Processor::load_store`].
    fn saved_store(r: &mut Self::StateReader<'_>) -> Result<StoreExtents, Self::StateError>;
}

/// What the machine does with a trap once the model has decided ([`MachineModel::on_trap`]).
/// `R` is the model's record of a trap ([`MachineModel::Record`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict<R> {
    /// Answered in place, or delivered to the guest: the lap goes on.
    Resume,
    /// Delivered to the guest, with a diagnostic record the system retains before the lap
    /// resumes. Unlike `HandBack`, this does not end the run.
    Delivered(R),
    /// The guest asks to idle until the processor's clock reads `until`: the machine serves it
    /// as it serves the processor's own idle ([`Exit::Idle`]), tells the model
    /// ([`MachineModel::idle_served`]), and the lap goes on.
    Idle { until: u64 },
    /// A store into the I/O bus's register window: `value`, `size` bytes, at `ea`, by the
    /// instruction at effective address `pc` fetched from real `origin`, which the model has
    /// already completed.  The machine hands it to the bus; the lap goes on unless the bus left
    /// events the system must read, which cross as the model's record
    /// ([`MachineModel::bus_crossing`]).
    BusStore { pc: u64, origin: u64, ea: u64, value: u64, size: u8 },
    /// Not the machine's to service: the run returns to the system with this record.
    HandBack(R),
}

/// Where in the machine's own state section the model's state is written
/// ([`MachineModel::save_part`]): the section's layout is older than the model, and a saved
/// machine reads back byte for byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatePart {
    /// First in the section, before the external line.
    Head,
    /// After the external line's presentation model.
    AfterLine,
    /// After the bus link and the external sources' provenance.
    AfterLink,
}

/// What is particular to one processor family's machine: how its traps are classified, decided
/// and delivered, what it services in place, how the external line is presented to it, and what
/// its instruments hold.  The machine (`solstice-machine`) runs the laps, the bus, the service
/// processor, the scheduler and the idle service over any `P: Processor`, and asks its model
/// at these crossings; the model holds its own ledgers and declarations.
///
/// The machine holds its model as a type parameter beside the processor, so every hook is a
/// direct call; none is on the processor's step loop.
///
/// A model DECIDES and COMPOSES, and performs only what is the processor's own (a delivery, a
/// register written by a service): what is the machine's -- the bus, the idle service, the
/// scheduler, the stop -- it asks for in its [`Verdict`].
pub trait MachineModel<P: Processor> {
    /// A trap recorded for the system, whether delivered or handed back.
    type Record;

    /// The processor trapped (`Exit::Trapped`): classify the trap, decide the policy, and
    /// deliver it, service it in place, or hand it back.  `position` is where the processor last
    /// crossed to the machine, `(effective, real)` of the instruction: the model moves it when
    /// this crossing is one the system sees.
    fn on_trap(&mut self, cpu: &mut P, trap: P::Trap, position: &mut Option<(u64, u64)>) -> Verdict<Self::Record>;

    /// The idle a [`Verdict::Idle`] asked for was served; `counted` is false when the bus's
    /// owed completion answered it instead (no time was given).
    fn idle_served(&mut self, counted: bool);

    /// The bus left events after a [`Verdict::BusStore`] by the instruction at `pc`: the record
    /// the run returns with, so the system reads them before the lap goes on.
    fn bus_crossing(&mut self, cpu: &P, pc: u64, position: &mut Option<(u64, u64)>) -> Self::Record;

    /// The bus set `bits` in a register of its window that the guest reads at effective
    /// address `ea` and the model answers (PowerPC AS: the bus status register, which the
    /// direct-store service keeps).  A model that answers no bus register ignores it.
    fn bus_register_set(&mut self, _ea: u64, _bits: u64) {}

    /// Whether the processor takes an external interrupt now, and the status word the delivery
    /// ledger records with one (PowerPC AS: `MSR[EE]`, and the MSR).
    fn line_open(&self, cpu: &P) -> (bool, u64);

    /// The external line is presented at the instruction at `at`, which has not executed: the
    /// processor takes it (PowerPC AS: the external interrupt, `SRR0` = `at`).  The machine
    /// ends the lap after.
    fn external_line(&mut self, cpu: &mut P, at: u64);

    /// Whether the callout at `ea` (fetched from real `real`) is one the processor's
    /// instruments armed -- a site, a stream, the instruction after a hot one -- so the system
    /// holds it, rather than the machine's own deadline or line.
    fn instrumented(&self, cpu: &P, ea: u64, real: u64) -> bool;

    /// The doubleword the guest keeps at effective address `ea`, read as a host probe does (no
    /// state changed): `None` when the processor is not translating now, `Some(None)` when
    /// `ea` does not translate.  (The epoch mirror's poll.)
    fn guest_u64(&self, cpu: &P, ea: u64) -> Option<Option<u64>>;

    /// The model's state at `part` of the machine's state section.
    fn save_part(&self, w: &mut P::StateWriter, part: StatePart);
    /// The state [`MachineModel::save_part`] wrote at `part`.
    fn load_part(&mut self, r: &mut P::StateReader<'_>, part: StatePart) -> Result<(), P::StateError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A processor of nothing but a step counter: the trait is implementable without the
    /// machine, and the generic run loop a machine writes over it is plain code.
    #[derive(Default)]
    struct Counter {
        steps: u64,
        bytes: Vec<u8>,
        deadline: u64,
        stop: bool,
        posted: Vec<u32>,
        added: u64,
    }

    impl RealStore for Counter {
        fn ram_size(&self) -> u64 {
            self.bytes.len() as u64
        }
        fn read(&self, real: u64, into: &mut [u8]) -> Result<(), Unmapped> {
            let s = self.bytes.get(real as usize..real as usize + into.len()).ok_or(Unmapped { addr: real })?;
            into.copy_from_slice(s);
            Ok(())
        }
        fn write(&mut self, real: u64, from: &[u8]) -> Result<(), Unmapped> {
            let s = self.bytes.get_mut(real as usize..real as usize + from.len()).ok_or(Unmapped { addr: real })?;
            s.copy_from_slice(from);
            Ok(())
        }
    }

    impl TagStore for Counter {
        fn tagged(&self, _real: u64) -> bool {
            false
        }
        fn census(&self) -> (u64, u64) {
            (self.bytes.len() as u64 / 16, 0)
        }
        fn provenance(&self, _real: u64) -> (bool, Option<Loss>, Option<(u64, u8)>) {
            (false, None, None)
        }
    }

    impl ProcessorClock for Counter {
        fn time(&self, steps: u64) -> u64 {
            steps + self.added
        }
        fn time_of_day(&self, steps: u64) -> u64 {
            steps
        }
        fn added(&self) -> u64 {
            self.added
        }
        fn set_added(&mut self, to: u64) {
            self.added = to;
        }
        fn step_reaching(&self, time: i128) -> i64 {
            (time - self.added as i128) as i64
        }
        fn time_in(&self, steps: i128) -> i128 {
            steps
        }
        fn timer_due(&self) -> Option<u64> {
            None
        }
    }

    impl HostMailbox for Counter {
        fn deadline(&self) -> u64 {
            self.deadline
        }
        fn lower_deadline(&mut self, at: u64) {
            self.deadline = self.deadline.min(at);
        }
        fn request_stop(&mut self) {
            self.stop = true;
        }
        fn stop_requested(&self) -> bool {
            self.stop
        }
        fn clear_stop(&mut self) {
            self.stop = false;
        }
        fn set_deadline(&mut self, at: u64) {
            self.deadline = at;
        }
        fn reason(&self) -> &'static str {
            "deadline"
        }
    }

    impl Processor for Counter {
        type Trap = ();
        type Event = u32;
        type Store = Counter;
        type Tags = Counter;
        type Clock = Counter;
        type Host = Counter;
        type StateWriter = Vec<u8>;
        type StateReader<'a> = [u8];
        type StateError = ();

        fn run(&mut self, budget: u64) -> Exit<()> {
            if std::mem::take(&mut self.stop) {
                return Exit::Stopped;
            }
            let end = self.steps + budget;
            if self.deadline <= end {
                self.steps = self.steps.max(self.deadline);
                self.deadline = u64::MAX;
                return Exit::Callout { ea: self.steps, real: self.steps };
            }
            self.steps = end;
            Exit::Done
        }
        fn steps(&self) -> u64 {
            self.steps
        }
        fn pc(&self) -> u64 {
            self.steps
        }
        fn set_pc(&mut self, pc: u64) {
            self.steps = pc;
        }
        fn store(&self) -> &Counter {
            self
        }
        fn store_mut(&mut self) -> &mut Counter {
            self
        }
        fn foreign_wrote(&mut self, _real: u64, _len: u64, _source: u8) -> u64 {
            0
        }
        fn tags(&self) -> &Counter {
            self
        }
        fn clock(&self) -> &Counter {
            self
        }
        fn clock_mut(&mut self) -> &mut Counter {
            self
        }
        fn host(&self) -> &Counter {
            self
        }
        fn host_mut(&mut self) -> &mut Counter {
            self
        }
        fn post(&mut self, ev: u32) {
            self.posted.push(ev);
        }
        fn probe_real(&self, ea: u64) -> Option<u64> {
            (ea < self.bytes.len() as u64).then_some(ea)
        }
        fn disassemble(code: &[u8], at: u64, _style: Style) -> Option<(String, usize)> {
            code.first().map(|b| (format!("{at:x}: byte {b:02x}"), 1))
        }
        fn save_state(&self, w: &mut Vec<u8>) {
            w.extend_from_slice(&self.steps.to_be_bytes());
        }
        fn load_state(&mut self, r: &mut [u8]) -> Result<(), ()> {
            self.steps = u64::from_be_bytes(r.get(..8).ok_or(())?.try_into().map_err(|_| ())?);
            Ok(())
        }
        fn save_store(&self, w: &mut Vec<u8>) {
            w.extend_from_slice(&self.bytes);
        }
        fn load_store(&mut self, r: &mut [u8]) -> Result<(), ()> {
            self.bytes = r.to_vec();
            Ok(())
        }
        fn saved_store(r: &mut [u8]) -> Result<StoreExtents, ()> {
            Ok((r.len() as u64, Vec::new()))
        }
    }

    /// A model for the counter: a trap is a request to idle that many steps, delivered as an
    /// event when the line is open; nothing is handed back.
    #[derive(Default)]
    struct Model {
        idles: u32,
        line: bool,
    }

    impl MachineModel<Counter> for Model {
        type Record = String;
        fn on_trap(&mut self, cpu: &mut Counter, _trap: (), position: &mut Option<(u64, u64)>) -> Verdict<String> {
            *position = Some((cpu.pc(), cpu.pc()));
            Verdict::Idle { until: cpu.clock().time(cpu.steps()) + 10 }
        }
        fn idle_served(&mut self, counted: bool) {
            self.idles += counted as u32;
        }
        fn bus_crossing(&mut self, _cpu: &Counter, pc: u64, _position: &mut Option<(u64, u64)>) -> String {
            format!("bus at {pc}")
        }
        fn line_open(&self, _cpu: &Counter) -> (bool, u64) {
            (self.line, 0)
        }
        fn external_line(&mut self, cpu: &mut Counter, at: u64) {
            cpu.post(at as u32);
        }
        fn instrumented(&self, _cpu: &Counter, _ea: u64, _real: u64) -> bool {
            false
        }
        fn guest_u64(&self, _cpu: &Counter, _ea: u64) -> Option<Option<u64>> {
            None
        }
        fn save_part(&self, w: &mut Vec<u8>, part: StatePart) {
            if part == StatePart::Head {
                w.push(self.idles as u8);
            }
        }
        fn load_part(&mut self, r: &mut [u8], part: StatePart) -> Result<(), ()> {
            if part == StatePart::Head {
                self.idles = *r.first().ok_or(())? as u32;
            }
            Ok(())
        }
    }

    #[test]
    fn a_model_decides_and_the_processor_performs() {
        let mut c = Counter { bytes: vec![0; 64], steps: 5, ..Counter::default() };
        let mut m = Model::default();
        let mut at = None;
        assert_eq!(m.on_trap(&mut c, (), &mut at), Verdict::Idle { until: 15 });
        assert_eq!(at, Some((5, 5)));
        c.clock_mut().set_added(10);
        assert_eq!(c.clock().step_reaching(15), 5, "a deadline comes back as a step");
        m.idle_served(true);
        m.line = true;
        assert_eq!(m.line_open(&c), (true, 0));
        m.external_line(&mut c, 7);
        assert_eq!(c.posted, [7]);
        let mut w = Vec::new();
        m.save_part(&mut w, StatePart::Head);
        m.save_part(&mut w, StatePart::AfterLink);
        let mut back = Model::default();
        back.load_part(&mut w[..], StatePart::Head).unwrap();
        assert_eq!(back.idles, 1);
    }

    /// A machine's lap over any processor: run to the budget, answering callouts.
    fn laps<P: Processor>(p: &mut P, budget: u64) -> (u64, u32) {
        let begin = p.steps();
        let mut callouts = 0;
        loop {
            let left = budget.saturating_sub(p.steps() - begin);
            match p.run(left) {
                Exit::Callout { .. } => callouts += 1,
                _ => return (p.steps() - begin, callouts),
            }
        }
    }

    #[test]
    fn a_generic_lap_runs_the_budget_and_takes_the_callout() {
        let mut c = Counter { bytes: vec![0; 64], deadline: 40, ..Counter::default() };
        assert_eq!(laps(&mut c, 100), (100, 1));
        c.host_mut().lower_deadline(150);
        c.host_mut().lower_deadline(400);
        assert_eq!(c.host().deadline(), 150, "a later deadline does not raise an earlier one");
        c.host_mut().request_stop();
        assert!(matches!(c.run(10), Exit::Stopped));
        assert!(!c.host().stop_requested(), "a stop is taken once");
    }

    #[test]
    fn the_parts_are_reached_through_the_trait() {
        let mut c = Counter { bytes: vec![0; 64], ..Counter::default() };
        c.store_mut().write(8, &[1, 2, 3]).unwrap();
        let mut b = [0; 3];
        c.store().read(8, &mut b).unwrap();
        assert_eq!(b, [1, 2, 3]);
        assert_eq!(c.store_mut().write(62, &[0; 4]), Err(Unmapped { addr: 62 }));
        assert_eq!(c.tags().census(), (4, 0));
        assert_eq!(c.clock().time(7), 7);
        assert_eq!(c.probe_real(70), None);
        c.post(5);
        assert_eq!(c.posted, [5]);
        assert_eq!(Counter::disassemble(&[0xAB], 0x10, Style::Simplified), Some(("10: byte ab".to_string(), 1)));
        assert_eq!(Counter::disassemble(&[], 0x10, Style::Simplified), None);
        let mut w = Vec::new();
        c.steps = 77;
        c.save_state(&mut w);
        c.steps = 0;
        c.load_state(&mut w[..]).unwrap();
        assert_eq!(c.steps(), 77);
    }
}
