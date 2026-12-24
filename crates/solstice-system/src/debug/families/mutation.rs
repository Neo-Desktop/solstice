//! The debugger's writes (`[debug] access = "write"`): registers, memory by effective or real address or
//! by object and symbol, and named patches -- guarded, all or nothing, audited.
//!
//! Every write needs the run's write access and a paused machine.  A memory write resolves
//! every page of its range first and reads what is there; it writes nothing unless every page
//! translates and is storage, and unless the guard holds (the expected old bytes, or their
//! SHA-256).  The bytes go in as a host write under the debugger's own source (the tag store's
//! provenance: [`solstice_processor::loss::DEBUGGER`]), which clears the tags they cover; the
//! translation cache is then flushed, which drops the processor's cached code page with it (the
//! page holds a translation only, keyed by the cache's generation: every instruction is still
//! fetched from storage, so a patched instruction is the one that executes, even the one a
//! breakpoint's pause stands at).  Every write is a line in the trace (`DEBUG| MUTATION step N:
//! ...`, with the address space, the address, the old and the new bytes), an entry of the run's
//! audit, and taints the run (`Cx::mutated`): the STOP block, the snapshots' manifests and the
//! problem package say so.
//!
//! A patch is a named write whose old bytes are kept for its undo.  Its guard is required
//! unless the client says it is unguarded.  At an IPL every applied patch is checked where it
//! was written: it is kept when its bytes are still there, else it is no longer applied; a
//! patch made with `reapply` is then applied again where its target resolves in the new IPL
//! (an object placed again), guarded by the old bytes it replaced.

use std::collections::BTreeMap;
use std::path::Path;

use solstice_formats::json::{Object, Value};
use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_machine_ppcas::PowerPcMachine;

use super::conditions::hex_bytes;
use super::symbols::{locate, parse_target};
use crate::debug::{hex, numbers, BreakpointTarget, Cx, DebugAccess, DebugError, Reply, READ_MAX};

/// What a memory write must find before it writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Guard {
    /// Nothing: whatever is there is replaced.
    None,
    /// These bytes, as long as the write.
    Bytes(Vec<u8>),
    /// Bytes whose SHA-256 is this (64 hex digits).
    Sha256(String),
}

impl Guard {
    fn name(&self) -> &'static str {
        match self {
            Guard::None => "none",
            Guard::Bytes(_) => "bytes",
            Guard::Sha256(_) => "sha256",
        }
    }

    /// Whether `old` is what the guard expects; why not.
    fn check(&self, old: &[u8]) -> Result<(), String> {
        match self {
            Guard::None => Ok(()),
            Guard::Bytes(want) if want.as_slice() == old => Ok(()),
            Guard::Bytes(want) => Err(format!("expected {}, found {}", shown(want), shown(old))),
            Guard::Sha256(want) => {
                let got = solstice_formats::sha256::hex_digest(old);
                if got.eq_ignore_ascii_case(want) {
                    Ok(())
                } else {
                    Err(format!("expected sha256 {want}, found {got} ({})", shown(old)))
                }
            }
        }
    }

    /// A guard as a request gives it: `expect` (hex bytes) or `expect_sha256`.
    fn from_args(args: &Object) -> Result<Guard, String> {
        match (args.get("expect").and_then(Value::as_str), args.get("expect_sha256").and_then(Value::as_str)) {
            (Some(_), Some(_)) => Err("\"expect\" and \"expect_sha256\": one guard".to_string()),
            (Some(b), None) => bytes_arg(b).map(Guard::Bytes),
            (None, Some(h)) => Ok(Guard::Sha256(h.to_string())),
            (None, None) => Ok(Guard::None),
        }
    }
}

/// Bytes in hex as a request gives them (`0x` optional).
fn bytes_arg(s: &str) -> Result<Vec<u8>, String> {
    let t = s.trim();
    hex_bytes(t.strip_prefix("0x").unwrap_or(t)).ok_or_else(|| format!("{s:?} is not bytes in hex"))
}

