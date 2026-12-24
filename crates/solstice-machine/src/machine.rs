//! The assembled machine: the processor, the bus under it, the service processor, the
//! interrupt-presentation controller, the clock and the scheduler, as one object a system runs.
//!
//! The machine is generic over its processor, `P: Processor`, and over what is particular to
//! that processor family's machine, `M: MachineModel<P>` (both `solstice_processor`): how a trap
//! is classified, decided and delivered, what is serviced in place, how the external line is
//! presented, what the instruments hold.  The machine runs the laps and asks its model at each
//! crossing; both are type parameters, so every call is direct.  A processor family's own
//! methods on its machine -- its registers by name, its translation, its instruments -- are its
//! crate's (`solstice-machine-ppcas` for the PowerPC AS machine), over [`Machine::processor`]
//! and [`Machine::model`].
//!
//! The parts are plain fields and a method that changes one takes `&mut self`.  `run` borrows
//! the system (`Callouts`) for the lap and hands it `&mut Machine` at every crossing, so the
//! system's callout re-enters the machine (registers, `write_real`, `request_stop`, the ladder)
//! through the reference it is handed and nothing else holds the machine meanwhile; the
//! processor's own run has returned before any crossing.  Three parts stay shared
//! (`pres`, `ext_armed`, `ext_native`): the interrupt controller's register block is served
//! from inside the processor's run (the PowerPC AS processor's MMIO dispatch), with the processor
//! borrowed, and reaches the controller through its `Rc`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use solstice_formats::state::{Reader, StateError, Writer};
use solstice_processor::{Exit, HostMailbox, MachineModel, Processor, ProcessorClock, RealStore, StatePart, Verdict};

use solstice_sp::{AckReply, Answer, CeMessage, ClockFields, Panel, PowerRequest, Reason, ServiceProcessor, SpCounters, SpDeclaration};

pub use crate::busbridge::{BusSample, StorageActivity};
use crate::busbridge::{BusBridge, DeclaredResource, DiskAttach, StorageRefusal};
use crate::icp::DeliveryRow;
use crate::error::{MachineError, MachineResult};

/// What the machine asks of the system while a lap runs (`run` borrows the system for the
/// lap): the callout, and the periodic work the scheduler hands it.  `P` and `M` are the
/// machine's processor and model.
pub trait Callouts<P, M> {
    /// The processor stopped before the instruction at `ea` (fetched from `real`) because
    /// `reason` fired -- `deadline`, `hot_real`, `hot_ea`, `hot_prev`, `hot_prev_hot`,
    /// `ext_armed`, `trace_all` or `trace_r1` -- with `retired` instructions retired.  The
    /// system may read and write registers and storage, move the PC (the instruction is then
    /// not executed), run the machine's ladder (`service`) and call `request_stop`.  An error
    /// it returns propagates out of `run` with the machine stopped where it stood.
    fn callout(&mut self, m: &mut Machine<P, M>, ea: u64, real: u64, reason: &str, retired: u64) -> MachineResult<()>;
    /// The system's periodic work at a deadline, `mask` being the `sched::work` bits due (1
    /// the operator's records, 2 the bus's events, 4 the heartbeat, 8 the stall window, 32 a
    /// registered deadline, 64 the service tick) for the instruction at `ea` (fetched from
    /// `real`); `redirected` = the external line vectored the guest at this deadline.
    fn work(&mut self, m: &mut Machine<P, M>, mask: u32, ea: u64, real: u64, redirected: bool) -> MachineResult<()>;
    /// A model delivered an interrupt whose record the system must retain before execution
    /// resumes. The record's meaning belongs to the processor family's model.
    fn delivered_interrupt(&mut self, _record: &M::Record, _retired: u64)
    where P: Processor, M: MachineModel<P> {}
}

/// One ledger of the scheduler ([`Machine::schedule_report`]): `(index, count)` rows in
/// first-seen order.
pub type ScheduleTally = Vec<(usize, u64)>;

/// The service processor as its holders share it: the machine while the processor has power,
/// and whoever keeps the chassis powered.
pub type ServiceProcessorHandle = Arc<Mutex<ServiceProcessor>>;

/// The service processor's battery clock, as the system keeps it: asked before every
/// time-of-day message the guest sends, whichever way the message reaches the service processor
/// (the simulator environment's interface, or its unit on the bus), so the clock the device
/// answers from stands at that instant.  A write's payload is taken here first (the clock is
/// set from it); `None` means the device's clock is left as it is (no battery clock declared,
/// or one that does not advance).
pub trait BatteryClock: Send {
    fn before(&mut self, typ: u32, w4: u32, w8: u32, time_base: u64) -> Option<ClockFields>;
}

/// The battery clock as its holders share it: the system, and the service processor's unit on
/// the bus.
pub type BatteryClockHandle = Arc<Mutex<dyn BatteryClock>>;

/// The battery clock's part in a CE message before the service processor answers it: for a
/// time-of-day message ([`solstice_sp::CE_TOD_READ`], [`solstice_sp::CE_TOD_WRITE`]) the clock as
/// it stands now, or the write's payload taken; nothing for any other message, or without a
/// battery clock.  `step` is the time base the bus runs on.
pub fn battery_before(battery: Option<&BatteryClockHandle>, msg: &CeMessage, step: u64) -> Option<ClockFields> {
    match (battery, msg.typ) {
        (Some(b), solstice_sp::CE_TOD_READ | solstice_sp::CE_TOD_WRITE) => b.lock().unwrap_or_else(|e| e.into_inner()).before(msg.typ, msg.w4, msg.w8, step),
        _ => None,
    }
}

/// The machine: its parts, and the system's crossings into them through `run`.  `P` is the
/// processor, `M` what is particular to its family's machine (the model).
pub struct Machine<P, M> {
    cpu: P,
    /// The processor family's machine: trap classification and policy, delivery, the in-place
    /// services, the instruments' holds, and their declarations and ledgers.
    model: M,
    /// The bus, absent until armed.
    bus: Option<BusBridge>,
    /// The service processor; `None` until one is declared or attached.  It is not on the bus
    /// and shares nothing with it.  It is not the machine's alone: whoever powers the
    /// processor holds it too, and it outlives the machine.
    sp: Option<ServiceProcessorHandle>,
    /// The service processor is a unit of the bus ([`Machine::declare_service_processor_on_bus`]).
    sp_on_bus: bool,
    /// The service processor's battery clock, the system's ([`Machine::declare_battery_clock`]):
    /// its unit on the bus asks it before answering a time-of-day message.
    battery: Option<BatteryClockHandle>,
    /// The interrupt-presentation controller and the external line it gates -- the machine's
    /// one model of both.  Behind an `Rc` because the ICP's register block is served from
    /// inside the processor's run (its MMIO dispatch), which runs with the processor borrowed
    /// and cannot reach back through this object.
    pres: std::rc::Rc<RefCell<crate::Presentation>>,
    /// A clone of the processor's own flag ("look at the external line at the next
    /// instruction"), so it can be set while the processor is borrowed.
    ext_armed: std::rc::Rc<std::cell::Cell<bool>>,
    /// Whether the wake-up flag above is maintained at all.  With it off the system's scheduler
    /// polls for the line instead, and the flag must stay clear or the two arms would not
    /// differ.
    ext_native: std::rc::Rc<std::cell::Cell<bool>>,
    /// The machine's side of the bus: its clock, the hold rule, the TCE window
    /// (`crate::buslink`).
    link: crate::BusLink,
    /// Why each queued external source was raised, in queue order: `"the bus"` for the bus's,
    /// the system's own text for the rest.  Provenance, not state -- the model holds the queue
    /// and this names its entries -- so it is kept beside the model, pushed at every raise and
    /// popped when a source is taken fresh.
    ext_why: VecDeque<String>,
    /// The machine's time: the declared clock policy, the idle service's ledger and the host
    /// clock (`crate::sched`).
    time: Timekeeping,
    /// What another host thread may read or set while the machine runs (`Shared`).
    shared: Arc<SharedState>,
    /// The deadline scheduler (`crate::sched::Scheduler`).
    sched: crate::sched::Scheduler,
    /// The external line's delivery ledger (`crate::icp::DeliveryLedger`).
    deliveries: crate::icp::DeliveryLedger,
    /// The external interrupt's vector, declared (the instruction after a delivery must be it).
    ext_vector: u64,
    /// The system holds every callout (a per-instruction stream or census is armed), not only
    /// those at an address it armed.
    hold_all: bool,
    /// While the processor idles (`Exit::Idle`) and no instruction runs, the host's service
    /// work (signals, the console, the control port) by wall time: every this long, `None` off.
    /// Declared by a host whose processor sits in long timer waits under the wall clock (CISC).
    idle_service_every: Option<std::time::Duration>,
    idle_service_last: std::time::Instant,
    /// A stop the machine decided and the system names.
    machine_stop: Option<MachineStop>,
    /// Since when the bus's producer has been held (an external queued, presented or in
    /// service), in steps; reset when the hold lifts.  Not saved.
    held_since: Option<u64>,
    /// Where the processor last crossed to the machine: `(effective address, real address)`
    /// of the instruction at the last callout, reserved-opcode word or trap handed to the system.
    position: Option<(u64, u64)>,
}

/// The time the machine keeps: what the system declared, and the ledgers.
#[derive(Default)]
pub struct Timekeeping {
    policy: crate::ClockPolicy,
    idle: crate::IdleLedger,
    host: crate::HostClock,
    epoch: crate::sched::EpochMirror,
    /// The hint-spin idle's service ledger (not saved).
    hint: HintSpinService,
}

/// What the machine did with the idles the processor recognised itself (`Exit::Idle`; the
/// PowerPC AS processor's hint-spin idle loop, `solstice_cpu_ppcas::idle`), each served as the idle
/// request is (`Machine::serve_idle`).
#[derive(Clone, Debug, Default)]
pub struct HintSpinService {
    /// Services asked.
    pub asked: u64,
    /// Of those, the bus's owed completion answered (no nap, no jump).
    pub by_bus: u64,
    /// Of those, the deadline (after the decrementer, bus and maximum caps) already reached.
    pub reached: u64,
    /// Time-base ticks the services raised the time base by (a jump, or the host clock after
    /// a nap), and the host seconds napped.
    pub ticks: u64,
    pub secs: f64,
    /// Services the decrementer's and the bus's deadlines cut short of the loop's own.
    pub dec_capped: u64,
    pub bus_capped: u64,
    pub max_capped: u64,
    /// The services napped on the host's timer (no completion owed by the bus: the loop's own,
    /// the decrementer's or a controller's periodic deadline): how many, the ticks they asked
    /// for, and the host seconds they took -- the difference is the timer's lateness.
    pub timer_naps: u64,
    pub timer_ticks: u64,
    pub timer_secs: f64,
}

/// The cells another host thread may touch: the processor's retired count and the time base's
/// addend as of the machine's last crossing into the system, and whether a keystroke is on its
/// way in (set by the console's thread, read by the idle service).
#[derive(Default)]
pub struct SharedState {
    retired: AtomicU64,
    tb_skip: AtomicU64,
    keystroke: AtomicBool,
    /// The bus should look now (an operator record arrived on another thread).
    bus_look: AtomicBool,
    /// Operator records are waiting to be handed to the bus.
    input: AtomicBool,
    /// The thread napping in an idle wait, while it naps: a frame arriving on the LAN port's
    /// wire (`wire_arrived`) or an operator record (`Shared.input_arrived`) unparks it.
    napper: std::sync::Mutex<Option<std::thread::Thread>>,
    /// Frames the LAN port's wire announced as they arrived (its reader's waker, once a frame);
    /// idle naps cut short because the bus should look -- a frame, or an operator record.
    wire_arrivals: AtomicU64,
    naps_cut: AtomicU64,
    /// A host debugger asked for a pause: a nap between laps ends now (`Shared::wake_nap`).
    wake: AtomicBool,
}

impl SharedState {
    /// The LAN port's wire queued a frame (its reader thread calls this): the bus looks at the
    /// next deadline the machine reaches, and an idle nap in progress ends now.
    pub fn wire_arrived(&self) {
        self.wire_arrivals.fetch_add(1, Ordering::Relaxed);
        self.look_now();
    }

    /// The bus should look at the next deadline the machine reaches, and an idle nap in
    /// progress ends now.  The nap registers itself in `napper` before it reads `bus_look`, and
    /// this sets `bus_look` before it reads `napper`, both under the one lock: a nap either sees
    /// the flag or is unparked.
    fn look_now(&self) {
        self.bus_look.store(true, Ordering::Release);
        if let Ok(n) = self.napper.lock() {
            if let Some(t) = n.as_ref() {
                t.unpark();
            }
        }
    }

    /// Nap `secs` to the microsecond (`NapPrecision::Exact`): the thread's timer slack
    /// set to one nanosecond (once), parked until [`EXACT_SPIN`] before the end, then
    /// spinning on the host clock to it; cut short when the bus should look.  True when cut.
    pub fn nap_exact(&self, secs: f64) -> bool {
        exact_timer_slack();
        let end = std::time::Instant::now() + std::time::Duration::from_secs_f64(secs.max(0.0));
        let spin_from = end.checked_sub(EXACT_SPIN).unwrap_or(end);
        if std::time::Instant::now() < spin_from && self.nap_until(spin_from) {
            return true;
        }
        loop {
            if self.bus_look.load(Ordering::Acquire) {
                self.naps_cut.fetch_add(1, Ordering::Relaxed);
                return true;
            }
            if std::time::Instant::now() >= end {
                return false;
            }
            std::hint::spin_loop();
        }
    }

