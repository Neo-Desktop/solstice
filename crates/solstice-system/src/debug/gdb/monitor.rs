//! GDB's `monitor` commands (`qRcmd`): the emulator's address spaces and diagnostics beyond the
//! remote protocol's, each a backend command, its answer printed.  Addresses are hex (`0x`
//! optional); lengths and counts decimal unless written with `0x` ([`crate::debug::numbers`]).

use solstice_formats::json::Value;

use super::conn::Conn;
use super::target;
use crate::debug::numbers::{address, count};
use crate::debug::{BreakpointInfo, BreakpointSpec, BreakpointTarget, Command, Reply, SiteAddr};

const HELP: &str = "\
monitor commands (addresses hex, 0x optional; lengths decimal unless 0x):
  help                          this list
  status                        the debugger's state, step, client, access
  stop                          the record of the pause (JSON)
  reg NAME                      a register: r0-r31 f0-f31 pc msr cr lr ctr xer fpscr,
                                an SPR by name (srr0 dar dsisr sdr1 sprg0 pvr hid0 ...),
                                as sprN or by number
  translate EA                  the effective address's real address now
  xreal ADDR LEN                LEN bytes of real memory
  break-real ADDR               a breakpoint on whatever is fetched from a real address
  break-object OBJECT+OFFSET    a breakpoint at an offset in an object
  break-symbol NAME             a breakpoint at a symbol
  breaks                        the breakpoints
  delete ID                     remove breakpoint ID
  translate-detail EA           the translation in detail: the map, the page-table entry,
                                each access's answer, the cached copy, the object
  object-at EA | object-at real ADDR   the object and code an address is in
  mappings EA [LEN]             an effective range's mappings, page by page
  mappings real ADDR [LEN]      the effective pages the page table maps into a real range
  mapping-history [ADDR]        the recorded mapping changes (of ADDR's page)
  mapping-history select EA [LEN] | object NAME | unselect ID   keep a range's history
  provenance REAL [LEN]         the last writer of each doubleword of a tracked real range
  provenance track REAL [LEN] | untrack ID   record a real range's writers
  translation-cache             the translation cache's statistics
  watch-real ADDR LEN [read|write|access]   a watchpoint on a real range (pauses after
                                the accessing instruction)
  watches                       the watchpoints
  unwatch ID                    remove watchpoint ID
  mapping-trace start EA|real ADDR LEN [KINDS] | stop | status   the selective trace
                                (KINDS: map,fetch,exec,load,store,icbi,host or all)
  provenance display ROW [P.S]  the traced writes that made a screen row, oldest first
  checkpoint save|restore NAME  a repeatable checkpoint ([debug] checkpoints)
  checkpoint fork NAME [FROM]   a checkpoint's branch, restored
  checkpoint list               the checkpoints
  checkpoint delete NAME        a checkpoint removed
  screen-trace on [FILTER]|off  the display provenance trace; FILTER: station=P.S,..
                                rows=R|R..R steps=N..M object=OBJ command=wtd,clear,..
  screen-trace status|show ID   the trace's state; one record (JSON)
  writereal ADDR EXPECTED NEW   a guarded real-memory write (hex bytes; write access)
";

/// Bytes at `at`, sixteen to a line.
pub fn hexdump(at: u64, bytes: &[u8]) -> String {
    let mut out = String::new();
    for (i, line) in bytes.chunks(16).enumerate() {
        out.push_str(&format!("{:016x}:", at + 16 * i as u64));
        for (j, b) in line.iter().enumerate() {
            out.push_str(if j % 4 == 0 { "  " } else { "" });
            out.push_str(&format!("{b:02x}"));
        }
        out.push('\n');
    }
    out
}

fn describe(b: &BreakpointInfo) -> String {
    let at = if b.sites.is_empty() {
        format!("pending: {}", b.pending.as_deref().unwrap_or("not resolved"))
    } else {
        b.sites
            .iter()
            .map(|s| match s {
                SiteAddr::Effective(ea) => format!("ea {ea:#x}"),
                SiteAddr::Real(r) => format!("real {r:#x}"),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "breakpoint #{} at {}: {at}{}; {} hit(s), {} stop(s)\n",
        b.id,
        b.spec.target,
        if b.spec.enabled { "" } else { " (disabled)" },
        b.hits,
        b.stops
    )
}

impl Conn {
    /// A monitor command's output.
    pub(super) fn monitor(&mut self, line: &str) -> String {
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some((&verb, args)) = words.split_first() else { return HELP.to_string() };
        if let Some(out) = self.family_monitor(verb, args) {
            return format!("{out}\n");
        }
        let usage = |u: &str| format!("usage: monitor {u}\n");
        let fail = |e: crate::debug::DebugError| format!("{verb}: {e}\n");
        match (verb, args) {
            ("help", _) => HELP.to_string(),
            ("status", []) => match self.command(Command::Status) {
                Ok(Reply::Status(s)) => format!("{}\n", Value::from(s.to_json()).dump()),
                Ok(other) => format!("{other:?}\n"),
                Err(e) => fail(e),
            },
            ("stop", []) => match self.command(Command::StopRecord) {
                Ok(Reply::Stopped(rec)) => format!("{}\n", Value::from(rec.to_json()).dump()),
                Ok(other) => format!("{other:?}\n"),
                Err(e) => fail(e),
            },
            ("reg", [name]) => {
                let Some(r) = target::parse_register(name) else { return format!("reg: no register {name:?}\n") };
                match self.command(Command::ReadRegisters(vec![r])) {
                    Ok(Reply::Registers(v)) if v.len() == 1 => {
                        let alias = match r {
                            solstice_machine_ppcas::machine::Register::Spr(n) => {
                                target::SPR_NAMES.iter().find(|(_, m)| *m == n).map_or(String::new(), |(s, _)| format!(" ({s})"))
                            }
                            _ => String::new(),
                        };
                        format!("{r}{alias} = {:#018x}\n", v[0].1)
                    }
                    Ok(other) => format!("{other:?}\n"),
                    Err(e) => fail(e),
                }
            }
            ("reg", _) => usage("reg NAME"),
            ("translate", [ea]) => {
                let Some(ea) = address(ea) else { return usage("translate EA") };
                let now = self.command(Command::Translate { ea, forced: false });
                let walk = self.command(Command::Translate { ea, forced: true });
                match (now, walk) {
                    (Ok(Reply::Translation { real: now, .. }), Ok(Reply::Translation { real: walk, .. })) => {
                        let show = |r: Option<u64>| r.map_or("does not translate".to_string(), |r| format!("real {r:#x}"));
                        format!("ea {ea:#018x}: {} (the page-table walk: {})\n", show(now), show(walk))
                    }
                    (Err(e), _) | (_, Err(e)) => fail(e),
                    (other, _) => format!("{other:?}\n"),
                }
            }
            ("translate", _) => usage("translate EA"),
            ("xreal", [addr, len]) => {
                let (Some(real), Some(len)) = (address(addr), count(len)) else { return usage("xreal ADDR LEN") };
                match self.command(Command::ReadReal { real, len }) {
                    Ok(Reply::Bytes(b)) => hexdump(real, &b),
                    Ok(other) => format!("{other:?}\n"),
                    Err(e) => fail(e),
                }
            }
            ("xreal", _) => usage("xreal ADDR LEN"),
            ("break-real", [addr]) => match address(addr) {
                Some(real) => self.break_add(BreakpointTarget::Real(real)),
                None => usage("break-real ADDR"),
            },
            ("break-object", [spec]) => {
                let parsed = spec.rsplit_once('+').and_then(|(o, off)| Some((o, address(off)?))).filter(|(o, _)| !o.is_empty());
                match parsed {
                    Some((object, offset)) => self.break_add(BreakpointTarget::ObjectOffset { object: object.to_string(), offset }),
                    None => usage("break-object OBJECT+OFFSET"),
                }
            }
            ("break-symbol", [name]) => self.break_add(BreakpointTarget::Symbol(name.to_string())),
            ("breaks", []) => match self.command(Command::BreakList) {
                Ok(Reply::Breakpoints(list)) if list.is_empty() => "no breakpoints\n".to_string(),
                Ok(Reply::Breakpoints(list)) => list.iter().map(describe).collect(),
                Ok(other) => format!("{other:?}\n"),
                Err(e) => fail(e),
            },
            ("delete", [id]) => {
                let Some(id) = count(id).and_then(|n| u32::try_from(n).ok()) else { return usage("delete ID") };
                match self.command(Command::BreakRemove(id)) {
                    Ok(_) => {
                        self.breaks.retain(|_, b| *b != id);
                        format!("breakpoint #{id} removed\n")
                    }
                    Err(e) => fail(e),
                }
            }
            _ => format!("{verb}: not a monitor command (monitor help lists them)\n"),
        }
    }

    fn break_add(&mut self, target: BreakpointTarget) -> String {
        match self.command(Command::BreakAdd(BreakpointSpec::at(target))) {
            Ok(Reply::Breakpoint(b)) => describe(&b),
            Ok(other) => format!("{other:?}\n"),
            Err(e) => format!("break: {e}\n"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_the_dump() {
        assert_eq!(address("0xfffffffff1230ab0"), Some(0xffff_ffff_f123_0ab0));
        assert_eq!(address("0712ab48"), Some(0x0712_ab48));
        assert_eq!(count("64"), Some(64));
        assert_eq!(count("0x40"), Some(64));
        assert_eq!(address("zz"), None);
        assert_eq!(hexdump(0x10, &[1, 2, 3, 4, 5]), "0000000000000010:  01020304  05\n");
    }
}
