//! One machine a chassis declares, built and ready to IPL, and the run that IPLs it.
//!
//! An [`Ipl`] is the machine (`solstice_machine_ppcas::machine::Machine`) and the [`System`]
//! around it.  The system is every owner built from the declaration and its work at each
//! crossing -- the service of a trap, the answers at the image's sites (through the
//! environment), the reading of the bus's events, the run loop's laps and stops, the heartbeat,
//! the reports.  The instance owns both side by side: a lap lends the system to the machine
//! (`Machine::run` takes it as the machine's `Callouts`), the machine calls out into it while
//! `run` is on the stack, and the system reaches the machine only through the reference the
//! callout hands it.

use solstice_machine_ppcas::PowerPcMachine;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use solstice_formats::ebcdic;
use solstice_machine_ppcas::CalloutWhy;
use solstice_environment::io_declarations::IopVpdEntry;
use solstice_environment::placement::{self, ColdStart, Declaration, MachineEnvironment, PlacementError, NV_PANEL, NV_SYSTEM, NV_UNIT};
use solstice_environment::{Effects, Environment, EnvironmentError, Request};
use solstice_machine::error::{MachineError, MachineResult};
use solstice_machine_ppcas::machine::{Callouts, Machine, ProducerHold, Register, TrapRecord};
use solstice_devices::UnitKind;
use solstice_sp::PowerRequest;
use solstice_media::loadsource::{self, LoadSourceDirectory};
use solstice_media::medium::{self, Directory, ObjectDirectory, TapeDirectory};
use solstice_media::profile;
use solstice_observe::{ContextNamer, Observer, Stop};

use crate::bus::{self, Bus, BusEvents, DiskUnit, PanelChange};
use crate::console::{self, Console};
use crate::media::{self, Media, MediaRequest};
use crate::vm::stations::{self, Counted, Parts, StationCalls, Stations};
use crate::vm::{Chassis, PanelRefusal};
use crate::link;
use crate::chassis::{self, ChassisDeclaration, MainStore, NvStore, Placing};
use crate::clock::{self, ClockDeclaration};
use crate::config::{self, ChassisConfig, IplSelection};
use crate::panel::{ConsolePanels, PanelLog, ScreenText};
use crate::printer::{Printer, PrinterLog};
use crate::observers::{Effect, Observers};
use crate::run::{ConsoleIdle, Ea, IdleHold, Real, RunDeclaration, RunLoop, Step, REAL_MASK};
use crate::service_processor::{self, Battery};
use crate::session::{LastPanel, StopLine, StopView};
use crate::snapshot::Resume;
use crate::stops::{self, Class};
use crate::twinax::{Lu, StationPort, STATION_PORT};


const M64: u64 = 0xFFFF_FFFF_FFFF_FFFF;
/// The processor's identity: the processor version register and the processor number.
pub const PROCESSOR_VERSION: u64 = 0x0033_0000;
pub const PROCESSOR_ID: u64 = 0;
/// The processors' counter at reset: the first processor to arrive counts itself 0, the master.
pub const PROCESSOR_COUNTER: i64 = -1;
/// The instructions past the cap the run may go before its next crossing stops it.
pub const CAP_SLACK: Step = Step(500_000);
/// "No cap": u64::MAX instructions, longer than any run will last.
pub const NO_CAP: Step = Step(u64::MAX);
const PAGE: u64 = 0x1000;

/// The scheduler's ledger, by the indices `schedule_report` returns: why a deadline is what it
/// is, and which candidate became the scheduled deadline.
const SCHED_WHY: [&str; 3] = ["a scheduled deadline", "external pending", "a source presented and unaccepted (the controller's XISR)"];
const SCHED_WON: [&str; 6] =
    ["a declared external raise", "the heartbeat", "the stall window", "the service tick", "an observer's deadline", "the bus's own deadline"];
/// One callout reason: its name, its counter, what it means.
type CalloutReason = (&'static str, fn(&CalloutWhy) -> u64, &'static str);
/// The callout reasons, in the order the processor tests them (each callout is charged to the
/// first test that fired).
const CALLOUT_WHY: [CalloutReason; 8] = [
    ("deadline", |w| w.deadline, "the scheduler: a timer, the bus, an event"),
    ("hot_real", |w| w.hot_real, "an armed real address (the machine's sites or an observer's)"),
    ("hot_prev", |w| w.hot_prev, "the callout after an armed one, for an observer's range"),
    ("hot_prev_hot", |w| w.hot_prev_hot, "after an armed one and armed itself"),
    ("ext_armed", |w| w.ext_armed, "a source waiting and MSR[EE] now lets it in"),
    ("hot_ea", |w| w.hot_ea, "an armed effective address"),
    ("trace_r1", |w| w.trace_r1, "an observer's per-task trace"),
    ("trace_all", |w| w.trace_all, "the processor's per-instruction trace window"),
];

/// The CALLOUTS block's last lines.  The counters above count the machine's whole life, so a
/// resumed run's include the saving run's (an earlier engine's real arms among them): a resume
/// adds what this run's own callouts were by reason.  Then the real addresses the processor's
/// filter holds at the end, the machine's own and the observers'.
fn callouts_since_and_armed(w: &CalloutWhy, resumed: Option<&(Step, CalloutWhy)>, (machine, observers): (usize, usize)) -> Vec<String> {
    let mut out = Vec::new();
    if let Some((step, w0)) = resumed {
        let rows: Vec<String> = CALLOUT_WHY
            .iter()
            .map(|(name, count, _)| (*name, count(w).saturating_sub(count(w0))))
            .filter(|(_, n)| *n != 0)
            .map(|(name, n)| format!("{name} {n}"))
            .collect();
        let n = w.total().saturating_sub(w0.total());
        let real = w.hot_real.saturating_sub(w0.hot_real);
        let rows = if rows.is_empty() { String::new() } else { format!(": {}", rows.join(", ")) };
        out.push(format!("     since the resume at step {step}: {n} exit(s), {real} at a real address{rows}"));
    }
    out.push(format!("     real addresses armed at the end: {machine} of the machine's sites, {observers} of the observers'"));
    out
}

/// Where the processor last crossed into the system: the instruction's effective address and
/// the real address it was fetched from.
fn position(m: &Machine) -> Option<(Ea, Real)> {
    m.position().map(|(ea, real)| (Ea(ea), Real(real)))
}

/// Why the machine was not built or not booted: said once, in the STOP block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<chassis::ChassisError> for Refused {
    fn from(e: chassis::ChassisError) -> Self {
        Refused(e.message().to_string())
    }
}

impl From<MachineError> for Refused {
    fn from(e: MachineError) -> Self {
        Refused(e.message)
    }
}

impl From<medium::MediumError> for Refused {
    fn from(e: medium::MediumError) -> Self {
        Refused(e.message)
    }
}

impl From<profile::ProfileError> for Refused {
    fn from(e: profile::ProfileError) -> Self {
        Refused(e.0)
    }
}

impl From<crate::topology::TopologyError> for Refused {
    fn from(e: crate::topology::TopologyError) -> Self {
        Refused(e.0)
    }
}

impl From<crate::dasd::DasdError> for Refused {
    fn from(e: crate::dasd::DasdError) -> Self {
        Refused(e.0)
    }
}

impl From<crate::clock::ClockError> for Refused {
    fn from(e: crate::clock::ClockError) -> Self {
        Refused(e.0)
    }
}

impl From<EnvironmentError> for Refused {
    fn from(e: EnvironmentError) -> Self {
        Refused(e.0)
    }
}

impl From<PlacementError> for Refused {
    fn from(e: PlacementError) -> Self {
        Refused(e.message().to_string())
    }
}

/// The system around the machine: every owner, and the state of the run -- declare, operate,
/// observe.
pub struct System<'r> {
    /// The run this IPL is one of: what stays powered when the processor is not.  The IPL
    /// borrows it for as long as the processor has power.
    pub chassis: &'r mut Chassis,
    /// What this boot chose: the IPL type, the keylock, the media, the device the IPL reads.
    pub ipl: IplSelection,
    /// Main store: this IPL's.
    pub main_store: MainStore,
    /// Once the guest powered the machine off: when, and how.
    pub powered_off: Option<PoweredOff>,
    pub clock: ClockDeclaration,
    pub tod_why: String,
    pub laps: RunLoop,
    pub bus: Bus,
    pub bus_events: BusEvents,
    /// The service processor's battery clock and behaviour, shared with its unit on the bus.
    pub battery: Arc<Mutex<Battery>>,
    /// The front panel's SRC display, this IPL's.
    pub front_panel: crate::vm::IplPanel,
    pub panels: ConsolePanels,
    /// One per twinax printer station, by LU.
    pub printers: BTreeMap<Lu, Printer>,
    /// What the drives held when the IPL began.
    pub media: Media,
    /// The unit the IPL reads its licensed internal code from, as the drives stood when it
    /// began.
    pub load_source: UnitKind,
    /// The placed image's environment: the sets armed at its sites, and their answers.
    pub environment: Environment,
    pub stop_at: Option<Step>,
    /// (external deliveries counted, the ledger's rows): what the interrupt path keeps here.
    pub delivered_external: u64,
    pub traps: Vec<TrapTaken>,
    pub last_trap: Option<TrapRecord>,
    pub released: bool,
    pub bannered: bool,
    /// The run's observers, when any is registered (`None`: one branch per callout).
    pub observers: Option<Box<Observers>>,
    /// The step at which the run takes a snapshot and stops (`boot --snapshot-at`).
    pub snapshot_at: Option<Step>,
    /// A save asked for at a crossing, taken between laps (`crate::snapshot`).
    pub snapshot_due: Option<crate::snapshot::Request>,
    /// A problem package's state, waiting for the stop to finish its logs.
    /// The wall seconds a resumed run carried in from the run it resumed.
    pub wall_carry: f64,
    /// `[log] keep_state_at_stop`: an abnormal stop writes the machine's state into the session.
    pub keep_state_at_stop: bool,
}

/// The guest's power-off: the step it was taken at, and how the guest asked for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoweredOff {
    pub step: Step,
    pub by: PowerOffBy,
}

solstice_formats::state_struct!(PoweredOff { step, by });

/// How the guest asked for its power-off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerOffBy {
    /// The processor's power-off call.
    Call,
    /// The power-off message to the service processor.
    ServiceProcessor,
}

impl PowerOffBy {
    /// How the state names it.
    fn text(self) -> &'static str {
        match self {
            PowerOffBy::Call => "the power-off call",
            PowerOffBy::ServiceProcessor => "the service processor's power-off message",
        }
    }
}

/// In the state as its text.
impl solstice_formats::state::State for PowerOffBy {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.str(self.text());
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let text = r.str()?;
        [PowerOffBy::Call, PowerOffBy::ServiceProcessor]
            .into_iter()
            .find(|by| by.text() == text)
            .ok_or_else(|| r.error(&format!("a power-off by {text:?}, which this engine does not make")))
    }
}

/// A trap the system did not service as one of its own: the real address the machine stood
/// at, when it had one, and the trap's kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrapTaken {
    pub real: Option<Real>,
    pub kind: String,
}

solstice_formats::state_struct!(TrapTaken { real, kind });

/// Who asked for an IPL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// The boot: the first IPL of a run that does not begin in standby.
    Boot,
    /// The operator, powering the processor on at the control panel.
    PowerOn,
    /// The operator, with the control panel's function 03 on a running machine.
    Function03,
    /// The system, by this message to the service processor.
    System(IplMessage),
    /// The operator, with the System/38's Load switch on a running machine.
    Load,
}

impl std::fmt::Display for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Asked::Boot => f.write_str("the boot"),
            Asked::PowerOn => f.write_str("the control panel's power on"),
            Asked::Function03 => f.write_str("the control panel's function 03 (start IPL)"),
            Asked::Load => f.write_str("the operator/service panel's Load switch"),
            Asked::System(message) => {
                write!(f, "the system's request to the service processor ({message}, message {:#x})", message.typ())
            }
        }
    }
}

/// The messages by which the system asks the service processor for an IPL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IplMessage {
    /// 0x4e.
    Programmed4e,
    /// 0x14e: the directed IPL a licensed-internal-code install ends with.
    Directed,
    /// 0x24d.
    Cold,
    /// 0x34e.
    Programmed,
    /// 0x44e.
    Programmed44e,
}

impl IplMessage {
    const ALL: [IplMessage; 5] = [IplMessage::Programmed4e, IplMessage::Directed, IplMessage::Cold, IplMessage::Programmed, IplMessage::Programmed44e];

    /// The message's type.
    pub fn typ(self) -> u32 {
        match self {
            IplMessage::Programmed4e => 0x4e,
            IplMessage::Directed => 0x14e,
            IplMessage::Cold => 0x24d,
            IplMessage::Programmed => 0x34e,
            IplMessage::Programmed44e => 0x44e,
        }
    }

    /// The IPL request of type `typ`, as the service processor took it: it takes no other
    /// message as one.
    pub(crate) fn of(typ: u32) -> IplMessage {
        IplMessage::ALL.into_iter().find(|m| m.typ() == typ).expect("the service processor takes only an IPL request as one")
    }
}

impl std::fmt::Display for IplMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            IplMessage::Programmed4e => "programmed IPL (0x4e)",
            IplMessage::Directed => "directed programmed IPL",
            IplMessage::Cold => "programmed IPL, cold",
            IplMessage::Programmed => "programmed IPL",
            IplMessage::Programmed44e => "programmed IPL (0x44e)",
        })
    }
}

/// What ends when an IPL does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ends {
    /// The IPL alone: the processor's power goes and the run goes on, to standby or to
    /// another IPL.
    Ipl,
    /// The run with it: this was its last IPL.
    Chassis,
}

impl Ends {
    /// What ended a printer's job, as its last page says it.
    fn why(self) -> &'static str {
        match self {
            Ends::Ipl => "the system powered off",
            Ends::Chassis => "the run ended",
        }
    }
}

/// How an IPL ended, as the lap loop found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum End {
    /// The service processor was asked for an IPL: the processor's power is cycled and
    /// another IPL follows.
    Reipl(Asked),
    /// The processor's power was removed: the system asked, or the operator at the control
    /// panel.
    PowerOff,
    /// The run itself stopped: its cap, the operator, a stop of the machine's or the emulator's.
    Stopped,
}

/// Why a lap could not go on: the machine's own error, or a trap it handed back that the
/// system could not service -- its kind, where it was taken and the address it names.
enum LapFault {
    Machine(MachineError),
    Unserviced { kind: String, pc: Ea, ea: Option<Ea> },
}

impl std::fmt::Display for LapFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LapFault::Machine(e) => f.write_str(&e.message),
            LapFault::Unserviced { kind, pc, ea } => {
                write!(f, "solstice: unserviced {kind} at pc {pc:#x}")?;
                match ea {
                    Some(ea) => write!(f, " ea {ea:#x}"),
                    None => Ok(()),
                }
            }
        }
    }
}

/// How far the next lap may run: the step it may run to, and whether an idle streak holds it
/// short.
struct LapLimit {
    limit: Step,
    idle_hold: IdleHold,
}

/// When the service processor's store is kept ([`System::keep_store`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    /// After a lap: records past what the disk holds, unless the last keep failed at the same
    /// generation.
    Lap,
    /// As the run ends: records past what the disk holds, a failed keep tried once more.
    RunEnd,
    /// After a checkpoint restore: the restored records, where they differ from what the disk
    /// holds.
    Restore,
}

/// Why the run loop itself stops an IPL between laps, as its stop's text says it.
enum LoopStop {
    /// The instructions the run was given have retired.
    Budget(Step),
    /// A lap could not go on: the emulator's stop.
    Fault(LapFault),
    /// Laps that retired nothing while a console read waited, past the cap.
    IdleSpinCap { real: Real, spins: u64 },
    /// A lap that retired nothing, with no console read waiting.
    NoProgress { real: Real },
    /// The hardware environment's bus: its producer held -- an external queued, presented, or
    /// accepted and still in service -- for `seconds` of guest time: a held producer posts
    /// nothing and is not ticked, so nothing else would name it.
    PostsHeld { hold: ProducerHold, seconds: u64 },
}

impl LoopStop {
    /// The stop's class, when its text does not say it.
    fn class(&self) -> Option<Class> {
        matches!(self, LoopStop::Fault(_) | LoopStop::PostsHeld { .. }).then_some(Class::Emulator)
    }
}

impl std::fmt::Display for LoopStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoopStop::Budget(budget) => write!(f, "step budget ({budget}) exhausted"),
            LoopStop::Fault(fault) => fault.fmt(f),
            LoopStop::IdleSpinCap { real, spins } => write!(f, "console idle spin cap at {real:#x} (no wake in {spins} consecutive 0-step resumes)"),
            LoopStop::NoProgress { real } => write!(f, "no progress at {real:#x}"),
            LoopStop::PostsHeld { hold, seconds } => write!(
                f,
                "BUS POSTS HELD: the bus's producer held since step {} ({seconds} s of guest time): {}; last source accepted {:#x}, \
                 presented {:#x}; the bus owes a post: {}",
                hold.since,
                if hold.in_service {
                    "an accepted interrupt is still in service (no CURSOR_DRAINED, no 4-byte EOI)"
                } else {
                    "an external is queued or presented and not accepted"
                },
                hold.last_accepted,
                hold.presented,
                if hold.owed { "yes" } else { "no" }
            ),
        }
    }
}

/// One machine and the system around it: two owners side by side, so a lap can lend the
/// system to the machine while the machine runs.
pub struct Ipl<'r> {
    pub machine: Machine,
    pub system: System<'r>,
}

impl PanelLog for System<'_> {
    fn event(&mut self, kind: &str, text: &str) {
        System::event(self, kind, text)
    }

    fn say(&mut self, line: &str) {
        self.chassis.session.say(line)
    }

    fn note_panel(&mut self, text: &str) {
        self.chassis.session.last_panel = Some(LastPanel { step: self.steps(), text: text.to_string() });
    }
}

impl PrinterLog for System<'_> {
    fn event(&mut self, kind: &str, text: &str) {
        System::event(self, kind, text)
    }

    fn say(&mut self, line: &str) {
        self.chassis.session.say(line)
    }
}

impl Stations for System<'_> {
    fn parts(&mut self) -> Parts<'_> {
        Parts { chassis: &mut *self.chassis, printers: &mut self.printers }
    }

    fn with_panels(&mut self, lu: Lu, f: &mut dyn FnMut(&mut ConsolePanels, &mut dyn PanelLog)) {
        System::with_panels(self, lu, |p, h| f(p, h))
    }

    fn available(&self, lu: Lu) -> Option<bool> {
        if lu != Lu::CONSOLE {
            self.bus_events.station_available.get(&lu).copied()
        } else {
            self.bus_events.system_available
        }
    }

    fn set_available(&mut self, lu: Lu, on: bool) {
        if lu != Lu::CONSOLE {
            self.bus_events.station_available.insert(lu, on);
        } else {
            self.bus_events.system_available = Some(on);
        }
    }

    fn count(&mut self, what: Counted) {
        match what {
            Counted::PanelWritten => self.bus_events.panels_written += 1,
            Counted::UnboundWrite => self.bus_events.unbound_writes += 1,
            Counted::Discard => self.bus_events.discards += 1,
        }
    }

    fn console_read(&mut self, armed: bool) {
        self.laps.console_read_pending = armed;
        if armed {
            self.laps.console_read_armed_at = Some(self.steps());
        }
    }
}

impl StopView for System<'_> {
    fn stopped_by(&self) -> Option<String> {
        self.laps.stop.text.clone()
    }

    fn stop_class(&self) -> Class {
        self.stop_class_now()
    }

    fn steps(&self) -> Step {
        System::steps(self)
    }

    fn stop_lines(&self) -> Vec<StopLine> {
        let mut out = Vec::new();
        if let Some(Some(w)) = self.front_panel.front.words.first() {
            out.push(StopLine { label: "last SRC", text: format!("{w:08X}") });
        }
        out
    }
}

/// The system's side of the environment's seam: what an answer at a site does outside the
/// environment -- said here, stopped here, shown on the front panel here; the battery clock,
/// the store and the power are the service processor's.
impl Effects for System<'_> {
    fn say(&mut self, line: &str) {
        self.chassis.session.say(line)
    }

    fn event(&mut self, kind: &str, text: &str) {
        System::event(self, kind, text)
    }

    fn steps(&self) -> u64 {
        System::steps(self).0
    }

    fn stop(&mut self, m: &mut Machine, text: &str) {
        self.request_stop(m, None, text, true)
    }

    fn front_panel_show(&mut self, step: u64, words: &[u32]) {
        System::front_panel_show(self, Step(step), words)
    }

    fn front_panel_clear(&mut self, step: u64) {
        System::front_panel_clear(self, Step(step))
    }

    fn aux_byte(&self) -> u8 {
        self.battery().sp.aux_byte()
    }

    fn battery_clock_before(&mut self, m: &mut Machine, typ: u32, w4: u32, w8: u32) {
        self.clock_before(m, typ, w4, w8)
    }

    fn power_off(&mut self, m: &mut Machine, typ: u32) {
        self.sp_power_off(m, typ)
    }

    fn ipl(&mut self, m: &mut Machine, typ: u32) {
        self.sp_ipl(m, typ)
    }
}

impl System<'_> {
    /// Instructions retired, as of the machine's last crossing into the system.
    pub fn steps(&self) -> Step {
        Step(self.chassis.shared.instructions_retired())
    }

    pub fn say(&mut self, line: &str) {
        self.chassis.session.say(line)
    }

    /// A machine event: written once, or beside the first observer's annotated copy of it.
    pub fn event(&mut self, kind: &str, text: &str) {
        let steps = self.steps();
        if let Some(obs) = self.observers.as_mut() {
            if let Some((source, copy)) = obs.annotate(steps, kind, text) {
                self.chassis.session.event_pair(steps, kind, text, &copy, &source);
                return;
            }
        }
        self.chassis.session.event(steps, kind, text, None, "machine");
    }

    /// What the observers asked once they returned: their events, their trace lines, a stop.
    fn perform(&mut self, m: &mut Machine, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::Emit { source, kind, text } => {
                    let steps = self.steps();
                    self.chassis.session.event(steps, &kind, &text, None, &source);
                }
                Effect::Say(line) => self.chassis.session.say(&line),
                Effect::Stop(text) => self.request_stop(m, None, &text, true),
            }
        }
    }

    pub fn stopped_by(&self) -> Option<&str> {
        self.laps.stopped_by()
    }

    pub fn stop_class_now(&self) -> Class {
        self.laps.stop.class.unwrap_or_else(|| stops::classify(self.laps.stop.text.as_deref().unwrap_or("")))
    }

    /// The run ended where it was asked to: no stop dump.
    pub fn planned_stop(&self, class: Class) -> bool {
        class == Class::Cap
    }

    pub fn request_stop(&mut self, m: &mut Machine, class: Option<Class>, text: &str, halt: bool) {
        self.laps.request_stop(m, class, text, halt);
    }

    /// The environment, taken out while its answer reaches the system through the seam.
    fn with_environment<R>(&mut self, f: impl FnOnce(&mut Environment, &mut System) -> R) -> R {
        let mut env = std::mem::take(&mut self.environment);
        let r = f(&mut env, self);
        self.environment = env;
        r
    }
}

// -- the crossings ---------------------------------------------------------------------------