    fn nap_until(&self, end: std::time::Instant) -> bool {
        let secs = end.saturating_duration_since(std::time::Instant::now()).as_secs_f64();
        self.nap(secs)
    }

    /// Nap `secs` of host time on this thread, or until the bus should look.  True when the
    /// nap was cut short.
    pub fn nap(&self, secs: f64) -> bool {
        self.nap_with(secs, true, false)
    }

    /// Nap `secs`, ended early when the bus should look (`look`, then true) or a host debugger
    /// asks for a pause (`wakeable`, then false: nothing for the bus to do).
    fn nap_with(&self, secs: f64, look: bool, wakeable: bool) -> bool {
        let end = std::time::Instant::now() + std::time::Duration::from_secs_f64(secs.max(0.0));
        if let Ok(mut n) = self.napper.lock() {
            *n = Some(std::thread::current());
        }
        let cut = loop {
            if look && self.bus_look.load(Ordering::Acquire) {
                break true;
            }
            if wakeable && self.wake.load(Ordering::Acquire) {
                break false;
            }
            let now = std::time::Instant::now();
            if now >= end {
                break false;
            }
            solstice_host::thread::park_timeout(end - now);
        };
        if let Ok(mut n) = self.napper.lock() {
            *n = None;
        }
        if cut {
            self.naps_cut.fetch_add(1, Ordering::Relaxed);
        }
        cut
    }
}

/// How a nap ends on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NapPrecision {
    /// The host's timer, with its slack (a sleep may end tens of microseconds late): the idle
    /// request's naps.
    Timer,
    /// To the microsecond ([`SharedState::nap_exact`]): the hint-spin idle's naps to a
    /// completion the bus owes the guest, as short as the bus's own latencies (39-117 us), so a
    /// timer's lateness would be a large part of every wait.  (Its naps to the loop's own, the
    /// decrementer's or a controller's periodic deadline take the timer: spinning the last 60 us
    /// of every one kept the host busy at an idle.)
    Exact,
}

/// The last stretch of an exact nap, spun on the host clock instead of parked.
pub const EXACT_SPIN: std::time::Duration = std::time::Duration::from_micros(60);

/// The external vector a machine checks a delivery against until its schedule is declared:
/// the PowerPC AS external vector's E=R form, where an interrupt enters (`vector::entry`).
pub const EXT_VECTOR: u64 = 0x8000_0000_0000_0500;

/// Set this thread's timer slack to one nanosecond, once (where the host has a say).
fn exact_timer_slack() {
    thread_local! { static SET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    SET.with(|set| {
        if !set.get() {
            set.set(true);
            solstice_host::thread::exact_timer_slack();
        }
    });
}

/// `Machine.shared()`: the machine's cross-thread cells.  Safe to hold and use from any
/// thread (the `Machine` itself is not).
#[derive(Clone)]
pub struct Shared(Arc<SharedState>);

impl Shared {
    /// Cells no machine publishes into yet ([`Machine::share`] adopts them).
    #[allow(clippy::new_without_default)]
    pub fn new() -> Shared {
        Shared(Arc::default())
    }

    /// The processor's power is gone: nothing is retired and the time base does not move.
    pub fn clear_counts(&self) {
        self.0.retired.store(0, Ordering::Relaxed);
        self.0.tb_skip.store(0, Ordering::Relaxed);
    }

    /// Instructions retired as of the last crossing into the system (`Machine.instructions_retired`,
    /// published).
    pub fn instructions_retired(&self) -> u64 {
        self.0.retired.load(Ordering::Relaxed)
    }

    /// The time base's addend as of the last crossing into the system.
    pub fn tb_skip(&self) -> u64 {
        self.0.tb_skip.load(Ordering::Relaxed)
    }

    /// Frames the LAN port's wire announced as they arrived.
    pub fn wire_arrivals(&self) -> u64 {
        self.0.wire_arrivals.load(Ordering::Relaxed)
    }

    /// A host debugger asks for a pause: a nap the run loop takes between laps
    /// ([`Machine::nap_between_laps`], [`Shared::sleep_between_laps`]) ends now, and one begun
    /// before [`Shared::clear_wake`] ends at once.  A nap inside a lap (the idle request's
    /// wait) is not ended: the guest would run on from it earlier than its clock said.
    pub fn wake_nap(&self) {
        self.0.wake.store(true, Ordering::Release);
        if let Ok(n) = self.0.napper.lock() {
            if let Some(t) = n.as_ref() {
                t.unpark();
            }
        }
    }

    /// The pause a [`Shared::wake_nap`] asked for is taken.
    pub fn clear_wake(&self) {
        self.0.wake.store(false, Ordering::Release);
    }

    /// The run loop's sleep between laps while no instruction retires: `secs`, ended early only
    /// by a host debugger's pause ([`Shared::wake_nap`]).
    pub fn sleep_between_laps(&self, secs: f64) {
        self.0.nap_with(secs, false, true);
    }

    /// Idle naps cut short because the bus should look: a frame, or an operator record.
    pub fn naps_cut(&self) -> u64 {
        self.0.naps_cut.load(Ordering::Relaxed)
    }

    /// A keystroke is on its way in: the idle service does not wait while it is.
    pub fn keystroke(&self) -> bool {
        self.0.keystroke.load(Ordering::Relaxed)
    }

    pub fn set_keystroke(&self, on: bool) {
        self.0.keystroke.store(on, Ordering::Relaxed);
    }

    /// Operator records are waiting: the bus hands them over before it next posts, and looks
    /// at the next deadline the machine reaches; an idle nap in progress ends now, as a frame
    /// on the LAN port's wire ends it.  Safe from any thread.
    pub fn input_arrived(&self) {
        self.0.input.store(true, Ordering::Relaxed);
        self.0.look_now();
    }
}

/// Lower the system's callout deadline to `at` (a step; at or before now means "now").
pub fn lower_deadline<P: Processor>(cpu: &mut P, at: i64) {
    cpu.host_mut().lower_deadline(at.max(0) as u64);
}

/// What [`Machine::producer_hold`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProducerHold {
    /// The step the hold began.
    pub since: u64,
    /// An accepted interrupt is still in service (no CURSOR_DRAINED, no 4-byte EOI).
    pub in_service: bool,
    /// The source presented and not yet accepted (0 for none).
    pub presented: u32,
    /// The last source an accept took.
    pub last_accepted: u32,
    /// The bus owes a completion it cannot post.
    pub owed: bool,
}

/// A stop the machine decided: `"storm"` -- `source` was re-presented `times` times without
/// an accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MachineStop {
    pub kind: &'static str,
    pub source: u32,
    pub times: u64,
}

/// How `Machine.run` ended: `reason` is `"done"` (the budget was spent), `"stopped"` (a stop
/// was requested) or `"trap"` (`trap` names what the machine could not service itself, as the
/// model records it: `R` is `MachineModel::Record`).  `retired` is the machine's instruction
/// count at the exit.
#[derive(Clone, Debug)]
pub struct RunExit<R> {
    pub reason: &'static str,
    pub retired: u64,
    pub trap: Option<R>,
}

/// One thing the bus wants the machine to do or know, in order.  `kind` is one of
/// `posted` (`slot`, `request_id`, `record_kind`, `status`, `record`), `filled` (`code`,
/// `length`, `digest`, `head`), `console_write` (`step`, `conn`, `port`, `lu`, `record_kind` = the
/// read the datastream arms or `-`, `definite`, `record` = the frame, `length`),
/// `console_discard` (`step`, `port`, `lu`, `text` = the reason, `records`), `console_repaint`
/// (`step`, `port`, `lu`, `text` = why), `console_availability` (`step`, `port`, `lu`,
/// `system_available` = the device's state after the transition, `text` = the transition),
/// `console_rejected` (`step`, `port`, `lu`, `sense` = the four-byte sense code, `text` = what
/// the display refused);
/// `lu` names the device on the twinax station (0, the console), `declined`, `halt` or
/// `trace` (`text`).  The bus's
/// externals never cross: the machine raises them into its controller itself.  Bytes cross
/// as bytes; `describe()` formats hex for a log line, on request.
#[derive(Clone, Debug, Default)]
pub struct BusEvent {
    pub kind: String,
    pub source: u32,
    pub slot: u64,
    pub request_id: u32,
    pub record_kind: String,
    pub status: u32,
    pub code: u16,
    pub length: u64,
    pub digest: u64,
    pub text: String,
    pub step: u64,
    pub conn: u32,
    pub port: u16,
    pub lu: u8,
    pub definite: bool,
    pub records: u64,
    pub system_available: bool,
    pub sense: u32,
    pub bytes: Vec<u8>,
    /// `provenance`: what the bus reported for a host debugger's display trace.
    pub provenance: Option<solstice_bus::Provenance>,
}

impl BusEvent {
    /// The record (`posted`) or the first bytes of the reply (`filled`).
    pub fn record(&self) -> Vec<u8> {
        self.bytes.clone()
    }

    /// `posted`: `"<kind> <status> <record hex>"`; `filled`: `"<code> <head hex>"`;
    /// `console_write`: `"<kind> <frame hex>"`; the text of the others.
    pub fn describe(&self) -> String {
        let hex = || self.bytes.iter().map(|x| format!("{x:02x}")).collect::<String>();
        match self.kind.as_str() {
            "posted" => format!("{} {:#010x} {}", self.record_kind, self.status, hex()),
            "filled" => format!("{:#06x} {}", self.code, hex()),
            "console_write" => format!("{} {}", self.record_kind, hex()),
            _ => self.text.clone(),
        }
    }

}

/// Queue an external source raised at `step` into the presentation model, and have the
/// processor look at the line at the next instruction.  Over the parts, not the machine: a
/// raise happens with the processor already borrowed, and from the bus with the bridge and the
/// link out too.
fn raise<P: Processor>(
    time: &mut Timekeeping, pres: &RefCell<crate::Presentation>, ext_why: &mut VecDeque<String>, cpu: &mut P, step: u64,
    source: u32, why: String,
) {
    time.idle.streak = 0;
    pres.borrow_mut().raise(step, source & 0xFF_FFFF);
    ext_why.push_back(why);
    lower_deadline(cpu, step as i64 + 1);
}

/// Every external the bus raised in its last call, raised into the controller: the bus and
/// the controller are both this machine's, so nothing crosses to the system for it.  The
/// register bits the bus set in the same call are returned, in order, for the model
/// ([`MachineModel::bus_register_set`]), before the guest can take the interrupt that reads them.
fn raise_bus_externals<P: Processor>(
    bridge: &mut BusBridge, cpu: &mut P, link: &mut crate::BusLink, time: &mut Timekeeping,
    pres: &RefCell<crate::Presentation>, ext_why: &mut VecDeque<String>, step: u64,
) -> Vec<(u64, u64)> {
    use solstice_bus::sink::Event;
    let mut set = Vec::new();
    if !bridge.sink.events.iter().any(|e| matches!(e, Event::RaiseExternal { .. } | Event::RegisterSet { .. })) {
        return set;
    }
    let mut rest = Vec::with_capacity(bridge.sink.events.len());
    for e in bridge.sink.drain() {
        match e {
            Event::RaiseExternal { xirr } => {
                link.raised += 1;
                raise(time, pres, ext_why, cpu, step, xirr, "the bus".to_string());
            }
            Event::RegisterSet { ea, bits } => set.push((ea, bits)),
            other => rest.push(other),
        }
    }
    bridge.sink.events = rest;
    set
}

impl<P: Processor, M: MachineModel<P>> Machine<P, M> {
    /// Re-evaluate the CPU's external-line wake-up flag from the one model.
    ///
    /// Called by everything that can change the answer -- a raise, a delivery, a register
    /// access, a restore.  A wake-up condition has to be cleared by whatever makes it false:
    /// recomputed in the scheduler alone, the arm would survive the guest's accept (an MMIO
    /// access the scheduler never sees) and wake the system on every instruction with
    /// `MSR[EE]` on.
    pub fn refresh_ext_arm(&self) {
        if self.ext_native.get() {
            self.ext_armed.set(self.pres.borrow().armed());
        }
    }

    /// Is an external interrupt queued, presented, or accepted but not yet drained?  The bus
    /// link's hold rule reads it.  The in-service interval matters: the active handler drains
    /// the interrupt stack, so publishing another record before its final drained-cursor write
    /// lets this handler consume it and leaves its separately queued interrupt empty.
    fn external_undelivered(&self) -> bool {
        self.pres.borrow().producer_blocked()
    }

    /// The bus's producer held (an external queued, presented, or accepted and still in
    /// service) for longer than `limit` steps -- `Some(hold)` once it has
    /// been, `None` while it is not (and the clock restarts whenever the hold lifts).  A held
    /// producer posts nothing and is not ticked, so the bus's own ledger cannot see it.
    pub fn producer_hold(&mut self, step: u64, limit: u64) -> Option<ProducerHold> {
        let (blocked, in_service, presented, source) = {
            let p = self.pres.borrow();
            (p.producer_blocked(), p.icp.in_service, p.icp.xisr, p.icp.last_accepted)
        };
        if !blocked || self.bus.is_none() {
            self.held_since = None;
            return None;
        }
        let since = *self.held_since.get_or_insert(step);
        if step.saturating_sub(since) <= limit {
            return None;
        }
        let owed = self.bus.as_ref().and_then(|b| b.bus.next_owed()).is_some();
        Some(ProducerHold { since, in_service, presented, last_accepted: source, owed })
    }

