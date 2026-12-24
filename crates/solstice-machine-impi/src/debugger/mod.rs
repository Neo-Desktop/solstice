//! The debugger: breakpoints, exception traps and watchpoints that pause the processor at an
//! instruction boundary and serve a command line over TCP until told to go on.
//!
//! While paused the whole machine waits: its time is the step count, so nothing moves. After
//! `c`, `s` or `until` the reply is `running`, and the next pause writes its report (first line
//! `TRAP ...`, ending with `.`) to the same connection. A client that connects while the
//! machine runs waits for the next pause; one that sends a line while it runs stops it within a
//! few hundred thousand steps (`TRAP interrupted`), and the line is then served as a command.
//!
//! The debugger outlives the processor: when the system IPLs again (the LIC install's re-IPL
//! from the disk), it moves to the new processor with its listener, its breakpoints and its
//! connection ([`Debugger::reset_for_ipl`]); the client gets one block, first line `NOTE ...`.
//!
//! A watchpoint on a virtual address also sees a store that reaches its page through the V=R
//! alias of the frame holding it, and the stores the processor makes between instructions (an
//! IOP's transfer, a delivery, an op-end), reported as such. It reports the page's mapping too:
//! a page directory entry's VA field changing so that the page enters or leaves a frame.
//!
//! It is an [`Observer`]: its hooks only read the machine; what it changes (`set`, `w`), it
//! changes in a pause, through [`Trapped`].

mod breakpoint;
mod client;
mod command;
mod show;

use std::collections::BTreeSet;
use std::io::Write as _;

use breakpoint::{Breakpoint, BreakpointId, Trigger, Watched};
use client::{Client, Line};
use command::{Command, HELP};
use show::Operand;

use solstice_cpu_impi::address::{RealAddress, Step, VirtualAddress};
use crate::Modules;
use solstice_cpu_impi::system::observe::{Exception, Flow, Instruction, Observer, Read, Resume, Store, Trapped, View};
use solstice_cpu_impi::system::{hex, Halt, StoreBy};
fn real(bits: u64) -> RealAddress {
    RealAddress::new(bits as u32)
}

/// How often, in instructions, a running machine looks for a client's line.
const POLL_EVERY: u32 = 1 << 18;

/// A watched access, noted while an instruction runs and reported after it.
#[derive(Clone, Debug)]
struct WatchHit {
    id: BreakpointId,
    write: bool,
    va: Option<u64>,
    real: u64,
    len: usize,
    old: Vec<u8>,
    new: Vec<u8>,
    /// Stored by an IOP's transfer, not by an instruction.
    dma: bool,
    /// A virtual watch met through the V=R alias of the page's frame.
    alias: bool,
    /// Made while an instruction executed (else between instructions).
    in_instruction: bool,
    /// Not a store but a mapping: the watched page entered or left a frame.
    map: Option<String>,
}

/// A pause asked for, served when the processor hands the debugger the machine.
#[derive(Clone, Debug)]
struct Pending {
    why: String,
    /// Asked before an instruction: resuming must not stop there again.
    before_instruction: bool,
    /// At a halt the run ends in: the machine is held for a postmortem.
    held: bool,
}

/// The debugger: its listener, its breakpoints, and the connection while one is open.
pub struct Debugger {
    client: Client,
    breakpoints: Vec<Breakpoint>,
    next_id: u32,
    /// The fast tests of the step path.
    instruction_breaks: BTreeSet<VirtualAddress>,
    exception_breaks: bool,
    value_watches: bool,
    access_watches: bool,
    /// Stop before the instruction that runs when the step count is this.
    step_target: Option<Step>,
    /// Do not stop again here: the place a pause before an instruction resumes from.
    resume_skip: Option<(Step, VirtualAddress)>,
    hit: Option<WatchHit>,
    in_instruction: bool,
    /// Value watches armed: the real ranges written since the last instruction boundary.
    written: Vec<(u64, usize)>,
    poll: u32,
    modules: Modules,
    log: std::fs::File,
    pending: Option<Pending>,
    /// Commands to run at the first instruction (the operator's first ones).
    first_commands: Vec<String>,
    /// What the operator's log is told.
    notes: Vec<String>,
    /// `q` was served: the connection closes once the reply is sent.
    closing: bool,
    /// The wait census, as the machine hands it over at the attach (`census`, `tasks`).
    census: Option<std::rc::Rc<crate::Census>>,
}

