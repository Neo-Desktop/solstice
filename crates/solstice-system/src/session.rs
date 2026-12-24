//! The session: one instance of a machine, serialized -- everything one run of the machine in
//! DIR produces, written into a directory of its own from the start.
//!
//! ```text
//!     DIR/sessions/<stamp>/   one session; <stamp> is the time it started (`2026-09-27T16-03-07`,
//!                             `-2`, `-3` ... after it when two start within the same second).
//!         operator.log        what an operator needs: the run header, timestamped events and the
//!                             STOP block, last.  The terminal shows it too.  An event's line
//!                             begins with the local date and time (unless `wall_clock` is off),
//!                             the seconds since the run started and the instruction count.
//!         trace.log           everything the machine and its devices say, the operator events
//!                             interleaved (prefixed `»`, so the two correlate line for line), the
//!                             end-of-run reports, and the STOP block, last.
//!         events.jsonl        the events, one JSON object per line, each tagged with its
//!                             `source`: "machine" for the machine's own, anything else for an
//!                             observer's.
//!         config              the run's configuration banner, as handed to `config_line`.
//!         run.toml, captures/ and whatever else the caller names as a per-run output; the
//!                             running machine's control files (the panel's port, the media
//!                             and snapshot requests) and its problem packages.
//!     DIR/sessions/current    the pointer to the session in progress, else the last one (a
//!                             relative link on Unix, a file naming it on Windows): how a
//!                             command run against DIR from another process finds it.
//! ```
//!
//! Nothing is moved or renamed: a run killed without an exit hook leaves its session intact
//! where it was written.  The machine's own state is never a session's: the declaration
//! (`DIR/chassis.toml`), its storage (`DIR/storage/`: the DASD images, the service processor's
//! store, the snapshots), its printers' jobs (`DIR/printers/`), the cache.  One run per
//! machine at a time: `DIR/.lock` is held for the life of the session.
//!
//! The STOP block is assembled here from the stop the machine records and the machine's own
//! lines, read through [`StopView`].

#[cfg(test)]
use solstice_host::fs::Duplicate;
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, LineWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use solstice_formats::json::{Object, Value};

use crate::run::Step;
use crate::stops::Class;
use crate::sys::{self, Civil, StopSignal};

/// The sessions of a machine, in its directory.
pub const SESSIONS: &str = "sessions";
/// The pointer in [`SESSIONS`] to the session in progress, else the last one
/// ([`solstice_host::fs::point`]): it names the session's stamp.
pub const CURRENT: &str = "current";
/// The configuration banner, in the session.
pub const CONFIG: &str = "config";
pub const LOCK: &str = ".lock";
pub const CACHE: &str = "cache";
pub const CONFIG_PREFIX: &str = "CONFIG| ";

/// Why a session does not open, or a path it will not give.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionError(pub String);

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SessionError {}

/// What the terminal shows of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalMode {
    /// The operator log.
    Operator,
    /// The trace.
    Trace,
    /// The machine's front panel ([`crate::ansi::Host`]): the session's lines go only to their
    /// files.
    Panel,
}

/// The session directory the pointer `DIR/sessions/current` names: `None` before the machine's
/// first session, and for a target that is not a plain directory within `sessions/` (one name,
/// itself no link).  Read afresh at every call: a reader that wants the session in progress
/// (else the last one) as it stands asks again.
pub fn current(machine: &Path) -> Option<PathBuf> {
    let sessions = machine.join(SESSIONS);
    let target = solstice_host::fs::read_pointer(&sessions.join(CURRENT))?;
    let mut parts = target.components();
    let (Some(Component::Normal(name)), None) = (parts.next(), parts.next()) else { return None };
    let dir = sessions.join(name);
    fs::symlink_metadata(&dir).ok().filter(|m| m.is_dir()).map(|_| dir)
}