/// What the machine asks of the system while a lap runs -- the callout
/// at an armed site or a deadline it holds, and its periodic work.
impl Callouts<solstice_machine_ppcas::Cpu, solstice_machine_ppcas::PowerPcAs> for System<'_> {
    fn delivered_interrupt(&mut self, record: &solstice_machine_ppcas::TrapRecord, retired: u64) {
        let (cause, pc) = (&record.kind, record.pc);
        if let Some(word) = record.word {
            self.say(&format!("-- PROGRAM INTERRUPT: {cause} at pc {pc:#018x}, word {word:08x} (step {retired})"));
        }
    }
    /// The processor stopped before the instruction at `ea` (fetched from `real`) because
    /// `reason` fired, with `retired` instructions retired.
    ///
    /// The observers are told first (they cannot write).  Then the system's own path, as with
    /// no observer: the patch, the machine's ladder, the system's sites.  An address only an
    /// observer armed is not in the system's set, so no crossing runs there.  The processor's
    /// "next instruction too" flag is the system's own (`laps.system_prev`, which an external
    /// delivery clears with the processor's) or an observer's follow.
    fn callout(&mut self, m: &mut Machine, ea: u64, real: u64, reason: &str, retired: u64) -> MachineResult<()> {
        let (ea, real) = (Ea(ea), Real(real));
        if let Some(census) = &mut self.laps.census {
            *census.entry(ea).or_insert(0) += 1;
        }
        let mut follow = false;
        if let Some(obs) = self.observers.as_mut() {
            let (fx, f) = obs.on_callout(m, &self.environment, ea, real, reason);
            follow = f;
            if !fx.is_empty() {
                self.perform(m, fx);
            }
        }
        let prev = self.laps.system_prev && m.hot_prev();
        let want = self.system_callout(m, ea, real, prev)?;
        self.laps.system_prev = want;
        let next = want || follow;
        if next != m.hot_prev() {
            m.set_hot_prev(next);
        }
        if self.chassis.debug.is_some() {
            self.debug_callout(m, ea, real.0, retired);
        }
        Ok(())
    }

    /// The system's periodic work at a deadline, in its place in the scheduler's ladder: the
    /// operator's records before the bus posts, the bus's events after it, then the heartbeat,
    /// the stall sample and the service tick (with it a pending media request).  `redirected`:
    /// the external line vectored the guest here, and the service tick's samplers do not run.
    fn work(&mut self, m: &mut Machine, mask: u32, address: u64, ra: u64, redirected: bool) -> MachineResult<()> {
        let (address, ra) = (Ea(address), Real(ra));
        if let Some(signal) = crate::sys::take_signal() {
            self.stop_signal(m, signal);
        }
        self.publish_counters(m);
        if mask & RunLoop::W_INPUT != 0 {
            self.forward_input(m);
        }
        if mask & RunLoop::W_DRAIN != 0 {
            self.drain_bus(m);
        }
        if mask & RunLoop::W_HEARTBEAT != 0 {
            self.heartbeat(m, address);
        }
        if mask & RunLoop::W_STALL != 0 {
            self.laps.stall.push(address);
            if self.laps.stall.len() > self.laps.decl.stall_checks {
                self.laps.stall.remove(0);
            }
        }
        if mask & RunLoop::W_SERVICE != 0 {
            if !redirected {
                self.crossing(m, address, ra);
            }
            self.laps.count("re-census runs", 1);
            self.service_tick(m);
            if let Some(obs) = self.observers.as_mut() {
                let mut fx = obs.drain_watches(m, &self.environment);
                if !redirected {
                    fx.extend(obs.on_service_tick(m, &self.environment, address, ra));
                }
                self.perform(m, fx);
            }
            // an IPL type the system wrote to the service processor shows on the panel
            self.chassis.show_panel();
            // in the lap, not only between laps: a lap in an idle wait can last as long as
            // the guest waits, and a disc change is what it may be waiting for
            self.poll_control(m, true);
            self.poll_snapshot(m, true);
            self.debug_serve_running(m);
        }
        if mask & RunLoop::W_SYSTEM != 0 {
            if let Some(obs) = self.observers.as_mut() {
                let fx = obs.on_deadline(m, &self.environment, address, ra, redirected);
                self.perform(m, fx);
            }
        }
        Ok(())
    }
}