/// Bytes as the trace and a refusal show them: in full up to 256, else their digest.
fn shown(b: &[u8]) -> String {
    if b.len() <= 256 {
        b.iter().map(|x| format!("{x:02x}")).collect()
    } else {
        format!("({} bytes, sha256 {})", b.len(), solstice_formats::sha256::hex_digest(b))
    }
}

/// A memory write as a client asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteSpec {
    pub target: BreakpointTarget,
    pub data: Vec<u8>,
    pub guard: Guard,
}

/// A patch as a client asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchSpec {
    pub name: String,
    pub target: BreakpointTarget,
    pub data: Vec<u8>,
    pub guard: Guard,
    /// Applied without a guard (refused otherwise).
    pub unguarded: bool,
    /// Applied again where the target resolves after an IPL places the object again.
    pub reapply: bool,
    /// Where the bytes came from (the files' names), for the trace.
    pub source: Option<String>,
}

impl PatchSpec {
    /// A patch of `target` with the new bytes from the file `new`, guarded by the bytes of the
    /// file `expect` or by `sha256` (the client's side of `patch --expect-file F --file G`).
    pub fn from_files(name: &str, target: BreakpointTarget, new: &Path, expect: Option<&Path>, sha256: Option<&str>) -> Result<PatchSpec, String> {
        let read = |p: &Path| std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
        let data = read(new)?;
        let guard = match (expect, sha256) {
            (Some(_), Some(_)) => return Err("an expected file and an expected hash: one guard".to_string()),
            (Some(p), None) => Guard::Bytes(read(p)?),
            (None, Some(h)) => Guard::Sha256(h.to_string()),
            (None, None) => Guard::None,
        };
        let source = match expect {
            Some(e) => format!("{} over {}", new.display(), e.display()),
            None => new.display().to_string(),
        };
        Ok(PatchSpec { name: name.to_string(), target, data, guard, unguarded: false, reapply: false, source: Some(source) })
    }
}

/// A patch the controller keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub spec: PatchSpec,
    pub applied: bool,
    /// Where it was last written: (real, offset in the bytes, length) per page.
    pub parts: Vec<(u64, usize, usize)>,
    /// How the target was reached (`ea 0x..`, `real`).
    pub via: String,
    /// The bytes it replaced.
    pub old: Vec<u8>,
    /// The IPL it was last written in.
    pub ipl: u32,
    /// Why it is not applied, when it is not.
    pub note: Option<String>,
}

impl Patch {
    pub fn to_json(&self) -> Object {
        Object::new()
            .with("name", self.spec.name.as_str())
            .with("target", self.spec.target.to_string())
            .with("length", self.spec.data.len() as u64)
            .with("applied", self.applied)
            .with("via", self.via.as_str())
            .with("real", self.parts.first().map(|p| hex(p.0)))
            .with("guard", if self.spec.unguarded { "unguarded" } else { self.spec.guard.name() })
            .with("reapply", self.spec.reapply)
            .with("ipl", u64::from(self.ipl))
            .with("source", self.spec.source.clone())
            .with("note", self.note.clone())
    }
}

/// The patches by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patches {
    pub table: BTreeMap<String, Patch>,
}