/// `DIR/sessions/<stamp>` made for a session starting at `started`: `-2`, `-3` ... after the
/// stamp when a session of the same second is there.  Returns the directory and its name.
fn make_session_dir(machine: &Path, started: &Civil) -> io::Result<(PathBuf, String)> {
    let sessions = machine.join(SESSIONS);
    fs::create_dir_all(&sessions)?;
    let stamp = started.stamp();
    let mut k = 1;
    loop {
        let name = if k == 1 { stamp.clone() } else { format!("{stamp}-{k}") };
        let dir = sessions.join(&name);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((dir, name)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => k += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Point `DIR/sessions/current` at the session `name`: a new pointer renamed over the old one,
/// so a reader never finds none.
pub fn point_current(machine: &Path, name: &str) -> io::Result<()> {
    let sessions = machine.join(SESSIONS);
    let tmp = sessions.join(format!("{CURRENT}.tmp"));
    let _ = fs::remove_file(&tmp);
    solstice_host::fs::point(name, &tmp)?;
    fs::rename(&tmp, sessions.join(CURRENT))
}

/// One event as the operator log writes it: `[<wall clock> <elapsed>s <instructions>M] KIND
/// text`.  `now` and `t0` are seconds since the epoch; the wall clock is `now` in the zone `tz`
/// seconds east of UTC, the host's local time when `None`.  Without `wall_clock` the line begins
/// at the elapsed seconds.
pub fn operator_line(now: f64, t0: f64, steps: Step, kind: &str, text: &str, wall_clock: bool, tz: Option<i64>) -> String {
    let line = format!("[{:6.1}s {:8.2}M] {kind:<8} {text}", now - t0, steps.0 as f64 / 1e6);
    if wall_clock {
        format!("[{} {}", Civil::in_zone(now.floor() as i64, tz).iso(), &line[1..])
    } else {
        line
    }
}

/// `sec` as an operator reads a duration.
fn duration(sec: f64) -> String {
    let sec = sec as u64;
    if sec < 60 {
        format!("{sec} s")
    } else if sec < 3600 {
        format!("{}m {:02}s", sec / 60, sec % 60)
    } else {
        format!("{}h {:02}m", sec / 3600, sec % 3600 / 60)
    }
}

/// `n` with a comma between its thousands.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// One of the session's files, written as the run goes: a write that fails (a full disk) is said
/// once, on stderr, naming the file -- the run goes on, and the file is short from there.
struct Log<W: Write> {
    out: W,
    path: PathBuf,
    /// A write has failed, and been said.
    lost: bool,
}

impl<W: Write> Log<W> {
    fn new(out: W, path: PathBuf) -> Log<W> {
        Log { out, path, lost: false }
    }

    fn put(&mut self, bytes: &[u8]) {
        let r = self.out.write_all(bytes);
        self.said(r);
    }

    fn flush(&mut self) {
        let r = self.out.flush();
        self.said(r);
    }

    fn said(&mut self, r: io::Result<()>) {
        if let Err(e) = r {
            if !self.lost {
                self.lost = true;
                eprintln!("solstice: {} could not be written ({e}): what the run writes there from now on may be lost", self.path.display());
            }
        }
    }
}

/// The trace: every write goes to `trace.log`, stamped with the seconds since the run started
/// at each line's start.
struct Trace {
    file: Log<LineWriter<File>>,
    t0: f64,
    stamp: bool,
    /// At the beginning of a line.
    bol: bool,
    /// Complete lines written so far.
    lines: u64,
}

impl Trace {
    fn write(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.lines += s.matches('\n').count() as u64;
        if !self.stamp {
            self.bol = s.ends_with('\n');
            self.file.put(s.as_bytes());
            return;
        }
        let mut out = String::with_capacity(s.len() + 16);
        for line in s.split_inclusive('\n') {
            if self.bol {
                out.push_str(&format!("{:11.3}  ", sys::now() - self.t0));
            }
            out.push_str(line);
            self.bol = line.ends_with('\n');
        }
        self.file.put(out.as_bytes());
    }
}

/// What ended a run other than the machine's own stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The operator interrupted the system before the machine could stop cleanly.
    Interrupted,
    /// The system refused to go on, and said why.
    Exit(String),
}

/// The machine, as the STOP block reads it.
pub trait StopView {
    /// The reason the machine recorded for its stop, when it has stopped.
    fn stopped_by(&self) -> Option<String>;
    /// The class of that stop.
    fn stop_class(&self) -> Class;
    /// Instructions retired.
    fn steps(&self) -> Step;
    /// The machine's own lines of the STOP block.
    fn stop_lines(&self) -> Vec<StopLine>;
}

/// A heartbeat's line, either machine's: the step, the seconds since the run started, the
/// instructions a second, where the processor is; `more` follows it, the machine's own.
pub fn heartbeat_line(steps: Step, elapsed: f64, rate: f64, place: &str, more: &str) -> String {
    format!("   [{:>10}]  {elapsed:5.1}s  {:6.0}k/s  in {place}{more}", steps.0, rate / 1000.0)
}

/// One of the machine's own lines of the STOP block: its label, and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopLine {
    pub label: &'static str,
    pub text: String,
}

/// The last panel on the console: the instruction count it was shown at, and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastPanel {
    pub step: Step,
    pub text: String,
}

solstice_formats::state_struct!(LastPanel { step, text });

/// One run's view of its session directory.  Made by [`open_session`].
pub struct Session {
    /// The session's directory, `DIR/sessions/<stamp>`.
    pub dir: PathBuf,
    /// The machine's directory, DIR.
    pub machine: PathBuf,
    pub mode: TerminalMode,
    /// When the run started, in seconds since the epoch.
    pub t0: f64,
    /// When the run started, in the host's local time.
    pub started: Civil,
    failure: Option<Failure>,
    /// The signal that asked the run to stop.
    pub signal: Option<StopSignal>,
    stopped: bool,
    /// The last panel on the console.
    pub last_panel: Option<LastPanel>,
    /// name -> the line of trace.log it marks ([`Session::mark`]).
    marks: HashMap<String, u64>,
    /// Operator lines carry the wall clock.
    pub wall_clock: bool,
    /// What an event's time is read from.
    pub clock: Box<dyn Fn() -> f64>,
    /// The wall clock's zone, in seconds east of UTC: `None` = the host's local time.
    pub tz: Option<i64>,
    lock: Option<File>,
    op: Option<Log<File>>,
    trace: Option<Trace>,
    /// `[log] trace = false`: the trace takes no line until the run stops ([`Session::mark`],
    /// [`Session::finish`] open it again for the stop's dump and STOP block).
    trace_held: bool,
    events: Option<Log<File>>,
    terminal: Box<dyn Write>,
}

