//! The stop dump: every register, the storage SPRs, the trap, the call stack unwound by its back
//! chain and named by effective address, and the code around the PC and the return point.
//!
//! Written when a run stops anywhere but its instruction cap (`Observer::at_stop`), where there is
//! no second chance to ask what the processor was doing.  The unwind follows the PowerPC stack
//! ABI: a frame's first doubleword is the back chain (the caller's r1) and the caller's return
//! address is saved at +0x28 of the frame the callee entered with.  A function that has not run
//! its prologue yet has neither, so the live return address is also printed from LR; and a chain
//! word that does not agree with the size the function's own `stdu r1,-N(r1)` allocates is
//! reported, and recovered from the prologue when it is unreadable.  Every read is the probe's:
//! a fresh translation that writes nothing.

use solstice_machine_ppcas::Cpu;
use solstice_processor::{loss, Processor, Style};

use crate::{Ctx, Observer, Probe, Register, Stop, TrapRecord};

/// The storage and save/restore registers, by number.
const SRR0: u16 = 26;
const SRR1: u16 = 27;
const DAR: u16 = 19;
const DSISR: u16 = 18;
const SPRG1: u16 = 273;

/// What a trap would have been delivered as: its cause, and the bit SRR1 would carry.
pub type TrapCause = Box<dyn Fn(&TrapRecord) -> Option<(String, Option<u64>)>>;

/// The stop dump, an observer that arms nothing and writes at the stop.
pub struct StopDump {
    depth: usize,
    span: u64,
    trap_cause: Option<TrapCause>,
}

impl Default for StopDump {
    fn default() -> Self {
        StopDump::new()
    }
}

impl StopDump {
    /// Sixteen frames of unwind; 0x40 bytes of code around the PC and the return point.
    pub fn new() -> StopDump {
        StopDump { depth: 16, span: 0x40, trap_cause: None }
    }

    /// How many frames the unwind follows.
    pub fn depth(mut self, n: usize) -> StopDump {
        self.depth = n;
        self
    }

    /// How a trap's cause is named (the system's own rules).
    pub fn trap_cause(mut self, f: TrapCause) -> StopDump {
        self.trap_cause = Some(f);
        self
    }

    /// The dump at `stop`, as lines of the trace.
    pub fn lines(&self, p: &Probe<'_>, stop: &Stop<'_>) -> Vec<String> {
        let mut out = Vec::new();
        out.push(format!("== STATE DUMP ({}) at step {}", if stop.text.is_empty() { "(no reason)" } else { stop.text }, stop.step));
        let ctx = p.reg(Register::Spr(SPRG1));
        if ctx != 0 {
            let name = p.context_name(ctx).map_or("(unnamed)".to_string(), |n| format!("{n:?}"));
            out.push(format!("      task: context {ctx:#018x}  name {name}   (SPRG1; r13 = {:#018x})", p.reg(Register::Gpr(13))));
        } else {
            out.push("      task: SPRG1 unset".to_string());
        }
        for b in (0..32u8).step_by(4) {
            let row: Vec<String> = (b..b + 4).map(|i| format!("r{i:<2}={:016x}", p.reg(Register::Gpr(i)))).collect();
            out.push(format!("      {}", row.join("  ")));
        }
        if let Some((ea, real)) = stop.pc {
            out.push(format!("      pc    {ea:#018x} {}   [real {real:#x}]", p.name_ea(ea)));
        }
        let trapped = stop.trap.is_some();
        for (name, r) in [
            ("LR", Register::Lr),
            ("CTR", Register::Ctr),
            ("MSR", Register::Msr),
            ("SRR0", Register::Spr(SRR0)),
            ("SRR1", Register::Spr(SRR1)),
            ("DAR", Register::Spr(DAR)),
            ("DSISR", Register::Spr(DSISR)),
        ] {
            let v = p.reg(r);
            if matches!(name, "LR" | "CTR" | "SRR0") {
                out.push(format!("      {name:<5} {v:#018x} {}", ea_name(p, v)));
            } else {
                let note = if trapped && matches!(name, "SRR1") {
                    "   (the LAST DELIVERED interrupt's; a stopped one is never delivered)"
                } else {
                    ""
                };
                out.push(format!("      {name:<5} {v:#018x}{note}"));
            }
        }
        let mut fetch_real = None;
        if let Some(t) = stop.trap {
            self.trap_lines(p, t, &mut out);
            fetch_real = (t.fetch_real != 0).then_some(t.fetch_real);
        }
        self.unwind(p, stop.pc, &mut out);
        let code_at = match (fetch_real, stop.trap) {
            (Some(r), Some(t)) => Some((t.pc, r)),
            _ => stop.pc,
        };
        if let Some((ea, at)) = code_at {
            out.push(format!(
                "      code at real {at:#x}{} (-> marks the faulting word):",
                if fetch_real.is_some() { "  (the FETCH frame, off the CPU)" } else { "" }
            ));
            self.disas_at(p, ea, at, &mut out);
        }
        let lr_ea = p.reg(Register::Lr);
        if let Some(lr) = p.translate(lr_ea).filter(|r| *r != 0) {
            out.push(format!("      caller, around LR real {lr:#x} (-> marks the return point):"));
            self.disas_at(p, lr_ea, lr, &mut out);
        }
        out
    }