/// The family's commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Set registers, all or none.
    RegistersWrite(Vec<(Register, u64)>),
    MemoryWrite(WriteSpec),
    PatchApply(PatchSpec),
    /// Put back the bytes a patch replaced; refused when its bytes are not there any more
    /// unless `force`.
    PatchUndo { name: String, force: bool },
    PatchList,
    /// The run's taint and every mutation, as the trace recorded them.
    Audit,
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::RegistersWrite(_) => "registers.write",
            Command::MemoryWrite(_) => "memory.write",
            Command::PatchApply(_) => "patch.apply",
            Command::PatchUndo { .. } => "patch.undo",
            Command::PatchList => "patch.list",
            Command::Audit => "audit",
        }
    }

    /// Whether the command is answered while the machine runs: the lists only.
    pub fn answered_running(&self) -> bool {
        matches!(self, Command::PatchList | Command::Audit)
    }

    /// A request of the native API by its `name` and arguments.  `registers.write`:
    /// `registers` {name: value}; `memory.write`: `target`, `bytes` (hex), `expect` (hex) or
    /// `expect_sha256`; `patch.apply`: `name`, `target`, `bytes`, a guard or `unguarded`,
    /// `reapply`, `source`; `patch.undo`: `name`, `force`.  `None` when `name` is not this
    /// family's.
    pub fn from_request(name: &str, args: &Object) -> Option<Result<Command, String>> {
        let text = |k: &str| args.get(k).and_then(Value::as_str).ok_or_else(|| format!("{name}: \"{k}\" is required"));
        let flag = |k: &str| args.get(k).and_then(Value::as_bool).unwrap_or(false);
        let number = |v: &Value| match v {
            Value::String(s) => numbers::address(s),
            Value::Int(i) if *i >= 0 => Some(*i as u64),
            _ => None,
        };
        if !["registers.write", "memory.write", "patch.apply", "patch.undo", "patch.list", "audit"].contains(&name) {
            return None;
        }
        Some((|| match name {
            "registers.write" => {
                let regs = args.get("registers").and_then(Value::as_object).ok_or_else(|| format!("{name}: \"registers\" is {{name: value}}"))?;
                let mut out = Vec::new();
                for (r, v) in regs.iter() {
                    let reg: Register = r.parse().map_err(|_| format!("{name}: no register {r:?}"))?;
                    out.push((reg, number(v).ok_or_else(|| format!("{name}: {r}: {} is not a number", v.dump()))?));
                }
                Ok(Command::RegistersWrite(out))
            }
            "memory.write" => Ok(Command::MemoryWrite(WriteSpec {
                target: parse_target(text("target")?)?,
                data: bytes_arg(text("bytes")?)?,
                guard: Guard::from_args(args)?,
            })),
            "patch.apply" => Ok(Command::PatchApply(PatchSpec {
                name: text("name")?.to_string(),
                target: parse_target(text("target")?)?,
                data: bytes_arg(text("bytes")?)?,
                guard: Guard::from_args(args)?,
                unguarded: flag("unguarded"),
                reapply: flag("reapply"),
                source: args.get("source").and_then(Value::as_str).map(str::to_string),
            })),
            "patch.undo" => Ok(Command::PatchUndo { name: text("name")?.to_string(), force: flag("force") }),
            "patch.list" => Ok(Command::PatchList),
            _ => Ok(Command::Audit),
        })())
    }
}

/// A resolved range: (real, offset in the bytes, length) per page, and how it was reached.
struct Span {
    parts: Vec<(u64, usize, usize)>,
    via: String,
}

/// The pages of `[ea, ea + len)` as they translate now, or the first that does not.
fn ea_parts(m: &Machine, ea: u64, len: usize) -> Result<Vec<(u64, usize, usize)>, u64> {
    let mut parts = Vec::new();
    let mut o = 0usize;
    while o < len {
        let pa = ea.wrapping_add(o as u64);
        let take = (len - o).min((0x1000 - (pa & 0xFFF)) as usize);
        parts.push((m.translate(pa, false).ok_or(pa)?, o, take));
        o += take;
    }
    Ok(parts)
}

