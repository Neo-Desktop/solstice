//! The debugger's symbol manifests and the object-relative resolution of its targets: the
//! commands that load and list manifests, and where an object, a label or a function is now.
//!
//! A manifest (`solstice-debug-symbols-v1`) names one object, as the placement names it, and
//! its labels as offsets in it (a JSON integer, or a hex string, `0x` optional):
//!
//! ```json
//! {"schema": "solstice-debug-symbols-v1", "object": "OBJ", "labels": {"handler": "0x200"}}
//! ```
//!
//! A target that names an object or a symbol resolves through the image placed in this IPL
//! ([`locate`]): the object's real base from the placement, plus the offset, and every effective
//! address the instruction placed there executes under (the placed copy's execution forms,
//! [`solstice_media::symbols::PlacedSymbols::real_forms`]).  A breakpoint is armed at those
//! effective addresses, so it follows the code through paging and relocation without being
//! resolved again; where the image gives no form (no function table covers the address), it is
//! armed at the real address.  Every breakpoint is resolved again at each IPL (the objects are
//! placed again), after a manifest is loaded or unloaded, at `symbols.rearm` and after a
//! checkpoint is restored (`Cx::rearm_breakpoints`).  A symbol is, in this order: a manifest's
//! label (`label`, `label+0x10`), a placed object (`OBJ+0x200`), or a function of the placed
//! image by the name its traceback record gives (`name`, `name+0x10`).

use std::collections::BTreeMap;

use solstice_environment::Environment;
use solstice_formats::json::{self, Object, Value};
use solstice_machine_ppcas::machine::Machine;
use solstice_machine_ppcas::PowerPcMachine;

use crate::debug::{hex, numbers, BreakpointTarget, Cx, DebugError, Reply, SiteAddr};

/// The schema a manifest names.
pub const SCHEMA: &str = "solstice-debug-symbols-v1";

/// One loaded manifest: an object's labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub object: String,
    /// label -> offset in the object.
    pub labels: BTreeMap<String, u64>,
    /// The SHA-256 of the manifest's text as loaded.
    pub sha256: String,
    /// Where it was loaded from, as the client named it.
    pub source: String,
}

/// A name a manifest gives: no '+', ':' or white space (they separate a target's parts).
fn plain_name(s: &str) -> bool {
    !s.is_empty() && !s.contains(['+', ':']) && !s.contains(char::is_whitespace)
}

impl Manifest {
    /// Read a manifest's text; `source` names it in the refusals.
    pub fn parse(source: &str, text: &str) -> Result<Manifest, String> {
        let doc = json::parse(text).map_err(|e| format!("{source}: not JSON: {e}"))?;
        let o = doc.as_object().ok_or_else(|| format!("{source}: a manifest is a JSON object"))?;
        match o.get("schema").and_then(Value::as_str) {
            Some(SCHEMA) => {}
            Some(other) => return Err(format!("{source}: schema {other:?}, not {SCHEMA:?}")),
            None => return Err(format!("{source}: no \"schema\" (it is {SCHEMA:?})")),
        }
        let object = o.get("object").and_then(Value::as_str).map(str::trim).unwrap_or_default();
        if !plain_name(object) {
            return Err(format!("{source}: \"object\" is the placed object's name, without '+', ':' or spaces"));
        }
        let labels_v = o.get("labels").and_then(Value::as_object).ok_or_else(|| format!("{source}: \"labels\" is an object of label -> offset"))?;
        let mut labels = BTreeMap::new();
        for (name, v) in labels_v.iter() {
            if !plain_name(name) {
                return Err(format!("{source}: label {name:?}: a label has no '+', ':' or spaces"));
            }
            let off = match v {
                Value::String(s) => numbers::address(s),
                Value::Int(i) if *i >= 0 => Some(*i as u64),
                _ => None,
            }
            .ok_or_else(|| format!("{source}: label {name}: the offset is a number or a hex string, not {}", v.dump()))?;
            labels.insert(name.to_string(), off);
        }
        Ok(Manifest { object: object.to_string(), labels, sha256: solstice_formats::sha256::hex_digest(text.as_bytes()), source: source.to_string() })
    }

