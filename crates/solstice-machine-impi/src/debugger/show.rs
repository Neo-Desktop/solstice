//! What the debugger shows of the machine: storage, instructions, registers, tasks, the call
//! chains. Every read is the view's: it changes nothing.

use std::collections::BTreeSet;

use solstice_cpu_impi::address::{RealAddress, SegmentId, Tde, VirtualAddress, PAGE_BYTES};
use solstice_cpu_impi::system::names::{ebcdic, trim};
use crate::Modules;
use solstice_cpu_impi::system::observe::View;
use solstice_cpu_impi::system::view::List;
use solstice_cpu_impi::decode::types::{ByteReg, Reg};
use solstice_cpu_impi::system::{hex, Cpu, M48};

/// An address the operator names: virtual (V=R included) or real.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    Virtual(VirtualAddress),
    Real(RealAddress),
}

impl Operand {
    /// `bytes` further on.
    pub fn offset(self, bytes: u64) -> Operand {
        match self {
            Operand::Virtual(va) => Operand::Virtual(va.offset(bytes)),
            Operand::Real(r) => Operand::Real(r.offset(bytes as u32)),
        }
    }

    /// As an instruction address (a real one through its V=R alias).
    pub fn as_virtual(self) -> VirtualAddress {
        match self {
            Operand::Virtual(va) => va,
            Operand::Real(r) => VirtualAddress::vr(r),
        }
    }
}

/// `n` bytes at `at`, page by page; a page not in main store is an error, not a fault.
pub fn peek(cpu: &Cpu, at: Operand, n: usize) -> Result<Vec<u8>, String> {
    match at {
        Operand::Real(r) => cpu.mem.ram().get(r.index()..r.index() + n).map(<[u8]>::to_vec).ok_or_else(|| format!("real {:X}+{n:X} beyond main storage", r.bits())),
        Operand::Virtual(va) => {
            let mut out = Vec::with_capacity(n);
            let mut p = va;
            while out.len() < n {
                let k = (n - out.len()).min((PAGE_BYTES - p.page_offset()) as usize);
                let r = cpu.translate(p).ok_or_else(|| format!("{p}: not in main storage"))?;
                out.extend_from_slice(&cpu.mem.ram()[r.index()..r.index() + k]);
                p = p.offset(k as u64);
            }
            Ok(out)
        }
    }
}

/// The real address of `at` (none for a page not in main store).
pub fn real_of(cpu: &Cpu, at: Operand) -> Option<RealAddress> {
    match at {
        Operand::Real(r) => (r.index() < cpu.mem.ram().len()).then_some(r),
        Operand::Virtual(va) => cpu.translate(va),
    }
}

fn peek6(cpu: &Cpu, va: u64) -> Option<u64> {
    let b = peek(cpu, Operand::Virtual(VirtualAddress::new(va)), 6).ok()?;
    Some(u64::from_be_bytes([0, 0, b[0], b[1], b[2], b[3], b[4], b[5]]))
}

fn peek16(cpu: &Cpu, va: u64) -> Option<u64> {
    let b = peek(cpu, Operand::Virtual(VirtualAddress::new(va)), 2).ok()?;
    Some(u16::from_be_bytes([b[0], b[1]]) as u64)
}

/// Storage, 16 bytes a line: hex, EBCDIC, and T when the quadword carries its pointer tag.
pub fn dump(cpu: &Cpu, at: Operand, n: usize) -> String {
    let mut s = Vec::new();
    let mut off = 0;
    while off < n {
        let k = (n - off).min(16);
        let here = at.offset(off as u64);
        let label = match here {
            Operand::Virtual(va) => va.to_string(),
            Operand::Real(r) => format!("r:{r}"),
        };
        match peek(cpu, here, k) {
            Ok(b) => {
                let hx: Vec<String> = b.chunks(4).map(hex).collect();
                let txt: String = ebcdic(&b).chars().map(|c| if c.is_ascii_alphanumeric() || " #@$.,:;-_/()*&%+=<>?!'\"".contains(c) { c } else { '.' }).collect();
                let tag = real_of(cpu, here).is_some_and(|r| cpu.mem.tag(r));
                s.push(format!("{label}  {:<36} |{txt}|{}", hx.join(" "), if tag { " T" } else { "" }));
            }
            Err(e) => {
                s.push(format!("{label}  ({e})"));
                break;
            }
        }
        off += k;
    }
    s.join("\n")
}

