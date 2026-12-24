//! The native API's requests, performed for a connection: each `op` becomes the core's
//! [`Command`]s (or a family's, through [`families::from_op`]) sent by the endpoint's one
//! attachment, and the [`Reply`] becomes the answer's members.
//!
//! The attachment is the endpoint's, not a connection's: it lasts from `attach` to `detach` (or
//! the run's end), across connections, so a script of separate `solstice debug` calls keeps its
//! breakpoints.  One connection at a time controls it: the one that attached, or, once that one
//! has gone, the next that asks.  Any authenticated connection may ask `status`, `stop-record`
//! and `wait`, and raise the interrupt (`pause`) while the endpoint is attached.  A connection
//! that still stands open but whose client has died or hung keeps control: `attach` with
//! `take_over` moves control to the asking connection (it holds the token too), which may then
//! go on with the attachment or `detach`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use solstice_formats::json::{Object, Value};
use solstice_machine_ppcas::machine::Register;

use super::args;
use crate::debug::families;
use crate::debug::handle::lock;
use crate::debug::{hex, BreakpointSpec, BreakpointTarget, Command, Compare, Condition, DebugClient, DebugError, DebugHandle, DebugState, InstructionInfo, PauseReason, Reply, StopRecord, READ_MAX};

/// The registers `registers.read` answers when none are named.
pub const DEFAULT_READ: [Register; 6] = [Register::Pc, Register::Lr, Register::Ctr, Register::Xer, Register::Cr, Register::Msr];
/// The most instructions one `disassemble` answers, and the most records one traced `step`.
pub const MAX_DISASSEMBLE: u64 = 4096;
pub const MAX_TRACE: u64 = 100_000;

/// The requests of the debugger's other families; a family not in this build answers
/// `unsupported` for its own.
pub const FAMILY_OPS: &[&str] = &[
    "registers.write",
    "memory.write",
    "object-at",
    "provenance",
    "mappings",
    "mapping-history",
    "mapping-history.select",
    "mapping-history.unselect",
    "provenance.track",
    "provenance.untrack",
    "translate.detail",
    "translation-cache",
    "watch.add",
    "watch.remove",
    "watch.list",
    "symbols.load",
    "symbols.unload",
    "symbols.list",
    "symbols.lookup",
    "symbols.rearm",
    "patch.apply",
    "patch.undo",
    "patch.list",
    "audit",
    "checkpoint.save",
    "checkpoint.restore",
    "checkpoint.fork",
    "checkpoint.list",
    "checkpoint.delete",
    "trace.start",
    "trace.stop",
    "trace.status",
    "screen-trace.start",
    "screen-trace.stop",
    "screen-trace.status",
    "screen-trace.history",
    "screen-trace.records",
    "screen-trace.get",
];

/// The core's requests.
pub const CORE_OPS: &[&str] = &[
    "attach",
    "detach",
    "status",
    "pause",
    "continue",
    "wait",
    "step",
    "stop-record",
    "registers.read",
    "registers.stop",
    "memory.read",
    "translate",
    "disassemble",
    "break.add",
    "break.remove",
    "break.enable",
    "break.disable",
    "break.list",
];

/// The endpoint's state shared by its connections.
pub struct Native {
    /// The controller's handle (in a mutex: a channel's sender is not shared between threads
    /// before Rust 1.72).
    handle: Mutex<DebugHandle>,
    /// The attachment, from `attach` to `detach`.  A request posts its command under the lock
    /// and waits for the answer with no lock held, so another connection's `pause` or `status`
    /// is answered meanwhile.  (A mutex of its own: a channel's sender is not shared between
    /// threads before Rust 1.72.)
    client: Mutex<Option<Shared>>,
    /// The connection controlling the attachment (`None`: the next that asks).
    holder: Mutex<Option<u64>>,
    /// The endpoint is shutting down: waits end.
    pub closing: AtomicBool,
}

/// The attachment as the requests share it.
type Shared = Arc<Mutex<DebugClient>>;

fn shared(c: DebugClient) -> Shared {
    Arc::new(Mutex::new(c))
}