    pub fn to_json(&self) -> Object {
        let mut labels = Object::new();
        for (k, v) in &self.labels {
            labels.set(k, format!("{v:#x}"));
        }
        Object::new()
            .with("object", self.object.as_str())
            .with("source", self.source.as_str())
            .with("sha256", self.sha256.as_str())
            .with("labels", labels)
    }
}

/// The manifests loaded, one per object (a later one for the same object replaces it).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifests {
    by_object: BTreeMap<String, Manifest>,
}

impl Manifests {
    /// Keep `m`; the manifest it replaces, if any.
    pub fn load(&mut self, m: Manifest) -> Option<Manifest> {
        self.by_object.insert(m.object.to_ascii_uppercase(), m)
    }

    pub fn unload(&mut self, object: &str) -> Option<Manifest> {
        self.by_object.remove(&object.to_ascii_uppercase())
    }

    pub fn iter(&self) -> impl Iterator<Item = &Manifest> {
        self.by_object.values()
    }

    pub fn is_empty(&self) -> bool {
        self.by_object.is_empty()
    }

    /// The object and offset of label `name`; an error when two manifests both have it.
    pub fn label(&self, name: &str) -> Result<Option<(String, u64)>, String> {
        let hits: Vec<(&str, u64)> = self.by_object.values().filter_map(|m| m.labels.get(name).map(|o| (m.object.as_str(), *o))).collect();
        match hits.as_slice() {
            [] => Ok(None),
            [(obj, off)] => Ok(Some((obj.to_string(), *off))),
            more => Err(format!(
                "label {name} is in {} manifests ({}); name it by its object (OBJ+0x...)",
                more.len(),
                more.iter().map(|(o, _)| *o).collect::<Vec<_>>().join(", ")
            )),
        }
    }

    /// The label at or nearest before `offset` in `object`: `label` or `label+0x..`.
    pub fn name_at(&self, object: &str, offset: u64) -> Option<String> {
        let m = self.by_object.get(&object.to_ascii_uppercase())?;
        let (name, at) = m.labels.iter().filter(|(_, o)| **o <= offset).max_by_key(|(_, o)| **o)?;
        Some(if *at == offset { name.clone() } else { format!("{name}+{:#x}", offset - at) })
    }
}

/// A target as a client writes it: `0x..` (or `ea:..`) an effective address, `real:..` a
/// real one, `object:OBJ+..` an object and offset, anything else a symbol.  The addresses and
/// offsets are hex, `0x` optional ([`numbers`]); a word that begins with a digit is an
/// effective address, any other a symbol (`ea:` names an address that begins with a letter).
/// A word that begins with a digit and has an offset (`ID+off`) is a numeric object id: it
/// names a placed object or is refused ([`numeric_object`]), never an address sum.
pub fn parse_target(text: &str) -> Result<BreakpointTarget, String> {
    let t = text.trim();
    let number = |s: &str| numbers::address(s).ok_or_else(|| format!("{text:?}: {s:?} is not a number"));
    if let Some(rest) = t.strip_prefix("ea:") {
        return Ok(BreakpointTarget::Effective(number(rest)?));
    }
    if let Some(rest) = t.strip_prefix("real:") {
        return Ok(BreakpointTarget::Real(number(rest)?));
    }
    if let Some(rest) = t.strip_prefix("object:") {
        let (object, off) = rest.split_once('+').unwrap_or((rest, "0"));
        if !plain_name(object.trim()) {
            return Err(format!("{text:?}: no object named"));
        }
        return Ok(BreakpointTarget::ObjectOffset { object: object.trim().to_string(), offset: number(off)? });
    }
    if t.is_empty() {
        return Err("an empty target".to_string());
    }
    if t.starts_with(|c: char| c.is_ascii_digit()) {
        if let Some((id, off)) = t.split_once('+') {
            if !plain_name(id.trim()) {
                return Err(format!("{text:?}: no object named"));
            }
            number(off)?;
            return Ok(BreakpointTarget::Symbol(format!("{}+{}", id.trim(), off.trim())));
        }
        return Ok(BreakpointTarget::Effective(number(t)?));
    }
    Ok(BreakpointTarget::Symbol(t.to_string()))
}

