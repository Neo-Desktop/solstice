//! What a debugger's frontend and the emulation thread say to each other: the commands, the
//! replies, the state and why the machine is paused, the breakpoints, the stop record.
//!
//! Everything here is plain data (`Send`), built by a frontend thread and carried over the
//! controller's channel ([`super::DebugHandle`]); nothing here touches the machine.  A family
//! of commands a later part of the debugger adds (mutation, symbols, watchpoints, checkpoints,
//! the screen trace) is one variant here wrapping its own enum, declared in its own module.

use solstice_formats::json::{Object, Value};
use solstice_machine_ppcas::machine::Register;

use super::families;

/// A breakpoint's number, given by the controller when it is added; never reused in a run.
pub type BreakpointId = u32;

/// The debugger's state as the emulation thread holds it.
#[derive(Clone, Debug, PartialEq)]
pub enum DebugState {
    /// No debugger: the machine file names no debugger endpoint.
    Disabled,
    /// The machine runs.
    Running,
    /// The machine is paused between two instructions, for this reason.
    Paused(PauseReason),
}

impl DebugState {
    /// `disabled`, `running` or `paused`.
    pub fn name(&self) -> &'static str {
        match self {
            DebugState::Disabled => "disabled",
            DebugState::Running => "running",
            DebugState::Paused(_) => "paused",
        }
    }
}

/// Why the machine paused.
#[derive(Clone, Debug, PartialEq)]
pub enum PauseReason {
    /// A client attached and asked for the pause (between IPLs: the next IPL's first instruction).
    Attached,
    /// The controlling client's interrupt (`DebugClient::interrupt`, GDB's Ctrl-C).
    Interrupt,
    /// An execute breakpoint: its instruction has NOT executed.
    Breakpoint(BreakpointId),
    /// A data watchpoint: the accessing instruction HAS executed (the pause is after it).
    Watchpoint(Box<WatchpointHit>),
    /// A step's count of instructions retired.
    SingleStep,
    /// A native condition's own stop (a trace's end, a step's `until`).
    Condition(String),
    /// The machine could not go on: a trap it could not service, or the run stopping under the
    /// pause.
    Fault(String),
}

impl PauseReason {
    /// The reason as the stop record names it.
    pub fn name(&self) -> &'static str {
        match self {
            PauseReason::Attached => "attached",
            PauseReason::Interrupt => "interrupt",
            PauseReason::Breakpoint(_) => "breakpoint",
            PauseReason::Watchpoint(_) => "watchpoint",
            PauseReason::SingleStep => "step",
            PauseReason::Condition(_) => "condition",
            PauseReason::Fault(_) => "fault",
        }
    }
}

/// A data watchpoint's hit: the access, after the instruction that made it.  Filled by the
/// watchpoints' family (`families::watch`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchpointHit {
    pub watchpoint: u32,
    /// A store (else a load).
    pub store: bool,
    /// The accessing instruction: its effective address and the real it was fetched from.
    pub pc: u64,
    pub pc_real: u64,
    /// The access: its effective and real address, its width.
    pub ea: u64,
    pub real: u64,
    pub size: u8,
    /// The bytes before and after (a load: the same).
    pub old: u64,
    pub new: u64,
    /// The watchpoint as set: `read`, `write` or `access`; keyed on the real address.
    pub kind: &'static str,
    pub on_real: bool,
    /// The accessing instruction's word and text.
    pub instruction: Option<u32>,
    pub disassembly: Option<String>,
    /// The code at the accessing instruction, as the trace names it; its object and offset.
    pub location: Option<String>,
    pub object: Option<String>,
    pub offset: Option<u64>,
    /// The return addresses up the stack's back chain, the link register first.
    pub backtrace: Vec<u64>,
    /// The registers the instruction formed the address from, as they stand after it.
    pub address_registers: Vec<(Register, u64)>,
    /// The instruction's accesses in the range (a multiple or a string access makes several).
    pub accesses: u32,
}

/// `size` bytes of `v` as hex, two digits a byte.
fn sized_hex(v: u64, size: u8) -> String {
    let digits = (usize::from(size.clamp(1, 8))) * 2;
    format!("{v:0digits$x}")
}