pub fn dis_one(at: VirtualAddress, raw: &[u8]) -> String {
    solstice_cpu_impi::decode::decode(raw, at.bits() & 0xFFFF).map(|i| solstice_cpu_impi::disasm::text(&i, solstice_cpu_impi::disasm::Style::Architected)).unwrap_or_else(|| "?".into())
}

/// `n` instructions from `at`, the current one marked.
pub fn dis_n(view: &View<'_>, modules: &Modules, at: VirtualAddress, n: usize) -> String {
    let cpu = view.cpu;
    let mut s = vec![name(cpu, modules, at)];
    let mut p = at;
    for _ in 0..n {
        let Ok(b) = peek(cpu, Operand::Virtual(p), 1) else {
            s.push(format!("{p}  (not in main storage)"));
            break;
        };
        let k = solstice_cpu_impi::decode::ilen(b[0]);
        let raw = match peek(cpu, Operand::Virtual(p), k) {
            Ok(r) => r,
            Err(e) => {
                s.push(format!("{p}  ({e})"));
                break;
            }
        };
        let mark = if p.bits() == cpu.pc() { "=>" } else { "  " };
        s.push(format!("{mark} {p}  {:<12} {}", hex(&raw), dis_one(p, &raw)));
        p = p.offset(k as u64);
    }
    s.join("\n")
}

/// The last `n` instructions started (in `segment`, when named).
pub fn ring(view: &View<'_>, n: usize, segment: Option<SegmentId>) -> String {
    let mut chosen: Vec<_> = view.ring.iter().rev().filter(|e| segment.map_or(true, |s| e.at.segment() == s)).take(n).collect();
    chosen.reverse();
    let s: Vec<String> = chosen.iter().map(|e| format!("{:11} {} {:<12} {}", e.step, e.at, hex(e.bytes()), dis_one(e.at, e.bytes()))).collect();
    if s.is_empty() {
        "(the ring is empty)".into()
    } else {
        s.join("\n")
    }
}

/// `#MODULE+OFF (address)`: the bundle's map for a V=R address, else the nearest module head at
/// or below in the same segment (a 16-byte aligned start whose first byte is 5B/6F/97 with a
/// `10 7B name` block at +4/+6/+8/+A/+E); `~` = found by that scan.
pub fn name(cpu: &Cpu, modules: &Modules, at: VirtualAddress) -> String {
    if at.as_vr().is_some() {
        return format!("{} ({at})", modules.where_(at.bits()));
    }
    let segment = at.bits() & !0xFFFF & M48;
    let mut s = at.bits() & !0xF;
    for _ in 0..0x1000 {
        if let Ok(b) = peek(cpu, Operand::Virtual(VirtualAddress::new(s)), 0x18) {
            if matches!(b[0], 0x5B | 0x6F | 0x97) {
                for k in [4usize, 6, 8, 0xA, 0xE] {
                    if b[k] == 0x10 && b[k + 1] == 0x7B {
                        let end = (k + 9).min(b.len());
                        let n = trim(&ebcdic(&b[k + 1..end])).to_string();
                        return format!("~{n}+{:X} ({at})", at.bits() - s);
                    }
                }
            }
        }
        if s <= segment {
            break;
        }
        s -= 16;
    }
    at.to_string()
}

pub fn registers(cpu: &Cpu) -> String {
    let mut s = Vec::new();
    for i in (0..16).step_by(4) {
        let row: Vec<String> = (i..i + 4).map(|j| format!("B{j:X}={:012X}", cpu.b[j])).collect();
        s.push(format!("  {}", row.join("  ")));
    }
    // the same bits as the manual names them: R(n) = B(n)'s low halfword, r(k) = a byte of
    // R(8 + k/2) (SC21 p.2-1)
    for i in [0usize, 8] {
        let row: Vec<String> = (i..i + 8).map(|j| format!("{:04X}", cpu.r(Reg::new(j as u8)))).collect();
        s.push(format!("  R{i:X}-R{:X}  {}", i + 7, row.join(" ")));
    }
    let row: Vec<String> = (0..16).map(|k| format!("{:02X}", cpu.rb(ByteReg::new(k)))).collect();
    s.push(format!("  r0-rF  {}", row.join(" ")));
    s.join("\n")
}