/// Create the machine directory DIR if needed, take its lock, make the session's directory
/// `DIR/sessions/<stamp>`, point `DIR/sessions/current` at it and open the three files there.
/// `stamp`: trace lines begin with the seconds since the run started.  `wall_clock`: operator
/// lines begin with the local date and time.  `terminal` is where the terminal's copy goes.
pub fn open_session(machine: &Path, mode: TerminalMode, stamp: bool, wall_clock: bool, terminal: Box<dyn Write>) -> Result<Session, SessionError> {
    let machine = solstice_media::medium::absolute(&machine.to_string_lossy());
    let fail = |what: &str, e: io::Error| SessionError(format!("session {}: {what}: {e}", machine.display()));
    fs::create_dir_all(&machine).map_err(|e| fail("cannot be made", e))?;
    let t0 = sys::now();
    let started = Civil::local(t0 as i64);
    let in_use = |who: &str| {
        SessionError(format!("machine {} is in use ({}); one run per machine at a time", machine.display(), if who.is_empty() { "?" } else { who }))
    };
    // this process's own run of it: refused before its lock file is opened again
    if let Some(who) = held_here(&machine) {
        return Err(in_use(&who));
    }

    // read and written, not appended: it is emptied for the holder's line (Windows lets an
    // appending handle write only at the end)
    let mut lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(machine.join(LOCK))
        .map_err(|e| fail("its lock cannot be opened", e))?;
    if !sys::lock_exclusive(&lock) {
        let mut who = String::new();
        let _ = lock.seek(SeekFrom::Start(0)).and_then(|_| lock.read_to_string(&mut who));
        return Err(in_use(who.trim()));
    }
    lock.set_len(0).map_err(|e| fail("its lock cannot be written", e))?;
    let holder = format!("pid {} since {}", std::process::id(), started.iso());
    writeln!(lock, "{holder}").map_err(|e| fail("its lock cannot be written", e))?;

    let (dir, name) = make_session_dir(&machine, &started).map_err(|e| fail("its session's directory cannot be made", e))?;
    point_current(&machine, &name).map_err(|e| fail("sessions/current cannot be pointed at the session", e))?;
    let create = |name: &str| File::create(dir.join(name)).map_err(|e| fail(name, e));
    let op = create("operator.log")?;
    let trace = create("trace.log")?;
    let events = create("events.jsonl")?;
    fs::write(dir.join(CONFIG), format!("started: {}\n", started.iso())).map_err(|e| fail(CONFIG, e))?;
    hold(&machine, holder);
    let op = Log::new(op, dir.join("operator.log"));
    let trace = Log::new(LineWriter::new(trace), dir.join("trace.log"));
    let events = Log::new(events, dir.join("events.jsonl"));
    Ok(Session {
        dir,
        machine,
        mode,
        t0,
        started,
        failure: None,
        signal: None,
        stopped: false,
        last_panel: None,
        marks: HashMap::new(),
        wall_clock,
        clock: Box::new(sys::now),
        tz: None,
        lock: Some(lock),
        op: Some(op),
        trace: Some(Trace { file: trace, t0, stamp, bol: true, lines: 0 }),
        trace_held: false,
        events: Some(events),
        terminal,
    })
}

