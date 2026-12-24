//! A phase, run: the machine booted, each step's screen waited for and answered, the rules
//! applied to the screens between, and the run's end checked -- with nobody watching.
//!
//! The loop looks at three things: the run (has it ended, and how), its events (an SRC a
//! `fail` line names ends the phase; an SRC goal is reached), and the screen.  An armed screen
//! not acted on yet is, in order: the step's goal (its actions run, the next step begins), a
//! rule's (the step's rules first, then the phase's), or UNKNOWN -- and an unknown screen that
//! stays the same for the pack's grace ends the phase as UNEXPECTED, with the screen kept.
//! Nothing new from the machine -- no frame, no event -- for the phase's `stall` is a hang.
//!
//! A stop signal to the program (Ctrl-C) ends the phase too, as INTERRUPTED, wherever it finds
//! it: the run then ends the way any run ends.
//!
//! Those failures are the run's path, and each ends the phase.  An `expect` that does not hold
//! is a failure too, kept with its screen, and the phase goes on to its end: the phase fails,
//! and the steps and expectations after it are still run.
//!
//! The engine drives a [`Target`]; the program's is the machine and its console
//! (`main.rs`), a test's is a script of screens.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

use solstice_system::stops::{self, Class};
use solstice_system::sys::{Civil, StopSignal};

use crate::machine::{Event, Exit};
use crate::operator::{InputField, Key, Snapshot};
use crate::pack::{Action, Arg, End, Expect, Phase, Step, describe_action};
use crate::report::{elapsed, millions};

/// A rule may answer this many screens in one step; more is a loop.
pub const RULE_LIMIT: u32 = 50;
/// How long an interrupted run has to stop.
pub const STOP_PATIENCE: Duration = Duration::from_secs(300);
/// How long the screen is watched between looks at the run and its events.
const TICK: Duration = Duration::from_millis(50);
/// The system often re-arms the screen just answered before the answer takes effect, unchanged
/// or with a message on its last row: the same screen armed again within this long is not
/// answered again.
pub const REARM: Duration = Duration::from_secs(10);
/// How long a run whose console has closed has to end before the closed console is the failure.
const CLOSED_PATIENCE: Duration = Duration::from_secs(60);

/// The text of one of [`crate::pack::NOW_VALUES`], the host's local clock at the moment an
/// action types it, two digits each (`NOW_YEAR` with the century left off); `NOW_DATE` is the
/// three as MM/DD/YY and `NOW_TIME` as HH:MM:SS, for a screen whose date or time is one field.
/// None for any other name.
fn now_value(name: &str, now: Civil) -> Option<String> {
    let n = match name {
        "NOW_DATE" => return Some(format!("{:02}/{:02}/{:02}", now.month, now.day, now.year.rem_euclid(100))),
        "NOW_TIME" => return Some(format!("{:02}:{:02}:{:02}", now.hour, now.minute, now.second)),
        "NOW_MONTH" => now.month,
        "NOW_DAY" => now.day,
        "NOW_YEAR" => now.year.rem_euclid(100) as u32,
        "NOW_HOUR" => now.hour,
        "NOW_MINUTE" => now.minute,
        "NOW_SECOND" => now.second,
        _ => return None,
    };
    Some(format!("{n:02}"))
}

/// Three two-digit numbers: a date (month, day, year) or a time of day (hour, minute, second).
type Triple = (u32, u32, u32);

/// The clock the screen shows: its first HH:MM:SS, and the MM/DD/YY before it on that row when
/// there is one.
fn screen_clock(rows: &[String]) -> Option<(Option<Triple>, Triple)> {
    fn triple(c: &[char], at: usize, sep: char) -> Option<Triple> {
        let d = |i: usize| c.get(at + i).and_then(|ch| ch.to_digit(10));
        if c.get(at + 2) != Some(&sep) || c.get(at + 5) != Some(&sep) {
            return None;
        }
        Some((d(0)? * 10 + d(1)?, d(3)? * 10 + d(4)?, d(6)? * 10 + d(7)?))
    }
    for row in rows {
        let c: Vec<char> = row.chars().collect();
        let Some(at) = (0..c.len()).find(|&i| triple(&c, i, ':').is_some()) else { continue };
        let time = triple(&c, at, ':')?;
        let date = (0..at).rev().find_map(|i| triple(&c, i, '/'));
        return Some((date, time));
    }
    None
}

/// Whether the clock the screen shows is within `within` of `host`, the host's local date and
/// time; the finding either way, in words.  A screen with no date compares the time of day
/// alone, across midnight.
fn clock_check(rows: &[String], host: Civil, within: Duration) -> Result<String, String> {
    let (date, (h, m, s)) = screen_clock(rows).ok_or("time: no HH:MM:SS on the screen")?;
    let shown = Civil { year: date.map_or(host.year, |(_, _, y)| 2000 + y as i64), month: date.map_or(host.month, |(mo, _, _)| mo), day: date.map_or(host.day, |(_, d, _)| d), hour: h, minute: m, second: s };
    if !shown.valid() {
        return Err(format!("time: the screen shows {}, which is no date and time", shown.iso()));
    }
    let mut apart = shown.secs() - host.secs();
    if date.is_none() {
        apart = apart.rem_euclid(86_400);
        if apart > 43_200 {
            apart -= 86_400;
        }
    }
    let said = format!("the screen's clock {} {}, the host's {}: {} s apart", if date.is_some() { "says" } else { "says (time of day only)" }, shown.iso(), host.iso(), apart);
    if apart.unsigned_abs() > within.as_secs() {
        Err(format!("{said}, more than the {} s allowed", within.as_secs()))
    } else {
        Ok(said)
    }
}

/// A key sent, with what was typed for it (a hidden field's value masked), for the log.
fn narrate_key(key: Key, typed: &[(InputField, String)]) -> String {
    let values: Vec<String> = typed.iter().map(|(f, v)| if f.hidden { "**MASKED**".to_string() } else { format!("{v:?}") }).collect();
    if values.is_empty() {
        format!("  key {}", key.name())
    } else {
        format!("  key {} with {}", key.name(), values.join(", "))
    }
}

/// How far `at` is past `before`, in words: the wall time and the instructions since, or a new
/// IPL when the count started again.
pub fn since(before: Reached, at: Reached) -> String {
    let wall = elapsed(at.wall.saturating_sub(before.wall));
    match at.step.checked_sub(before.step) {
        Some(steps) => format!("+{wall} (+{})", millions(steps)),
        None => format!("+{wall} (a new IPL)"),
    }
}

/// The screen less its last row, where the system writes its messages.
fn body(rows: &[String]) -> &[String] {
    &rows[..rows.len().saturating_sub(1)]
}

/// A run that ended `exit`, its STOP record's text `stop`, stopped in `class`: `Ok`, or why
/// not, in words, with the stop's text.
pub fn stopped_in(class: Class, exit: Exit, stop: Option<&str>) -> Result<(), String> {
    if exit == Exit::Class(class) {
        return Ok(());
    }
    let stop = stop.map(|t| format!(": {t}")).unwrap_or_default();
    Err(format!("the run ended {exit}{stop}; the pack says {} ({})", class.name(), class.exit_status()))
}

/// A run that ended `exit`, its STOP record's text `stop`, ended as `end exit CLASS ["TEXT"]`
/// says: in that class, its stop's text holding the text when the pack gives one.  Without a
/// text, `GUEST` is the system powering the machine off ([`stops::powered_off`]): a machine
/// check, a program check, a termination or a halt is not, and a run that wrote no STOP record
/// cannot show it was.  `Ok`, or why not, in words, with the stop's text.
pub fn exited_as(class: Class, says: Option<&str>, exit: Exit, stop: Option<&str>) -> Result<(), String> {
    stopped_in(class, exit, stop)?;
    match (says, stop) {
        (Some(t), Some(s)) if s.contains(t) => Ok(()),
        (Some(t), Some(s)) => Err(format!("the run ended {exit}: {s}; the pack says a {} stop saying {t:?}", class.name())),
        (Some(t), None) => Err(format!("the run ended {exit} and wrote no STOP record; the pack says a {} stop saying {t:?}", class.name())),
        (None, _) if class != Class::Guest => Ok(()),
        (None, Some(s)) if stops::powered_off(class, s) => Ok(()),
        (None, Some(s)) => Err(format!("the run ended {exit}: {s}; the pack says the system powers the machine off")),
        (None, None) => Err(format!("the run ended {exit} and wrote no STOP record; the pack says the system powers the machine off, which only that record shows")),
    }
}