fn tde(t: u64) -> Tde {
    Tde(RealAddress::new(t as u32))
}

/// The step, the task, the instruction address and its instruction, the registers.
pub fn info(cpu: &Cpu, modules: &Modules) -> String {
    let pc = VirtualAddress::new(cpu.pc());
    let mut s = Vec::new();
    let task = match cpu.cur {
        Some(t) => format!("TDE {t:06X} {} pri {:08X}", cpu.task_name(t), cpu.mem.u32(t.address() + 8)),
        None => "(wait state)".into(),
    };
    s.push(format!("step {}  task {task}  dispatching {}", cpu.steps, if cpu.disp_enabled { "on" } else { "OFF" }));
    s.push(format!("pc {}  IAR {:04X} CC {} ILC {}", name(cpu, modules, pc), cpu.iar, cpu.cc, cpu.ilc));
    let timer = |t: Option<u128>| t.map_or("off".to_string(), |t| format!("{t:016X}"));
    s.push(format!("tod {:016X}  clock comparator {}  interval timer 2 {}", cpu.clock.tod(), timer(cpu.clock.clkcmp), cpu.clock.it2.map_or("off".to_string(), |t| format!("{:016X} left", (t as i128 - cpu.clock.time as i128) as u64))));
    s.push(registers(cpu));
    if cpu.cur.is_some() {
        if let Ok(b) = peek(cpu, Operand::Virtual(pc), 1) {
            let k = solstice_cpu_impi::decode::ilen(b[0]);
            if let Ok(raw) = peek(cpu, Operand::Virtual(pc), k) {
                s.push(format!("=> {pc}  {:<12} {}", hex(&raw), dis_one(pc, &raw)));
            }
        }
    }
    s.join("\n")
}

fn cre(cpu: &Cpu, modules: &Modules, c: RealAddress) -> String {
    let st = cpu.mem.u32(c + 8) as u64;
    let ent0 = (st >> 16) & 0xFF;
    let (first, cnt) = ((ent0 >> 4) as usize, (ent0 & 15) as usize + 1);
    let iar = cpu.mem.u16(c + 0xC) as u64;
    let exc = cpu.mem.u16(c + 0x74);
    let saved: Vec<usize> = (0..cnt).map(|k| (first + k) & 15).collect();
    let b0 = saved.contains(&0).then(|| cpu.mem.u48(c + 0xE));
    let ret = match b0 {
        Some(b) => name(cpu, modules, VirtualAddress::new((b & !0xFFFF) | iar)),
        None => format!("IAR {iar:04X} (B0 not saved here)"),
    };
    let regs: Vec<String> = saved.iter().map(|&n| format!("B{n:X}={:012X}", cpu.mem.u48(c + 0xE + 6 * n as u32))).collect();
    // +74 is the exception code the processor stored (0 = an explicit SVL); VLIC's handler
    // rewrites it (a page fault it cannot serve becomes 80/81), so it is shown as found
    let what = if exc != 0 { format!("exception SVL (CRE+74 = {exc:04X})") } else { "SVL".into() };
    format!("  CRE {c:06X} {what}: caller {ret}  ILC {} CC-bits {:X}\n      saved {}", (st >> 8) & 7, st & 0xF, regs.join(" "))
}