    /// One direct-store write, handed to the bus at the machine's step, in the bus's clock.
    /// After it, the link records the TCE window the bus was given if it changed, and the
    /// bus's next deadline becomes the scheduler's.  True when the bus left
    /// events the system must read now.
    fn bus_store(&mut self, ea: u64, value: u64) -> bool {
        let stack_drained = solstice_bus::wire::VioAddress::decode(ea)
            .map(|a| a.register == solstice_bus::wire::reg::CURSOR_DRAINED)
            .unwrap_or(false);
        let Some(bridge) = self.bus.as_mut() else { return false };
        let cpu = &mut self.cpu;
        let link = &mut self.link;
        let step = cpu.steps();
        link.last_store_step = step;
        let now = link.now(cpu.clock(), step);
        bridge.store(cpu, ea, value, now);
        if let Some(w) = bridge.bus.tce {
            link.note_window((w.table, w.start, w.size));
        }
        if stack_drained {
            self.pres.borrow_mut().stack_drained();
        }
        let set = raise_bus_externals(bridge, cpu, link, &mut self.time, &self.pres, &mut self.ext_why, step);
        if let Some(due) = link.kick(bridge.bus.next_deadline(), cpu.clock()) {
            lower_deadline(cpu, due);
        }
        let events = bridge.sink.events.iter().any(|e| !matches!(e, solstice_bus::sink::Event::Metric { .. }));
        for (ea, bits) in set {
            self.model.bus_register_set(ea, bits);
        }
        self.refresh_ext_arm();
        events
    }

    /// The bus's next deadline becomes the scheduler's: converted to a step, and the callout
    /// deadline pulled in to it.
    fn kick_bus(&mut self) {
        let Some(bridge) = self.bus.as_ref() else { return };
        let next = bridge.bus.next_deadline();
        if let Some(due) = self.link.kick(next, self.cpu.clock()) {
            lower_deadline(&mut self.cpu, due);
        }
    }

    /// The time base moved ahead of the steps: the bus's deadline, in steps, may be sooner.
    fn rebase_bus(&mut self) {
        let ext = self.external_undelivered();
        if let Some(s) = self.link.rebase(ext, self.cpu.clock()) {
            lower_deadline(&mut self.cpu, s);
        }
    }

    /// Publish the cells another thread reads (`Shared`): at every crossing into the system.
    fn publish(&self) {
        self.shared.retired.store(self.cpu.steps(), Ordering::Relaxed);
        self.shared.tb_skip.store(self.cpu.clock().added(), Ordering::Relaxed);
    }

    /// Set the time added to the processor's clock (PowerPC AS: the time base's addend) to `to`
    /// (the callers only ever raise it), and pull the bus's deadline in with it.
    fn advance_time_base(&mut self, to: u64) {
        self.cpu.clock_mut().set_added(to);
        self.rebase_bus();
        self.shared.tb_skip.store(to, Ordering::Relaxed);
    }

    /// One tick of the host clock, if it is declared: the time base follows the wall
    /// ([`crate::sched::host_now`], the clock the run loop's pacing reads too).
    pub(crate) fn host_clock_tick(&mut self) {
        let (rate, on) = (self.time.policy.rate, self.time.policy.host_clock);
        if !on {
            return;
        }
        let clock = self.cpu.clock();
        let skip = clock.added();
        let time_now = clock.time(self.cpu.steps());
        let worked = time_now.wrapping_sub(skip);
        let now = crate::sched::host_now();
        // the time base's raise to the wall, for a clock the added time paces; a clock that
        // follows the host's time itself takes the host's time below, from one anchor only
        if !clock.follows_host() {
            if let Some(to) = self.time.host.tick(now, rate, worked, skip) {
                self.advance_time_base(to);
            }
        }
        // the host's time itself, for a processor whose clock follows it directly
        let host = self.time.host.host_time(now, rate, time_now);
        self.cpu.clock_mut().host_time(host);
    }

    /// One poll of the guest's time-of-day epoch (the epoch mirror, when declared): its growth
    /// moved into the time base.  The read is the model's (`MachineModel::guest_u64`).
    fn poll_epoch(&mut self, step: u64) {
        let ea = self.time.epoch.ea;
        let (translated, read) = match self.model.guest_u64(&self.cpu, ea) {
            None => (false, None),
            Some(read) => (true, read),
        };
        let got = self.time.epoch.poll(step, translated, read);
        if let crate::sched::EpochPoll::Grew { delta, mirror, .. } = got {
            if mirror {
                let to = self.cpu.clock().added().wrapping_add(delta);
                self.advance_time_base(to);
            }
        }
    }

    /// The bus's owed completion, answered at once if the link declares completion on idle:
    /// `Some("delivered")`, `Some("hold")` or `None` (the ordinary idle path).
    fn complete_on_idle(&mut self, step: u64) -> Option<&'static str> {
        use crate::buslink::Idle;
        let owed = self.bus.as_ref().and_then(|b| b.bus.next_owed());
        let ext = self.external_undelivered();
        match self.link.idle(step, owed, ext, self.cpu.clock()) {
            Idle::Ordinary => None,
            Idle::Hold => Some("hold"),
            Idle::Due => {
                self.kick_bus();
                Some("hold")
            }
            Idle::Delivered => {
                self.kick_bus();
                Some("delivered")
            }
        }
    }

    /// Take the external line at the instruction about to execute at `ea`: the one presentation
    /// model decides, the processor vectors (`MachineModel::external_line`), the ledger records
    /// it, and the lap ends (the system resumes at the handler).  True when the guest was
    /// vectored or the run must stop (a storm).
    fn take_line(&mut self, ea: u64) -> bool {
        use crate::Taken;
        let step = self.cpu.steps();
        let (open, msr) = self.model.line_open(&self.cpu);
        let taken = self.pres.borrow_mut().take(step, open);
        let out = match taken {
            Taken::Idle | Taken::Held => false,
            Taken::Storm { xisr, times } => {
                self.machine_stop = Some(MachineStop { kind: "storm", source: xisr, times });
                self.cpu.host_mut().request_stop();
                true
            }
            Taken::Delivered { xisr, represented, raised_at } => {
                self.model.external_line(&mut self.cpu, ea);
                self.cpu.host_mut().request_stop();
                let times = self.pres.borrow().line.represent_run;
                let fresh = if represented { None } else { self.ext_why.pop_front() };
                let native = self.ext_native.get();
                let d = &mut self.deliveries;
                d.delivered(step, ea, xisr, represented, times, fresh, msr, raised_at.map(|v| v as i64).unwrap_or(-1), native);
                d.check = Some((step + 1, self.ext_vector));
                true
            }
        };
        self.refresh_ext_arm();
        out
    }

    /// Is a source queued, or presented and unaccepted?
    fn owed(&self) -> bool {
        let p = self.pres.borrow();
        !p.line.pending.is_empty() || p.icp.xisr != 0
    }

    /// The instruction after a delivery must be the vector: checked at a callout at exactly
    /// that step, and a miss counted (`DeliveryLedger::vector_lost`).
    fn check_vector(&mut self, step: u64, ea: u64) {
        let Some((at, vector)) = self.deliveries.check else { return };
        if step != at {
            return;
        }
        self.deliveries.check = None;
        if ea != vector {
            self.deliveries.vector_lost += 1;
        }
    }

    /// Whether the system holds this callout itself -- an address it armed, the instruction after
    /// a hot one, a trace -- rather than the machine answering a deadline or the external line
    /// alone.  The system then calls `service` where its callout body needs the machine.
    fn system_holds(&self, ea: u64, real: u64, reason: &str) -> bool {
        if self.hold_all || !matches!(reason, "deadline" | "ext_armed") {
            return true;
        }
        self.model.instrumented(&self.cpu, ea, real)
    }

    /// The machine's work at a callout for the instruction at `ea` (fetched from `real`): at a
    /// deadline the whole ladder, in its order -- the bus (the operator's records first, the
    /// post, the events the system reads), the declared raises, the external line, the system's
    /// periodic work (`sys.work`) after the host clock, then the next deadline; before one, the
    /// external line alone when the processor armed for it.  True when the guest was vectored
    /// (the instruction at `ea` has not executed) or the run must stop.  `run` calls it at a
    /// callout the system does not hold; the system calls it from its own callout.
    pub fn service(&mut self, ea: u64, real: u64, sys: &mut dyn Callouts<P, M>) -> MachineResult<bool> {
        use crate::buslink::Gate;
        use crate::sched::work;
        let (step, at_deadline) = (self.cpu.steps(), self.cpu.steps() >= self.cpu.host().deadline());
        let native = self.ext_native.get();
        if !at_deadline {
            return Ok(native && self.owed() && self.take_line(ea));
        }
        let bus_live = self.bus.is_some();
        if self.shared.bus_look.swap(false, Ordering::Relaxed) {
            self.link.due = step as i64;
        }
        if bus_live && step as i64 >= self.link.due {
            let ext = self.external_undelivered();
            match self.link.gate(step, real, ext) {
                Gate::Post => {
                    if self.shared.input.swap(false, Ordering::Relaxed)
                        || self.shared.keystroke.load(Ordering::Relaxed)
                    {
                        self.publish();
                        sys.work(self, work::INPUT, ea, real, false)?;
                    }
                    let events = {
                        let bridge = self.bus.as_mut().expect("the bus is live");
                        let cpu = &mut self.cpu;
                        let link = &mut self.link;
                        let now = link.now(cpu.clock(), step);
                        bridge.tick(cpu, now);
                        let set = raise_bus_externals(bridge, cpu, link, &mut self.time, &self.pres, &mut self.ext_why, step);
                        for (ea, bits) in set {
                            self.model.bus_register_set(ea, bits);
                        }
                        bridge.sink.events.iter().any(|e| !matches!(e, solstice_bus::sink::Event::Metric { .. }))
                    };
                    self.refresh_ext_arm();
                    if events {
                        self.publish();
                        sys.work(self, work::DRAIN, ea, real, false)?;
                    }
                    self.kick_bus();
                }
                Gate::Wait(Some(at)) => lower_deadline(&mut self.cpu, at),
                Gate::Wait(None) => {}
            }
        }
        let due = self.sched.raises_due(step);
        if !due.is_empty() {
            for (_at, source, why) in due {
                raise(&mut self.time, &self.pres, &mut self.ext_why, &mut self.cpu, step, source, why);
            }
            self.time.idle.streak = 0;
            self.refresh_ext_arm();
        }
        let redirected = self.take_line(ea);
        if redirected && bus_live {
            self.link.due = step as i64 + 1;
            lower_deadline(&mut self.cpu, step as i64 + 1);
        }
        let mut mask = self.sched.system_work(step);
        if mask & work::EPOCH != 0 {
            mask &= !work::EPOCH;
            self.poll_epoch(step);
        }
        self.host_clock_tick();
        if mask != 0 {
            self.publish();
            sys.work(self, mask, ea, real, redirected)?;
        }
        let bus_due = bus_live.then_some(self.link.due);
        let ext_poll = (!native && self.owed()).then(|| !self.pres.borrow().line.pending.is_empty());
        let nxt = self.sched.next(step, bus_due, ext_poll);
        self.cpu.host_mut().set_deadline(nxt);
        Ok(redirected)
    }

    /// The idle request, fetched from real `ra`: answered under the declared clock policy
    /// (`crate::sched::idle_request`).  False when the bus's owed completion
    /// answered it instead (not counted as a serviced word).
    fn serve_idle(&mut self, r3: u64, precision: NapPrecision) -> bool {
        use crate::IdleAnswer;
        self.time.idle.lap_idle = true;
        let bus_live = self.bus.is_some();
        if bus_live && self.link.complete_on_idle {
            let step = self.cpu.steps();
            if self.complete_on_idle(step).is_some() {
                return false;
            }
        }
        if !self.time.policy.idle_skip {
            return true;
        }
        let q = {
            let cpu = &self.cpu;
            let clock = cpu.clock();
            let step = cpu.steps();
            let now = clock.time(step);
            let dec_remaining = clock.timer_due().map(|exp| exp as i128 - now as i128);
            let bus_due = bus_live.then_some(self.link.due);
            crate::IdleRequest {
                step,
                now,
                r3,
                keystroke: self.shared.keystroke.load(Ordering::Relaxed),
                dec_remaining,
                bus_due,
                bus_ticks: bus_due.map(|due| clock.time_in(due as i128 - step as i128)),
            }
        };
        let answer = {
            let t = &mut self.time;
            crate::sched::idle_request(&t.policy, &mut t.idle, &q)
        };
        match answer {
            IdleAnswer::Declined | IdleAnswer::Refused { .. } => {}
            IdleAnswer::Jump { delta, .. } => {
                let to = self.cpu.clock().added().wrapping_add(delta);
                self.advance_time_base(to);
            }
            IdleAnswer::Wait { secs, .. } => {
                if let Some(want) = secs {
                    // A nap the LAN port's wire or an operator record can cut short: the bus
                    // looks at the next instruction.
                    let shared = self.shared.clone();
                    let t0 = std::time::Instant::now();
                    let cut = match precision {
                        NapPrecision::Timer => shared.nap(want),
                        NapPrecision::Exact => shared.nap_exact(want),
                    };
                    // The ledger counts the nap's own length, which a frame may have cut short.
                    self.time.idle.slept(t0.elapsed().as_secs_f64());
                    if cut {
                        let step = self.cpu.steps();
                        lower_deadline(&mut self.cpu, step as i64 + 1);
                    }
                }
                self.host_clock_tick();
            }
        }
        true
    }
}