impl WatchpointHit {
    /// The hit as the stop record carries it.
    pub fn to_json(&self) -> Object {
        let mut regs = Object::new();
        for (r, v) in &self.address_registers {
            regs.set(&r.to_string(), hex(*v));
        }
        Object::new()
            .with("id", u64::from(self.watchpoint))
            .with("kind", self.kind)
            .with("access", if self.store { "write" } else { "read" })
            .with("after", "the accessing instruction has executed")
            .with("pc", hex(self.pc))
            .with("pc_real", hex(self.pc_real))
            .with("ea", hex(self.ea))
            .with("real", hex(self.real))
            .with("on_real", self.on_real)
            .with("size", u64::from(self.size))
            .with("old", sized_hex(self.old, self.size))
            .with("new", sized_hex(self.new, self.size))
            .with("instruction", self.instruction.map(|w| format!("{w:08x}")))
            .with("disassembly", self.disassembly.clone())
            .with("location", self.location.clone())
            .with("object", self.object.clone())
            .with("offset", self.offset.map(hex))
            .with("backtrace", Value::Array(self.backtrace.iter().map(|a| Value::from(hex(*a))).collect()))
            .with("address_registers", regs)
            .with("accesses", u64::from(self.accesses))
    }
}

/// What a breakpoint is set on.  The core resolves `Effective` and `Real`; `ObjectOffset` and
/// `Symbol` resolve through the symbols' family and stay pending until they do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BreakpointTarget {
    /// The instruction at this effective address, in whatever frame holds it.
    Effective(u64),
    /// Whatever instruction is fetched from this real address.
    Real(u64),
    ObjectOffset { object: String, offset: u64 },
    Symbol(String),
}

impl std::fmt::Display for BreakpointTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BreakpointTarget::Effective(ea) => write!(f, "ea {ea:#x}"),
            BreakpointTarget::Real(real) => write!(f, "real {real:#x}"),
            BreakpointTarget::ObjectOffset { object, offset } => write!(f, "{object}+{offset:#x}"),
            BreakpointTarget::Symbol(name) => f.write_str(name),
        }
    }
}

/// A comparison a condition makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compare {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Compare {
    pub fn holds(self, a: u64, b: u64) -> bool {
        match self {
            Compare::Eq => a == b,
            Compare::Ne => a != b,
            Compare::Lt => a < b,
            Compare::Le => a <= b,
            Compare::Gt => a > b,
            Compare::Ge => a >= b,
        }
    }
}

/// A condition evaluated at a breakpoint's hit, before the machine pauses: the hit pauses only
/// when it holds.  Written and read as text by `families::conditions` (`r5 == 0x123 && hits > 3`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Condition {
    /// A register compared with a value (`r5 == 0x123`).
    Register { register: Register, compare: Compare, value: u64 },
    /// The breakpoint's arrivals, this one counted, compared with a value.
    HitCount { compare: Compare, value: u64 },
    /// The bytes at an address are these (a memory guard); an address that does not translate
    /// or cannot be read fails it.
    Memory { at: SiteAddr, expect: Vec<u8> },
    /// The instruction is in this placed object (`families::symbols::object_at`).
    Object(String),
    All(Vec<Condition>),
    Any(Vec<Condition>),
    Not(Box<Condition>),
}

/// A breakpoint as a client asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BreakpointSpec {
    pub target: BreakpointTarget,
    pub condition: Option<Condition>,
    /// Removed at its first pause (a `continue --until`, a GDB temporary breakpoint).
    pub temporary: bool,
    pub enabled: bool,
}

impl BreakpointSpec {
    /// An enabled, unconditional, permanent breakpoint on `target`.
    pub fn at(target: BreakpointTarget) -> BreakpointSpec {
        BreakpointSpec { target, condition: None, temporary: false, enabled: true }
    }
}

/// An address the processor calls out at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SiteAddr {
    Effective(u64),
    Real(u64),
}

/// A breakpoint as the controller holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BreakpointInfo {
    pub id: BreakpointId,
    pub spec: BreakpointSpec,
    /// Arrivals at its sites while it was enabled, whether or not its condition held.
    pub hits: u64,
    /// The pauses it caused.
    pub stops: u64,
    /// Where it is armed now.
    pub sites: Vec<SiteAddr>,
    /// Why it is not armed anywhere yet (a target that does not resolve now).
    pub pending: Option<String>,
}

impl BreakpointInfo {
    pub fn to_json(&self) -> Object {
        let sites: Vec<Value> = self
            .sites
            .iter()
            .map(|s| match s {
                SiteAddr::Effective(ea) => Object::new().with("ea", hex(*ea)).into(),
                SiteAddr::Real(r) => Object::new().with("real", hex(*r)).into(),
            })
            .collect();
        Object::new()
            .with("id", u64::from(self.id))
            .with("target", self.spec.target.to_string())
            .with("enabled", self.spec.enabled)
            .with("temporary", self.spec.temporary)
            .with("conditional", self.spec.condition.is_some())
            .with("condition", self.spec.condition.as_ref().map(|c| c.to_string()))
            .with("hits", self.hits)
            .with("stops", self.stops)
            .with("sites", Value::Array(sites))
            .with("pending", self.pending.clone())
    }
}