impl System<'_> {
    /// A stop signal the run took: the first stops the machine cleanly, so every report and
    /// the STOP block are written; one taken after it is the operator's interrupt.  Either
    /// way the run is left with a stop to end on.
    pub(crate) fn stop_signal(&mut self, m: &mut Machine, signal: crate::sys::StopSignal) {
        let text = self.chassis.session.took_signal(signal);
        if self.laps.stop.text.is_none() {
            self.request_stop(m, None, &text, true);
        } else {
            m.request_stop();
        }
    }

    /// The system's own work at a callout it holds, `prev` its own "after a hot one": the
    /// declared patch, the machine's ladder, the system's sites.  Returns its own flag for the
    /// next instruction -- as it stands after the patch or a delivery (which clears it), else
    /// whether the site wants the next instruction.
    fn system_callout(&mut self, m: &mut Machine, ea: Ea, real: Real, prev: bool) -> MachineResult<bool> {
        if self.environment.patches.is_at(ea.0) && self.with_environment(|e, u| e.patch(m, ea.0, u)) {
            return Ok(prev);
        }
        if m.service(ea.0, real.0, self)? {
            return Ok(prev && m.hot_prev());
        }
        // a site of the image is armed at its effective addresses alone; whether it is the
        // site's own code is the environment's to say
        let hit = self.environment.site_code.is_site_ea(ea.0);
        let mut want = false;
        if hit || prev {
            let follow = self.armed(m, ea, real, hit);
            want = hit && (follow || self.laps.decl.leave_always);
        }
        Ok(want)
    }

    /// At every crossing, at the instruction at `ea` fetched from `real`: the I/O declarations
    /// at their sites, and the instruction cap.
    fn crossing(&mut self, m: &mut Machine, ea: Ea, real: Real) {
        self.with_environment(|e, u| e.declare_io(m, ea.0, real.0, u));
        if let Some(cap) = self.stop_at {
            if self.steps() >= cap {
                let text = self.stopped_by().map(str::to_string).unwrap_or_else(|| stops::cap_reached(cap));
                self.request_stop(m, None, &text, true);
            }
        }
    }

    /// The machine's own work at an armed address.  True while it wants the processor to call
    /// out at the instruction that follows.
    fn armed(&mut self, m: &mut Machine, ea: Ea, real: Real, hit: bool) -> bool {
        self.crossing(m, ea, real);
        if !hit {
            return false;
        }
        self.laps.count("hot hits", 1);
        self.with_environment(|e, u| e.answer(m, real.0, ea.0, u));
        false
    }

    fn service_tick(&mut self, m: &mut Machine) {
        if self.bus.live {
            self.bus.io = Some(m.panel_sample());
            if self.bus.lan.is_some() {
                // the LAN port's frames, for its meters: two counters, not its report
                self.bus.lan_io = m.lan_frames().map(|(received, sent)| bus::LanFrames { received, sent });
            }
        }
    }

    /// The heartbeat line, naming the code at `ea` through the address's own forms.
    fn heartbeat(&mut self, m: &mut Machine, ea: Ea) {
        let now = crate::sys::now();
        if !self.laps.heartbeat_due(now) {
            return;
        }
        let steps = self.steps();
        let hb = self.laps.heartbeat_record(m, steps, now, self.main_store.ram_pages.len() as u64, self.traps.len() as u64, self.delivered_external);
        let name = self.environment.name_code(ea.0);
        self.say(&crate::session::heartbeat_line(hb.steps, hb.elapsed, hb.rate, &name, ""));
    }

    /// The link's threads' lines and operator records, and the wire's fact echoes, said on
    /// this thread.
    pub(crate) fn flush_deferred(&mut self) {
        stations::flush_deferred(self)
    }

    /// A station's panels (the console's are the system's), taken out while they write the log.
    fn with_panels<R>(&mut self, lu: Lu, f: impl FnOnce(&mut ConsolePanels, &mut System) -> R) -> R {
        let own = self.chassis.consoles.get_mut(&lu).and_then(|c| c.panels.take());
        match own {
            Some(mut p) => {
                let r = f(&mut p, self);
                if let Some(c) = self.chassis.consoles.get_mut(&lu) {
                    c.panels = Some(p);
                }
                r
            }
            None => {
                let look = self.panels.look.clone();
                let mut p = std::mem::replace(&mut self.panels, ConsolePanels::new(look, 0.0, None, false));
                let r = f(&mut p, self);
                self.panels = p;
                r
            }
        }
    }

    /// An event of a station's console: through its panels, which name the station.
    fn console_event(&mut self, lu: Lu, from: ConsoleEvent, text: &str) {
        let kind = from.kind();
        if self.chassis.consoles.get(&lu).is_some_and(|c| c.panels.is_some()) {
            self.with_panels(lu, |p, h| p.event(h, kind, text));
        } else {
            self.event(kind, text);
        }
    }

    /// Hand each station's queued operator records to the display's controller; it says what
    /// it did with each, and a record it does not take is said so.
    fn forward_input(&mut self, m: &mut dyn StationCalls) {
        self.flush_deferred();
        let lus: Vec<Lu> = self.chassis.consoles.keys().copied().collect();
        if lus.is_empty() {
            return;
        }
        let port = STATION_PORT;
        let mut forwarded = false;
        for lu in lus {
            let (tag, primary, records) = {
                let c = &self.chassis.consoles[&lu];
                (c.tag(), c.primary, c.take())
            };
            for r in records {
                forwarded = true;
                match r.kind {
                    console::Kind::SysReq | console::Kind::Attn => {
                        self.forward_key(m, port, lu, r.kind.name());
                        continue;
                    }
                    console::Kind::Negative => {
                        self.forward_negative(m, port, lu, &r.sense, r.write);
                        continue;
                    }
                    // a native protocol's record: only the System/38's console serves one
                    console::Kind::Native => continue,
                    console::Kind::Aid => {}
                }
                let how = m.console_input(port, &r.rec, lu);
                if primary && (how == "accepted" || how.starts_with("held")) {
                    self.laps.console_read_pending = false;
                }
                let shown = link::record_head(&r.rec);
                if how == "accepted" {
                    self.bus_events.inputs += 1;
                    self.say(&format!("{tag}operator record {shown} -> the workstation controller"));
                } else if how.starts_with("sysreq-") {
                    self.bus_events.inputs += 1;
                    self.say(&format!("{tag}operator record {shown} -> the system request line: {how}"));
                    let text = if how.starts_with("sysreq-sent") {
                        "The system request message went to the host (SA21-9247-06 2-127)."
                    } else {
                        "The system request line is closed with nothing sent: only Enter sends it (SA21-9247-06 2-127)."
                    };
                    self.console_event(lu, ConsoleEvent::Operator, text);
                } else if how.starts_with("held") {
                    // no Read is queued: the controller keeps the aid pending until one arrives
                    self.bus_events.inputs_held += 1;
                    self.say(&format!("{tag}operator record {shown} held by the controller: {how}"));
                    self.console_event(
                        lu,
                        ConsoleEvent::Operator,
                        "The operator's keystroke is HELD: no read is queued, so the controller keeps the aid pending until one \
                         arrives (SA21-9247-06 2-119).  A repaint clears it first if one comes.",
                    );
                } else {
                    self.bus_events.inputs_refused += 1;
                    self.say(&format!("{tag}operator record {shown} NOT taken by the controller: {how}"));
                    self.with_panels(lu, |p, h| p.operator_discarded(h, &r.rec, &how));
                }
            }
        }
        if self.chassis.consoles.values().all(Console::idle) && self.chassis.shared.keystroke() {
            self.chassis.shared.set_keystroke(false);
        }
        if let Some(dbg) = self.chassis.debug.as_mut().filter(|d| forwarded && d.screen.on) {
            // the operator's keystrokes change the screens with no host write
            for (port, lu) in dbg.screen.stations() {
                dbg.screen.refresh(port, lu, m.console_screen(port.into(), lu.into()));
            }
        }
    }

    fn forward_key(&mut self, m: &mut dyn StationCalls, port: StationPort, lu: Lu, name: &str) {
        let tag = self.chassis.consoles[&lu].tag();
        let how = m.console_key(port, name, lu);
        self.say(&format!("{tag}operator key {} -> the controller: {how}", name.to_uppercase()));
        if how.starts_with("refused") {
            self.bus_events.inputs_refused += 1;
            if name == "sysreq" {
                self.chassis.consoles[&lu].sysreq_open.store(false, std::sync::atomic::Ordering::Relaxed);
            }
        } else {
            self.bus_events.inputs += 1;
        }
        self.console_event(lu, ConsoleEvent::Operator, &key_text(name, &how));
    }

    fn forward_negative(&mut self, m: &mut dyn StationCalls, port: StationPort, lu: Lu, sense: &[u8], write: u64) {
        let tag = self.chassis.consoles[&lu].tag();
        let how = m.console_negative(port, sense, Some(write), lu);
        self.say(&format!(
            "{tag}the terminal's negative response, sense {}, to the write of step {write} -> the controller: {how}",
            link::hex(sense)
        ));
        self.console_event(lu, ConsoleEvent::Console, &negative_text(sense, &how));
    }

    /// A lap ended: read what the processor delivered during it.
    pub(crate) fn after_lap(&mut self, m: &mut Machine) {
        self.debug_after_run(m);
        self.battery_said();
        self.keep_store(m, Keep::Lap);
        self.publish_clock(m);
        let rows = m.take_deliveries();
        self.delivered_external += rows.len() as u64;
        if let Some(obs) = self.observers.as_mut() {
            let fx = obs.after_lap(m, &self.environment, &rows);
            self.perform(m, fx);
        }
        if let Some(stop) = m.take_machine_stop() {
            let text = format!("EXTERNAL INTERRUPT STORM: source {:#x} re-presented {} times without an accept", stop.source, stop.times);
            self.request_stop(m, None, &text, false);
        }
    }

    // -- the service of a trap the machine hands back ----------------------------------------

    /// Service one trap the machine handed back (every trap its stop policy did not deliver to
    /// the guest).  True when serviced; the lap goes on unless the service asked for a stop.
    pub(crate) fn service_trap(&mut self, m: &mut Machine, trap: &TrapRecord) -> bool {
        let steps = self.steps();
        self.last_trap = Some(trap.clone());
        match trap.kind.as_str() {
            "unmapped" => {
                let pc = m.read(Register::Pc) & REAL_MASK;
                let addr = trap.real.unwrap_or(0) & REAL_MASK;
                let access = trap.access.clone().unwrap_or_default();
                if addr < self.main_store.main_store_bytes() {
                    self.main_store.ram_pages.insert(addr & !(PAGE - 1));
                } else if self.main_store.out_of_bounds(pc, addr, 4, &access) {
                    let text = format!(
                        "REAL ADDRESS BEYOND MAIN STORE: {access} at {pc:#x} touched real {addr:#x}; main store is {} MB",
                        self.main_store.main_store_bytes() >> 20
                    );
                    self.request_stop(m, None, &text, true);
                    return false;
                }
                self.main_store.map_range(m, addr, PAGE, None).is_ok()
            }
            "attn" => {
                let why = match self.attended(m, trap.pc) {
                    Attended::Resumed => {
                        m.write(Register::Pc, trap.pc.wrapping_add(4) & M64);
                        return true;
                    }
                    Attended::Ends(why) => why,
                };
                let name = self.environment.name_ea(trap.pc);
                let text = match why {
                    Some(why) => format!("GUEST TERMINATED THE MACHINE (attn) at EA {:#x} {name}: {why}", trap.pc),
                    None => format!("GUEST TERMINATED THE MACHINE (attn) at EA {:#x} {name}", trap.pc),
                };
                self.request_stop(m, Some(Class::Guest), &text, true);
                self.laps.stop.trap = Some(trap.clone());
                true
            }
            "slb" => false,
            "system_call" => {
                self.say(&format!("-- POWER OFF: the guest's power-off call at step {steps}, from real {:#x}", trap.fetch_real));
                self.powered_off = Some(PoweredOff { step: steps, by: PowerOffBy::Call });
                self.request_stop(m, None, "GUEST POWERED OFF THE MACHINE (the power-off call)", true);
                true
            }
            "escape" => {
                m.write(Register::Pc, trap.pc.wrapping_add(4) & M64);
                let word = trap.word.unwrap_or(0) as u64;
                match self.environment.request(word) {
                    Some(Request::Halt) => {
                        let text = format!("GUEST HALTED THE MACHINE ({word:08x}, the halt request) at EA {:#x}", trap.pc);
                        self.request_stop(m, None, &text, true);
                    }
                    Some(Request::LogRecord) => self.with_environment(|e, u| e.log_record(m, u)),
                    None => {}
                }
                true
            }
            "bus" => {
                self.drain_bus(m);
                m.request_stop();
                true
            }
            "direct_store" if trap.what.as_deref() == Some("fail") => {
                if !m.interrupt_controller_installed() {
                    let text = format!(
                        "DSEI requested for EA {:#x} but no interrupt controller is installed",
                        trap.ea.unwrap_or(0)
                    );
                    self.request_stop(m, None, &text, true);
                } else {
                    let area = m.read(Register::Spr(272)) & REAL_MASK;
                    let rw = if trap.access.as_deref() == Some("load") { "r" } else { "w" };
                    let last_ea = m.position().map_or(0, |p| p.0);
                    self.environment.raise_direct_store_error(m, steps.0, last_ea, trap.ea.unwrap_or(0), trap.size.unwrap_or(0), rw, area);
                }
                m.request_stop();
                true
            }
            "direct_store" if trap.what.as_deref() == Some("refused") => {
                let text = format!(
                    "I/O SPACE READ at EA {:#x} ({} bytes): a read of I/O space the machine does not answer",
                    trap.ea.unwrap_or(0),
                    trap.size.unwrap_or(0)
                );
                self.request_stop(m, None, &text, true);
                true
            }
            kind => {
                let (ea, ra) = position(m).map_or((None, None), |(e, r)| (Some(e), Some(r)));
                self.traps.push(TrapTaken { real: ra, kind: kind.to_string() });
                let (class, cause) = match kind {
                    "illegal" | "privileged" | "unimplemented" => {
                        let (class, cause, _) = stops::program_check(&stops::ProgramTrap {
                            kind: Some(kind),
                            word: trap.word,
                            what: trap.what.as_deref(),
                        });
                        (class, cause)
                    }
                    "direct_store" => (
                        Class::Emulator,
                        format!(
                            "DIRECT-STORE ACCESS NOT SERVICED ({} of EA {:#x})",
                            trap.access.clone().unwrap_or_default(),
                            trap.ea.unwrap_or(0)
                        ),
                    ),
                    _ => (Class::Guest, format!("GUEST INTERRUPT {kind} (no delivery vector for it)")),
                };
                self.laps.stop.trap = Some(trap.clone());
                let text = format!(
                    "{cause} at EA {:#x} [real {}]",
                    ea.unwrap_or(Ea(0)),
                    ra.map_or("untranslatable".to_string(), |r| format!("{r:#x}"))
                );
                self.request_stop(m, Some(class), &text, false);
                m.request_stop();
                true
            }
        }
    }

    // -- the service processor's clock, store and power, for the environment's answers ----------

    /// The battery clock tracks the host's wall clock: the machine's time of day starts from
    /// the host's (`[clock] tod_start = "host"`).  A declaration that pins the time of day is
    /// the user's override: the battery clock then advances with the machine's own time.
    fn battery_tracks_wall(&self) -> bool {
        self.chassis.config.clock.tod_start == config::TodStart::Host
    }

    /// Bring the battery clock up to date before a time-of-day message: a write sets it (as an
    /// offset from what the clock counts from, so it goes on ticking); either way the device
    /// answers from the clock as it now stands.  An offset from the wall clock is the run's: the
    /// service processor keeps it while the processor has no power.
    fn clock_before(&mut self, m: &mut Machine, typ: u32, w4: u32, w8: u32) {
        use solstice_machine_ppcas::machine::BatteryClock;
        let clock = self.battery().before(typ, w4, w8, m.time_base());
        self.battery_said();
        if let Some(c) = clock {
            m.set_service_processor_clock(Some(c));
        }
    }

    /// The guest's clock as the panel shows it: the battery clock's offset from the host's,
    /// told the panel when it first stands and whenever it moves by a second or more (the
    /// clock's resolution) -- an operator's setting, or a pinned time of day drifting from the
    /// host's.
    fn publish_clock(&mut self, m: &Machine) {
        let Some(offset) = self.battery().guest_minus_host(m.time_base()) else { return };
        self.chassis.show_clock(offset);
    }

    /// The battery clock, held while it is used.
    fn battery(&self) -> MutexGuard<'_, Battery> {
        service_processor::hold(&self.battery)
    }

    /// What the battery clock did since last asked -- a write the system made, on either path
    /// -- said, and the offset it keeps across IPLs brought to the chassis and kept in the
    /// service processor's store.  The system's own time-of-day write (IPL Options, CHGSYSVAL
    /// QTIME) is the one thing that moves the offset, so each one leaves its line in the
    /// operator's log: the time set, the offset it stands at now against the host's clock, the
    /// offset it stood at, and where it is kept.
    fn battery_said(&mut self) {
        let heard = self.chassis.battery_heard(&self.battery);
        for &fields in &heard.set {
            let text = self.chassis.clock_set(&heard, fields);
            self.event("CLOCK", &text);
        }
    }

    fn front_panel_show(&mut self, step: Step, words: &[u32]) {
        // the panel is taken out while it logs through the system
        let mut panel = std::mem::take(&mut self.front_panel);
        let line = panel.show(self, step, words);
        self.front_panel = panel;
        self.chassis.src_shown(&line, words.first().copied());
    }

    fn front_panel_clear(&mut self, step: Step) {
        let mut panel = std::mem::take(&mut self.front_panel);
        let line = panel.clear(self, step);
        self.front_panel = panel;
        self.chassis.src_shown(&line, None);
    }

    /// The counters the panel's sampler reads, as of this crossing.
    fn publish_counters(&mut self, m: &mut Machine) {
        let printed = stations::printed(self);
        if let Ok(mut c) = self.chassis.counters.try_lock() {
            c.external = self.delivered_external;
            c.decrementer = m.dec_native_stats().0;
            if let Some(io) = self.bus.io {
                c.bus = io;
            }
            c.operator_waiting = self.laps.console_read_pending;
            c.lan_io = self.bus.lan_io;
            c.printer = printed;
            m.dasd_unit_ops(&mut c.dasd_units);
        }
    }

    /// The control port's clients' commands, taken and answered: the control panel's requests
    /// performed on the service processor's panel, a disc or a cartridge changed under the
    /// machine (one OPERATOR event, media.current rewritten), a save made due (when `halt`,
    /// the lap ends at the next instruction, and the save is taken between laps), a stop.
    /// Looked for between laps and at the service tick.
    pub(crate) fn poll_control(&mut self, m: &mut Machine, halt: bool) {
        Chassis::serve(&mut Risc { system: self, m, halt });
    }

    /// A disc or a cartridge changed under the running machine: the bus told, what the drives
    /// hold written.  Returns the operator's line.
    fn apply_media(&mut self, m: &mut Machine, req: &MediaRequest) -> Result<String, Refused> {
        let mut drive = self.chassis.drive.clone();
        let outcome = self.change_media(m, &mut drive, req);
        self.chassis.drive = drive;
        self.publish_drives();
        outcome
    }

    /// The guest ejected the disc (`0x5a02`, an install done with a volume) or loaded it
    /// (`0x5a01`): what the drives hold follows the drive, which has already changed, and the
    /// operator is told, with the bus's report of the change (`note`).
    fn guest_media(&mut self, change: solstice_machine::GuestMedia, note: &str) {
        let block_size = self.bus.optical.block_size;
        let (what, line) = match change {
            solstice_machine::GuestMedia::Ejected => {
                self.bus.ejected();
                let was = self.chassis.drive.media.disc.take();
                if was.is_some() {
                    self.chassis.drive.tray = was.clone();
                }
                ("ejected", media::optical_line(was.as_ref(), None, block_size))
            }
            solstice_machine::GuestMedia::Loaded(file) => {
                let disc = self.chassis.drive.tray.take().filter(|d| d.file == file).unwrap_or_else(|| media::Disc::file(&file));
                self.bus.loaded(&disc.file, disc.blocks(1));
                let was = self.chassis.drive.media.disc.replace(disc.clone());
                ("loaded", media::optical_line(was.as_ref(), Some(&disc), block_size))
            }
        };
        self.publish_drives();
        let steps = self.steps();
        self.event("RUN", &format!("The system {what} the disc: {line} [the bus reports the change: {note}]  (step {steps})"));
    }

    /// `req` performed on the bus's units and on `drive`, what the drives hold.  Returns the
    /// operator's line, with the bus's report of the change when the bus is live.
    fn change_media(&mut self, m: &mut Machine, drive: &mut media::Drive, req: &MediaRequest) -> Result<String, Refused> {
        if matches!(req, MediaRequest::LoadDisc(_) | MediaRequest::Eject(media::Unit::Optical)) {
            drive.tray = None; // the operator took the tray's disc, or put another in
        }
        let held = &mut drive.media;
        let (note, mut line) = match req {
            MediaRequest::Diskettes { .. } => return Err(Refused("this machine has no diskette magazine drive (a System/38's)".to_string())),
            MediaRequest::LoadCartridge(_) | MediaRequest::Eject(media::Unit::Tape) if !self.bus.tape.declared => {
                return Err(Refused("this machine declares no tape unit".to_string()));
            }
            MediaRequest::LoadCartridge(c) => {
                let note = self.bus.mount_tape(m, &c.file);
                (note, media::tape_line(held.cartridge.replace(c.clone()).as_ref(), Some(c)))
            }
            MediaRequest::Eject(media::Unit::Tape) => (self.bus.eject_tape(m), media::tape_line(held.cartridge.take().as_ref(), None)),
            MediaRequest::LoadDisc(d) => {
                let note = self.bus.mount(m, &d.file, d.size()?);
                (note, media::optical_line(held.disc.replace(d.clone()).as_ref(), Some(d), self.bus.optical.block_size))
            }
            MediaRequest::Eject(media::Unit::Optical) => {
                let block_size = self.bus.optical.block_size;
                (self.bus.eject(m), media::optical_line(held.disc.take().as_ref(), None, block_size))
            }
        };
        let note = note.transpose()?;
        if self.bus.live {
            line.push_str(&format!(" [the bus reports the change: {}]", note.as_deref().filter(|n| !n.is_empty()).unwrap_or("no report")));
            m.bus_look_now();
        }
        Ok(line)
    }

    /// The records the service processor has written that the store on disk does not yet hold
    /// are kept now, whichever path they came in on (the interface object the simulator
    /// environment answers, or the CE bus under the hardware environment): the processor's write
    /// generation ([`Machine::service_processor_nv_generation`]) past what the disk holds is the
    /// host's signal to keep.  Called after every lap ([`Keep::Lap`]), so the store is current
    /// between laps, where a clean stop ends the run and where the next IPL reloads it, and once
    /// more as the run ends ([`Keep::RunEnd`]), for a record taken after the last lap's keep;
    /// records written in a lap the run never leaves (a kill mid-lap) are the only ones a keep
    /// does not reach.  A keep that failed is tried again on a lap only once another record is
    /// written, and at the run's end.
    fn keep_store(&mut self, m: &mut Machine, when: Keep) {
        let generation = m.service_processor_nv_generation();
        let due = match when {
            Keep::Lap => self.chassis.nv.due(generation),
            Keep::RunEnd => self.chassis.nv.unkept(generation) != 0,
            Keep::Restore => !self.chassis.nv.changed(&m.service_processor_nv().into_iter().collect()).is_empty(),
        };
        if !due {
            return;
        }
        let records: chassis::Records = m.service_processor_nv().into_iter().collect();
        let steps = self.steps();
        match self.keep_nv(&records) {
            Err(e) => {
                self.chassis.nv.keep_failed(generation);
                if self.chassis.nv.failed == 1 {
                    self.say(&format!("-- SERVICE PROCESSOR: the store could not be kept ({e})"));
                }
            }
            Ok(path) => {
                let changed = self.chassis.nv.kept(generation, &records, path.clone());
                if let (Some(path), true) = (path, self.chassis.nv.keeps <= 3) {
                    let names: Vec<String> = changed.iter().map(|t| placement::nv_name(*t).map_or(format!("{t:#x}"), String::from)).collect();
                    let what = match names.len() {
                        0 => "the store (no record changed)".to_string(),
                        1 => format!("the {} record", names[0]),
                        _ => format!("the {} records", names.join(", ")),
                    };
                    self.say(&format!("-- SERVICE PROCESSOR: kept {what} in {} (step {steps})", path.display()));
                }
            }
        }
    }

    /// The power-off message: the service processor removes power and nothing runs after it
    /// -- no acknowledgement, no return.
    fn sp_power_off(&mut self, m: &mut Machine, typ: u32) {
        let steps = self.steps();
        self.battery().sp.power_off(steps);
        self.powered_off = Some(PoweredOff { step: steps, by: PowerOffBy::ServiceProcessor });
        self.say(&format!("-- POWER OFF: the service processor took message {typ:#x} at step {steps}"));
        let text = format!("GUEST POWERED OFF THE MACHINE (the service processor's power-off message {typ:#x}) -- power removed");
        self.request_stop(m, None, &text, true);
    }

    // -- the bus's events ---------------------------------------------------------------------------

    /// An IPL request: the service processor cycles the processor's power and starts an IPL of
    /// the type the system wrote to it (the type of this IPL when it wrote none), the keylock
    /// where it stands.  Nothing of this IPL runs after it -- no acknowledgement, no return.
    fn sp_ipl(&mut self, m: &mut Machine, typ: u32) {
        let steps = self.steps();
        let written = m.service_processor_ipl_type_writes() != 0;
        let (_, ipl_type) = self.chassis.panel_selections();
        let name = IplMessage::of(typ);
        self.say(&format!(
            "-- IPL REQUESTED: the service processor took message {typ:#x} ({name}) at step {steps}; IPL type {ipl_type} ({})",
            if written { "written by the system" } else { "no type written: the one the panel holds" }
        ));
        self.event("RUN", &format!("The system asked the service processor for an IPL ({name}): type {ipl_type}."));
        let text = format!("GUEST ASKED FOR AN IPL (the service processor's message {typ:#x}) -- the processor's power is cycled");
        self.request_stop(m, None, &text, true);
    }

    fn drain_bus(&mut self, m: &mut Machine) {
        if !self.bus.live {
            return;
        }
        self.flush_deferred();
        if let Some((change, note)) = m.take_guest_media() {
            self.guest_media(change, &note);
        }
        let raised = m.bus_link_report().raised;
        if raised != self.bus_events.raised_seen {
            self.bus_events.raised_seen = raised;
            m.set_idle_streak(0);
        }
        let steps = self.steps();
        let screen_trace = self.debug_screen_on();
        for ev in m.bus_events() {
            if screen_trace {
                self.debug_screen_event(m, &ev);
            }
            match ev.kind.as_str() {
                "halt" => {
                    self.bus_events.halts.push(ev.text.clone());
                    if self.bus_events.halted.is_none() {
                        // a request the bus cannot identify stops the run, with its bytes
                        self.bus_events.halted = Some(ev.text.clone());
                        let text = format!("BUS: {}", ev.text);
                        self.request_stop(m, Some(Class::Emulator), &text, true);
                    }
                }
                "declined" => {
                    let head = ev.text.split(" -- ").next().unwrap_or("").to_string();
                    if !self.bus_events.declines.contains_key(&head) {
                        self.bus_events.decline_detail.push(format!("step {steps}: {}", ev.text));
                    }
                    *self.bus_events.declines.entry(head).or_insert(0) += 1;
                }
                "trace" => self.trace_event(&ev.text),
                // the service processor on the bus took the machine on a CE message: the IPL
                // request or the power-off ends this IPL as the simulator environment's call does
                "sp_ipl" => self.sp_ipl(m, ev.source),
                "sp_power_off" => self.sp_power_off(m, ev.source),
                "console_write" | "console_discard" | "console_repaint" | "console_rejected" | "console_availability" => {
                    if let Some(c) = ev.console() {
                        stations::route(self, m, &c);
                    }
                }
                "filled" => {
                    let e = self.bus_events.fills.entry(format!("{:#06x}", ev.code)).or_default();
                    e.streams += 1;
                    e.bytes += ev.length;
                }
                _ => {}
            }
        }
        // under the hardware environment the SRC display and its clear reach the service
        // processor as CE messages on the bus (0x4a, 0x4b; more than one word comes by the DMA
        // before the display, which the service processor keeps): the panel's history is fed
        // from what the SP took, as the simulator environment's callout feeds it
        if self.machine_environment() == MachineEnvironment::Hardware {
            let change = m.panel().and_then(|p| self.bus_events.panel_seen.change(&p));
            match change {
                Some(PanelChange::Show(words)) => {
                    self.say(&format!(
                        "BUS| SP| step {steps}: SRC display ({} word(s)): {}",
                        words.len(),
                        words.iter().map(|w| format!("{w:08X}")).collect::<Vec<_>>().join(" ")
                    ));
                    self.front_panel_show(steps, &words);
                }
                Some(PanelChange::Clear) => {
                    self.say(&format!("BUS| SP| step {steps}: SRC clear"));
                    self.front_panel_clear(steps);
                }
                None => {}
            }
        }
    }

    fn trace_event(&mut self, text: &str) {
        self.bus_events.traces += 1;
        let steps = self.steps();
        // [log] bus_trace shows the IOP's own lines too (each Read VPD and the resource it
        // names: which units the system read); without it, only the activation lines.
        if text.starts_with("IOP| ") && !self.bus_events.trace_commands && !bus::iop_line_shown(text) {
            return;
        }
        if text.starts_with("LAN| ") {
            self.lan_event(text);
        }
        if text.starts_with("WS| ") || text.starts_with("IOP| ") || text.starts_with("LAN| ") || text.starts_with("ACME| ") {
            if self.bus_events.log.admit(text) {
                self.say(&format!("BUS| {text}"));
            }
            return;
        }
        if text.starts_with("SPD| ") {
            // the bus's own account of an inbound record refused, restarted, or waiting
            self.say(&format!("BUS| {text}"));
            return;
        }
        if self.bus_events.trace_commands && text.starts_with("CMD ") {
            self.say(&format!("BUS| {text}"));
        }
        if text.starts_with("DMA CROSSING ") {
            // a DMA span ran past its TCE page onto an entry that does not continue it: the bus
            // moves it page by page, so it is told, not stopped on
            self.say(&format!("-- {text}"));
            return;
        }
        if text.starts_with("IPCF ") {
            self.say(&format!("BUS| step {steps}  {text}"));
        }
    }

    /// A LAN port line the operator is told as it happens: the wire's reader ended, the link
    /// went down or came back, the adapter failed, the line is operational, the system asked
    /// for something the port does not model (once a run per kind) -- a `LAN` event through
    /// the rate limit, besides the trace line.  The chassis's `lan` fact follows every link
    /// change, held back or not.  True when the line was one.
    fn lan_event(&mut self, text: &str) -> bool {
        let Some(told) = self.bus_events.lan_line(text, crate::sys::now()) else { return false };
        if let Some(change) = told.change {
            self.bus.publish_lan(&self.chassis.feed, change);
        }
        if let Some(event) = told.event {
            self.event("LAN", &event);
        }
        true
    }

    /// After a resume: each console's link is told what the run last told it, as the state
    /// holds it -- a bound session, the display's screen sent first, or no session.  A link
    /// the run never told anything, and a station with no link, are left as a boot leaves them.
    pub(crate) fn consoles_as_restored(&mut self, m: &dyn StationCalls) {
        let port = STATION_PORT;
        for (lu, c) in &self.chassis.consoles {
            let told = if *lu != Lu::CONSOLE { self.bus_events.station_available.get(lu).copied() } else { self.bus_events.system_available };
            let (Some(link), Some(bound)) = (c.link.clone(), told) else { continue };
            if bound {
                if let Some(image) = m.console_image(port, *lu) {
                    link.set_screen_image(&image);
                }
                link.station_bound();
            } else {
                link.station_unbound(Some("")); // the state keeps no reason: the prompt names none
            }
        }
        self.flush_deferred();
    }

    // -- the reports ----------------------------------------------------------------------------------

    pub(crate) fn sp_interface_report(&self, m: &mut Machine) -> Vec<String> {
        let mut out = vec!["-- SERVICE PROCESSOR: the guest's interface object, answered at its methods".to_string()];
        let clock = match m.service_processor_clock() {
            Some(c) => service_processor::clock_text(c),
            None => "(none declared)".to_string(),
        };
        let (ticks, writes) = {
            let b = self.battery();
            (b.sp.ticks, b.sp.clock_writes)
        };
        out.push(format!(
            "   battery clock  {clock}{}",
            if ticks && self.battery_tracks_wall() {
                format!("   tracking the host's wall clock, {writes} set(s) by the system")
            } else if ticks {
                format!("   advancing with the machine's time, {writes} set(s) by the system")
            } else {
                "   standing at the instant the machine was built".to_string()
            }
        ));
        for (name, value, source) in m.service_processor_declarations() {
            out.push(format!("   {name:<14} {value}   <- {source}"));
        }
        let counters = m.service_processor_counters();
        if counters.as_ref().map_or(true, |c| c.by_type.is_empty()) {
            out.push("   no message reached the interface".to_string());
        }
        if let Some(c) = &counters {
            for (typ, n) in &c.by_type {
                out.push(format!(
                    "   type {:<6} {:<14} x{:<5} {}{}",
                    format!("{typ:#x}"),
                    Machine::ce_message_name(*typ).unwrap_or_else(|| "?".to_string()),
                    n.seen,
                    if n.performed != 0 { format!("performed x{}", n.performed) } else { String::new() },
                    if n.declined != 0 { format!("  declined x{}", n.declined) } else { String::new() }
                ));
            }
            out.push(format!(
                "   sends {} (resident {}); acknowledgements taken {}, declined {}, dropped {}; polls {}",
                c.sends, c.sends_resident, c.acks_taken, c.acks_declined, c.acks_dropped, c.asynch_polls
            ));
            out.push(format!(
                "   DMA to the service processor {} call(s), {} word(s); service-log appends with no log {}",
                c.dma_calls, c.dma_words, c.log_entries_skipped
            ));
            out.push(format!("   abstract-method calls {}", c.pure_virtual_hits));
        }
        if self.environment.interface.unreadable != 0 {
            out.push(format!("   unreadable message or buffer x{} (declined)", self.environment.interface.unreadable));
        }
        // the store
        let nv: chassis::Records = m.service_processor_nv().into_iter().collect();
        let records: Vec<String> = nv
            .iter()
            .map(|(t, r)| {
                let name = match *t {
                    NV_UNIT => "unit".to_string(),
                    NV_SYSTEM => "system".to_string(),
                    NV_PANEL => "panel".to_string(),
                    other => format!("{other:#x}"),
                };
                format!("{name} {} B", r.len())
            })
            .collect();
        out.push(format!(
            "   non-volatile store  {}; {} record(s) written this run{}{}",
            if records.is_empty() { "empty".to_string() } else { records.join(", ") },
            self.chassis.nv.writes,
            self.chassis.nv.kept_at.as_ref().map_or(String::new(), |p| format!(" -- kept in {}", p.display())),
            if self.chassis.nv.failed != 0 { format!(", {} save(s) FAILED", self.chassis.nv.failed) } else { String::new() }
        ));
        let info = chassis::describe_nv(&nv);
        if !info.is_empty() {
            let parts: Vec<String> = ["serial", "type", "system_id", "model", "feature", "load_source"]
                .iter()
                .filter_map(|k| info.iter().find(|(key, v)| key == k && !v.is_empty()).map(|(k, v)| format!("{} {v}", k.replace('_', " "))))
                .collect();
            out.push(format!("      {}", parts.join(", ")));
        }
        if let Some(at) = self.battery().sp.power_off_at {
            out.push(format!("   POWER OFF at step {at}"));
        }
        out
    }

    /// Where the processor's callouts went: each callout charged to the first test that
    /// fired, and the scheduler's deadlines by why and by which candidate won.  Most callout
    /// exits are answered inside the machine layer and never reach the system.
    fn report_callouts(&mut self, m: &mut Machine) {
        let w = m.callout_why();
        let tot = w.total();
        let steps = self.steps().max(Step(1));
        self.say(&format!("-- CALLOUTS: {tot} processor callout exit(s), {:.1} per 1000 instructions", 1000.0 * tot as f64 / steps.0 as f64));
        if tot == 0 {
            self.say("     none: nothing was armed");
            return;
        }
        let (why, won) = m.schedule_report();
        // `Counter.most_common`: by count, descending, ties in first-seen order
        let ranked = |rows: &[(usize, u64)], names: &[&str]| -> Vec<(String, u64)> {
            let mut out: Vec<(String, u64)> = rows.iter().filter_map(|(k, n)| names.get(*k).map(|name| (name.to_string(), *n))).collect();
            out.sort_by_key(|row| std::cmp::Reverse(row.1));
            out
        };
        let sw = ranked(&why, &SCHED_WHY);
        let ss = ranked(&won, &SCHED_WON);
        if !sw.is_empty() {
            let t: u64 = sw.iter().map(|(_, n)| n).sum();
            self.say(&format!("     of the deadlines the scheduler set ({t}), why:"));
            for (k, n) in &sw {
                self.say(&format!("       {:7.1}%  {n:12}  {k}", 100.0 * *n as f64 / t.max(1) as f64));
            }
            if !ss.is_empty() {
                let u: u64 = ss.iter().map(|(_, n)| n).sum();
                self.say(&format!("     and of the scheduled ones ({u}), which candidate was smallest:"));
                for (k, n) in ss.iter().take(8) {
                    self.say(&format!("       {:7.1}%  {n:12}  {k}", 100.0 * *n as f64 / u.max(1) as f64));
                }
            }
        }
        for (name, count, text) in CALLOUT_WHY {
            let n = count(&w);
            if n != 0 {
                self.say(&format!("     {name:<9} {n:12}  {:5.1}%   {text}", 100.0 * n as f64 / tot as f64));
            }
        }
        for line in callouts_since_and_armed(&w, self.laps.resumed_at.as_ref(), m.real_arms()) {
            self.say(&line);
        }
    }

    /// The host clock and the guest idle requests that drove it.
    fn report_clock(&mut self, m: &mut Machine) {
        let idle = m.idle_report();
        let host = m.clock_host_report();
        self.say(&format!("-- CLOCK: host bumps {}, {:#x} time-base ticks added", host.bumps, host.added));
        self.say(&format!(
            "     idle requests: {} wait(s), {:.3} s slept; {} jump(s); streak {}",
            idle.waits, idle.wait_secs, idle.jumps, idle.streak
        ));
        let declined: Vec<String> = idle.declined.iter().map(|(reason, n)| format!("{reason} x{n}")).collect();
        if idle.waits != 0 || idle.jumps != 0 || !declined.is_empty() {
            self.say(&format!("     last request: now {:#x}, deadline (r3) {:#x}", idle.last_now, idle.last_r3));
        }
        if !declined.is_empty() {
            self.say(&format!("     declined: {}", declined.join("; ")));
        }
        let details: Vec<String> = [
            ("wait capped", idle.wait_capped),
            ("wait skipped", idle.wait_skipped),
            ("bus due", idle.wait_bus_due),
            ("decrementer due", idle.wait_dec_due),
            ("bus capped", idle.wait_bus_capped),
            ("decrementer capped", idle.wait_dec_capped),
        ]
        .iter()
        .filter(|(_, n)| *n != 0)
        .map(|(name, n)| format!("{name} x{n}"))
        .collect();
        if !details.is_empty() {
            self.say(&format!("     wait outcomes: {}", details.join("; ")));
        }
        self.report_hint_spin(m);
    }

    /// The hint-spin idle (the hardware environment's) -- recognitions, services, time
    /// skipped, and every recording abandoned or ended, by reason.
    fn report_hint_spin(&mut self, m: &mut Machine) {
        use solstice_machine_ppcas::{Abandon, IdleRecognition, Unlearned};
        let (mode, rec, svc) = m.hint_spin_report();
        let rate = self.clock.rate.max(1) as f64;
        if mode == IdleRecognition::Off {
            return;
        }
        self.say(&format!(
            "-- CLOCK: hint-spin idle: {} recording(s), {} confirmed, {} served; time base raised {} ticks ({:.3} s guest), {:.3} s napped",
            rec.recordings, rec.confirmed, rec.served, svc.ticks, svc.ticks as f64 / rate, svc.secs
        ));
        self.say(&format!(
            "     services: {} asked, {} answered by the bus's owed completion, {} already reached; capped by the decrementer {}, the bus {}, the maximum {}",
            svc.asked, svc.by_bus, svc.reached, svc.dec_capped, svc.bus_capped, svc.max_capped
        ));
        if svc.timer_naps != 0 {
            let want = svc.timer_ticks as f64 / rate;
            self.say(&format!(
                "     napped on the host timer (no completion owed by the bus): {} nap(s), {:.3} s asked, {:.3} s taken, {:.1} us late on average",
                svc.timer_naps,
                want,
                svc.timer_secs,
                (svc.timer_secs - want) * 1e6 / svc.timer_naps as f64
            ));
        }
        self.say(&format!(
            "     time stamps the served iterations stored, moved on by the service's ticks: {} (failed {})",
            rec.stamps_moved, rec.stamps_failed
        ));
        self.say(&format!(
            "     re-arming polls: {} learned, {} refused (the iteration after the poll was not the one before it); {} service(s) past a poll, {} of them past two or more",
            rec.rearms, rec.rearms_refused, rec.past_polls, rec.past_polls_two
        ));
        let parts: Vec<String> = Unlearned::ALL
            .iter()
            .filter(|u| rec.rearms_unlearned[**u as usize] != 0)
            .map(|u| format!("{} x{}", u.name(), rec.rearms_unlearned[*u as usize]))
            .collect();
        self.say(&format!(
            "     new stamps that taught no poll (the polls learned forgotten): {}",
            if parts.is_empty() { "none".to_string() } else { parts.join("; ") }
        ));
        self.say(&format!(
            "     selects of a time-base operand by a compare's outcome: {} chose the time base, {} the clean operand",
            rec.selects_tb, rec.selects_clean
        ));
        for (title, counts) in [("abandoned before a service", &rec.abandoned), ("ended after a service", &rec.ended)] {
            let parts: Vec<String> =
                Abandon::ALL.iter().filter(|a| counts[**a as usize] != 0).map(|a| format!("{} x{}", a.name(), counts[*a as usize])).collect();
            self.say(&format!("     {title}: {}", if parts.is_empty() { "none".to_string() } else { parts.join("; ") }));
        }
        if rec.halted != 0 {
            self.say(&format!(
                "     HALTED (store-free, time-free cycles, never served): {} at anchor {:#x}",
                rec.halted,
                rec.halted_at.unwrap_or(0)
            ));
        }
        for (pc, n) in &rec.anchors {
            self.say(&format!("     anchor {pc:#x} {}: {n} service(s)", self.environment.name_ea(*pc)));
        }
        for (pc, word, n) in &rec.unmodeled {
            self.say(&format!("     unmodelled in a recording: {word:08x} at {pc:#x} {} x{n}", self.environment.name_ea(*pc)));
        }
    }

    /// What `[log] lan_trace` held back of the LAN port's per-frame trace lines, counted by
    /// kind, so a line left out is never a silent one.
    fn report_log_volume(&mut self) {
        let lines = self.bus_events.log.report_lines(24);
        if !lines.is_empty() {
            self.say(&format!("\n{}", lines.join("\n")));
        }
    }

    /// The LAN port's counters at run end, printed only when a port is attached.
    fn report_lan_port(&mut self, m: &mut Machine) {
        let Some(r) = m.lan_port_report() else { return };
        let lines = lan_port_lines(&r);
        self.say(&format!("\n{}", lines.join("\n")));
    }

    /// The bus's end-of-run account: the SPD bus, its IOPs and devices.
    pub(crate) fn bus_report(&self, m: &mut Machine) -> Vec<String> {
        let b = &self.bus_events;
        let k = m.bus_link_report();
        let c = m.bus_counters().unwrap_or_default();
        let mut out = vec![
            "-- BUS: the SPD bus, its IOPs and devices".to_string(),
            format!(
                "   ticks {}  held while the guest was in the hypervisor or an interrupt was undelivered {}  externals raised {}  \
                 operator records forwarded {}",
                k.ticks, k.host_waits, k.raised, b.inputs
            ),
        ];
        if b.unbound_writes != 0 {
            out.push(format!("   FINDINGS: {} write(s) reached the display while no LU-LU session was bound", b.unbound_writes));
        }
        if b.inputs_refused != 0 || b.discards != 0 || b.inputs_held != 0 {
            out.push(format!(
                "   operator records held {}, refused {}; reads taken away with records queued {}",
                b.inputs_held, b.inputs_refused, b.discards
            ));
        }
        if let Some(h) = &b.halted {
            out.push(format!("   HALTED: {h}"));
        }
        out.extend(bus_count_lines(&c, m.bus_multi_page().unwrap_or(0), m.console_rejections().unwrap_or((0, 0))));
        let window = k.window.map(|(table, start, size)| format!("table {table:#x} start {start:#x} size {size:#x}"));
        out.push(format!("   TCE window {}, programmed {} time(s)", window.unwrap_or_else(|| "none".to_string()), k.programmed));
        for (step, before, value) in m.tod_sets().iter().take(8) {
            out.push(format!(
                "   TOD register set at step {step}: {value:#x} (the time of day was {before:#x}; moved {} us)",
                (*value as i64).wrapping_sub(*before as i64) >> 12
            ));
        }
        out.push(format!("   ring base {}", m.ring_base().map_or("never programmed".to_string(), |base| format!("{base:#x}"))));
        if self.machine_environment() == MachineEnvironment::Hardware {
            out.extend(m.bus_access_report());
        }
        for h in b.halts.iter().take(8) {
            out.push(format!("   HALT: {h}"));
        }
        let mut declines: Vec<(&String, &u64)> = b.declines.iter().collect();
        declines.sort_by(|a, b| b.1.cmp(a.1));
        for (r, n) in declines.iter().take(8) {
            out.push(format!("   declined x{n:<4} {r}"));
        }
        for d in b.decline_detail.iter().take(8) {
            out.push(format!("      {d}"));
        }
        let st = m.storage_activity();
        out.push(format!(
            "   storage: optical {} op(s)/{} bytes, disk {} op(s)/{} bytes, sectors written {}",
            st.optical_ops, st.optical_bytes, st.dasd_ops, st.dasd_bytes, st.sectors_written
        ));
        let described = m.disk_unit();
        let units: Vec<&str> = described.split('\n').collect();
        if units.len() == 1 {
            out.push(format!("   the disk unit: {}", units[0]));
        } else {
            out.push("   the disk units:".to_string());
            out.extend(units.iter().map(|u| format!("      {u}")));
        }
        for (key, bus::Fills { streams, bytes }) in &b.fills {
            out.push(format!("   replies {key:<8} {streams} stream(s), {bytes:#x} byte(s)"));
        }
        out.extend(b.lan_limit.report_lines());
        for (key, v) in m.declarations() {
            out.push(format!("   DECLARED {key:<28} {v}"));
        }
        let rst = m.resource_table();
        out.push(format!(
            "   DECLARED {:<28} {} entr(ies), {:#x} bytes: {}",
            "the resource scan table",
            rst.len().saturating_sub(4) / 32,
            rst.len(),
            rst.iter().map(|b| format!("{b:02x}")).collect::<String>()
        ));
        out
    }

    /// The end-of-run report: the machine's ledgers, in a fixed order.
    fn report_run_end(&mut self, m: &mut Machine) {
        self.report_callouts(m);
        self.report_clock(m);
        self.report_log_volume();
        self.report_lan_port(m);
        let mut lines = Vec::new();
        lines.extend(self.front_panel.front.report_lines());
        lines.extend(self.sp_interface_report(m));
        let answered = m.escape_census().rows().iter().map(|r| r.2).sum();
        if let Some(env) = &self.environment.behaviours {
            lines.extend(env.report_lines(answered));
        }
        lines.extend(self.environment.site_code.report_lines());
        lines.extend(self.environment.io_report_lines());
        if self.bus.live {
            lines.extend(self.bus_report(m));
        }
        self.say(&format!("\n{}", lines.join("\n")));
    }

    fn release_devices(&mut self, m: &mut Machine) {
        if self.released {
            return;
        }
        self.released = true;
        for line in self.bus.release(m) {
            self.say(&format!("-- BUS: {line}"));
        }
    }
}