/// One inspect command over a machine that is not running (a snapshot read offline): `help`,
/// `i`, `bt`, `frame`, `x`, `save`, `dis`, `ring`, `tde`, `tasks`, `census`, `pd`, `find`,
/// `where`, as the debugger answers them; a command that modifies or runs the machine is refused.
/// `census`: the wait census the snapshot carried, when it did.
pub fn offline(view: &View<'_>, census: Option<&crate::Census>, modules: &Modules, line: &str) -> Result<String, String> {
    let cpu = view.cpu;
    if line.trim().is_empty() {
        return Err("a command (help)".into());
    }
    Ok(match Command::parse(line, cpu)? {
        Command::Help => HELP.lines().take_while(|l| !l.starts_with("modify:")).collect::<Vec<_>>().join("\n"),
        Command::Info => show::info(cpu, modules),
        Command::Backtrace { frame } => show::backtrace(cpu, modules, frame),
        Command::Frame(at) => show::frame(cpu, at),
        Command::Examine { at, len } => show::dump(cpu, at, len),
        Command::Save { at, len, file } => {
            let mut out = Vec::with_capacity(len);
            let mut why = String::new();
            while out.len() < len {
                let k = (len - out.len()).min(0x200);
                match show::peek(cpu, at.offset(out.len() as u64), k) {
                    Ok(b) => out.extend_from_slice(&b),
                    Err(e) => {
                        why = format!(" (stopped: {e})");
                        break;
                    }
                }
            }
            match std::fs::write(&file, &out) {
                Ok(()) => format!("{:X} bytes to {}{why}", out.len(), file.display()),
                Err(e) => return Err(format!("{}: {e}", file.display())),
            }
        }
        Command::Disassemble { at, count } => show::dis_n(view, modules, at, count),
        Command::Ring { count, segment } => show::ring(view, count, segment),
        Command::Task(t) => show::task(cpu, modules, t),
        Command::Tasks => show::tasks(view, modules, census.map(|c| c.records().tdes_seen.clone()).unwrap_or_default()),
        Command::Census => census.map_or_else(|| NO_CENSUS.to_string(), |c| c.report(cpu, &crate::module_at).join("\n")),
        Command::Pd(at) => show::pd(cpu, at),
        Command::Find(pattern) => show::find(cpu, &pattern),
        Command::Where(at) => show::name(cpu, modules, at),
        _ => return Err("the snapshot is read, not run: only the inspect commands (help)".into()),
    })
}

/// What `census` and `tasks` answer with no census handed over.
const NO_CENSUS: &str = "no wait census: the machine did not hand one to the debugger";

impl Debugger {
    /// Listen on `addr`. Log-mode reports go to the file `log` (appended).
    pub fn listen(addr: std::net::SocketAddr, modules: Modules, log: &std::path::Path) -> std::io::Result<Debugger> {
        let log = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
        Ok(Debugger {
            client: Client::listen(&addr.to_string())?,
            breakpoints: Vec::new(),
            next_id: 1,
            instruction_breaks: BTreeSet::new(),
            exception_breaks: false,
            value_watches: false,
            access_watches: false,
            step_target: None,
            closing: false,
            resume_skip: None,
            hit: None,
            in_instruction: false,
            written: Vec::new(),
            poll: POLL_EVERY,
            modules,
            log,
            pending: None,
            first_commands: Vec::new(),
            notes: Vec::new(),
            census: None,
        })
    }

    /// The address the debugger listens on: the port taken when port 0 was asked for.
    pub fn addr(&self) -> std::net::SocketAddr {
        self.client.addr()
    }

    /// The wait census this debugger reads (`census`, `tasks`): the machine's, handed over at
    /// the attach and again at each IPL's.
    pub fn census(&mut self, census: std::rc::Rc<crate::Census>) {
        self.census = Some(census);
    }

    /// `commands` run before the first instruction, their answers in the notes.
    pub fn first(&mut self, commands: &[String]) {
        self.first_commands = commands.iter().map(|c| c.trim()).filter(|c| !c.is_empty()).map(str::to_string).collect();
    }