/// What the engine operates.
pub trait Target {
    fn snapshot(&self) -> Snapshot;
    /// Return once a frame after `frame` is up, or after `timeout`.
    fn wait(&self, frame: u64, timeout: Duration);
    fn press(&mut self, key: Key, typed: &[(InputField, String)]) -> Result<(), String>;
    fn events(&mut self) -> Vec<Event>;
    fn exited(&mut self) -> Option<Exit>;
    /// What stopped the run, once it has ended: its STOP record's text ([`Run::stop_text`]).
    ///
    /// [`Run::stop_text`]: crate::machine::Run::stop_text
    fn stop_text(&mut self) -> Option<String> {
        None
    }
    fn interrupt(&mut self) -> Result<(), String>;
    /// Load the pack's medium `name`.
    fn media_load(&mut self, name: &str) -> Result<(), String>;
    fn media_eject(&mut self) -> Result<(), String>;
    /// A System/38's magazine or I/O slot `place` loaded with the pack's medium `name`
    /// (`None`: emptied).
    fn media_diskette(&mut self, place: &str, name: Option<&str>) -> Result<(), String>;
    fn panel(&mut self, words: &[String]) -> Result<(), String>;
    /// Where the pack says the medium `name` is, as written (relative to the media root).
    fn medium_location(&self, _name: &str) -> Option<String> {
        None
    }
    /// The text of the machine's file at `path`, relative to the machine's directory.
    fn read_file(&self, path: &str) -> Result<String, String> {
        Err(format!("{path}: no machine directory to read it in"))
    }
    /// The stop signal the program was sent, once one has come ([`crate::interrupted`]).
    fn interrupted(&self) -> Option<StopSignal> {
        None
    }
    /// Why this part is given up, when another part of the phase going wrong ends it.
    fn abandoned(&self) -> Option<String> {
        None
    }
    /// How the part of the display `name` ended: `Some(None)` while it still runs, then whether
    /// it did its steps without failing (`None`: the phase has no such part).
    fn part_done(&self, _name: &str) -> Option<Option<bool>> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailKind {
    /// A screen wanted input that no step and no rule expects.
    Unexpected,
    /// A step's goal, or the run's end, did not come within its budget.
    Timeout,
    /// A rule answered the same step's screens more than [`RULE_LIMIT`] times.
    Loop,
    /// Nothing new from the machine for the phase's stall.
    Stall,
    /// The run ended other than the pack says it ends.
    Stopped,
    /// An SRC or an IPL a `fail` line names.
    Event,
    /// An action could not be done.
    Action,
    /// The pack's own `fail`.
    Told,
    /// An `expect` that did not hold: the phase fails, and goes on.
    Expect,
    /// The program was sent a stop signal (Ctrl-C).
    Interrupted,
}

impl FailKind {
    pub fn name(self) -> &'static str {
        match self {
            FailKind::Unexpected => "UNEXPECTED SCREEN",
            FailKind::Timeout => "TIMEOUT",
            FailKind::Loop => "LOOP",
            FailKind::Stall => "STALL",
            FailKind::Stopped => "STOPPED",
            FailKind::Event => "EVENT",
            FailKind::Action => "ACTION FAILED",
            FailKind::Told => "FAILED BY THE PACK",
            FailKind::Expect => "EXPECT FAILED",
            FailKind::Interrupted => "INTERRUPTED",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailKind,
    pub message: String,
    /// The pack line it happened at.
    pub line: usize,
    /// The screen at that moment.
    pub screen: Vec<String>,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at pack line {}: {}", self.kind.name(), self.line, self.message)
    }
}

/// When a step's goal came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reached {
    /// Since the phase's boot.
    pub wall: Duration,
    /// The last instruction count the machine's events had given.
    pub step: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRecord {
    pub goal: String,
    pub line: usize,
    pub reached: Option<Reached>,
    /// (the rule's pack line, its matcher, how many screens it answered)
    pub rules: Vec<(usize, String, u32)>,
}

/// What an `expect` found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// It held: the pack line, and what it found, in words.
    Met { line: usize, finding: String },
    /// It did not: the failure, with the screen it looked at.
    Unmet(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expectation {
    /// The step whose actions, or a rule answering while it was waited for, made it; `None`:
    /// while the run's end was waited for.
    pub step: Option<usize>,
    pub found: Found,
}

impl Expectation {
    pub fn line(&self) -> usize {
        match &self.found {
            Found::Met { line, .. } => *line,
            Found::Unmet(f) => f.line,
        }
    }

    /// What it found, in words.
    pub fn finding(&self) -> &str {
        match &self.found {
            Found::Met { finding, .. } => finding,
            Found::Unmet(f) => &f.message,
        }
    }

    pub fn unmet(&self) -> Option<&Failure> {
        match &self.found {
            Found::Met { .. } => None,
            Found::Unmet(f) => Some(f),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub steps: Vec<StepRecord>,
    /// What ended the phase short of its end.
    pub failure: Option<Failure>,
    /// Every `expect` done, in order.
    pub expectations: Vec<Expectation>,
    pub exit: Option<Exit>,
    /// What stopped the run, when it ended: the text of its STOP record.
    pub stop: Option<String>,
    pub wall: Duration,
    pub last_step: u64,
    /// Every SRC the run posted, in order, with its instruction count.
    pub srcs: Vec<(u64, String)>,
}

impl Outcome {
    /// The phase went the way the pack says, to its end: the machine is where the next phase
    /// expects it.
    pub fn completed(&self) -> bool {
        self.failure.is_none()
    }

    /// It completed, and every expectation held.
    pub fn passed(&self) -> bool {
        self.completed() && self.unmet().next().is_none()
    }

    /// The expectations that did not hold.
    pub fn unmet(&self) -> impl Iterator<Item = &Failure> {
        self.expectations.iter().filter_map(Expectation::unmet)
    }

    /// The failure to lead with: the one that ended the phase, or else the first expectation
    /// that did not hold.
    pub fn headline(&self) -> Option<&Failure> {
        self.failure.as_ref().or_else(|| self.unmet().next())
    }
}

/// Run `phase` on `target`, booted at `started`.  `values` are the pack's, resolved.
pub fn run_phase(phase: &Phase, values: &BTreeMap<String, String>, grace: Duration, started: Instant, target: &mut dyn Target, log: &mut dyn FnMut(&str)) -> Outcome {
    let mut r = Runner {
        log,
        phase,
        values,
        grace,
        started,
        deadline: started + phase.budget,
        last_news: Instant::now(),
        last_frame: 0,
        handled: 0,
        unknown: None,
        answered: None,
        closed_at: None,
        last_step: 0,
        srcs: Vec::new(),
        pending: VecDeque::new(),
        sent: VecDeque::new(),
        again: None,
        records: phase.steps.iter().map(|s| StepRecord { goal: s.goal.to_string(), line: s.line, reached: None, rules: Vec::new() }).collect(),
        expectations: Vec::new(),
    };
    let failure = r.drive(target).err();
    let exit = target.exited();
    let stop = exit.and_then(|_| target.stop_text());
    Outcome { steps: r.records, failure, expectations: r.expectations, exit, stop, wall: r.started.elapsed(), last_step: r.last_step, srcs: r.srcs }
}

struct Runner<'a> {
    /// Where the engine says what it is doing, a line at a time.
    log: &'a mut dyn FnMut(&str),
    phase: &'a Phase,
    values: &'a BTreeMap<String, String>,
    grace: Duration,
    started: Instant,
    deadline: Instant,
    /// The last time the machine said anything new (a frame or an event).
    last_news: Instant,
    last_frame: u64,
    /// The last frame acted on: a screen is answered once.
    handled: u64,
    /// An armed screen nothing expects, and since when it has stood.
    unknown: Option<(Vec<String>, Instant)>,
    /// The last screen answered, and when.
    answered: Option<(Vec<String>, Instant)>,
    /// When the console was found closed.
    closed_at: Option<Instant>,
    last_step: u64,
    srcs: Vec<(u64, String)>,
    /// Events read from the machine and not yet looked at.
    pending: VecDeque<Event>,
    /// The last keys sent, the newest last.
    sent: VecDeque<Sent>,
    /// A key the console did not take, to be sent again when its screen is back; forgotten when
    /// a step's goal is reached first.
    again: Option<Sent>,
    records: Vec<StepRecord>,
    expectations: Vec<Expectation>,
}

/// The keys kept for [`Runner::sent`]: more than can be on their way at once.
const SENT_KEPT: usize = 4;

/// A key sent, what was typed with it, and the screen it was typed on.
struct Sent {
    key: Key,
    typed: Vec<(InputField, String)>,
    rows: Vec<String>,
}

/// What one look found.
enum Look {
    Goal,
    Nothing,
}

impl<'a> Runner<'a> {
    fn fail(&self, kind: FailKind, line: usize, message: impl Into<String>, target: &dyn Target) -> Failure {
        Failure { kind, message: message.into(), line, screen: target.snapshot().rows }
    }

    /// The phase's end when the program has been sent a stop signal: looked at before anything
    /// else, so a run the same Ctrl-C stopped reads as interrupted, not as stopped.
    fn signalled(&self, line: usize, target: &dyn Target) -> Result<(), Failure> {
        match target.interrupted() {
            None => match target.abandoned() {
                None => Ok(()),
                Some(why) => Err(self.fail(FailKind::Stopped, line, why, target)),
            },
            Some(sig) => Err(self.fail(FailKind::Interrupted, line, format!("the program was sent {sig}: the run ends here"), target)),
        }
    }

    fn drive(&mut self, target: &mut dyn Target) -> Result<(), Failure> {
        if !self.phase.start_actions.is_empty() {
            let actions = self.phase.start_actions.clone();
            self.act(&actions, self.phase.line, 0, target)?;
        }
        for (k, step) in self.phase.steps.iter().enumerate() {
            let budget = step.budget.map_or(self.deadline, |b| (Instant::now() + b).min(self.deadline));
            let mut again = Instant::now();
            loop {
                self.signalled(step.line, target)?;
                if let Some(exit) = target.exited() {
                    let stop = target.stop_text().map(|t| format!(": {t}")).unwrap_or_default();
                    let msg = format!("the run ended, {exit}{stop}, while step {} ({}) was waited for", k + 1, step.goal);
                    return Err(self.fail(FailKind::Stopped, step.line, msg, target));
                }
                if let Look::Goal = self.look(Some(step), k, target)? {
                    let at = Reached { wall: self.started.elapsed(), step: self.last_step };
                    let before = k.checked_sub(1).and_then(|j| self.records[j].reached).unwrap_or(Reached { wall: Duration::ZERO, step: 0 });
                    self.records[k].reached = Some(at);
                    // the machine is past the screen of a key not taken: what comes later is not it
                    self.again = None;
                    (self.log)(&format!("step {} {} reached at {} ({}), {}", k + 1, step.goal, elapsed(at.wall), millions(at.step), since(before, at)));
                    break;
                }
                if Instant::now() >= budget {
                    let msg = format!("step {} ({}) did not come within its budget", k + 1, step.goal);
                    return Err(self.fail(FailKind::Timeout, step.line, msg, target));
                }
                // the step's `every`: done again each time that long has passed
                if let Some((apart, actions)) = &step.every {
                    if again.elapsed() >= *apart {
                        let said: Vec<String> = actions.iter().map(|a| match a {
                            Action::Press(k) => format!("key {}", k.name().to_lowercase()),
                            Action::Sleep(d) => format!("sleep {}", elapsed(*d)),
                            Action::Await(n) => format!("await {n}"),
                            other => describe_action(other).to_string(),
                        }).collect();
                        (self.log)(&format!("  every {}: {}", elapsed(*apart), said.join("; ")));
                        self.act(actions, step.line, k, target)?;
                        again = Instant::now();
                    }
                }
                target.wait(self.last_frame, TICK);
            }
            let actions = step.actions.clone();
            self.act(&actions, step.line, k, target)?;
        }
        self.finish(target)
    }

    /// The run's end, as the pack says it ends.
    fn finish(&mut self, target: &mut dyn Target) -> Result<(), Failure> {
        let (want, line) = (&self.phase.end, self.phase.steps.last().map_or(self.phase.line, |s| s.line));
        let (class, says) = match want {
            End::Stop(c) => {
                target.interrupt().map_err(|e| self.fail(FailKind::Action, line, e, target))?;
                self.deadline = Instant::now() + STOP_PATIENCE;
                (*c, None)
            }
            End::Exit(c, says) => (*c, Some(says.as_deref())),
            End::Continue => {
                // the next phase carries on in this run: it must still be going
                return match target.exited() {
                    None => Ok(()),
                    Some(exit) => Err(self.fail(FailKind::Stopped, line, format!("the run ended, {exit}; the pack says it goes on into the next phase"), target)),
                };
            }
            End::Standby => return self.stand_by(line, target),
        };
        let exit = loop {
            self.signalled(line, target)?;
            if let Some(exit) = target.exited() {
                break exit;
            }
            self.look(None, self.records.len(), target)?;
            if Instant::now() >= self.deadline {
                let msg = format!("the run did not end ({}) within the phase's budget", class.name());
                return Err(self.fail(FailKind::Timeout, line, msg, target));
            }
            target.wait(self.last_frame, TICK);
        };
        self.pending.extend(target.events());
        while let Some(e) = self.pending.pop_front() {
            self.note(&e, None, target)?;
        }
        let stop = target.stop_text();
        let met = match says {
            None => stopped_in(class, exit, stop.as_deref()),
            Some(says) => exited_as(class, says, exit, stop.as_deref()),
        };
        met.map_err(|msg| self.fail(FailKind::Stopped, line, msg, target))
    }

    /// The phase's end in standby: the system powers the machine off, the service processor
    /// says so, and the run is still going.  The console may have gone with the power; the
    /// screen is not looked at.
    fn stand_by(&mut self, line: usize, target: &mut dyn Target) -> Result<(), Failure> {
        loop {
            self.signalled(line, target)?;
            self.pending.extend(target.events());
            while let Some(e) = self.pending.pop_front() {
                let standing = e.standby();
                self.note(&e, None, target)?;
                if standing {
                    return match target.exited() {
                        None => Ok(()),
                        Some(exit) => Err(self.fail(FailKind::Stopped, line, format!("the run ended, {exit}, as the machine stood by; the pack says the run goes on"), target)),
                    };
                }
            }
            if let Some(exit) = target.exited() {
                return Err(self.fail(FailKind::Stopped, line, format!("the run ended, {exit}; the pack says the machine stands by with the run going"), target));
            }
            if Instant::now() >= self.deadline {
                return Err(self.fail(FailKind::Timeout, line, "the machine did not stand by within the phase's budget", target));
            }
            target.wait(self.last_frame, TICK);
        }
    }

    /// One look at the events and the screen while `step` (none: the run's end) is waited for.
    fn look(&mut self, step: Option<&Step>, k: usize, target: &mut dyn Target) -> Result<Look, Failure> {
        self.signalled(step.map_or(self.phase.line, |s| s.line), target)?;
        // the screen first, then the events: a key not taken is told before the screen that
        // shows it
        let snap = target.snapshot();
        self.news(target);
        // one at a time: an SRC goal leaves the events after it to the next step
        while let Some(e) = self.pending.pop_front() {
            if self.note(&e, step, target)? {
                return Ok(Look::Goal);
            }
        }
        if snap.frame != self.last_frame {
            self.last_frame = snap.frame;
            self.last_news = Instant::now();
        }
        if let Some(why) = &snap.closed {
            // the run is ending (the procedure's stop, a power-off, a crash): its exit says how
            let since = *self.closed_at.get_or_insert_with(Instant::now);
            if step.is_some() && target.exited().is_none() && since.elapsed() >= CLOSED_PATIENCE {
                let line = step.map_or(self.phase.line, |s| s.line);
                let msg = format!("the console: {why}, and the run did not end within {} s", CLOSED_PATIENCE.as_secs());
                return Err(self.fail(FailKind::Stopped, line, msg, target));
            }
            return Ok(Look::Nothing);
        }
        if self.last_news.elapsed() >= self.phase.stall {
            let line = step.map_or(self.phase.line, |s| s.line);
            let msg = format!("nothing new from the machine (no screen, no event) for {} s", self.phase.stall.as_secs());
            return Err(self.fail(FailKind::Stall, line, msg, target));
        }
        if snap.frame <= self.handled {
            return Ok(Look::Nothing);
        }
        if self.send_again(&snap, step.map_or(self.phase.line, |s| s.line), target)? {
            return Ok(Look::Nothing);
        }
        // a step watching a screen as shown: the screen need not take input
        if let Some(s) = step.filter(|s| s.goal.is_shown()) {
            if s.goal.on_screen(&snap.rows) {
                self.unknown = None;
                self.handled = snap.frame;
                return Ok(Look::Goal);
            }
        }
        if !snap.armed {
            return Ok(Look::Nothing);
        }
        if self.answered.as_ref().is_some_and(|(rows, at)| body(rows) == body(&snap.rows) && at.elapsed() < REARM) {
            return Ok(Look::Nothing);
        }
        if let Some(s) = step {
            if !s.goal.is_event() && s.goal.on_screen(&snap.rows) {
                self.unknown = None;
                self.handled = snap.frame;
                self.answered = Some((snap.rows, Instant::now()));
                return Ok(Look::Goal);
            }
        }
        let step_rules = step.map_or(&[][..], |s| &s.rules[..]);
        if let Some(rule) = step_rules.iter().chain(self.phase.rules.iter()).find(|r| r.when.on_screen(&snap.rows)) {
            self.unknown = None;
            self.handled = snap.frame;
            self.answered = Some((snap.rows.clone(), Instant::now()));
            if let Some(rec) = self.records.get_mut(k) {
                let times = match rec.rules.iter_mut().find(|(l, _, _)| *l == rule.line) {
                    Some(entry) => {
                        entry.2 += 1;
                        entry.2
                    }
                    None => {
                        rec.rules.push((rule.line, rule.when.to_string(), 1));
                        1
                    }
                };
                if times > RULE_LIMIT {
                    let msg = format!("the rule {} answered {times} screens in one step", rule.when);
                    return Err(self.fail(FailKind::Loop, rule.line, msg, target));
                }
            }
            let actions = rule.actions.clone();
            (self.log)(&format!("  rule {} (line {}) answers a screen", rule.when, rule.line));
            self.act(&actions, rule.line, k, target)?;
            return Ok(Look::Nothing);
        }
        let step_waits = step.map_or(&[][..], |s| &s.waits[..]);
        if step_waits.iter().chain(self.phase.waits.iter()).any(|w| w.on_screen(&snap.rows)) {
            self.unknown = None;
            return Ok(Look::Nothing);
        }
        match &self.unknown {
            Some((rows, since)) if *rows == snap.rows => {
                if since.elapsed() >= self.grace {
                    let line = step.map_or(self.phase.line, |s| s.line);
                    let waiting = step.map_or_else(|| "the run's end".to_string(), |s| format!("step {} ({})", k + 1, s.goal));
                    let msg = format!("a screen wants input that no step and no rule expects, while {waiting} was waited for");
                    return Err(self.fail(FailKind::Unexpected, line, msg, target));
                }
            }
            _ => self.unknown = Some((snap.rows.clone(), Instant::now())),
        }
        Ok(Look::Nothing)
    }

    /// The machine's new events, kept for [`Runner::note`]; a key the console did not take is
    /// kept to be sent again.
    fn news(&mut self, target: &mut dyn Target) {
        let events = target.events();
        if !events.is_empty() {
            self.last_news = Instant::now();
        }
        for (aid, fields) in events.iter().filter_map(Event::key_not_taken) {
            let Some(i) = self.sent.iter().rposition(|s| s.key.aid() == Some(aid) && s.typed.len() == fields) else { continue };
            if let Some(s) = self.sent.remove(i) {
                (self.log)(&format!("  key {} not taken: the system had taken its screen down", s.key.name()));
                self.again = Some(s);
            }
        }
        self.pending.extend(events);
    }

    /// With a key to send again and its screen `snap` back: whether that is so, the key sent
    /// once the screen takes input.  What it was typed on is gone meanwhile -- a break message
    /// is up, say -- and is the rules' to answer.
    fn send_again(&mut self, snap: &Snapshot, line: usize, target: &mut dyn Target) -> Result<bool, Failure> {
        if !self.again.as_ref().is_some_and(|s| body(&s.rows) == body(&snap.rows)) {
            return Ok(false);
        }
        if snap.armed {
            if let Some(s) = self.again.take() {
                (self.log)(&format!("{} again", narrate_key(s.key, &s.typed)));
                self.unknown = None;
                self.handled = snap.frame;
                self.press(s.key, s.typed, target).map_err(|e| self.fail(FailKind::Action, line, e, target))?;
            }
        }
        Ok(true)
    }

    /// Press `key` with `typed`, and keep what was sent.
    fn press(&mut self, key: Key, typed: Vec<(InputField, String)>, target: &mut dyn Target) -> Result<(), String> {
        let rows = target.snapshot().rows;
        let done = target.press(key, &typed);
        if self.sent.len() == SENT_KEPT {
            self.sent.pop_front();
        }
        self.sent.push_back(Sent { key, typed, rows });
        done
    }

    /// One event: its instruction count (an IPL counts from zero), an SRC kept, an SRC or IPL
    /// a `fail` line names (the phase fails) or the step's event goal (true).
    fn note(&mut self, e: &Event, step: Option<&Step>, target: &dyn Target) -> Result<bool, Failure> {
        // an IPL counts its instructions from zero; a standby's zero is no count
        if e.step != 0 || e.ipl().is_some() {
            self.last_step = e.step;
        }
        let (src, ipl) = (e.src(), e.ipl());
        if e.refused_power_on() {
            let line = step.map_or(self.phase.line, |s| s.line);
            return Err(self.fail(FailKind::Event, line, e.text.clone(), target));
        }
        if src.is_none() && ipl.is_none() {
            return Ok(false);
        }
        if let Some(code) = src {
            self.srcs.push((e.step, code.to_string()));
        }
        if let Some(m) = self.phase.fails.iter().find(|m| m.on_event(src, ipl)) {
            let line = step.map_or(self.phase.line, |s| s.line);
            let what = src.map_or_else(|| format!("IPL {} began", ipl.unwrap_or(0)), |code| format!("SRC {code} at step {}", e.step));
            return Err(self.fail(FailKind::Event, line, format!("{what} (fail {m})"), target));
        }
        Ok(step.is_some_and(|s| s.goal.is_event() && s.goal.on_event(src, ipl)))
    }

    fn value(&self, arg: &Arg) -> String {
        match arg {
            Arg::Text(t) => t.clone(),
            Arg::Var(v) => self.values.get(v).cloned().or_else(|| now_value(v, Civil::local(solstice_system::sys::now().floor() as i64))).unwrap_or_default(),
        }
    }

    /// Do `actions` (from pack line `line`) on the screen that is up.
    fn act(&mut self, actions: &[Action], line: usize, k: usize, target: &mut dyn Target) -> Result<(), Failure> {
        let mut typed: Vec<(InputField, String)> = Vec::new();
        for a in actions {
            self.signalled(line, target)?;
            let snap = target.snapshot();
            let field = |found: Option<InputField>, what: String| found.ok_or(what);
            let staged = match a {
                Action::Field(n, v) => Some(field(snap.fields.get(n - 1).copied(), format!("field {n}: the screen has {} input field(s)", snap.fields.len())).map(|f| (f, self.value(v)))),
                Action::Fill(label, v) => Some(field(snap.field_after(label), format!("fill {label:?}: no input field after that label")).map(|f| (f, self.value(v)))),
                Action::At(r, c, v) => Some(field(snap.field_at(*r, *c), format!("at {r} {c}: no input field there")).map(|f| (f, self.value(v)))),
                _ => None,
            };
            if let Some(s) = staged {
                typed.push(s.map_err(|e| self.fail(FailKind::Action, line, e, target))?);
                continue;
            }
            let done = match a {
                Action::Press(key) => {
                    if key.needs_read() && !snap.armed {
                        self.await_read(line, target)?;
                    }
                    (self.log)(&narrate_key(*key, &typed));
                    self.press(*key, std::mem::take(&mut typed), target)
                }
                Action::MediaLoad(name) => {
                    let at = target.medium_location(name).map_or(String::new(), |l| format!(" ({l})"));
                    (self.log)(&format!("  media load {name}{at}"));
                    target.media_load(name)
                }
                Action::MediaEject => {
                    (self.log)("  media eject");
                    target.media_eject()
                }
                Action::MediaDiskette(place, name) => {
                    (self.log)(&format!("  media diskette {place} {}", name.as_deref().unwrap_or("out")));
                    target.media_diskette(place, name.as_deref())
                }
                Action::Panel(words) => {
                    (self.log)(&format!("  panel {}", words.join(" ")));
                    target.panel(words)
                }
                Action::Stop => target.interrupt(),
                Action::Sleep(d) => {
                    let until = Instant::now() + *d;
                    while let Some(left) = until.checked_duration_since(Instant::now()).filter(|l| !l.is_zero()) {
                        self.signalled(line, target)?;
                        std::thread::sleep(left.min(TICK));
                    }
                    Ok(())
                }
                Action::Await(name) => {
                    (self.log)(&format!("  await {name}"));
                    loop {
                        self.signalled(line, target)?;
                        match target.part_done(name) {
                            Some(Some(true)) => break Ok(()),
                            Some(Some(false)) => break Err(format!("await {name}: display {name}'s part failed")),
                            None => break Err(format!("await {name}: the phase has no part of display {name}")),
                            Some(None) if target.exited().is_some() => break Err(format!("await {name}: the run ended before display {name}'s part did")),
                            Some(None) if Instant::now() >= self.deadline => break Err(format!("await {name}: display {name}'s part was not done within the phase's budget")),
                            Some(None) => std::thread::sleep(TICK),
                        }
                    }
                }
                Action::Fail(why) => return Err(self.fail(FailKind::Told, line, why.clone(), target)),
                Action::Expect(e) => {
                    let found = match self.expect(e, &snap.rows, &*target) {
                        Ok(finding) => {
                            (self.log)(&format!("  expect: {finding}"));
                            Found::Met { line, finding }
                        }
                        Err(e) => {
                            (self.log)(&format!("  expect FAILED: {e}"));
                            Found::Unmet(self.fail(FailKind::Expect, line, e, target))
                        }
                    };
                    self.expectations.push(Expectation { step: (k < self.records.len()).then_some(k), found });
                    Ok(())
                }
                Action::Field(..) | Action::Fill(..) | Action::At(..) => unreachable!("staged above"),
            };
            // an action cut short by a stop signal is the signal's
            self.signalled(line, target)?;
            done.map_err(|e| self.fail(FailKind::Action, line, e, target))?;
        }
        if typed.is_empty() {
            Ok(())
        } else {
            Err(self.fail(FailKind::Action, line, "fields were typed and no key sent them", target))
        }
    }

    /// Whether `e` holds on the screen `rows`; what it found either way, in words.
    fn expect(&self, e: &Expect, rows: &[String], target: &dyn Target) -> Result<String, String> {
        match e {
            Expect::Time { row, within } => {
                let rows: &[String] = match row {
                    Some(r) => std::slice::from_ref(rows.get(*r as usize - 1).ok_or_else(|| format!("time row {r}: the screen has {} rows", rows.len()))?),
                    None => rows,
                };
                clock_check(rows, Civil::local(solstice_system::sys::now().floor() as i64), *within)
            }
            Expect::Screen(m) => {
                if m.on_screen(rows) {
                    Ok(format!("screen: {m} holds"))
                } else {
                    Err(format!("screen: {m} does not hold"))
                }
            }
            Expect::File(path, m) => {
                let text = target.read_file(path)?;
                let lines: Vec<String> = text.lines().map(str::to_string).collect();
                if m.on_screen(&lines) {
                    Ok(format!("file {path}: {m} holds"))
                } else {
                    Err(format!("file {path}: {m} does not hold ({} lines)", lines.len()))
                }
            }
            Expect::Same(a, b) => {
                let (x, y) = (target.read_file(a)?, target.read_file(b)?);
                if x == y {
                    Ok(format!("files {a} and {b}: the same {} bytes", x.len()))
                } else {
                    let at = x.bytes().zip(y.bytes()).position(|(p, q)| p != q).unwrap_or(x.len().min(y.len()));
                    let line = x[..at.min(x.len())].matches('\n').count() + 1;
                    Err(format!("files {a} ({} bytes) and {b} ({} bytes) differ from byte {at}, line {line}", x.len(), y.len()))
                }
            }
        }
    }

    /// Wait for a read to be armed again (a second key in one list of actions).
    fn await_read(&mut self, line: usize, target: &mut dyn Target) -> Result<(), Failure> {
        loop {
            self.signalled(line, target)?;
            let snap = target.snapshot();
            self.news(target);
            if snap.armed && !self.send_again(&snap, line, target)? {
                return Ok(());
            }
            if target.exited().is_some() || snap.closed.is_some() || Instant::now() >= self.deadline {
                return Err(self.fail(FailKind::Action, line, "a key waited for a read the system never armed", target));
            }
            target.wait(snap.frame, TICK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack;
    use std::cell::{Cell, RefCell};

    /// A machine that is a script: each key moves it to the next screen; `None` screens are
    /// unarmed; at the end it exits as told.
    struct Script {
        screens: Vec<(&'static str, bool)>,
        at: Cell<usize>,
        frame: Cell<u64>,
        sent: RefCell<Vec<String>>,
        /// The panel's words, as given.
        panel_words: RefCell<Vec<String>>,
        events: Vec<Event>,
        exit_after: Option<(usize, Exit)>,
        interrupted: bool,
        /// Looks after the interrupt before the run ends; the console closes at once.
        exit_delay: Cell<u32>,
        /// When the program is sent a stop signal (Ctrl-C).
        signal_at: Option<Instant>,
        /// The machine's files, by path.
        files: Vec<(&'static str, &'static str)>,
        /// The STOP record's text the run writes as it ends.
        stop: Option<&'static str>,
    }

    impl Script {
        fn with_exit(mut self, after: usize, exit: Exit) -> Script {
            self.exit_after = Some((after, exit));
            self
        }

        fn new(screens: Vec<(&'static str, bool)>) -> Script {
            Script { screens, at: Cell::new(0), frame: Cell::new(1), sent: RefCell::new(Vec::new()), panel_words: RefCell::new(Vec::new()), events: Vec::new(), exit_after: None, interrupted: false, exit_delay: Cell::new(0), signal_at: None, files: Vec::new(), stop: None }
        }
    }

    impl Target for Script {
        fn read_file(&self, path: &str) -> Result<String, String> {
            self.files.iter().find(|(p, _)| *p == path).map(|(_, t)| t.to_string()).ok_or_else(|| format!("{path}: No such file or directory"))
        }
        fn snapshot(&self) -> Snapshot {
            let (text, armed) = self.screens.get(self.at.get()).copied().unwrap_or(("", false));
            Snapshot {
                rows: text.split('|').map(str::to_string).collect(),
                armed,
                frame: self.frame.get(),
                fields: vec![InputField { row: 2, col: 5, len: 10, hidden: false }],
                cursor: (1, 1),
                closed: self.interrupted.then(|| "the console link closed the connection".to_string()),
            }
        }
        /// An unarmed screen gives way to the next by itself.
        fn wait(&self, _frame: u64, timeout: Duration) {
            std::thread::sleep(timeout.min(Duration::from_millis(5)));
            if self.interrupted {
                self.exit_delay.set(self.exit_delay.get().saturating_sub(1));
            }
            let armed = self.screens.get(self.at.get()).map_or(true, |s| s.1);
            if !armed && self.at.get() + 1 < self.screens.len() {
                self.at.set(self.at.get() + 1);
                self.frame.set(self.frame.get() + 1);
            }
        }
        fn press(&mut self, key: Key, typed: &[(InputField, String)]) -> Result<(), String> {
            let t: Vec<String> = typed.iter().map(|(_, s)| s.clone()).collect();
            self.sent.borrow_mut().push(format!("{} {}", key.name(), t.join(",")).trim().to_string());
            self.at.set(self.at.get() + 1);
            self.frame.set(self.frame.get() + 1);
            Ok(())
        }
        fn events(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.events)
        }
        fn exited(&mut self) -> Option<Exit> {
            match self.exit_after {
                Some((n, e)) if self.at.get() >= n => Some(e),
                _ if self.interrupted && self.exit_delay.get() == 0 => Some(Exit::Class(Class::Operator)),
                _ => None,
            }
        }
        fn stop_text(&mut self) -> Option<String> {
            self.exited().and(self.stop).map(str::to_string)
        }
        fn interrupt(&mut self) -> Result<(), String> {
            self.interrupted = true;
            Ok(())
        }
        fn media_load(&mut self, name: &str) -> Result<(), String> {
            self.sent.borrow_mut().push(format!("media {name}"));
            Ok(())
        }
        fn media_eject(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn media_diskette(&mut self, place: &str, name: Option<&str>) -> Result<(), String> {
            self.sent.borrow_mut().push(format!("diskette {place} {}", name.unwrap_or("out")));
            Ok(())
        }
        fn panel(&mut self, words: &[String]) -> Result<(), String> {
            self.panel_words.borrow_mut().push(words.join(" "));
            Ok(())
        }
        fn interrupted(&self) -> Option<StopSignal> {
            self.signal_at.filter(|at| Instant::now() >= *at).map(|_| StopSignal::Int)
        }
    }

    fn phase(body: &str) -> pack::Pack {
        pack::parse(&format!("release T\nmedia d = \"x\"\nlet PW = \"secret\"\ngrace 1s\nphase 1\n boot D M d\n budget 20s\n{body}")).unwrap()
    }

    #[test]
    fn goals_and_rules_answer_the_screens_in_order() {
        let p = phase("on \"Messages\" key enter\nstep \"Language\"\n key enter\nstep \"Menu\"\n field 1 $PW; key f10\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("Language|", true), ("Display Messages|", true), ("progress|", false), ("Main Menu|", true), ("after|", false)]);
        let out = run_phase(&p.phases[0], &p.resolve(|_| None).unwrap(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(out.passed(), "{:?}", out.failure);
        assert_eq!(*t.sent.borrow(), ["ENTER", "ENTER", "F10 secret"]);
        assert_eq!(out.steps[1].rules, vec![(8, "\"Messages\"".to_string(), 1)]);
        assert!(out.steps.iter().all(|s| s.reached.is_some()));
        assert_eq!(out.exit, Some(Exit::Class(Class::Operator)));
    }

    /// Screens in the order they come: the text, and whether it takes input.
    type Screens = Vec<(&'static str, bool)>;

    /// A machine whose console refuses keys: `script` is, for each key in turn, the screens it
    /// brings (text, armed) and the events with them.
    struct Refusing {
        script: VecDeque<(Screens, Vec<Event>)>,
        shown: VecDeque<(&'static str, bool)>,
        frame: u64,
        events: Vec<Event>,
        sent: Vec<String>,
        ended: bool,
    }

    impl Refusing {
        fn new(first: &'static str, script: Vec<(Screens, &[&str])>) -> Refusing {
            let event = |t: &&str| Event { step: 0, kind: "CONSOLE".to_string(), text: t.to_string() };
            Refusing { script: script.into_iter().map(|(s, e)| (s, e.iter().map(event).collect())).collect(), shown: VecDeque::from([(first, true)]), frame: 1, events: Vec::new(), sent: Vec::new(), ended: false }
        }
    }

    impl Target for Refusing {
        fn snapshot(&self) -> Snapshot {
            let (text, armed) = self.shown[0];
            Snapshot { rows: text.split('|').map(str::to_string).collect(), armed, frame: self.frame, fields: vec![InputField { row: 2, col: 5, len: 10, hidden: false }], cursor: (1, 1), closed: None }
        }
        fn wait(&self, _frame: u64, _timeout: Duration) {}
        fn press(&mut self, key: Key, typed: &[(InputField, String)]) -> Result<(), String> {
            self.sent.push(format!("{}{}", key.name(), typed.iter().map(|(_, t)| format!(" {t}")).collect::<String>()));
            if let Some((screens, events)) = self.script.pop_front() {
                self.shown = screens.into();
                self.events.extend(events);
                self.frame += 1;
            }
            Ok(())
        }
        fn events(&mut self) -> Vec<Event> {
            // the screens after the first come one a look
            if self.shown.len() > 1 {
                self.shown.pop_front();
                self.frame += 1;
            }
            std::mem::take(&mut self.events)
        }
        fn exited(&mut self) -> Option<Exit> {
            self.ended.then_some(Exit::Class(Class::Operator))
        }
        fn interrupt(&mut self) -> Result<(), String> {
            self.ended = true;
            Ok(())
        }
        fn media_load(&mut self, _name: &str) -> Result<(), String> {
            Ok(())
        }
        fn media_eject(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn media_diskette(&mut self, _place: &str, _name: Option<&str>) -> Result<(), String> {
            Ok(())
        }
        fn panel(&mut self, _words: &[String]) -> Result<(), String> {
            Ok(())
        }
    }

    const REFUSED: &str = "Key not taken: AID F1, 1 field(s): the console's keyboard is locked";
    const ENTRY: &str = "ENTRY|:: |";
    const DONE: &str = "ENTRY|:: CMD|";

    fn refusing(t: &mut Refusing, body: &str) -> Outcome {
        let p = phase(body);
        run_phase(&p.phases[0], &BTreeMap::new(), Duration::from_millis(100), Instant::now(), t, &mut |_| {})
    }

    /// A break message takes the screen down as the command is sent: the rule answers the
    /// message, and the command is typed again when its screen is back.
    #[test]
    fn a_key_the_console_did_not_take_is_sent_again_when_its_screen_is_back() {
        let pack = "  on \"MESSAGE\" key enter\n  step \"ENTRY\"\n    field 1 \"CMD\"; key enter\n  step \"ENTRY\" and \"CMD\"\n  end stop OPERATOR";
        let mut t = Refusing::new(ENTRY, vec![(vec![(ENTRY, false), ("MESSAGE||", true)], &[REFUSED]), (vec![(ENTRY, true)], &[]), (vec![(DONE, true)], &[])]);
        let o = refusing(&mut t, pack);
        assert!(o.passed(), "{:?}", o.failure);
        assert_eq!(t.sent, ["ENTER CMD", "ENTER", "ENTER CMD"]);
        // the message was answered before the refusal was told: the command's, not the Enter's
        let mut t = Refusing::new(ENTRY, vec![(vec![("MESSAGE||", true)], &[]), (vec![("MESSAGE||", false), (ENTRY, true)], &[REFUSED]), (vec![(DONE, true)], &[])]);
        let o = refusing(&mut t, pack);
        assert!(o.passed(), "{:?}", o.failure);
        assert_eq!(t.sent, ["ENTER CMD", "ENTER", "ENTER CMD"]);
    }

    /// A goal the unchanged screen meets is not reached by the screen of a key not taken.
    #[test]
    fn a_screen_shown_again_for_a_key_not_taken_is_no_goal() {
        let mut t = Refusing::new(ENTRY, vec![(vec![(ENTRY, true)], &[REFUSED]), (vec![(DONE, true)], &[])]);
        let o = refusing(&mut t, "  step \"ENTRY\"\n    field 1 \"CMD\"; key enter\n  step \"ENTRY\"\n  end stop OPERATOR");
        assert!(o.passed(), "{:?}", o.failure);
        assert_eq!(t.sent, ["ENTER CMD", "ENTER CMD"]);
    }

    /// Two keys in one list of actions: the second waits for the first to be taken.
    #[test]
    fn a_second_key_waits_for_the_first_to_be_sent_again() {
        let mut t = Refusing::new(ENTRY, vec![(vec![(ENTRY, false), (ENTRY, true)], &[REFUSED]), (vec![(DONE, false), (DONE, true)], &[]), (vec![("NEXT||", true)], &[])]);
        let o = refusing(&mut t, "  step \"ENTRY\"\n    field 1 \"CMD\"; key enter; key f3\n  step \"NEXT\"\n  end stop OPERATOR");
        assert!(o.passed(), "{:?}", o.failure);
        assert_eq!(t.sent, ["ENTER CMD", "ENTER CMD", "F3"]);
    }

    /// The run went on without the key: a later screen like the one it was typed on does not
    /// bring it back.
    #[test]
    fn a_key_not_taken_is_forgotten_when_the_next_goal_is_reached() {
        let mut t = Refusing::new(ENTRY, vec![(vec![("NEXT||", true)], &[REFUSED]), (vec![(ENTRY, true)], &[])]);
        let o = refusing(&mut t, "  step \"ENTRY\"\n    field 1 \"CMD\"; key enter\n  step \"NEXT\"\n    key f3\n  step \"ENTRY\"\n  end stop OPERATOR");
        assert!(o.passed(), "{:?}", o.failure);
        assert_eq!(t.sent, ["ENTER CMD", "F3"]);
    }

    /// With no word of a key not taken, a screen that lost the command is still a failure.
    #[test]
    fn a_command_lost_without_a_word_is_not_typed_again() {
        let mut t = Refusing::new(ENTRY, vec![(vec![(ENTRY, true)], &[])]);
        let o = refusing(&mut t, "  step \"ENTRY\"\n    field 1 \"CMD\"; key enter\n  step \"CMD\" 1s\n  end stop OPERATOR");
        assert!(!o.passed());
        assert_eq!(t.sent, ["ENTER CMD"]);
    }

    #[test]
    fn a_phase_that_goes_on_leaves_the_run_going_and_fails_if_it_ended() {
        let p = pack::parse("release T\nphase 1\n boot D M\n budget 20s\n step \"A\"\n key enter\n end continue\nphase 2\n boot continue\n step \"B\"\n end exit GUEST\n").unwrap();
        let mut t = Script::new(vec![("A|", true), ("B|", true)]);
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(out.passed(), "{:?}", out.failure);
        assert!(!t.interrupted && out.exit.is_none(), "the run is left going");
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut Script::new(vec![("A|", true)]).with_exit(1, Exit::Class(Class::Guest)), &mut |_| {});
        assert_eq!(out.failure.map(|f| f.kind), Some(FailKind::Stopped));
    }

    #[test]
    fn the_console_closing_while_an_interrupted_run_ends_is_no_failure() {
        let p = phase("step \"A\"\n key enter\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("A", true), ("after", false)]);
        t.exit_delay.set(20);
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(out.passed(), "{:?}", out.failure);
        assert_eq!(out.exit, Some(Exit::Class(Class::Operator)));
    }

    #[test]
    fn an_unknown_screen_that_wants_input_fails_after_the_grace() {
        let p = phase("step \"Language\"\n key enter\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("Something else|entirely", true)]);
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        let f = out.failure.unwrap();
        assert_eq!(f.kind, FailKind::Unexpected);
        assert_eq!(f.screen, ["Something else", "entirely"]);
        assert!(t.sent.borrow().is_empty());
    }

    #[test]
    fn a_run_that_ends_otherwise_than_the_pack_says_fails() {
        let p = phase("step \"A\"\n key enter\nend exit GUEST\n");
        let mut t = Script::new(vec![("A", true), ("going", false)]);
        t.exit_after = Some((1, Exit::Class(Class::Emulator)));
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        let f = out.failure.unwrap();
        assert_eq!(f.kind, FailKind::Stopped);
        assert!(f.message.contains("EMULATOR"), "{f}");
    }

    /// The phase `end` ends, its run ending GUEST with `stop` as its STOP record's text.
    fn ended_guest(end: &str, stop: Option<&'static str>) -> Outcome {
        let p = phase(&format!("step \"A\"\n key enter\n{end}\n"));
        let mut t = Script::new(vec![("A", true), ("going", false)]).with_exit(1, Exit::Class(Class::Guest));
        t.stop = stop;
        run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {})
    }

    const POWER_OFF: &str = "GUEST POWERED OFF THE MACHINE (the service processor's power-off message 0x4d) -- power removed";
    const MACHINE_CHECK: &str = "MACHINE CHECK: HWA pin count underflow of frame 000100 (VA 0000000001000100): 0 (at 000000001000, task 000100)";
    const PROGRAM_CHECK: &str = "PROGRAM CHECK (illegal instruction, word 00000000; SRR1 bit 44)";
    const TERMINATED: &str = "GUEST TERMINATED THE MACHINE: TI (0D e4) with RD = 0001 at 000000001000 in task 000100 (the check stop)";
    const HALTED: &str = "GUEST HALTED THE MACHINE (00000001, the halt request) at EA 0x40";

    #[test]
    fn end_exit_guest_is_the_system_powering_the_machine_off() {
        let out = ended_guest("end exit GUEST", Some(POWER_OFF));
        assert!(out.passed(), "{:?}", out.failure);
        assert_eq!((out.exit, out.stop.as_deref()), (Some(Exit::Class(Class::Guest)), Some(POWER_OFF)));
        // every other guest stop fails the phase, the stop's text in the failure
        for stop in [MACHINE_CHECK, PROGRAM_CHECK, TERMINATED, HALTED, "GUEST INTERRUPT machine_check (no delivery vector for it)"] {
            let out = ended_guest("end exit GUEST", Some(stop));
            let f = out.failure.unwrap_or_else(|| panic!("{stop} passed"));
            assert_eq!(f.kind, FailKind::Stopped);
            assert_eq!(f.message, format!("the run ended GUEST (exit 4): {stop}; the pack says the system powers the machine off"));
            assert_eq!(out.stop.as_deref(), Some(stop), "the outcome keeps the stop for the report");
        }
        // a run that wrote no STOP record cannot show a power-off
        let f = ended_guest("end exit GUEST", None).failure.unwrap();
        assert!(f.message.contains("no STOP record"), "{f}");
    }

    #[test]
    fn end_exit_with_a_text_names_the_stop_it_expects() {
        assert!(ended_guest("end exit GUEST \"GUEST TERMINATED\"", Some(TERMINATED)).passed());
        assert!(ended_guest("end exit GUEST \"TI (0D e4) with RD = 0001\"", Some(TERMINATED)).passed());
        assert!(ended_guest("end exit GUEST \"HALTED\"", Some(HALTED)).passed());
        assert!(ended_guest("end exit GUEST \"MACHINE CHECK\"", Some(MACHINE_CHECK)).passed());
        // the text must be in the stop's: a power-off is not a termination, nor a check stop
        // with another code
        for (end, stop) in [("end exit GUEST \"GUEST TERMINATED\"", POWER_OFF), ("end exit GUEST \"RD = 0821\"", TERMINATED), ("end exit GUEST \"GUEST TERMINATED\"", MACHINE_CHECK)] {
            let f = ended_guest(end, Some(stop)).failure.unwrap_or_else(|| panic!("{end} passed on {stop}"));
            assert_eq!(f.kind, FailKind::Stopped);
            assert!(f.message.contains(stop), "{f}");
        }
        assert!(ended_guest("end exit GUEST \"GUEST TERMINATED\"", None).failure.unwrap().message.contains("no STOP record"));
        // another class first: the text does not stand for it
        let p = phase("step \"A\"\n key enter\nend exit GUEST \"CHECK\"\n");
        let mut t = Script::new(vec![("A", true), ("going", false)]).with_exit(1, Exit::Class(Class::Emulator));
        t.stop = Some("NOT MODELLED: a CHECK");
        let f = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {}).failure.unwrap();
        assert_eq!(f.message, "the run ended EMULATOR (exit 5): NOT MODELLED: a CHECK; the pack says GUEST (4)");
    }

    #[test]
    fn the_rule_is_the_class_then_the_text() {
        let guest = Exit::Class(Class::Guest);
        assert_eq!(exited_as(Class::Guest, None, guest, Some(POWER_OFF)), Ok(()));
        assert!(exited_as(Class::Guest, None, guest, Some(MACHINE_CHECK)).unwrap_err().contains(MACHINE_CHECK));
        // other classes keep their meaning without a text
        assert_eq!(exited_as(Class::Emulator, None, Exit::Class(Class::Emulator), Some("NOT MODELLED: x")), Ok(()));
        assert_eq!(exited_as(Class::Emulator, None, Exit::Class(Class::Emulator), None), Ok(()));
        assert!(exited_as(Class::Guest, None, Exit::Status(2), None).unwrap_err().contains("exit 2"));
        // `end stop CLASS` is the class alone
        assert_eq!(stopped_in(Class::Operator, Exit::Class(Class::Operator), Some("OPERATOR: SIGINT received -- stopped cleanly")), Ok(()));
    }

    #[test]
    fn a_run_that_ends_while_a_step_waits_names_its_stop() {
        let p = phase("step \"A\"\n key enter\nstep \"B\"\nend exit GUEST\n");
        let mut t = Script::new(vec![("A", true), ("going", false)]).with_exit(1, Exit::Class(Class::Guest));
        t.stop = Some(MACHINE_CHECK);
        let f = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {}).failure.unwrap();
        assert!(f.message.starts_with(&format!("the run ended, GUEST (exit 4): {MACHINE_CHECK}, while step 2")), "{f}");
    }

    #[test]
    fn the_now_values_are_the_hosts_clock_two_digits_each() {
        let at = Civil { year: 2026, month: 1, day: 2, hour: 8, minute: 0, second: 7 };
        let got: Vec<Option<String>> = ["NOW_MONTH", "NOW_DAY", "NOW_YEAR", "NOW_HOUR", "NOW_MINUTE", "NOW_SECOND", "NOW_DATE", "NOW_TIME", "NOW", "PW"].iter().map(|n| now_value(n, at)).collect();
        let want: Vec<Option<String>> = ["01", "02", "26", "08", "00", "07", "01/02/26", "08:00:07"].iter().map(|s| Some(s.to_string())).chain([None, None]).collect();
        assert!(crate::pack::NOW_VALUES.iter().all(|n| now_value(n, at).is_some()), "every NOW value the parser allows has a text");
        assert_eq!(got, want);
    }

    #[test]
    fn the_screens_clock_is_read_and_compared_with_the_hosts() {
        let host = Civil { year: 2026, month: 10, day: 8, hour: 9, minute: 54, second: 44 };
        let rows = |s: &str| s.split('|').map(str::to_string).collect::<Vec<_>>();
        let jobs = rows("                   Work with Active Jobs            S1012345|                                       10/08/26  09:54:40| CPU %:   .0   Elapsed time:  00:00:00   Active jobs:  40");
        let said = clock_check(&jobs, host, Duration::from_secs(10)).unwrap();
        assert!(said.contains("2026-10-08T09:54:40") && said.ends_with("-4 s apart"), "{said}");
        let e = clock_check(&jobs, host, Duration::from_secs(3)).unwrap_err();
        assert!(e.contains("more than the 3 s allowed"), "{e}");
        // a date a day off is a day off, not a time of day
        let e = clock_check(&rows("10/09/26  09:54:44"), host, Duration::from_secs(10)).unwrap_err();
        assert!(e.contains("86400 s apart"), "{e}");
        // no date: the time of day alone, across midnight
        let late = Civil { hour: 23, minute: 59, second: 58, ..host };
        let said = clock_check(&rows("Time . . . :   00:00:01"), late, Duration::from_secs(10)).unwrap();
        assert!(said.contains("time of day only") && said.ends_with("3 s apart"), "{said}");
        assert_eq!(clock_check(&rows("no clock here|12:3"), host, Duration::from_secs(10)).unwrap_err(), "time: no HH:MM:SS on the screen");
        assert_eq!(screen_clock(&jobs), Some((Some((10, 8, 26)), (9, 54, 40))));
    }

    #[test]
    fn an_expectation_that_does_not_hold_fails_the_phase_and_the_phase_goes_on() {
        let now = Civil::local(solstice_system::sys::now().floor() as i64);
        let clock: &'static str = Box::leak(format!("Jobs|{:02}/{:02}/{:02}  {:02}:{:02}:{:02}", now.month, now.day, now.year.rem_euclid(100), now.hour, now.minute, now.second).into_boxed_str());
        let p = phase("step \"Jobs\"\n expect time within 60s; key enter\nstep \"Clock\"\n expect time within 10s; key enter\nstep \"Done\"\n expect time within 10s; key f3\nend stop OPERATOR\n");
        let mut t = Script::new(vec![(clock, true), ("Clock|01/01/01  00:00:00", true), ("Done|no clock here", true), ("after", false)]);
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(out.completed() && !out.passed(), "{:?}", out.failure);
        assert_eq!(*t.sent.borrow(), ["ENTER", "ENTER", "F3"], "every step after the unmet expectations was done");
        assert_eq!(out.exit, Some(Exit::Class(Class::Operator)));
        let e = &out.expectations;
        assert_eq!(e.iter().map(|x| (x.step, x.line(), x.unmet().is_some())).collect::<Vec<_>>(), [(Some(0), 8, false), (Some(1), 10, true), (Some(2), 12, true)]);
        let first = out.headline().unwrap();
        assert_eq!((first.kind, first.line), (FailKind::Expect, 10));
        assert_eq!(first.screen, ["Clock", "01/01/01  00:00:00"], "the screen it looked at is kept");
        assert_eq!(e[2].finding(), "time: no HH:MM:SS on the screen");

        // the run's path failing after an unmet expectation ends the phase, and leads
        let p = phase("step \"Clock\"\n expect time within 10s; key enter\nstep \"Never\"\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("Clock|01/01/01  00:00:00", true), ("Something else", true)]);
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(!out.completed());
        assert_eq!(out.headline().map(|f| f.kind), Some(FailKind::Unexpected));
        assert_eq!(out.unmet().count(), 1);
    }

    #[test]
    fn an_expect_screen_reads_the_goal_screen_and_an_unmet_one_lets_the_phase_go_on() {
        let p = phase("step \"Report\"\n expect screen not \"B600FDC0\"; key f3\nstep \"Report\"\n expect screen title \"Report\" and \"B6005120\"; key f3\nstep \"Done\"\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("Report|B600FDC0  10/09/26  Temp", true), ("Report|B6005120  10/09/26  Info", true), ("Done", true)]);
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(out.completed() && !out.passed(), "{:?}", out.failure);
        assert_eq!(*t.sent.borrow(), ["F3", "F3"], "the step after the unmet expectation was done");
        let e = &out.expectations;
        assert_eq!(e.iter().map(|x| (x.step, x.unmet().is_some())).collect::<Vec<_>>(), [(Some(0), true), (Some(1), false)]);
        assert_eq!(e[0].finding(), "screen: not \"B600FDC0\" does not hold");
        assert_eq!(e[1].finding(), "screen: title \"Report\" and \"B6005120\" holds");
        let first = out.headline().unwrap();
        assert_eq!((first.kind, first.line), (FailKind::Expect, 8));
        assert_eq!(first.screen, ["Report", "B600FDC0  10/09/26  Temp"], "the screen it looked at is kept");
    }

    #[test]
    fn an_expect_file_reads_the_machines_file_and_a_missing_one_does_not_hold() {
        let p = phase("step \"Done\"\n expect file \"printers/30-31/000001.txt\" \"LIBRARY LIST\" and not \"QTEMP\"; expect file \"printers/30-31/000002.txt\" \"A\"; key enter\nstep \"Done\"\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("Done", true), ("Done", true)]);
        t.files = vec![("printers/30-31/000001.txt", " 5714SS1   DISPLAY LIBRARY LIST\n\n  QSYS\n")];
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(out.completed() && !out.passed(), "{:?}", out.failure);
        let e = &out.expectations;
        assert_eq!(e[0].finding(), "file printers/30-31/000001.txt: \"LIBRARY LIST\" and not \"QTEMP\" holds");
        assert!(e[1].unmet().is_some() && e[1].finding().contains("No such file"), "{}", e[1].finding());
    }

    #[test]
    fn a_stop_signal_ends_the_phase_as_interrupted_even_in_a_sleep() {
        let p = phase("step \"A\"\n key enter\nstep \"B\"\n sleep 30s; key enter\nstep \"C\"\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("A", true), ("B", true), ("C", true)]);
        t.signal_at = Some(Instant::now() + Duration::from_millis(300));
        let t0 = Instant::now();
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(t0.elapsed() < Duration::from_secs(5), "the sleep was cut short");
        let f = out.failure.unwrap();
        assert_eq!((f.kind, f.line), (FailKind::Interrupted, 10));
        assert!(f.message.contains("SIGINT"), "{f}");
        assert_eq!(*t.sent.borrow(), ["ENTER"], "nothing is typed after the signal");
        assert!(!t.interrupted, "the run is stopped by the program's end, not by the engine");
    }

    #[test]
    fn an_src_a_fail_line_names_ends_the_phase_and_an_src_goal_is_reached() {
        let p = phase("fail src \"B9*\"\nstep src \"C600*\"\nstep \"never\"\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("", false)]);
        t.events = vec![
            Event { step: 10, kind: "SRC LIC".into(), text: "C6004031  [front panel]".into() },
            Event { step: 20, kind: "SRC OS".into(), text: "B9003E30  [front panel]".into() },
        ];
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert_eq!(out.steps[0].reached.map(|r| r.step), Some(10), "the goal is the event it matched");
        let f = out.failure.unwrap();
        assert_eq!(f.kind, FailKind::Event);
        assert!(f.message.contains("B9003E30"), "{f}");
        assert_eq!(out.srcs, vec![(10, "C6004031".to_string()), (20, "B9003E30".to_string())]);
    }

    #[test]
    fn a_phase_ending_in_standby_waits_for_the_service_processor_to_say_so() {
        let p = pack::parse("release T\nphase 1\n boot plugin\n step ipl 1\n end standby\nphase 2\n boot continue\n start panel keylock N; panel power on\n budget 20s\n step ipl 2\n end standby\n").unwrap();
        let mut t = Script::new(vec![("", false)]);
        t.events = vec![
            Event { step: 0, kind: "RUN".into(), text: "IPL 2: type A, keylock normal -- the control panel's power on".into() },
            Event { step: 0, kind: "RUN".into(), text: "Standby: the processor has no power; the service processor, the control panel, the drives and the displays' listeners stay up.".into() },
        ];
        let out = run_phase(&p.phases[1], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(out.passed(), "{:?}", out.failure);
        assert_eq!(out.exit, None, "the run goes on, standing by");
        assert_eq!(t.panel_words.borrow().as_slice(), ["keylock N", "power on"]);
    }

    #[test]
    fn a_shown_goal_is_a_screen_that_takes_no_input() {
        let p = phase("step shown \">> 5\"\nstep \"Done\"\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("Status|>> 4 working", false), ("Status|>> 5 working", false), ("Done", true)]);
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(out.passed(), "{:?}", out.failure);
        assert!(out.steps[0].reached.is_some());
        assert_eq!(t.sent.borrow().len(), 0, "a watched screen is not answered");
    }

    #[test]
    fn a_refused_power_on_fails_the_phase() {
        let p = pack::parse("release T\nphase 1\n boot plugin\n start panel power on\n budget 20s\n step ipl 1\n end standby\n").unwrap();
        let mut t = Script::new(vec![("", false)]);
        t.events = vec![
            Event { step: 0, kind: "RUN".into(), text: "IPL 1: type D, keylock manual -- the control panel's power on.".into() },
            Event { step: 0, kind: "RUN".into(), text: "The power-on was refused: an IPL type D reads its licensed internal code from the optical drive or the tape unit, and both are empty".into() },
        ];
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        let f = out.failure.unwrap();
        assert_eq!(f.kind, FailKind::Event);
        assert!(f.message.starts_with("The power-on was refused"), "{f}");
    }

    #[test]
    fn an_ipl_goal_is_the_machine_beginning_that_ipl() {
        let p = phase("step ipl 2\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("", false)]);
        t.events = vec![
            Event { step: 2_200_000_000, kind: "RUN".into(), text: "The system asked the service processor for an IPL (directed programmed IPL): type A.".into() },
            Event { step: 0, kind: "RUN".into(), text: "IPL 2: type A, keylock manual -- the system's request to the service processor".into() },
        ];
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert!(out.passed(), "{:?}", out.failure);
        assert_eq!(out.steps[0].reached.map(|r| r.step), Some(0), "the IPL counts its instructions from zero");
    }

    #[test]
    fn a_rule_that_answers_too_often_is_a_loop() {
        let p = phase("step \"Done\"\n on \"Again\" key enter\nend stop OPERATOR\n");
        let screens: Vec<(&'static str, bool)> = (0..60).map(|i| (&*Box::leak(format!("Again {i}|").into_boxed_str()), true)).collect();
        let mut t = Script::new(screens);
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert_eq!(out.failure.map(|f| f.kind), Some(FailKind::Loop));
        assert_eq!(t.sent.borrow().len(), RULE_LIMIT as usize);
    }

    #[test]
    fn a_screen_a_wait_names_is_left_alone_and_the_same_screen_re_armed_is_not_answered_twice() {
        let p = phase("wait \"in Progress\"\nstep \"Menu\"\n key enter\nstep \"Done\"\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("IPL in Progress", true), ("Menu|", true), ("Menu|Please wait.", true), ("Done", true)]);
        // the first screen is armed and never changes by itself: only the wait keeps it known
        let frame0 = t.frame.get();
        let mut target = ProgressAfter { inner: &mut t, after: Duration::from_millis(1500), started: Instant::now() };
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut target, &mut |_| {});
        assert!(out.passed(), "{:?}", out.failure);
        assert!(t.frame.get() > frame0);
        assert_eq!(*t.sent.borrow(), ["ENTER"], "the re-armed Menu is not answered again: the next screen is Done");
    }

    /// A script whose first screen gives way after `after`, like a progress screen.
    struct ProgressAfter<'a> {
        inner: &'a mut Script,
        after: Duration,
        started: Instant,
    }

    impl Target for ProgressAfter<'_> {
        fn snapshot(&self) -> Snapshot {
            self.inner.snapshot()
        }
        fn wait(&self, frame: u64, timeout: Duration) {
            self.inner.wait(frame, timeout);
            let i = &self.inner;
            if i.at.get() == 0 && self.started.elapsed() >= self.after {
                i.at.set(1);
                i.frame.set(i.frame.get() + 1);
            }
            // the re-armed Menu: gives way to Done after a moment
            if i.at.get() == 2 {
                i.at.set(3);
                i.frame.set(i.frame.get() + 1);
            }
        }
        fn press(&mut self, key: Key, typed: &[(InputField, String)]) -> Result<(), String> {
            self.inner.press(key, typed)
        }
        fn events(&mut self) -> Vec<Event> {
            self.inner.events()
        }
        fn exited(&mut self) -> Option<Exit> {
            self.inner.exited()
        }
        fn interrupt(&mut self) -> Result<(), String> {
            self.inner.interrupt()
        }
        fn media_load(&mut self, name: &str) -> Result<(), String> {
            self.inner.media_load(name)
        }
        fn media_eject(&mut self) -> Result<(), String> {
            self.inner.media_eject()
        }
        fn media_diskette(&mut self, place: &str, name: Option<&str>) -> Result<(), String> {
            self.inner.media_diskette(place, name)
        }
        fn panel(&mut self, words: &[String]) -> Result<(), String> {
            self.inner.panel(words)
        }
    }

    #[test]
    fn typed_fields_with_no_key_are_a_mistake() {
        let p = phase("step \"A\"\n field 1 \"x\"\nend stop OPERATOR\n");
        let mut t = Script::new(vec![("A", true)]);
        let out = run_phase(&p.phases[0], &BTreeMap::new(), p.grace, Instant::now(), &mut t, &mut |_| {});
        assert_eq!(out.failure.map(|f| f.kind), Some(FailKind::Action));
    }
}