/// Where `target`'s `len` bytes are now: every page resolved.  An object or a symbol is reached
/// through the first of its instruction's effective forms whose whole range translates now, or
/// at the real address it was placed at when the image gives no form.
fn span(cx: &Cx<'_, '_>, target: &BreakpointTarget, len: usize) -> Result<Span, DebugError> {
    let m = cx.m.as_deref().ok_or_else(|| DebugError::new("no-processor", "the processor has no power"))?;
    let unmapped = |what: String| DebugError::new("unmapped", what);
    match target {
        BreakpointTarget::Effective(ea) => {
            let parts = ea_parts(m, *ea, len).map_err(|pa| unmapped(format!("ea {ea:#x} +{len:#x}: the page at {pa:#x} does not translate; nothing written")))?;
            Ok(Span { parts, via: format!("ea {ea:#x}") })
        }
        BreakpointTarget::Real(r) => Ok(Span { parts: vec![(*r, 0, len)], via: "real".to_string() }),
        other => {
            let env = cx.sys.as_deref().map(|s| &s.environment);
            let at = locate(other, &cx.dbg.breakpoints.names, env).map_err(unmapped)?;
            if at.forms.is_empty() {
                return Ok(Span { parts: vec![(at.real, 0, len)], via: format!("placed real {:#x}", at.real) });
            }
            for f in &at.forms {
                // the first form whose every page translates to storage now
                if let Ok(parts) = ea_parts(m, *f, len) {
                    if parts.iter().all(|(r, _, n)| m.read_real(*r, *n).is_ok()) {
                        return Ok(Span { parts, via: format!("ea {f:#x}") });
                    }
                }
            }
            Err(unmapped(format!("{other}: none of its effective forms translates now for {len:#x} bytes; nothing written")))
        }
    }
}

/// The bytes now at every part, or the first part that is not storage.
fn read_span(m: &Machine, span: &Span) -> Result<Vec<u8>, DebugError> {
    let mut out = Vec::new();
    for (r, _, n) in &span.parts {
        let b = m.read_real(*r, *n).map_err(|e| DebugError::new("unmapped", format!("real {r:#x} +{n:#x}: {}; nothing written", e.message)))?;
        out.extend_from_slice(&b);
    }
    Ok(out)
}

/// Write `data` over every part (each already read back as storage, `old`): a host write under
/// the debugger's source, then the translation cache flushed.  All or nothing: a part refused
/// puts `old` back over the parts written before it.
fn write_span(m: &mut Machine, span: &Span, data: &[u8], old: &[u8]) -> Result<(), DebugError> {
    let source = Some(solstice_processor::loss::DEBUGGER);
    let mut refused = None;
    for (i, (r, o, n)) in span.parts.iter().enumerate() {
        if let Err(e) = m.write_real(*r, &data[*o..*o + *n], source) {
            refused = Some((i, *r, e.message));
            break;
        }
    }
    if let Some((i, r, why)) = &refused {
        for (r, o, n) in &span.parts[..*i] {
            let _ = m.write_real(*r, &old[*o..*o + *n], source);
        }
        m.processor_mut().tlb.flush();
        return Err(DebugError::new("unmapped", format!("real {r:#x}: {why}; nothing written")));
    }
    m.processor_mut().tlb.flush();
    Ok(())
}

fn parts_text(parts: &[(u64, usize, usize)]) -> String {
    parts.iter().map(|(r, _, n)| format!("real {r:#x} +{n:#x}")).collect::<Vec<_>>().join(", ")
}

fn parts_json(parts: &[(u64, usize, usize)]) -> Value {
    Value::Array(parts.iter().map(|(r, o, n)| Object::new().with("real", hex(*r)).with("offset", *o as u64).with("length", *n as u64).into()).collect())
}

fn check_length(len: usize) -> Result<(), DebugError> {
    if len == 0 || len as u64 > READ_MAX {
        return Err(DebugError::new("bad-request", format!("a write is 1 to {READ_MAX} bytes, not {len}")));
    }
    Ok(())
}