/// What the machine's declaration says of main store and of the service processor's store,
/// kept in the machine directory `directory`.
pub(crate) fn chassis_declaration(config: &ChassisConfig, directory: &Path) -> ChassisDeclaration {
    ChassisDeclaration {
        main_store_mb: config.machine.main_store as u64,
        instruction_rate: config.clock.rate as u64,
        processor_version: PROCESSOR_VERSION,
        processor_id: PROCESSOR_ID,
        model: config.machine.model.clone(),
        feature: config.machine.feature.clone(),
        map_main_store_whole: true,
        stop_out_of_bounds: true,
        // the service processor's store is the machine's, in its storage, always kept; the
        // System/38 has no service processor, and keeps none
        nv_dir: Some(crate::assets::storage(directory)),
        persist_nv: !config.machine.image.is_s38(),
        nv_file: chassis::NV_FILE.to_string(),
    }
}

impl Ipl<'_> {
    /// The machine and the system `config` declares, before anything is placed: every owner
    /// built (the stations' consoles among them, not yet listening) and the clock declared.
    /// [`Ipl::iml`] goes on from here; a test drives the system on it without an image.
    /// (A test's machine: its run is never unplugged.)
    #[cfg(test)]
    pub fn assemble(config: ChassisConfig, boot: IplSelection, session: crate::session::Session, media: Media, stop: Option<Step>, origin: &str) -> Result<Ipl<'static>, Refused> {
        let look = ScreenText::from_profile(profile::default())?;
        let mut ipl = Ipl::assemble_on(boot, Box::leak(Box::new(Chassis::new(config, session, origin, look))), media, stop)?;
        ipl.begin();
        Ok(ipl)
    }

    /// The owners of the next IPL on `chassis`, assembled, with the `media` the drives hold: the
    /// new machine counts into the cells the chassis holds.  The IPL borrows the chassis from
    /// here, and changes nothing of it until [`Ipl::begin`].
    fn assemble_on<'r>(boot: IplSelection, chassis: &'r mut Chassis, media: Media, stop: Option<Step>) -> Result<Ipl<'r>, Refused> {
        let config = chassis.config.clone();
        let prof = profile::default();
        let main_store = MainStore::new(chassis_declaration(&config, &chassis.session.machine));
        // the image's environment: what the chassis declares into the image, before anything is placed
        let load_source = boot.ipl_type.load_source(media.cartridge.as_ref());
        let topology = config.topology_declaration().and_then(|t| t.resolved()).and_then(|t| t.load_source(load_source))?;
        let environment = Environment::new(prof, image_declaration(&config, &boot, topology.load_source_address()))?;
        let (tod_base, tod_why) = clock::tod_start(config.clock.tod_start.text(), clock::host_now())?;
        let clock_decl = clock_declaration(&config.clock, config.machine.environment, tod_base);
        let mut bus_owner = Bus::new(topology);
        bus_owner.number = bus::system_bus(config.machine.environment);
        if let Some(disc) = &media.disc {
            let size = std::fs::metadata(&disc.file).map(|m| m.len()).unwrap_or(0);
            bus_owner.size_optical(Some(&disc.path()), size);
        }
        let panels = ConsolePanels::new(ScreenText::from_profile(prof)?, chassis.session.t0, None, config.log.show_hidden_input);
        let mut machine = Machine::sharing(0, &chassis.shared);
        clock::declare(&clock_decl, &mut machine).map_err(|e| Refused(format!("{e} -- rebuild the processor")))?;
        // a twinax printer's job is the IPL's own; the displays' consoles are the chassis's
        let printers = chassis.printers();
        // what the system set the battery clock to stands across IPLs when it tracks the wall
        let battery = chassis.battery(tod_base, clock_decl.units_per_tick());
        // Diagnostics belong to each IPL, including one the guest or panel restarts.
        let mut observers = Observers::new();
        observers.observe(Box::new(solstice_observe::StopDump::new().trap_cause(Box::new(stops::trap_cause))));
        let system = System {
            tod_why,
            chassis,
            main_store,
            powered_off: None,
            clock: clock_decl,
            laps: RunLoop::new(RunDeclaration::default()),
            bus_events: BusEvents::new(config.log.bus_trace, config.log.lan_trace),
            bus: bus_owner,
            battery,
            front_panel: crate::vm::IplPanel::new(),
            panels,
            printers,
            media,
            load_source,
            environment,
            stop_at: stop,
            delivered_external: 0,
            traps: Vec::new(),
            last_trap: None,
            released: false,
            bannered: false,
            observers: Some(Box::new(observers)),
            snapshot_at: None,
            snapshot_due: None,
            wall_carry: 0.0,
            keep_state_at_stop: false,
            ipl: boot,
        };
        Ok(Ipl { machine, system })
    }

    /// What the build goes on to once the owners are assembled, everything that can refuse:
    /// the processor's identity, main store mapped, the image placed, the bus armed.
    fn complete(&mut self) -> Result<(), Refused> {
        let (m, system) = (&mut self.machine, &mut self.system);
        system.say(&tod_start_line(system.clock.tod_base, &system.tod_why));
        if system.machine_environment() == MachineEnvironment::Hardware {
            let line = system.hardware_environment_line()?;
            system.say(&line);
        }
        identify(m)?;
        // main store, the processor's declarations, placement
        let mapped = system.main_store.map_main_store(m);
        system.say(&format!("-- MAIN STORE: {} MB, mapped as one region [0, {:#x})", system.main_store.decl.main_store_mb, mapped.unwrap_or(0)));
        m.set_tag_sel_window(0, 1 << 62);
        m.set_tag_provenance(false);
        let machine = system.chassis.session.machine.clone();
        system.place(m, &machine)?;
        // the interrupt line and the bus
        m.declare_interrupt_controller(true, 256, true);
        system.arm_bus(m)
    }

    /// Nothing more can refuse: the chassis turns to this IPL.  The displays' consoles are
    /// this IPL's, the store's tally starts again, the IPL is counted, and the service processor
    /// is reset for it and attached to the machine.  Before this, a refusal leaves the chassis
    /// as it was.
    fn begin(&mut self) {
        let (m, system) = (&mut self.machine, &mut self.system);
        let chassis = &mut *system.chassis;
        chassis.nv = NvStore::new(chassis_declaration(&chassis.config, &chassis.session.machine));
        chassis.turn_consoles(&system.panels.look);
        chassis.ipl_powered();
        // the service processor and its side of the guest's interface
        let tod_base = system.clock.tod_base;
        let battery = (tod_base != 0).then(|| service_processor::fields(clock::tod_moment(tod_base as i128)));
        chassis.service_processor().reset_for_ipl(battery);
        m.attach_service_processor(chassis.sp.clone());
        m.declare_battery_clock(service_processor::handle(&system.battery));
        system.say(&battery_clock_line(battery));
    }
}

/// The processor's identity, written: its version and its number, each read back.
fn identify(m: &mut Machine) -> Result<(), Refused> {
    for (spr, val, what) in [(287, PROCESSOR_VERSION, "PVR"), (1023, PROCESSOR_ID, "PIR")] {
        m.write(Register::Spr(spr), val);
        if m.read(Register::Spr(spr)) != val {
            return Err(Refused(format!("the processor did not take {what}")));
        }
    }
    Ok(())
}

/// What the chassis declares into the image for the IPL `boot` chose.
fn image_declaration(config: &ChassisConfig, boot: &IplSelection, load_source_device: Option<u16>) -> Declaration {
    Declaration {
        main_store_mb: config.machine.main_store as u64,
        main_store_cards: config.machine.cards().unwrap_or_default(),
        ipl_parameters: Some(placement::ipl_parameters()),
        ipl_type: Some(u64::from(boot.ipl_type.code())),
        keylock: Some(u64::from(boot.keylock.code())),
        load_source_bus: Some(i64::from(bus::system_bus(config.machine.environment))),
        // the machine's one IOP is the load source's, in its one slot
        load_source_unit: Some(i64::from(bus::IOP_UNIT.number())),
        // and the device behind it the IPL reads
        load_source_device,
        // the firmware environment the chassis declares: under the simulator's the machine
        // supplies the firmware's services; under the hardware's it presents what a real system
        // unit's firmware and service processor present
        environment: config.machine.environment,
        console_mode: Some(1),
        processor_counter: Some(PROCESSOR_COUNTER),
        model: config.machine.model.clone(),
        feature: config.machine.feature.clone(),
        hardware_model: config.machine.hardware_model.clone(),
        // the hardware's service processor presents the time base's period: the processor's
        // declared rate
        time_base_rate: (config.machine.environment == MachineEnvironment::Hardware).then_some(config.clock.rate as u64),
    }
}

/// The processor's clocks as the declaration's `[clock]` says them, the time of day counting
/// from `tod_base`.  Under the host clock the processor runs no faster than the declared rate
/// (its time base never ahead of the wall); under the hardware environment its idle loop --
/// which spins rather than asking to idle -- is recognised by its properties and served as the
/// idle request is.
fn clock_declaration(k: &config::ClockSection, environment: MachineEnvironment, tod_base: u64) -> ClockDeclaration {
    let mut decl = ClockDeclaration::at_rate(k.rate as u64);
    decl.tod_base = tod_base;
    decl.decrementer_on_time_base = k.decrementer == config::Decrementer::TimeBase;
    // edge: the architecture's rule -- the request is raised by bit 0 turning from 0 to 1 and
    // taking the interrupt cancels it.  V4R1's decrementer vector returns without reloading the
    // decrementer when it defers the tick; re-signalled while negative, it never leaves the vector
    decl.decrementer_edge = true;
    decl.host_clock = k.source == config::ClockSource::Host;
    decl.idle_jump = k.idle_advance;
    decl.idle_wait = true;
    decl.idle_wait_max = k.idle_wait_max;
    if let Some(seconds) = k.idle_jump_max {
        // [clock] idle_jump_max in guest seconds, as time-base ticks at the declared rate
        decl.idle_jump_max = (seconds * k.rate as f64) as u64;
    }
    decl.refuse_fast_forward = k.fast_forward == config::FastForward::Refused;
    if decl.host_clock {
        decl.pacing = clock::Pacing::DeclaredRate;
    }
    if environment == MachineEnvironment::Hardware {
        decl.idle_recognition = clock::IdleRecognition::HintSpin;
    }
    decl
}

impl System<'_> {
    /// The firmware environment this IPL's image runs under.
    fn machine_environment(&self) -> MachineEnvironment {
        self.environment.placement.decl.environment
    }

    /// What the hardware environment presents before the first instruction, said in one line:
    /// the environment-mode byte, the model's vector object, the IPL source by the IPL's type.
    fn hardware_environment_line(&self) -> Result<String, Refused> {
        let placement = &self.environment.placement;
        let source = match placement.hardware_ipl_source()? {
            Some(source) => {
                let (flags, select) = source.flags();
                format!(
                    "the IPL parameter block presents source {} for an IPL type {} (+0x1d {flags:#04x}, +0x1a {select:#04x}, +0x2a 0: power-on reset, main store not preserved)",
                    source.source(),
                    self.ipl.ipl_type.letter()
                )
            }
            None => "the IPL parameter block presents no source".to_string(),
        };
        Ok(format!(
            "-- ENVIRONMENT: hardware (environment-mode byte {}): the vector object {} of {} is placed at real 0 and entered at real {:#x}; {source}",
            placement.decl.environment.byte(),
            placement.image.vector_object,
            placement.decl.system_unit(),
            placement.image.entry
        ))
    }

    /// The load source's objects, placed: on a D IPL, the install disc's, or the tape's when
    /// the tape unit is the load source; on an A, B or C IPL, the installed load source's copy
    /// (C: the B copy).
    /// The directory is the chassis's to choose; the environment places from it and derives
    /// every site from the copy placed (no release is selected).  Under the debugger's
    /// checkpoints the disks are their images under copy-on-write overlays, and the load source
    /// is read as its unit reads it; an IPL built for a resume reads it through the chains the
    /// resumed state stands on.
    fn place(&mut self, m: &mut Machine, machine: &Path) -> Result<(), Refused> {
        let mut views = self.chassis.debug.as_ref().map_or_else(Vec::new, |d| d.checkpoints.views());
        for c in &self.chassis.resume_chains {
            let from = self.chassis.resume_pending.as_deref().unwrap_or("the snapshot");
            views.push(crate::debug::families::checkpoint::chain_view(c).map_err(|why| Refused(format!("{from} cannot be resumed: {why}")))?);
        }
        solstice_media::loadsource::read_through(views, || self.place_objects(m, machine))
    }

    fn place_objects(&mut self, m: &mut Machine, machine: &Path) -> Result<(), Refused> {
        let cache = machine.join("cache").join("symbols");
        self.bus.disk_images = crate::assets::dasd_image_paths(&self.chassis.config, machine);
        self.settle_disks()?;
        let img = self.bus.disk_images.load_source_unit().map_or(String::new(), |d| d.image.clone());
        let directory = self.objects(&img, &cache)?;
        // the I/O declarations' facts, from the topology
        let t = self.chassis.config.topology_declaration()?;
        let vpd = t.iop().filter(|iop| !iop.ccin.as_str().trim().is_empty()).map(iop_vpd);
        self.environment.place(
            &mut Placing { store: &mut self.main_store, m },
            directory.as_ref(),
            &img,
            self.ipl.ipl_type.side(),
            self.ipl.ipl_type.letter(),
            &cache,
            t.io_present.then_some(1),
            vpd,
            &mut |line| self.chassis.session.say(line),
        )?;
        // the sites in the code the link loader pages in, found on the installed load source
        // on an IPL type C
        self.environment.arm_linked_sites(m, &img, self.ipl.ipl_type.letter(), &mut |line| self.chassis.session.say(line))?;
        let hooks = format!("Functional simulator hook attachment points: {}.", self.environment.hooks);
        self.event("RUN", &hooks);
        Ok(())
    }

    /// Each disk image's overlay marker settled before the placement reads the image, as the
    /// image's open settles it ([`solstice_devices::fold`]): a fold cut short is finished, and a
    /// marker that refuses the image refuses the IPL.
    pub(crate) fn settle_disks(&mut self) -> Result<(), Refused> {
        for d in &self.bus.disk_images.units {
            let path = Path::new(&d.image);
            if !solstice_devices::fold::marker_path(path).exists() {
                continue;
            }
            let geometry = solstice_devices::DiskGeometry { sectors: crate::dasd::unit_geometry(&d.unit)?.sectors, ..solstice_devices::dasd::default_geometry() };
            let img = solstice_devices::dasd::DasdImage::open(path, geometry, true).map_err(|e| Refused(format!("DASD image {}: {e}", path.display())))?;
            if let Some(note) = img.fold_note() {
                self.chassis.session.say(note);
            }
        }
        Ok(())
    }

    /// The directory of the objects this IPL places -- the installed load source's copy (`img`
    /// the load-source unit's image), the SAVSYS tape's or the disc's -- or why there is none;
    /// the load source's and the tape's said.  `cache` keeps what is derived from them.
    fn objects(&mut self, img: &str, cache: &Path) -> Result<Box<dyn ObjectDirectory>, Refused> {
        let side = self.ipl.ipl_type.side();
        let directory: Box<dyn ObjectDirectory> = if !side.is_empty() {
            if img.is_empty() || !Path::new(img).exists() {
                return Err(Refused(format!(
                    "an IPL type {} reads its licensed internal code from the installed load source, and the DASD image \
                     '{img}' does not exist",
                    self.ipl.ipl_type
                )));
            }
            if let Some(why) = crate::assets::load_source_elsewhere(&self.chassis.config, &self.bus.disk_images, self.ipl.ipl_type.letter()) {
                return Err(Refused(why));
            }
            // the load table is the one the vector object placed at real 0 carries
            let vector = &self.environment.placement.image.vector_object;
            // the disk is scanned for its static directory once: the other copy, when this one
            // does not place, is found from it too
            let found = loadsource::static_directory(Path::new(img), profile::default());
            let d = found.clone().and_then(|f| LoadSourceDirectory::from_static(Path::new(img), side, Some(cache), vector, f)).map_err(|e| {
                Refused(solstice_environment::not_on_the_load_source(
                    img,
                    side,
                    self.ipl.ipl_type.letter(),
                    &e.message,
                    self.environment.placement.layout(),
                    Some(&found),
                ))
            })?;
            Box::new(d)
        } else if self.load_source == UnitKind::Tape {
            let cartridge = match &self.media.cartridge {
                Some(c) if c.file.exists() => &c.file,
                held => {
                    return Err(Refused(format!(
                        "an IPL type D from tape reads its licensed internal code from the SAVSYS tape in the tape unit, and {}",
                        held.as_ref().map_or("no cartridge is loaded (--tape TAP)".to_string(), |c| format!("the cartridge '{}' does not exist", c.path()))
                    )))
                }
            };
            let d = TapeDirectory::new(cartridge, Some(cache))
                .map_err(|e| Refused(format!("the cartridge is not a SAVSYS tape with a load source: {e}")))?;
            Box::new(d)
        } else if let Some(disc) = &self.media.disc {
            return Ok(Box::new(Directory::new(&disc.file, Some(cache))?));
        } else {
            // refused at the IML (Chassis::media_for); said as a boot that needs a disc says it
            return Err(Refused(
                "no install disc: no disc was named -- the optical drive is empty (the optical drive).  Name one with `boot --cdrom PATH`."
                    .to_string(),
            ));
        };
        let no_disc = if self.media.disc.is_some() { "the disc in the drive is optical media" } else { "no disc in the drive" };
        self.say(&format!("-- LOAD SOURCE: the objects are the ones {} names; {no_disc}", directory.describe()));
        Ok(directory)
    }

    /// The declared topology on the bus: the IOP, the storage controller with the optical drive
    /// and the disk units, the workstation controller; then the event reader.
    fn arm_bus(&mut self, m: &mut Machine) -> Result<(), Refused> {
        let fresh = false; // a fresh disk is a fresh `init`
        self.bus.disks = self.bus.disk_images.try_map(|x| DiskUnit::of(&x.image, &x.unit, fresh, x.key.address()))?;
        for line in self.bus.disks.power_on_lines() {
            self.say(&line);
        }
        let (base, size) = self.environment.placement.image.interrupt_controller;
        m.install_interrupt_controller(base, size);
        if !self.bus.tape.declared {
            if let Some(c) = self.media.cartridge.take() {
                self.say(&format!("-- BUS: --tape names {} but the chassis declares no tape unit: the cartridge is not loaded", c.named));
            }
        }
        let medium = self.media.disc.as_ref().map(|d| d.file.clone());
        let cartridge = self.media.cartridge.as_ref().map(|c| c.file.clone());
        let lan = self.chassis.config.lan.clone();
        self.bus.ethernet = Some(bus::EthernetConfig::of(lan.as_ref(), self.chassis.session.machine.clone()));
        self.bus.clock_rate = Some(self.clock.rate);
        self.bus.unique_id = self.chassis.nv.load_nv().ok().flatten().and_then(|got| chassis::unique_id_of(&got.records));
        let wire = self.chassis.feed.clone();
        let notes = self.bus.arm(m, medium.as_deref(), cartridge.as_deref(), self.load_source, &wire).map_err(|e| {
            Refused(format!("-- BUS: {e}.  The machine is not booted without a controller it declares."))
        })?;
        // Text Assist, where a station's declaration says its client does it.
        let text: Vec<crate::twinax::Station> = self.chassis.config.stations.iter().filter(|st| st.text_assist && !st.printer()).cloned().collect();
        for st in text {
            let on = m.set_text_assist(crate::twinax::STATION_PORT.into(), st.lu().into(), true);
            self.say(&format!(
                "-- BUS: station {} {}: Text Assist {}",
                st.name(),
                st.device(),
                if on { "on (the text data stream is its client's to edit)" } else { "NOT on: the workstation controller has no display there" }
            ));
        }
        // the hardware environment: the service processor is units 0 and 1 of the bus, and the
        // bus is modelled register by register, so a store it does not know stops the run
        if self.machine_environment() == MachineEnvironment::Hardware {
            m.declare_service_processor_on_bus();
            m.declare_bus_unhandled(solstice_bus::access::UnhandledAccess::Stop);
            self.say(
                "-- ENVIRONMENT: hardware: the service processor is units 0 and 1 of the bus (CE messages, the OLC request \
                 and the direct-select probes are answered on the wire); a store the bus neither acts on nor names as \
                 without effect, and every request it declines, stops the run",
            );
        }
        for n in notes {
            if n.starts_with("WARNING:") {
                self.event("WARNING", n.trim_start_matches("WARNING: "));
            } else if n.starts_with("the LAN port's wire: vmnet") {
                self.event("LAN", &n);
            }
            self.say(&format!("-- BUS: {n}"));
        }
        self.say(&self.bus.attached_line(medium.as_deref(), cartridge.as_deref()));
        if let Some(line) = self.bus.console_line() {
            self.say(&line);
        }
        Ok(())
    }

    // -- the lifecycle ---------------------------------------------------------------------------

    fn declare_clock(&mut self, m: &mut Machine) -> Result<(), Refused> {
        clock::declare_policy(&self.clock, m);
        if self.clock.refuse_fast_forward {
            self.environment.refuse_fast_forward(m)?;
        }
        Ok(())
    }

    /// (Re)build the callout set: the clock's policy, the machine's own sites, the scheduler's
    /// periodic work; then take the processor's callouts.
    pub(crate) fn install_callouts(&mut self, m: &mut Machine) -> Result<(), Refused> {
        self.declare_clock(m)?;
        self.laps.reset_callouts(m);
        for (_, why) in self.environment.hot_sites() {
            self.laps.count(&format!("hot sites: {why}"), 1);
        }
        self.laps.count("hot sites: the I/O declarations", self.environment.io_sites().len() as u64);
        for ea in self.environment.patches.addresses().collect::<Vec<_>>() {
            m.hot_ea_add(ea);
        }
        // each site at the effective addresses its instruction executes under, and never at the
        // real it was placed at: the code is answered in whatever frame the system pages it
        // into, and other code in that frame is not called out
        let eas = self.environment.site_eas();
        for ea in &eas {
            m.hot_ea_add(*ea);
        }
        let d = &self.laps.decl;
        m.declare_schedule(
            d.service_every,
            d.stall_window,
            d.heartbeat_every,
            self.clock.epoch_mirror.then_some(d.epoch_poll),
            solstice_machine_ppcas::vector::entry(
                self.environment.placement.image.vector_base + solstice_machine_ppcas::vector::EXTERNAL,
            ),
            Vec::new(),
            self.laps.census.is_some(),
        );
        m.set_delivery_log_keep(d.delivery_log_keep);
        m.set_deadline(1 << 62);
        self.laps.installed = true;
        let sites = self.environment.site_code.len();
        self.say(&format!("-- callouts: {sites} site(s) armed at {} effective address(es), no real address", eas.len()));
        if let Some(mut obs) = self.observers.take() {
            let armed = obs.install(m, &self.environment, self.environment.site_code.placed_reals());
            self.observers = Some(obs);
            let fx = armed.map_err(Refused)?;
            self.perform(m, fx);
        }
        Ok(())
    }

    /// What the service processor delivers before the first instruction: the IPL declaration,
    /// the system unit's VPD and the store the chassis keeps, each written into the image by
    /// the environment.
    fn power_on(&mut self, m: &mut Machine) -> Result<(), Refused> {
        self.chassis.show_panel();
        let ipl = self.environment.placement.declare_ipl(&mut Placing { store: &mut self.main_store, m }, false)?.clone();
        // the line the cache description presents is the line `dcbz` zeroes, in either environment
        let image = &self.environment.placement.image;
        let (v, lines_of) = (image.processor_cache, image.cache_model.clone());
        m.declare_data_cache_line(v.data_line).map_err(Refused)?;
        if let Some(at) = ipl.processor_cache_vpd_at {
            let lines_of = lines_of.map_or_else(String::new, |model| format!(" (model {model:?}'s lines; dcbz zeroes the data line)"));
            self.say(&format!(
                "-- PROCESSOR VPD: the cache description is placed at real {at:#x} (processor area 0 + {:#x}): instruction {} KB / {} B, data {} KB / {} B{lines_of}, L2 {:#x}, L3 {:#x} -- what the hardware's service processor leaves there",
                self.environment.placement.layout().processor_cache_vpd, v.instruction_cache_kb, v.instruction_block, v.data_cache_kb, v.data_line, v.l2, v.l3
            ));
        }
        if let Some((area, t)) = ipl.processor_timing {
            let lay = self.environment.placement.layout();
            self.say(&format!(
                "-- PROCESSOR VPD: the cycle time {:#010x} and the time-base period {:#010x} are placed in processor area 0 at real {area:#x} (+{:#x}, +{:#x}): a time base of {} ticks a second -- what the hardware's service processor leaves there",
                t.cycle_time, t.time_base_period, lay.processor_cycle_time, lay.processor_time_base_period, self.chassis.config.clock.rate
            ));
        }
        if let Some(at) = ipl.hardware_io_vpd_at {
            let naca = match ipl.io_vpd_naca_kept {
                None => "also named at [NACA+0x28]".to_string(),
                Some(v) => format!("not named at [NACA+0x28]: the image keeps its own {v:#018x} there, no NACA"),
            };
            self.say(&format!("-- I/O VPD: the hardware environment's blob is placed at real {at:#x} ([BCB+0x28], {naca}): one bus control adapter, copper tag {:#x}, bus {}, no expansion cards", placement::HardwareIoVpd::COPPER_TAG, self.bus.number));
        }
        if let Some((slots, header)) = ipl.sp_areas_filled {
            self.say(&format!("-- SP AREAS: the image's own mapper lays its SP areas out and leaves them null: the service processor named {slots} slot(s) and staged {header} header entr(ies) (declared: V4R4's table)"));
        }
        let block = self.environment.placement.ipl_parameters()?;
        let at = self.environment.placement.declare_ipl_parameters(&mut Placing { store: &mut self.main_store, m })?;
        self.say(&ipl_parameters_line(&block, Real(at)));
        if let Some(vpd) = self.environment.placement.declare_vpd(&mut Placing { store: &mut self.main_store, m })? {
            self.say(&format!("-- SYSTEM VPD: model '{}', processor feature '{}' (real {:#x})", vpd.model, vpd.feature, vpd.area));
        }
        self.supply_store(m)
    }

    /// The store the chassis keeps, supplied to the image: brought up to the declaration first
    /// (and kept so), and what the image took said.
    fn supply_store(&mut self, m: &mut Machine) -> Result<(), Refused> {
        let Some(mut got) = self.chassis.nv.load_nv()? else { return Ok(()) };
        if self.chassis.nv.follow_declaration(&mut got)? {
            self.keep_nv(&got.records)?;
        }
        let supply = self.environment.placement.supply_nv(&mut Placing { store: &mut self.main_store, m }, &got.records)?;
        if supply.refused.is_none() {
            self.chassis.nv.supplied = got.records.clone();
        }
        got.supplied = supply.supplied;
        got.refused = supply.refused;
        m.service_processor_load_nv(got.records.iter().map(|(t, r)| (*t, r.clone())).collect());
        let summary = got.summary();
        self.event("RUN", &summary);
        Ok(())
    }

    /// The service processor's store kept in the machine directory, stamped with the step and
    /// the host's local time.  Where it was kept, when it is kept.
    fn keep_nv(&self, records: &chassis::Records) -> Result<Option<std::path::PathBuf>, chassis::ChassisError> {
        let now = crate::sys::Civil::local(crate::sys::now() as i64).iso().replace('T', " ");
        self.chassis.nv.save_nv(records, self.steps(), solstice_formats::json::Value::from(now))
    }

    /// The control panel a resumed machine's service processor holds when its package carries
    /// no record of it (an archival snapshot's): the state does not carry the panel's
    /// selections, so the keylock and the IPL type are the boot's.  (An IPL declares nothing:
    /// the service processor keeps its panel from one IPL to the next, and the operator and the
    /// system change it there.)
    fn declare_panel(&mut self, m: &mut Machine) {
        m.declare_service_processor_panel(Some(self.ipl.keylock.code()), Some(self.ipl.ipl_type.code()));
        self.chassis.show_panel();
    }

    /// A checkpoint restore put back the service processor's store and its write generation as
    /// they were saved, while the disk holds what the run last kept: the baseline moves to the
    /// restored generation (records written from here are kept as a run's are), and the restored
    /// store is kept now where it differs from the disk's.  A resume does not come here: its
    /// run takes the baseline before its first lap.
    pub(crate) fn after_restore(&mut self, m: &mut Machine) {
        let generation = m.service_processor_nv_generation();
        self.chassis.nv.persisted_generation = generation;
        self.chassis.nv.failed_generation = None;
        self.keep_store(m, Keep::Restore);
    }

    /// The disk units' facts, for the front panel's viewers: this IPL's, as its bus holds them.
    fn publish_disks(&self) {
        let disks: Vec<crate::feed::DiskFact> = self.bus.disks.units.iter().map(|d| crate::feed::DiskFact { image: d.image.clone(), model: d.model.clone() }).collect();
        self.chassis.show_disks(&disks);
    }

    /// What the drives hold, for the operator's commands and the front panel's viewers.
    pub(crate) fn publish_drives(&self) {
        self.chassis.show_drives(self.bus.optical.blocks, self.steps(), self.bus.tape.declared);
    }

    /// Once per run, before the first lap: the interrupt path's policy and the patch table
    /// closed.
    fn prepare_run(&mut self, m: &mut Machine) {
        // the store on disk holds what power-on supplied: the run writes from this generation,
        // and a write past it is what the host keeps (loading the store is not a write).
        let records: chassis::Records = m.service_processor_nv().into_iter().collect();
        self.chassis.nv.disk_reflects(m.service_processor_nv_generation(), &records);
        m.configure_stops(true);
        m.stop_on_system_call(Some(self.environment.placement.image.power_off_call));
        self.declare_run(m);
        self.environment.patches.frozen = true;
        if !self.bannered {
            self.bannered = true;
            self.banner();
        }
    }

    /// The machine declarations a run makes before its first lap that its state does not carry
    /// (the policy and the stop code it does); a checkpoint restore makes them again.
    pub(crate) fn declare_run(&mut self, m: &mut Machine) {
        // the hardware environment's bus controller: the two registers its code READS -- Rbcn
        // 0x300000 and Sbsr 0x300b00 in the bus's window (a = 0, the bus's number) -- answer the
        // last value stored there, i.e. 0: the code checks the read's return code, not its value,
        // and 0 selects its defaults.  The Sbsr's AND and OR ports change the value its read
        // answers, and the bus sets its time-out bit when a direct select finds no card
        // (`solstice_bus::access::BusTimeout`); the time-out's recovery also reads the bus status
        // word, which answers valid, and the stuck-fault test register, which answers 0.  Its
        // time-of-day register, offset 0x101600, in the bus's window (the hypervisor's too, b = 1:
        // under this environment the bus is 1), answers the machine's time of day, which SPR 1022
        // answers too.
        let hardware = self.machine_environment() == MachineEnvironment::Hardware;
        let window = |register: u32| solstice_bus::wire::VioAddress::compose(self.bus.number, register);
        use solstice_bus::wire::reg;
        let read_allow = if hardware { vec![window(0x30_0000), window(reg::SBSR)] } else { Vec::new() };
        m.declare_direct_store(true, false, read_allow, 8192);
        if hardware {
            use solstice_machine_ppcas::{Port, PortOp};
            let sbsr = window(reg::SBSR);
            m.declare_bus_registers(
                vec![(window(reg::BSW), reg::BSW_VALID), (window(reg::SFT), 0)],
                vec![
                    (window(reg::SBSR_AND), Port { register: sbsr, op: PortOp::And }),
                    (window(reg::SBSR_OR), Port { register: sbsr, op: PortOp::Or }),
                ],
            );
            m.declare_clock_registers(vec![window(0x10_1600)]);
        }
        m.declare_bus_link(self.clock.bus_complete_on_idle);
    }

    /// After a saved state was read over machine `m` -- a resume in a new process
    /// ([`Ipl::restore`]), a debugger checkpoint restored in place -- what the state does not
    /// carry, brought in line with it, one sequence for both: the saved run's stop diagnosis
    /// dropped, the run's declarations made again, each console's link told what the state says
    /// the run told it, the service processor's panel put back (`panel`, a checkpoint's record of
    /// its selections and of what the front panel had seen; else the boot's selections, and the
    /// front panel's view blank), every real address the system armed disarmed and the sites'
    /// effective addresses armed (a state an earlier engine saved armed the reals), and the
    /// panel's and the drives' facts published.
    pub(crate) fn after_load(&mut self, m: &mut Machine, panel: Option<&crate::snapshot::PanelCarry>) {
        // a stop state is saved after the run recorded why it stopped: that diagnosis belongs
        // to the saved run, and would stop the first lap of this one again
        self.laps.stop = Default::default();
        self.declare_run(m);
        self.consoles_as_restored(m);
        // the state does not carry the panel-services opt-in either: the configuration's, on
        // every load (a checkpoint's panel record as much as the boot's)
        self.chassis.service_processor().declare_panel_services(self.chassis.config.machine.panel_services && self.chassis.config.machine.environment == crate::config::MachineEnvironment::Hardware);
        match panel {
            Some(p) => {
                m.put_service_processor_selections(p.selections);
                self.bus_events.panel_seen = p.seen;
            }
            None => self.declare_panel(m),
        }
        self.chassis.show_panel();
        // an observer's real arms in the state stay: the observers arm by real, and their
        // budgets are in the state
        self.laps.disarm_reals(m);
        for ea in self.environment.site_eas() {
            m.hot_ea_add(ea);
        }
        self.publish_drives();
    }

    /// The run's configuration banner.
    fn banner(&mut self) {
        let medium = format!("medium:  {}", self.media.describe_disc("the optical drive"));
        let boot = self.ipl.banner_lines(&self.media, self.load_source, "boot:    ");
        let mut rest = Vec::new();
        if let Some(env) = &self.environment.behaviours {
            rest.push(format!("chassis: {}", env.banner_line()));
        }
        rest.extend(self.bus.topology.banner());
        rest.extend(self.environment.patches.lines());
        if let Some(obs) = &self.observers {
            rest.extend(obs.banner_lines());
        }
        self.chassis.banner(vec![medium], boot, rest);
    }
}