    /// While a pause waits for a client or a command, `f` is asked a few times a second; true
    /// ends the pause: every breakpoint is deleted and the run goes on (to stop, as asked).
    pub fn abandon_when(&mut self, f: Box<dyn Fn() -> bool>) {
        self.client.abandon_when(f);
    }

    /// What the operator's log is to be told since the last look.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// The processor was reset for the next IPL and this debugger moves to the new one: the
    /// names come from the new load, the per-processor notes go, the listener, the connection,
    /// the breakpoints and the step target stay (the step count runs on across IPLs). Returns
    /// what the client is told.
    pub fn reset_for_ipl(&mut self, modules: Modules, ipl: u32) -> String {
        self.modules = modules;
        self.hit = None;
        self.in_instruction = false;
        self.resume_skip = None;
        self.pending = None;
        self.poll = POLL_EVERY;
        let kept: Vec<String> = self.breakpoints.iter().map(Breakpoint::to_string).collect();
        let text = format!(
            "NOTE IPL {ipl}: the processor was reset and IPLs again; the debugger carries over with {} breakpoint{}{}{}",
            kept.len(),
            if kept.len() == 1 { "" } else { "s" },
            if kept.is_empty() { "" } else { "\n" },
            kept.join("\n")
        );
        self.client.send(&text);
        text
    }

    fn rearm(&mut self) {
        self.instruction_breaks = self.breakpoints.iter().filter_map(|b| if let Trigger::Instruction(at) = b.trigger { Some(at) } else { None }).collect();
        self.exception_breaks = self.breakpoints.iter().any(|b| matches!(b.trigger, Trigger::Exception { .. }));
        self.value_watches = self.breakpoints.iter().any(|b| matches!(b.trigger, Trigger::Value(_)));
        self.access_watches = self.value_watches || self.breakpoints.iter().any(|b| matches!(b.trigger, Trigger::Access { .. }));
    }

    fn say(&mut self, text: &str) {
        // a report the log cannot take goes to the operator's log instead
        if writeln!(self.log, "{text}").is_err() {
            self.notes.push(text.to_string());
        }
    }

    /// A hit that only reports (a `log` breakpoint), or a pause asked for.
    fn hit_or_log(&mut self, view: &View<'_>, why: String, log: bool, with_backtrace: bool, before_instruction: bool) -> Flow {
        if log {
            let mut report = format!("LOG {why}\n{}", show::info(view.cpu, &self.modules));
            if with_backtrace {
                report = format!("{report}\n{}", show::backtrace(view.cpu, &self.modules, 3));
            }
            self.say(&report);
            Flow::Run
        } else {
            self.pending = Some(Pending { why, before_instruction, held: false });
            Flow::Trap
        }
    }

    /// Before the instruction at `at`: the step target, a breakpoint there, or a client's line.
    fn check_before(&mut self, view: &View<'_>, at: VirtualAddress) -> Flow {
        let step = Step(view.cpu.steps);
        if self.resume_skip.take() == Some((step, at)) {
            return Flow::Run;
        }
        let task = view.cpu.cur;
        let mut why = Vec::new();
        let mut stop = false;
        if self.step_target.is_some_and(|t| step >= t) {
            self.step_target = None;
            why.push(format!("step {step}"));
            stop = true;
        }
        if self.instruction_breaks.contains(&at) {
            for b in self.breakpoints.iter_mut() {
                if b.trigger == Trigger::Instruction(at) && b.applies_to(task) && b.hit() {
                    why.push(format!("breakpoint {} at {at} (hit {})", b.id, b.hits));
                    stop |= !b.log;
                }
            }
        }
        self.poll -= 1;
        if self.poll == 0 {
            self.poll = POLL_EVERY;
            if self.client.interrupted() {
                why.push("interrupted".into());
                stop = true;
            }
        }
        if why.is_empty() {
            return Flow::Run;
        }
        self.hit_or_log(view, why.join("; "), !stop, false, true)
    }