impl Session {
    /// `<session>/<parts>` for a per-run output; a directory part is created.  Each part is
    /// one plain name: a per-run output stays in its session.
    pub fn path(&self, parts: &[&str]) -> Result<PathBuf, SessionError> {
        let plain = |part: &&str| !part.is_empty() && *part != "." && *part != ".." && !part.contains('/');
        if parts.is_empty() || !parts.iter().all(plain) {
            return Err(SessionError(format!("session path {parts:?}: not a name within the session")));
        }
        let p = parts.iter().fold(self.dir.clone(), |p, part| p.join(part));
        if parts.len() > 1 {
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).map_err(|e| SessionError(format!("{}: {e}", parent.display())))?;
            }
        }
        Ok(p)
    }

    /// `DIR/cache/<parts>`, created: data derived from the medium or the load source and keyed
    /// by its content, so it outlives the session without ever describing a different machine.
    /// `None` when it cannot be made -- the caller then keeps what it builds in memory.
    pub fn cache_dir(&self, parts: &[&str]) -> Option<PathBuf> {
        let p = parts.iter().fold(self.machine.join(CACHE), |p, part| p.join(part));
        fs::create_dir_all(&p).ok()?;
        Some(p)
    }

    /// `[log] trace = false`: from here until the run stops the trace takes no line, in the
    /// file or on the terminal.  It says so first, so an empty trace is not taken for a fault.
    pub fn hold_trace(&mut self) {
        self.say("-- [log] trace = false: no trace lines while the machine runs; the stop's dump and STOP block follow when it stops");
        self.trace_held = true;
    }

    /// Write `text` to the trace, and to the terminal in trace mode.
    pub fn write(&mut self, text: &str) {
        if self.trace_held {
            return;
        }
        if let Some(trace) = &mut self.trace {
            trace.write(text);
        }
        if self.mode == TerminalMode::Trace {
            let _ = self.terminal.write_all(text.as_bytes());
            let _ = self.terminal.flush();
        }
    }

    /// One line of the trace.
    pub fn say(&mut self, line: &str) {
        self.write(&format!("{line}\n"));
    }

    /// Remember the trace line the NEXT line written will land on (a stop dump calls this, and
    /// the STOP block points at it).  Ends any partial line first.
    pub fn mark(&mut self, name: &str) {
        // a mark is a stop's: the trace held back ([log] trace = false) takes the stop's lines
        self.trace_held = false;
        if self.trace.as_ref().is_some_and(|t| !t.bol) {
            self.write("\n");
        }
        if let Some(trace) = &self.trace {
            self.marks.insert(name.to_string(), trace.lines + 1);
        }
    }

    /// Append one line to the session's `config`.
    fn config(&self, line: &str) {
        if let Ok(mut f) = OpenOptions::new().append(true).create(true).open(self.dir.join(CONFIG)) {
            let _ = writeln!(f, "{}", line.trim_end_matches('\n'));
        }
    }

    /// One line of the run's configuration banner: to the trace, prefixed, and into the
    /// session's `config`.
    pub fn config_line(&mut self, line: &str) {
        self.say(&format!("{CONFIG_PREFIX}{line}"));
        self.config(line);
    }

    /// Write the per-run output `name`.
    pub fn write_artifact(&self, name: &str, text: &str) -> Result<PathBuf, SessionError> {
        let p = self.path(&[name])?;
        fs::write(&p, text).map_err(|e| SessionError(format!("{}: {e}", p.display())))?;
        Ok(p)
    }

    // ---- events ----------------------------------------------------------------------

    fn wall(&self, now: f64) -> f64 {
        // to the millisecond, as the nearest decimal
        format!("{:.3}", now - self.t0).parse().unwrap_or(0.0)
    }

    /// One event: operator.log, events.jsonl, the trace (prefixed `»`), and the terminal in
    /// operator mode.  `source` tags the record: "machine" or an observer's name.  `fields` are
    /// added to the record, and stand for a field of the same name.
    pub fn event(&mut self, steps: Step, kind: &str, text: &str, fields: Option<&Object>, source: &str) -> String {
        let now = (self.clock)();
        let line = operator_line(now, self.t0, steps, kind, text, self.wall_clock, self.tz);
        self.op_write(&line);
        let mut rec = Object::new()
            .with("wall", self.wall(now))
            .with("step", steps)
            .with("kind", kind)
            .with("text", text)
            .with("source", source);
        if let Some(fields) = fields {
            for (key, value) in fields.iter() {
                rec.set(key, value.clone());
            }
        }
        self.record(&rec);
        self.write(&format!("\u{bb} {line}\n"));
        line
    }

    /// A line for the operator that is not one of the run's events: operator.log, the trace
    /// (prefixed `»`) and the terminal in operator mode, not events.jsonl (a run compared event
    /// for event with another is not changed by it).
    pub fn notice(&mut self, steps: Step, kind: &str, text: &str) {
        let line = operator_line((self.clock)(), self.t0, steps, kind, text, self.wall_clock, self.tz);
        self.op_write(&line);
        self.write(&format!("\u{bb} {line}\n"));
    }

    /// An event of the run's own while no processor counts steps -- before its first IPL, in
    /// standby, between IPLs: at step 0, the machine's.
    pub fn run_event(&mut self, kind: &str, text: &str) {
        self.event(Step(0), kind, text, None, "machine");
    }

    /// A machine event and an observer's annotated copy of it: both records go to events.jsonl
    /// (source "machine", then `source` marked `copy`); the operator log, the trace and the
    /// terminal show the annotated line once.
    pub fn event_pair(&mut self, steps: Step, kind: &str, text: &str, annotated: &str, source: &str) -> String {
        let now = (self.clock)();
        let line = operator_line(now, self.t0, steps, kind, annotated, self.wall_clock, self.tz);
        self.op_write(&line);
        let wall = self.wall(now);
        let base = || Object::new().with("wall", wall).with("step", steps).with("kind", kind);
        self.record(&base().with("text", text).with("source", "machine"));
        self.record(&base().with("text", annotated).with("source", source).with("copy", true));
        self.write(&format!("\u{bb} {line}\n"));
        line
    }

    /// One record of events.jsonl.
    pub fn record(&mut self, rec: &Object) {
        if let Some(events) = &mut self.events {
            events.put(format!("{}\n", Value::Object(rec.clone()).dump()).as_bytes());
        }
    }

    fn op_write(&mut self, line: &str) {
        if let Some(op) = &mut self.op {
            op.put(format!("{line}\n").as_bytes());
        }
        if self.mode == TerminalMode::Operator {
            let _ = writeln!(self.terminal, "{line}");
            let _ = self.terminal.flush();
        }
    }

    // ---- the stop ----------------------------------------------------------------------

    /// A stop signal the run took: the first stops the machine cleanly (the returned text is
    /// its stop's); one taken after it is the operator's interrupt.
    pub fn took_signal(&mut self, signal: StopSignal) -> String {
        if self.signal.is_some() {
            self.note_failure(Failure::Interrupted);
        } else {
            self.signal = Some(signal);
        }
        format!("OPERATOR: {signal} received -- stopped cleanly")
    }

    /// Record what ended the run, when it was not the machine's own stop.  The first one kept.
    pub fn note_failure(&mut self, failure: Failure) {
        self.failure.get_or_insert(failure);
    }

    /// The run refuses to go on: `why`, said in the trace and noted for the STOP block as what
    /// ended the run.
    pub fn exit(&mut self, why: String) {
        self.say(&format!("SystemExit: {why}"));
        self.note_failure(Failure::Exit(why));
    }

    fn failure_text(&self, failure: &Failure) -> String {
        match failure {
            Failure::Interrupted => {
                format!("OPERATOR: interrupted{}", self.signal.as_ref().map_or(String::new(), |s| format!(" ({s})")))
            }
            Failure::Exit(what) => format!("EXIT: {what}"),
        }
    }

    /// (class, reason) of this run's stop.  A failure outranks the machine's own reason: it is
    /// what actually ended the run.
    pub fn stop(&self, machine: Option<&dyn StopView>) -> (Class, String) {
        match &self.failure {
            Some(failure @ Failure::Interrupted) => (Class::Operator, self.failure_text(failure)),
            Some(failure) => (Class::Emulator, self.failure_text(failure)),
            None => match machine.and_then(|m| m.stopped_by().map(|reason| (m.stop_class(), reason))) {
                Some(stop) => stop,
                None => (Class::Unclassified, "(no stop recorded -- the machine never ran)".to_string()),
            },
        }
    }

    /// The lines of the STOP block.
    pub fn stop_block(&self, machine: Option<&dyn StopView>) -> Vec<String> {
        let (class, reason) = self.stop(machine);
        let reason = reason.strip_prefix("STOP: ").unwrap_or(&reason);
        let trace = self.dir.join("trace.log");
        let mut lines = vec![format!("== STOP   {class:<9} {reason}")];
        let wall = sys::now() - self.t0;
        match machine {
            Some(m) => {
                let steps = m.steps();
                lines.push(format!(
                    "   step     {:<16} wall {}   ({:.0} instr/s overall)",
                    thousands(steps.0),
                    duration(wall),
                    if wall > 0.0 { steps.0 as f64 / wall } else { 0.0 }
                ));
                for StopLine { label, text } in m.stop_lines() {
                    lines.push(format!("   {label:<8} {text}"));
                }
            }
            None => lines.push(format!("   wall     {}", duration(wall))),
        }
        if let Some(LastPanel { step, text }) = &self.last_panel {
            lines.push(format!("   panel    {text}  @ {:.2} M", step.0 as f64 / 1e6));
        }
        if let Some(line) = self.marks.get("dump") {
            lines.push(format!(
                "   dump     {}:{line}   (registers, the trap, the stack by EA, the code)",
                trace.display()
            ));
        }
        lines.push(format!("   trace    {}", trace.display()));
        lines.push(format!("   exit     {} ({class})", class.exit_status()));
        lines
    }

    /// Write the STOP block, last, into all three files and the terminal; release the lock.
    /// Called once the machine and its devices have written every report of their own.  Returns
    /// the stop's class.
    pub fn finish(&mut self, machine: Option<&dyn StopView>) -> Class {
        let (class, reason) = self.stop(machine);
        if self.stopped {
            return class;
        }
        self.stopped = true;
        self.trace_held = false;
        let lines = self.stop_block(machine);
        self.write(&format!("\n{}\n", lines.join("\n")));
        self.op_write(&lines.join("\n"));
        let mut rec = Object::new()
            .with("wall", self.wall(sys::now()))
            .with("step", machine.map_or(Step(0), |m| m.steps()))
            .with("kind", "STOP")
            .with("class", class.name())
            .with("text", reason)
            .with("block", lines)
            .with("source", "machine");
        if let Some(line) = self.marks.get("dump") {
            rec.set("dump_line", *line);
        }
        self.record(&rec);
        if let Some(mut trace) = self.trace.take() {
            trace.file.flush();
        }
        self.op = None;
        self.events = None;
        self.release();
        class
    }

    /// Give up the session's lock.  Unlocked explicitly rather than by closing the descriptor:
    /// a child process forked meanwhile holds a copy of it until it execs, and while any copy
    /// is open, closing ours alone would leave the session held.
    pub(crate) fn release(&mut self) {
        if let Some(lock) = self.lock.take() {
            lock_held().retain(|h| h.given != self.machine);
            sys::unlock(&lock);
        }
    }
}