impl<P: Processor, M: MachineModel<P>> Machine<P, M> {
    /// Serve a hint-spin idle the processor recognised, whose loop's own
    /// deadline is the time base `deadline`: the request is the earliest of that, the
    /// decrementer's expiry (counting time-base ticks) and the bus's next deadline, never
    /// further than the declared maximum jump, answered by [`Machine::serve_idle`] under the
    /// declared clock policy.
    fn serve_hint_spin(&mut self, deadline: u64) {
        let step = self.cpu.steps();
        let clock = self.cpu.clock();
        let now = clock.time(step);
        let mut target = deadline;
        let mut precision = NapPrecision::Timer;
        let h = &mut self.time.hint;
        h.asked += 1;
        if let Some(expiry) = clock.timer_due().filter(|&e| e < target) {
            target = expiry;
            h.dec_capped += 1;
        }
        if self.bus.is_some() && self.link.due < crate::buslink::NEVER {
            let owed = clock.time_in(self.link.due as i128 - step as i128).max(0);
            let at = (now as i128 + owed).min(u64::MAX as i128) as u64;
            if at < target {
                target = at;
                h.bus_capped += 1;
                // exact only when the bus owes the guest a completion (the guest waits on I/O);
                // a controller's own periodic look takes the timer
                if self.bus.as_ref().and_then(|b| b.bus.next_owed()).is_some() {
                    precision = NapPrecision::Exact;
                }
            }
        }
        let max = now.saturating_add(self.time.policy.idle_skip_max);
        if target > max {
            target = max;
            h.max_capped += 1;
        }
        if target <= now {
            h.reached += 1;
        }
        let (skip0, secs0) = (self.cpu.clock().added(), self.time.idle.wait_secs);
        let counted = self.serve_idle(target, precision);
        let h = &mut self.time.hint;
        if !counted {
            h.by_bus += 1;
        }
        h.ticks += self.cpu.clock().added().wrapping_sub(skip0);
        let secs = self.time.idle.wait_secs - secs0;
        h.secs += secs;
        if precision == NapPrecision::Timer && secs > 0.0 {
            h.timer_naps += 1;
            h.timer_ticks += target.saturating_sub(now);
            h.timer_secs += secs;
        }
    }

    /// A machine of `cpu` and its family's `model`, with no bus and no service processor
    /// declared yet.  `line` is the processor's own flag for "look at the external line at the
    /// next instruction", which the machine keeps set while a source is owed and the line is
    /// watched natively ([`Machine::declare_interrupt_controller`]); it is shared so the
    /// controller can clear it from inside the processor's run.
    pub fn assemble(cpu: P, model: M, line: std::rc::Rc<std::cell::Cell<bool>>) -> Machine<P, M> {
        Machine {
            cpu,
            model,
            bus: None,
            sp: None,
            sp_on_bus: false,
            battery: None,
            pres: std::rc::Rc::new(RefCell::new(crate::Presentation::default())),
            ext_armed: line,
            ext_native: std::rc::Rc::new(std::cell::Cell::new(false)),
            link: crate::BusLink::default(),
            ext_why: VecDeque::new(),
            time: Timekeeping::default(),
            shared: Arc::new(SharedState::default()),
            sched: crate::sched::Scheduler::default(),
            deliveries: crate::icp::DeliveryLedger::default(),
            ext_vector: EXT_VECTOR,
            hold_all: false,
            idle_service_every: None,
            idle_service_last: std::time::Instant::now(),
            machine_stop: None,
            held_since: None,
            position: None,
        }
    }

    /// Publish into the cells `shared` names, from now on: the next IPL of a chassis whose
    /// consoles and front panel already hold them.  The counts start again at zero.
    pub fn share(&mut self, shared: &Shared) {
        let s = &shared.0;
        s.retired.store(0, Ordering::Relaxed);
        s.tb_skip.store(0, Ordering::Relaxed);
        s.keystroke.store(false, Ordering::Relaxed);
        s.bus_look.store(false, Ordering::Release);
        s.input.store(false, Ordering::Relaxed);
        s.wire_arrivals.store(0, Ordering::Relaxed);
        s.naps_cut.store(0, Ordering::Relaxed);
        self.shared = s.clone();
    }

    // ------------------------------------------------------------ the processor and its model
    // What is particular to one processor family -- its registers by name, its translation, its
    // instruments, the declarations its model takes -- is its own crate's, over these.

    /// The processor.
    pub fn processor(&self) -> &P {
        &self.cpu
    }

    /// The processor, to change: for the processor family's own machine methods (its registers,
    /// its instruments, its devices), not for driving it -- `run` does that.
    pub fn processor_mut(&mut self) -> &mut P {
        &mut self.cpu
    }

    /// The model: its declarations and its ledgers.
    pub fn model(&self) -> &M {
        &self.model
    }

    pub fn model_mut(&mut self) -> &mut M {
        &mut self.model
    }

    /// The idles the processor recognised itself, as the machine served them.
    pub fn hint_spin_service(&self) -> &HintSpinService {
        &self.time.hint
    }

    // ------------------------------------------------------------ the clock

    /// The time of day now (PowerPC AS: what `mfspr 1022` reads).
    pub fn tod(&self) -> u64 {
        self.cpu.clock().time_of_day(self.cpu.steps())
    }

    /// The processor's time now (PowerPC AS: the time base, what `mftb` reads): the steps'
    /// worth plus the time the machine added.
    pub fn time_base(&self) -> u64 {
        self.cpu.clock().time(self.cpu.steps())
    }

    pub fn instructions_retired(&self) -> u64 {
        self.cpu.steps()
    }

    /// The instruction word at real `ra`, or `None` where no storage answers.
    pub fn word_at(&self, ra: u64) -> Option<u32> {
        self.read_real(ra, 4).ok().and_then(|b| <[u8; 4]>::try_from(b.as_slice()).ok()).map(u32::from_be_bytes)
    }

    /// A snapshot was taken: the disk units start a new generation at their next write.
    pub fn disk_snapshot_epoch(&mut self) {
        if let Some(b) = self.bus.as_mut() {
            b.snapshot_epoch();
        }
    }

    /// Each disk unit on the bus, in the order they were attached (none without a bus).
    pub fn for_each_disk(&mut self, f: &mut dyn FnMut(&mut dyn solstice_devices::DiskUnit)) {
        if let Some(b) = self.bus.as_mut() {
            b.for_each_disk(f);
        }
    }

    // ---------------------------------------------- the interrupt presentation controller
    //
    // `crate::Presentation` is the machine's ONE model of the interrupt
    // presentation controller and the external line: the system raises sources into it, the
    // CPU's own MMIO dispatch serves its register block, and `icp_take` is where a source
    // becomes a delivery.  The system keeps the provenance strings, the narration and the
    // reports.

    /// Declare the line's semantics, before any controller exists: `level` (level-sensitive
    /// re-presentation), `represent_max` (the storm limit), `native` (the processor watches
    /// the line itself).  A machine with no ICP still has an external line, so this is
    /// separate from `icp_install`.
    pub fn declare_interrupt_controller(&mut self, level: bool, represent_max: u64, native: bool) {
        let installed = self.pres.borrow().installed;
        let mut p = crate::Presentation::new(level, represent_max);
        p.installed = installed;
        *self.pres.borrow_mut() = p;
        self.ext_native.set(native);
        self.refresh_ext_arm();
    }

    /// Install the controller's register block where the processor serves it from inside its
    /// run (the PowerPC AS processor's MMIO dispatch): once.  The handles the block's handler
    /// holds -- the controller, the processor's line flag, whether the line is watched natively
    /// -- or `None` when a controller is installed already.  The caller wires the handler into
    /// the processor and then calls [`Machine::refresh_ext_arm`].
    #[allow(clippy::type_complexity)]
    pub fn install_presentation(
        &mut self,
    ) -> Option<(std::rc::Rc<RefCell<crate::Presentation>>, std::rc::Rc<std::cell::Cell<bool>>, std::rc::Rc<std::cell::Cell<bool>>)> {
        if self.pres.borrow().installed {
            return None;
        }
        self.pres.borrow_mut().installed = true;
        Some((self.pres.clone(), self.ext_armed.clone(), self.ext_native.clone()))
    }

    pub fn interrupt_controller_installed(&self) -> bool {
        self.pres.borrow().installed
    }

    /// The direct-store error status word the handler at real 0x1010 reads out of the
    /// controller.  Latched by the machine when an E=DS access is failed.
    pub fn set_direct_store_error_status(&mut self, value: u32) {
        self.pres.borrow_mut().icp.dsei_status = value;
    }

    /// Stop at the next instruction boundary, before executing it.  Callable from inside
    /// the system's callout.
    pub fn request_stop(&mut self) {
        self.cpu.host_mut().request_stop();
    }

    // ---------------------------------------------------------------- the bus
    //
    // The system feeds EVERY direct-store write here; the bus picks out its own register
    // window.  It IS the bus: its DMA lands in guest RAM through the same host-write path
    // `write_real` uses.

    /// Declare the link's behaviour: `complete_on_idle` completes an owed operation when the guest idles.
    pub fn declare_bus_link(&mut self, complete_on_idle: bool) {
        self.link.complete_on_idle = complete_on_idle;
    }

    /// The link's ledger, for the bus report (`BusLink`): `ticks`, `host_waits`, `raised`,
    /// `window`, `programmed`, `skew`, and the completion-on-idle counters.  The wire's
    /// arrivals and the naps they cut are `Shared`'s.
    pub fn bus_link_report(&self) -> crate::BusLink {
        self.link.clone()
    }

    /// **The bus's own busy signal** at step `step`: a deadline pending, a request
    /// outstanding, or a unit that did something within the last `window` ticks of the
    /// bus's clock.  The system's guest-idle throttle reads THIS.  See `SpdBus::busy`.
    pub fn bus_busy(&self, step: u64, window: u64) -> bool {
        let Some(bridge) = self.bus.as_ref() else { return false };
        let now = self.link.now(self.cpu.clock(), step);
        bridge.bus.busy(now, window)
    }

    /// The Ethernet port's counters for the end-of-run report, or `None` when no port is
    /// attached.
    pub fn lan_port_report(&self) -> Option<LanReport> {
        let (counters, wire) = self.bus.as_ref().and_then(|bridge| bridge.lan_report())?;
        Some(LanReport {
            counters,
            wire,
            wire_arrivals: self.shared.wire_arrivals.load(Ordering::Relaxed),
            naps_cut: self.shared.naps_cut.load(Ordering::Relaxed),
        })
    }

    /// The Ethernet port's `(frames in, frames out)` for the front panel's LAN meters, or
    /// `None` when no port is attached.  Two counters, not `lan_port_report`'s dict: the
    /// machine's thread takes it every service tick, beside `panel_sample`.
    pub fn lan_frames(&self) -> Option<(u64, u64)> {
        self.bus.as_ref().and_then(|bridge| bridge.lan_frames())
    }

    /// The IOP's counters (`solstice_bus::bus::Counters`): doorbells, answered, posted,
    /// declined, suopc, inbound, taken, the longest doorbell-to-op-end gap of the run (what
    /// `bus_busy`'s window has to cover), and `exceptions()`.  `None` with no bus.
    pub fn bus_counters(&self) -> Option<solstice_bus::bus::Counters> {
        Some(self.bus.as_ref()?.bus.units.first()?.counters.clone())
    }

    /// The inbound records the bus posted with spill -- written into more than one page --
    /// exactly (`Counters::multi_page_records`); `None` with no bus.
    pub fn bus_multi_page(&self) -> Option<u64> {
        Some(self.bus.as_ref()?.bus.units.first()?.counters.multi_page_records())
    }

    /// Every value the bus asserts rather than derives, with its source.
    pub fn declarations(&self) -> Vec<(String, String)> {
        match self.bus.as_ref() {
            Some(bridge) => bridge.bus.declarations().into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            None => Vec::new(),
        }
    }

    /// The composed `0x0332` Resource Scan Table payload, as bytes: what
    /// `solstice_iop::declarations::Topology::rst_reply` makes of the declared topology, so
    /// a run can log both the declaration and the wire bytes it became.  Empty before the
    /// controllers attach.
    pub fn resource_table(&self) -> Vec<u8> {
        let v = self.bus.as_ref().map(|b| b.rst_record().to_vec()).unwrap_or_default();
        v
    }