/// Whether `target` is a bare `ID+off` whose id begins with a digit: it resolves only as an
/// object placed under that id, and is refused (not kept pending) when none is.
pub fn numeric_object(target: &BreakpointTarget) -> bool {
    matches!(target, BreakpointTarget::Symbol(s) if s.starts_with(|c: char| c.is_ascii_digit()) && s.contains('+'))
}

/// Where an object-relative target is in the image placed now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    /// The object and the offset in it (none for a function outside every placed object).
    pub object: Option<(String, u64)>,
    /// The real address it was placed at.
    pub real: u64,
    /// Every effective address the instruction placed there executes under (empty: the image
    /// gives none, and only the real address names it).
    pub forms: Vec<u64>,
}

/// The placed object called `name`: (its name as placed, real base, size).  The name is the one
/// the load source's directory gives the object (its placement id); matched without regard to
/// case.  An image places each object the load table names once, so there is normally one; a
/// directory that named a name twice (two load-table entries, or two copies for it) is reported
/// as ambiguous by [`placed_object`] rather than guessed.  The object named is the one the
/// current IPL placed under the name.
fn placed_object<'e>(env: &'e Environment, name: &str) -> Result<(&'e str, u64, u64), String> {
    let mut hits = env.placement.objects.iter().filter(|(id, ..)| id.eq_ignore_ascii_case(name));
    let first = hits.next().ok_or_else(|| {
        format!("no object {name} is placed in this IPL ({} placed)", env.placement.objects.len())
    })?;
    if hits.next().is_some() {
        let all: Vec<String> = env
            .placement
            .objects
            .iter()
            .filter(|(id, ..)| id.eq_ignore_ascii_case(name))
            .map(|(id, base, size, _)| format!("{id} at real {base:#x} ({size:#x} bytes)"))
            .collect();
        return Err(format!("object {name} is placed {} times ({}); name it by its real base (real:0x..)", all.len(), all.join(", ")));
    }
    Ok((first.0.as_str(), first.1, first.2))
}

/// The placed object holding real `real`, and the offset in it.
pub fn object_of_real(env: &Environment, real: u64) -> Option<(String, u64)> {
    env.placement.objects.iter().find(|(_, base, size, _)| *base <= real && real < base + size).map(|(id, base, ..)| (id.clone(), real - base))
}

/// Where an object-relative or symbol target is now, in the image `env` placed (none between
/// IPLs).  Effective and real targets are not object-relative: `Err`.
pub fn locate(target: &BreakpointTarget, names: &Manifests, env: Option<&Environment>) -> Result<Located, String> {
    let env = env.ok_or_else(|| format!("{target}: no image is placed (the processor has no power)"))?;
    match target {
        BreakpointTarget::ObjectOffset { object, offset } => {
            let (name, base, size) = placed_object(env, object).map_err(|e| format!("{target}: {e}"))?;
            if *offset >= size {
                return Err(format!("{target}: the offset is past the object's end ({size:#x} bytes)"));
            }
            let real = base + offset;
            let forms = env.symbols.as_ref().map(|s| s.real_forms(real)).unwrap_or_default();
            Ok(Located { object: Some((name.to_string(), *offset)), real, forms })
        }
        BreakpointTarget::Symbol(spec) => {
            let (base, off) = match spec.split_once('+') {
                Some((b, o)) => (b.trim(), numbers::address(o).ok_or_else(|| format!("{spec}: {o:?} is not an offset"))?),
                None => (spec.trim(), 0),
            };
            if numeric_object(target) {
                // a numeric id names a placed object or nothing (never a label, a function, an address)
                return match placed_object(env, base) {
                    Ok(_) => locate(&BreakpointTarget::ObjectOffset { object: base.to_string(), offset: off }, names, Some(env)),
                    Err(e) => Err(format!("{spec}: {e}; a bare ID+off names a placed object only (an address: ea:ADDR; an object not placed yet: object:ID+off)")),
                };
            }
            if let Some((object, at)) = names.label(base)? {
                let offset = at.checked_add(off).ok_or_else(|| format!("{spec}: the offset {off:#x} carries past the end of the address space"))?;
                return locate(&BreakpointTarget::ObjectOffset { object, offset }, names, Some(env));
            }
            match placed_object(env, base) {
                // a placed object of that name (or an ambiguous one: reported, not guessed past)
                Ok(_) => return locate(&BreakpointTarget::ObjectOffset { object: base.to_string(), offset: off }, names, Some(env)),
                Err(e) if e.contains("is placed") && e.contains("times") => return Err(format!("{spec}: {e}")),
                Err(_) => {}
            }
            if let Some((real, forms)) = env.symbols.as_ref().and_then(|s| s.forms(spec)) {
                return Ok(Located { object: object_of_real(env, real), real, forms });
            }
            Err(format!("{spec}: no label of a loaded manifest, no placed object and no function of the placed image is called {base}"))
        }
        other => Err(format!("{other}: not an object-relative target")),
    }
}