/// What the service processor makes of an `attn`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Attended {
    /// A request it answered: the processor runs on at the next instruction.
    Resumed,
    /// The machine ends, with why when the attention area said so (None: no area to read).
    Ends(Option<String>),
}

impl System<'_> {
    /// An `attn` at `ea`, as the service processor takes it under the hardware environment: it
    /// reads the attention area the boot control block names ([`placement::Attention`]).  A
    /// set terminate mark ends the machine; a request whose command the machine answers is
    /// consumed (its command byte cleared) and the processor resumed; anything else ends it.
    pub(crate) fn attended(&mut self, m: &mut Machine, ea: u64) -> Attended {
        let Some(at) = self.environment.placement.image.attention.clone() else { return Attended::Ends(None) };
        if self.machine_environment() != MachineEnvironment::Hardware {
            return Attended::Ends(None);
        }
        let read = |m: &Machine, real: u64, n: usize| m.read_real(real & REAL_MASK, n).ok();
        let be = |b: &[u8]| b.iter().fold(0u64, |v, x| v << 8 | u64::from(*x));
        let area = match read(m, at.area_pointer, 8) {
            Some(b) if be(&b) & REAL_MASK != 0 => be(&b) & REAL_MASK,
            _ => return Attended::Ends(Some(format!("the boot control block names no attention area at {:#x}", at.area_pointer))),
        };
        let mark = read(m, area + at.terminate, 2).map(|b| be(&b));
        if mark == Some(at.terminate_mark) {
            return Attended::Ends(Some(format!(
                "a termination is signalled: the attention area {area:#x} +{:#x} holds {:#06x}",
                at.terminate, at.terminate_mark
            )));
        }
        let Some(slot) = read(m, area + at.request, placement::Attention::SLOT as usize) else {
            return Attended::Ends(Some(format!("the attention area {area:#x} cannot be read")));
        };
        let command = u64::from(slot[at.command_in_slot()]);
        if !at.resume.contains(&command) {
            return Attended::Ends(Some(format!(
                "the attention area {area:#x} holds command {command:#04x}, which the machine does not answer"
            )));
        }
        if m.write_real((area + at.command) & REAL_MASK, &[0], None).is_err() {
            return Attended::Ends(Some(format!("the attention area {area:#x} cannot be written")));
        }
        self.say(&format!(
            "-- SERVICE PROCESSOR ATTENTION at EA {ea:#x}: processor {}, command {command:#04x}, halfword {:#x}, pointer {:#x} \
             (attention area {area:#x}): answered, the command consumed, the processor resumed",
            slot[0],
            be(&slot[2..4]),
            be(&slot[4..12])
        ));
        Attended::Resumed
    }
}

impl Ipl<'_> {
    /// Power the machine on and run it for `budget` instructions.  Returns how the IPL ended.
    pub fn execute(&mut self, budget: Step) -> Result<End, Refused> {
        self.system.install_callouts(&mut self.machine)?;
        self.system.power_on(&mut self.machine)?;
        self.system.laps.t0 = Some(crate::sys::now());
        let mut entry = self.system.environment.placement.image.entry;
        if self.system.environment.placement.image.cold_start == ColdStart::Machine {
            let (line, at) = self.system.environment.cold_start(&mut self.machine)?;
            self.system.say(&line);
            entry = at;
        }
        Ok(self.run(Ea(entry), budget))
    }

    /// Resume the machine a snapshot saved: the callouts installed as a boot installs them,
    /// the state read over the machine just built (the power-on's work is in it), then the run
    /// from where the snapshot stood, for `budget` instructions in all.
    pub fn resume(&mut self, resume: &Resume, budget: Step) -> Result<End, Refused> {
        let pc = self.restore(resume)?;
        Ok(self.run(pc, budget))
    }

    /// The resume up to its run: the state read over the machine just built, every real
    /// address the system armed in it disarmed and the sites' effective addresses armed, as a
    /// boot of this engine arms them.  Returns where the machine stands.
    pub(crate) fn restore(&mut self, resume: &Resume) -> Result<Ea, Refused> {
        let parsed = solstice_formats::state::Parsed::parse(&resume.state).map_err(|e| Refused(format!("the snapshot's state: {e}")))?;
        self.system.install_callouts(&mut self.machine)?;
        self.machine.for_each_disk(&mut |u| u.resume_on(&resume.made));
        self.load_state_file(&parsed).map_err(|e| Refused(format!("the snapshot cannot be resumed: {e}")))?;
        // the disks the state saw, each image with the overlay chain it stood on: only once the
        // state is read, so a state that cannot be leaves no overlay (nor a disk_writes marker)
        self.stand_on_chains(resume)?;
        self.system.after_load(&mut self.machine, resume.panel.as_ref());
        self.system.laps.t0 = Some(crate::sys::now());
        let pc = Ea(self.machine.read(Register::Pc));
        let steps = self.system.steps();
        self.system.laps.resumed_at = Some((steps, self.machine.callout_why()));
        self.system.event("RUN", &format!("Resumed from {}: the machine stands at step {steps}, pc {pc:#x}; it runs on from there.", resume.from));
        if let Some(line) = &resume.tainted {
            self.system.event("RUN", &format!("The state resumed from is DEBUG-TAINTED -- a debugger changed the run that saved it: {line}"));
            self.system.chassis.resumed_taint = Some(line.clone());
        }
        Ok(pc)
    }

    /// A resumed package's overlay chains: each disk unit's image overlaid again with the chain
    /// its state stood on, by the debugger, which keeps the overlays for the rest of the run
    /// (later IPLs, checkpoints, `disk_writes` at its end).  Refused without a debugger that
    /// keeps checkpoints, and when a chain cannot be stood on (its image written since, a layer
    /// gone).
    fn stand_on_chains(&mut self, resume: &Resume) -> Result<(), Refused> {
        if resume.chains.is_empty() {
            return Ok(());
        }
        let refused = |why: &str| Refused(format!("{} cannot be resumed: {why}", resume.from));
        let Some(mut dbg) = self.system.chassis.debug.take() else {
            return Err(refused(
                "its disks stand on copy-on-write overlay chains, which the debugger keeps -- the machine file needs [debug] with an endpoint (gdb_listen or api_listen), access = \"checkpoint\" and checkpoints",
            ));
        };
        let outcome = if dbg.options.checkpoint_dir.is_none() {
            Err("its disks stand on copy-on-write overlay chains, which the debugger's checkpoints keep -- the machine file's [debug] needs checkpoints = \"DIR\"".to_string())
        } else {
            let policy = dbg.options.disk_writes.clone();
            let chassis = &self.system.chassis;
            dbg.checkpoints.resume_overlays(&resume.chains, &resume.from, &mut |f| self.machine.for_each_disk(f), &policy, &chassis.config, &chassis.session.machine)
        };
        self.system.chassis.debug = Some(dbg);
        let n = outcome.map_err(|why| refused(&why))?;
        self.system.say(&format!("DEBUG| the resume stands {n} disk unit(s) on the overlay chains of {}; the DASD images are read only", resume.from));
        let notes = self.system.chassis.debug.as_ref().map(|d| d.checkpoints.lock_notes()).unwrap_or_default();
        for note in notes {
            self.system.say(&format!("DEBUG| {note}"));
        }
        Ok(())
    }

    /// One lap: the machine runs from `pc` for up to `count` instructions (0: unbounded) with
    /// the system lent to it, and every trap it hands back is serviced here between its runs.
    fn lap(&mut self, mut pc: Ea, count: Step) -> Result<(), LapFault> {
        let budget = if count == Step(0) { Step(1 << 62) } else { count };
        let start = self.system.steps();
        let result = loop {
            let left = budget.saturating_sub(self.system.steps().wrapping_sub(start));
            if left == Step(0) {
                break Ok(());
            }
            let exit = match self.machine.run(pc.0, left.0, &mut self.system) {
                Ok(exit) => exit,
                Err(e) => break Err(LapFault::Machine(e)),
            };
            let Some(trap) = exit.trap else { break Ok(()) };
            if !self.system.service_trap(&mut self.machine, &trap) {
                break Err(LapFault::Unserviced { kind: trap.kind, pc: Ea(trap.pc), ea: trap.ea.map(Ea) });
            }
            if self.machine.stop_requested() {
                break Ok(());
            }
            pc = Ea(self.machine.read(Register::Pc));
        };
        self.system.after_lap(&mut self.machine);
        result
    }

    /// Laps from `start` until `budget` instructions have retired or a stop is requested.
    /// Returns how the IPL ended; the caller ends it ([`Ipl::end`]), and the run with it when
    /// that is how it ends.
    pub fn run(&mut self, start: Ea, budget: Step) -> End {
        self.system.prepare_run(&mut self.machine);
        if self.system.chassis.debug.is_some() {
            // a pause before the first lap stands at the first instruction
            self.machine.write(Register::Pc, start.0);
            self.debug_install();
        }
        let mut pc = start;
        let ci = self.system.laps.decl.console_idle.clone();
        let pacing = self.system.clock.pacing;
        let per_second = (self.system.clock.rate * self.system.clock.divisor) as f64;
        let ticks_per_second = self.system.clock.rate as f64;
        let paced_from = clock::PacedFrom::now(self.system.steps(), self.machine.time_base());
        if pacing == clock::Pacing::DeclaredRate {
            self.system.say(&format!("-- CLOCK: pacing {} ({} instructions per second)", pacing.describe(), per_second as u64));
        }
        if self.system.clock.idle_recognition != clock::IdleRecognition::Off {
            self.system.say(&format!("-- CLOCK: idle recognition {}", self.system.clock.idle_recognition.describe()));
        }
        loop {
            if pacing == clock::Pacing::DeclaredRate {
                // the guest's clock against the host's: the time base's advance (work at the
                // rate, plus what idle added) over the wall's
                let ahead = paced_from.ahead(solstice_machine::sched::host_now(), self.machine.time_base(), ticks_per_second);
                if ahead > clock::Pacing::SLACK {
                    let nap = ahead.min(clock::Pacing::MAX_NAP);
                    self.system.laps.paced_sleeps += 1;
                    self.system.laps.paced_slept += nap;
                    self.machine.nap_between_laps(nap);
                }
            }
            self.system.chassis.show_panel();
            self.system.poll_control(&mut self.machine, false);
            self.system.poll_snapshot(&mut self.machine, false);
            if let Some(req) = self.system.snapshot_due.take() {
                self.take(req);
                if self.system.stopped_by().is_some() {
                    break;
                }
            }
            // the debugger's pause, taken between laps: the machine stands where the lap ended
            if !self.debug_between_laps(&mut pc) {
                break;
            }
            let before = self.system.steps();
            if before >= budget {
                self.stop_laps(LoopStop::Budget(budget));
                break;
            }
            let LapLimit { limit, idle_hold } = self.lap_limit(&ci, before, budget);
            if let Err(fault) = self.lap(pc, limit - before) {
                self.stop_laps(LoopStop::Fault(fault));
                break;
            }
            if let Some(held) = self.posts_held() {
                self.stop_laps(held);
                break;
            }
            // a save asked for in the lap: taken here, between laps, where a resume starts
            if self.system.stopped_by().is_none() {
                if let Some(req) = self.system.snapshot_due.take() {
                    self.take(req);
                }
            }
            if self.system.stopped_by().is_some() {
                break;
            }
            if self.debug_due() {
                // a lap the debugger ended: its pause is at the top of the loop
                pc = Ea(self.machine.read(Register::Pc));
                continue;
            }
            let npc = Ea(self.machine.read(Register::Pc));
            let steps = self.system.steps();
            if steps == before && npc == pc {
                // nothing retired: a console read waiting for the operator spins, up to a cap
                if ci.on && self.system.laps.console_read_pending {
                    self.system.laps.console_idle_spins += 1;
                    if self.system.laps.console_idle_spins > ci.max_spins {
                        self.stop_laps(LoopStop::IdleSpinCap { real: pc.in_real_mode(), spins: self.system.laps.console_idle_spins });
                        break;
                    }
                    self.system.chassis.shared.sleep_between_laps(ci.sleep);
                    self.system.laps.resumes += 1;
                    continue;
                }
                self.stop_laps(LoopStop::NoProgress { real: pc.in_real_mode() });
                break;
            }
            pc = npc;
            self.system.laps.resumes += 1;
            self.system.laps.console_idle_spins = 0;
            self.nap_if_idle(&ci, before, steps, idle_hold);
        }
        // `[debug] on_fatal = "debugger"`: a fatal stop is held for a postmortem first
        self.debug_hold_fatal();
        if pacing == clock::Pacing::DeclaredRate {
            let (ran, wall) = (self.system.steps() - paced_from.steps, paced_from.wall(solstice_machine::sched::host_now()));
            let advanced = paced_from.advanced(self.machine.time_base(), ticks_per_second);
            let (sleeps, slept) = (self.system.laps.paced_sleeps, self.system.laps.paced_slept);
            self.system.say(&format!(
                "-- CLOCK: paced: {ran} instructions in {wall:.1} s of the wall = {:.2} M/s (declared {:.2} M/s); the time base advanced {advanced:.3} s ({:+.3} s against the wall); {sleeps} sleep(s), {slept:.1} s slept",
                ran.0 as f64 / wall.max(1e-9) / 1e6,
                per_second / 1e6,
                advanced - wall
            ));
        }
        self.end_run()
    }

    /// The laps have stopped: a record the service processor took after the last lap's keep is
    /// kept now, before how the IPL ended is read, so the next IPL reloads it.
    fn end_run(&mut self) -> End {
        self.system.keep_store(&mut self.machine, Keep::RunEnd);
        self.ending()
    }

    /// The step the next lap from `steps` may run to under `budget`, and whether an idle streak
    /// holds it short: while a console read is armed and no key is pressed the laps go in
    /// chunks; a streak of idle requests holds them to the throttle's.
    fn lap_limit(&self, ci: &ConsoleIdle, steps: Step, budget: Step) -> LapLimit {
        let mut limit = budget;
        let read_pending = self.system.laps.console_read_pending;
        if ci.on && read_pending && !self.system.chassis.shared.keystroke() {
            limit = limit.min(steps + ci.chunk);
        }
        if self.system.clock.pacing == clock::Pacing::DeclaredRate {
            limit = limit.min(steps + clock::Pacing::LAP);
        }
        if ci.throttle_jumps > 0 && ci.on && self.machine.idle_streak() >= ci.throttle_jumps && !self.system.chassis.shared.keystroke() {
            return LapLimit { limit: limit.min(steps + ci.throttle_chunk), idle_hold: IdleHold::Held };
        }
        LapLimit { limit, idle_hold: IdleHold::Free }
    }

    /// After a lap from `before` to `steps`: sleep only on a lap that was idle -- short, with an
    /// idle request in it, and the bus neither owing an answer nor recently active -- while a
    /// console read waits, or while an idle streak holds the laps (`idle_hold`).
    fn nap_if_idle(&mut self, ci: &ConsoleIdle, before: Step, steps: Step, idle_hold: IdleHold) {
        let mut busy = steps - before >= ci.busy;
        if !busy && ci.idle_request_is_idle {
            busy = !self.machine.lap_idle();
        }
        self.machine.set_lap_idle(false);
        if !busy && ci.bus_window_on {
            busy = self.system.bus.live && self.machine.bus_busy(steps.0, ci.bus_window.0);
        }
        let read_pending = self.system.laps.console_read_pending;
        if ci.on && read_pending && !self.system.chassis.shared.keystroke() && !busy {
            self.system.laps.console_idle_stalls += 1;
            self.machine.nap_between_laps(ci.sleep);
        } else if idle_hold == IdleHold::Held && !self.system.chassis.shared.keystroke() {
            self.system.laps.idle_throttle_sleeps += 1;
            self.machine.nap_between_laps(ci.sleep);
        }
    }

    /// Under the hardware environment, the bus's producer held past 30 s of guest time: the
    /// stop that names it.
    fn posts_held(&mut self) -> Option<LoopStop> {
        if self.system.machine_environment() != MachineEnvironment::Hardware {
            return None;
        }
        let per_second = (self.system.clock.rate * self.system.clock.divisor).max(1);
        let steps = self.system.steps().0;
        let hold = self.machine.producer_hold(steps, 30 * per_second)?;
        Some(LoopStop::PostsHeld { hold, seconds: (steps - hold.since) / per_second })
    }

    /// The run loop stops the IPL between laps, for `why`: the machine stops where it stands.
    fn stop_laps(&mut self, why: LoopStop) {
        let class = why.class();
        self.system.request_stop(&mut self.machine, class, &why.to_string(), false);
        if let LoopStop::Fault(_) = why {
            self.system.laps.stop.trap = self.system.last_trap.clone();
        }
    }

    /// How the IPL ended, once its laps have stopped: an IPL or a power-off the service
    /// processor was asked for, the guest's own power-off, else the run's stop.
    fn ending(&self) -> End {
        match self.machine.service_processor_power_request() {
            Some(asked) if asked.ipl => End::Reipl(asked.message.map_or(Asked::Function03, |typ| Asked::System(IplMessage::of(typ)))),
            Some(_) => End::PowerOff,
            None if self.system.powered_off.is_some() => End::PowerOff,
            None => End::Stopped,
        }
    }

    /// What the end of an IPL and the end of the run share: the observers' end, the IPL's
    /// report, its devices released and each printer's job closed, what `ends` on its last
    /// page.
    fn close_ipl(&mut self, ends: Ends) {
        let (m, u) = (&mut self.machine, &mut self.system);
        u.observers_at_end(m);
        u.report_run_end(m);
        if let Some(obs) = &u.observers {
            for line in obs.coverage_lines(m) {
                u.chassis.session.say(&line);
            }
        }
        u.release_devices(m);
        u.flush_deferred();
        u.close_printers(ends.why());
    }

    /// The IML of the chassis's next IPL, which `asked` asked for: the IPL type and the keylock the
    /// service processor's panel holds, the media the drives hold, a machine built and its
    /// licensed internal code loaded into main store -- no instruction runs.  The IPL borrows the
    /// chassis for as long as the processor has power; a refusal leaves the chassis as it was, in
    /// standby.
    pub fn iml<'r>(chassis: &'r mut Chassis, asked: Asked, stop: Option<Step>) -> Result<Ipl<'r>, Refused> {
        let next = chassis.selection(asked);
        chassis.announce_ipl(&next, asked);
        let media = chassis.media_for(&next)?;
        chassis.feed.notice(None);
        let mut built = Ipl::assemble_on(next, chassis, media, stop)?;
        built.complete()?;
        built.begin();
        built.restart_panel();
        Ok(built)
    }

    /// The front panel a re-IPL inherits: the drives' facts are the new IPL's.
    fn restart_panel(&mut self) {
        let u = &mut self.system;
        // the disk units are this IPL's again: their facts say so
        u.publish_disks();
        u.publish_drives();
        u.flush_deferred();
    }

    /// The IPL ends and the processor's power goes: the IPL's report, its devices released,
    /// each printer's job closed, each display told the system is gone.  The run is no longer
    /// borrowed; what comes back is how the IPL stopped, for the STOP block when the run ends
    /// with it.
    pub fn end(mut self, ends: Ends) -> StopInfo {
        if ends == Ends::Chassis && self.system.keeps_state_at_stop() {
            self.keep_stop_state();
        }
        self.close_ipl(ends);
        let u = &mut self.system;
        u.chassis.ipl_unpowered(ends);
        // after the bus let the DASD images go: the DASD facts say so
        u.publish_disks();
        u.flush_deferred();
        u.chassis.tape_declared = u.bus.tape.declared;
        u.chassis.optical_declared = u.bus.optical.declared;
        u.chassis.optical_block_size = u.bus.optical.block_size;
        u.stop_info()
    }

    /// Register an observer of the run: it arms once the image is placed, before power-on.
    pub fn observe(&mut self, o: Box<dyn Observer>) {
        self.system.observers.get_or_insert_with(Default::default).observe(o);
    }

    /// Register a namer of tasks, for every observer's probe.
    pub fn name_contexts(&mut self, n: Box<dyn ContextNamer>) {
        self.system.observers.get_or_insert_with(Default::default).name_contexts(n);
    }
}