    /// Attach the real storage controller and its devices to the armed bus.  `iso` is the
    /// disc in the drive (empty: none); `optical_declared` says the topology declares the
    /// drive, so an empty `iso` attaches an EMPTY drive (media present clear) rather than no
    /// drive.  `disks` are the disk units in declaration order, `load_source_disk` the index
    /// of the load-source one among them; `optical_address` and `tape_address` the optical and
    /// tape units' addresses on the controller (0: none).
    ///
    /// Returns the lines the trace needs about the host files it took (a stale
    /// DASD lock taken over, and whose it was); empty on the ordinary path.
    /// A failure is an EXCEPTION: a run whose storage controller did not attach must not
    /// boot.
    #[allow(clippy::too_many_arguments)]
    pub fn attach_storage_controller(
        &mut self,
        medium: Option<&std::path::Path>,
        disks: Vec<DiskAttach>,
        optical_declared: bool,
        cartridge: Option<&std::path::Path>,
        tape_declared: bool,
        load_source: solstice_devices::UnitKind,
        load_source_disk: usize,
        optical_address: u16,
        tape_address: u16,
    ) -> Result<Vec<String>, StorageRefusal> {
        let Some(bridge) = self.bus.as_mut() else {
            return Err(StorageRefusal { message: "the bus is not armed".to_string() });
        };
        bridge.attach_storage(medium, disks, optical_declared, cartridge, tape_declared, load_source, load_source_disk, optical_address, tape_address)
    }

    /// Release every HOST file the bus holds -- the DASD image and its lock
    /// file, the optical medium -- and say what was released.
    ///
    /// `Drop` is not a release: an object owned by the embedding interpreter may never be
    /// dropped, so the system calls this after printing the bus report, on every stop path.
    /// Idempotent: a second call releases nothing and says so by returning an empty list.
    pub fn release_devices(&mut self) -> Vec<String> {
        match self.bus.as_mut() {
            Some(b) => b.detach_devices(),
            None => Vec::new(),
        }
    }