/// Send `cmd` by the attachment `c`: posted under its lock, answered with none held, waiting at
/// most `timeout` (none: until it is answered).
fn send_by(c: &Shared, cmd: Command, timeout: Option<Duration>) -> Result<Reply, DebugError> {
    let rx = lock(c).post(cmd)?;
    let gone = || DebugError::new("gone", "the run ended before it answered");
    match timeout {
        None => rx.recv().unwrap_or_else(|_| Err(gone())),
        Some(t) => match rx.recv_timeout(t) {
            Ok(answer) => answer,
            Err(RecvTimeoutError::Timeout) => Err(err("timeout", "no answer in time; the machine may be between IPLs")),
            Err(RecvTimeoutError::Disconnected) => Err(gone()),
        },
    }
}

fn err(kind: &'static str, why: impl Into<String>) -> DebugError {
    DebugError::new(kind, why)
}

impl Native {
    pub fn new(handle: DebugHandle) -> Native {
        Native { handle: Mutex::new(handle), client: Mutex::new(None), holder: Mutex::new(None), closing: AtomicBool::new(false) }
    }

    /// The controller's handle.
    pub fn handle(&self) -> DebugHandle {
        lock(&self.handle).clone()
    }

    /// Connection `conn` has gone: the attachment it held waits for the next.
    pub fn gone(&self, conn: u64) {
        let mut h = lock(&self.holder);
        if *h == Some(conn) {
            *h = None;
        }
    }

    /// The endpoint closes: the attachment is let go if no request holds it (the emulation
    /// thread calls this, and must not wait for a request it would itself answer).
    pub fn close(&self) {
        self.closing.store(true, Ordering::Relaxed);
        lock(&self.client).take();
    }

    /// The attachment, for connection `conn`, which takes control of it if no other holds it.
    fn control(&self, conn: u64) -> Result<Shared, DebugError> {
        {
            let mut h = lock(&self.holder);
            match *h {
                Some(other) if other != conn => return Err(err("busy", "another connection controls the endpoint's attachment; one at a time")),
                _ => *h = Some(conn),
            }
        }
        let c = lock(&self.client).clone();
        c.ok_or_else(|| {
            self.gone(conn);
            err("not-attached", "attach first")
        })
    }

    /// Send `cmd` by the attachment, for `conn`, waiting for the answer with no lock held.
    fn send(&self, conn: u64, cmd: Command) -> Result<Reply, DebugError> {
        send_by(&self.control(conn)?, cmd, None)
    }