/// A machine directory whose lock this process holds: as the session was given it, its
/// canonical path (made once, when it is held), and the holder line its lock file says.
struct Held {
    given: PathBuf,
    canonical: PathBuf,
    holder: String,
}

/// The machine directories whose lock this process holds.  Asked before the lock file is
/// opened again: where the host's lock is the process's (AIX:
/// `solstice_host::fs::locks_exclude_within_process`), a probe of the file would find it free
/// -- and closing the probe would release the run's own lock.
static LOCK_HELD: std::sync::Mutex<Vec<Held>> = std::sync::Mutex::new(Vec::new());

fn lock_held() -> std::sync::MutexGuard<'static, Vec<Held>> {
    LOCK_HELD.lock().unwrap_or_else(|e| e.into_inner())
}

fn canonical(machine: &Path) -> PathBuf {
    fs::canonicalize(machine).unwrap_or_else(|_| machine.to_path_buf())
}

fn hold(machine: &Path, holder: String) {
    let canonical = canonical(machine);
    lock_held().push(Held { given: machine.to_path_buf(), canonical, holder });
}

/// The holder line of the machine in `machine`, when this process holds its lock.  A path as
/// the session was given it is matched as it is; another is made canonical, and only when a
/// lock is held.
pub fn held_here(machine: &Path) -> Option<String> {
    let held = lock_held();
    if held.is_empty() {
        return None;
    }
    if let Some(h) = held.iter().find(|h| h.given == machine) {
        return Some(h.holder.clone());
    }
    let key = canonical(machine);
    held.iter().find(|h| h.canonical == key).map(|h| h.holder.clone())
}