    /// An access to real `r` (`va`: the virtual address it named, if any; else `alias`: the
    /// address of the page the frame holds): the first watchpoint it meets.
    fn note(&mut self, write: bool, va: Option<u64>, alias: Option<u64>, r: u64, old: &[u8], new: &[u8]) {
        if write && self.value_watches {
            self.written.push((r, new.len()));
        }
        if self.hit.is_some() {
            return;
        }
        let n = new.len() as u64;
        for b in &self.breakpoints {
            let Trigger::Access { watched, read, write: w } = b.trigger else { continue };
            if (write && !w) || (!write && !read) {
                continue;
            }
            let (a, through_alias) = match watched {
                Watched::Real { .. } => (Some(r), false),
                Watched::Virtual { .. } => match va {
                    Some(v) => (Some(v), false),
                    None => (alias, true),
                },
            };
            if a.is_some_and(|a| watched.meets(a, n)) {
                self.hit = Some(WatchHit {
                    id: b.id,
                    write,
                    va: va.or(if through_alias { alias } else { None }),
                    real: r,
                    len: new.len(),
                    old: old.to_vec(),
                    new: new.to_vec(),
                    dma: false,
                    alias: through_alias,
                    in_instruction: self.in_instruction,
                    map: None,
                });
                return;
            }
        }
    }

    /// A page directory entry's VA field changed: frame `f` now holds `new_page` (0 =
    /// nothing), held `old_page` before. A virtual watchpoint on a page entering or leaving the
    /// frame reports it, with the watched bytes as the frame holds them at that moment.
    fn note_map(&mut self, view: &View<'_>, f: u64, old_page: u64, new_page: u64) {
        if self.hit.is_some() {
            return;
        }
        for b in &self.breakpoints {
            let Trigger::Access { watched: Watched::Virtual { from, to }, .. } = b.trigger else { continue };
            let (lo, hi) = (from.bits(), to.bits());
            let (plo, phi) = (lo & !0x1FF, (hi - 1) & !0x1FF);
            let (old_in, new_in) = (old_page != 0 && old_page >= plo && old_page <= phi, new_page != 0 && new_page >= plo && new_page <= phi);
            if !old_in && !new_in {
                continue;
            }
            let page = if new_in { new_page } else { old_page };
            let (wlo, whi) = (lo.max(page), hi.min(page + 0x200));
            let at = ((f << 9) + (wlo - page)) as usize;
            let now = view.cpu.mem.ram()[at..at + whi.saturating_sub(wlo).min(0x40) as usize].to_vec();
            let text = if new_in && old_in {
                format!("frame {:06X} remapped from page {old_page:012X} to {new_page:012X}; watched bytes now {}", f << 9, hex(&now))
            } else if new_in {
                let held = if old_page == 0 { "nothing".to_string() } else { format!("page {old_page:012X}") };
                format!("page {new_page:012X} mapped into frame {:06X} (the frame held {held}); watched bytes now {}", f << 9, hex(&now))
            } else {
                let holds = if new_page == 0 { "nothing".to_string() } else { format!("page {new_page:012X}") };
                format!("page {old_page:012X} unmapped from frame {:06X} (now {holds}); watched bytes were {}", f << 9, hex(&now))
            };
            self.hit = Some(WatchHit {
                id: b.id,
                write: true,
                va: Some(wlo),
                real: at as u64,
                len: 0,
                old: Vec::new(),
                new: Vec::new(),
                dma: false,
                alias: false,
                in_instruction: self.in_instruction,
                map: Some(text),
            });
            return;
        }
    }

    /// The first value watch whose bytes now stand in main store overlapping one of `ranges`:
    /// its id and the real address of the match.
    fn value_hit(&self, view: &View<'_>, ranges: &[(u64, usize)]) -> Option<(BreakpointId, u64)> {
        let task = view.cpu.cur;
        for b in &self.breakpoints {
            let Trigger::Value(pattern) = &b.trigger else { continue };
            if !b.applies_to(task) {
                continue;
            }
            let n = pattern.len() as u64;
            for &(r, len) in ranges {
                let lo = r.saturating_sub(n - 1);
                let hi = (r + len as u64 + n - 1).min(view.cpu.ms);
                if hi < lo + n {
                    continue;
                }
                let window = &view.cpu.mem.ram()[lo as usize..hi as usize];
                if let Some(k) = window.windows(n as usize).position(|w| w.iter().zip(pattern).all(|(x, p)| p.map_or(true, |p| p == *x))) {
                    return Some((b.id, lo + k as u64));
                }
            }
        }
        None
    }