    /// Perform `op` with `args` for connection `conn`; `alive` says whether the connection still
    /// waits for the answer (a long wait ends when it does not).
    pub fn perform(&self, conn: u64, op: &str, a: &Object, alive: &dyn Fn() -> bool) -> Result<Object, DebugError> {
        match op {
            "attach" => self.attach(conn, a, alive),
            "detach" => {
                drop(self.control(conn)?);
                let c = lock(&self.client).take();
                *lock(&self.holder) = None;
                // the last holder detaches; a request still holding it (none can: one connection
                // controls) would queue its detach as it lets go
                let r = c.map(|c| Arc::try_unwrap(c).map_or_else(|c| send_by(&c, Command::Detach, None), |c| c.into_inner().unwrap_or_else(|e| e.into_inner()).detach())).transpose()?;
                Ok(Object::new().with("detached", true).with("state", if r == Some(Reply::Running) { "running" } else { self.handle().state().name() }))
            }
            "status" => self.status(conn),
            "pause" => {
                if !self.attached() {
                    return Err(err("not-attached", "attach first: a pause with no client would hold the machine"));
                }
                let (no_wait, timeout) = (a.get("wait").and_then(Value::as_bool) == Some(false), seconds(a)?);
                let epoch = self.handle().epoch();
                if matches!(self.handle().state(), DebugState::Paused(_)) {
                    return Ok(self.stop_json());
                }
                self.handle().interrupt();
                if no_wait {
                    return Ok(Object::new().with("state", "pausing"));
                }
                self.wait_after(epoch, timeout, alive).map(stop_object)
            }
            "continue" => {
                // every argument read before the machine is told anything
                let (wait, timeout) = (args::flag(a, "wait")?, seconds(a)?);
                let epoch = self.handle().epoch();
                let r = self.send(conn, Command::Continue)?;
                if !wait {
                    return Ok(reply_json(r));
                }
                self.wait_after(epoch, timeout, alive).map(stop_object)
            }
            "wait" => {
                let timeout = seconds(a)?;
                if matches!(self.handle().state(), DebugState::Paused(_)) {
                    return Ok(self.stop_json());
                }
                self.wait_after(self.handle().epoch(), timeout, alive).map(stop_object)
            }
            "step" => self.step(conn, a, alive),
            "stop-record" => match self.send(conn, Command::StopRecord) {
                Err(e) if e.kind == "busy" || e.kind == "not-attached" => match self.handle().state() {
                    DebugState::Paused(_) => Ok(self.stop_json()),
                    _ => Err(err("not-paused", "the machine runs")),
                },
                r => r.map(reply_json),
            },
            "registers.read" => {
                let regs = args::registers(a, "registers")?.unwrap_or_else(|| DEFAULT_READ.iter().copied().chain((0..32).map(Register::Gpr)).collect());
                self.send(conn, Command::ReadRegisters(regs)).map(reply_json)
            }
            "registers.stop" => {
                let regs = args::registers(a, "registers")?.ok_or_else(|| err("bad-request", "registers: required"))?;
                self.send(conn, Command::SetStopRegisters(regs)).map(reply_json)
            }
            "memory.read" => {
                let len = args::opt_count(a, "length")?.unwrap_or(64);
                if len == 0 || len > READ_MAX {
                    return Err(err("bad-request", format!("length: 1 to {READ_MAX}")));
                }
                let (space, addr, cmd) = match (args::opt_u64(a, "ea")?, args::opt_u64(a, "real")?) {
                    (Some(ea), None) => ("ea", ea, Command::ReadEffective { ea, len }),
                    (None, Some(real)) => ("real", real, Command::ReadReal { real, len }),
                    _ => return Err(err("bad-request", "memory.read: ea or real, one of them")),
                };
                let mut o = Object::new().with("space", space).with("address", hex(addr)).with("length", len);
                for (k, v) in reply_json(self.send(conn, cmd)?).iter() {
                    o.set(k, v.clone());
                }
                Ok(o)
            }
            "translate" => {
                let ea = args::u64_of(a, "ea")?;
                self.send(conn, Command::Translate { ea, forced: args::flag(a, "forced")? }).map(reply_json)
            }
            "disassemble" => {
                let count = args::opt_count(a, "count")?.unwrap_or(1);
                if count == 0 || count > MAX_DISASSEMBLE {
                    return Err(err("bad-request", format!("count: 1 to {MAX_DISASSEMBLE}")));
                }
                let mut ea = args::opt_u64(a, "ea")?;
                let mut out = Vec::new();
                for _ in 0..count {
                    let Reply::Instruction(i) = self.send(conn, Command::Instruction { ea })? else { return Err(err("bad-request", "no instruction")) };
                    ea = Some(i.ea.wrapping_add(4));
                    out.push(Value::Object(instruction_json(&i)));
                }
                Ok(Object::new().with("instructions", Value::Array(out)))
            }
            "break.add" => {
                let given = (args::opt_u64(a, "ea")?, args::opt_u64(a, "real")?, args::opt_str(a, "object")?, args::opt_str(a, "symbol")?, args::opt_str(a, "target")?);
                let target = match given {
                    (Some(ea), None, None, None, None) => BreakpointTarget::Effective(ea),
                    (None, Some(real), None, None, None) => BreakpointTarget::Real(real),
                    (None, None, Some(object), None, None) => BreakpointTarget::ObjectOffset { object: object.to_string(), offset: args::opt_u64(a, "offset")?.unwrap_or(0) },
                    (None, None, None, Some(symbol), None) => BreakpointTarget::Symbol(symbol.to_string()),
                    (None, None, None, None, Some(t)) => families::symbols::parse_target(t).map_err(|e| err("bad-request", e))?,
                    _ => return Err(err("bad-request", "break.add: one of ea, real, object (with offset), symbol or target")),
                };
                let condition = args::opt_str(a, "condition")?.map(|c| families::conditions::parse_condition(c).map_err(|e| err("bad-request", e))).transpose()?;
                let enabled = match a.get("enabled") {
                    Some(Value::Bool(b)) => *b,
                    _ => !args::flag(a, "disabled")?,
                };
                let spec = BreakpointSpec { target, condition, temporary: args::flag(a, "temporary")?, enabled };
                self.send(conn, Command::BreakAdd(spec)).map(reply_json)
            }
            "break.remove" => self.send(conn, Command::BreakRemove(breakpoint_id(a)?)).map(reply_json),
            "break.enable" => {
                let enabled = a.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                self.send(conn, Command::BreakEnable { id: breakpoint_id(a)?, enabled }).map(reply_json)
            }
            "break.disable" => self.send(conn, Command::BreakEnable { id: breakpoint_id(a)?, enabled: false }).map(reply_json),
            "break.list" => self.send(conn, Command::BreakList).map(reply_json),
            _ => match families::from_op(op, a) {
                Some(cmd) => self.send(conn, Command::Family(cmd?)).map(reply_json),
                None if FAMILY_OPS.contains(&op) => Err(err("unsupported", format!("{op}: its family is not in this build"))),
                None => Err(err("bad-request", format!("no op {op:?}"))),
            },
        }
    }