    /// Attach the IOP control and 2746 workstation controllers.
    ///
    /// The four policy arguments are the controllers' declared policies: `retract_answer`
    /// (what follows the +RSP to a retract: `null`, `none` or `record`), `rh_only_arms` (an
    /// RH-only CD request arms the station's read), `resalt_flags` (an override of a
    /// media-change ResAlt entry's flag byte), `resalt_inline_entry` (the entry rides in the
    /// request record too).  `display` is the display unit's `(ccin, model)`; `None` attaches
    /// the default station (`display_stations()`).  `devices` are the other displays on the twinax
    /// station, `[(lu, ccin, model)]`, each refused the same way; `printers` the LU numbers of
    /// its printers.  `tape_unit` is the tape unit's resource key, if one is declared: its Read
    /// VPD is answered with the tape record (the density sets the guest takes from it);
    /// every other resource gets the generic one.  `lan_units` are the LAN adapter's and its
    /// port's keys: each one's Read VPD is answered with its card's record (the 2723's part
    /// number, the plant its serial names).  Answers the station attached, as
    /// `display_stations()` spells one.  A display the catalog does not describe raises
    /// `ValueError` and nothing is attached.
    #[allow(clippy::too_many_arguments)]
    pub fn attach_workstation_controller(
        &mut self,
        station_port: u16,
        resources: Vec<DeclaredResource>,
        vpd_fill: bool,
        retract_answer: &str,
        rh_only_arms: bool,
        kbd_lock: bool,
        resalt_flags: Option<u8>,
        resalt_inline_entry: bool,
        display: Option<(String, String)>,
        devices: Vec<(u8, String, String)>,
        printers: Vec<u8>,
        tape_unit: Option<u32>,
        lan_units: Vec<u32>,
    ) -> MachineResult<&'static solstice_devices::StationModel> {
        let Some(bridge) = self.bus.as_mut() else {
            return Err(MachineError::new("the bus is not armed"));
        };
        bridge
            .attach_control_and_workstation(
                station_port, resources, vpd_fill,
                retract_answer, rh_only_arms, kbd_lock, resalt_flags, resalt_inline_entry,
                display, devices, printers, tape_unit, lan_units,
            )
            .map_err(MachineError::new)
    }

    /// What a wire calls when a frame arrives for the port: the machine looks at the bus now,
    /// so a quiet line needs no timer looking at it (see `LanIoa`'s WIRE_POLL).
    pub fn wire_waker(&self) -> solstice_devices::Waker {
        let shared = self.shared.clone();
        Arc::new(move || shared.wire_arrived())
    }

    /// Attach the Ethernet port's controller (`lan-adapter`/`lan-port` units) to `wire`, which
    /// the port reads, writes and drops when the devices are released -- or at once, if the
    /// attach is refused; `None` leaves the declared port present but with no wire.  Needs the
    /// workstation controller -- and with it the IOP control connection -- attached first.
    ///
    /// `mac` is the adapter's burned-in address, six bytes.  `rate` is the machine's declared
    /// `clock.rate` (time-base ticks a second), which the port's times scale to; `None` = the
    /// rate they are written at (`lan::REFERENCE_RATE`).  `port_key` is the `lan-port` unit's
    /// resource-table key, which the port's error notifications name.
    pub fn attach_lan_wire(
        &mut self,
        mac: Vec<u8>,
        wire: Option<Box<dyn solstice_devices::EthernetPort>>,
        rate: Option<u64>,
        port_key: u32,
    ) -> MachineResult<()> {
        let mac: [u8; 6] = mac
            .as_slice()
            .try_into()
            .map_err(|_| MachineError::new("a MAC address is six bytes"))?;
        let Some(bridge) = self.bus.as_mut() else {
            return Err(MachineError::new("the bus is not armed"));
        };
        // The port's times scale to the declared clock rate: the one given, else the rate
        // they are written at (`lan::REFERENCE_RATE`, 51.2 MHz) -- not the clock policy's
        // default, which is no machine's declared rate and would stretch every time 2.5x.
        let rate = rate.unwrap_or_else(|| solstice_iop::lan::REFERENCE_RATE.value());
        bridge.attach_lan(wire, mac, rate, port_key).map_err(MachineError::new)
    }

    /// Attach the 2617 LAN IOP, an IOP of its own at bus card position `card`: its resources,
    /// its wire, its adapter's address (see `BusBridge::attach_lan_iop`).
    pub fn attach_lan_iop(
        &mut self,
        card: u8,
        resources: Vec<crate::busbridge::DeclaredResource>,
        mac: Vec<u8>,
        wire: Option<Box<dyn solstice_devices::EthernetPort>>,
    ) -> MachineResult<()> {
        let mac: [u8; 6] = mac
            .as_slice()
            .try_into()
            .map_err(|_| MachineError::new("a MAC address is six bytes"))?;
        let Some(bridge) = self.bus.as_mut() else {
            return Err(MachineError::new("the bus is not armed"));
        };
        bridge.attach_lan_iop(card, resources, wire, mac).map_err(MachineError::new)
    }

    /// What the display on `port` has on its screen (`solstice_devices::Rendered`): the rows,
    /// the attribute plane, the commands the datastream carried, the fields it defined, the
    /// cursor.  `None` if no display is attached there.
    ///
    /// The display that drew the screen says what is on it, so the narration needs no
    /// second decode of the outbound frame.
    pub fn console_screen(&self, port: u16, lu: u8) -> Option<solstice_devices::Rendered> {
        self.bus.as_ref()?.console_screen(port, lu)
    }

    /// Turn Text Assist on or off for the display with LU number `lu` on the twinax station
    /// on `port` (`Display::set_text_assist`).  `false` when the bus has no such display.
    pub fn set_text_assist(&mut self, port: u16, lu: u8, on: bool) -> bool {
        self.bus.as_mut().is_some_and(|b| b.set_text_assist(port, lu, on))
    }

    /// A 5250 datastream that repaints the screen of the display on `port`:
    /// Clear Unit, a Write To Display, the cells run-encoded, the fields and
    /// the cursor — the Save Screen image without its `04 12` lead.
    ///
    /// For the console transport's ATTACH path: the last frame the guest wrote may be a
    /// 7-byte `04 02` Save Screen order -- a command, not a picture.  `None` if no display
    /// is attached there; empty if the display cannot describe its screen, in which case the
    /// transport falls back to the last frame.
    pub fn console_image(&self, port: u16, lu: u8) -> Option<Vec<u8>> {
        self.bus.as_ref().and_then(|b| b.console_image(port, lu))
    }

    /// The "system available" state of the display on `port`, as its controller last set it
    /// (the display is its keeper).  `None` if no display is attached there.
    pub fn console_system_available(&self, port: u16, lu: u8) -> Option<bool> {
        self.bus.as_ref().and_then(|b| b.console_screen(port, lu)).map(|r| r.system_available)
    }

    /// An operator record from the console transport: row, column, AID, fields.
    ///
    /// Returns what the controller DID with it: `"accepted"`, `"held -- <why>"`,
    /// `"sysreq-sent -- <why>"`, `"sysreq-cancelled -- <why>"` or `"refused -- <why>"`: a
    /// keystroke that goes nowhere must say why.
    pub fn console_input(&mut self, port: u16, rec: &[u8], lu: u8) -> String {
        match self.bus.as_mut() {
            Some(b) => b.console_input(port, lu, rec),
            None => "no bus: the bus is not armed".to_string(),
        }
    }

    /// A key with no aid record from the console transport (`"sysreq"`, `"attn"`):
    /// what the controller did, `signal` / `sysreq` / `refused -- <why>`.
    pub fn console_key(&mut self, port: u16, key: &str, lu: u8) -> String {
        match self.bus.as_mut() {
            Some(b) => b.console_key(port, lu, key),
            None => "no bus: the bus is not armed".to_string(),
        }
    }

    /// The console's terminal rejected a write it was sent: `sense` is the negative response
    /// code it sent (four bytes), `write` the step of the write the link last relayed to that
    /// client (None: the station's last write), `lu` the device on the station it came from.
    /// What the controller did: `sent -- <the -RSP>` / `refused -- <why>`.
    pub fn console_negative(&mut self, port: u16, sense: &[u8], write: Option<u64>, lu: u8) -> String {
        match self.bus.as_mut() {
            Some(b) => b.console_negative(port, lu, sense, write),
            None => "no bus: the bus is not armed".to_string(),
        }
    }

    /// The writes the workstation controller answered with a negative response,
    /// `(rejected by the display, rejected by a client)`; `None` with no bus or no
    /// workstation controller.
    pub fn console_rejections(&self) -> Option<(u64, u64)> {
        self.bus.as_ref()?.console_rejections()
    }

    /// What the storage controller has served, for the front panel.
    pub fn storage_activity(&self) -> StorageActivity {
        self.bus.as_ref().map(|b| b.storage_activity()).unwrap_or_default()
    }

    /// The operations each disk unit has served, by its index in the order the units were
    /// attached (the chassis's declaration order), into `out`; empty with no bus.
    pub fn dasd_unit_ops(&self, out: &mut Vec<u64>) {
        match self.bus.as_ref() {
            Some(b) => b.dasd_unit_ops(out),
            None => out.clear(),
        }
    }

    /// **Everything the front panel samples, in one call**: the storage totals, the bus
    /// counters and the live IPCF connection count; all zeros with no bus.  See
    /// `busbridge::BusBridge::sample` for why it is one call and why the MAIN thread is the
    /// one that makes it.
    pub fn panel_sample(&self) -> BusSample {
        self.bus.as_ref().map(|b| b.sample()).unwrap_or_default()
    }

    /// Change the disc in the 6320 (`None`: eject), so a mid-run swap reaches the bus that
    /// is answering.
    pub fn load_optical(&mut self, disc: Option<&std::path::Path>) -> MachineResult<String> {
        match self.bus.as_mut() {
            Some(b) => b.mount_optical(disc),
            None => Err(MachineError::new("the bus is not armed")),
        }
    }

    /// The disc change the guest commanded since the last call, reported to the guest, with
    /// the report's line.
    pub fn take_guest_media(&mut self) -> Option<(crate::GuestMedia, String)> {
        self.bus.as_mut().and_then(|b| b.take_guest_media())
    }

    /// Change the cartridge in the tape unit (`None`: unload); `key` names the unit's
    /// resource.  The bus that is answering sees the change and reports it.
    pub fn load_tape(&mut self, cartridge: Option<&std::path::Path>, key: u32) -> MachineResult<String> {
        match self.bus.as_mut() {
            Some(b) => b.mount_tape(cartridge, key),
            None => Err(MachineError::new("the bus is not armed")),
        }
    }

    /// What each disk unit says about its last write: one describe line per
    /// unit in declaration order, joined with "\n".
    pub fn disk_unit(&self) -> String {
        self.bus.as_ref().map(|b| b.disk_sink()).unwrap_or_default()
    }

    /// The interrupt-stack base the guest programmed, once it has.
    pub fn ring_base(&self) -> Option<u64> {
        self.bus.as_ref()?.bus.units.first()?.ring.base()
    }

    // ------------------------------------------------- the service processor
    //
    // The five methods are the five slots of the guest's service-processor interface, which
    // is the whole CE-bus wire.  The device NEVER names a guest address: it is handed the
    // words the caller read and it returns the words a reply consists of -- the caller writes
    // them through its one sanctioned path.

    /// Build the service processor, once per machine.  `clock` is the battery-backed time of
    /// day, or `None` -- the guest's read then fails and it falls back to its built-in date,
    /// 1988-01-01.
    pub fn declare_service_processor(&mut self, clock: Option<ClockFields>) {
        self.sp = Some(Arc::new(Mutex::new(ServiceProcessor::new(SpDeclaration { clock }))));
    }

    /// The processor is powered by a service processor that is already up: the machine holds
    /// it beside whoever keeps the chassis powered.
    pub fn attach_service_processor(&mut self, sp: ServiceProcessorHandle) {
        self.sp = Some(sp);
        self.wire_service_processor_on_bus();
    }

    /// What the state file leaves out of the service processor (the panel's selections, a power
    /// request), for a debugger checkpoint to put back.
    pub fn service_processor_selections(&self) -> Option<solstice_sp::PanelSelections> {
        self.sp_lock().map(|sp| sp.selections())
    }

    /// The service processor's panel selections and power request as
    /// [`Machine::service_processor_selections`] took them.
    pub fn put_service_processor_selections(&mut self, s: solstice_sp::PanelSelections) {
        if let Some(mut sp) = self.sp_lock() {
            sp.put_selections(s);
        }
    }

    /// The service processor, held while it is used.
    fn sp_lock(&self) -> Option<MutexGuard<'_, ServiceProcessor>> {
        self.sp.as_ref().map(|sp| sp.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// What the service processor is to do with the processor's power, when something asked.
    pub fn service_processor_power_request(&self) -> Option<PowerRequest> {
        self.sp_lock()?.power_request()
    }

    /// The operator asks at the control panel for the processor's power to be cycled or
    /// removed.
    pub fn request_service_processor_power(&mut self, request: PowerRequest) {
        if let Some(mut sp) = self.sp_lock() {
            sp.request_power(request);
        }
    }

    /// Hand the declared service processor its battery clock as it now stands (before each
    /// time-of-day message: the device's clock does not advance by itself).  Only the clock
    /// changes.  False when no service processor has been declared.
    pub fn set_service_processor_clock(&mut self, clock: Option<ClockFields>) -> bool {
        match self.sp_lock() {
            Some(mut sp) => {
                sp.set_clock(clock);
                true
            }
            None => false,
        }
    }

    /// Declare the service processor's control panel as it stands at power-on: the keylock's
    /// position (one-hot, as the IPL parameter block encodes it) and the IPL type selected (0 A,
    /// 1 B, 2 C, 3 D).  With either `None` the panel-status read declines.  False when no service
    /// processor has been declared.
    pub fn declare_service_processor_panel(&mut self, keylock: Option<u8>, ipl_type: Option<u8>) -> bool {
        match self.sp_lock() {
            Some(mut sp) => {
                sp.declare_panel(keylock, ipl_type);
                true
            }
            None => false,
        }
    }

    /// The operator turned the keylock (one-hot): the system sees it at its next panel-status
    /// read.
    pub fn set_service_processor_keylock(&mut self, keylock: u8) {
        if let Some(mut sp) = self.sp_lock() {
            sp.set_keylock(keylock);
        }
    }

    /// The operator selected the IPL type the next IPL takes (0 A, 1 B, 2 C, 3 D).
    pub fn select_service_processor_ipl_type(&mut self, ipl_type: u8) {
        if let Some(mut sp) = self.sp_lock() {
            sp.select_ipl_type(ipl_type);
        }
    }

    /// Deliver a physical control-panel function through its SPD interrupt ring.
    pub fn deliver_service_processor_function(&mut self, function: u8) -> Result<(), &'static str> {
        if !self.sp_on_bus {
            return Err("panel service functions require the physical service processor");
        }
        let ce = self.sp_lock().ok_or("no service processor")?.function_notification(function)?;
        let mut bytes = [0u8; 12];
        bytes[..4].copy_from_slice(&ce.typ.to_be_bytes());
        bytes[4..8].copy_from_slice(&ce.w4.to_be_bytes());
        bytes[8..].copy_from_slice(&ce.w8.to_be_bytes());
        let step = self.cpu.steps();
        self.bus.as_mut().ok_or("no SPD bus")?.bus.notify_service_processor(bytes.into(), step)
    }

    /// The keylock's position as the service processor's panel holds it, one-hot.
    pub fn service_processor_keylock(&self) -> Option<u8> {
        self.sp_lock()?.keylock()
    }

    /// IPL type writes the system made in this IPL.
    pub fn service_processor_ipl_type_writes(&self) -> u64 {
        self.sp_lock().map_or(0, |sp| sp.ipl_type_writes())
    }

    /// Vtable slot `+0x08` -- CE-bus message send `(msg, flag)`: what the service processor
    /// did with it (`Answer`).  A performed message owes an ack, which `(w4, w8)` the reply
    /// carries; `service_processor_receive_ack` hands them over again, so the caller may
    /// ignore them here.  With no service processor declared, every message is declined.
    pub fn service_processor_send(&mut self, typ: u32, w4: u32, w8: u32, flag: u32, step: u64) -> Answer {
        match self.sp_lock() {
            Some(mut sp) => sp.send(CeMessage::new(typ, w4, w8), flag, step),
            None => Answer::Decline(Reason::NoServiceProcessor),
        }
    }

    /// Vtable slot `+0x10` -- CE-bus message send, resident `(msg, buf)`.
    pub fn service_processor_send_resident(&mut self, typ: u32, w4: u32, w8: u32, step: u64) -> Answer {
        match self.sp_lock() {
            Some(mut sp) => sp.send_resident(CeMessage::new(typ, w4, w8), step),
            None => Answer::Decline(Reason::NoServiceProcessor),
        }
    }

    /// Vtable slot `+0x18` -- ack receive, synchronous `(ack)`: whether an ack is owed, and
    /// what the system writes into the guest's ack at `+0x04`/`+0x08` (the TOD read carries
    /// fields, the panel-status read a word).  The ack's `+0x00` word is NEVER written: the
    /// caller's own constructor already leaves byte 2 -- the return code the caller reads --
    /// zero.
    pub fn service_processor_receive_ack(&mut self, step: u64) -> AckReply {
        match self.sp_lock() {
            Some(mut sp) => sp.ack_synch_receive(step),
            None => AckReply::None,
        }
    }

    /// Vtable slot `+0x20` -- ack receive, asynchronous `()`: whether an ack is owed (the SRC
    /// display's success arm asks for its ack here); the caller reads nothing of it.
    pub fn service_processor_receive_async_ack(&mut self, step: u64) -> Answer {
        match self.sp_lock() {
            Some(mut sp) => sp.ack_asynch_receive(step),
            None => Answer::Decline(Reason::NoServiceProcessor),
        }
    }

    /// Vtable slot `+0x28` -- DMA to SP `(len, buf, spAddr, flag)`.  The caller has already
    /// read the bytes out of the guest.
    pub fn service_processor_dma(&mut self, data: Vec<u8>, sp_addr: u64, step: u64) -> u32 {
        let Some(mut sp) = self.sp_lock() else { return 1 };
        sp.dma_to_sp(&data, sp_addr, step)
    }

    /// The service processor's non-volatile store: `[(VPD-write type, record bytes)]`.
    pub fn service_processor_nv(&self) -> Vec<(u32, Vec<u8>)> {
        match self.sp_lock() {
            Some(sp) => sp.nv().iter().map(|(t, r)| (*t, r.clone())).collect(),
            None => Vec::new(),
        }
    }

    /// How many records the service processor has written into its store since it was built:
    /// rises by one on every write, so the host persists the store when it advances.
    pub fn service_processor_nv_generation(&self) -> u64 {
        self.sp_lock().map_or(0, |sp| sp.nv_generation())
    }

    /// Load the store the chassis kept, before the first message of a run.
    pub fn service_processor_load_nv(&mut self, records: Vec<(u32, Vec<u8>)>) {
        if let Some(mut sp) = self.sp_lock() {
            sp.load_nv(records.into_iter().collect());
        }
    }

    /// DST's log-entry append was called with a null log object.
    pub fn service_processor_skip_null_log(&mut self) {
        if let Some(mut sp) = self.sp_lock() {
            sp.note_log_skip();
        }
    }

    /// Something dispatched through a slot of the interface without going through one of
    /// the five methods, and landed on the pure-virtual target.  Returns the running count;
    /// it must stay 0.
    pub fn service_processor_pure_virtual(&mut self) -> u64 {
        match self.sp_lock() {
            Some(mut sp) => sp.note_pure_virtual(),
            None => 0,
        }
    }

    /// The front panel as the service processor keeps it (`solstice_sp::Panel`): the words,
    /// how many are lit, the last SRC and its step, the displays.
    pub fn panel(&self) -> Option<Panel> {
        Some(self.sp_lock()?.panel().clone())
    }

    /// The IPL type the service processor's panel holds, which the next IPL takes (0 A, 1 B,
    /// 2 C, 3 D), or `None`.
    pub fn service_processor_ipl_type(&self) -> Option<u8> {
        self.sp_lock()?.ipl_type()
    }

    /// The battery clock as declared, or `None`.
    pub fn service_processor_clock(&self) -> Option<ClockFields> {
        self.sp_lock()?.clock()
    }

    /// The service processor's counters (`solstice_sp::SpCounters`): the sends and acks, the
    /// DMA, the log appends skipped, the abstract-method hits, and `by_type` -- every type
    /// the interface saw, answered or not, in type order.  `None` with no service processor.
    pub fn service_processor_counters(&self) -> Option<SpCounters> {
        Some(self.sp_lock()?.counters().clone())
    }

    /// `[(name, value, source)]` -- what the SP asserts, for the `CONFIG|`
    /// banner.
    pub fn service_processor_declarations(&self) -> Vec<(String, String, String)> {
        let Some(sp) = self.sp_lock() else {
            return Vec::new();
        };
        sp.declarations()
            .into_iter()
            .map(|(k, v, s)| (k.to_string(), v, s.to_string()))
            .collect()
    }

    /// The CE type's name, or `None` when the type has no known name.
    pub fn ce_message_name(typ: u32) -> Option<String> {
        solstice_sp::type_name(typ).map(|s| s.to_string())
    }

    // ------------------------------------------------------------------ running

    /// Run from effective address `start` for up to `budget` instructions, with `sys` the
    /// system the lap calls out to.
    ///
    /// A stop requested before the call is dropped: the run starts clean.  `sys.callout` is
    /// called at every callout address, at the callout deadline and wherever else the
    /// processor was asked to hand control back, when the system holds the callout; a deadline
    /// or the external line alone is the machine's own work, with `sys.work` handed the
    /// system's share of it.  An error the system returns propagates out of `run` with the
    /// machine stopped where it stood.  Architected interrupts are delivered to the guest
    /// here; everything else returns as an `Exit` whose `trap` says what the machine could not
    /// service.
    pub fn run(&mut self, start: u64, budget: u64, sys: &mut dyn Callouts<P, M>) -> MachineResult<RunExit<M::Record>> {
        self.cpu.host_mut().clear_stop();
        self.cpu.set_pc(start);
        let begin = self.cpu.steps();
        loop {
            let left = budget.saturating_sub(self.cpu.steps().wrapping_sub(begin));
            let out = Processor::run(&mut self.cpu, left);
            let retired = self.cpu.steps();
            self.publish();
            match out {
                Exit::Done => return Ok(RunExit { reason: "done", retired, trap: None }),
                Exit::Stopped => return Ok(RunExit { reason: "stopped", retired, trap: None }),
                Exit::Idle { deadline, .. } => {
                    //  the processor's own idle, recognised by its properties (PowerPC AS: the
                    //  hardware idle loop): served as the idle request is, and the loop resumes
                    //  at its anchor
                    self.serve_hint_spin(deadline);
                    if let Some(every) = self.idle_service_every {
                        if self.idle_service_last.elapsed() >= every {
                            self.idle_service_last = std::time::Instant::now();
                            let ea = self.cpu.pc();
                            self.publish();
                            sys.work(self, crate::sched::work::SERVICE, ea, 0, false)?;
                            if self.cpu.host().stop_requested() {
                                return Ok(RunExit { reason: "stopped", retired: self.cpu.steps(), trap: None });
                            }
                        }
                    }
                    continue;
                }
                Exit::Trapped(t) => match self.model.on_trap(&mut self.cpu, t, &mut self.position) {
                    //  the model classifies, decides, delivers or services; what is the
                    //  machine's -- the idle service, the bus -- it asks for here
                    Verdict::Resume => continue,
                    Verdict::Idle { until } => {
                        let counted = self.serve_idle(until, NapPrecision::Timer);
                        self.model.idle_served(counted);
                        continue;
                    }
                    Verdict::BusStore { pc, origin, ea, value, size } => {
                        if let Some(bridge) = self.bus.as_mut() {
                            bridge.bus.access.origin = solstice_bus::access::Origin { pc: origin, size };
                        }
                        if !self.bus_store(ea, value) {
                            continue;
                        }
                        let rec = self.model.bus_crossing(&self.cpu, pc, &mut self.position);
                        return Ok(RunExit { reason: "trap", retired, trap: Some(rec) });
                    }
                    Verdict::Delivered(rec) => {
                        sys.delivered_interrupt(&rec, retired);
                        continue;
                    }
                    Verdict::HandBack(rec) => return Ok(RunExit { reason: "trap", retired, trap: Some(rec) }),
                },
                Exit::Callout { ea, real } => {
                    let reason = self.cpu.host().reason();
                    self.position = Some((ea, real));
                    self.check_vector(retired, ea);
                    if !self.system_holds(ea, real, reason) {
                        //  a deadline or the external line, and nothing the system armed: the
                        //  machine's own work, with the system's periodic work handed to it
                        self.service(ea, real, sys)?;
                        continue;
                    }
                    sys.callout(self, ea, real, reason, retired)?;
                }
            }
        }
    }

    // ------------------------------------------------------------------ the machine's time

    /// Declare the clock policy, once (`crate::sched::ClockPolicy`): the declared rate in
    /// time-base ticks per second (at least 1), whether the time base follows the wall clock,
    /// whether the idle request is honoured and how, the jump and nap maxima, the bus cap on
    /// a jump.
    pub fn declare_clock_policy(&mut self, policy: crate::ClockPolicy) {
        self.time.policy = crate::ClockPolicy { rate: policy.rate.max(1), ..policy };
    }

    /// Declare the epoch mirror: on, watch only, the effective address of the guest's epoch
    /// doubleword, and how many moves are narrated in full (then one in 256).  Polled at every
    /// multiple of the epoch period the schedule declares.
    pub fn declare_epoch_mirror(&mut self, on: bool, observe: bool, ea: u64, log: u64) {
        let e = &mut self.time.epoch;
        e.on = on;
        e.observe = observe;
        e.ea = ea;
        e.log = log;
    }

    /// The host clock's ledger (`crate::sched::HostClock`): when it first ticked, its bumps,
    /// the ticks it added.
    pub fn clock_host_report(&self) -> crate::HostClock {
        self.time.host.clone()
    }

    /// The idle service's ledger (`crate::sched::IdleLedger`), as it stands.
    pub fn idle_report(&self) -> crate::IdleLedger {
        self.time.idle.clone()
    }

    /// Consecutive idle requests with no external interrupt raised between them; the system
    /// clears it (an event: the guest is no longer idle).
    pub fn idle_streak(&self) -> u64 {
        self.time.idle.streak
    }

    pub fn set_idle_streak(&mut self, v: u64) {
        self.time.idle.streak = v;
    }

    /// The guest issued an idle request since the system last cleared this.
    pub fn lap_idle(&self) -> bool {
        self.time.idle.lap_idle
    }

    pub fn set_lap_idle(&mut self, v: bool) {
        self.time.idle.lap_idle = v;
    }

    /// The machine's cross-thread cells (`Shared`): hold it, and read it from any thread.
    pub fn shared(&self) -> Shared {
        self.publish();
        Shared(self.shared.clone())
    }

    // ------------------------------------------------------------------ the deadline scheduler

    /// Declare the scheduler's periodic work: the service tick's period, the stall window, the
    /// heartbeat's period (a power of two), the epoch poll's period (a power of two, or `None`),
    /// the external interrupt's vector, the external raises declared for given steps
    /// (`[(step, source, provenance)]`), and whether the system holds every callout.  The service
    /// tick is first due at once and the processor calls out at the next instruction.
    #[allow(clippy::too_many_arguments)]
    pub fn declare_schedule(&mut self, service_every: u64, stall_window: u64, heartbeat: u64,
                        epoch_every: Option<u64>, ext_vector: u64, raises: Vec<(u64, u32, String)>,
                        hold_all: bool) {
        {
            let s = &mut self.sched;
            s.service_every = service_every.max(1);
            s.service_at = 0;
            s.stall_window = stall_window;
            s.heartbeat_mask = heartbeat.max(1) - 1;
            s.epoch_mask = epoch_every.map(|k| k.max(1) - 1);
            let mut r = raises;
            r.sort_by_key(|x| x.0);
            s.raises = r.into();
        }
        self.ext_vector = ext_vector;
        self.hold_all = hold_all;
        self.cpu.host_mut().set_deadline(0);
    }

    /// Run the host's service work every `every` of wall time while the processor idles
    /// (see `idle_service_every`).
    pub fn declare_idle_service(&mut self, every: Option<std::time::Duration>) {
        self.idle_service_every = every;
    }

    /// The system's next registered deadline (`1 << 62` = none): the processor calls out no
    /// later.
    pub fn set_deadline(&mut self, step: u64) {
        self.sched.system_due = step;
        lower_deadline(&mut self.cpu, step.min(i64::MAX as u64) as i64);
    }

    /// The run loop's own idle sleep: nap `secs` of host time, or until the bus should look --
    /// a frame arriving on the LAN port's wire or an operator record (`Shared.input_arrived`)
    /// unparks it, and one already waiting ends it at once.  The
    /// nap the idle wait takes, for the run loop's console-idle stall and idle hold.  Cut
    /// short, the processor calls out at the next instruction, so the bus takes the frame at
    /// once.  True when the nap was cut short (counted in `naps_cut`).
    pub fn nap(&mut self, secs: f64) -> bool {
        let shared = self.shared.clone();
        let cut = shared.nap(secs);
        if cut {
            let step = self.cpu.steps();
            lower_deadline(&mut self.cpu, step as i64 + 1);
        }
        cut
    }

    /// [`Machine::nap`] between laps: also ended, early and not cut, by a host debugger's
    /// pause ([`Shared::wake_nap`]); the run loop takes the pause before the next lap.
    pub fn nap_between_laps(&mut self, secs: f64) -> bool {
        let shared = self.shared.clone();
        let cut = shared.nap_with(secs, true, true);
        if cut {
            let step = self.cpu.steps();
            lower_deadline(&mut self.cpu, step as i64 + 1);
        }
        cut
    }

    /// The bus looks at the next instruction (a record arrived, a disc changed).  Main thread;
    /// another thread uses `Shared.input_arrived`.
    pub fn bus_look_now(&mut self) {
        let step = self.cpu.steps();
        self.link.due = step as i64;
        lower_deadline(&mut self.cpu, step as i64 + 1);
    }

    /// Where the processor last crossed to the machine: `(ea, real)` of the instruction at the
    /// last callout, reserved-opcode word or trap handed back, or `None` before the first.
    pub fn position(&self) -> Option<(u64, u64)> {
        self.position
    }

    /// The scheduler's ledger: `(why, won)`, each `[(index, count)]` in first-seen order --
    /// why 0 scheduled, 1 a queued source polled, 2 a presented source polled; won 0 a declared
    /// raise, 1 the heartbeat, 2 the stall window, 3 the service tick, 4 a registered deadline,
    /// 5 the bus.
    pub fn schedule_report(&self) -> (ScheduleTally, ScheduleTally) {
        let s = &self.sched;
        (s.why.0.clone(), s.won.0.clone())
    }

    /// The external deliveries since the last call, in order; the ledger keeps its window.
    pub fn take_deliveries(&mut self) -> Vec<DeliveryRow> {
        std::mem::take(&mut self.deliveries.unread)
    }

    /// The delivery ledger's rolling tail (0 = unbounded).
    pub fn set_delivery_log_keep(&mut self, keep: usize) {
        self.deliveries.rows.keep = keep;
    }

    /// A stop the machine decided since the last call.
    pub fn take_machine_stop(&mut self) -> Option<MachineStop> {
        self.machine_stop.take()
    }

    /// Whether a stop has been requested and not yet taken.
    pub fn stop_requested(&self) -> bool {
        self.cpu.host().stop_requested()
    }

    /// Read `n` bytes of storage at real address `real`.
    pub fn read_real(&self, real: u64, n: usize) -> MachineResult<Vec<u8>> {
        let mut buf = vec![0u8; n];
        self.cpu.store().read(real, &mut buf).map_err(|u| MachineError::new(format!("unmapped real address {:#x}", u.addr)))?;
        Ok(buf)
    }

    /// A host write of `data` at real address `real`: it clears the tags it covers and
    /// invalidates any cached translation it may have changed.  `source` labels it for the
    /// tag-provenance ledger (3 DMA, 4 the object placer, 5 any other host write, the
    /// default).  Returns how many tagged quadwords it cleared.
    pub fn write_real(&mut self, real: u64, data: &[u8], source: Option<u8>) -> MachineResult<u64> {
        let bytes = data.to_vec();
        let cpu = &mut self.cpu;
        let cleared = cpu.foreign_wrote(real, bytes.len() as u64, source.unwrap_or(solstice_processor::loss::HOST));
        let out = cpu.store_mut().write(real, &bytes);
        out.map_err(|u| MachineError::new(format!("unmapped real address {:#x}", u.addr)))?;
        Ok(cleared)
    }

    /// Attach the bus: its number, the IOP's bus unit number and the IOP's CCIN as the four characters
    /// it is ("6756"), encoded here by the cp037 table every declaration goes through.
    pub fn attach_bus(&mut self, bus: u8, unit: solstice_bus::BusUnit, iop_ccin: &str) -> MachineResult<()> {
        let bytes = solstice_iop::declarations::cp037_field(iop_ccin, 4, "CCIN", 0)
            .map_err(|e| MachineError::new(format!("attach_bus: {e:?}")))?;
        let word = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        self.bus = Some(BusBridge::new(bus, unit, word));
        self.wire_service_processor_on_bus();
        Ok(())
    }

    /// What the bus does with a store it neither acts on nor names as without effect: stop the
    /// run (the hardware environment) or count it (the simulator environment, the default).
    pub fn declare_bus_unhandled(&mut self, policy: solstice_bus::access::UnhandledAccess) {
        if let Some(bridge) = self.bus.as_mut() {
            bridge.bus.access.policy = policy;
        }
    }

    /// The bus's ledger of stores without effect and unhandled stores, for the report.
    pub fn bus_access_report(&self) -> Vec<String> {
        self.bus.as_ref().map(|b| b.bus.access.report_lines()).unwrap_or_default()
    }

    /// The service processor is a unit of the bus -- units 0 and 1 (the hardware environment).  It
    /// is put on the bus as soon as both are attached, whichever comes second.
    pub fn declare_service_processor_on_bus(&mut self) {
        self.sp_on_bus = true;
        self.wire_service_processor_on_bus();
    }

    /// Declare the service processor's battery clock: what its unit on the bus asks before it
    /// answers a time-of-day read or takes a write, so the clock answers as it stands at that
    /// instant (the system asks the same clock on the simulator environment's interface path).
    pub fn declare_battery_clock(&mut self, battery: BatteryClockHandle) {
        self.battery = Some(battery);
        self.wire_service_processor_on_bus();
    }

    fn wire_service_processor_on_bus(&mut self) {
        if !self.sp_on_bus {
            return;
        }
        if let (Some(sp), Some(bridge)) = (self.sp.clone(), self.bus.as_mut()) {
            bridge.attach_service_processor(sp, self.battery.clone());
        }
    }

    /// Everything the bus wants done since the last call, in order, as `BusEvent`s.
    pub fn bus_events(&mut self) -> Vec<BusEvent> {
        let Some(bridge) = self.bus.as_mut() else { return Vec::new() };
        bridge.sink.drain().into_iter().filter_map(BusEvent::of).collect()
    }

    /// Report, or stop reporting, the bus's provenance events (`provenance`, a host debugger's
    /// display trace): where each command's DATA-OUT lay, each inbound record posted.
    pub fn set_bus_provenance(&mut self, on: bool) {
        if let Some(bridge) = self.bus.as_mut() {
            bridge.bus.set_provenance(on);
        }
    }
}