    /// The pause: the report to the client, then its commands until one goes on.
    fn serve(&mut self, why: &str, held: bool, machine: &mut Trapped<'_>) -> Resume {
        let banner = format!("TRAP {why}\n{}", show::info(machine.cpu, &self.modules));
        let mut need_banner = true;
        loop {
            if need_banner {
                if !self.client.connected(&banner, held) {
                    return self.give_up();
                }
                self.client.send(&banner);
                need_banner = false;
            }
            let line = match self.client.read_line() {
                Line::Got(l) => l,
                Line::Gone => {
                    // the report goes to the next client to connect
                    need_banner = true;
                    continue;
                }
                Line::Abandon => return self.give_up(),
            };
            if line.is_empty() {
                self.client.send("");
                continue;
            }
            let (text, resume) = match Command::parse(&line, machine.cpu) {
                Ok(Command::Retry) if machine.at_exception => ("retrying the instruction (the exception is not delivered)".into(), Some(Resume::Retry)),
                Ok(Command::Retry) => ("error: retry is only for an exception trap".into(), None),
                Ok(c) => self.execute(c, machine),
                Err(e) => (format!("error: {e}"), None),
            };
            match resume {
                Some(r) => {
                    let t = if r == Resume::Quit { "quitting" } else { "running" };
                    let sep = if text.is_empty() { "" } else { "\n" };
                    self.client.send(&format!("{text}{sep}{t}"));
                    if std::mem::take(&mut self.closing) {
                        self.client.close();
                    }
                    return r;
                }
                None => self.client.send(&text),
            }
        }
    }

    /// The operator's stop signal came while paused: detach, so the run reaches its own stop.
    fn give_up(&mut self) -> Resume {
        eprintln!("IMPI debugger: a stop signal while trapped -- detaching");
        self.client.send("a stop signal: the debugger detaches");
        self.breakpoints.clear();
        self.step_target = None;
        self.rearm();
        Resume::Run
    }

    fn execute(&mut self, command: Command, machine: &mut Trapped<'_>) -> (String, Option<Resume>) {
        let view = machine.view();
        let cpu = view.cpu;
        let shown = |text: String| (text, None);
        match command {
            Command::Help => shown(HELP.to_string()),
            Command::Info => shown(show::info(cpu, &self.modules)),
            Command::Backtrace { frame } => shown(show::backtrace(cpu, &self.modules, frame)),
            Command::Frame(at) => shown(show::frame(cpu, at)),
            Command::Examine { at, len } => shown(show::dump(cpu, at, len)),
            Command::Save { at, len, file } => {
                let mut out = Vec::with_capacity(len);
                let mut why = String::new();
                while out.len() < len {
                    let k = (len - out.len()).min(0x200);
                    match show::peek(cpu, at.offset(out.len() as u64), k) {
                        Ok(b) => out.extend_from_slice(&b),
                        Err(e) => {
                            why = format!(" (stopped: {e})");
                            break;
                        }
                    }
                }
                match std::fs::write(&file, &out) {
                    Ok(()) => shown(format!("{:X} bytes to {}{why}", out.len(), file.display())),
                    Err(e) => shown(format!("error: {}: {e}", file.display())),
                }
            }
            Command::Disassemble { at, count } => shown(show::dis_n(&view, &self.modules, at, count)),
            Command::Ring { count, segment } => shown(show::ring(&view, count, segment)),
            Command::Task(t) => shown(show::task(cpu, &self.modules, t)),
            Command::Tasks => shown(show::tasks(&view, &self.modules, self.census.as_ref().map(|c| c.records().tdes_seen.clone()).unwrap_or_default())),
            Command::Census => shown(self.census.as_ref().map_or_else(|| NO_CENSUS.to_string(), |c| c.report(cpu, &crate::module_at).join("\n"))),
            Command::Pd(at) => shown(show::pd(cpu, at)),
            Command::Find(pattern) => shown(show::find(cpu, &pattern)),
            Command::Where(at) => shown(show::name(cpu, &self.modules, at)),
            Command::Set { register, value } => {
                register.write(machine.cpu, value);
                shown(show::registers(machine.cpu))
            }
            Command::Write { at, bytes } => match self.write(machine, at, &bytes) {
                Ok(()) => shown(show::dump(machine.cpu, at, bytes.len().max(16))),
                Err(e) => shown(format!("error: {e}")),
            },
            Command::Arm { trigger, task, log, ignore } => {
                let id = BreakpointId(self.next_id);
                self.next_id += 1;
                let b = Breakpoint { id, trigger, task, log, ignore, hits: 0 };
                let text = b.to_string();
                self.breakpoints.push(b);
                self.rearm();
                shown(text)
            }
            Command::List => {
                let mut s: Vec<String> = self.breakpoints.iter().map(Breakpoint::to_string).collect();
                if let Some(t) = self.step_target {
                    s.push(format!("step target {t}"));
                }
                if s.is_empty() {
                    s.push("no breakpoints".into());
                }
                shown(s.join("\n"))
            }
            Command::Delete(None) => {
                self.breakpoints.clear();
                self.rearm();
                shown("deleted".into())
            }
            Command::Delete(Some(id)) => {
                let n = self.breakpoints.len();
                self.breakpoints.retain(|b| b.id != id);
                if self.breakpoints.len() == n {
                    return shown(format!("error: no breakpoint {id}"));
                }
                self.rearm();
                shown("deleted".into())
            }
            Command::Continue => (String::new(), Some(Resume::Run)),
            Command::Step(n) => {
                self.step_target = Some(Step(cpu.steps + n));
                (String::new(), Some(Resume::Run))
            }
            Command::Until(step) => {
                self.step_target = Some(step);
                (String::new(), Some(Resume::Run))
            }
            Command::Detach => {
                self.breakpoints.clear();
                self.step_target = None;
                self.rearm();
                ("all breakpoints deleted".into(), Some(Resume::Run))
            }
            Command::Stop => shown("stopped".into()),
            Command::Retry => shown("error: retry is only for an exception trap".into()),
            Command::Quit => {
                self.breakpoints.clear();
                self.step_target = None;
                self.rearm();
                self.closing = true;
                ("all breakpoints deleted; the session closes".into(), Some(Resume::Run))
            }
            Command::Kill => (String::new(), Some(Resume::Quit)),
        }
    }