impl Drop for Session {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer whose every write fails, as a full disk's does.
    struct Full;

    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::Other, "no space left on device (test)"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::Other, "no space left on device (test)"))
        }
    }

    /// A session file's failed write is said, once, and the run goes on (#396).
    #[test]
    fn a_session_file_that_cannot_be_written_is_said_once() {
        let mut log = Log::new(Full, PathBuf::from("trace.log"));
        assert!(!log.lost);
        log.put(b"a line\n");
        assert!(log.lost, "the failed write is noted");
        log.put(b"another\n");
        log.flush();
        assert!(log.lost);
        let mut fine = Log::new(Vec::new(), PathBuf::from("operator.log"));
        fine.put(b"a line\n");
        assert!(!fine.lost && fine.out == b"a line\n");
    }
    use solstice_formats::json;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// 2026-09-27 14:03:07.25 UTC; the zone the tests read it in is two hours ahead.
    const NOW: f64 = 1_790_517_787.25;
    const TZ: Option<i64> = Some(7_200);

    static SEQ: AtomicU32 = AtomicU32::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("solstice-session-{tag}-{}-{n}", std::process::id()))
    }

    /// A terminal whose text a test reads back.
    #[derive(Clone, Default)]
    struct Terminal(Rc<RefCell<Vec<u8>>>);

    impl Write for Terminal {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Terminal {
        fn text(&self) -> String {
            String::from_utf8(self.0.borrow().clone()).unwrap()
        }
    }

    fn open(dir: &Path, mode: TerminalMode) -> (Session, Terminal) {
        let term = Terminal::default();
        let mut s = open_session(dir, mode, false, true, Box::new(term.clone())).unwrap();
        s.t0 = NOW - 12.4;
        s.clock = Box::new(|| NOW);
        s.tz = TZ;
        (s, term)
    }

    struct Machine {
        reason: Option<&'static str>,
        steps: u64,
    }

    impl StopView for Machine {
        fn stopped_by(&self) -> Option<String> {
            self.reason.map(str::to_string)
        }

        fn stop_class(&self) -> Class {
            crate::stops::classify(self.reason.unwrap_or(""))
        }

        fn steps(&self) -> Step {
            Step(self.steps)
        }

        fn stop_lines(&self) -> Vec<StopLine> {
            vec![StopLine { label: "pc", text: "0x1234".to_string() }, StopLine { label: "src", text: "C600 4031".to_string() }]
        }
    }

    #[test]
    fn an_operator_line_is_the_wall_clock_the_elapsed_seconds_and_the_count() {
        let line = |elapsed: f64, steps, kind, text, wall| operator_line(NOW, NOW - elapsed, Step(steps), kind, text, wall, TZ);
        assert_eq!(
            line(12.4, 21_420_000, "SRC", "fn11 C6004300  [front panel]", false),
            "[  12.4s    21.42M] SRC      fn11 C6004300  [front panel]"
        );
        assert_eq!(line(0.0, 0, "RUN", "Session /x", false), "[   0.0s     0.00M] RUN      Session /x");
        assert_eq!(line(4321.06, 5_070_230_000, "CONSOLE", "Panel: x.", false), "[4321.1s  5070.23M] CONSOLE  Panel: x.");
        // with the wall clock, the same line after the local date and time
        assert_eq!(
            line(12.4, 21_420_000, "SRC", "fn11 C6004300  [front panel]", true),
            "[2026-09-27T16:03:07   12.4s    21.42M] SRC      fn11 C6004300  [front panel]"
        );
        // the date is the zone's: an hour before midnight UTC is the next day two hours east
        let late = 1_790_550_000.0;
        assert!(operator_line(late, late, Step(0), "RUN", "x", true, TZ).starts_with("[2026-09-28T01:00:00 "));
        // the columns stay where they are at every hour of every day
        let ends: Vec<usize> = [(0.0, 0u64), (9.96, 1), (9999.9, 999_999_999), (3600.0, 9_999_990_000)]
            .iter()
            .map(|(d, st)| operator_line(NOW + d, NOW, Step(*st), "SRC", "x", true, TZ).find(']').unwrap())
            .collect();
        assert!(ends.iter().all(|e| *e == ends[0]), "{ends:?}");
    }

    #[test]
    fn durations_and_counts_read_as_an_operator_reads_them() {
        assert_eq!([duration(0.9), duration(59.9), duration(60.0), duration(3599.0), duration(3600.0), duration(86_399.0)],
                   ["0 s", "59 s", "1m 00s", "59m 59s", "1h 00m", "23h 59m"]);
        assert_eq!([thousands(0), thousands(999), thousands(1_000), thousands(41_871_424), thousands(1_234_567_890)],
                   ["0", "999", "1,000", "41,871,424", "1,234,567,890"]);
    }

    #[test]
    fn an_event_goes_to_the_three_files_and_the_operators_terminal() {
        let dir = temp_dir("event");
        let (mut s, term) = open(&dir, TerminalMode::Operator);
        s.say("-- the machine says this");
        let line = s.event(Step(21_420_000), "SRC", "fn11 C6004300", None, "machine");
        assert_eq!(line, "[2026-09-27T16:03:07   12.4s    21.42M] SRC      fn11 C6004300");
        let fields = Object::new().with("src", "C6004300").with("source", "panel");
        s.event(Step(0), "RUN", "plain \u{bb} text", Some(&fields), "machine");
        s.event_pair(Step(5), "LOAD", "an object", "an object [named]", "lab");
        s.config_line("==== RUN CONFIG ====");
        s.finish(None);

        assert_eq!(term.text().lines().take(3).collect::<Vec<_>>(), [
            "[2026-09-27T16:03:07   12.4s    21.42M] SRC      fn11 C6004300",
            "[2026-09-27T16:03:07   12.4s     0.00M] RUN      plain \u{bb} text",
            "[2026-09-27T16:03:07   12.4s     0.00M] LOAD     an object [named]",
        ]);
        let op = fs::read_to_string(s.dir.join("operator.log")).unwrap();
        assert!(op.starts_with(&term.text()[..60]) && op == term.text());
        let trace = fs::read_to_string(s.dir.join("trace.log")).unwrap();
        assert!(trace.starts_with(
            "-- the machine says this\n\u{bb} [2026-09-27T16:03:07   12.4s    21.42M] SRC      fn11 C6004300\n"
        ));
        assert!(trace.contains("\nCONFIG| ==== RUN CONFIG ====\n"));
        let events: Vec<String> = fs::read_to_string(s.dir.join("events.jsonl")).unwrap().lines().map(str::to_string).collect();
        assert_eq!(events[0], "{\"wall\": 12.4, \"step\": 21420000, \"kind\": \"SRC\", \"text\": \"fn11 C6004300\", \"source\": \"machine\"}");
        assert_eq!(events[1], "{\"wall\": 12.4, \"step\": 0, \"kind\": \"RUN\", \"text\": \"plain \\u00bb text\", \"source\": \"panel\", \"src\": \"C6004300\"}");
        assert_eq!(events[2], "{\"wall\": 12.4, \"step\": 5, \"kind\": \"LOAD\", \"text\": \"an object\", \"source\": \"machine\"}");
        assert_eq!(events[3], "{\"wall\": 12.4, \"step\": 5, \"kind\": \"LOAD\", \"text\": \"an object [named]\", \"source\": \"lab\", \"copy\": true}");
        let config = fs::read_to_string(s.dir.join(CONFIG)).unwrap();
        assert_eq!(config, format!("started: {}\n==== RUN CONFIG ====\n", s.started.iso()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_held_trace_takes_only_its_note_then_the_stop() {
        let dir = temp_dir("held");
        let term = Terminal::default();
        let mut s = open_session(&dir, TerminalMode::Trace, false, false, Box::new(term.clone())).unwrap();
        s.hold_trace();
        s.say("a line while it runs");
        s.write("and a partial one");
        s.event(Step(5), "RUN", "an operator line", None, "machine");
        s.mark("dump");
        s.say("the dump");
        s.finish(None);
        let trace = fs::read_to_string(s.dir.join("trace.log")).unwrap();
        assert!(trace.starts_with("-- [log] trace = false: no trace lines while the machine runs"), "{trace}");
        assert!(!trace.contains("while it runs\n") && !trace.contains("partial"), "{trace}");
        assert!(trace.contains("\nthe dump\n") && trace.contains("\n== STOP "), "{trace}");
        // the dump's mark is the line after the note
        assert!(trace.contains("trace.log:2 "), "{trace}");
        assert!(!term.text().contains("while it runs\n"), "{}", term.text());
        let op = fs::read_to_string(s.dir.join("operator.log")).unwrap();
        assert!(op.contains("an operator line"), "the operator log is as before: {op}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_trace_is_stamped_at_each_lines_start_and_the_terminal_sees_it_in_trace_mode() {
        let dir = temp_dir("trace");
        let term = Terminal::default();
        let mut s = open_session(&dir, TerminalMode::Trace, true, false, Box::new(term.clone())).unwrap();
        s.write("one\ntwo ");
        s.write("halves\n");
        s.mark("dump");
        s.write("partial");
        s.mark("after");
        s.event(Step(1_000_000), "RUN", "x", None, "machine");
        s.finish(None);
        assert!(term.text().starts_with("one\ntwo halves\npartial\n\u{bb} [   "), "{}", term.text());
        let trace = fs::read_to_string(s.dir.join("trace.log")).unwrap();
        let lines: Vec<&str> = trace.lines().collect();
        for (line, text) in lines.iter().zip(["one", "two halves", "partial"]) {
            assert_eq!(line.len(), 13 + text.len(), "{line:?}");
            assert!(line[..11].trim().parse::<f64>().is_ok() && &line[11..13] == "  " && &line[13..] == text, "{line:?}");
        }
        // the dump's mark is the third line, and the block points at it
        let block = trace.lines().find(|l| l.contains("   dump     ")).unwrap();
        assert!(block.ends_with(":3   (registers, the trap, the stack by EA, the code)"), "{block}");
        assert_eq!(s.marks["after"], 4, "the line after the partial one it ended");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_stop_block_is_last_in_all_three_files() {
        let dir = temp_dir("stop");
        let (mut s, term) = open(&dir, TerminalMode::Operator);
        s.t0 = sys::now() - 125.0;
        s.last_panel = Some(LastPanel { step: Step(40_400_000), text: "IPL or Install the System".to_string() });
        let m = Machine { reason: Some("STOP: the run's step cap 41871424 reached"), steps: 41_871_424 };
        let block = s.stop_block(Some(&m));
        assert_eq!(block[0], "== STOP   CAP       the run's step cap 41871424 reached");
        assert!(block[1].starts_with("   step     41,871,424       wall 2m 05s   ("), "{}", block[1]);
        assert!(block[1].ends_with(" instr/s overall)"));
        assert_eq!(block[2..5], ["   pc       0x1234", "   src      C600 4031", "   panel    IPL or Install the System  @ 40.40 M"]);
        assert_eq!(block[5], format!("   trace    {}", s.dir.join("trace.log").display()));
        assert_eq!(block[6], "   exit     0 (CAP)");
        assert_eq!(s.finish(Some(&m)).exit_status(), 0);
        assert_eq!(s.finish(Some(&m)).exit_status(), 0, "once");

        assert!(term.text().ends_with(&format!("{}\n", block[6])));
        let trace = fs::read_to_string(s.dir.join("trace.log")).unwrap();
        let lines: Vec<&str> = trace.lines().collect();
        let tail = &lines[lines.len() - 8..];
        assert_eq!((tail[0], tail[1]), ("", block[0].as_str()), "a blank line, then the block");
        assert!(tail[2].starts_with("   step     41,871,424       wall 2m 05s   ("));
        assert_eq!(tail[3..], block[2..]);
        let events = fs::read_to_string(s.dir.join("events.jsonl")).unwrap();
        let rec = json::parse(events.lines().last().unwrap()).unwrap();
        assert_eq!(rec.get("kind").unwrap().as_str(), Some("STOP"));
        assert_eq!(rec.get("class").unwrap().as_str(), Some("CAP"));
        assert_eq!(rec.get("text").unwrap().as_str(), Some("STOP: the run's step cap 41871424 reached"));
        assert_eq!(rec.get("step").unwrap().as_i64(), Some(41_871_424));
        assert_eq!(rec.get("block").unwrap().as_array().unwrap().len(), 7);
        assert_eq!(rec.as_object().unwrap().iter().map(|(k, _)| k).collect::<Vec<_>>(), ["wall", "step", "kind", "class", "text", "block", "source"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failure_outranks_the_machines_own_stop() {
        let dir = temp_dir("failure");
        let (mut s, _term) = open(&dir, TerminalMode::Operator);
        let m = Machine { reason: Some("GUEST HALTED THE MACHINE"), steps: 7 };
        assert_eq!(s.stop(None), (Class::Unclassified, "(no stop recorded -- the machine never ran)".to_string()));
        assert_eq!(s.stop(Some(&Machine { reason: None, steps: 0 })).0, Class::Unclassified);
        assert_eq!(s.stop(Some(&m)), (Class::Guest, "GUEST HALTED THE MACHINE".to_string()));
        assert_eq!(s.stop(Some(&m)).0.exit_status(), 4);
        assert_eq!(s.stop_block(None)[1..].len(), 3, "no machine: the wall, the trace, the exit");

        s.note_failure(Failure::Exit("the first is kept".into()));
        s.note_failure(Failure::Exit("a later one is not kept".into()));
        let (class, reason) = s.stop(Some(&m));
        assert_eq!(class, Class::Emulator);
        assert_eq!(reason, "EXIT: the first is kept");
        assert_eq!(s.finish(Some(&m)).exit_status(), 5);
        fs::remove_dir_all(&dir).unwrap();

        let (mut s, _term) = open(&dir, TerminalMode::Operator);
        s.note_failure(Failure::Exit("no install disc: nothing was named".into()));
        assert_eq!(s.stop(None), (Class::Emulator, "EXIT: no install disc: nothing was named".to_string()));
        s.finish(None);
        fs::remove_dir_all(&dir).unwrap();

        let (mut s, _term) = open(&dir, TerminalMode::Operator);
        s.signal = Some(StopSignal::Int);
        s.note_failure(Failure::Interrupted);
        assert_eq!(s.stop(Some(&m)), (Class::Operator, "OPERATOR: interrupted (SIGINT)".to_string()));
        assert_eq!(s.finish(Some(&m)).exit_status(), 3);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn each_session_is_written_into_its_own_directory_and_current_names_the_last() {
        let dir = temp_dir("sessions");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("chassis.toml"), "[machine]\n").unwrap();
        fs::create_dir_all(dir.join("storage")).unwrap();
        fs::write(dir.join("storage/dasd0.img"), "disk").unwrap();
        assert_eq!(current(&dir), None, "no session yet");

        let term = Terminal::default();
        let mut s = open_session(&dir, TerminalMode::Operator, true, true, Box::new(term)).unwrap();
        let stamp = s.started.stamp();
        let first = dir.join(SESSIONS).join(&stamp);
        assert_eq!((s.dir.as_path(), s.machine.as_path()), (first.as_path(), dir.as_path()));
        // current names the session by its name alone: a relative link, or (Windows) a file
        let pointer = dir.join(SESSIONS).join(CURRENT);
        assert_eq!(solstice_host::fs::read_pointer(&pointer), Some(PathBuf::from(&stamp)));
        if fs::symlink_metadata(&pointer).unwrap().file_type().is_symlink() {
            assert_eq!(fs::read_link(&pointer).unwrap(), PathBuf::from(&stamp), "a relative link");
        }
        assert_eq!(current(&dir), Some(first.clone()));
        for name in ["operator.log", "trace.log", "events.jsonl", CONFIG] {
            assert!(first.join(name).is_file() && !dir.join(name).exists(), "{name}");
        }
        assert!(dir.join("chassis.toml").exists() && dir.join("storage/dasd0.img").exists());
        let lock = fs::read_to_string(dir.join(LOCK)).unwrap();
        assert_eq!(lock, format!("pid {} since {}\n", std::process::id(), s.started.iso()));

        // one run per machine at a time
        let again = open_session(&dir, TerminalMode::Operator, true, true, Box::new(Terminal::default())).err().unwrap();
        assert_eq!(again.0, format!("machine {} is in use ({}); one run per machine at a time", dir.display(), lock.trim()));
        // held here, by the path the session was given or another spelling of it
        assert_eq!(held_here(&dir).as_deref(), Some(lock.trim()));
        assert_eq!(held_here(&dir.join(SESSIONS).join("..")).as_deref(), Some(lock.trim()));

        // paths: a name within the session or a refusal; the cache is the machine's
        assert_eq!(s.path(&["captures", "frames", "1.bin"]).unwrap(), first.join("captures/frames/1.bin"));
        assert!(first.join("captures/frames").is_dir());
        assert!(s.path(&["..", "chassis.toml"]).unwrap_err().0.contains("not a name within the session"));
        assert!(s.path(&[]).is_err() && s.path(&["a/b"]).is_err());
        assert_eq!(s.write_artifact("notes.tsv", "new").unwrap(), first.join("notes.tsv"));
        assert_eq!(s.cache_dir(&["media"]).unwrap(), dir.join("cache/media"));
        s.event(Step(0), "RUN", "the first", None, "machine");
        s.finish(None);
        assert_eq!(held_here(&dir), None, "released at the finish");

        // the next session: a directory of its own (-2 within the same second), current moved,
        // the first one left as it was written
        let s2 = open_session(&dir, TerminalMode::Operator, true, true, Box::new(Terminal::default())).unwrap();
        assert_ne!(s2.dir, first);
        assert_eq!(current(&dir), Some(s2.dir.clone()));
        if s2.started.stamp() == stamp {
            assert_eq!(s2.dir, dir.join(SESSIONS).join(format!("{stamp}-2")));
        }
        assert!(fs::read_to_string(first.join("operator.log")).unwrap().contains("the first"));
        assert!(fs::read_to_string(first.join("operator.log")).unwrap().contains("== STOP"));
        assert_eq!(fs::read_to_string(current(&dir).unwrap().join("operator.log")).unwrap(), "");
        assert!(!dir.join(SESSIONS).join(format!("{CURRENT}.tmp")).exists());
        // where the pointer is a link (a Unix host), a path goes through it; where it is a file
        // naming the session (Windows), it does not
        if fs::symlink_metadata(dir.join(SESSIONS).join(CURRENT)).unwrap().file_type().is_symlink() {
            assert_eq!(fs::read_to_string(dir.join(SESSIONS).join(CURRENT).join("operator.log")).unwrap(), "", "a path through the link");
        }
        // a session elsewhere, by a link (where the host lets every user make one, or this
        // user may)
        let made = solstice_host::fs::symlink(&first, dir.join(SESSIONS).join("elsewhere"));
        if solstice_host::fs::anyone_links() {
            made.as_ref().unwrap();
        }
        let elsewhere = made.is_ok();
        let absolute = first.display().to_string();
        for name in ["..", "../storage", ".", "gone", "elsewhere", absolute.as_str()] {
            if name == "elsewhere" && !elsewhere {
                continue;
            }
            fs::remove_file(dir.join(SESSIONS).join(CURRENT)).unwrap();
            solstice_host::fs::point(name, &dir.join(SESSIONS).join(CURRENT)).unwrap();
            assert_eq!(current(&dir), None, "{name:?}: a session's directory within sessions/ only");
        }
        point_current(&dir, &stamp).unwrap();
        assert_eq!(current(&dir), Some(first.clone()), "pointed back");
        assert!(dir.join("cache/media").is_dir());
        drop(s2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_lock_is_released_while_another_copy_of_its_descriptor_is_open() {
        // a copy of the descriptor, as a child forked during the run holds until it execs
        let dir = temp_dir("release");
        let (mut s, _term) = open(&dir, TerminalMode::Operator);
        let copy = s.lock.as_ref().unwrap().duplicate().unwrap();
        s.finish(None);
        let (s, _term) = open(&dir, TerminalMode::Operator);
        drop(copy);

        // a run that ends without its STOP block releases the lock as well
        let copy = s.lock.as_ref().unwrap().duplicate().unwrap();
        drop(s);
        let (mut s, _term) = open(&dir, TerminalMode::Operator);
        drop(copy);
        s.finish(None);
        fs::remove_dir_all(dir).unwrap();
    }
}