    fn trap_lines(&self, p: &Probe<'_>, t: &TrapRecord, out: &mut Vec<String>) {
        out.push(format!(
            "      trap: kind {}  EA {:#x}{}{}",
            t.kind,
            t.pc,
            t.word.map_or(String::new(), |w| format!("  word {w:08x}")),
            t.what.as_deref().filter(|w| !w.is_empty()).map_or(String::new(), |w| format!("  ({w})"))
        ));
        if let Some((cause, mask)) = self.trap_cause.as_ref().and_then(|f| f(t)) {
            out.push(format!(
                "      cause: {cause}{}",
                mask.map_or(String::new(), |m| format!("; delivered, SRR1 would carry {m:#x}"))
            ));
        }
        if t.fetch_real != 0 {
            match p.translate(t.pc) {
                Some(r) if r == t.fetch_real => out.push(format!("      fetched from real {:#x}  (the probe's walk agrees)", t.fetch_real)),
                walk => out.push(format!(
                    "      FETCH/translation DISAGREE: the processor fetched this word from real {:#x}; a fresh walk says {}.  The code below is the FETCH frame -- the one that executed.",
                    t.fetch_real,
                    walk.map_or("(untranslatable)".to_string(), |r| format!("real {r:#x}"))
                )),
            }
        }
        let (pc, ea, real, _tag) = p.ledgers().last_lq();
        if real != 0 {
            out.push(format!("      tag provenance, the last lq (EA {ea:#x} at pc {pc:#x}): {}", tag_line(p, real)));
        }
    }

    /// Walk the frame back chain and name every caller by EA.
    fn unwind(&self, p: &Probe<'_>, pc: Option<(u64, u64)>, out: &mut Vec<String>) {
        let r1 = p.reg(Register::Gpr(1));
        let lr = p.reg(Register::Lr);
        out.push(format!("      stack: r1 = {r1:#018x}   LR = {lr:#018x} {}", ea_name(p, lr)));
        if let Some((ea, real)) = pc {
            out.push(format!("      #00  pc   {ea:#018x}  {}   [real {real:#x}]", p.name_ea(ea)));
        }
        let mut n = 0;
        let mut seen = std::collections::BTreeSet::new();
        let mut cur = r1;
        let mut owner: Option<u64> = None;
        while n < self.depth {
            if cur == 0 || seen.contains(&cur) {
                out.push(format!("      (chain ends: r1 {cur:#x} {})", if cur == 0 { "is null" } else { "repeats" }));
                break;
            }
            seen.insert(cur);
            let mut parent = p.read_u64_ea(cur);
            let fs = owner.and_then(|o| frame_size_of(p, o));
            let want = fs.map(|f| cur + f);
            let bad = parent.map_or(true, |v| v == 0 || v <= cur);
            let owner_name = owner.map_or("?".to_string(), |o| p.name_ea(o));
            let shown = parent.map_or("unreadable".to_string(), |v| format!("{v:#x}"));
            match (bad, want) {
                (true, Some(w)) => {
                    out.push(format!(
                        "      ⚠ back chain at {cur:#x} is {shown} -- RECOVERED as {w:#x} from {owner_name}'s own prologue (stdu -{:#x})",
                        fs.unwrap_or(0)
                    ));
                    parent = Some(w);
                }
                (true, None) => {
                    out.push(format!("      (chain ends: back chain at {cur:#x} is {shown}, and no prologue frame size to recover from)"));
                    break;
                }
                (false, Some(w)) if parent != Some(w) => out.push(format!(
                    "      ⚠ back chain {shown} disagrees with {owner_name}'s prologue (expected {w:#x}, stdu -{:#x}) -- following the chain",
                    fs.unwrap_or(0)
                )),
                _ => {}
            }
            let parent = parent.unwrap_or(0);
            n += 1;
            let Some(ret) = p.read_u64_ea(parent.wrapping_add(0x28)) else {
                out.push(format!("      #{n:02}  ???  (LR slot at {:#x} unreadable)", parent.wrapping_add(0x28)));
                cur = parent;
                continue;
            };
            let rr = p.translate(ret);
            out.push(format!("      #{n:02}  {ret:#018x}  {}   (stack frame {parent:#x})", ea_name(p, ret)));
            if let (Some(_), Some(o)) = (rr, owner) {
                if let Some(exp) = frame_size_of(p, o) {
                    if parent.wrapping_sub(cur) != exp {
                        out.push(format!(
                            "         ⚠ frame {cur:#x} is {:#x} bytes but {owner_name} allocates {exp:#x} -- a frame between these two saved no LR (callee entered past its prologue); the link is UNRECORDED, not absent",
                            parent.wrapping_sub(cur)
                        ));
                    }
                }
            }
            owner = rr.map(|_| ret);
            cur = parent;
        }
        if n >= self.depth {
            out.push(format!("      (stopped at the unwind depth limit, {} frames)", self.depth));
        }
    }