    /// `bytes` at `at`, page by page: stored by the processor when the pause ends.
    fn write(&mut self, machine: &mut Trapped<'_>, at: Operand, bytes: &[u8]) -> Result<(), String> {
        let mut off = 0;
        while off < bytes.len() {
            let (real, k, va) = match at.offset(off as u64) {
                Operand::Real(r) => (r, bytes.len() - off, None),
                Operand::Virtual(va) => {
                    let k = (bytes.len() - off).min((solstice_cpu_impi::address::PAGE_BYTES - va.page_offset()) as usize);
                    let r = machine.cpu.translate(va).ok_or_else(|| format!("{va}: not in main storage"))?;
                    (r, k, Some(va))
                }
            };
            if !machine.write(real, va, &bytes[off..off + k]) {
                return Err("beyond main storage".into());
            }
            off += k;
        }
        Ok(())
    }
}

impl Observer for Debugger {
    fn before(&mut self, view: &View<'_>, at: VirtualAddress) -> Flow {
        if !self.first_commands.is_empty() {
            self.pending = Some(Pending { why: String::new(), before_instruction: true, held: false });
            return Flow::Trap;
        }
        self.check_before(view, at)
    }

    fn executing(&mut self, _view: &View<'_>, _insn: &Instruction<'_>) {
        self.in_instruction = true;
    }