/// The SVL chain (the current task's CREs in use) and the stack chain from frame register
/// B`frame` (SC21 p.9-29, p.10-362: each entry's head holds the forward offset, the
/// limit, the backward offset and the flags, bit 15 = the first entry).
pub fn backtrace(cpu: &Cpu, modules: &Modules, frame: usize) -> String {
    let mut s = Vec::new();
    let Some(t) = cpu.cur else { return "(wait state: no task)".into() };
    s.push(format!("#0 {}  (task TDE {t:06X} {})", name(cpu, modules, VirtualAddress::new(cpu.pc())), cpu.task_name(t)));
    let l = cpu.cre_chain(t);
    let inuse: Vec<RealAddress> = l.iter().copied().filter(|&x| cpu.mem.ram()[x.index() + 8] & 0x80 != 0).collect();
    s.push(format!("SVL chain ({} in use of {} CREs on the TDE):", inuse.len(), l.len()));
    for c in &inuse {
        s.push(cre(cpu, modules, *c));
    }
    s.push(format!("stack chain (frame register B{frame:X} = {:012X}):", cpu.b[frame]));
    let mut f = cpu.b[frame] & M48;
    let seg = f & !0xFFFF;
    let mut seen = BTreeSet::new();
    for depth in 0..64 {
        if !seen.insert(f) {
            s.push("  (loop)".into());
            break;
        }
        let (Some(fwd), Some(lim), Some(back), Some(fl)) = (peek16(cpu, f), peek16(cpu, f + 2), peek16(cpu, f + 4), peek16(cpu, f + 6)) else {
            s.push(format!("  {f:012X}: not in main storage"));
            break;
        };
        // the callee's entry registers, saved by its prologue at +18 (as VLIC's prologues save them): RE = the
        // return IAR its BAL/BALL left
        let ret = peek6(cpu, f + 0x18 + 6 * 13).map_or(String::new(), |v| format!(" saved RE {:04X}", v & 0xFFFF));
        s.push(format!("  #{depth} entry {f:012X}: next {fwd:04X} (size {:X}) limit {lim:04X} back {back:04X} flags {fl:04X}{ret}", fwd.wrapping_sub(f & 0xFFFF) & 0xFFFF));
        if fl & 1 != 0 {
            let head = peek(cpu, Operand::Virtual(VirtualAddress::new(seg)), 0x10).map(|b| hex(&b)).unwrap_or_else(|e| e);
            s.push(format!("  (first entry; stack header at {seg:012X}: {head})"));
            break;
        }
        if back == (f & 0xFFFF) {
            break;
        }
        f = seg | back;
    }
    s.join("\n")
}

/// One stack entry: its head and the register save area at +18.
pub fn frame(cpu: &Cpu, f: VirtualAddress) -> String {
    let mut s = vec![dump(cpu, Operand::Virtual(f), 8)];
    for n in 1..=14u64 {
        if let Some(v) = peek6(cpu, f.bits() + 0x18 + 6 * (n - 1)) {
            let note = if n == 14 { format!("  (return IAR {:04X}?)", v & 0xFFFF) } else { String::new() };
            s.push(format!("  +{:02X} B{n:X}={v:012X}{note}", 0x18 + 6 * (n - 1)));
        }
    }
    s.join("\n")
}

/// A TDE: its fields, saved registers, CREs in use and its bytes.
pub fn task(cpu: &Cpu, modules: &Modules, task: Tde) -> String {
    let t = task.0;
    if u64::from(t) + 0x100 > cpu.ms {
        return format!("TDE {t:X} beyond main storage");
    }
    let m8 = |a: RealAddress| cpu.mem.ram()[a.index()];
    let mut s = Vec::new();
    s.push(format!(
        "TDE {t:06X} name {}  flags {:02X}  pri {:08X}  ctl {:02X}  on queue {:012X}  TDQ {:012X}",
        cpu.task_name(task),
        m8(t),
        cpu.mem.u32(t + 8),
        m8(t + 0xC),
        cpu.mem.u48(t + 0x16),
        cpu.mem.u48(t + 0x1E),
    ));
    let st = cpu.mem.u32(t + 0x2C);
    let b0 = cpu.mem.u48(t + 0x32);
    let iar = cpu.mem.u16(t + 0x30) as u64;
    s.push(format!("saved IAR {} status {st:08X}", name(cpu, modules, VirtualAddress::new((b0 & !0xFFFF) | iar))));
    for i in (0..16).step_by(4) {
        let row: Vec<String> = (i..i + 4).map(|j| format!("B{j:X}={:012X}", cpu.mem.u48(t + 0x32 + 6 * j as u32))).collect();
        s.push(format!("  {}", row.join("  ")));
    }
    if Some(task) == cpu.cur {
        s.push("  (the current task: the live registers are in `info`)".into());
    }
    for c in cpu.cre_chain(task) {
        if m8(c + 8) & 0x80 != 0 {
            s.push(cre(cpu, modules, c));
        }
    }
    s.push(dump(cpu, Operand::Real(task.0), 0x100));
    s.join("\n")
}