    /// The code around the instruction at `ea`, fetched from real `at`: `span` bytes of the
    /// frame, each word named through its effective address.
    fn disas_at(&self, p: &Probe<'_>, ea: u64, at: u64, out: &mut Vec<String>) {
        let first = at.saturating_sub(self.span / 2);
        self.disas_named(p, first, Some(ea.wrapping_sub(at - first)), self.span, Some(at), out);
    }

    /// `n` bytes of code at real `real`, out of main store as it is now, one line a word, named
    /// by what the image placed at each real -- which the frame may no longer hold: where the
    /// effective address is known, [`StopDump::disas_named`] names the code truly.
    pub fn disas(&self, p: &Probe<'_>, real: u64, n: u64, mark: Option<u64>, out: &mut Vec<String>) {
        self.disas_named(p, real, None, n, mark, out)
    }

    /// `n` bytes of code at real `real`, one line a word; each named through its effective
    /// address when `ea` (the first word's) is given, else by what was placed at its real.
    pub fn disas_named(&self, p: &Probe<'_>, real: u64, ea: Option<u64>, n: u64, mark: Option<u64>, out: &mut Vec<String>) {
        let Some(raw) = p.read_real(real, n as usize) else {
            out.push(format!("      (code at {real:#x} unreadable)"));
            return;
        };
        for (i, word) in raw.chunks_exact(4).enumerate() {
            let addr = real + 4 * i as u64;
            let w = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
            out.push(format!(
                "      {}{addr:08x}  {w:08x}  {:<46} {}",
                if mark == Some(addr) { "->" } else { "  " },
                Cpu::disassemble(word, addr, Style::Simplified).map(|(text, _)| text).unwrap_or_default(),
                match ea {
                    Some(ea) => p.symbols().and_then(|s| s.name(ea.wrapping_add(4 * i as u64))).unwrap_or_default(),
                    None => p.name_real(addr),
                }
            ));
        }
    }
}

impl Observer for StopDump {
    fn name(&self) -> &str {
        "stop dump"
    }

    fn arm(&mut self, _cx: &mut Ctx<'_>) -> Result<(), String> {
        Ok(())
    }

    fn at_stop(&mut self, cx: &mut Ctx<'_>, stop: &Stop<'_>) {
        for line in self.lines(&cx.probe, stop) {
            cx.say(&line);
        }
    }
}

/// `<symbol>   [real R]` for a code address: the name by EA and its frame now.
fn ea_name(p: &Probe<'_>, ea: u64) -> String {
    let frame = p.translate(ea).map_or("untranslatable".to_string(), |r| format!("real {r:#x}"));
    format!("{}   [{frame}]", p.name_ea(ea))
}