impl BusEvent {
    /// The machine's form of one bus event; `None` for a metric (published, not handed on).
    pub fn of(e: solstice_bus::sink::Event) -> Option<BusEvent> {
        use solstice_bus::sink::Event;
        use solstice_bus::ConsoleEvent;
        let ev = match e {
            //  raised into the controller where the bus left it (`raise_bus_externals`);
            //  one that got here would be a raise nobody took, so it is not dropped quietly
            Event::RaiseExternal { xirr } => BusEvent {
                kind: "halt".into(),
                text: format!("the bus raised external {xirr:#x} outside the machine's reach"),
                ..Default::default()
            },
            //  handed to the model where the bus left it, as its externals are
            Event::RegisterSet { ea, bits } => BusEvent {
                kind: "halt".into(),
                text: format!("the bus set bits {bits:#x} at ea {ea:#x} outside the machine's reach"),
                ..Default::default()
            },
            Event::Console(ConsoleEvent::Write { step, conn, port, lu, lsid: _, kind, definite, frame }) => BusEvent {
                kind: "console_write".into(),
                step,
                conn,
                port,
                lu,
                record_kind: kind.name().into(),
                definite,
                length: frame.len() as u64,
                bytes: frame,
                ..Default::default()
            },
            Event::Console(ConsoleEvent::Discard { step, port, lu, reason, records }) => BusEvent {
                kind: "console_discard".into(),
                step,
                port,
                lu,
                text: reason,
                records: records as u64,
                ..Default::default()
            },
            Event::Console(ConsoleEvent::Repaint { step, port, lu, why }) => BusEvent {
                kind: "console_repaint".into(),
                step,
                port,
                lu,
                text: why,
                ..Default::default()
            },
            Event::Console(ConsoleEvent::Rejected { step, port, lu, sense, why }) => BusEvent {
                kind: "console_rejected".into(),
                step,
                port,
                lu,
                sense,
                text: why,
                ..Default::default()
            },
            Event::Console(ConsoleEvent::Availability { step, port, lu, system_available, what }) => {
                BusEvent {
                    kind: "console_availability".into(),
                    step,
                    port,
                    lu,
                    system_available,
                    text: what,
                    ..Default::default()
                }
            }
            Event::Posted { slot, kind, request_id, status, record } => BusEvent {
                kind: "posted".into(),
                slot,
                request_id,
                record_kind: kind.to_string(),
                status,
                bytes: record,
                ..Default::default()
            },
            Event::Filled { code, bytes, digest, head } => BusEvent {
                kind: "filled".into(),
                code,
                length: bytes,
                digest,
                bytes: head,
                ..Default::default()
            },
            Event::Declined(d) => BusEvent { kind: "declined".into(), text: d.reason, ..Default::default() },
            Event::Halt(h) => BusEvent { kind: "halt".into(), text: h.what, ..Default::default() },
            Event::ServiceProcessorTakes { message, takes } => BusEvent {
                kind: match takes {
                    solstice_bus::SpTakes::Ipl => "sp_ipl",
                    solstice_bus::SpTakes::PowerOff => "sp_power_off",
                }
                .into(),
                source: message,
                ..Default::default()
            },
            Event::Trace(t) => BusEvent { kind: "trace".into(), text: t, ..Default::default() },
            Event::Provenance(p) => BusEvent { kind: "provenance".into(), provenance: Some(p), ..Default::default() },
            Event::Metric { .. } => return None,
        };
        Some(ev)
    }

