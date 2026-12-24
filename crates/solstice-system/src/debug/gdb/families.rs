//! Where GDB's packets and monitor commands reach the backend's command families beyond the
//! core: register and memory writes (the mutation family), data watchpoints and the mapping
//! diagnostics (the watch family), checkpoints, the screen trace.  Each function below is the
//! one place its packet is mapped.

use solstice_machine_ppcas::machine::Register;

use super::conn::{Conn, WatchKind};
use crate::debug::families::mutation::{Command as Mutation, Guard, WriteSpec};
use crate::debug::families::watch::{self, WatchAccess, WatchSpec};
use crate::debug::families::FamilyCommand;
use crate::debug::numbers::{address, count};
use crate::debug::{BreakpointTarget, Command, Reply};

fn mutation(c: Mutation) -> Command {
    Command::Family(FamilyCommand::Mutation(c))
}

impl Conn {
    /// `G`/`P`: register writes, through the mutation family (checked for write access
    /// before).  Only the registers whose value changes are written (a `G` carries the whole
    /// file), all or none; none changing writes nothing and taints nothing.
    pub(super) fn mutation_registers(&self, writes: Vec<(Register, u64)>) -> String {
        let regs: Vec<Register> = writes.iter().map(|(r, _)| *r).collect();
        let now = match self.command(Command::ReadRegisters(regs)) {
            Ok(Reply::Registers(v)) => v,
            Ok(_) => return "E05".into(),
            Err(e) => return self.debug_error(&e),
        };
        let changed: Vec<(Register, u64)> = writes.into_iter().zip(now).filter(|((_, new), (_, old))| new != old).map(|(w, _)| w).collect();
        if changed.is_empty() {
            return "OK".into();
        }
        match self.command(mutation(Mutation::RegistersWrite(changed))) {
            Ok(_) => "OK".into(),
            Err(e) => self.debug_error(&e),
        }
    }

    /// `M`/`X`: an effective-address write, all or nothing over its pages, through the
    /// mutation family (checked for write access before).  GDB has no guard to give: the
    /// write replaces what is there (`monitor writereal` is the guarded one).
    pub(super) fn mutation_memory(&self, ea: u64, data: Vec<u8>) -> String {
        match self.command(mutation(Mutation::MemoryWrite(WriteSpec { target: BreakpointTarget::Effective(ea), data, guard: Guard::None }))) {
            Ok(_) => "OK".into(),
            Err(e) => self.debug_error(&e),
        }
    }

    /// `Z2`/`Z3`/`Z4` and their removals: the watch family's stop-on-access watchpoints on
    /// effective ranges, kept in `self.watches` by (type, address, length) for the stop reply's
    /// `watch:`/`rwatch:`/`awatch:`.  They pause after the accessing instruction.
    pub(super) fn watchpoint(&mut self, insert: bool, kind: WatchKind, addr: u64, len: u64) -> String {
        let code = match kind {
            WatchKind::Write => 2u8,
            WatchKind::Read => 3,
            WatchKind::Access => 4,
        };
        let key = (code, addr, len);
        if !insert {
            return match self.watches.remove(&key) {
                Some(id) => {
                    if let Some((hit, removed)) = &mut self.step_over {
                        *removed |= *hit == id;
                    }
                    match self.command(Command::Family(FamilyCommand::Watch(watch::Command::Remove(id)))) {
                        Ok(_) => "OK".into(),
                        Err(e) => self.debug_error(&e),
                    }
                }
                None => "OK".into(),
            };
        }
        if self.watches.contains_key(&key) {
            return "OK".into();
        }
        let access = match kind {
            WatchKind::Write => WatchAccess::Write,
            WatchKind::Read => WatchAccess::Read,
            WatchKind::Access => WatchAccess::Access,
        };
        let spec = WatchSpec { addr, len, real: false, access, condition: None };
        match self.command(Command::Family(FamilyCommand::Watch(watch::Command::Add(spec)))) {
            Ok(Reply::Value(v)) => match v.get("id").and_then(|i| i.as_i64()).and_then(|i| u32::try_from(i).ok()) {
                Some(id) => {
                    self.watches.insert(key, id);
                    "OK".into()
                }
                None => "E05".into(),
            },
            Ok(_) => "E05".into(),
            Err(e) => self.debug_error(&e),
        }
    }