    /// Whether the endpoint holds an attachment.
    fn attached(&self) -> bool {
        lock(&self.client).is_some()
    }

    fn attach(&self, conn: u64, a: &Object, alive: &dyn Fn() -> bool) -> Result<Object, DebugError> {
        let pause = args::flag(a, "pause")?;
        let take_over = args::flag(a, "take_over")?;
        let name = args::opt_str(a, "client")?.unwrap_or("native").to_string();
        let timeout = seconds(a)?;
        let taken_from = {
            let mut h = lock(&self.holder);
            let other = h.filter(|other| *other != conn);
            if other.is_some() && !take_over {
                return Err(err("busy", "another connection controls the endpoint's attachment; one at a time (attach with take_over to take it from a client that has gone)"));
            }
            *h = Some(conn);
            other
        };
        let again = self.attached();
        if !again {
            self.attach_new(conn, &name, pause, timeout, alive)?;
        }
        let mut o = Object::new().with("attached", true).with("again", again).with("client", self.handle().controller());
        if taken_from.is_some() {
            o.set("taken_over", true);
        }
        if pause && again && !matches!(self.handle().state(), DebugState::Paused(_)) {
            let epoch = self.handle().epoch();
            self.handle().interrupt();
            self.wait_after(epoch, timeout, alive)?;
        }
        o.set("state", self.handle().state().name());
        if matches!(self.handle().state(), DebugState::Paused(_)) {
            o.set("stop", self.handle().last_stop().map(|s| Value::Object(s.to_json())));
        } else if pause {
            // answered with no pause: between IPLs, where it waits for the next IPL
            o.set("pause_pending", true);
        }
        Ok(o)
    }