/// A guarded write of `data` at `target`: resolved, read, checked, written.  Returns the span
/// and the old bytes.
fn guarded_write(cx: &mut Cx<'_, '_>, target: &BreakpointTarget, data: &[u8], guard: &Guard) -> Result<(Span, Vec<u8>), DebugError> {
    check_length(data.len())?;
    if let Guard::Bytes(b) = guard {
        if b.len() != data.len() {
            return Err(DebugError::new("bad-request", format!("the expected bytes are {} long, the write {}", b.len(), data.len())));
        }
    }
    let span = span(cx, target, data.len())?;
    let m = cx.machine()?;
    let old = read_span(m, &span)?;
    guard.check(&old).map_err(|why| DebugError::new("mismatch", format!("{target} [{}]: {why}; nothing written", span.via)))?;
    write_span(m, &span, data, &old)?;
    Ok((span, old))
}

/// Perform `cmd` on the emulation thread.
pub(crate) fn execute(cmd: Command, cx: &mut Cx<'_, '_>) -> Result<Reply, DebugError> {
    if !cmd.answered_running() {
        cx.dbg.require(DebugAccess::Write, cmd.name())?;
    }
    match cmd {
        Command::RegistersWrite(regs) => registers_write(cx, regs),
        Command::MemoryWrite(w) => {
            let (span, old) = guarded_write(cx, &w.target, &w.data, &w.guard)?;
            cx.mutated(&format!(
                "memory.write {} [{}] {} byte(s) at {}, guard {}: old {} new {}",
                w.target,
                span.via,
                w.data.len(),
                parts_text(&span.parts),
                w.guard.name(),
                shown(&old),
                shown(&w.data)
            ));
            Ok(Reply::Value(
                Object::new()
                    .with("target", w.target.to_string())
                    .with("via", span.via.as_str())
                    .with("parts", parts_json(&span.parts))
                    .with("guard", w.guard.name())
                    .with("old", shown(&old))
                    .with("new", shown(&w.data))
                    .with("tainted", true)
                    .into(),
            ))
        }
        Command::PatchApply(spec) => {
            if spec.name.trim().is_empty() {
                return Err(DebugError::new("bad-request", "patch.apply: a patch has a name"));
            }
            if spec.guard == Guard::None && !spec.unguarded {
                return Err(DebugError::new(
                    "bad-request",
                    format!("patch.apply {}: a patch is guarded by the bytes it replaces (an expected file or hash), or applied unguarded explicitly", spec.name),
                ));
            }
            if cx.dbg.patches.table.get(&spec.name).is_some_and(|p| p.applied) {
                return Err(DebugError::new("bad-request", format!("patch {} is applied; undo it first", spec.name)));
            }
            let (span, old) = guarded_write(cx, &spec.target, &spec.data, &spec.guard)?;
            let ipl = cx.dbg.ipl;
            cx.mutated(&format!(
                "patch.apply {} {} [{}] {} byte(s) at {}, guard {}{}: old {} new {}",
                spec.name,
                spec.target,
                span.via,
                spec.data.len(),
                parts_text(&span.parts),
                if spec.unguarded { "unguarded" } else { spec.guard.name() },
                spec.source.as_ref().map_or(String::new(), |s| format!(", from {s}")),
                shown(&old),
                shown(&spec.data)
            ));
            let patch = Patch { spec, applied: true, parts: span.parts, via: span.via, old, ipl, note: None };
            let out = patch.to_json();
            cx.dbg.patches.table.insert(patch.spec.name.clone(), patch);
            Ok(Reply::Value(out.into()))
        }
        Command::PatchUndo { name, force } => {
            let p = cx.dbg.patches.table.get(&name).cloned().ok_or_else(|| DebugError::new("bad-request", format!("no patch {name}")))?;
            if !p.applied {
                return Err(DebugError::new("bad-request", format!("patch {name} is not applied{}", p.note.as_ref().map_or(String::new(), |n| format!(" ({n})")))));
            }
            let span = Span { parts: p.parts.clone(), via: p.via.clone() };
            let m = cx.machine()?;
            let now = read_span(m, &span)?;
            if now != p.spec.data && !force {
                return Err(DebugError::new("mismatch", format!("patch {name}: its bytes are not there any more (found {}); nothing written (force undoes it anyway)", shown(&now))));
            }
            write_span(m, &span, &p.old, &now)?;
            cx.mutated(&format!("patch.undo {name}{} at {}: old {} new {}", if force { " (forced)" } else { "" }, parts_text(&span.parts), shown(&now), shown(&p.old)));
            // another applied patch the undo wrote over is no longer applied
            let others: Vec<(String, Span, Vec<u8>)> = cx
                .dbg
                .patches
                .table
                .iter()
                .filter(|(n, q)| **n != name && q.applied)
                .map(|(n, q)| (n.clone(), Span { parts: q.parts.clone(), via: q.via.clone() }, q.spec.data.clone()))
                .collect();
            let m = cx.machine()?;
            let over: Vec<String> = others.into_iter().filter(|(_, span, data)| read_span(m, span).map_or(true, |b| b != *data)).map(|(n, ..)| n).collect();
            for n in &over {
                if let Some(q) = cx.dbg.patches.table.get_mut(n) {
                    q.applied = false;
                    q.note = Some(format!("overwritten by the undo of {name}"));
                }
            }
            if !over.is_empty() {
                cx.say(&format!("patch.undo {name}: no longer applied (its bytes overwritten): {}", over.join(", ")));
            }
            let patch = cx.dbg.patches.table.get_mut(&name).expect("kept");
            patch.applied = false;
            patch.note = Some("undone".to_string());
            Ok(Reply::Value(patch.to_json().with("overwritten", Value::Array(over.iter().map(|n| Value::from(n.as_str())).collect())).into()))
        }
        Command::PatchList => Ok(Reply::Value(Value::Array(cx.dbg.patches.table.values().map(|p| p.to_json().into()).collect()))),
        Command::Audit => Ok(Reply::Value(
            Object::new().with("tainted", cx.dbg.tainted.clone()).with("mutations", cx.dbg.audit.iter().map(|l| Value::from(l.as_str())).collect::<Vec<_>>()).into(),
        )),
    }
}

