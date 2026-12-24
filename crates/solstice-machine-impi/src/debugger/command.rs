//! The debugger's commands: parsed from the client's line against the machine (an address may
//! name a register), then carried out by the debugger. A parse error is the text the client is
//! sent.

use std::path::PathBuf;

use super::breakpoint::{BreakpointId, Trigger, Watched};
use super::show::Operand;
use solstice_cpu_impi::address::{RealAddress, SegmentId, Step, Tde, VirtualAddress};
use solstice_cpu_impi::decode::types::{ByteReg, Cc, Reg};
use solstice_cpu_impi::system::Cpu;

pub(super) const HELP: &str = "\
inspect:  i | info          the trap, task, IAR, CC, ILC, B0-BF, the instruction
          bt [Bn]           SVL (CRE) chain and stack chain (frame register, default B3)
          frame ADDR        one stack entry: head and the register save area at +18
          x ADDR [LEN]      dump storage (hex, default 40); ADDR = VA | r:REAL | vr:REAL | Bn+OFF | pc
          save ADDR LEN FILE  write storage to a host file (raw bytes; stops at a page not in storage)
          dis [ADDR] [N]    disassemble N instructions (default pc, 12)
          ring [N] [SEG]    the last N instructions started (in segment SEG, 6 hex digits, if named)
          tde [ADDR]        a TDE (default the current task's) and its CRE list
          tasks             TDEs seen and the prime TDQ
          census            the wait census: every task, what it waits on, where
          pd ADDR           the page-directory entry of ADDR's frame, and the model's bits for it
          where ADDR        name an address (#MODULE+off)
          find HEXBYTES     every place in main storage holding the bytes (real, page, T = tagged)
modify:   set Bn|Rn|rn|Wn|iar|cc|pc VAL   (hex; Rn halfword, rn byte: r0/r1 = R8's bytes .. rE/rF = RF's)
          w ADDR HEXBYTES   write storage
control:  b ADDR [task=T|cur] [log] [ignore=N]       break before the instruction at ADDR
          bx CODE|* [ADDR] [task=..] [log] [ignore=N]  break on a program exception
          wa ADDR LEN [r|w|rw] [task=..] [log]          watch accesses (after the instruction)
          wv HEXBYTES [task=..] [log]                   stop when a store leaves these bytes anywhere (.. = any byte)
          l                 list            d ID|all   delete
          c                 continue        s [N]      step N instructions (default 1)
          until STEP        run to step     retry      (exception trap) re-execute, do not deliver
          detach            delete all and continue
          q                 delete all, continue and close this session (the guest runs on)
          kill              end the run";

/// A register the operator names (n hex): `Bn` base (6 bytes), `Rn` halfword (B's low 2
/// bytes), `rn` byte (r0/r1 = R8's high/low byte .. rE/rF = RF's, SC21 p.2-1), `Wn` word
/// (B's low 4 bytes, the AS/400's); `iar`, `cc`, `pc`. Case matters only for R and r, as in
/// the manual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Register {
    Base(Reg),
    Half(Reg),
    Word(Reg),
    Byte(ByteReg),
    Iar,
    Cc,
    Pc,
}

impl Register {
    fn parse(s: &str) -> Option<Register> {
        match s.to_ascii_lowercase().as_str() {
            "iar" => return Some(Register::Iar),
            "cc" => return Some(Register::Cc),
            "pc" => return Some(Register::Pc),
            _ => {}
        }
        let mut c = s.chars();
        let kind = c.next()?;
        let rest: String = c.collect();
        if rest.len() != 1 {
            return None;
        }
        let n = u8::from_str_radix(&rest, 16).ok()?;
        match kind {
            'B' | 'b' => Some(Register::Base(Reg::new(n))),
            'R' => Some(Register::Half(Reg::new(n))),
            'r' => Some(Register::Byte(ByteReg::new(n))),
            'W' | 'w' => Some(Register::Word(Reg::new(n))),
            _ => None,
        }
    }

    pub(super) fn read(self, cpu: &Cpu) -> u64 {
        match self {
            Register::Base(n) => cpu.b[n.index()],
            Register::Half(n) => cpu.r(n),
            Register::Word(n) => cpu.w(n),
            Register::Byte(n) => cpu.rb(n),
            Register::Iar => u64::from(cpu.iar),
            Register::Cc => u64::from(cpu.cc.bits()),
            Register::Pc => cpu.pc(),
        }
    }

    pub(super) fn write(self, cpu: &mut Cpu, v: u64) {
        match self {
            Register::Base(n) => cpu.b[n.index()] = v & solstice_cpu_impi::system::M48,
            Register::Half(n) => cpu.set_r(n, v),
            Register::Word(n) => cpu.set_w(n, v),
            Register::Byte(n) => cpu.set_rb(n, v & 0xFF),
            Register::Iar => cpu.iar = v as u16,
            Register::Cc => cpu.cc = Cc::new(v as u8),
            Register::Pc => {
                cpu.b[0] = (cpu.b[0] & 0xFFFF) | (v & !0xFFFF & solstice_cpu_impi::system::M48);
                cpu.iar = v as u16;
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Help,
    Info,
    Backtrace { frame: usize },
    Frame(VirtualAddress),
    Examine { at: Operand, len: usize },
    Save { at: Operand, len: usize, file: PathBuf },
    Disassemble { at: VirtualAddress, count: usize },
    Ring { count: usize, segment: Option<SegmentId> },
    Task(Tde),
    Tasks,
    Census,
    /// The page-directory entry of the frame holding ADDR (a VA translated, or real).
    Pd(Operand),
    Find(Vec<u8>),
    Where(VirtualAddress),
    Set { register: Register, value: u64 },
    Write { at: Operand, bytes: Vec<u8> },
    Arm { trigger: Trigger, task: Option<Tde>, log: bool, ignore: u64 },
    List,
    /// `None`: every breakpoint.
    Delete(Option<BreakpointId>),
    Continue,
    Step(u64),
    Until(Step),
    Detach,
    Stop,
    Retry,
    /// Close the session: as `Detach`, then the connection is closed.
    Quit,
    /// End the run.
    Kill,
}

fn hexnum(s: &str) -> Result<u64, String> {
    let t = s.trim_start_matches("0x").trim_start_matches("0X");
    u64::from_str_radix(t, 16).map_err(|_| format!("not hex: {s}"))
}

fn decnum(s: &str) -> Result<u64, String> {
    s.replace(['_', ','], "").parse().map_err(|_| format!("not a number: {s}"))
}

fn hexbytes(s: &str) -> Result<Vec<u8>, String> {
    if s.len() % 2 != 0 || s.is_empty() {
        return Err("an even number of hex digits".into());
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| format!("not hex: {s}"))).collect()
}

/// `BASE[+HEX|-HEX]...`, BASE = hex | a register.
fn expr(cpu: &Cpu, s: &str) -> Result<u64, String> {
    let mut terms = Vec::new();
    let mut cur = String::new();
    let mut sign = 1i64;
    for ch in s.chars() {
        if ch == '+' || ch == '-' {
            terms.push((sign, std::mem::take(&mut cur)));
            sign = if ch == '+' { 1 } else { -1 };
        } else {
            cur.push(ch);
        }
    }
    terms.push((sign, cur));
    let mut v: i64 = 0;
    for (sg, t) in terms {
        if t.is_empty() {
            continue;
        }
        let x = match Register::parse(&t) {
            Some(r) => r.read(cpu),
            None => hexnum(&t)?,
        };
        v = v.wrapping_add(sg * x as i64);
    }
    Ok(v as u64)
}

/// `r:REAL`, `vr:REAL` (the V=R address of a real one), or a virtual address expression.
fn operand(cpu: &Cpu, s: &str) -> Result<Operand, String> {
    if let Some(r) = s.strip_prefix("r:") {
        return Ok(Operand::Real(RealAddress::new(expr(cpu, r)? as u32)));
    }
    if let Some(r) = s.strip_prefix("vr:") {
        return Ok(Operand::Virtual(VirtualAddress::vr(RealAddress::new(expr(cpu, r)? as u32))));
    }
    Ok(Operand::Virtual(VirtualAddress::new(expr(cpu, s)?)))
}

impl Command {
    pub(super) fn parse(line: &str, cpu: &Cpu) -> Result<Command, String> {
        let w: Vec<&str> = line.split_whitespace().collect();
        let arg = |i: usize| w.get(i).copied();
        let need = |i: usize, usage: &str| arg(i).ok_or_else(|| usage.to_string());
        let current = || cpu.cur.ok_or_else(|| "no current task".to_string());
        Ok(match w[0] {
            "help" | "h" | "?" => Command::Help,
            "i" | "info" => Command::Info,
            "bt" => Command::Backtrace {
                frame: match arg(1) {
                    Some(s) => match Register::parse(s) {
                        Some(Register::Base(n)) => n.index(),
                        _ => return Err("bt Bn".into()),
                    },
                    None => 3,
                },
            },
            "frame" => match operand(cpu, need(1, "frame ADDR")?)? {
                Operand::Virtual(va) => Command::Frame(va),
                Operand::Real(_) => return Err("frame: a VA".into()),
            },
            "x" => Command::Examine {
                at: operand(cpu, need(1, "x ADDR [LEN]")?)?,
                len: (arg(2).map(hexnum).transpose()?.unwrap_or(0x40) as usize).min(0x10000),
            },
            "save" => {
                let usage = "save ADDR LEN FILE";
                Command::Save { at: operand(cpu, need(1, usage)?)?, len: hexnum(need(2, usage)?)? as usize, file: PathBuf::from(need(3, usage)?) }
            }
            "dis" => Command::Disassemble {
                at: match arg(1) {
                    Some(s) => operand(cpu, s)?.as_virtual(),
                    None => VirtualAddress::new(cpu.pc()),
                },
                count: arg(2).map(decnum).transpose()?.unwrap_or(12).min(500) as usize,
            },
            "ring" => Command::Ring {
                count: arg(1).map(decnum).transpose()?.unwrap_or(32) as usize,
                segment: arg(2).map(|s| hexnum(s).map(|v| SegmentId::new(v as u32))).transpose()?,
            },
            "tde" => Command::Task(match arg(1) {
                Some(s) => match operand(cpu, s)? {
                    Operand::Virtual(va) => Tde(RealAddress::new(va.bits() as u32)),
                    Operand::Real(r) => Tde(r),
                },
                None => current()?,
            }),
            "tasks" => Command::Tasks,
            "census" => Command::Census,
            "pd" => Command::Pd(operand(cpu, need(1, "pd ADDR")?)?),
            "find" => Command::Find(hexbytes(&w[1..].concat()).map_err(|e| format!("find HEXBYTES: {e}"))?),
            "where" => Command::Where(operand(cpu, need(1, "where ADDR")?)?.as_virtual()),
            "set" => {
                let what = need(1, "set WHAT VAL")?;
                let register = Register::parse(what).ok_or_else(|| format!("set: what is {what}?"))?;
                Command::Set { register, value: hexnum(need(2, "set WHAT VAL")?)? }
            }
            "w" => Command::Write { at: operand(cpu, need(1, "w ADDR HEXBYTES")?)?, bytes: hexbytes(&w[2..].concat()).map_err(|e| format!("w: {e}"))? },
            "b" | "bx" | "wa" | "wv" => {
                let trigger = match w[0] {
                    "b" => Trigger::Instruction(operand(cpu, need(1, "b ADDR")?)?.as_virtual()),
                    "bx" => {
                        let c = need(1, "bx CODE|* [ADDR]")?;
                        let code = if c == "*" { None } else { Some(hexnum(c)? as u8) };
                        let at = match arg(2).filter(|s| !s.contains('=') && *s != "log") {
                            Some(s) => Some(operand(cpu, s)?.as_virtual()),
                            None => None,
                        };
                        Trigger::Exception { code, at }
                    }
                    "wv" => {
                        let hx = need(1, "wv HEXBYTES (.. = any byte)")?;
                        if hx.len() % 2 != 0 || hx.is_empty() {
                            return Err("wv: an even number of hex digits".into());
                        }
                        let pattern = (0..hx.len())
                            .step_by(2)
                            .map(|i| {
                                let t = &hx[i..i + 2];
                                if t == ".." {
                                    Ok(None)
                                } else {
                                    u8::from_str_radix(t, 16).map(Some).map_err(|_| format!("not hex: {t}"))
                                }
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        Trigger::Value(pattern)
                    }
                    _ => {
                        let usage = "wa ADDR LEN [r|w|rw]";
                        let at = operand(cpu, need(1, usage)?)?;
                        let len = hexnum(need(2, usage)?)?;
                        let mode = w.iter().skip(3).find(|s| matches!(**s, "r" | "w" | "rw")).copied().unwrap_or("w");
                        let watched = match at {
                            Operand::Virtual(va) => match va.as_vr() {
                                Some(r) => Watched::Real { from: r, to: r.offset(len as u32) },
                                None => Watched::Virtual { from: va, to: va.offset(len) },
                            },
                            Operand::Real(r) => Watched::Real { from: r, to: r.offset(len as u32) },
                        };
                        Trigger::Access { watched, read: mode.contains('r'), write: mode.contains('w') }
                    }
                };
                let (mut task, mut log, mut ignore) = (None, false, 0);
                for o in &w[1..] {
                    if let Some(t) = o.strip_prefix("task=") {
                        task = Some(if t == "cur" { current()? } else { Tde(RealAddress::new(hexnum(t)? as u32)) });
                    } else if let Some(n) = o.strip_prefix("ignore=") {
                        ignore = decnum(n)?;
                    } else if *o == "log" {
                        log = true;
                    }
                }
                Command::Arm { trigger, task, log, ignore }
            }
            "l" | "list" => Command::List,
            "d" | "delete" => match need(1, "d ID|all")? {
                "all" => Command::Delete(None),
                id => Command::Delete(Some(BreakpointId(decnum(id)? as u32))),
            },
            "c" | "cont" => Command::Continue,
            "s" | "step" => Command::Step(arg(1).map(decnum).transpose()?.unwrap_or(1)),
            "until" => Command::Until(Step(decnum(need(1, "until STEP")?)?)),
            "detach" => Command::Detach,
            "stop" => Command::Stop,
            "retry" => Command::Retry,
            "q" | "quit" => Command::Quit,
            "kill" => Command::Kill,
            other => return Err(format!("unknown command {other} (help)")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_impi::system::SysImpi;

    fn cpu() -> SysImpi<solstice_cpu_impi::system::NoBus> {
        let mut c = SysImpi::from_image(vec![0u8; 0x10000], solstice_cpu_impi::system::HlicLayout { hash_table: RealAddress::new(0x9000), hash_entries: 0x100, spare_messages: RealAddress::new(0xA000), frame_word_shift: 0 }, solstice_cpu_impi::system::NoBus);
        c.cpu.b[3] = 0x0000_1234_0000;
        c
    }

    #[test]
    fn addresses_name_registers_and_offsets() {
        let c = cpu();
        assert_eq!(Command::parse("x B3+10 8", &c.cpu), Ok(Command::Examine { at: Operand::Virtual(VirtualAddress::new(0x1234_0010)), len: 8 }));
        assert_eq!(Command::parse("x r:600", &c.cpu), Ok(Command::Examine { at: Operand::Real(RealAddress::new(0x600)), len: 0x40 }));
        assert_eq!(Command::parse("where vr:600", &c.cpu), Ok(Command::Where(VirtualAddress::new(0x8000_0000_0600))));
    }

    #[test]
    fn a_watch_on_a_vr_address_watches_real_storage() {
        let c = cpu();
        let Ok(Command::Arm { trigger, task, log, .. }) = Command::parse("wa vr:6000 10 rw log", &c.cpu) else { panic!("parsed") };
        assert_eq!(trigger, Trigger::Access { watched: Watched::Real { from: RealAddress::new(0x6000), to: RealAddress::new(0x6010) }, read: true, write: true });
        assert_eq!((task, log), (None, true));
    }

    #[test]
    fn registers_are_named_as_the_manual_names_them() {
        assert_eq!(Register::parse("R8"), Some(Register::Half(Reg::new(8))));
        assert_eq!(Register::parse("r1"), Some(Register::Byte(ByteReg::new(1))));
        assert_eq!(Register::parse("bF"), Some(Register::Base(Reg::new(15))));
        assert_eq!(Register::parse("PC"), Some(Register::Pc));
        assert_eq!(Register::parse("X1"), None);
        assert_eq!(Command::parse("tde", &cpu().cpu), Err("no current task".into()));
        assert_eq!(Command::parse("frob", &cpu().cpu), Err("unknown command frob (help)".into()));
    }
}