    /// A new attachment for `conn`: the attach is posted and its answer waited for no longer
    /// than `timeout`, the connection and the run last -- an attach that pauses is answered at
    /// the pause, which an IPL's end puts off to the next IPL's first instruction.  Attached but
    /// not yet paused when the wait ends: the attachment is kept, the pause stays asked.
    fn attach_new(&self, conn: u64, name: &str, pause: bool, timeout: Option<Duration>, alive: &dyn Fn() -> bool) -> Result<(), DebugError> {
        let (client, rx) = self.handle().attach_posted(name, pause).map_err(|e| {
            self.gone(conn);
            e
        })?;
        let end = timeout.map(|t| Instant::now() + t);
        let ended = loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(_)) => {
                    *lock(&self.client) = Some(shared(client));
                    return Ok(());
                }
                Ok(Err(e)) => {
                    client.refused();
                    self.gone(conn);
                    return Err(e);
                }
                Err(RecvTimeoutError::Disconnected) => break err("gone", "the run ended before the attach was answered"),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.handle().gone() || self.closing.load(Ordering::Relaxed) {
                break err("gone", "the run ended before the attach was answered");
            }
            if !alive() {
                *lock(&self.client) = Some(shared(client));
                return Err(err("gone", "the connection closed; the attachment stays, the pause asked"));
            }
            if end.is_some_and(|e| Instant::now() >= e) {
                *lock(&self.client) = Some(shared(client));
                return Err(err("timeout", "attached, but the machine did not pause in time; the pause stays asked"));
            }
        };
        client.refused();
        self.gone(conn);
        Err(ended)
    }

    fn status(&self, conn: u64) -> Result<Object, DebugError> {
        // through the attachment when this connection may use it, else as the board stands
        let mine = lock(&self.holder).map_or(true, |h| h == conn);
        let client = if mine { lock(&self.client).clone() } else { None };
        if let Some(c) = client {
            return send_by(&c, Command::Status, None).map(reply_json);
        }
        let state = self.handle().state();
        let mut s = Object::new().with("state", state.name()).with("client", self.handle().controller()).with("access", self.handle().access().name());
        if let DebugState::Paused(reason) = &state {
            s.set("reason", reason.name());
            if let Some(rec) = self.handle().last_stop() {
                s.set("step", rec.step);
                s.set("pc", hex(rec.pc));
            }
        }
        Ok(Object::new().with("status", s))
    }

    /// The record of the pause the machine stands at, as the board has it.
    fn stop_json(&self) -> Object {
        Object::new().with("stop", self.handle().last_stop().map(|s| Value::Object(s.to_json())))
    }

    /// Wait for a pause after pause number `after`, at most `timeout`.
    fn wait_after(&self, after: u64, timeout: Option<Duration>, alive: &dyn Fn() -> bool) -> Result<StopRecord, DebugError> {
        let end = timeout.map(|t| Instant::now() + t);
        loop {
            if let Some((_, rec)) = self.handle().wait_stop(after, Duration::from_millis(100)) {
                return Ok(rec);
            }
            if self.handle().gone() || self.closing.load(Ordering::Relaxed) {
                return Err(err("gone", "the run ended before the machine paused"));
            }
            if !alive() {
                return Err(err("gone", "the connection closed"));
            }
            if end.is_some_and(|e| Instant::now() >= e) {
                return Err(err("timeout", "the machine did not pause in time; it runs on"));
            }
        }
    }

    fn step(&self, conn: u64, a: &Object, alive: &dyn Fn() -> bool) -> Result<Object, DebugError> {
        let count = args::opt_count(a, "count")?.unwrap_or(1);
        if count == 0 {
            return Err(err("bad-request", "count: at least 1"));
        }
        let (until_return, trace) = (args::flag(a, "until_return")?, args::flag(a, "trace")?);
        if until_return {
            return self.until_return(conn, seconds(a)?, alive);
        }
        if !trace {
            return self.send(conn, Command::Step { count }).map(reply_json);
        }
        if count > MAX_TRACE {
            return Err(err("bad-request", format!("count: at most {MAX_TRACE} with trace")));
        }
        let from = match self.send(conn, Command::StopRecord)? {
            Reply::Stopped(r) => r,
            other => return Err(err("bad-request", format!("no stop record: {other:?}"))),
        };
        let mut trace = Vec::new();
        let mut last = from.clone();
        for _ in 0..count {
            let Reply::Stopped(rec) = self.send(conn, Command::Step { count: 1 })? else { return Err(err("bad-request", "a step answered no record")) };
            let done = rec.reason != PauseReason::SingleStep;
            trace.push(Value::Object(rec.to_json()));
            last = rec;
            if done || !alive() {
                break;
            }
        }
        Ok(Object::new().with("stop", last.to_json()).with("from", from.to_json()).with("trace", Value::Array(trace)))
    }

    /// Run until the function the machine is in returns: a temporary breakpoint at the link
    /// register's address, taken only with the stack pointer (r1) back at least where it is now.
    fn until_return(&self, conn: u64, timeout: Option<Duration>, alive: &dyn Fn() -> bool) -> Result<Object, DebugError> {
        let Reply::Registers(regs) = self.send(conn, Command::ReadRegisters(vec![Register::Lr, Register::Gpr(1)]))? else { return Err(err("bad-request", "no registers")) };
        let (lr, sp) = (regs[0].1, regs[1].1);
        let spec = BreakpointSpec {
            condition: Some(Condition::Register { register: Register::Gpr(1), compare: Compare::Ge, value: sp }),
            temporary: true,
            ..BreakpointSpec::at(BreakpointTarget::Effective(lr))
        };
        let Reply::Breakpoint(b) = self.send(conn, Command::BreakAdd(spec))? else { return Err(err("bad-request", "no breakpoint")) };
        let epoch = self.handle().epoch();
        let ran = self.send(conn, Command::Continue).and_then(|_| self.wait_after(epoch, timeout, alive));
        if let Ok(c) = self.control(conn) {
            // gone already when it was the pause's (a temporary breakpoint is)
            let _ = send_by(&c, Command::BreakRemove(b.id), Some(Duration::from_secs(5)));
        }
        let rec = ran?;
        let returned = rec.reason == PauseReason::Breakpoint(b.id);
        Ok(stop_object(rec).with("until_return", Object::new().with("returned", returned).with("to", hex(lr)).with("sp", hex(sp))))
    }
}