/// Set registers, all or none: each checked as it is written, the ones written before a refusal
/// put back; the PC last (moving it abandons a pending callout's instruction).
fn registers_write(cx: &mut Cx<'_, '_>, regs: Vec<(Register, u64)>) -> Result<Reply, DebugError> {
    if regs.is_empty() {
        return Err(DebugError::new("bad-request", "registers.write: no register named"));
    }
    let mut ordered: Vec<(Register, u64)> = regs.iter().copied().filter(|(r, _)| *r != Register::Pc).collect();
    ordered.extend(regs.iter().copied().filter(|(r, _)| *r == Register::Pc));
    let m = cx.machine()?;
    let mut done: Vec<(Register, u64, u64)> = Vec::new();
    for (r, v) in ordered {
        let old = crate::debug::controller::read_register(m, r);
        if let Err(why) = m.debugger_write(r, v) {
            for (r, old, _) in done.iter().rev() {
                m.write(crate::debug::controller::register_alias(*r), *old);
            }
            return Err(DebugError::new("bad-request", format!("registers.write: {why}; nothing written")));
        }
        done.push((r, old, crate::debug::controller::read_register(m, r)));
    }
    let text: Vec<String> = done.iter().map(|(r, old, new)| format!("{r} {old:#x} -> {new:#x}")).collect();
    cx.mutated(&format!("registers.write {}", text.join(", ")));
    let mut o = Object::new();
    for (r, old, new) in &done {
        o.set(&r.to_string(), Object::new().with("old", hex(*old)).with("new", hex(*new)));
    }
    Ok(Reply::Value(Object::new().with("registers", o).with("tainted", true).into()))
}