    /// The monitor commands owned by the families: `writereal`, `object-at`, `mappings`,
    /// `mapping-history`, `provenance`, `checkpoint`, `screen-trace`, and the watch family's
    /// `translate-detail`, `translation-cache`, `watch-real`, `watches`, `unwatch`,
    /// `mapping-trace`.  `None`: not one of them.
    pub(super) fn family_monitor(&mut self, verb: &str, args: &[&str]) -> Option<String> {
        match verb {
            "writereal" => {
                if let Some(refused) = self.write_refusal_text("writereal") {
                    return Some(refused);
                }
                return Some(self.write_real(args));
            }
            "screen-trace" => return Some(self.screen_monitor(args)),
            "provenance" if super::screen::is_display(args) => return Some(self.display_provenance(args)),
            "checkpoint" => return Some(self.checkpoint(args)),
            _ => {}
        }
        self.watch_monitor(verb, args)
    }

    /// `checkpoint save|restore|delete NAME`, `checkpoint fork NAME [FROM]`, `checkpoint list`:
    /// the checkpoint family's commands.  After a restore or a fork GDB's cached registers and
    /// memory are stale, which the output says.
    fn checkpoint(&self, args: &[&str]) -> String {
        use crate::debug::families::checkpoint::Command as Cp;
        let usage = "usage: monitor checkpoint save|restore|delete NAME | fork NAME [FROM] | list".to_string();
        let name = |n: &&str| n.to_string();
        let cmd = match args {
            ["save", n] => Cp::Save { name: name(n) },
            ["restore", n] => Cp::Restore { name: name(n) },
            ["delete", n] => Cp::Delete { name: name(n) },
            ["fork", n] => Cp::Fork { name: name(n), from: None },
            ["fork", n, from] => Cp::Fork { name: name(n), from: Some(name(from)) },
            ["list"] => Cp::List,
            _ => return usage,
        };
        let verb = cmd.name();
        let v = match self.command(Command::Family(FamilyCommand::Checkpoint(cmd))) {
            Ok(Reply::Value(v)) => v,
            Ok(other) => return format!("{other:?}"),
            Err(e) => return format!("{verb}: {e}"),
        };
        let s = |v: &solstice_formats::json::Value, k: &str| v.get(k).map(|x| x.as_str().map_or_else(|| x.dump(), str::to_string)).unwrap_or_default();
        let texts = |k: &str| v.get(k).and_then(|a| a.as_array()).map_or(String::new(), |a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("; "));
        if let Some(c) = v.get("saved") {
            let note = v.get("disk_writes").and_then(|n| n.as_str()).map_or(String::new(), |n| format!("\n{n}"));
            return format!("checkpoint {} saved at step {} pc {} ({} bytes of state){note}", s(c, "name"), s(c, "step"), s(c, "pc"), s(c, "state_bytes"));
        }
        if let Some(c) = v.get("checkpoint") {
            let from = v.get("forked_from").map_or(String::new(), |f| format!(" (a fork of {})", f.as_str().unwrap_or("")));
            let taint = if v.get("checkpoint_tainted").and_then(|t| t.as_bool()) == Some(true) { "\nthe checkpoint was made from a DEBUG-TAINTED state" } else { "" };
            return format!(
                "checkpoint {}{from} restored: step {} pc {}{taint}\nrestored: {}\nkept: {}\nGDB's cached registers and memory are stale: maintenance flush register-cache",
                s(c, "name"),
                s(c, "step"),
                s(c, "pc"),
                texts("restored"),
                texts("kept")
            );
        }
        if let Some(d) = v.get("deleted") {
            return format!("checkpoint {} deleted ({} overlay layer(s) removed)", d.as_str().unwrap_or(""), s(&v, "layers_removed"));
        }
        let list = v.get("checkpoints").and_then(|a| a.as_array()).unwrap_or(&[]);
        if list.is_empty() {
            return "no checkpoints".to_string();
        }
        let current = s(&v, "current");
        list.iter()
            .map(|c| {
                let name = s(c, "name");
                format!(
                    "{} {name}: step {} pc {}{}{}",
                    if name == current { "*" } else { " " },
                    s(c, "step"),
                    s(c, "pc"),
                    c.get("parent").and_then(|p| p.as_str()).map_or(String::new(), |p| format!(" (from {p})")),
                    if c.get("tainted").and_then(|t| t.as_bool()) == Some(true) { " DEBUG-TAINTED" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// `writereal ADDR EXPECTED NEW`: the bytes at a real address replaced, only when they are
    /// the expected ones.
    fn write_real(&self, args: &[&str]) -> String {
        let usage = "usage: monitor writereal ADDR EXPECTED NEW (hex bytes, as long as each other)".to_string();
        let [addr, expect, new] = args else { return usage };
        let real = crate::debug::numbers::address(addr);
        let bytes = |t: &str| crate::debug::families::conditions::hex_bytes(t.trim_start_matches("0x"));
        let (Some(real), Some(expect), Some(data)) = (real, bytes(expect), bytes(new)) else { return usage };
        match self.command(mutation(Mutation::MemoryWrite(WriteSpec { target: BreakpointTarget::Real(real), data, guard: Guard::Bytes(expect) }))) {
            Ok(Reply::Value(v)) => format!(
                "writereal {real:#x}: {} -> {} (the run is DEBUG-TAINTED)",
                v.get("old").and_then(|x| x.as_str()).unwrap_or("?"),
                v.get("new").and_then(|x| x.as_str()).unwrap_or("?")
            ),
            Ok(other) => format!("{other:?}"),
            Err(e) => format!("writereal: {e}"),
        }
    }

    /// The watch family's monitor commands, their answers as indented JSON.
    fn watch_monitor(&mut self, verb: &str, args: &[&str]) -> Option<String> {
        use watch::Command as W;
        let range = |args: &[&str], len_default: u64| -> Option<(u64, u64, bool)> {
            let (real, rest) = match args.first() {
                Some(&"real") => (true, &args[1..]),
                _ => (false, args),
            };
            let addr = address(rest.first()?)?;
            let len = match rest.get(1) {
                Some(l) => count(l)?,
                None => len_default,
            };
            Some((addr, len, real))
        };
        // an id is a count that fits the family's u32 numbers; a larger one is refused, not cut
        let id = |t: &str| count(t).and_then(|i| u32::try_from(i).ok());
        let cmd: Result<W, &str> = match (verb, args) {
            ("translate-detail", [ea]) => address(ea).map(|ea| W::Translate { ea }).ok_or("translate-detail EA"),
            ("translate-detail", _) => Err("translate-detail EA"),
            ("object-at", _) => match range(args, 1) {
                Some((addr, _, real)) if args.len() <= 2 => Ok(W::ObjectAt { addr, real }),
                _ => Err("object-at EA | object-at real ADDR"),
            },
            ("mappings", _) => range(args, 0x1000).map(|(addr, len, real)| W::Mappings { addr, len, real }).ok_or("mappings EA [LEN] | mappings real ADDR [LEN]"),
            ("mapping-history", []) => Ok(W::History { addr: None }),
            ("mapping-history", ["select", rest @ ..]) => range(rest, 0x1000)
                .map(|(addr, len, real)| W::HistorySelect { range: Some(watch::Range { addr, len, real }), object: None })
                .ok_or("mapping-history select EA [LEN]"),
            ("mapping-history", ["object", name]) => Ok(W::HistorySelect { range: None, object: Some(name.to_string()) }),
            ("mapping-history", ["unselect", unsel]) => id(unsel).map(W::HistoryUnselect).ok_or("mapping-history unselect ID"),
            ("mapping-history", [addr]) => address(addr).map(|a| W::History { addr: Some(a) }).ok_or("mapping-history [ADDR]"),
            ("mapping-history", _) => Err("mapping-history [ADDR] | select EA [LEN] | object NAME | unselect ID"),
            ("provenance", ["track", rest @ ..]) => range(rest, 8).map(|(real, len, _)| W::ProvenanceTrack { real, len }).ok_or("provenance track REAL [LEN]"),
            ("provenance", ["untrack", untr]) => id(untr).map(W::ProvenanceUntrack).ok_or("provenance untrack ID"),
            ("provenance", _) => range(args, 8).map(|(real, len, _)| W::Provenance { real, len }).ok_or("provenance REAL [LEN]"),
            ("translation-cache", []) => Ok(W::CacheStats),
            ("watch-real", [addr, len, rest @ ..]) if rest.len() <= 1 => {
                let access = rest.first().map_or(Some(WatchAccess::Write), |a| WatchAccess::parse(a));
                match (address(addr), count(len), access) {
                    (Some(addr), Some(len), Some(access)) => Ok(W::Add(WatchSpec { addr, len, real: true, access, condition: None })),
                    _ => Err("watch-real ADDR LEN [read|write|access]"),
                }
            }
            ("watch-real", _) => Err("watch-real ADDR LEN [read|write|access]"),
            ("watches", []) => Ok(W::List),
            ("unwatch", [n]) => id(n).map(W::Remove).ok_or("unwatch ID"),
            ("mapping-trace", ["stop"]) => Ok(W::TraceStop),
            ("mapping-trace", ["status"]) => Ok(W::TraceStatus { take: false }),
            ("mapping-trace", ["start", rest @ ..]) => {
                let (kinds, rest) = match rest.last() {
                    Some(k) if k.chars().any(|c| c.is_ascii_alphabetic() && !c.is_ascii_hexdigit()) && *k != "real" => (watch::trace_kind::parse(k).ok(), &rest[..rest.len() - 1]),
                    _ => (Some(watch::trace_kind::ALL), rest),
                };
                match (kinds, range(rest, 0x1000)) {
                    (Some(kinds), Some((addr, len, real))) => Ok(W::TraceStart { ranges: vec![watch::Range { addr, len, real }], kinds }),
                    _ => Err("mapping-trace start EA|real ADDR LEN [KINDS]"),
                }
            }
            ("mapping-trace", _) => Err("mapping-trace start EA|real ADDR LEN [KINDS] | stop | status"),
            _ => return None,
        };
        let cmd = match cmd {
            Ok(c) => c,
            Err(usage) => return Some(format!("usage: monitor {usage}")),
        };
        let removed = if let W::Remove(id) = &cmd { Some(*id) } else { None };
        Some(match self.command(Command::Family(FamilyCommand::Watch(cmd))) {
            Ok(Reply::Value(v)) => {
                if let Some(id) = removed {
                    self.watches.retain(|_, w| *w != id);
                }
                v.dump_pretty(2)
            }
            Ok(Reply::Done) => "done".to_string(),
            Ok(other) => format!("{other:?}"),
            Err(e) => format!("{verb}: {e}"),
        })
    }

    /// The text of a write's refusal below write access.
    pub(super) fn write_refusal_text(&self, what: &str) -> Option<String> {
        (self.handle.access() != crate::debug::DebugAccess::Write)
            .then(|| format!("{what}: refused; the debugger's access is {}; register and memory writes need [debug] access = \"write\"", self.handle.access().name()))
    }
}