/// Where an object-relative or symbol target is armed now: every effective form of its
/// instruction, or its real address when the image gives none.  `Err` keeps the breakpoint
/// pending, with the reason.  Called whenever the breakpoints are armed again: each IPL, after a
/// manifest is loaded, `Cx::rearm_breakpoints`.
pub(crate) fn resolve(target: &BreakpointTarget, names: &Manifests, env: Option<&Environment>, _m: Option<&Machine>) -> Result<Vec<SiteAddr>, String> {
    let at = locate(target, names, env)?;
    Ok(if at.forms.is_empty() { vec![SiteAddr::Real(at.real)] } else { at.forms.into_iter().map(SiteAddr::Effective).collect() })
}

/// The object and offset of the instruction at effective address `ea` (fetched from `real`):
/// through the placed copy's own forms of `ea` -- never by a frame the system may since have
/// given to other code -- or, where no form names it, by the frame in real mode.
pub fn object_at(env: &Environment, ea: u64, real: Option<u64>) -> Option<(String, u64)> {
    let by_form = env.symbols.as_ref().and_then(|s| s.real_of_ea(ea));
    let r = by_form.or_else(|| real.filter(|r| ea & 0x0FFF_FFFF_FFFF_FFFF == *r))?;
    object_of_real(env, r)
}

/// The family's commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Load a manifest's text; `source` names it (a file's path) in the trace.
    Load { source: String, text: String },
    /// Forget the manifest of an object.
    Unload { object: String },
    List,
    /// Where a target is now: its object and offset, its real address, its effective forms
    /// and what each translates to now.
    Lookup(BreakpointTarget),
    /// Resolve and arm every breakpoint again now (a client that knows a mapping changed).
    Rearm,
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::Load { .. } => "symbols.load",
            Command::Unload { .. } => "symbols.unload",
            Command::List => "symbols.list",
            Command::Lookup(_) => "symbols.lookup",
            Command::Rearm => "symbols.rearm",
        }
    }

    /// Whether the command is answered while the machine runs: all of them.
    pub fn answered_running(&self) -> bool {
        true
    }

    /// A request of the native API by its `name` and arguments (`source` and `text`; `object`;
    /// `target`).  `None` when `name` is not this family's.
    pub fn from_request(name: &str, args: &Object) -> Option<Result<Command, String>> {
        let text = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("{name}: \"{k}\" is required"));
        Some(match name {
            "symbols.load" => text("text").map(|t| Command::Load { source: text("source").unwrap_or_else(|_| "(client)".to_string()), text: t }),
            "symbols.unload" => text("object").map(|object| Command::Unload { object }),
            "symbols.list" => Ok(Command::List),
            "symbols.lookup" => text("target").and_then(|t| parse_target(&t)).map(Command::Lookup),
            "symbols.rearm" => Ok(Command::Rearm),
            _ => return None,
        })
    }
}