    fn retired(&mut self, view: &View<'_>, insn: &Instruction<'_>) -> Flow {
        self.in_instruction = false;
        let task = view.cpu.cur;
        if self.value_watches && !self.written.is_empty() {
            let ranges = std::mem::take(&mut self.written);
            if let Some((id, at)) = self.value_hit(view, &ranges) {
                let b = self.breakpoints.iter_mut().find(|b| b.id == id).expect("the value watch just found");
                if b.hit() {
                    let (hits, log) = (b.hits, b.log);
                    let page = view.cpu.page_of_frame(real(at)).map_or("(V=R or no page)".to_string(), |v| format!("{v:012X}"));
                    let q = at & !15;
                    let bytes = hex(&view.cpu.mem.ram()[q as usize..q as usize + 32]);
                    let tag = if view.cpu.mem.tag(real(q)) { "tagged" } else { "untagged" };
                    let why = format!(
                        "value watch {id} hit {hits}: the bytes now at real {at:06X} (page {page}); quad {q:06X}.. {bytes} ({tag}), by {} {}",
                        insn.at,
                        show::dis_one(insn.at, insn.bytes)
                    );
                    if self.hit_or_log(view, why, log, false, false) == Flow::Trap {
                        return Flow::Trap;
                    }
                }
            }
        }
        let Some(h) = self.hit.take() else { return Flow::Run };
        let Some(b) = self.breakpoints.iter_mut().find(|b| b.id == h.id) else { return Flow::Run };
        if !b.applies_to(task) || !b.hit() {
            return Flow::Run;
        }
        let (id, hits, log) = (b.id, b.hits, b.log);
        let insn_text = format!("{} {}", insn.at, show::dis_one(insn.at, insn.bytes));
        let why = match &h.map {
            Some(map) => format!("watch {id} hit {hits}: {map}, by {insn_text}"),
            None => {
                let at = match h.va {
                    Some(v) if h.alias => format!("{v:012X} through the real alias (real {:06X})", h.real),
                    Some(v) => format!("{v:012X} (real {:06X})", h.real),
                    None => format!("real {:06X}", h.real),
                };
                let what = if h.write { format!("write {} bytes at {at}: {} -> {}", h.len, hex(&h.old), hex(&h.new)) } else { format!("read {} bytes at {at}: {}", h.len, hex(&h.new)) };
                let by = if h.dma {
                    format!("by a bus transfer (DMA), seen after {insn_text}")
                } else if !h.in_instruction {
                    format!("by the emulator between instructions (a delivery, an op-end, a page directory entry), seen after {insn_text}")
                } else {
                    format!("by {insn_text}")
                };
                // a write: whether the quadword it reached carries its pointer tag afterwards
                let tagged = if !h.write {
                    ""
                } else if view.cpu.mem.tag(real(h.real & !15)) {
                    ", quad tagged"
                } else {
                    ", quad untagged"
                };
                format!("watch {id} hit {hits}: {what}{tagged}, {by}")
            }
        };
        self.hit_or_log(view, why, log, false, false)
    }

    fn watches_reads(&self) -> bool {
        self.access_watches
    }

    fn read(&mut self, view: &View<'_>, read: &Read<'_>) {
        let r = u64::from(read.at);
        let alias = if read.va.is_none() { view.cpu.page_of_frame(read.at).map(u64::from) } else { None };
        self.note(false, read.va.map(VirtualAddress::bits), alias, r, read.bytes, read.bytes);
    }

    fn watches_stores(&self) -> bool {
        self.access_watches
    }

    fn store(&mut self, view: &View<'_>, store: &Store<'_>) {
        let r = u64::from(store.at);
        let old = store.old.unwrap_or_default();
        match store.by {
            // the debugger's own writes are the operator's: no watch reports them
            StoreBy::Observer { .. } => return,
            StoreBy::Dma => {
                self.note(true, None, view.cpu.page_of_frame(store.at).map(u64::from), r, old, store.new);
                if let Some(h) = self.hit.as_mut() {
                    if h.real == r && h.new == store.new {
                        h.dma = true;
                    }
                }
                return;
            }
            StoreBy::Instruction { va, .. } if va.as_vr().is_none() => self.note(true, Some(va.bits()), None, r, old, store.new),
            StoreBy::Instruction { .. } | StoreBy::Processor => self.note(true, None, view.cpu.page_of_frame(store.at).map(u64::from), r, old, store.new),
        }
        // the page directory entries whose VA field the store changed: a page moved
        for t in view.cpu.pd_touches(store.at, old) {
            if t.va_field && t.old_page != t.new_page {
                self.note_map(view, t.e, t.old_page, t.new_page);
            }
        }
    }