/// The tasks the census has seen (`seen`), the ready ones and the current one: where each stands.
pub fn tasks(view: &View<'_>, modules: &Modules, seen: BTreeSet<u64>) -> String {
    let cpu = view.cpu;
    let ready: Vec<u64> = cpu.prime_tdq().and_then(|p| cpu.queue_elements(p, List::Tasks).ok()).unwrap_or_default().iter().map(|r| u64::from(r.bits())).collect();
    let mut all: BTreeSet<u64> = seen;
    all.extend(ready.iter().copied());
    all.extend(cpu.cur.map(u64::from));
    let mut s = vec![format!("prime TDQ: {}", ready.iter().map(|t| format!("{t:06X}")).collect::<Vec<_>>().join(" "))];
    for t in all {
        if t + 0x100 > cpu.ms {
            continue;
        }
        let mark = if Some(t) == cpu.cur.map(u64::from) { "*" } else if ready.contains(&t) { "r" } else { " " };
        let b0 = cpu.mem.u48(tde(t).0 + 0x32);
        let iar = cpu.mem.u16(tde(t).0 + 0x30) as u64;
        s.push(format!(
            "{mark} {t:06X} {:<16} pri {:08X} on {:012X} at {}",
            cpu.task_name(tde(t)),
            cpu.mem.u32(tde(t).0 + 8),
            cpu.mem.u48(tde(t).0 + 0x16),
            name(cpu, modules, VirtualAddress::new((b0 & !0xFFFF) | iar))
        ));
    }
    s.join("\n")
}

/// Every place in main store holding `pattern` (at most 64), with the page each frame holds.
pub fn find(cpu: &Cpu, pattern: &[u8]) -> String {
    let ram = &cpu.mem.ram()[..cpu.ms as usize];
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(k) = ram[i..].windows(pattern.len()).position(|w| w == pattern) {
        let r = RealAddress::new((i + k) as u32);
        let page = cpu.page_of_frame(r).map_or("(V=R or no page)".to_string(), |v| format!("{v:012X}"));
        let tag = if cpu.mem.tag(r) { " T" } else { "" };
        out.push(format!("real {r:06X}  page {page}{tag}"));
        if out.len() == 64 {
            out.push("(first 64)".into());
            break;
        }
        i += k + 1;
    }
    if out.is_empty() {
        out.push("not found in main storage".into());
    }
    out.join("\n")
}

/// The page-directory entry of the frame holding `at` (SC21 p.10-199; the AS/400 fields, as
/// VLIC uses them: byte 0 flags, +4 the pin count, +8..+0D the page's VA, +0D the status bits 80
/// valid / 20 change), with the model's change, lookaside-change and reference bits for it.
pub fn pd(cpu: &Cpu, at: Operand) -> String {
    let Some(r) = real_of(cpu, at) else { return format!("{}: not in main storage", match at { Operand::Virtual(v) => v.to_string(), Operand::Real(r) => format!("r:{r}") }) };
    let f = u64::from(r.bits()) >> 9;
    let pd = cpu.mem.u48(RealAddress::new(0x1A)) & 0xFFFF_FFFF;
    let e = pd + 32 * f;
    if pd < 0x1000 || e + 32 > cpu.ms {
        return format!("frame {:06X}: no page directory (MCA+1A = {pd:X})", f << 9);
    }
    let b = &cpu.mem.ram()[e as usize..e as usize + 32];
    let frame = solstice_cpu_impi::address::Frame::new(f as u32);
    let rf = cpu.referenced(frame);
    let va = u64::from_be_bytes([0, 0, b[8], b[9], b[10], b[11], b[12], b[13]]);
    format!(
        "frame {:06X}: PD entry r:{e:06X}\n  {}\n  {}\n  flags {:02X}  pins {:02X}  VA field {va:012X} (page {:012X})  +0D {:02X} ({}{})\n  model bits: chg {} lbchg {} ref {}",
        f << 9,
        hex(&b[..16]),
        hex(&b[16..]),
        b[0],
        b[4],
        va & !0x1FF,
        b[13],
        if b[13] & 0x80 != 0 { "valid" } else { "not valid" },
        if b[13] & 0x20 != 0 { ", change" } else { "" },
        cpu.chg.contains(frame),
        cpu.lbchg.contains(frame),
        rf,
    )
}