/// The frame a function allocates, read from its own prologue's `stdu r1,-N(r1)` (DS-form major
/// 62, xo 1, rS = rA = r1); `None` for a leaf, a function the image does not name, or unreadable
/// code.  The function is the one the effective address `ea` is in, and its prologue is read
/// through its effective address: the code wherever it is paged.
fn frame_size_of(p: &Probe<'_>, ea: u64) -> Option<u64> {
    let start = p.symbols()?.function_start_ea(ea)?;
    let raw = p.read_ea(start, 0x40)?;
    for w in raw.chunks_exact(4) {
        let w = u32::from_be_bytes([w[0], w[1], w[2], w[3]]);
        if w >> 26 != 62 || w & 3 != 1 || (w >> 21) & 31 != 1 || (w >> 16) & 31 != 1 {
            continue;
        }
        let ds = (w & 0xFFFC) as u16 as i16 as i64;
        return (ds < 0).then_some((-ds) as u64);
    }
    None
}

/// The tag history of the quadword at `real`: tagged now, its last loss, the last host write to
/// its page.
fn tag_line(p: &Probe<'_>, real: u64) -> String {
    let l = p.ledgers();
    let (kept, _) = l.tag_provenance_kept();
    let (tagged, lost, write) = l.tag_provenance(real);
    let mut s = format!("quadword {:#x} {}", real & !15, if tagged { "tagged now" } else { "untagged now" });
    if !kept {
        s.push_str("; its history is not kept (the provenance ledger is off)");
        return s;
    }
    match lost {
        Some((cause, step, at)) => {
            let why = match cause {
                loss::STORE => "a store",
                loss::UNTAGGED_QUADWORD => "an untagged quadword store",
                loss::DMA => "a device's DMA",
                loss::PLACER => "the placement of an object",
                loss::HOST => "a host write",
                loss::DEBUGGER => "a debugger's write",
                _ => "?",
            };
            s.push_str(&format!("; last lost to {why} at step {step}{}", if at != 0 { format!(" from real {at:#x}") } else { String::new() }));
        }
        None => s.push_str("; never lost"),
    }
    if let Some((step, source)) = write {
        s.push_str(&format!("; the last host write to its page at step {step} (source {source})"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_machine_ppcas::machine::Machine;
    use solstice_machine_ppcas::PowerPcMachine;

    /// Two frames on a stack in real mode: r1 -> frame A (back chain to B, B's LR slot holds the
    /// return address), B's back chain null.
    #[test]
    fn the_dump_names_the_registers_unwinds_and_marks_the_code() {
        let mut m = Machine::new(1 << 20);
        let code: Vec<u8> = [0x3860_0005u32, 0x6000_0000, 0x4E80_0020, 0x6000_0000].iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_real(0x1000, &code, None).unwrap();
        let (a, b) = (0x8000u64, 0x8100u64);
        m.write_real(a, &b.to_be_bytes(), None).unwrap();
        m.write_real(b, &0u64.to_be_bytes(), None).unwrap();
        m.write_real(b + 0x28, &0x1008u64.to_be_bytes(), None).unwrap();
        m.write(Register::Gpr(1), a);
        m.write(Register::Lr, 0x1008);
        m.write(Register::Spr(SPRG1), 0x77);
        let p = Probe::bare(&m);
        let stop = Stop { class: "GUEST", text: "GUEST HALTED", step: 42, pc: Some((0x1004, 0x1004)), trap: None };
        let lines = StopDump::new().lines(&p, &stop);
        let text = lines.join("\n");
        assert_eq!(lines[0], "== STATE DUMP (GUEST HALTED) at step 42");
        assert!(lines[1].starts_with("      task: context 0x0000000000000077  name (unnamed)"), "{text}");
        assert!(lines[2].starts_with("      r0 =0000000000000000  r1 =0000000000008000"), "{text}");
        assert!(text.contains("      #01  0x0000000000001008  ?   [real 0x1008]   (stack frame 0x8100)"), "{text}");
        assert!(text.contains("      (chain ends: back chain at 0x8100 is 0x0, and no prologue frame size to recover from)"), "{text}");
        assert!(text.contains("      ->00001004  60000000  nop"), "{text}");
        assert!(text.contains("      caller, around LR real 0x1008 (-> marks the return point):"), "{text}");
        assert!(text.contains("      ->00001008  4e800020  blr"), "{text}");
    }
}