    fn exception(&mut self, view: &View<'_>, e: &Exception<'_>) -> Flow {
        if !self.exception_breaks {
            return Flow::Run;
        }
        let task = view.cpu.cur;
        let mut why = Vec::new();
        let mut stop = false;
        for b in self.breakpoints.iter_mut() {
            if let Trigger::Exception { code, at } = b.trigger {
                if code.map_or(true, |c| c == e.code) && at.map_or(true, |a| a == e.at) && b.applies_to(task) && b.hit() {
                    why.push(format!("exception {:02X} ({}) at {}, break {} hit {}", e.code, e.why, e.at, b.id, b.hits));
                    stop |= !b.log;
                }
            }
        }
        if why.is_empty() {
            return Flow::Run;
        }
        self.hit_or_log(view, why.join("; "), !stop, true, false)
    }

    fn idle(&mut self, _view: &View<'_>) -> Flow {
        if !self.client.interrupted() {
            return Flow::Run;
        }
        self.pending = Some(Pending { why: "interrupted in the wait state (every task waits)".into(), before_instruction: false, held: false });
        Flow::Trap
    }

    fn halted(&mut self, _view: &View<'_>, halt: &Halt) -> Flow {
        if matches!(halt, Halt::Observed(_)) {
            return Flow::Run;
        }
        self.pending = Some(Pending { why: format!("halt: {halt}"), before_instruction: false, held: true });
        Flow::Trap
    }

    fn trapped(&mut self, machine: &mut Trapped<'_>) -> Resume {
        let Some(mut pending) = self.pending.take() else { return Resume::Run };
        if !self.first_commands.is_empty() {
            // the operator's first commands, then this instruction as any other
            for line in std::mem::take(&mut self.first_commands) {
                let text = match Command::parse(&line, machine.cpu) {
                    Ok(c) => self.execute(c, machine).0,
                    Err(e) => format!("error: {e}"),
                };
                self.notes.push(format!("{line}: {text}"));
            }
            let at = VirtualAddress::new(machine.cpu.pc());
            if self.check_before(&machine.view(), at) != Flow::Trap {
                return Resume::Run;
            }
            pending = self.pending.take().expect("a pause asked for");
        }
        let resume = self.serve(&pending.why, pending.held, machine);
        if pending.before_instruction && resume != Resume::Quit {
            // resuming at the same place must not stop at the same breakpoint again
            self.resume_skip = Some((Step(machine.cpu.steps), VirtualAddress::new(machine.cpu.pc())));
        }
        resume
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_impi::system::{HlicLayout, NoBus, SysImpi};

    fn cpu() -> SysImpi<NoBus> {
        let hlic = HlicLayout { hash_table: RealAddress::new(0x9000), hash_entries: 0x100, spare_messages: RealAddress::new(0xA000), frame_word_shift: 0 };
        SysImpi::from_image(vec![0u8; 0x10000], hlic, NoBus)
    }

    /// Port 0 asks for any free port: the debugger names the one it took, so two runs side by
    /// side each get their own and the session can name it.
    #[test]
    fn a_debugger_on_port_zero_names_the_port_it_took() {
        let log = std::env::temp_dir().join(format!("solstice-impi-debugger-port-{}.log", std::process::id()));
        let any: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let a = Debugger::listen(any, Modules::from_entries(Vec::new()), &log).unwrap();
        let b = Debugger::listen(any, Modules::from_entries(Vec::new()), &log).unwrap();
        assert!(a.addr().port() != 0 && b.addr().port() != 0 && a.addr() != b.addr(), "{} {}", a.addr(), b.addr());
        assert!(std::net::TcpStream::connect(a.addr()).is_ok(), "it listens where it says");
        let _ = std::fs::remove_file(log);
    }

    #[test]
    fn a_snapshot_answers_the_inspect_commands_and_refuses_the_rest() {
        let c = cpu();
        let modules = Modules::from_entries(Vec::new());
        let ask = |line: &str| offline(&c.view(), None, &modules, line);
        assert!(ask("help").unwrap().starts_with("inspect:"));
        assert!(!ask("help").unwrap().contains("modify:"), "the help offline lists only what it answers");
        assert!(ask("x r:100 10").is_ok());
        assert!(ask("where r:100").is_ok());
        assert_eq!(ask("census"), Ok(NO_CENSUS.to_string()));
        for refused in ["b 100", "c", "s", "set B1 5", "w r:100 00"] {
            assert!(ask(refused).unwrap_err().contains("read, not run"), "{refused}");
        }
        assert!(ask("").is_err());
        assert!(ask("zzz").is_err());
    }
}