/// How much a client may do (`[debug] access`): reads, breakpoints and execution control
/// always; checkpoints from `checkpoint` up; register and memory writes only at `write`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DebugAccess {
    /// `read`: reads, breakpoints, execution control.
    #[default]
    Read,
    /// `checkpoint`: also checkpoints.
    Checkpoint,
    /// `write`: also register and memory writes, which taint the run.
    Write,
}

impl DebugAccess {
    pub const ALL: [DebugAccess; 3] = [DebugAccess::Read, DebugAccess::Checkpoint, DebugAccess::Write];

    /// As `[debug] access` spells it.
    pub const fn name(self) -> &'static str {
        match self {
            DebugAccess::Read => "read",
            DebugAccess::Checkpoint => "checkpoint",
            DebugAccess::Write => "write",
        }
    }
}

impl std::str::FromStr for DebugAccess {
    type Err = ();

    fn from_str(s: &str) -> Result<DebugAccess, ()> {
        DebugAccess::ALL.into_iter().find(|a| a.name() == s).ok_or(())
    }
}

/// A command a client sends.  Every command is answered once, by a [`Reply`] or a
/// [`DebugError`]; `Continue` is answered when the machine runs, `Step` when the step's pause is
/// taken.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// The client takes control (one at a time: [`super::DebugHandle::attach`]); `pause` pauses
    /// the machine at once (the reply comes when it is paused).
    Attach { client: String, pause: bool },
    /// The client lets go: its breakpoints are removed and a paused machine runs on.
    Detach,
    /// The state, the step, the breakpoints: answered running or paused.
    Status,
    /// Pause at an instruction boundary (as the interrupt flag does); answered at once.
    Interrupt,
    /// Run on from the pause.
    Continue,
    /// Retire `count` (at least 1) instructions and pause; answered with the new stop record.
    Step { count: u64 },
    /// The record of the pause the machine stands at.
    StopRecord,
    /// The registers the stop record carries from now on.
    SetStopRegisters(Vec<Register>),
    /// Registers by name, in the order asked.
    ReadRegisters(Vec<Register>),
    /// `len` bytes at an effective address: every page translated first, nothing returned
    /// unless every one translates.
    ReadEffective { ea: u64, len: u64 },
    /// `len` bytes at a real address.
    ReadReal { real: u64, len: u64 },
    /// An effective address's real address now (`forced`: the diagnostic walk, even in real
    /// mode).
    Translate { ea: u64, forced: bool },
    /// The instruction at the PC (`None`) or at an effective address: its word and its text.
    Instruction { ea: Option<u64> },
    BreakAdd(BreakpointSpec),
    BreakRemove(BreakpointId),
    BreakEnable { id: BreakpointId, enabled: bool },
    BreakList,
    /// A later family's command ([`families`]).
    Family(families::FamilyCommand),
}

impl Command {
    /// The command's name, for the trace and for a refusal.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Attach { .. } => "attach",
            Command::Detach => "detach",
            Command::Status => "status",
            Command::Interrupt => "interrupt",
            Command::Continue => "continue",
            Command::Step { .. } => "step",
            Command::StopRecord => "stop-record",
            Command::SetStopRegisters(_) => "stop-registers",
            Command::ReadRegisters(_) => "registers.read",
            Command::ReadEffective { .. } => "memory.read",
            Command::ReadReal { .. } => "memory.read-real",
            Command::Translate { .. } => "translate",
            Command::Instruction { .. } => "instruction",
            Command::BreakAdd(_) => "break.add",
            Command::BreakRemove(_) => "break.remove",
            Command::BreakEnable { .. } => "break.enable",
            Command::BreakList => "break.list",
            Command::Family(f) => f.name(),
        }
    }

    /// Whether the command is answered while the machine runs (the rest need it paused).
    pub fn answered_running(&self) -> bool {
        match self {
            Command::Attach { .. }
            | Command::Detach
            | Command::Status
            | Command::Interrupt
            | Command::SetStopRegisters(_)
            | Command::BreakAdd(_)
            | Command::BreakRemove(_)
            | Command::BreakEnable { .. }
            | Command::BreakList => true,
            Command::Family(f) => f.answered_running(),
            _ => false,
        }
    }
}

/// The controller's state for `status`.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusInfo {
    pub state: DebugState,
    /// The instructions retired before the PC's (as [`StopRecord::step`]).
    pub step: u64,
    pub pc: u64,
    /// The controlling client, when one is attached.
    pub client: Option<String>,
    pub access: DebugAccess,
    pub breakpoints: usize,
    /// Why the run is tainted, once a debugger write changed it.
    pub tainted: Option<String>,
    /// The IPLs this run has started.
    pub ipl: u32,
    /// A pause is asked and not yet taken (between IPLs: the next IPL's first instruction).
    pub pause_pending: bool,
}