/// At an IPL's start (the objects placed again): every applied patch checked where it was
/// written -- kept when its bytes are there, else no longer applied -- and every patch made
/// with `reapply` that is not applied written again where its target resolves now, guarded by
/// the bytes it replaced.
pub(crate) fn on_ipl(cx: &mut Cx<'_, '_>) {
    if cx.dbg.patches.table.is_empty() || cx.m.is_none() {
        return;
    }
    let ipl = cx.dbg.ipl;
    let names: Vec<String> = cx.dbg.patches.table.keys().cloned().collect();
    for name in names {
        let p = cx.dbg.patches.table[&name].clone();
        if p.applied && p.ipl != ipl {
            let span = Span { parts: p.parts.clone(), via: p.via.clone() };
            let still = cx.m.as_deref().and_then(|m| read_span(m, &span).ok()).is_some_and(|b| b == p.spec.data);
            if !still {
                let patch = cx.dbg.patches.table.get_mut(&name).expect("kept");
                patch.applied = false;
                patch.note = Some(format!("IPL {ipl} replaced it"));
                if !p.spec.reapply {
                    cx.say(&format!("patch {name}: not applied in IPL {ipl} (its bytes were replaced); it is not reapplied"));
                }
            }
        }
        let p = cx.dbg.patches.table[&name].clone();
        if p.applied || !p.spec.reapply || p.note.as_deref() == Some("undone") {
            continue;
        }
        match guarded_write(cx, &p.spec.target, &p.spec.data, &Guard::Bytes(p.old.clone())) {
            Ok((span, old)) => {
                cx.mutated(&format!(
                    "patch.reapply {name} {} in IPL {ipl} [{}] at {}: old {} new {}",
                    p.spec.target,
                    span.via,
                    parts_text(&span.parts),
                    shown(&old),
                    shown(&p.spec.data)
                ));
                let patch = cx.dbg.patches.table.get_mut(&name).expect("kept");
                patch.applied = true;
                patch.parts = span.parts;
                patch.via = span.via;
                patch.ipl = ipl;
                patch.note = None;
            }
            Err(e) => {
                cx.say(&format!("patch {name}: not reapplied in IPL {ipl}: {}", e.message));
                if let Some(patch) = cx.dbg.patches.table.get_mut(&name) {
                    patch.note = Some(format!("not reapplied in IPL {ipl}: {}", e.message));
                }
            }
        }
    }
}

/// A checkpoint restored (`checkpoint`): every applied patch checked where it was written --
/// no longer applied when its bytes are not there (the checkpoint was saved before it) -- and
/// the patches made with `reapply` written again as at an IPL.  Returns the patches reapplied.
pub(crate) fn on_restore(cx: &mut Cx<'_, '_>, checkpoint: &str) -> Vec<String> {
    let names: Vec<String> = cx.dbg.patches.table.keys().cloned().collect();
    for name in &names {
        let p = cx.dbg.patches.table[name].clone();
        if !p.applied {
            continue;
        }
        let span = Span { parts: p.parts.clone(), via: p.via.clone() };
        let still = cx.m.as_deref().and_then(|m| read_span(m, &span).ok()).is_some_and(|b| b == p.spec.data);
        if !still {
            let patch = cx.dbg.patches.table.get_mut(name).expect("kept");
            patch.applied = false;
            patch.note = Some(format!("checkpoint {checkpoint} restored without it"));
            if !p.spec.reapply {
                cx.say(&format!("patch {name}: not applied in checkpoint {checkpoint}; it is not reapplied"));
            }
        }
    }
    let before: Vec<String> = names.iter().filter(|n| cx.dbg.patches.table.get(*n).is_some_and(|p| p.applied)).cloned().collect();
    on_ipl(cx);
    names.into_iter().filter(|n| !before.contains(n) && cx.dbg.patches.table.get(n).is_some_and(|p| p.applied)).collect()
}

#[cfg(test)]
#[path = "mutation_tests.rs"]
pub(crate) mod tests;