    /// The console event a `console_*` event is, as the bus raised it (`of`'s inverse); `None`
    /// for any other kind.
    pub fn console(&self) -> Option<solstice_bus::ConsoleEvent> {
        use solstice_bus::ConsoleEvent;
        let (step, port, lu) = (self.step, self.port, self.lu);
        Some(match self.kind.as_str() {
            "console_write" => ConsoleEvent::Write {
                step,
                conn: self.conn,
                port,
                lu,
                lsid: 0,
                kind: solstice_bus::ioa::WriteKind::named(&self.record_kind)?,
                definite: self.definite,
                frame: self.bytes.clone(),
            },
            "console_discard" => ConsoleEvent::Discard { step, port, lu, reason: self.text.clone(), records: self.records as usize },
            "console_repaint" => ConsoleEvent::Repaint { step, port, lu, why: self.text.clone() },
            "console_rejected" => ConsoleEvent::Rejected { step, port, lu, sense: self.sense, why: self.text.clone() },
            "console_availability" => ConsoleEvent::Availability { step, port, lu, system_available: self.system_available, what: self.text.clone() },
            _ => return None,
        })
    }
}

// ---- the state file (`solstice_formats::state`)
//
// Over a processor whose state is written in the machine's state file.

impl<P, M> Machine<P, M>
where
    P: for<'a> Processor<StateWriter = Writer, StateReader<'a> = Reader<'a>, StateError = StateError>,
    M: MachineModel<P>,
{

    /// The machine's state as sections of `f`: `CPU_` the processor, `MEM_` its storage, `MACH`
    /// the machine's own (the interrupt presentation, the scheduler, the bus link, time, and the
    /// model's: its declarations and ledgers, at the places `StatePart` names), `SP__` the
    /// service processor and `BUS_` the bus with every controller and unit on it.  What a host holds -- the MMIO closure, the cells another
    /// thread shares -- is not state: the build re-establishes it.
    pub fn save_state(&self, f: &mut solstice_formats::state::File) -> Result<(), StateError> {
        self.save_state_as(f, solstice_bus::bus::STATE_VERSION)
    }

    /// [`Machine::save_state`] with `BUS_` at version `bus_version`: a state read at an earlier
    /// version is saved again at that version, to be compared with what was read.
    pub fn save_state_as(&self, f: &mut solstice_formats::state::File, bus_version: u16) -> Result<(), StateError> {
        self.save_state_versions(f, P::STATE_VERSION, bus_version)
    }

    /// [`Machine::save_state`] with `CPU_` at version `cpu_version` and `BUS_` at `bus_version`:
    /// the versions a state was read at, to save it again as it was read.
    pub fn save_state_versions(&self, f: &mut solstice_formats::state::File, cpu_version: u16, bus_version: u16) -> Result<(), StateError> {
        f.section("CPU_", cpu_version, |w| self.cpu.save_state_at(w, cpu_version))?;
        f.section("MEM_", 1, |w| self.cpu.save_store(w))?;
        f.section("MACH", 1, |w| self.save_own(w))?;
        if let Some(sp) = self.sp_lock() {
            f.section("SP__", 1, |w| w.put(&*sp))?;
        }
        if let Some(bus) = &self.bus {
            let mut w = solstice_formats::state::Writer::new();
            bus.save_state(&mut w, bus_version)?;
            f.add("BUS_", bus_version, w.into_bytes())?;
        }
        Ok(())
    }

    fn save_own(&self, w: &mut Writer) {
        self.model.save_part(w, StatePart::Head);
        w.put(&*self.pres.borrow());
        w.bool(self.ext_native.get());
        self.model.save_part(w, StatePart::AfterLine);
        w.put(&self.link);
        w.put(&self.ext_why);
        self.model.save_part(w, StatePart::AfterLink);
        w.put(&self.time.policy);
        w.put(&self.time.idle);
        w.put(&self.time.host);
        w.put(&self.time.epoch);
        w.put(&self.sched);
        w.put(&self.deliveries);
        w.u64(self.ext_vector);
        w.bool(self.hold_all);
        w.put(&self.machine_stop);
        w.put(&self.position);
    }

    fn load_own(&mut self, r: &mut Reader) -> Result<(), StateError> {
        self.model.load_part(r, StatePart::Head)?;
        *self.pres.borrow_mut() = r.get()?;
        self.ext_native.set(r.bool()?);
        self.model.load_part(r, StatePart::AfterLine)?;
        self.link = r.get()?;
        self.ext_why = r.get()?;
        self.model.load_part(r, StatePart::AfterLink)?;
        self.time.policy = r.get()?;
        self.time.idle = r.get()?;
        self.time.host = r.get()?;
        self.time.epoch = r.get()?;
        self.sched = r.get()?;
        self.deliveries = r.get()?;
        self.ext_vector = r.u64()?;
        self.hold_all = r.bool()?;
        self.machine_stop = r.get()?;
        self.position = r.get()?;
        Ok(())
    }

    /// The storage extents a saved machine had -- main store's length and each region `(lo,
    /// hi)` -- for the system to attach what the build did not before [`Machine::load_state`].
    pub fn saved_storage(p: &solstice_formats::state::Parsed) -> Result<(u64, Vec<(u64, u64)>), StateError> {
        let mut r = p.require("MEM_")?.reader(&[1])?;
        P::saved_store(&mut r)
    }

    /// The state [`Machine::save_state`] wrote, read over this machine -- which must be built
    /// as the saved one was (the same main store, regions, service processor and bus): each
    /// section is refused by name when it does not fit, and a section the machine has and the
    /// state lacks (or the reverse) is refused.
    pub fn load_state(&mut self, p: &solstice_formats::state::Parsed) -> Result<(), StateError> {
        let s = p.require("CPU_")?;
        let mut r = s.reader(P::STATE_VERSIONS_READ)?;
        self.cpu.load_state_at(&mut r, s.version)?;
        r.finish()?;
        let mut r = p.require("MEM_")?.reader(&[1])?;
        self.cpu.load_store(&mut r)?;
        r.finish()?;
        let mut r = p.require("MACH")?.reader(&[1])?;
        self.load_own(&mut r)?;
        r.finish()?;
        match (self.sp_lock(), p.get("SP__")) {
            (Some(mut sp), Some(s)) => {
                let mut r = s.reader(&[1])?;
                *sp = r.get()?;
                r.finish()?;
            }
            (None, None) => {}
            (have, _) => {
                return Err(StateError::new(format!(
                    "the service processor is {} here and {} in the state",
                    if have.is_some() { "declared" } else { "absent" },
                    if have.is_some() { "absent" } else { "present" }
                )))
            }
        }
        match (&mut self.bus, p.get("BUS_")) {
            (Some(bus), Some(s)) => {
                let mut r = s.reader(solstice_bus::bus::STATE_VERSIONS_READ)?;
                bus.load_state(&mut r, s.version)?;
                r.finish()?;
            }
            (None, None) => {}
            (have, _) => {
                return Err(StateError::new(format!(
                    "the bus is {} here and {} in the state",
                    if have.is_some() { "armed" } else { "absent" },
                    if have.is_some() { "absent" } else { "present" }
                )))
            }
        }
        self.publish();
        Ok(())
    }
}

/// The Ethernet port's end-of-run report: `LanIoa::report`'s counters by name (frames
/// in/out/dropped/ignored/discarded, the wire's overflow, ARP unresolved/not learned, looks
/// and active looks, commands, SAPs open, the line's configuration), `wire` (the wire's
/// description), and the link's `wire_arrivals` and `naps_cut`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanReport {
    pub counters: Vec<(&'static str, u64)>,
    pub wire: String,
    pub wire_arrivals: u64,
    pub naps_cut: u64,
}

impl LanReport {
    /// The counter named `key`, or 0 when the port does not report one.
    pub fn count(&self, key: &str) -> u64 {
        self.counters.iter().find(|(k, _)| *k == key).map_or(0, |(_, v)| *v)
    }

    /// Whether the port reports a counter named `key` at all (some are reported only once
    /// the line is configured).
    pub fn has(&self, key: &str) -> bool {
        self.counters.iter().any(|(k, _)| *k == key)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_default_external_vector_is_where_the_processor_enters_it() {
        use solstice_cpu_ppcas::regs::vector;
        assert_eq!(super::EXT_VECTOR, vector::entry(vector::EXTERNAL));
    }

    /// Nap `secs` on another thread with `precision`, and once the nap has begun call
    /// `arrive` from this one: how long the nap took, and whether it was cut.
    fn nap_cut_by(precision: super::NapPrecision, secs: f64, arrive: impl FnOnce(&super::Shared)) -> (std::time::Duration, bool) {
        let shared = super::Shared::new();
        let napper = {
            let s = shared.0.clone();
            std::thread::spawn(move || {
                let t0 = std::time::Instant::now();
                let cut = match precision {
                    super::NapPrecision::Timer => s.nap(secs),
                    super::NapPrecision::Exact => s.nap_exact(secs),
                };
                (t0.elapsed(), cut)
            })
        };
        // The nap has begun once its thread is registered to be unparked.
        while shared.0.napper.lock().unwrap().is_none() {
            std::thread::yield_now();
        }
        arrive(&shared);
        let took = napper.join().unwrap();
        assert_eq!(shared.naps_cut(), u64::from(took.1), "a cut nap is counted, an uncut one is not");
        took
    }

    #[test]
    fn an_operator_record_arriving_during_an_idle_nap_ends_it() {
        for precision in [super::NapPrecision::Timer, super::NapPrecision::Exact] {
            let (took, cut) = nap_cut_by(precision, 10.0, |s| s.input_arrived());
            assert!(cut, "{precision:?}: the record cut the nap");
            assert!(took < std::time::Duration::from_secs(1), "{precision:?}: the nap took {took:?} of its 10 s");
        }
    }

    #[test]
    fn a_frame_arriving_during_an_idle_nap_ends_it_and_is_counted_as_the_wires() {
        let (took, cut) = nap_cut_by(super::NapPrecision::Timer, 10.0, |s| {
            s.0.wire_arrived();
            assert_eq!(s.wire_arrivals(), 1);
        });
        assert!(cut && took < std::time::Duration::from_secs(1), "cut {cut}, took {took:?}");
    }

    /// A nap on another thread (`between`: one the run loop takes between laps, else the idle
    /// request's in a lap) and a debugger's pause asked once it has begun: how long it took,
    /// whether it was cut.
    fn nap_woken(between: bool, secs: f64) -> (std::time::Duration, bool) {
        let shared = super::Shared::new();
        let napper = {
            let s = shared.0.clone();
            std::thread::spawn(move || {
                let t0 = std::time::Instant::now();
                let cut = s.nap_with(secs, true, between);
                (t0.elapsed(), cut)
            })
        };
        while shared.0.napper.lock().unwrap().is_none() {
            std::thread::yield_now();
        }
        shared.wake_nap();
        napper.join().unwrap()
    }

    /// A debugger's pause ends a nap between laps at once, not cut (the bus has nothing to
    /// look at); a nap in a lap runs its length; a pause taken lets the next nap run.
    #[test]
    fn a_debuggers_pause_ends_a_nap_between_laps_only() {
        let (took, cut) = nap_woken(true, 10.0);
        assert!(!cut && took < std::time::Duration::from_secs(1), "between laps: cut {cut}, took {took:?}");
        let (took, cut) = nap_woken(false, 0.3);
        assert!(!cut && took >= std::time::Duration::from_millis(300), "in a lap: cut {cut}, took {took:?}");
        let shared = super::Shared::new();
        shared.wake_nap();
        let t0 = std::time::Instant::now();
        shared.sleep_between_laps(10.0);
        assert!(t0.elapsed() < std::time::Duration::from_secs(1), "asked before the sleep: it ends at once");
        shared.clear_wake();
        let t0 = std::time::Instant::now();
        shared.sleep_between_laps(0.2);
        assert!(t0.elapsed() >= std::time::Duration::from_millis(200), "the pause taken: a sleep runs its length");
        assert_eq!(shared.naps_cut(), 0);
    }

    #[test]
    fn an_operator_record_is_not_a_frame_the_wire_announced() {
        let shared = super::Shared::new();
        shared.input_arrived();
        assert_eq!(shared.wire_arrivals(), 0);
        // and one already waiting ends the next nap at once
        let t0 = std::time::Instant::now();
        assert!(shared.0.nap(10.0));
        assert!(t0.elapsed() < std::time::Duration::from_secs(1));
    }
}

solstice_formats::state_struct!(MachineStop { kind, source, times });
