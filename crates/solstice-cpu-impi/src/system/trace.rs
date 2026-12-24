//! The reporting and observer plumbing of the processor: the trace, task and module names, the
//! observer's pause.

use super::observe::Observer;
use super::{names, observe, Bus, Fault, Halt, StoreBy, SysImpi, Trace, R};
use crate::address::VirtualAddress;

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// Turn the trace on, code addresses named by `symbols` (`Box::new(())` prints hex).
    pub fn trace_on(&mut self, symbols: Box<dyn names::Symbols>) {
        self.trace = Some(Trace::new(symbols));
    }

    /// The trace lines so far (empty when the trace is off).
    pub fn trace_lines(&self) -> &[String] {
        self.trace.as_ref().map_or(&[], |t| &t.lines)
    }

    /// The trace lines since the last call, taken (a system writing them to its log as it goes).
    pub fn take_trace_lines(&mut self) -> Vec<String> {
        self.trace.as_mut().map_or_else(Vec::new, |t| std::mem::take(&mut t.lines))
    }

    // ------------------------------------------------------------------ trace
    #[inline]
    pub(crate) fn tracing(&self) -> bool {
        self.trace.is_some()
    }

    /// The task name of TDE `t` (TDE+0xF2, 6 EBCDIC bytes), cached at first use.
    pub fn tname_of(&mut self, t: Option<u64>) -> String {
        let Some(t) = t else { return "(wait)".into() };
        let raw = self.cpu.mem.bytes[(t + 0xF2) as usize..(t + 0xF8) as usize].to_vec();
        let Some(tr) = self.trace.as_mut() else {
            // without the trace: a TDE whose name field holds no text is named by its address,
            // as the trace names an empty one
            let n = names::ebcdic(&raw).trim_matches(|c| c == '\0' || c == ' ').to_string();
            if n.is_empty() || n.chars().any(|c| c.is_control()) {
                return format!("{t:06X}");
            }
            return n;
        };
        tr.names
            .entry(t)
            .or_insert_with(|| {
                let n = names::ebcdic(&raw)
                    .trim_matches(|c| c == '\0' || c == ' ')
                    .to_string();
                if n.is_empty() {
                    format!("{t:06X}")
                } else {
                    n
                }
            })
            .clone()
    }

    pub fn tname(&mut self) -> String {
        self.tname_of(self.cpu.cur.map(u64::from))
    }

    /// Where `va` is, by the trace's [`names::Symbols`] (in hex without the trace).
    pub fn where_(&self, va: u64) -> String {
        match &self.trace {
            Some(t) => names::where_(t.symbols.as_ref(), va),
            None => format!("{va:012X}"),
        }
    }

    /// Whether the trace shows a program exception of `code`: every one but the address
    /// translation exceptions (0x12) past the first 8.
    pub(crate) fn trace_fault(&mut self, code: u8) -> bool {
        match self.trace.as_mut() {
            None => false,
            Some(_) if code != 0x12 => true,
            Some(t) => {
                t.faults += 1;
                t.faults <= 8
            }
        }
    }

    pub(crate) fn emit(&mut self, text: &str) {
        if self.trace.is_none() {
            return;
        }
        let n = self.tname();
        let line = format!("[{:9} {:<6}] {}", self.cpu.steps, n, text);
        let t = self.trace.as_mut().unwrap();
        t.lines.push(line);
    }

    /// What the observer asked: `Run` (or `Retry`, at an exception) to go on; a halt to end.
    pub(crate) fn observed(&mut self, flow: observe::Flow, at_exception: bool) -> R<observe::Resume> {
        match flow {
            observe::Flow::Run => Ok(observe::Resume::Run),
            observe::Flow::Stop(why) => Err(Fault::Halt(Halt::Observed(why))),
            observe::Flow::Trap => match self.trap(at_exception) {
                observe::Resume::Quit => Err(Fault::Halt(Halt::Observed(observe::StopReason::Quit))),
                resume => Ok(resume),
            },
        }
    }

    /// The run is ending in `halt`: the observers' last look, a pause they ask for served; the run
    /// ends in `halt` whatever they ask.  The processor's own halts come here at the end of its
    /// lap; a system calls it for a halt it met outside the lap (a bus or IOP callout's error), so
    /// a debugger holds that one too.
    pub fn last_look(&mut self, halt: &Halt) {
        let flow = self.observer.halted(&view!(self), halt);
        if let Err(Fault::Halt(after)) = self.observed(flow, false) {
            self.note_after_halt(halt, &after);
        }
    }

    /// An observer asked to end a run already ending in `halt`: the halt stands, the ask is said.
    pub(crate) fn note_after_halt(&mut self, halt: &Halt, after: &Halt) {
        self.operator_notes.push(format!("the run ends in {halt}; an observer asked, after it: {after}"));
    }

    /// The pause an observer asked for: the machine handed to it; the writes it made then
    /// stored by the processor (change bits, the observers) as any store.
    fn trap(&mut self, at_exception: bool) -> observe::Resume {
        let mut machine = observe::Trapped::new(&mut self.cpu, &self.ring, VirtualAddress::new(self.ipc), at_exception);
        let resume = self.observer.trapped(&mut machine);
        for (at, va, old) in machine.into_written() {
            let new = self.cpu.mem.bytes[at.index()..at.index() + old.len()].to_vec();
            self.cpu.mem.put(at, &old);
            self.store(at, &new, StoreBy::Observer { va });
        }
        resume
    }

    /// The machine as an observer sees it now.
    pub fn view(&self) -> observe::View<'_> {
        view!(self)
    }
}