impl StatusInfo {
    pub fn to_json(&self) -> Object {
        let mut o = Object::new()
            .with("state", self.state.name())
            .with("step", self.step)
            .with("pc", hex(self.pc))
            .with("client", self.client.clone())
            .with("access", self.access.name())
            .with("breakpoints", self.breakpoints as u64)
            .with("tainted", self.tainted.clone())
            .with("ipl", u64::from(self.ipl))
            .with("pause_pending", self.pause_pending);
        if let DebugState::Paused(reason) = &self.state {
            o.set("reason", reason.name());
        }
        o
    }
}

/// An instruction: where it is, its word, its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionInfo {
    pub ea: u64,
    pub real: Option<u64>,
    pub word: Option<u32>,
    pub disassembly: Option<String>,
}

/// The record of a pause: why, where, and what the machine holds there.  Every frontend reports
/// a pause from it (GDB's stop reply, the native API's JSON).
#[derive(Clone, Debug, PartialEq)]
pub struct StopRecord {
    pub reason: PauseReason,
    /// The instructions retired before the PC's (the instruction clock, less the instruction a
    /// breakpoint's callout counted before it executed): a step of `n` moves it by `n`.
    pub step: u64,
    /// The next instruction's effective address, and the real it is (or was) fetched from.
    pub pc: u64,
    pub real: Option<u64>,
    pub instruction: Option<u32>,
    pub disassembly: Option<String>,
    /// The code at the PC, named as the run's trace names it.
    pub location: Option<String>,
    /// The object and the offset in it (the symbols' family).
    pub object: Option<String>,
    pub offset: Option<u64>,
    /// The registers the client chose ([`Command::SetStopRegisters`]).
    pub registers: Vec<(Register, u64)>,
    /// The IPL the pause is in.
    pub ipl: u32,
}

impl StopRecord {
    /// The record as JSON, its numbers in lowercase hex without a prefix (the step decimal).
    pub fn to_json(&self) -> Object {
        let mut o = Object::new().with("reason", self.reason.name());
        match &self.reason {
            PauseReason::Breakpoint(id) => {
                o.set("breakpoint", u64::from(*id));
            }
            PauseReason::Watchpoint(w) => {
                o.set("watchpoint", w.to_json());
            }
            PauseReason::Condition(why) | PauseReason::Fault(why) => {
                o.set("why", why.as_str());
            }
            _ => {}
        }
        o.set("step", self.step);
        o.set("pc", hex(self.pc));
        o.set("real", self.real.map(|r| format!("{r:08x}")));
        o.set("object", self.object.clone());
        o.set("offset", self.offset.map(hex));
        o.set("location", self.location.clone());
        o.set("instruction", self.instruction.map(|w| format!("{w:08x}")));
        o.set("disassembly", self.disassembly.clone());
        let mut regs = Object::new();
        for (r, v) in &self.registers {
            regs.set(&r.to_string(), hex(*v));
        }
        o.set("registers", regs);
        o.set("ipl", u64::from(self.ipl));
        o
    }
}

/// A command's answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    /// Done; nothing to return.
    Done,
    Status(StatusInfo),
    /// The machine paused (or stands paused): its record.
    Stopped(StopRecord),
    /// The machine runs.
    Running,
    Registers(Vec<(Register, u64)>),
    Bytes(Vec<u8>),
    /// `ea`'s real address, `None` when it does not translate.
    Translation { ea: u64, forced: bool, real: Option<u64> },
    Instruction(InstructionInfo),
    Breakpoint(BreakpointInfo),
    Breakpoints(Vec<BreakpointInfo>),
    /// A family's answer, as data.
    Value(Value),
}

/// A command refused or failed, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebugError {
    /// `not-paused`, `paused`, `not-attached`, `busy`, `refused`, `bad-request`, `unmapped`,
    /// `no-processor`, `gone`, `stopped`.
    pub kind: &'static str,
    pub message: String,
}

impl DebugError {
    pub fn new(kind: &'static str, message: impl Into<String>) -> DebugError {
        DebugError { kind, message: message.into() }
    }

    pub fn to_json(&self) -> Object {
        Object::new().with("error", self.kind).with("message", self.message.as_str())
    }
}

impl std::fmt::Display for DebugError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

/// A number as the records write it: lowercase hex, no prefix.
pub fn hex(v: u64) -> String {
    format!("{v:x}")
}