fn breakpoint_id(a: &Object) -> Result<u32, DebugError> {
    match a.get("breakpoint").map(|v| args::count_of("breakpoint", v)) {
        Some(Ok(n)) if n <= u64::from(u32::MAX) => Ok(n as u32),
        _ => Err(err("bad-request", "breakpoint: a breakpoint's number")),
    }
}

/// `timeout`: seconds, an integer or a fraction, at least 0 and one a duration holds; none when
/// not given.
fn seconds(a: &Object) -> Result<Option<Duration>, DebugError> {
    match a.get("timeout") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().and_then(|s| Duration::try_from_secs_f64(s).ok()).map(Some).ok_or_else(|| err("bad-request", "timeout: seconds, 0 or more")),
    }
}

fn stop_object(rec: StopRecord) -> Object {
    Object::new().with("stop", rec.to_json())
}

pub fn instruction_json(i: &InstructionInfo) -> Object {
    Object::new()
        .with("ea", hex(i.ea))
        .with("real", i.real.map(|r| format!("{r:08x}")))
        .with("word", i.word.map(|w| format!("{w:08x}")))
        .with("disassembly", i.disassembly.clone())
}

/// A reply's members in the answer.
pub fn reply_json(r: Reply) -> Object {
    match r {
        Reply::Done => Object::new(),
        Reply::Status(s) => Object::new().with("status", s.to_json()),
        Reply::Stopped(rec) => stop_object(rec),
        Reply::Running => Object::new().with("state", "running"),
        Reply::Registers(v) => {
            let mut regs = Object::new();
            for (r, x) in v {
                regs.set(&r.to_string(), hex(x));
            }
            Object::new().with("registers", regs)
        }
        Reply::Bytes(b) => Object::new().with("bytes", args::hex_bytes(&b)),
        Reply::Translation { ea, forced, real } => Object::new().with("ea", hex(ea)).with("forced", forced).with("real", real.map(hex)),
        Reply::Instruction(i) => Object::new().with("instruction", instruction_json(&i)),
        Reply::Breakpoint(b) => Object::new().with("breakpoint", b.to_json()),
        Reply::Breakpoints(v) => Object::new().with("breakpoints", Value::Array(v.iter().map(|b| Value::Object(b.to_json())).collect())),
        Reply::Value(Value::Object(o)) => o,
        Reply::Value(v) => Object::new().with("value", v),
    }
}