/// (armed, pending) breakpoints, for a reply.
fn armed_counts(cx: &Cx<'_, '_>) -> (u64, u64) {
    let t = &cx.dbg.breakpoints.table;
    let armed = t.values().filter(|b| !b.sites.is_empty()).count() as u64;
    (armed, t.len() as u64 - armed)
}

/// Perform `cmd` on the emulation thread.
pub(crate) fn execute(cmd: Command, cx: &mut Cx<'_, '_>) -> Result<Reply, DebugError> {
    match cmd {
        Command::Load { source, text } => {
            let m = Manifest::parse(&source, &text).map_err(|e| DebugError::new("bad-request", e))?;
            let out = m.to_json();
            let line = format!("symbols.load {source}: object {}, {} label(s), sha256 {}", m.object, m.labels.len(), m.sha256);
            let replaced = cx.dbg.breakpoints.names.load(m).is_some();
            cx.say(&format!("{line}{}", if replaced { " (replaces the object's manifest)" } else { "" }));
            cx.rearm_breakpoints();
            let (armed, pending) = armed_counts(cx);
            Ok(Reply::Value(out.with("replaced", replaced).with("armed", armed).with("pending", pending).into()))
        }
        Command::Unload { object } => {
            let m = cx.dbg.breakpoints.names.unload(&object).ok_or_else(|| DebugError::new("bad-request", format!("no manifest of object {object} is loaded")))?;
            cx.say(&format!("symbols.unload {} (sha256 {})", m.object, m.sha256));
            cx.rearm_breakpoints();
            let (armed, pending) = armed_counts(cx);
            Ok(Reply::Value(m.to_json().with("armed", armed).with("pending", pending).into()))
        }
        Command::List => Ok(Reply::Value(Value::Array(cx.dbg.breakpoints.names.iter().map(|m| m.to_json().into()).collect()))),
        Command::Lookup(target) => {
            let env = cx.sys.as_deref().map(|s| &s.environment);
            let m = cx.m.as_deref();
            let mut o = Object::new().with("target", target.to_string());
            match &target {
                BreakpointTarget::Effective(ea) => {
                    let real = m.and_then(|m| m.translate(*ea, false));
                    let at = env.and_then(|e| object_at(e, *ea, real));
                    o.set("object", at.as_ref().map(|(n, _)| n.clone()));
                    o.set("offset", at.as_ref().map(|(_, off)| hex(*off)));
                    o.set("real", real.map(hex));
                }
                BreakpointTarget::Real(r) => {
                    let at = env.and_then(|e| object_of_real(e, *r));
                    o.set("object", at.as_ref().map(|(n, _)| n.clone()));
                    o.set("offset", at.as_ref().map(|(_, off)| hex(*off)));
                    o.set("real", hex(*r));
                }
                _ => {
                    let at = locate(&target, &cx.dbg.breakpoints.names, env).map_err(|e| DebugError::new("unmapped", e))?;
                    o.set("object", at.object.as_ref().map(|(n, _)| n.clone()));
                    o.set("offset", at.object.as_ref().map(|(_, off)| hex(*off)));
                    o.set("placed_real", hex(at.real));
                    let forms: Vec<Value> =
                        at.forms.iter().map(|f| Object::new().with("ea", hex(*f)).with("real", m.and_then(|m| m.translate(*f, false)).map(hex)).into()).collect();
                    o.set("forms", Value::Array(forms));
                }
            }
            Ok(Reply::Value(o.into()))
        }
        Command::Rearm => {
            cx.rearm_breakpoints();
            let (armed, pending) = armed_counts(cx);
            cx.say(&format!("symbols.rearm: {armed} breakpoint(s) armed, {pending} pending"));
            Ok(Reply::Value(Object::new().with("armed", armed).with("pending", pending).into()))
        }
    }
}

#[cfg(test)]
#[path = "symbols_tests.rs"]
mod tests;