impl System<'_> {
    /// An abnormal stop of the run's last IPL keeps the machine's state in the session: as
    /// `[log] keep_state_at_stop` asks, unless a problem package has it already or the run
    /// ended at its cap.
    fn keeps_state_at_stop(&self) -> bool {
        self.keep_state_at_stop && self.chassis.captured.is_none() && self.stop_class_now() != Class::Cap
    }

    /// How the IPL stopped, for the STOP block when the run ends with it.
    pub(crate) fn stop_info(&self) -> StopInfo {
        StopInfo { stopped_by: self.laps.stop.text.clone(), class: self.stop_class_now(), steps: self.steps(), lines: StopView::stop_lines(self) }
    }

    /// Each printer's job closed, `why` on its last page.  The printers end with the IPL,
    /// their sessions with it; what they printed stays on the panel's count.
    fn close_printers(&mut self, why: &str) {
        stations::close_printers(self, why)
    }

    /// The stop, as the observers see it: `at_stop` unless the run ended at its cap (the trace
    /// line its output starts on is the STOP block's "dump"), then each observer's report,
    /// before the system's own end-of-run report.
    fn observers_at_end(&mut self, m: &mut Machine) {
        let Some(mut obs) = self.observers.take() else { return };
        let class = self.stop_class_now();
        let text = self.laps.stop.text.clone().unwrap_or_default();
        let trap = self.laps.stop.trap.clone();
        let stop = Stop { class: class.name(), text: &text, step: self.steps().0, pc: m.position(), trap: trap.as_ref() };
        if !self.planned_stop(class) {
            let dump = obs.at_stop(m, &self.environment, &stop);
            if !dump.is_empty() {
                self.chassis.session.mark("dump");
            }
            self.perform(m, dump);
        }
        let fx = obs.report(m, &self.environment, &stop);
        self.observers = Some(obs);
        self.perform(m, fx);
    }
}

/// The PowerPC machine behind the control panel, while the processor has power: the IPL's
/// system and its machine, borrowed for one look at the control port.  `halt`: a save asked for
/// ends the lap at the next instruction (in a lap; between laps it is taken at once).
struct Risc<'s, 'r> {
    system: &'s mut System<'r>,
    m: &'s mut Machine,
    halt: bool,
}

impl crate::vm::PanelMachine for Risc<'_, '_> {
    fn chassis(&mut self) -> &mut Chassis {
        self.system.chassis
    }

    fn step(&self) -> Option<Step> {
        Some(self.system.steps())
    }

    fn event(&mut self, kind: &str, text: &str) {
        self.system.event(kind, text);
    }

    /// Delivered through the service processor's function interrupt path.
    fn function(&mut self, f: crate::media::PanelFunction) -> Result<String, PanelRefusal> {
        match self.m.deliver_service_processor_function(f.number()) {
            Ok(()) => Ok(format!("control panel function {f}: physical notification queued")),
            Err(why) => Err(PanelRefusal::Machine(why.to_string())),
        }
    }

    /// The processor is stopped where it stands -- no shutdown -- and the service processor
    /// starts an IPL of the type the panel holds.
    fn start_ipl(&mut self) -> Result<String, PanelRefusal> {
        let (keylock, ipl_type) = self.system.chassis.panel_selections();
        self.m.request_service_processor_power(PowerRequest { ipl: true, message: None });
        self.system.request_stop(self.m, Some(Class::Operator), "the control panel's function 03: the processor stops and the IPL starts", true);
        Ok(format!("control panel function 03, start IPL: type {ipl_type}, keylock {keylock}; no shutdown is performed"))
    }

    /// The processor's power is removed where it stands -- no shutdown.
    fn power_off(&mut self) -> Result<String, PanelRefusal> {
        self.m.request_service_processor_power(PowerRequest { ipl: false, message: None });
        self.system.request_stop(self.m, Some(Class::Operator), "the control panel's power off: the processor's power is removed", true);
        Ok("control panel power off: the processor's power is removed; no shutdown is performed".to_string())
    }

    fn media(&mut self, req: &MediaRequest) -> Result<String, PanelRefusal> {
        Ok(self.system.apply_media(self.m, req)?)
    }

    fn save(&mut self, req: crate::snapshot::Request, answer: crate::control::Answer) {
        self.system.save_asked(self.m, req, answer, self.halt);
    }

    fn report(&mut self, what: crate::control::Report, answer: crate::control::Answer) {
        answer.refused(&format!("report {}: the CISC machine's only (the wait census)", what.name()));
    }

    /// The LAN port's cable to its wire, pulled out or plugged back in: the port finds the
    /// change as it finds the wire's own, at its next look.
    fn link(&mut self, down: bool) -> Result<String, PanelRefusal> {
        let plug = self.system.bus.plug.clone().ok_or_else(|| PanelRefusal::Machine("the LAN port has no wire: there is no cable to pull".to_string()))?;
        let changed = if down { plug.pull("the cable is pulled (the operator)") } else { plug.plug_in() };
        Ok(match (down, changed) {
            (true, true) => "the LAN port's cable is pulled out of its wire: the link is down",
            (true, false) => "the LAN port's cable is out already",
            (false, true) => "the LAN port's cable is plugged back in: the link is up as the wire says",
            (false, false) => "the LAN port's cable is in already",
        }
        .to_string())
    }

    fn stop(&mut self) -> String {
        if self.system.laps.stop.text.is_none() {
            self.system.request_stop(self.m, Some(Class::Operator), crate::control::STOPPED, true);
        } else {
            self.m.request_stop();
        }
        "the machine stops cleanly and writes its STOP block".to_string()
    }
}

/// The system's stop, as the session's STOP block reads it.
pub struct StopInfo {
    pub stopped_by: Option<String>,
    pub class: Class,
    pub steps: Step,
    pub lines: Vec<StopLine>,
}

impl StopInfo {
    /// A stop with no machine behind it: the run ended in standby, or before any IPL.
    pub fn of(class: Class, text: &str) -> StopInfo {
        StopInfo { stopped_by: Some(text.to_string()), class, steps: Step(0), lines: Vec::new() }
    }

    /// The operator's stop by `signal` while no machine runs: a clean one.
    pub fn signalled(signal: crate::sys::StopSignal) -> StopInfo {
        StopInfo::of(Class::Operator, &format!("OPERATOR: {signal} received -- stopped cleanly"))
    }

    /// A client of the control port asked the run to stop.
    pub fn asked() -> StopInfo {
        StopInfo::of(Class::Operator, crate::control::STOPPED)
    }
}

impl StopView for StopInfo {
    fn stopped_by(&self) -> Option<String> {
        self.stopped_by.clone()
    }

    fn stop_class(&self) -> Class {
        self.class
    }

    fn steps(&self) -> Step {
        self.steps
    }

    fn stop_lines(&self) -> Vec<StopLine> {
        self.lines.clone()
    }
}

/// Whose a station's console event is: the operator's at the station, or the console's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConsoleEvent {
    Operator,
    Console,
}

impl ConsoleEvent {
    /// The event's kind, as the logs name it.
    fn kind(self) -> &'static str {
        match self {
            ConsoleEvent::Operator => "OPERATOR",
            ConsoleEvent::Console => "CONSOLE",
        }
    }
}

/// The operator's event for the key `name` (`sysreq`, `attn`), which the controller answered
/// `how`.
fn key_text(name: &str, how: &str) -> String {
    if how.starts_with("signal") {
        "Attn: the controller sends the host a Signal (request to send, SA21-9247-06 2-33).".to_string()
    } else if how.starts_with("sysreq") {
        "Sys Req: the system request line is open on row 24 -- type a message (or nothing) and press Enter.".to_string()
    } else {
        let key = match name {
            "sysreq" => "Sys Req",
            "attn" => "Attn",
            other => other,
        };
        format!("The {key} key did nothing: {}", controller_reason(how))
    }
}

/// The console's event for the terminal's negative response, `sense`, which the controller
/// answered `how`.
fn negative_text(sense: &[u8], how: &str) -> String {
    let upper: String = sense.iter().map(|b| format!("{b:02X}")).collect();
    if how.starts_with("sent") {
        format!("The terminal rejected the system's last write (sense {upper}); the controller sends the system the negative response.")
    } else {
        format!("The terminal rejected the system's last write (sense {upper}), and nothing went to the system: {}", controller_reason(how))
    }
}

/// Why the controller did what its answer `how` says: what follows its " -- ", else the answer.
fn controller_reason(how: &str) -> &str {
    how.split_once(" -- ").map_or(how, |(_, r)| r)
}

/// The trace's line for where the machine's time of day starts, and why there.
fn tod_start_line(tod_base: u64, why: &str) -> String {
    format!("-- TIME OF DAY starts at {tod_base:#018x} = {} UTC ({why})", clock::tod_moment(tod_base as i128).iso(' '))
}

/// The trace's line for the service processor's battery clock at power-on: `None` when the
/// declaration starts no time of day.
fn battery_clock_line(clock: Option<service_processor::Fields>) -> String {
    let clock = clock.map_or_else(|| "not declared (the system's time-of-day read fails)".to_string(), service_processor::clock_text);
    format!("-- SERVICE PROCESSOR: battery clock {clock}")
}

/// The trace's line for the IPL parameter block written at real `at`: the IPL type and the
/// keylock position it carries.
fn ipl_parameters_line(block: &placement::ParameterBlock, at: Real) -> String {
    let keylock = match block.get(&0x15).map(|(_, v)| *v) {
        Some(1) => "secure",
        Some(2) => "manual",
        Some(4) => "normal",
        Some(8) => "auto",
        _ => "?",
    };
    let ipl_type = placement::ipl_type_name(block.get(&0x16).map_or(0, |(_, v)| *v));
    format!("-- IPL: type {ipl_type}, keylock {keylock} (the IPL parameter block at real {at:#x})")
}

/// The I/O declarations' entry for the IOP the topology declares: its CCIN in EBCDIC and its
/// bus attributes.
fn iop_vpd(iop: &crate::topology::Unit) -> IopVpdEntry {
    let ccin = ebcdic::cp037_encode(&iop.ccin.as_str().trim().to_uppercase()).unwrap_or_default();
    let mut word = [0u8; 4];
    for (i, b) in ccin.iter().take(4).enumerate() {
        word[i] = *b;
    }
    IopVpdEntry {
        ccin: u32::from_be_bytes(word),
        line_length: u32::from(iop.line_length),
        bus_priority: u32::from(iop.bus_priority),
        capability: u32::from(iop.capability),
        units: 1,
    }
}

/// The LAN port's end-of-run summary: its counters, exactly; the lines a port with nothing
/// to say there leaves out (IPX, link stations, the line configuration, link changes) only when
/// it has something.
pub(crate) fn lan_port_lines(r: &solstice_machine_ppcas::machine::LanReport) -> Vec<String> {
    let g = |k: &str| r.count(k);
    let mut lines = vec![format!("-- LAN port ({}): {} command(s), {} SAP(s) open at the end", r.wire, g("commands"), g("saps_open"))];
    if g("wire_ended") != 0 {
        lines.push("   ! the wire's reader ended during the run (why: above): no frame arrived from it after".to_string());
    }
    lines.push(format!(
        "   frames in {}  out {}  dropped {}  ignored (another station's) {}  discarded (no SAP open) {}  lost to a full wire \
         queue {}",
        g("frames_in"),
        g("frames_out"),
        g("frames_dropped"),
        g("frames_ignored"),
        g("frames_discarded"),
        g("wire_overflowed")
    ));
    lines.push(format!("   ARP: datagrams dropped unresolved {}, packets not learned from {}", g("arp_unresolved"), g("arp_not_learned")));
    lines.push(format!(
        "   frames received that no SAP or the IP assist took, a line up {} (the port statistics' discards)",
        g("rx_undelivered")
    ));
    if r.wire_arrivals == 0 && r.naps_cut == 0 {
        // a wire that announces nothing (the CISC 2617's is looked at on the bus's schedule)
        lines.push(format!("   looks at the wire {} ({} while frames flowed)", g("looks"), g("looks_active")));
    } else {
        lines.push(format!(
            "   looks at the wire {} ({} while frames flowed); frames the wire announced {}; idle naps cut short (a frame, or \
             operator input) {}",
            g("looks"),
            g("looks_active"),
            r.wire_arrivals,
            r.naps_cut
        ));
    }
    if g("ipx_dropped") != 0 || g("ipx_queues") != 0 {
        lines.push(format!(
            "   IPX is not supported: IPX frames dropped {}, IPX queue hand-overs answered {}",
            g("ipx_dropped"),
            g("ipx_queues")
        ));
    }
    if g("ipx_up") != 0 || g("ipx_out") != 0 || g("ipx_raw_dropped") != 0 {
        // the 2617's: the system runs IPX itself, its frames the SAPs' unit data
        lines.push(format!(
            "   IPX as unit data: frames up {}, out {}; raw 802.3 IPX frames dropped (no connection on the type user) {}",
            g("ipx_up"),
            g("ipx_out"),
            g("ipx_raw_dropped")
        ));
    }
    if g("stations") != 0 || g("stations_held_commands") != 0 || g("stations_xid_asked") != 0 || g("stations_unsolicited") != 0 {
        lines.push(format!(
            "   link stations {} open at the end, {} command(s) waiting on a remote; XIDs the system was asked to answer {}; \
             frames for no station {}",
            g("stations"),
            g("stations_held_commands"),
            g("stations_xid_asked"),
            g("stations_unsolicited")
        ));
    }
    if r.has("link_speed_mbps") {
        lines.push(format!(
            "   line configuration: GetConfig asked {}, answered {}, {} failed{}; adapter address {}; link reported {} duplex at \
             {} Mbps ({})",
            g("get_config_sent"),
            g("get_config_answered"),
            g("get_config_failed"),
            if g("get_config_failed") != 0 { " !" } else { "" },
            if g("address_configured") != 0 { "the line's ADPTADR" } else { "the burned-in one" },
            if g("link_full_duplex") != 0 { "full" } else { "half" },
            g("link_speed_mbps"),
            if g("link_mode_named") != 0 { "as the line names it" } else { "the default: the line names none" }
        ));
    }
    if g("link_downs") != 0 || g("link_down") != 0 || g("adapter_failures") != 0 {
        lines.push(format!(
            "   {}link: down {} time(s), up again {}{}; adapter failures {}; frames lost without carrier or adapter {}; frames \
             discarded by a failed adapter {}; commands refused while failed {}",
            if g("link_down") != 0 { "! " } else { "" },
            g("link_downs"),
            g("link_ups"),
            if g("link_down") != 0 { " (DOWN at the end)" } else { "" },
            g("adapter_failures"),
            g("frames_lost_no_carrier"),
            g("frames_discarded_failed"),
            g("refused_while_failed")
        ));
    }
    lines
}

/// The bus report's exact counts: the IOP's counters, the longest doorbell -> op-end gap, the
/// records the system did not simply take, the records written into more than one page and the
/// writes answered with a negative response (`(by the display, by a client)`).
fn bus_count_lines(c: &solstice_bus::bus::Counters, multi_page: u64, rejections: (u64, u64)) -> Vec<String> {
    let (refused, refused_dropped, restarts, error_answers) = c.exceptions();
    let (by_display, by_client) = rejections;
    vec![
        format!(
            "   doorbells {}  answered {}  posted {}  declined {}  suopc {}  inbound {}  taken {}",
            c.doorbells, c.answered, c.posted, c.declined, c.suopc, c.inbound, c.taken
        ),
        format!("   longest doorbell -> op-end gap {} instruction(s)", c.max_answer_gap),
        format!(
            "   refused for a full queue {refused} (sent again)  refused for a fault {refused_dropped} (dropped)  RestartQs {restarts}  \
             error completions {error_answers}"
        ),
        format!("   records written into more than one page {multi_page}"),
        format!(
            "   writes answered with a negative response {} (rejected by the display {}, by a client {})",
            by_display + by_client,
            by_display,
            by_client
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{IplType, Keylock};
    use solstice_machine_ppcas::machine::{BusEvent, LanReport};

    // -- the run loop's own stops ----------------------------------------------------------

    #[test]
    fn the_run_loops_own_stops_say_why_and_a_lap_fault_is_the_emulators() {
        let unserviced = |ea| LoopStop::Fault(LapFault::Unserviced { kind: "slb".into(), pc: Ea(0x100), ea });
        assert_eq!(LoopStop::Budget(Step(7)).to_string(), "step budget (7) exhausted");
        assert_eq!(LoopStop::NoProgress { real: Real(0x1234) }.to_string(), "no progress at 0x1234");
        assert_eq!(
            LoopStop::IdleSpinCap { real: Real(0x10), spins: 600_001 }.to_string(),
            "console idle spin cap at 0x10 (no wake in 600001 consecutive 0-step resumes)"
        );
        assert_eq!(unserviced(Some(Ea(0x200))).to_string(), "solstice: unserviced slb at pc 0x100 ea 0x200");
        assert_eq!(unserviced(None).to_string(), "solstice: unserviced slb at pc 0x100");
        assert_eq!(LoopStop::Fault(LapFault::Machine(MachineError::new("no storage at 0x0"))).to_string(), "no storage at 0x0");
        assert_eq!((unserviced(None).class(), LoopStop::NoProgress { real: Real(0) }.class()), (Some(Class::Emulator), None));
    }

    /// The IPL messages are the service processor's IPL requests, by type and by name.
    #[test]
    fn the_ipl_messages_are_the_service_processors_ipl_requests() {
        assert_eq!(IplMessage::ALL.map(IplMessage::typ), solstice_sp::CE_IPL_REQUESTS);
        for m in IplMessage::ALL {
            assert_eq!(IplMessage::of(m.typ()), m);
            assert_eq!(Machine::ce_message_name(m.typ()), Some(m.to_string()));
        }
        assert_eq!(
            Asked::System(IplMessage::Directed).to_string(),
            "the system's request to the service processor (directed programmed IPL, message 0x14e)"
        );
    }


    // -- the bus report's exact counts ----------------------------------------------------

    #[test]
    fn the_bus_report_prints_refusals_restarts_error_completions_and_rejections_exactly() {
        let c = solstice_bus::bus::Counters {
            doorbells: 10,
            answered: 9,
            posted: 8,
            declined: 0,
            suopc: 1,
            inbound: 7,
            taken: 6,
            max_answer_gap: 4321,
            refused: 1027,
            refused_dropped: 3,
            restarts: 1025,
            error_answers: 5,
            ..Default::default()
        };
        assert_eq!(
            bus_count_lines(&c, 1029, (3, 2)),
            [
                "   doorbells 10  answered 9  posted 8  declined 0  suopc 1  inbound 7  taken 6",
                "   longest doorbell -> op-end gap 4321 instruction(s)",
                "   refused for a full queue 1027 (sent again)  refused for a fault 3 (dropped)  RestartQs 1025  error completions 5",
                "   records written into more than one page 1029",
                "   writes answered with a negative response 5 (rejected by the display 3, by a client 2)",
            ]
        );
    }

    #[test]
    fn no_bus_prints_zeros() {
        // what `bus_report` passes for a machine with no bus and no workstation controller
        let m = Machine::new(1 << 20);
        let lines = bus_count_lines(&m.bus_counters().unwrap_or_default(), m.bus_multi_page().unwrap_or(0), m.console_rejections().unwrap_or((0, 0)));
        assert_eq!(lines[2], "   refused for a full queue 0 (sent again)  refused for a fault 0 (dropped)  RestartQs 0  error completions 0");
        assert_eq!(lines[3], "   records written into more than one page 0");
        assert_eq!(lines[4], "   writes answered with a negative response 0 (rejected by the display 0, by a client 0)");
    }

    // -- the LAN port's summary -----------------------------------------------------------

    const REPORT: [(&str, u64); 13] = [
        ("commands", 41),
        ("saps_open", 5),
        ("frames_in", 120),
        ("frames_out", 98),
        ("frames_dropped", 3),
        ("frames_ignored", 17),
        ("frames_discarded", 2),
        ("wire_overflowed", 0),
        ("arp_unresolved", 1),
        ("arp_not_learned", 4),
        ("looks", 900),
        ("looks_active", 300),
        ("rx_undelivered", 6),
    ];

    fn lan(wire: &str, more: &[(&'static str, u64)]) -> Vec<String> {
        let counters = REPORT.iter().chain(more).map(|(k, v)| (*k, *v)).collect();
        lan_port_lines(&LanReport { counters, wire: wire.to_string(), wire_arrivals: 110, naps_cut: 55 })
    }

    #[test]
    fn an_attached_port_prints_its_counters() {
        assert_eq!(
            lan("tap sol0", &[]),
            [
                "-- LAN port (tap sol0): 41 command(s), 5 SAP(s) open at the end",
                "   frames in 120  out 98  dropped 3  ignored (another station's) 17  discarded (no SAP open) 2  lost to a full wire queue 0",
                "   ARP: datagrams dropped unresolved 1, packets not learned from 4",
                "   frames received that no SAP or the IP assist took, a line up 6 (the port statistics' discards)",
                "   looks at the wire 900 (300 while frames flowed); frames the wire announced 110; idle naps cut short (a frame, or operator input) 55",
            ]
        );
    }

    #[test]
    fn a_wire_whose_reader_ended_says_so() {
        let lines = lan("tap sol0; its reader ended: end of file", &[("wire_ended", 1)]);
        assert_eq!(lines[0], "-- LAN port (tap sol0; its reader ended: end of file): 41 command(s), 5 SAP(s) open at the end");
        assert_eq!(lines[1], "   ! the wire's reader ended during the run (why: above): no frame arrived from it after");
        assert!(!lan("tap sol0", &[]).join("\n").contains("reader ended"));
    }

    #[test]
    fn a_link_that_went_down_is_summarised_and_one_that_did_not_is_not() {
        let lines = lan(
            "tap sol0",
            &[
                ("link_downs", 2),
                ("link_ups", 1),
                ("link_down", 1),
                ("adapter_failures", 1),
                ("frames_lost_no_carrier", 5),
                ("frames_discarded_failed", 3),
                ("refused_while_failed", 4),
            ],
        );
        assert!(lines.contains(
            &"   ! link: down 2 time(s), up again 1 (DOWN at the end); adapter failures 1; frames lost without carrier or adapter 5; \
              frames discarded by a failed adapter 3; commands refused while failed 4"
                .to_string()
        ));
        assert!(!lan("tap sol0", &[]).join("\n").contains("link:"));
    }

    #[test]
    fn link_stations_and_ipx_are_reported_only_when_there_were_any() {
        let lines = lan("tap sol0", &[("stations", 1), ("stations_held_commands", 2), ("stations_xid_asked", 3), ("stations_unsolicited", 4)]);
        assert!(lines.contains(
            &"   link stations 1 open at the end, 2 command(s) waiting on a remote; XIDs the system was asked to answer 3; frames \
              for no station 4"
                .to_string()
        ));
        assert!(!lan("tap sol0", &[]).join("\n").contains("link stations"));
        let lines = lan("tap sol0", &[("ipx_dropped", 7), ("ipx_queues", 0)]);
        assert!(lines.contains(&"   IPX is not supported: IPX frames dropped 7, IPX queue hand-overs answered 0".to_string()));
        assert!(!lines.join("\n").contains("IPX as unit data"));
        assert!(!lan("tap sol0", &[]).join("\n").contains("IPX"));
        // the 2617's IPX, carried as unit data
        let lines = lan("tap sol3", &[("ipx_up", 12), ("ipx_out", 30), ("ipx_raw_dropped", 1)]);
        assert!(lines.contains(&"   IPX as unit data: frames up 12, out 30; raw 802.3 IPX frames dropped (no connection on the type user) 1".to_string()));
        assert!(!lines.join("\n").contains("not supported"));
    }

    #[test]
    fn the_line_configuration_and_the_link_reported_are_printed() {
        let lines = lan(
            "tap sol0",
            &[
                ("get_config_sent", 3),
                ("get_config_answered", 3),
                ("get_config_failed", 0),
                ("address_configured", 1),
                ("link_full_duplex", 0),
                ("link_speed_mbps", 10),
                ("link_mode_named", 1),
            ],
        );
        assert!(lines.contains(
            &"   line configuration: GetConfig asked 3, answered 3, 0 failed; adapter address the line's ADPTADR; link reported half \
              duplex at 10 Mbps (as the line names it)"
                .to_string()
        ));
        let lines = lan(
            "tap sol0",
            &[
                ("get_config_sent", 2),
                ("get_config_answered", 1),
                ("get_config_failed", 1),
                ("address_configured", 0),
                ("link_full_duplex", 1),
                ("link_speed_mbps", 10),
                ("link_mode_named", 0),
            ],
        );
        assert!(lines.iter().any(|l| l.contains(
            "GetConfig asked 2, answered 1, 1 failed !; adapter address the burned-in one; link reported full duplex at 10 Mbps \
             (the default: the line names none)"
        )));
        assert!(!lan("tap sol0", &[]).join("\n").contains("line configuration"));
    }

    #[test]
    fn a_machine_reports_no_port_before_one_is_attached() {
        let m = Machine::new(1 << 20);
        assert!(m.lan_port_report().is_none() && m.lan_frames().is_none());
    }

    // -- twinax station routing: each station's traffic goes to its own LU ----------------------

    /// The machine's side of the station calls, answered here: what each call was, by LU.  The
    /// display at LU 7 (station 1.0) has its system-available indicator on; the console's is off.
    #[derive(Default)]
    struct Recorder {
        calls: std::cell::RefCell<Vec<(Lu, String)>>,
        /// Every display's screen image, in place of `IMG<lu>`.
        image: Option<Option<Vec<u8>>>,
    }

    impl Recorder {
        fn note(&self, lu: Lu, what: String) {
            self.calls.borrow_mut().push((lu, what));
        }
    }

    impl StationCalls for Recorder {
        fn console_input(&mut self, port: StationPort, rec: &[u8], lu: Lu) -> String {
            self.note(lu, format!("input port {port} {}", link::hex(rec)));
            "accepted".into()
        }
        fn console_key(&mut self, port: StationPort, key: &str, lu: Lu) -> String {
            self.note(lu, format!("key port {port} {key}"));
            "sent".into()
        }
        fn console_negative(&mut self, port: StationPort, sense: &[u8], write: Option<u64>, lu: Lu) -> String {
            self.note(lu, format!("negative port {port} {} write {write:?}", link::hex(sense)));
            "sent -- the negative response".into()
        }
        fn console_screen(&self, port: StationPort, lu: Lu) -> Option<solstice_devices::Rendered> {
            self.note(lu, format!("screen port {port}"));
            None
        }
        fn console_image(&self, port: StationPort, lu: Lu) -> Option<Vec<u8>> {
            self.note(lu, format!("image port {port}"));
            self.image.clone().unwrap_or_else(|| Some(format!("IMG{lu}").into_bytes()))
        }
        fn console_system_available(&self, _port: StationPort, lu: Lu) -> Option<bool> {
            Some(lu == Lu::from(7))
        }
    }

    /// Where the bus-driven service-processor tests place their pieces in real storage: the
    /// code, the TCE table (named to the bus by its address register, the smallest size: 0x10
    /// pages) and the record's page, with the I/O address the table maps to it.
    const SP_CODE: u64 = 0x1000;
    const TCE_TABLE: u64 = 0x8000;
    const RECORD_REAL: u64 = 0x3_0000;
    const RECORD_IO: u64 = 0x2_1000;

    /// A machine whose service processor is units 0 and 1 of its bus, as the hardware
    /// environment wires it: 64-bit real mode, direct-store accesses serviced, and a TCE table
    /// whose one valid entry maps [`RECORD_IO`] to [`RECORD_REAL`] (each exchange names it to the
    /// bus first, [`vpd_write_over_the_bus`]).
    fn sp_on_the_bus() -> Machine {
        const SIXTY_FOUR_BIT: u64 = 1 << 63;
        let mut m = Machine::new(1 << 20);
        m.configure_stops(true);
        m.write(Register::Msr, m.read(Register::Msr) | SIXTY_FOUR_BIT);
        // the entry: the real page number << 4 with the valid bit (bit 3 of byte 6)
        let tce = ((RECORD_REAL >> 12) << 4 | 0x8) << 8;
        m.write_real(TCE_TABLE + (RECORD_IO >> 12) * 8, &tce.to_be_bytes(), None).unwrap();
        m.attach_bus(1, solstice_bus::BusUnit::new(1).unwrap(), "6756").unwrap();
        m.declare_direct_store(true, false, Vec::new(), 64);
        m.declare_service_processor(None);
        m.declare_service_processor_on_bus();
        m
    }

    /// The system writes the VPD record `record` of type `typ` over the bus, as the hardware
    /// environment's code does, each doubleword a direct-store `std` the processor hands the
    /// bus: the TCE table's address register (as the bus set-up writes it), the record moved to
    /// the service processor by a DMA (five doublewords on the short
    /// doorbell; the record read through the TCE window), then the CE message that names it
    /// (class 0xce to unit 1 on the doorbell, `+0` its type).
    fn vpd_write_over_the_bus(m: &mut Machine, u: &mut System<'_>, typ: u32, record: &[u8]) {
        use solstice_bus::wire::{reg, VioAddress};
        let std = |rs: u32, ra: u32, ds: u32| 62 << 26 | rs << 21 | ra << 16 | ds;
        m.write_real(RECORD_REAL, record, None).unwrap();
        let dma = [0x0300_0000_0000_0000 | record.len() as u64, RECORD_IO, 0, 0, 0];
        let ce = [0x0670_0000_0000_0000 | u64::from(typ), 0];
        // r3..r7 the DMA's doublewords, r8 and r9 the CE message's; r10 and r11 the doorbells
        for (r, value) in (3u8..).zip(dma.iter().chain(&ce)) {
            m.write(Register::Gpr(r), *value);
        }
        m.write(Register::Gpr(10), VioAddress::compose(1, reg::DOORBELL_SHORT));
        m.write(Register::Gpr(11), VioAddress::compose(1, reg::DOORBELL));
        m.write(Register::Gpr(12), VioAddress::compose(1, solstice_bus::access::TceAddress::REGISTER));
        m.write(Register::Gpr(14), TCE_TABLE);
        let code = [std(14, 12, 0), std(3, 10, 0), std(4, 10, 8), std(5, 10, 16), std(6, 10, 24), std(7, 10, 32), std(8, 11, 0), std(9, 11, 8)];
        let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_real(SP_CODE, &bytes, None).unwrap();
        // the run hands back after a store that left the bus's events: it goes on from there
        let end = SP_CODE + bytes.len() as u64;
        let mut pc = SP_CODE;
        for _ in 0..code.len() {
            if pc == end {
                break;
            }
            m.run(pc, (end - pc) / 4, u).unwrap();
            pc = m.read(Register::Pc);
        }
        assert_eq!(pc, end, "every store of the exchange was taken");
    }

    fn trace_of(u: &System<'_>) -> String {
        std::fs::read_to_string(u.chassis.session.dir.join("trace.log")).unwrap()
    }

    /// A record the service processor takes over the bus (a VPD write: the record moved by a
    /// DMA through the TCE window, then the CE message that names it) is kept in the store at
    /// the lap's end, named in the keep's line; the next power-on hands it back, and a lap that
    /// writes nothing does not write the store again.
    #[test]
    fn a_record_taken_over_the_bus_is_kept_at_the_laps_end_and_reloads() {
        use solstice_sp::CE_VPD_WRITE_SYSTEM;
        let (mut built, dir) = two_stations("sp-store-bus");
        built.machine = sp_on_the_bus();
        let (m, u) = (&mut built.machine, &mut built.system);
        let store = u.chassis.nv.nv_path().unwrap();
        let _ = std::fs::remove_file(&store);

        // a lap with no write keeps nothing
        u.after_lap(m);
        assert_eq!((u.chassis.nv.writes, u.chassis.nv.keeps, store.exists()), (0, 0, false), "a lap with no write keeps nothing");

        // the system record over the bus: the device takes it (the generation rises), and the
        // lap's end keeps the store
        let mut record = vec![0u8; 0x100];
        record[..8].copy_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
        vpd_write_over_the_bus(m, u, CE_VPD_WRITE_SYSTEM, &record);
        assert_eq!(m.service_processor_nv_generation(), 1, "the device took the record off the bus");
        assert_eq!(m.service_processor_nv().into_iter().find(|(t, _)| *t == CE_VPD_WRITE_SYSTEM).map(|(_, r)| r), Some(record.clone()));
        u.after_lap(m);
        assert_eq!((u.chassis.nv.writes, u.chassis.nv.keeps), (1, 1), "the record the device took is kept once");
        assert_eq!(chassis::read_nv(&store).unwrap().get(&CE_VPD_WRITE_SYSTEM), Some(&record), "the store on disk holds the record");
        assert_eq!(trace_of(u).matches("-- SERVICE PROCESSOR: kept the system record in ").count(), 1, "the keep names the record");

        // the same generation again (a quiet lap): the store is not written again
        u.after_lap(m);
        assert_eq!((u.chassis.nv.writes, u.chassis.nv.keeps), (1, 1), "a quiet lap keeps nothing more");

        // what the next power-on reads back from the store: the record, whole
        assert_eq!(u.chassis.nv.load_nv().unwrap().unwrap().records.get(&CE_VPD_WRITE_SYSTEM), Some(&record));
        drop(built);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A keep that cannot reach the disk is reported once and not tried again on the laps that
    /// follow while no record is written; the next record is tried again, and the run's end
    /// tries once more, which keeps every record once the disk takes it.
    #[test]
    fn a_failed_keep_is_not_tried_again_on_a_quiet_lap() {
        use solstice_sp::{CE_VPD_WRITE_PANEL, CE_VPD_WRITE_SYSTEM};
        let (mut built, dir) = two_stations("sp-store-fails");
        built.machine = sp_on_the_bus();
        let (m, u) = (&mut built.machine, &mut built.system);
        let store = u.chassis.nv.nv_path().unwrap();
        // a directory where the store's file goes: every write of it fails
        let _ = std::fs::remove_file(&store);
        std::fs::create_dir_all(&store).unwrap();

        let system = vec![0x5a; 0x100];
        vpd_write_over_the_bus(m, u, CE_VPD_WRITE_SYSTEM, &system);
        u.after_lap(m);
        assert_eq!((u.chassis.nv.failed, u.chassis.nv.keeps), (1, 0), "the keep failed");
        assert_eq!(trace_of(u).matches("-- SERVICE PROCESSOR: the store could not be kept").count(), 1);
        for _ in 0..3 {
            u.after_lap(m);
        }
        assert_eq!(u.chassis.nv.failed, 1, "a quiet lap does not try the failed keep again");

        // another record moves the generation: tried again, and failed again, reported once
        let panel = vec![0xa5; 0x100];
        vpd_write_over_the_bus(m, u, CE_VPD_WRITE_PANEL, &panel);
        u.after_lap(m);
        u.after_lap(m);
        assert_eq!((u.chassis.nv.failed, u.chassis.nv.keeps), (2, 0), "one try for the new record");
        assert_eq!(trace_of(u).matches("-- SERVICE PROCESSOR: the store could not be kept").count(), 1, "reported once");

        // the disk takes it again; a lap does not retry, the run's end does
        std::fs::remove_dir(&store).unwrap();
        u.after_lap(m);
        assert_eq!((u.chassis.nv.failed, store.exists()), (2, false));
        assert!(matches!(built.end_run(), End::Stopped));
        let nv = &built.system.chassis.nv;
        assert_eq!((nv.failed, nv.keeps, nv.writes, nv.failed_generation), (2, 1, 2, None));
        let kept = chassis::read_nv(&store).unwrap();
        assert_eq!((kept.get(&CE_VPD_WRITE_SYSTEM), kept.get(&CE_VPD_WRITE_PANEL)), (Some(&system), Some(&panel)));
        assert_eq!(trace_of(&built.system).matches("-- SERVICE PROCESSOR: kept the system, panel records in ").count(), 1);
        drop(built);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A record the service processor takes after the last lap's keep (the system record
    /// written just before the message the run stops on) is kept as the run ends, so the next
    /// IPL reloads it.
    #[test]
    fn a_record_taken_after_the_last_laps_keep_is_kept_as_the_run_ends() {
        use solstice_sp::CE_VPD_WRITE_SYSTEM;
        let (mut built, dir) = two_stations("sp-store-run-end");
        built.machine = sp_on_the_bus();
        let (m, u) = (&mut built.machine, &mut built.system);
        let store = u.chassis.nv.nv_path().unwrap();
        let _ = std::fs::remove_file(&store);
        u.after_lap(m);
        let record = vec![0x3c; 0x100];
        vpd_write_over_the_bus(m, u, CE_VPD_WRITE_SYSTEM, &record);
        assert!(!store.exists(), "no lap has ended since the record was taken");
        assert!(matches!(built.end_run(), End::Stopped));
        assert_eq!((built.system.chassis.nv.writes, built.system.chassis.nv.keeps), (1, 1));
        assert_eq!(built.system.chassis.nv.load_nv().unwrap().unwrap().records.get(&CE_VPD_WRITE_SYSTEM), Some(&record));
        // nothing more to keep: the run's end of a later run writes nothing
        assert!(matches!(built.end_run(), End::Stopped));
        assert_eq!(built.system.chassis.nv.keeps, 1);
        drop(built);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The battery clock tracks the host's wall clock: what the system sets it to is an offset
    /// from the wall, the run keeps it, and the next IPL's service processor starts from it.
    /// A pinned time of day is the user's override: the offset is the IPL's own.
    #[test]
    fn the_battery_clock_the_system_set_stands_across_ipls_unless_the_time_of_day_is_pinned() {
        // 2031-07-04 05:06:07, as a time-of-day write carries it
        let (w4, w8) = (0x2031_0706u32, 0x0500_0407u32);
        for pinned in [false, true] {
            let (mut built, dir) = two_stations(if pinned { "battery-pinned" } else { "battery-wall" });
            if pinned {
                // the pin, declared after the build: the battery clock is built again from it, as
                // the assembly would have built it
                built.system.chassis.config.clock.tod_start = config::TodStart::Pinned("2026-09-16T00:00:00".into());
                let (tod_base, units) = (built.system.clock.tod_base, built.system.clock.units_per_tick());
                built.system.battery = Battery::new(service_processor::ServiceProcessor::new(true, ""), false, tod_base, units).shared();
                built.machine.declare_battery_clock(service_processor::handle(&built.system.battery));
            }
            built.machine.declare_service_processor(None);
            let (m, u) = (&mut built.machine, &mut built.system);
            assert!(u.battery().sp.ticks && u.clock.tod_base != 0);
            u.clock_before(m, service_processor::CE_TOD_WRITE, w4, w8);
            assert_eq!(u.battery().sp.clock_writes, 1);
            let set = m.service_processor_clock().unwrap();
            assert_eq!((set.year, set.month, set.day, set.hour, set.minute), (2031, 7, 4, 5, 6));
            let offset = u.battery().sp.tod_offset;
            assert_ne!(offset, 0);
            assert_eq!(u.chassis.battery_offset, if pinned { 0 } else { offset });
            let store = u.chassis.nv.nv_path().unwrap();
            assert_eq!(chassis::read_battery(&store).unwrap(), if pinned { None } else { Some(offset) }, "the store keeps what the system set, on the wall");
            // the next IPL of the run
            let ipl = built.system.ipl.clone();
            let media = Media::default();
            // (the run is the test's for good: `two_stations` leaked it)
            let Ipl { machine, system } = built;
            drop(machine);
            let chassis: &'static mut Chassis = system.chassis;
            let next = Ipl::assemble_on(ipl, chassis, media, None).unwrap();
            assert_eq!(next.system.battery().sp.tod_offset, if pinned { 0 } else { offset });
            drop(next);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_stop_after_reipl_dumps_the_current_ipl() {
        let (mut first, dir) = two_stations("reipl-stop-dump");
        first.system.request_stop(&mut first.machine, Some(Class::Operator), "OPERATOR: first IPL", false);
        first.system.observers_at_end(&mut first.machine);
        let boot = first.system.ipl.clone();
        let Ipl { machine, system } = first;
        drop(machine);
        let mut next = Ipl::assemble_on(boot, system.chassis, Media::default(), None).unwrap();
        next.machine.write(Register::Gpr(3), 0x55);
        next.system.request_stop(&mut next.machine, Some(Class::Operator), "OPERATOR: second IPL", false);
        next.system.observers_at_end(&mut next.machine);
        let trace = std::fs::read_to_string(next.system.chassis.session.dir.join("trace.log")).unwrap();
        assert_eq!(trace.matches("== STATE DUMP").count(), 2);
        let block = next.system.chassis.session.stop_block(Some(&next.system));
        let dump = block.iter().find(|l| l.starts_with("   dump ")).unwrap();
        let line: usize = dump.split("trace.log:").nth(1).unwrap().split_whitespace().next().unwrap().parse().unwrap();
        assert!(trace.lines().nth(line - 1).unwrap().contains("OPERATOR: second IPL"));
        assert!(trace.lines().skip(line - 1).take(10).any(|line| line.contains("r3 =0000000000000055")));
        drop(next);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_delivered_program_interrupt_stays_in_the_trace_after_a_later_stop() {
        // PowerPC AS Program vector and MSR[PR], constructed without an image.
        const PROGRAM_VECTOR: u64 = 0x700;
        const PROBLEM_STATE: u64 = 1 << 14;
        let (mut built, dir) = two_stations("program-interrupt-trace");
        let mut machine = Machine::new(1 << 20);
        machine.configure_stops(true);
        let handler = [0x7c9a_02a6u32, 0x3884_0004, 0x7c9a_03a6, 0x4c00_0024];
        let bytes: Vec<u8> = handler.iter().flat_map(|w| w.to_be_bytes()).collect();
        machine.write_real(PROGRAM_VECTOR, &bytes, None).unwrap();
        for (at, word, problem) in [(0x1000, 0u32, false), (0x2000, 0x7c00_00a6, true)] {
            let program = [word, 0x6000_0000, 0x0013_0200];
            let bytes: Vec<u8> = program.iter().flat_map(|w| w.to_be_bytes()).collect();
            machine.write_real(at, &bytes, None).unwrap();
            if problem {
                machine.write(Register::Msr, machine.read(Register::Msr) | PROBLEM_STATE);
            }
            let exit = machine.run(at, 6, &mut built.system).unwrap();
            assert_eq!(exit.reason, "done");
            assert!(exit.trap.is_none());
            // The delivery is already on disk before any later diagnostic stop.
            let trace = std::fs::read_to_string(built.system.chassis.session.dir.join("trace.log")).unwrap();
            let cause = if problem { "privileged" } else { "illegal" };
            assert!(trace.contains(&format!("PROGRAM INTERRUPT: {cause} at pc {at:#018x}, word {word:08x}")));
        }
        let exit = machine.run(0x2008, 1, &mut built.system).unwrap();
        assert_eq!(exit.trap.unwrap().kind, "unimplemented");
        built.system.request_stop(&mut machine, Some(Class::Emulator), "later diagnostic stop", false);
        built.system.observers_at_end(&mut machine);
        let trace = std::fs::read_to_string(built.system.chassis.session.dir.join("trace.log")).unwrap();
        assert!(trace.contains("PROGRAM INTERRUPT: illegal at pc 0x0000000000001000, word 00000000 (step 1)"));
        assert!(trace.contains("PROGRAM INTERRUPT: privileged at pc 0x0000000000002000, word 7c0000a6 (step 7)"));
        assert_eq!(trace.matches("PROGRAM INTERRUPT:").count(), 2);
        assert!(trace.contains("later diagnostic stop"));
        drop(built);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A system with the console (0.0, LU 0) and a second display (1.0, LU 7), assembled
    /// without an image; its events are the session's events.jsonl.
    fn two_stations(name: &str) -> (Ipl<'static>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("solstice-stations-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shown = dir.display().to_string();
        let req = crate::assets::InitRequest { edits: crate::assets::Edits { stations: ["0.0=3477-FC:2468", "1.0=3477-FC:2469"].map(crate::assets::Given::station).to_vec(), ..Default::default() }, ..Default::default() };
        crate::assets::init(&shown, &req).unwrap();
        let config = crate::assets::load_chassis(&shown).unwrap();
        let session = crate::session::open_session(&dir, crate::session::TerminalMode::Trace, true, false, Box::new(std::io::sink())).unwrap();
        let ipl = IplSelection { ipl_type: IplType::A, keylock: Keylock::Manual, machine: dir.clone(), ..IplSelection::default() };
        let media = Media::default();
        let built = Ipl::assemble(config, ipl, session, media, None, "test").unwrap();
        assert_eq!(built.system.chassis.consoles.keys().copied().collect::<Vec<Lu>>(), [Lu::CONSOLE, Lu::from(7)]);
        (built, dir)
    }

    #[test]
    fn an_ipl_type_c_places_the_b_copy_and_hands_the_system_type_2() {
        assert_eq!(IplType::ALL.map(IplType::code), [0, 1, 2, 3]);
        assert_eq!(IplType::ALL.map(IplType::side), ["a", "b", "b", ""]);
        assert_eq!(["a", "B", " c ", "D"].map(|t| t.parse::<IplType>()), IplType::ALL.map(Ok));
        assert_eq!(("E".parse::<IplType>(), "auto".parse::<Keylock>(), "N".parse::<Keylock>()), (Err(()), Err(()), Ok(Keylock::Normal)));
        assert_eq!((Keylock::from_code(2), Keylock::from_code(4), Keylock::from_code(8), Keylock::from_code(1)), (Some(Keylock::Manual), Some(Keylock::Normal), None, None));
        let dir = std::env::temp_dir().join(format!("solstice-ipl-c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shown = dir.display().to_string();
        let req = crate::assets::InitRequest { edits: crate::assets::Edits { stations: vec![crate::assets::Given::station("0.0=3477-FC:2470")], ..Default::default() }, ..Default::default() };
        crate::assets::init(&shown, &req).unwrap();
        let config = crate::assets::load_chassis(&shown).unwrap();
        let session = crate::session::open_session(&dir, crate::session::TerminalMode::Trace, true, false, Box::new(std::io::sink())).unwrap();
        let ipl = IplSelection { ipl_type: IplType::C, keylock: Keylock::Normal, machine: dir.clone(), ..IplSelection::default() };
        let media = Media::default();
        let built = Ipl::assemble(config, ipl, session, media, None, "test").unwrap();
        assert_eq!(built.system.ipl.ipl_type.side(), "b");
        let block = built.system.environment.placement.ipl_parameters().unwrap();
        assert_eq!(block.get(&0x16), Some(&(1, 2)), "the type byte of the IPL parameter block");
        assert_eq!(placement::ipl_type_name(2), "C");
        drop(built);
        crate::remove_test_dir(&dir);
    }

    fn events(dir: &std::path::Path) -> Vec<String> {
        let text = std::fs::read_to_string(crate::session::current(dir).unwrap().join("events.jsonl")).unwrap();
        text.lines().filter_map(|l| solstice_formats::json::parse(l).ok()).map(|v| {
            let field = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
            format!("{} {}", field("kind"), field("text"))
        }).collect()
    }

    fn aid(rec: &[u8]) -> console::Record {
        console::Record { kind: console::Kind::Aid, step: 1, rec: rec.to_vec(), framelen: 0x100, sense: Vec::new(), write: 0 }
    }

    fn rejected(lu: u8) -> BusEvent {
        BusEvent {
            kind: "console_rejected".into(),
            step: 40,
            port: 1,
            lu,
            sense: 0x1005_0121,
            text: "Write Structured Field class D9 type 32 (Read Text Screen): the station implements no text structured field".into(),
            ..BusEvent::default()
        }
    }

    #[test]
    fn each_stations_keystrokes_go_to_its_own_device_and_leave_the_consoles_read_alone() {
        let (mut built, dir) = two_stations("keys");
        let s = &mut built.system;
        let mut m = Recorder::default();
        s.chassis.consoles[&Lu::from(7)].queue(aid(b"\x06\x35\xf1"));
        s.laps.console_read_pending = true;
        s.forward_input(&mut m);
        assert_eq!(*m.calls.borrow(), [(Lu::from(7), "input port 1 06 35 f1".to_string())]);
        assert!(s.laps.console_read_pending, "a station's keystroke leaves the console's read alone");
        s.chassis.consoles[&Lu::CONSOLE].queue(aid(b"\x01\x01\xf3"));
        s.forward_input(&mut m);
        assert_eq!(m.calls.borrow()[1], (Lu::CONSOLE, "input port 1 01 01 f3".to_string()));
        assert!(!s.laps.console_read_pending, "the console's own keystroke answers its read");
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn a_stations_rejection_goes_to_its_own_device_and_says_which_station() {
        let (mut built, dir) = two_stations("negative");
        let s = &mut built.system;
        let mut m = Recorder::default();
        let sense = vec![0x10, 0x05, 0x01, 0x21];
        s.chassis.consoles[&Lu::from(7)].queue(console::Record { kind: console::Kind::Negative, step: 3, rec: Vec::new(), framelen: 0, sense, write: 40 });
        s.forward_input(&mut m);
        assert_eq!(*m.calls.borrow(), [(Lu::from(7), "negative port 1 10 05 01 21 write Some(40)".to_string())]);
        assert_eq!(
            events(&dir).last().unwrap(),
            "TWINAX Station 1.0: The terminal rejected the system's last write (sense 10050121); the controller sends the system the negative response."
        );
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn the_displays_rejection_is_said_of_its_own_station_and_the_consoles_of_the_console() {
        let (mut built, dir) = two_stations("rejected");
        let s = &mut built.system;
        let mut m = Recorder::default();
        stations::route(s, &mut m, &rejected(7).console().unwrap());
        stations::route(s, &mut m, &rejected(0).console().unwrap());
        let said = events(&dir);
        let tail = &said[said.len() - 2..];
        assert_eq!(
            tail[0],
            "TWINAX Station 1.0: The display rejected the system's write (sense 10050121: Write Structured Field class D9 type 32 \
             (Read Text Screen): the station implements no text structured field); the controller sends the system the negative response."
        );
        assert!(tail[1].starts_with("CONSOLE The display rejected the system's write (sense 10050121"), "{}", tail[1]);
        assert!(m.calls.borrow().is_empty(), "no client is attached, so nothing is repainted: {:?}", m.calls.borrow());
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn every_stop_signal_the_run_takes_leaves_it_a_stop_to_end_on() {
        // the IPL's loop ends on the run's stop; a signal that only halted the processor
        // ended the lap, and the next lap ran on
        use crate::sys::StopSignal;
        let (mut built, dir) = two_stations("signal");
        let Ipl { machine, system } = &mut built;
        system.stop_signal(machine, StopSignal::Int);
        assert_eq!(system.stopped_by(), Some("OPERATOR: SIGINT received -- stopped cleanly"));
        assert!(machine.stop_requested());
        assert_eq!(system.chassis.session.stop(Some(&*system)).1, "OPERATOR: SIGINT received -- stopped cleanly");
        system.stop_signal(machine, StopSignal::Term);
        assert_eq!(system.stopped_by(), Some("OPERATOR: SIGINT received -- stopped cleanly"));
        assert_eq!(system.chassis.session.stop(Some(&*system)), (Class::Operator, "OPERATOR: interrupted (SIGINT)".to_string()));
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn a_write_for_a_station_is_read_from_its_own_display() {
        let (mut built, dir) = two_stations("write");
        let s = &mut built.system;
        let mut m = Recorder::default();
        let frame = b"\x3c\xc7\x03\x90\x20\x04\x40\x04\x11\x00\x18".to_vec();
        let ev = BusEvent { kind: "console_write".into(), step: 1, conn: 5, port: 1, lu: 7, bytes: frame.clone(), record_kind: "-".into(), ..BusEvent::default() };
        let written = s.bus_events.panels_written;
        stations::route(s, &mut m, &ev.console().unwrap());
        assert_eq!(*m.calls.borrow(), [(Lu::from(7), "screen port 1".to_string())], "the station's display, not the console's");
        assert_eq!(s.bus_events.panels_written, written + 1);
        let trace = std::fs::read_to_string(crate::session::current(&dir).unwrap().join("trace.log")).unwrap();
        assert!(trace.contains("BUS| 0x0d10 write step 1 conn 5 port 1 LU 7 kind - ERI (no +RSP owed) len 0xb"), "{trace}");
        crate::remove_test_dir(&dir);
    }

    /// [`two_stations`] with every station's link listening on a port the host picks; the
    /// links are closed and the machine directory removed when it goes, the test failed or not.
    struct Linked {
        built: Ipl<'static>,
        dir: std::path::PathBuf,
    }

    impl Drop for Linked {
        fn drop(&mut self) {
            for c in self.built.system.chassis.consoles.values() {
                c.close();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Linked {
        fn new(name: &str, enabled: &[Lu]) -> Linked {
            let (built, dir) = two_stations(name);
            let linked = Linked { built, dir };
            let addresses = linked.built.system.chassis.config.listen.addresses.clone();
            for (lu, c) in linked.built.system.chassis.consoles.iter_mut() {
                c.close();
                c.link = None;
                c.listen = enabled.contains(lu).then(|| crate::twinax::Endpoint { addresses: addresses.clone(), port: 0 });
                c.start(Some(solstice_devices::stations::DEFAULT)).unwrap();
            }
            linked
        }

        /// A TN5250 client of the station at `lu`, attached: the link has counted it.
        fn client(&self, lu: Lu) -> link::tests::Client {
            let link = self.link(lu);
            let attached = link.clients();
            let c = link::tests::Client::new(link.port(), &[link.terminal_type().unwrap_or("IBM-3477-FC")], false);
            assert!(link::tests::wait_for(|| link.clients() == attached + 1), "the client of LU {lu} attaches");
            c
        }

        fn link(&self, lu: Lu) -> &link::ConsoleLink {
            self.built.system.chassis.consoles[&lu].link.as_ref().unwrap()
        }

        fn trace(&self) -> String {
            std::fs::read_to_string(crate::session::current(&self.dir).unwrap().join("trace.log")).unwrap()
        }
    }

    #[test]
    fn a_resume_sends_a_bound_stations_client_its_screen_and_shows_an_unbound_one_the_prompt() {
        let mut l = Linked::new("restored", &[Lu::CONSOLE, Lu::from(7)]);
        let (console, display) = (l.client(Lu::CONSOLE), l.client(Lu::from(7)));
        let starting = link::build_placeholder("starting");
        assert!(link::tests::wait_for(|| console.records().contains(&starting) && display.records().contains(&starting)), "a boot's prompt");
        let s = &mut l.built.system;
        s.bus_events.system_available = Some(false);
        s.bus_events.station_available.insert(Lu::from(7), true);
        let m = Recorder::default();
        s.consoles_as_restored(&m);
        assert_eq!(*m.calls.borrow(), [(Lu::from(7), "image port 1".to_string())], "the bound station's display is asked for its screen");
        assert!(link::tests::wait_for(|| display.records().contains(&b"IMG7".to_vec())), "{:?}", display.records());
        let unnamed = link::build_placeholder("");
        assert!(link::tests::wait_for(|| console.records().contains(&unnamed)), "{:?}", console.records());
        // a client attaching after the resume is sent the same at once
        // (attached means counted: the frame may still be in flight to the client's reader)
        let again = l.client(Lu::from(7));
        assert!(link::tests::wait_for(|| !again.records().is_empty()));
        assert_eq!(again.records()[0], b"IMG7".to_vec());
        let late = l.client(Lu::CONSOLE);
        assert!(link::tests::wait_for(|| !late.records().is_empty()));
        assert_eq!(late.records()[0], unnamed);
        let trace = l.trace();
        assert_eq!(trace.matches("ConsoleLink: an LU-LU session is bound").count(), 1, "{trace}");
        assert_eq!(trace.matches("ConsoleLink: no LU-LU session is bound -> System not available shown").count(), 1, "{trace}");
    }

    #[test]
    fn the_first_bind_and_unbind_after_a_resume_are_taken_as_in_an_uninterrupted_run() {
        let mut l = Linked::new("after", &[Lu::CONSOLE, Lu::from(7)]);
        let (console, display) = (l.client(Lu::CONSOLE), l.client(Lu::from(7)));
        let s = &mut l.built.system;
        s.bus_events.system_available = Some(false);
        s.bus_events.station_available.insert(Lu::from(7), true);
        let mut m = Recorder::default();
        s.consoles_as_restored(&m);
        assert!(link::tests::wait_for(|| display.records().contains(&b"IMG7".to_vec())));
        // a BIND of the bound station: no second repaint; a DACTLU of the console: its reason is shown
        let bind = BusEvent { kind: "console_availability".into(), step: 2, port: 1, lu: 7, system_available: true, text: "BIND".into(), ..BusEvent::default() };
        stations::route(s, &mut m, &bind.console().unwrap());
        let dactlu = BusEvent { kind: "console_availability".into(), step: 3, port: 1, lu: 0, system_available: false, text: "DACTLU".into(), ..BusEvent::default() };
        stations::route(s, &mut m, &dactlu.console().unwrap());
        let deactivated = link::build_placeholder("deactivated");
        assert!(link::tests::wait_for(|| console.records().contains(&deactivated)), "{:?}", console.records());
        assert_eq!(display.records().iter().filter(|r| r.as_slice() == b"IMG7").count(), 1, "{:?}", display.records());
        assert_eq!(l.trace().matches("ConsoleLink: an LU-LU session is bound").count(), 1, "{}", l.trace());
    }

    #[test]
    fn a_resume_leaves_a_link_the_run_never_told_and_a_station_with_no_link_as_a_boot_does() {
        let mut l = Linked::new("untold", &[Lu::from(7)]);
        assert!(l.built.system.chassis.consoles[&Lu::CONSOLE].link.is_none(), "the console's link is not enabled");
        let s = &mut l.built.system;
        s.bus_events.system_available = Some(true);
        let m = Recorder::default();
        s.consoles_as_restored(&m);
        assert!(m.calls.borrow().is_empty(), "no display is asked for its screen: {:?}", m.calls.borrow());
        let c = l.client(Lu::from(7));
        assert!(link::tests::wait_for(|| !c.records().is_empty()));
        assert_eq!(c.records()[0], link::build_placeholder("starting"), "a boot's prompt");
        assert!(!l.trace().contains("LU-LU session is bound"), "{}", l.trace());
    }

    #[test]
    fn a_bound_station_whose_display_has_no_screen_image_loses_the_prompt_and_is_sent_nothing() {
        for (name, image) in [("no-image", None), ("empty-image", Some(Vec::new()))] {
            let mut l = Linked::new(name, &[Lu::from(7)]);
            let s = &mut l.built.system;
            s.bus_events.station_available.insert(Lu::from(7), true);
            let m = Recorder { image: Some(image), ..Recorder::default() };
            s.consoles_as_restored(&m);
            assert_eq!(*m.calls.borrow(), [(Lu::from(7), "image port 1".to_string())]);
            let c = l.client(Lu::from(7));
            // the client's first record is the system's next write: neither the prompt nor an image came before it
            assert_eq!(l.link(Lu::from(7)).send_panel(b"\x04\x11\x00\x00", None), "sent");
            assert!(link::tests::wait_for(|| !c.records().is_empty()));
            assert_eq!(c.records(), [b"\x04\x11\x00\x00".to_vec()], "{name}");
            assert!(l.trace().contains("ConsoleLink: an LU-LU session is bound -> System not available retired"), "{name}: {}", l.trace());
        }
    }

    /// A resumed machine's control panel is the boot's, declared on the service processor the
    /// chassis holds, and the front panel shows it from there; an IPL type the system writes
    /// after it is shown at the next look.
    #[test]
    fn a_resumes_panel_is_the_boots_and_the_panel_shows_the_service_processors() {
        let (mut built, dir) = two_stations("declared");
        built.system.chassis.service_processor().declare_panel(Some(Keylock::Normal.code()), Some(IplType::D.code()));
        built.system.declare_panel(&mut built.machine);
        assert_eq!(built.system.chassis.panel_selections(), (Keylock::Manual, IplType::A));
        assert!(built.system.chassis.feed.current().contains(&"MACHINE| panel keylock manual ipl A".to_string()), "{:?}", built.system.chassis.feed.current());
        built.system.chassis.service_processor().send(solstice_sp::CeMessage { typ: 0x94c, w4: 0, w8: 0 }, 0, 0);
        built.system.chassis.show_panel();
        assert!(built.system.chassis.feed.current().contains(&"MACHINE| panel keylock manual ipl B".to_string()), "{:?}", built.system.chassis.feed.current());
        crate::remove_test_dir(&dir);
    }

    /// The RISC machine's control port goes through the chassis's one dispatcher: the keylock
    /// turned and kept, power on answered as already on, the report refused in the PowerPC
    /// machine's words, a stop requested of the run, each an OPERATOR event at the step.
    #[test]
    fn the_risc_control_port_is_served_by_the_chassis() {
        use crate::control::{ask_once, Ask};
        let (mut built, dir) = two_stations("served");
        let session = crate::session::current(&dir).unwrap();
        built.system.chassis.panel.port = Some(crate::feed::PanelPort::open(Some((&config::Listen::default(), &session.join(crate::feed::PORT_FILE))), &dir, &mut |_| {}));
        let machine = dir.clone();
        let operator = std::thread::spawn(move || {
            let ask = |a: Ask| ask_once(&machine, &a, std::time::Duration::from_secs(5)).unwrap();
            assert!(ask(Ask::Panel(crate::media::PanelRequest::Keylock(Keylock::Normal))).ok);
            assert_eq!(ask(Ask::Panel(crate::media::PanelRequest::PowerOn)).said, ["control panel power on: the processor's power is on already"]);
            assert_eq!(ask(Ask::Report { what: crate::control::Report::Tasks }).error.as_deref(), Some("report tasks: the CISC machine's only (the wait census)"));
            assert_eq!(ask(Ask::Stop).said, ["the machine stops cleanly and writes its STOP block"]);
        });
        while !operator.is_finished() {
            built.system.poll_control(&mut built.machine, false);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        operator.join().unwrap();
        assert_eq!(built.system.chassis.panel_selections().0, Keylock::Normal);
        assert_eq!(built.system.stopped_by(), Some(crate::control::STOPPED));
        let events = std::fs::read_to_string(session.join("events.jsonl")).unwrap();
        assert!(events.contains("Operator: control panel power on: the processor's power is on already  (step 0)"), "{events}");
        built.system.chassis.panel.close();
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn a_resume_tells_each_link_what_the_state_says_the_run_told_it() {
        let (mut old, dir) = two_stations("links-old");
        old.system.bus_events.system_available = Some(false);
        old.system.bus_events.station_available.insert(Lu::from(7), true);
        let state = old.state_file();
        crate::remove_test_dir(&dir);
        let state = state.unwrap().to_bytes();

        let mut l = Linked::new("links-new", &[Lu::CONSOLE, Lu::from(7)]);
        let (console, display) = (l.client(Lu::CONSOLE), l.client(Lu::from(7)));
        l.built.restore(&Resume::state("the test's state", state)).unwrap();
        assert_eq!(l.built.machine.console_image(STATION_PORT.into(), 7), None, "no display here gives an image");
        // the console's session was not bound: its client is shown the prompt with no reason
        assert!(link::tests::wait_for(|| console.records().contains(&link::build_placeholder(""))), "{:?}", console.records());
        // the display's was: the prompt is gone, so a client attaching now is sent nothing before the system's next write
        let late = l.client(Lu::from(7));
        assert_eq!(l.link(Lu::from(7)).send_panel(b"\x04\x11\x00\x00", None), "sent");
        assert!(link::tests::wait_for(|| late.records().len() == 1 && display.records().contains(&b"\x04\x11\x00\x00".to_vec())));
        assert_eq!(late.records(), [b"\x04\x11\x00\x00".to_vec()]);
        assert!(l.trace().contains("ConsoleLink: an LU-LU session is bound -> System not available retired"), "{}", l.trace());
    }

    /// The SP's panel across a resume: a checkpoint's record puts back its selections, a power
    /// request and what the front panel had seen; a package with none (an archival snapshot)
    /// takes the boot's keylock and IPL type, and the front panel's view begins blank.  The
    /// panel's and the drives' facts are published either way.
    #[test]
    fn a_resume_puts_the_panel_back_from_a_checkpoints_record_or_the_boots_selections() {
        let (old, dir) = two_stations("panel-old");
        let state = old.state_file().unwrap().to_bytes();
        drop(old);
        crate::remove_test_dir(&dir);
        let carry = crate::snapshot::PanelCarry {
            selections: solstice_sp::PanelSelections { keylock: Some(Keylock::Normal.code()), ipl_type: Some(IplType::B.code()), ipl_type_writes: 2, power: None },
            seen: crate::bus::PanelSeen::new(5, false),
        };
        let (mut new, dir) = two_stations("panel-new");
        assert!(new.machine.service_processor_selections().is_some(), "the machine has a service processor");
        new.restore(&Resume { panel: Some(carry), ..Resume::state("the checkpoint a", state.clone()) }).unwrap();
        assert_eq!(new.machine.service_processor_selections(), Some(carry.selections));
        assert_eq!(new.system.bus_events.panel_seen, carry.seen);
        assert!(new.system.chassis.feed.current().iter().any(|l| l.contains("normal") && l.contains('B')), "{:?}", new.system.chassis.feed.current());
        assert!(new.system.chassis.session.dir.join(crate::media::CURRENT).is_file(), "the drives published");
        drop(new);
        crate::remove_test_dir(&dir);
        let (mut new, dir) = two_stations("panel-boot");
        new.restore(&Resume::state("the snapshot", state)).unwrap();
        let sel = new.machine.service_processor_selections().unwrap();
        assert_eq!((sel.keylock, sel.ipl_type, sel.ipl_type_writes), (Some(Keylock::Manual.code()), Some(IplType::A.code()), 0), "the boot's");
        assert_eq!(new.system.bus_events.panel_seen, crate::bus::PanelSeen::BLANK);
        drop(new);
        crate::remove_test_dir(&dir);
    }

    // -- a resume of a state an earlier engine saved ----------------------------------------

    /// The reals an earlier engine armed its sites at (the run's set and the processor's
    /// filter, as it saved them), and an observer's real arm beside them.
    const OLD_SITE_REALS: [u64; 3] = [0x11c_5814, 0x40_2000, 0x40_3000];
    const OBSERVED_REAL: u64 = 0x50_0000;

    #[test]
    fn a_resume_of_a_state_with_real_armed_sites_ends_with_none_armed() {
        let (mut old, dir) = two_stations("resume-old");
        for real in OLD_SITE_REALS {
            old.system.laps.callouts.insert(Real(real));
            old.machine.add_callout_address(real);
        }
        old.machine.arm_observed(OBSERVED_REAL, 5);
        old.system.laps.stop.text = Some("the saved run stopped".to_string());
        old.system.laps.stop.class = Some(Class::Guest);
        assert_eq!(old.machine.real_arms(), (3, 1));
        let state = old.state_file().unwrap().to_bytes();
        crate::remove_test_dir(&dir);

        let (mut new, dir) = two_stations("resume-new");
        new.restore(&Resume::state("the test's state", state)).unwrap();
        assert_eq!(new.system.stopped_by(), None, "the saved run's stop must not stop the resumed run");
        assert!(new.system.laps.callouts.is_empty(), "{:?}", new.system.laps.callouts);
        assert_eq!(new.machine.real_arms(), (0, 1), "no site by real; the observer's arm stays");
        for real in OLD_SITE_REALS {
            assert_eq!(new.machine.site_hits(real), None, "{real:#x} is still armed");
        }
        assert_eq!(new.machine.site_hits(OBSERVED_REAL).map(|s| s.budget), Some(5));
        // this run's own callouts are said apart from the counters the state carried
        let lines = callouts_since_and_armed(&new.machine.callout_why(), new.system.laps.resumed_at.as_ref(), new.machine.real_arms());
        assert_eq!(
            lines,
            [
                "     since the resume at step 0: 0 exit(s), 0 at a real address",
                "     real addresses armed at the end: 0 of the machine's sites, 1 of the observers'",
            ]
        );
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn the_callouts_since_a_resume_are_this_runs_own() {
        let w0 = CalloutWhy { deadline: 6495, hot_real: 9, ..CalloutWhy::default() };
        let w = CalloutWhy { deadline: 13490, hot_real: 9, ext_armed: 8, hot_ea: 74, ..CalloutWhy::default() };
        assert_eq!(
            callouts_since_and_armed(&w, Some(&(Step(25_001_985), w0)), (0, 0)),
            [
                "     since the resume at step 25001985: 7077 exit(s), 0 at a real address: deadline 6995, ext_armed 8, hot_ea 74",
                "     real addresses armed at the end: 0 of the machine's sites, 0 of the observers'",
            ]
        );
        assert_eq!(callouts_since_and_armed(&w, None, (0, 2)), ["     real addresses armed at the end: 0 of the machine's sites, 2 of the observers'"]);
    }

}
