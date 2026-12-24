//! A pack: a written procedure for a machine, from a blank disk through as many phases as it
//! names, in a small language a person reads and edits.
//!
//! One statement per line; `#` begins a comment outside quotes; `;` separates actions on one
//! line; indentation is for the reader.  Texts are double-quoted (`\"` and `\\` escape).
//!
//! ```text
//! release V4R4                          # what the pack installs, for the report
//! media   lic = "dir/disc.iso.bz2"      # a medium, relative to the media root (or a URL, or
//!                                       # an absolute path)
//! media   aipl = built from tape        # a medium the runner builds from another: the
//!                                       # System/38's installation diskette, from the CPF tape
//! media   blank = built blank-diskette 2d-1k   # a System/38 diskette never initialized, as an
//!                                       # ImageDisk file in that format (1, 2d-256, 2d-512, 2d-1k)
//! media   mulic = in machine "storage/model-unique-lic.tap"   # a file `solstice init` leaves in
//!                                       # the machine's directory (a B10's stand-in
//!                                       # model-unique tape); `media load` takes it, nothing else
//! drives  2                             # a System/38's 62PC drives, new (1-6); `drives 1
//!                                       # 9332` adds a new 9332 model 400 (its two actuators),
//!                                       # `drives N 9335` a new 9335 model B01, `drives N 9335 8`
//!                                       # eight of them (OU C0-CF), `drives N 9335 16` sixteen
//!                                       # (C0-CF and E0-EF: strings 3 and 4, a Model
//!                                       # 400, 600 or 700's); `drives N 3370` a new 3370
//!                                       # model 1 (OU C0 and C1), `drives N 3370 8` eight
//!                                       # (strings 1 and 2, C0-CF); `3370-2` a model 2
//! machine --serial 10-12345             # flags for `solstice init`; the console is the
//!                                       # --station 0.0=TYPE-MODEL:PORT they declare; `$NAME`
//!                                       # is a medium's location (`--factory-from $lic`)
//! clock   instructions 2026-01-01 17M   # or: clock wall; the rate (instructions a guest
//!                                       # second, an M = million; absent: the chassis default,
//!                                       # 1 µs an instruction on the IMPI processor)
//! let     PW = "secret"                 # a value; or:  let PW = env QA_PASSWORD
//! grace   10s                           # how long an unknown screen may wait for input
//! chassis log keep_state_at_stop = true # a key of the machine's declaration, set after init
//!                                       # and on a kept disk a phase starts from
//! display d2 2.1.0                      # another twinax display an operator types at: its
//!                                       # name, its C.P.A on an own-code controller's cable
//! on      "text" key enter              # a rule for every phase (after the phase's own)
//! wait    "text"                        # a screen every phase leaves alone
//!
//! phase 1 "title"
//!   from   NAME                         # start from the disk a `keep NAME` saved
//!   boot   D M lic                      # IPL type, keylock M|N, the disc in the drive; or
//!                                       # `boot continue`: carry on in the last phase's run;
//!                                       # a System/38 names its rotary switches, no keylock:
//!                                       # boot 20M, boot 52 tape
//!   diskette M1.1 slv1a                 # a System/38's diskette drive before the boot: the medium
//!                                       # in magazine 1's slot 1 (a place: M1, M2, M1.1-M2.10,
//!                                       # S1-S3; a magazine takes a directory of .imd files
//!                                       # on this host, or one file for its slot 1);
//!                                       # `diskette M1.1 out`, `diskette all out`
//!   budget 1h                           # the whole phase
//!   stall  15m                          # no frame and no event for this long: a hang
//!   fail   src "A6*"                    # an SRC event that ends the phase failed
//!   on     "text" key enter             # a rule for the whole phase
//!   wait   "text"                       # a screen that arms a read and needs no answer
//!   step   "text" 10m                   # wait for this screen, armed, then:
//!     field 1 "2"; key enter            #   the step's actions
//!     expect time within 10s            #   a check: failing it fails the phase, which goes on
//!     on "other text" key f12           #   a rule while this step waits
//!     wait "progress"                   #   a screen left alone while this step waits
//!     every 10s key sysreq              #   done again and again while this step waits
//!   with   d2                           # the lines after it are display d2's part: its own
//!     on/wait/step ...                  #   rules, waits and steps, done at its terminal beside
//!                                       #   the console's; `with console` goes back
//!   end    stop OPERATOR                # interrupt the run; it must stop in this class; or
//!                                       # `end exit GUEST`: the system powers the machine off
//!   keep   NAME                         # save the disk for a later phase
//! ```
//!
//! `end continue` ends a phase with the run still going, and the next phase is `boot continue`:
//! the machine is never stopped between them -- the system's own re-IPL after an install, say,
//! carries on into the next phase -- and so no disk is kept between them.
//!
//! A phase's own `on`, `wait` and `fail` lines come before its first `step`; after a step they
//! are the step's.  An armed screen that is no step's goal, no rule's and no `wait`'s, and
//! stands unchanged for the grace, fails the phase.  `end exit CLASS` waits for
//! the run to end by itself, in that class, and the run's STOP record says how: `end exit GUEST`
//! is the system powering the machine off, and only that -- a machine check, a program check, a
//! termination or a halt fails the phase, the stop's text in the failure.  `end exit CLASS
//! "TEXT"` is a stop in that class whose text holds the text: `end exit GUEST "GUEST
//! TERMINATED"`, a System/38's check stop.
//!
//! Two kinds of failure.  The run's path -- a step's goal, the end, a `fail`, the budgets, an
//! unknown screen, an action that cannot be done -- ends the phase when it fails, and the phases
//! after it are not run: the machine is not where the pack says.  An `expect` is a check on the
//! way: one that does not hold fails the phase and the run, and the run goes on.
//!
//! Matchers: `"text"` anywhere on the screen, `title "text"` in its first three rows, `row N
//! "text"`, `src "PATTERN"` an SRC event (`*` and `?` match any characters), `ipl N` the
//! machine beginning the run's Nth IPL (the system's own re-IPL is IPL 2), `not MATCHER`, and
//! `MATCHER and MATCHER`.
//!
//! Actions: `field N VALUE` (the Nth input field), `fill "label" VALUE` (the field after the
//! label), `at ROW COL VALUE`, `key NAME` (enter, f1-f24, help, clear, print, pageup,
//! pagedown, rollup, rolldown, pa1-pa3, sysreq, attn), `media load NAME`, `media eject`,
//! `media diskette PLACE NAME|out` (a System/38's magazine, magazine slot or I/O slot changed
//! while it runs or stands by, the places as `diskette`'s; a magazine named by one image holds it
//! alone, in its slot 1),
//! `panel WORDS` (`solstice panel`'s), `stop`, `sleep DURATION`, `fail "why"`, `expect time
//! [row N] within DURATION`, `expect screen MATCHER`, `expect file "PATH" MATCHER`, `expect same
//! "PATH" "PATH"` (two of the machine's files hold the same bytes).
//!
//! The console is display 2.0.0's plain terminal when a twinax controller that runs its own code
//! is in card position 2, else the TN5250 listener of `[station."0.0"]`.  A display's part
//! (`with NAME`) runs at that display's terminal beside the console's part, from the phase's
//! boot to its last step: the machine's events and the run's end are the console's to answer,
//! and what goes wrong in a display's part is a check of the phase that did not hold.  At a
//! twinax display the input fields are its underscored runs, as a person sees them.  A VALUE is a text or `$NAME`.  Typed fields go with the next key.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use solstice_system::media::Location;
use solstice_system::stops::Class;

use crate::operator::Key;

/// A pack that does not parse, or names what it does not declare: the line and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for PackError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pack {
    pub release: String,
    /// The twinax displays besides the console a phase types at (`display NAME C.P.A`): each
    /// name, and the display's C.P.A on an own-code controller's cable.
    pub displays: Vec<(String, String)>,
    pub media: Vec<Medium>,
    pub init: Vec<String>,
    /// A System/38's 62PC drives, made new after `init` (`drives N`).
    pub drives: Option<u8>,
    /// A new 9332 model 400, 9335 model B01, 3370 model 1 or 3370 model 2 with them (`drives N
    /// 9332`, `drives N 9335`, `drives N 3370`, `drives N 3370-2`): its machine type.
    pub dfc: Option<&'static str>,
    /// How many of its units (`drives N 9335 UNITS`, 1-16, by default 1; a 3370's 1-8): each two
    /// actuators, the first at OU C0 and C1, the next at C2 and C3, on through string 2 (C8-CF)
    /// and then strings 3 and 4 (E0-EF), which take no 3370.
    pub dfc_units: u8,
    /// Keys of the declaration set after `init`, and on a kept disk a phase starts from: (table,
    /// key, TOML value).
    pub chassis: Vec<(String, String, String)>,
    pub clock: Clock,
    pub values: Vec<(String, Value)>,
    pub grace: Duration,
    pub phases: Vec<Phase>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Medium {
    pub name: String,
    /// Where it is; a built medium's, empty until the runner has built it.
    pub location: String,
    /// How the runner builds it before the run, when it does (`built ...`), or that the machine
    /// holds it (`in machine ...`): either way its location is not the pack's to give.
    pub built: Option<Built>,
}

impl Medium {
    /// The medium this one is built from (`built from MEDIUM`), when it is.
    pub fn built_from(&self) -> Option<&str> {
        match &self.built {
            Some(Built::From(m)) => Some(m),
            _ => None,
        }
    }

    /// The file's path in the machine's directory (`in machine "PATH"`), when the medium is one
    /// the machine's `init` leaves there.
    pub fn in_machine(&self) -> Option<&str> {
        match &self.built {
            Some(Built::InMachine(p)) => Some(p),
            _ => None,
        }
    }
}

/// A medium the runner builds before the run, or one the machine holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Built {
    /// `built from MEDIUM`: the System/38's installation diskette, which the runner builds
    /// from that medium (the CPF distribution tape).
    From(String),
    /// `built text-tape aws|tap`: a standard-labeled reel of text records
    /// (`solstice_media::text_tape`), in that container.
    TextTape(String),
    /// `built blank aws|tap`: an empty cartridge, which the guest's own writes fill in the
    /// container its name gives.
    Blank(String),
    /// `built blank-diskette FORMAT`: a System/38 diskette never initialized, every sector zeros,
    /// as an ImageDisk file in that format (`solstice_media::s38_diskette::blank`); each run its
    /// own, as a blank cartridge's.
    BlankDiskette(solstice_formats::imd::Format),
    /// `in machine "PATH"`: not built by the runner: a file `solstice init` leaves in the
    /// machine's directory, at that path under it (a B10's stand-in model-unique LIC tape,
    /// `storage/model-unique-lic.tap`).  It is in each run's own machine, so `media load` takes
    /// it and nothing else does.
    InMachine(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Clock {
    Wall,
    /// The guest's clock counts instructions, its time of day starting at `tod_start`, `rate`
    /// of them a guest second (`[clock] rate`; `None`: the key is left undeclared).
    Instructions { tod_start: String, rate: Option<u64> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Text(String),
    Env(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Phase {
    pub number: u32,
    pub title: String,
    pub line: usize,
    pub from: Option<String>,
    pub start: Start,
    /// Done when the phase begins, before its first step: the panel's keys and the drives
    /// (`start ACTIONS`).
    pub start_actions: Vec<Action>,
    /// A System/38's diskette magazine, set before the boot (`diskette` lines, in order).
    pub diskettes: Vec<Slot>,
    pub budget: Duration,
    pub stall: Duration,
    pub fails: Vec<Matcher>,
    pub rules: Vec<Rule>,
    pub waits: Vec<Matcher>,
    pub steps: Vec<Step>,
    /// What the operators at the other displays do while the console's steps are done
    /// (`with NAME`), each beside the others.
    pub besides: Vec<Beside>,
    pub end: End,
    pub keep: Option<String>,
}

/// A display's part of a phase: its own rules, waits and steps, done at that display while the
/// console does the phase's.  It ends with its last step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Beside {
    /// The display's name, as a `display` line declares it.
    pub name: String,
    pub line: usize,
    pub rules: Vec<Rule>,
    pub waits: Vec<Matcher>,
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ipl {
    A,
    B,
    C,
    D,
    /// A System/38's rotary switches as `boot --ipl` spells them: two hex digits, left then
    /// right, and `M` when the maintenance mode switch is on (`20M`, `52`, `50`).
    Rotary(String),
}

impl Ipl {
    /// The word `boot --ipl` takes.
    pub fn letter(&self) -> &str {
        match self {
            Ipl::A => "A",
            Ipl::B => "B",
            Ipl::C => "C",
            Ipl::D => "D",
            Ipl::Rotary(r) => r,
        }
    }

    /// `A`-`D`, or a System/38's rotary switches `LR` or `LRM`.
    pub fn parse(w: &str) -> Option<Ipl> {
        let up = w.to_ascii_uppercase();
        match up.as_str() {
            "A" => Some(Ipl::A),
            "B" => Some(Ipl::B),
            "C" => Some(Ipl::C),
            "D" => Some(Ipl::D),
            _ => {
                let digits = up.strip_suffix('M').unwrap_or(&up);
                (digits.len() == 2 && digits.bytes().all(|b| b.is_ascii_hexdigit())).then_some(Ipl::Rotary(up.clone()))
            }
        }
    }
}

/// One `diskette` line: what goes into, or out of, a System/38's magazine before the boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Slot {
    /// The medium, copied into this place: a magazine (its directory of diskettes, or one
    /// diskette for its slot 1), a magazine's slot or an I/O slot (one diskette).
    Load(Location, String),
    /// This place emptied.
    Eject(Location),
    /// Every position emptied.
    EjectAll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keylock {
    Manual,
    Normal,
}

impl Keylock {
    pub fn letter(self) -> &'static str {
        match self {
            Keylock::Manual => "M",
            Keylock::Normal => "N",
        }
    }
}

/// How a phase begins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// A boot of its own.
    Boot(Boot),
    /// Power applied and no IPL (`solstice plugin`): the machine stands by for the phase's
    /// `start` actions at the panel; `disc` is in the drive.
    Plugin { disc: Option<String>, line: usize },
    /// The run the phase before it left going (`boot continue`, at pack line `line`).
    Continue { line: usize },
}

impl Start {
    pub fn line(&self) -> usize {
        match self {
            Start::Boot(b) => b.line,
            Start::Plugin { line, .. } | Start::Continue { line } => *line,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Boot {
    pub ipl: Ipl,
    /// The keylock (`None`: a System/38's boot, whose panel has none).
    pub keylock: Option<Keylock>,
    /// The medium in the optical drive, by its name in the pack.
    pub disc: Option<String>,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub goal: Matcher,
    pub budget: Option<Duration>,
    pub rules: Vec<Rule>,
    pub waits: Vec<Matcher>,
    pub actions: Vec<Action>,
    /// Done again and again while the goal is waited for, this long apart (`every DURATION
    /// ACTIONS`): keys, sleeps, the panel and the drives.
    pub every: Option<(Duration, Vec<Action>)>,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub when: Matcher,
    pub actions: Vec<Action>,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Matcher {
    Text(String),
    Title(String),
    Row(u8, String),
    Src(String),
    Ipl(u32),
    Not(Box<Matcher>),
    All(Vec<Matcher>),
    /// The screen as shown, whether or not it takes input: a progress screen a step watches.
    Shown(Box<Matcher>),
}

impl Matcher {
    /// Whether this matches the screen as shown, armed or not (`shown MATCHER`).
    pub fn is_shown(&self) -> bool {
        matches!(self, Matcher::Shown(_))
    }

    /// Whether the screen `rows` shows what this asks for.  An SRC matcher is never on a screen.
    pub fn on_screen(&self, rows: &[String]) -> bool {
        match self {
            Matcher::Text(t) => rows.iter().any(|r| r.contains(t.as_str())),
            Matcher::Title(t) => rows.iter().take(3).any(|r| r.contains(t.as_str())),
            Matcher::Row(n, t) => rows.get(*n as usize - 1).is_some_and(|r| r.contains(t.as_str())),
            Matcher::Src(_) | Matcher::Ipl(_) => false,
            Matcher::Not(m) => !m.on_screen(rows),
            Matcher::All(ms) => ms.iter().all(|m| m.on_screen(rows)),
            Matcher::Shown(m) => m.on_screen(rows),
        }
    }

    /// Whether an event -- the SRC it posts, the IPL it begins -- is what this asks for.  Only
    /// an event matcher (alone, or with `and` or `not`) ever holds for one.
    pub fn on_event(&self, src: Option<&str>, ipl: Option<u32>) -> bool {
        match self {
            Matcher::Src(p) => src.is_some_and(|code| wildcard(p, code)),
            Matcher::Ipl(n) => ipl == Some(*n),
            Matcher::All(ms) => ms.iter().all(|m| m.on_event(src, ipl)),
            Matcher::Not(m) => m.is_event() && (src.is_some() || ipl.is_some()) && !m.on_event(src, ipl),
            _ => false,
        }
    }

    /// Whether this asks about the machine's events rather than the screen.
    pub fn is_event(&self) -> bool {
        match self {
            Matcher::Src(_) | Matcher::Ipl(_) => true,
            Matcher::Not(m) => m.is_event(),
            Matcher::All(ms) => ms.iter().all(Matcher::is_event),
            _ => false,
        }
    }
}

impl fmt::Display for Matcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Matcher::Text(t) => write!(f, "{t:?}"),
            Matcher::Title(t) => write!(f, "title {t:?}"),
            Matcher::Row(n, t) => write!(f, "row {n} {t:?}"),
            Matcher::Src(p) => write!(f, "src {p:?}"),
            Matcher::Shown(m) => write!(f, "shown {m}"),
            Matcher::Ipl(n) => write!(f, "ipl {n}"),
            Matcher::Not(m) => write!(f, "not {m}"),
            Matcher::All(ms) => {
                for (i, m) in ms.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" and ")?;
                    }
                    write!(f, "{m}")?;
                }
                Ok(())
            }
        }
    }
}

/// `*` any run of characters, `?` any one; everything else itself.
pub fn wildcard(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some(('*', rest)) => (0..=t.len()).any(|k| go(rest, &t[k..])),
            Some(('?', rest)) => !t.is_empty() && go(rest, &t[1..]),
            Some((c, rest)) => t.first() == Some(c) && go(rest, &t[1..]),
        }
    }
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    go(&p, &t)
}

/// The values every pack has without a `let`: the host's clock as an action types it (the
/// engine gives them their text).
pub const NOW_VALUES: [&str; 8] = ["NOW_MONTH", "NOW_DAY", "NOW_YEAR", "NOW_HOUR", "NOW_MINUTE", "NOW_SECOND", "NOW_DATE", "NOW_TIME"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arg {
    Text(String),
    Var(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Field(usize, Arg),
    Fill(String, Arg),
    At(u8, u8, Arg),
    Press(Key),
    MediaLoad(String),
    MediaEject,
    /// A System/38's magazine or I/O slot (`M1`, `S1`, ...) loaded with the medium (`None`:
    /// emptied).
    MediaDiskette(String, Option<String>),
    Panel(Vec<String>),
    Stop,
    Sleep(Duration),
    /// Wait until the part of the display named has done its steps (`await d2`): how the
    /// console's part, or another display's, goes on only after it.
    Await(String),
    Fail(String),
    /// A check on the way: one that does not hold fails the phase, and the run goes on.
    Expect(Expect),
}

/// What an `expect` looks at.  It reads the machine and never changes what it does, so one that
/// does not hold fails the phase without ending it: the steps after it are still run and their
/// expectations still looked at.  The run's path -- the steps, the end, `fail` -- is what ends a
/// phase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expect {
    /// The date and time the screen shows (its first HH:MM:SS, with the MM/DD/YY before it on
    /// that row when there is one; on one row, or anywhere) is within this much of the host's
    /// clock.
    Time { row: Option<u8>, within: Duration },
    /// The screen that is up shows what the matcher asks for (`expect screen not "B600FDC0"`):
    /// a check on the goal screen itself, which a step's rules never see.
    Screen(Matcher),
    /// A file of the machine's, by its path relative to the machine's directory (a printer's
    /// job: `printers/30-31/000001.txt`), holds what the matcher asks for, its lines read as a
    /// screen's rows.
    File(String, Matcher),
    /// Two files of the machine's hold the same bytes (`expect same "printers/2.0.1/000002.txt"
    /// "printers/2.1.1/000002.txt"`: one listing, printed on two printers).
    Same(String, String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// The procedure interrupts the run, which must stop in this class.
    Stop(Class),
    /// The run ends by itself, in this class, its stop's text holding the text when one is
    /// given (`end exit GUEST "GUEST TERMINATED"`).  `GUEST` with no text is the system powering
    /// the machine off, and no other guest stop.
    Exit(Class, Option<String>),
    /// The run goes on into the next phase (`boot continue`).
    Continue,
    /// The system powers the machine off and the service processor returns to standby, the run
    /// going: the next phase carries on at the panel, or the run is stopped when none does.
    Standby,
}

// ---- the parser ------------------------------------------------------------------------------

const DEFAULT_BUDGET: Duration = Duration::from_secs(2 * 3600);
const DEFAULT_STALL: Duration = Duration::from_secs(15 * 60);
const DEFAULT_GRACE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Word(String),
    Text(String),
    Semi,
}

fn tokens(line: &str, n: usize) -> Result<Vec<Tok>, PackError> {
    let mut out = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            '#' => break,
            ';' => {
                chars.next();
                out.push(Tok::Semi);
            }
            '"' => {
                chars.next();
                let mut s = String::new();
                loop {
                    match chars.next() {
                        None => return Err(PackError { line: n, message: "a text with no closing quote".into() }),
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(e @ ('"' | '\\')) => s.push(e),
                            other => return Err(PackError { line: n, message: format!("an unknown escape \\{}", other.map_or(String::new(), String::from)) }),
                        },
                        Some(ch) => s.push(ch),
                    }
                }
                out.push(Tok::Text(s));
            }
            c if c.is_whitespace() => {
                chars.next();
            }
            _ => {
                let mut w = String::new();
                while let Some(&ch) = chars.peek() {
                    if ch.is_whitespace() || ch == ';' || ch == '"' || ch == '#' {
                        break;
                    }
                    w.push(ch);
                    chars.next();
                }
                out.push(Tok::Word(w));
            }
        }
    }
    Ok(out)
}

/// The tokens of one statement, read in order.
struct Cursor<'a> {
    toks: &'a [Tok],
    at: usize,
    line: usize,
}

impl<'a> Cursor<'a> {
    fn err<T>(&self, message: impl Into<String>) -> Result<T, PackError> {
        Err(PackError { line: self.line, message: message.into() })
    }

    fn done(&self) -> bool {
        self.at >= self.toks.len()
    }

    fn peek_word(&self) -> Option<&'a str> {
        match self.toks.get(self.at) {
            Some(Tok::Word(w)) => Some(w.as_str()),
            _ => None,
        }
    }

    fn word(&mut self, what: &str) -> Result<&'a str, PackError> {
        match self.toks.get(self.at) {
            Some(Tok::Word(w)) => {
                self.at += 1;
                Ok(w.as_str())
            }
            _ => self.err(format!("{what} expected")),
        }
    }

    fn text(&mut self, what: &str) -> Result<String, PackError> {
        match self.toks.get(self.at) {
            Some(Tok::Text(t)) => {
                self.at += 1;
                Ok(t.clone())
            }
            _ => self.err(format!("{what} (a quoted text) expected")),
        }
    }

    /// The name a disk is kept under: one directory in the run's `kept/`, which `keep` replaces
    /// whole, so a name that leads anywhere else is refused.  The rule is the same on every host:
    /// a pack names no path, in either host's spelling.
    fn kept_name(&mut self, what: &str) -> Result<String, PackError> {
        let w = self.word(what)?;
        if w.contains(['/', '\\', ':']) || w.chars().all(|c| c == '.') {
            return self.err(format!("{what}: {w:?} is not one directory's name (no /, \\ or :, and not . or ..)"));
        }
        Ok(w.to_string())
    }

    fn number<T: std::str::FromStr>(&mut self, what: &str) -> Result<T, PackError> {
        let w = self.word(what)?;
        w.parse().or_else(|_| self.err(format!("{what}: {w:?} is not a number")))
    }

    fn end(&self) -> Result<(), PackError> {
        match self.toks.get(self.at) {
            None => Ok(()),
            Some(t) => self.err(format!("unexpected {}", describe(t))),
        }
    }

    fn arg(&mut self, what: &str) -> Result<Arg, PackError> {
        match self.toks.get(self.at) {
            Some(Tok::Text(t)) => {
                self.at += 1;
                Ok(Arg::Text(t.clone()))
            }
            Some(Tok::Word(w)) if w.starts_with('$') && w.len() > 1 => {
                self.at += 1;
                Ok(Arg::Var(w[1..].to_string()))
            }
            _ => self.err(format!("{what} (a quoted text or $NAME) expected")),
        }
    }

    fn duration(&mut self, what: &str) -> Result<Duration, PackError> {
        let w = self.word(what)?;
        parse_duration(w).map_or_else(|| self.err(format!("{what}: {w:?} is not a duration (90s, 10m, 1h30m)")), Ok)
    }

    fn matcher(&mut self) -> Result<Matcher, PackError> {
        let first = self.one_matcher()?;
        let mut all = vec![first];
        while self.peek_word() == Some("and") {
            self.at += 1;
            all.push(self.one_matcher()?);
        }
        Ok(if all.len() == 1 { all.remove(0) } else { Matcher::All(all) })
    }

    fn one_matcher(&mut self) -> Result<Matcher, PackError> {
        match self.toks.get(self.at) {
            Some(Tok::Text(t)) => {
                self.at += 1;
                Ok(Matcher::Text(t.clone()))
            }
            Some(Tok::Word(w)) => {
                self.at += 1;
                match w.as_str() {
                    "not" => Ok(Matcher::Not(Box::new(self.one_matcher()?))),
                    "shown" => {
                        let m = self.matcher()?;
                        if m.is_event() {
                            return self.err("shown: a screen, not an event");
                        }
                        Ok(Matcher::Shown(Box::new(m)))
                    }
                    "title" => Ok(Matcher::Title(self.text("the title")?)),
                    "src" => Ok(Matcher::Src(self.text("the SRC pattern")?)),
                    "ipl" => {
                        let n: u32 = self.number("the IPL's number")?;
                        if n == 0 {
                            return self.err("IPLs count from 1");
                        }
                        Ok(Matcher::Ipl(n))
                    }
                    "row" => {
                        let n: u8 = self.number("the row")?;
                        if n == 0 {
                            return self.err("rows count from 1");
                        }
                        Ok(Matcher::Row(n, self.text("the row's text")?))
                    }
                    _ => self.err(format!("{w:?} is no matcher (a text, title, row, src, ipl, not, shown)")),
                }
            }
            Some(t) => self.err(format!("a matcher expected, not {}", describe(t))),
            None => self.err("a matcher expected"),
        }
    }

    /// Actions to the end of the statement, separated by `;`.
    fn actions(&mut self) -> Result<Vec<Action>, PackError> {
        let mut out = Vec::new();
        while !self.done() {
            if self.toks[self.at] == Tok::Semi {
                self.at += 1;
                continue;
            }
            out.push(self.action()?);
            match self.toks.get(self.at) {
                None | Some(Tok::Semi) => {}
                Some(t) => return self.err(format!("unexpected {} after an action (actions are separated by ;)", describe(t))),
            }
        }
        Ok(out)
    }

    fn action(&mut self) -> Result<Action, PackError> {
        let verb = self.word("an action")?;
        Ok(match verb {
            "field" => {
                let n: usize = self.number("the field's number")?;
                if n == 0 {
                    return self.err("fields count from 1");
                }
                Action::Field(n, self.arg("the field's value")?)
            }
            "fill" => {
                let label = self.text("the label")?;
                Action::Fill(label, self.arg("the value")?)
            }
            "at" => {
                let row: u8 = self.number("the row")?;
                let col: u8 = self.number("the column")?;
                Action::At(row, col, self.arg("the value")?)
            }
            "key" => {
                let name = self.word("a key")?;
                Action::Press(Key::parse(name).map_or_else(|| self.err(format!("{name:?} is no key")), Ok)?)
            }
            "media" => match self.word("load or eject")? {
                "load" => Action::MediaLoad(self.word("the medium's name")?.to_string()),
                "eject" => Action::MediaEject,
                "diskette" => {
                    let place = self.word("the magazine or the I/O slot")?.to_string();
                    if place.parse::<Location>().is_err() {
                        return self.err(format!("media diskette {place:?}: M1, M2 (the magazines), M1.1-M1.10 and M2.1-M2.10 (their slots), S1, S2 or S3 (the I/O slots)"));
                    }
                    let what = self.word("the medium's name, or out")?;
                    Action::MediaDiskette(place, (what != "out").then(|| what.to_string()))
                }
                other => return self.err(format!("media {other:?}: load NAME, eject or diskette PLACE NAME|out")),
            },
            "panel" => {
                let mut words = Vec::new();
                while let Some(w) = self.peek_word() {
                    words.push(w.to_string());
                    self.at += 1;
                }
                if words.is_empty() {
                    return self.err("panel: what to set (keylock M, power off, ...)");
                }
                Action::Panel(words)
            }
            "stop" => Action::Stop,
            "sleep" => Action::Sleep(self.duration("the sleep")?),
            "await" => Action::Await(self.word("the display whose part to wait for")?.to_string()),
            "fail" => Action::Fail(self.text("why")?),
            "expect" => match self.word("what to expect")? {
                "time" => {
                    let row = if self.peek_word() == Some("row") {
                        self.at += 1;
                        Some(self.number("the row")?)
                    } else {
                        None
                    };
                    if self.word("within")? != "within" {
                        return self.err("expect time [row N] within DURATION");
                    }
                    Action::Expect(Expect::Time { row, within: self.duration("how far from the host's clock the screen's may be")? })
                }
                "screen" => {
                    let m = self.matcher()?;
                    if m.is_event() {
                        return self.err("expect screen: a screen, not an event");
                    }
                    Action::Expect(Expect::Screen(m))
                }
                "file" => {
                    let path = self.text("the file's path, relative to the machine's directory")?;
                    if std::path::Path::new(&path).is_absolute() || path.split('/').any(|p| p == "..") {
                        return self.err("expect file: a path inside the machine's directory");
                    }
                    let m = self.matcher()?;
                    if m.is_event() {
                        return self.err("expect file: what the file holds, not an event");
                    }
                    Action::Expect(Expect::File(path, m))
                }
                "same" => {
                    let inside = |c: &Cursor, p: &str| {
                        if std::path::Path::new(p).is_absolute() || p.split('/').any(|x| x == "..") {
                            c.err("expect same: paths inside the machine's directory")
                        } else {
                            Ok(())
                        }
                    };
                    let a = self.text("the first file's path, relative to the machine's directory")?;
                    inside(self, &a)?;
                    let b = self.text("the second file's path")?;
                    inside(self, &b)?;
                    Action::Expect(Expect::Same(a, b))
                }
                other => return self.err(format!("expect {other:?}: expect time [row N] within DURATION, expect screen MATCHER, expect file \"PATH\" MATCHER, or expect same \"PATH\" \"PATH\"")),
            },
            other => return self.err(format!("{other:?} is no action")),
        })
    }
}

/// An action, named for an error.
pub fn describe_action(a: &Action) -> &'static str {
    match a {
        Action::Field(..) => "field",
        Action::Fill(..) => "fill",
        Action::At(..) => "at",
        Action::Press(_) => "key",
        Action::MediaLoad(_) => "media load",
        Action::MediaEject => "media eject",
        Action::MediaDiskette(..) => "media diskette",
        Action::Panel(_) => "panel",
        Action::Stop => "stop",
        Action::Sleep(_) => "sleep",
        Action::Await(_) => "await",
        Action::Fail(_) => "fail",
        Action::Expect(Expect::Time { .. }) => "expect time",
        Action::Expect(Expect::Screen(_)) => "expect screen",
        Action::Expect(Expect::File(..)) => "expect file",
        Action::Expect(Expect::Same(..)) => "expect same",
    }
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Word(w) => format!("{w:?}"),
        Tok::Text(t) => format!("the text {t:?}"),
        Tok::Semi => "';'".to_string(),
    }
}

/// `90s`, `10m`, `2h`, `1h30m`.
pub fn parse_duration(w: &str) -> Option<Duration> {
    let (mut total, mut digits) = (0u64, String::new());
    for c in w.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            _ => return None,
        };
        total += digits.parse::<u64>().ok()? * unit;
        digits.clear();
    }
    (digits.is_empty() && total > 0).then(|| Duration::from_secs(total))
}

fn class(c: &mut Cursor) -> Result<Class, PackError> {
    let w = c.word("a stop class")?;
    match w.to_ascii_uppercase().as_str() {
        "CAP" => Ok(Class::Cap),
        "OPERATOR" => Ok(Class::Operator),
        "GUEST" => Ok(Class::Guest),
        "EMULATOR" => Ok(Class::Emulator),
        "HANG" => Ok(Class::Hang),
        "UNCLASSIFIED" => Ok(Class::Unclassified),
        _ => c.err(format!("{w:?} is no stop class (CAP, OPERATOR, GUEST, EMULATOR, HANG, UNCLASSIFIED)")),
    }
}

/// A phase as it is being read.
struct Building {
    number: u32,
    title: String,
    line: usize,
    from: Option<String>,
    start: Option<Start>,
    start_actions: Vec<Action>,
    diskettes: Vec<Slot>,
    budget: Duration,
    stall: Duration,
    fails: Vec<Matcher>,
    rules: Vec<Rule>,
    waits: Vec<Matcher>,
    steps: Vec<Step>,
    end: Option<End>,
    keep: Option<String>,
    besides: Vec<Beside>,
    /// The display whose lines are being read (`with NAME`): its index in `besides`; the
    /// console's lines are parked in `console` meanwhile.
    with: Option<usize>,
    console: Option<(Vec<Rule>, Vec<Matcher>, Vec<Step>)>,
}

impl Building {
    /// Read the lines that follow as `to`'s (`None`: the console's): the rules, waits and steps
    /// being read are parked with their owner and `to`'s taken up.
    fn switch(&mut self, to: Option<usize>) {
        let lines = (std::mem::take(&mut self.rules), std::mem::take(&mut self.waits), std::mem::take(&mut self.steps));
        match self.with {
            Some(i) => {
                let d = &mut self.besides[i];
                (d.rules, d.waits, d.steps) = lines;
            }
            None => self.console = Some(lines),
        }
        let (r, w, st) = match to {
            Some(i) => {
                let d = &mut self.besides[i];
                (std::mem::take(&mut d.rules), std::mem::take(&mut d.waits), std::mem::take(&mut d.steps))
            }
            None => self.console.take().unwrap_or_default(),
        };
        (self.rules, self.waits, self.steps) = (r, w, st);
        self.with = to;
    }

    fn finish(mut self) -> Result<Phase, PackError> {
        self.switch(None);
        if let Some(d) = self.besides.iter().find(|d| d.steps.is_empty()) {
            return Err(PackError { line: d.line, message: format!("with {}: the display's part has no step", d.name) });
        }
        let at = |message: String| PackError { line: self.line, message };
        let start = self.start.clone().ok_or_else(|| at(format!("phase {} has no boot line", self.number)))?;
        let end = self.end.ok_or_else(|| at(format!("phase {} has no end line", self.number)))?;
        if self.steps.is_empty() && matches!(end, End::Stop(_)) {
            return Err(at(format!("phase {} stops the run before any step", self.number)));
        }
        Ok(Phase {
            number: self.number,
            title: self.title,
            line: self.line,
            from: self.from,
            start,
            start_actions: self.start_actions,
            diskettes: self.diskettes,
            budget: self.budget,
            stall: self.stall,
            fails: self.fails,
            rules: self.rules,
            waits: self.waits,
            steps: self.steps,
            besides: self.besides,
            end,
            keep: self.keep,
        })
    }
}

/// Read a pack.
pub fn parse(source: &str) -> Result<Pack, PackError> {
    let mut release = None;
    let mut media: Vec<Medium> = Vec::new();
    let mut init = Vec::new();
    let mut drives: Option<u8> = None;
    let mut dfc = None;
    let mut dfc_units = 1u8;
    let mut chassis: Vec<(String, String, String)> = Vec::new();
    let mut clock = Clock::Wall;
    let mut values: Vec<(String, Value)> = Vec::new();
    let mut grace = DEFAULT_GRACE;
    let mut displays: Vec<(String, String)> = Vec::new();
    let mut phases: Vec<Phase> = Vec::new();
    let (mut every_rules, mut every_waits): (Vec<Rule>, Vec<Matcher>) = (Vec::new(), Vec::new());
    let mut cur: Option<Building> = None;

    for (i, raw) in source.lines().enumerate() {
        let n = i + 1;
        let toks = tokens(raw, n)?;
        if toks.is_empty() {
            continue;
        }
        let mut c = Cursor { toks: &toks, at: 0, line: n };
        let head = match &toks[0] {
            Tok::Word(w) => w.as_str(),
            t => return c.err(format!("a statement begins with a word, not {}", describe(t))),
        };
        c.at = 1;
        if head == "phase" {
            if let Some(b) = cur.take() {
                phases.push(b.finish()?);
            }
            let number: u32 = c.number("the phase's number")?;
            if phases.iter().any(|p| p.number >= number) {
                return c.err(format!("phase {number} after phase {}: phases go up", phases.last().map_or(0, |p| p.number)));
            }
            let title = if c.done() { String::new() } else { c.text("the phase's title")? };
            c.end()?;
            cur = Some(Building {
                number,
                title,
                line: n,
                from: None,
                start: None,
                start_actions: Vec::new(),
                diskettes: Vec::new(),
                budget: DEFAULT_BUDGET,
                stall: DEFAULT_STALL,
                fails: Vec::new(),
                rules: Vec::new(),
                waits: Vec::new(),
                steps: Vec::new(),
                end: None,
                keep: None,
                besides: Vec::new(),
                with: None,
                console: None,
            });
            continue;
        }
        let Some(b) = cur.as_mut() else {
            match head {
                "release" => {
                    release = Some(c.word("the release")?.to_string());
                    c.end()?;
                }
                "media" => {
                    let name = c.word("the medium's name")?.to_string();
                    if c.word("=")? != "=" {
                        return c.err("media NAME = \"location\"  or  media NAME = built from MEDIUM | built text-tape aws|tap | built blank aws|tap | built blank-diskette FORMAT");
                    }
                    let (location, built) = if c.peek_word() == Some("built") {
                        c.at += 1;
                        let kind = c.word("from MEDIUM, text-tape aws|tap, blank aws|tap or blank-diskette FORMAT")?;
                        let built = match kind {
                            "from" => Built::From(c.word("the medium it is built from")?.to_string()),
                            "text-tape" | "blank" => {
                                let ext = c.word("the container, aws or tap")?;
                                if ext != "aws" && ext != "tap" {
                                    return c.err(format!("media NAME = built {kind} aws|tap: the container is aws (AWSTAPE) or tap (SIMH), not {ext:?}"));
                                }
                                if kind == "blank" {
                                    Built::Blank(ext.to_string())
                                } else {
                                    Built::TextTape(ext.to_string())
                                }
                            }
                            "blank-diskette" => {
                                let name = c.word("the diskette's format: 1, 2d-256, 2d-512 or 2d-1k")?;
                                match solstice_formats::imd::Format::named(name) {
                                    Some(f) => Built::BlankDiskette(f),
                                    None => return c.err(format!("media NAME = built blank-diskette FORMAT: the format is 1, 2d-256, 2d-512 or 2d-1k, not {name:?}")),
                                }
                            }
                            other => return c.err(format!("media NAME = built from MEDIUM | built text-tape aws|tap | built blank aws|tap | built blank-diskette FORMAT, not built {other}")),
                        };
                        (String::new(), Some(built))
                    } else if c.peek_word() == Some("in") {
                        c.at += 1;
                        if c.word("machine \"PATH\"")? != "machine" {
                            return c.err("media NAME = in machine \"PATH\": a file in the machine's directory");
                        }
                        let path = c.text("the file's path in the machine's directory")?;
                        if path.is_empty() || path.starts_with('/') || path.contains("://") || path.split('/').any(|part| part == "..") {
                            return c.err(format!("media NAME = in machine \"PATH\": a path under the machine's directory, not {path:?}"));
                        }
                        (String::new(), Some(Built::InMachine(path)))
                    } else {
                        (c.text("the medium's location")?, None)
                    };
                    c.end()?;
                    if media.iter().any(|m| m.name == name) {
                        return c.err(format!("medium {name:?} is named twice"));
                    }
                    media.push(Medium { name, location, built });
                }
                "drives" => {
                    let n: u8 = c.number("how many 62PC drives")?;
                    for disk in ["9332", "9335", "3370", "3370-2"] {
                        if c.peek_word() == Some(disk) {
                            c.word(disk)?;
                            dfc = Some(disk);
                            if !c.done() {
                                dfc_units = c.number("how many of its units")?;
                                if disk.starts_with("3370") && !(1..=8).contains(&dfc_units) {
                                    return c.err(format!("drives {n} {disk} {dfc_units}: strings 1 and 2 take 1 to 8 3370s"));
                                }
                                if !(1..=16).contains(&dfc_units) {
                                    return c.err(format!("drives {n} {disk} {dfc_units}: the four strings take 1 to 16 units"));
                                }
                            }
                            break;
                        }
                    }
                    c.end()?;
                    if !(1..=6).contains(&n) {
                        return c.err(format!("drives {n}: a System/38 has 1 to 6 62PC drives"));
                    }
                    drives = Some(n);
                }
                "machine" => {
                    while !c.done() {
                        match &toks[c.at] {
                            Tok::Word(w) => init.push(w.clone()),
                            Tok::Text(t) => init.push(t.clone()),
                            Tok::Semi => return c.err("machine: flags for `solstice init`, no ;"),
                        }
                        c.at += 1;
                    }
                }
                "chassis" => {
                    let table = c.word("the declaration's table")?.to_string();
                    let key = c.word("the key")?.to_string();
                    if c.word("=")? != "=" {
                        return c.err("chassis TABLE KEY = VALUE");
                    }
                    let value = match c.toks.get(c.at) {
                        Some(Tok::Word(w)) => w.clone(),
                        Some(Tok::Text(t)) => solstice_formats::json::quoted(t),
                        _ => return c.err("the value expected"),
                    };
                    c.at += 1;
                    c.end()?;
                    if table == "clock" {
                        return c.err("the clock is the clock line's");
                    }
                    chassis.retain(|(t, k, _)| !(*t == table && *k == key));
                    chassis.push((table, key, value));
                }
                "station" => {
                    return c.err("the console is declared on the machine line: --station 0.0=TYPE-MODEL:PORT (with none, the default station on a free port)");
                }
                "clock" => {
                    clock = match c.word("wall or instructions")? {
                        "wall" => Clock::Wall,
                        "instructions" => {
                            let tod_start = c.word("the time of day it starts at")?.to_string();
                            let rate = match c.peek_word() {
                                None => None,
                                Some(w) => {
                                    c.at += 1;
                                    match instruction_rate(w) {
                                        Some(r) => Some(r),
                                        None => return c.err(format!("clock instructions DATE {w:?}: the rate is instructions a guest second, above 0: 17000000 or 17M")),
                                    }
                                }
                            };
                            Clock::Instructions { tod_start, rate }
                        }
                        other => return c.err(format!("clock {other:?}: wall, or instructions DATE [RATE]")),
                    };
                    c.end()?;
                }
                "let" => {
                    let name = c.word("the value's name")?.to_string();
                    if c.word("=")? != "=" {
                        return c.err("let NAME = \"text\"  or  let NAME = env VARIABLE");
                    }
                    let value = if c.peek_word() == Some("env") {
                        c.at += 1;
                        Value::Env(c.word("the environment variable")?.to_string())
                    } else {
                        Value::Text(c.text("the value")?)
                    };
                    c.end()?;
                    values.retain(|(k, _)| *k != name);
                    values.push((name, value));
                }
                "display" => {
                    let name = c.word("the display's name")?.to_string();
                    let cpa = c.word("its C.P.A on the twinax cable")?.to_string();
                    c.end()?;
                    if name == "console" {
                        return c.err("display console: the console is the machine's; name the others");
                    }
                    let nums: Vec<Option<u8>> = cpa.split('.').map(|x| x.parse().ok()).collect();
                    if nums.len() != 3 || nums.iter().any(Option::is_none) {
                        return c.err(format!("display {name} {cpa}: C.P.A, the card position, port and address (2.1.0)"));
                    }
                    if displays.iter().any(|(n, a)| *n == name || *a == cpa) {
                        return c.err(format!("display {name} {cpa}: the name or the display is declared already"));
                    }
                    displays.push((name, cpa));
                }
                "grace" => {
                    grace = c.duration("the grace")?;
                    c.end()?;
                }
                "on" => {
                    let when = c.matcher()?;
                    let actions = c.actions()?;
                    if actions.is_empty() {
                        return c.err("on MATCHER ACTIONS: the rule does nothing");
                    }
                    every_rules.push(Rule { when, actions, line: n });
                }
                "wait" => {
                    let m = c.matcher()?;
                    c.end()?;
                    every_waits.push(m);
                }
                other => return c.err(format!("{other:?} is no statement before the first phase")),
            }
            continue;
        };
        if b.end.is_some() && head != "keep" {
            return c.err(format!("phase {} has ended: only keep may follow its end", b.number));
        }
        if head == "with" {
            let name = c.word("the display's name, or console")?.to_string();
            c.end()?;
            if name == "console" {
                b.switch(None);
                continue;
            }
            if !displays.iter().any(|(d, _)| *d == name) {
                return c.err(format!("with {name}: no display line declares it"));
            }
            let i = match b.besides.iter().position(|d| d.name == name) {
                Some(i) => i,
                None => {
                    b.besides.push(Beside { name, line: n, rules: Vec::new(), waits: Vec::new(), steps: Vec::new() });
                    b.besides.len() - 1
                }
            };
            b.switch(Some(i));
            continue;
        }
        if b.with.is_some() {
            match head {
                "on" | "wait" | "step" | "every" => {}
                "end" => b.switch(None),
                _ if !b.steps.is_empty() && !matches!(head, "from" | "boot" | "start" | "budget" | "stall" | "fail" | "diskette" | "keep") => {}
                _ => return c.err(format!("{head}: the console's or the phase's, not a display's: with console first")),
            }
        }
        let in_step = !b.steps.is_empty();
        match head {
            "from" | "boot" | "start" | "budget" | "stall" | "fail" | "diskette" if in_step => {
                return c.err(format!("{head} belongs before the phase's first step"));
            }
            "boot" if c.peek_word() == Some("plugin") => {
                c.at += 1;
                let disc = if c.done() { None } else { Some(c.word("the disc's name")?.to_string()) };
                c.end()?;
                b.start = Some(Start::Plugin { disc, line: n });
            }
            "start" => {
                let actions = c.actions()?;
                if actions.is_empty() {
                    return c.err("start ACTIONS: the panel's keys and the drives, before the first step");
                }
                if let Some(a) = actions.iter().find(|a| !matches!(a, Action::Panel(_) | Action::MediaLoad(_) | Action::MediaEject | Action::MediaDiskette(..) | Action::Sleep(_))) {
                    return c.err(format!("start: {} -- only panel, media and sleep: there is no screen yet", describe_action(a)));
                }
                b.start_actions.extend(actions);
            }
            "from" => {
                b.from = Some(c.kept_name("the kept disk's name")?);
                c.end()?;
            }
            "boot" if c.peek_word() == Some("continue") => {
                c.at += 1;
                c.end()?;
                b.start = Some(Start::Continue { line: n });
            }
            "diskette" => {
                let slot = match c.word("a place (M1, M2, M1.1-M2.10, S1-S3), or all")? {
                    "all" => {
                        if c.word("out")? != "out" {
                            return c.err("diskette all out");
                        }
                        Slot::EjectAll
                    }
                    w => {
                        let l: Location = w.parse().map_err(|_| PackError { line: n, message: format!("diskette {w}: a place, M1 and M2 (the magazines), M1.1-M1.10 and M2.1-M2.10 (their slots) or S1-S3 (the I/O slots), or all") })?;
                        match c.word("the medium's name, or out")? {
                            "out" => Slot::Eject(l),
                            m => Slot::Load(l, m.to_string()),
                        }
                    }
                };
                c.end()?;
                b.diskettes.push(slot);
            }
            "every" => {
                let Some(s) = b.steps.last_mut() else {
                    return c.err("every belongs to a step: it is done while the step's goal is waited for");
                };
                if s.every.is_some() {
                    return c.err("the step has an every line already");
                }
                let d = c.duration("how far apart")?;
                let actions = c.actions()?;
                if actions.is_empty() {
                    return c.err("every DURATION ACTIONS: the line does nothing");
                }
                if let Some(a) = actions.iter().find(|a| !matches!(a, Action::Press(_) | Action::Sleep(_) | Action::Await(_) | Action::Panel(_) | Action::MediaLoad(_) | Action::MediaEject | Action::MediaDiskette(..))) {
                    return c.err(format!("every: {} -- only key, sleep, panel and media: there is no screen to answer", describe_action(a)));
                }
                s.every = Some((d, actions));
            }
            "boot" => {
                let w = c.word("the IPL type")?;
                let Some(ipl) = Ipl::parse(w) else {
                    return c.err(format!("IPL type {w:?}: A, B, C or D, or a System/38's rotary switches, left then right in hex and M for the maintenance mode switch (20M, 52, 50)"));
                };
                let keylock = match ipl {
                    // the System/38's operator/service panel has no keylock
                    Ipl::Rotary(_) => None,
                    _ => Some(match c.word("the keylock")? {
                        "M" => Keylock::Manual,
                        "N" => Keylock::Normal,
                        other => return c.err(format!("keylock {other:?}: M or N")),
                    }),
                };
                let disc = if c.done() { None } else { Some(c.word("the disc's name")?.to_string()) };
                c.end()?;
                b.start = Some(Start::Boot(Boot { ipl, keylock, disc, line: n }));
            }
            "budget" => {
                b.budget = c.duration("the budget")?;
                c.end()?;
            }
            "stall" => {
                b.stall = c.duration("the stall")?;
                c.end()?;
            }
            "fail" => {
                let m = c.matcher()?;
                c.end()?;
                b.fails.push(m);
            }
            "on" => {
                let when = c.matcher()?;
                let actions = c.actions()?;
                if actions.is_empty() {
                    return c.err("on MATCHER ACTIONS: the rule does nothing");
                }
                let rule = Rule { when, actions, line: n };
                match b.steps.last_mut() {
                    Some(s) => s.rules.push(rule),
                    None => b.rules.push(rule),
                }
            }
            "wait" => {
                let m = c.matcher()?;
                c.end()?;
                match b.steps.last_mut() {
                    Some(s) => s.waits.push(m),
                    None => b.waits.push(m),
                }
            }
            "step" => {
                let goal = c.matcher()?;
                let budget = if c.done() { None } else { Some(c.duration("the step's budget")?) };
                c.end()?;
                b.steps.push(Step { goal, budget, rules: Vec::new(), waits: Vec::new(), actions: Vec::new(), every: None, line: n });
            }
            "end" => {
                let end = match c.word("stop, exit, continue or standby")? {
                    "stop" => End::Stop(class(&mut c)?),
                    "exit" => {
                        let class = class(&mut c)?;
                        let says = if c.done() { None } else { Some(c.text("the text of the stop")?) };
                        if says.as_deref() == Some("") {
                            return c.err("end exit CLASS \"TEXT\": an empty text names no stop");
                        }
                        End::Exit(class, says)
                    }
                    "continue" => End::Continue,
                    "standby" => End::Standby,
                    other => return c.err(format!("end {other:?}: stop CLASS, exit CLASS [\"TEXT\"], continue or standby")),
                };
                c.end()?;
                b.end = Some(end);
            }
            "keep" => {
                if b.end.is_none() {
                    return c.err("keep follows the phase's end");
                }
                if b.end == Some(End::Continue) {
                    return c.err(format!("phase {} goes on into the next: a running machine's disk is not kept", b.number));
                }
                b.keep = Some(c.kept_name("the name to keep the disk under")?);
                c.end()?;
            }
            _ => {
                c.at = 0;
                let actions = c.actions()?;
                match b.steps.last_mut() {
                    Some(s) => s.actions.extend(actions),
                    None => return c.err(format!("{head:?}: an action belongs to a step")),
                }
            }
        }
    }
    if let Some(b) = cur.take() {
        phases.push(b.finish()?);
    }
    for p in &mut phases {
        p.rules.extend(every_rules.iter().cloned());
        p.waits.extend(every_waits.iter().cloned());
    }
    let pack = Pack {
        release: release.ok_or(PackError { line: 1, message: "the pack names no release".into() })?,
        displays,
        media,
        init,
        drives,
        dfc,
        dfc_units,
        chassis,
        clock,
        values,
        grace,
        phases,
    };
    pack.check()?;
    Ok(pack)
}

impl Pack {
    /// Every name a phase uses is declared: its disc, the media it loads, the values it types,
    /// the disk it starts from (kept by an earlier phase).
    fn check(&self) -> Result<(), PackError> {
        if self.phases.is_empty() {
            return Err(PackError { line: 1, message: "the pack has no phase".into() });
        }
        let medium = |name: &str, line: usize| {
            if self.media.iter().any(|m| m.name == name) {
                Ok(())
            } else {
                Err(PackError { line, message: format!("no medium is named {name:?}") })
            }
        };
        let value = |arg: &Arg, line: usize| match arg {
            Arg::Var(v) if !self.values.iter().any(|(k, _)| k == v) && !NOW_VALUES.contains(&v.as_str()) => Err(PackError { line, message: format!("no value is named ${v} (let {v} = ...)") }),
            _ => Ok(()),
        };
        // a medium in the machine is there once a run has made the machine: `media load` takes it
        let held = |name: &str, line: usize, what: &str| match self.medium(name).and_then(Medium::in_machine) {
            Some(path) => Err(PackError { line, message: format!("medium {name} is in the machine ({path}): {what}; `media load {name}` takes it") }),
            None => Ok(()),
        };
        for f in &self.init {
            if let Some(n) = f.strip_prefix('$') {
                held(n, 1, "the machine line cannot name it, the machine not being made yet")?;
            }
        }
        for m in &self.media {
            if let Some(from) = m.built_from() {
                match self.medium(from) {
                    None => return Err(PackError { line: 1, message: format!("medium {} is built from {from:?}, which no media line names", m.name) }),
                    Some(src) if src.built.is_some() => return Err(PackError { line: 1, message: format!("medium {} is built from {from}, which is itself built", m.name) }),
                    Some(_) => {}
                }
            }
        }
        // a display an operator types at is a display the machine line declares on the cable,
        // and not the console, which has its operator already
        let on_cable = |flag: &str, cpa: &str| self.init.windows(2).any(|w| w[0] == flag && w[1].split('=').next() == Some(cpa));
        let cable_declared = self.init.windows(2).any(|w| (w[0] == "--station" || w[0] == "--printer") && w[1].split('=').next().is_some_and(|a| a.split('.').count() == 3));
        for (name, cpa) in &self.displays {
            let refuse = |why: &str| Err(PackError { line: 1, message: format!("display {name} {cpa}: {why}") });
            if on_cable("--printer", cpa) {
                return refuse("the machine line declares a printer there");
            }
            if cpa == "2.0.0" {
                return refuse("2.0.0 is the console, and the console's part types there");
            }
            if cable_declared && !on_cable("--station", cpa) {
                return refuse("the machine line declares no display there (--station C.P.A=TYPE)");
            }
        }
        let mut kept: Vec<&str> = Vec::new();
        for (i, p) in self.phases.iter().enumerate() {
            for d in &p.besides {
                let lists = d.rules.iter().map(|r| (&r.actions, r.line)).chain(d.steps.iter().flat_map(|s| {
                    std::iter::once((&s.actions, s.line)).chain(s.rules.iter().map(|r| (&r.actions, r.line))).chain(s.every.iter().map(move |(_, a)| (a, s.line)))
                }));
                for (actions, line) in lists {
                    for a in actions {
                        let refuse = |why: String| Err(PackError { line, message: format!("with {}: {why}", d.name) });
                        match a {
                            Action::MediaLoad(_) | Action::MediaEject | Action::MediaDiskette(..) | Action::Panel(_) | Action::Stop => {
                                return refuse(format!("{} -- the console's part works the machine; a display's part types at its display", describe_action(a)));
                            }
                            Action::Press(Key::Pa(n)) => return refuse(format!("key pa{n} -- a twinax display's keyboard has no PA keys")),
                            Action::Await(n) if *n == d.name => return refuse(format!("await {n} -- a part does not wait for itself")),
                            _ => {}
                        }
                    }
                }
            }
            if !p.diskettes.is_empty() && !matches!(p.start, Start::Boot(_) | Start::Plugin { .. }) {
                return Err(PackError { line: p.line, message: format!("phase {} sets the magazine, which belongs to a phase that starts a run", p.number) });
            }
            for d in &p.diskettes {
                if let Slot::Load(_, m) = d {
                    medium(m, p.line)?;
                    held(m, p.line, "a magazine position is filled before the run")?;
                }
            }
            let before = i.checked_sub(1).map(|k| &self.phases[k]);
            match &p.start {
                Start::Boot(Boot { disc: Some(d), line, .. }) | Start::Plugin { disc: Some(d), line } => {
                    medium(d, *line)?;
                    held(d, *line, "a run starts with a medium the pack brings")?;
                }
                Start::Boot(_) | Start::Plugin { .. } => {}
                Start::Continue { line } => {
                    if p.from.is_some() {
                        return Err(PackError { line: *line, message: format!("phase {} continues the run before it: it starts from no kept disk", p.number) });
                    }
                    if !matches!(before.map(|q| &q.end), Some(End::Continue | End::Standby)) {
                        let why = before.map_or("it is the first phase".to_string(), |q| format!("phase {} ends the run", q.number));
                        return Err(PackError { line: *line, message: format!("phase {} continues the run before it, and {why} (end continue or end standby goes on)", p.number) });
                    }
                }
            }
            if !p.start_actions.is_empty() && !matches!(p.start, Start::Plugin { .. } | Start::Continue { .. }) {
                return Err(PackError { line: p.line, message: format!("phase {} has start actions, which belong to a machine standing by (boot plugin, or boot continue after end standby)", p.number) });
            }
            if p.end == End::Continue && !matches!(self.phases.get(i + 1).map(|q| &q.start), Some(Start::Continue { .. })) {
                return Err(PackError { line: p.line, message: format!("phase {} goes on (end continue), and no phase after it continues the run (boot continue)", p.number) });
            }
            // the first phase may start from a disk another pack kept (the run names it with
            // --from); a later phase's must be an earlier phase's keep
            if let Some(f) = &p.from {
                if i > 0 && !kept.contains(&f.as_str()) {
                    return Err(PackError { line: p.line, message: format!("phase {} starts from {f:?}, which no earlier phase keeps", p.number) });
                }
            }
            let lists = std::iter::once((&p.start_actions, p.line)).chain(p.rules.iter().map(|r| (&r.actions, r.line))).chain(p.steps.iter().flat_map(|s| {
                std::iter::once((&s.actions, s.line)).chain(s.rules.iter().map(|r| (&r.actions, r.line)))
            }));
            for (actions, line) in lists {
                for a in actions {
                    match a {
                        Action::Await(n) if !p.besides.iter().any(|d| d.name == *n) => return Err(PackError { line, message: format!("await {n}: phase {} has no part of a display {n} (with {n})", p.number) }),
                        Action::MediaLoad(m) => medium(m, line)?,
                        Action::MediaDiskette(_, Some(m)) => {
                            medium(m, line)?;
                            held(m, line, "a diskette is a medium the pack brings")?;
                        }
                        Action::Field(_, v) | Action::Fill(_, v) | Action::At(_, _, v) => value(v, line)?,
                        _ => {}
                    }
                }
            }
            if let Some(k) = &p.keep {
                kept.push(k);
            }
        }
        Ok(())
    }

    /// The values, `env` ones read from `env`.
    pub fn resolve(&self, env: impl Fn(&str) -> Option<String>) -> Result<BTreeMap<String, String>, String> {
        let mut out = BTreeMap::new();
        for (name, v) in &self.values {
            let text = match v {
                Value::Text(t) => t.clone(),
                Value::Env(var) => env(var).ok_or_else(|| format!("${name} comes from the environment variable {var}, which is not set"))?,
            };
            out.insert(name.clone(), text);
        }
        Ok(out)
    }

    pub fn medium(&self, name: &str) -> Option<&Medium> {
        self.media.iter().find(|m| m.name == name)
    }

    /// The names of the media the phases `wanted` boot from or load, each once.
    pub fn media_used(&self, wanted: &[u32]) -> Vec<&str> {
        let mut names: Vec<&str> = Vec::new();
        for p in self.phases.iter().filter(|p| wanted.contains(&p.number)) {
            if let Start::Boot(Boot { disc: Some(d), .. }) | Start::Plugin { disc: Some(d), .. } = &p.start {
                names.push(d);
            }
            for d in &p.diskettes {
                if let Slot::Load(_, m) = d {
                    names.push(m);
                }
            }
            let lists = std::iter::once(&p.start_actions).chain(p.rules.iter().map(|r| &r.actions)).chain(p.steps.iter().flat_map(|s| std::iter::once(&s.actions).chain(s.rules.iter().map(|r| &r.actions))));
            for actions in lists {
                for a in actions {
                    if let Action::MediaLoad(m) | Action::MediaDiskette(_, Some(m)) = a {
                        names.push(m);
                    }
                }
            }
        }
        // a built medium wants its source
        let sources: Vec<&str> = names.iter().filter_map(|n| self.medium(n).and_then(|m| m.built_from())).collect();
        names.extend(sources);
        names.sort_unstable();
        names.dedup();
        names
    }

    /// The media the phases `wanted` load into a whole magazine (`diskette M1 NAME`, or `media
    /// diskette M2 NAME` in a step): the only places a directory of diskettes may go.  A medium
    /// loaded anywhere else as well is left out: there it must be one file.
    pub fn magazine_media(&self, wanted: &[u32]) -> Vec<&str> {
        let whole = |place: Location| matches!(place, Location::M1 | Location::M2);
        let mut into_magazine: Vec<&str> = Vec::new();
        let mut elsewhere: Vec<&str> = Vec::new();
        for p in self.phases.iter().filter(|p| wanted.contains(&p.number)) {
            if let Start::Boot(Boot { disc: Some(d), .. }) | Start::Plugin { disc: Some(d), .. } = &p.start {
                elsewhere.push(d);
            }
            for d in &p.diskettes {
                if let Slot::Load(place, m) = d {
                    if whole(*place) { into_magazine.push(m) } else { elsewhere.push(m) }
                }
            }
            let lists = std::iter::once(&p.start_actions).chain(p.rules.iter().map(|r| &r.actions)).chain(p.steps.iter().flat_map(|s| std::iter::once(&s.actions).chain(s.rules.iter().map(|r| &r.actions))));
            for a in lists.flatten() {
                match a {
                    Action::MediaDiskette(place, Some(m)) if place.parse::<Location>().is_ok_and(whole) => into_magazine.push(m),
                    Action::MediaDiskette(_, Some(m)) | Action::MediaLoad(m) => elsewhere.push(m),
                    _ => {}
                }
            }
        }
        // a built medium is a file the runner makes, and the source it is built from a file too
        elsewhere.extend(self.media.iter().filter_map(|m| m.built_from()));
        into_magazine.retain(|m| !elsewhere.contains(m) && self.medium(m).is_some_and(|m| m.built.is_none()));
        into_magazine.sort_unstable();
        into_magazine.dedup();
        into_magazine
    }

    /// Whether the machine line gives a station a port of its own (`--station P.S=TYPE-MODEL:PORT`):
    /// two runs of the pack side by side would both want it.
    pub fn fixed_ports(&self) -> bool {
        let value = |a: &str| a.split_once('=').map(|(_, v)| v.to_string());
        self.init.iter().enumerate().any(|(i, a)| {
            let decl = if a == "--station" { self.init.get(i + 1).cloned() } else { a.strip_prefix("--station=").map(str::to_string) };
            decl.and_then(|d| value(&d)).is_some_and(|v| v.rsplit_once(':').is_some_and(|(_, port)| !port.is_empty()))
        })
    }
}

/// Where the medium at `location` is: an absolute path or a URL as it is, else under `root` (a
/// directory or a URL).
pub fn locate(root: Option<&str>, location: &str) -> Result<String, String> {
    if location.contains("://") || location.starts_with('/') {
        return Ok(location.to_string());
    }
    let root = root.ok_or_else(|| format!("the medium {location:?} is relative and no --media root was given"))?;
    let root = root.trim_end().trim_end_matches('/');
    Ok(format!("{root}/{location}"))
}

/// A clock line's rate: whole instructions a second, or millions of them with an `M` (`17M`,
/// `16.384M`); above 0.
fn instruction_rate(w: &str) -> Option<u64> {
    let (digits, scale) = match w.strip_suffix(['M', 'm']) {
        Some(d) => (d, 6u32),
        None => (w, 0),
    };
    let (whole, frac) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) || frac.len() > scale as usize {
        return None;
    }
    let text = format!("{whole}{frac:0<width$}", width = scale as usize);
    text.parse::<u64>().ok().filter(|&r| r > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACK: &str = r#"
# a two-phase pack
release TEST1
media disc = "sub dir/disc.iso.bz2"
media next = "sub dir/next.iso"
machine --serial 10-12345 --unique-id 0004AC012345 --station 0.0=3179-2:9501
clock instructions 2026-01-01
let PW = env QA_PW
let USER = "OPERATOR"
on "Everywhere" key f3
wait "Always"
chassis log keep_state_at_stop = true
chassis log note = "a text"

phase 1 "first"
  boot D M disc
  budget 30m
  fail src "A6*"
  on "Messages" key enter
  wait "in Progress"
  step "Language" 5m
    key enter
  step title "Menu" and not "Error"
    on row 24 "wait" key f5
    wait "Status"
    field 1 "1"; key enter
  end stop OPERATOR
  keep one

phase 2 "second"
  from one
  boot A M disc
  step "Volume"
    media load next; key enter
  step "Sign On"
    field 1 $USER; field 2 $PW; key enter
  end exit GUEST
"#;

    #[test]
    fn a_clock_line_may_name_the_instruction_rate() {
        let clock = |line: &str| parse(&PACK.replace("clock instructions 2026-01-01", line)).map(|p| p.clock);
        for (line, rate) in [
            ("clock instructions 2026-01-01 17M", 17_000_000),
            ("clock instructions 2026-01-01 16.384M", 16_384_000),
            ("clock instructions 2026-01-01 1000000", 1_000_000),
            ("clock instructions 2026-01-01 0.5m", 500_000),
        ] {
            assert_eq!(clock(line), Ok(Clock::Instructions { tod_start: "2026-01-01".into(), rate: Some(rate) }), "{line}");
        }
        assert_eq!(clock("clock wall"), Ok(Clock::Wall));
        for wrong in ["17x", "0", "0M", "M", "1.2345678M", "17.5", "-3M", "1e6"] {
            let line = format!("clock instructions 2026-01-01 {wrong}");
            assert!(clock(&line).is_err(), "{line}");
        }
        assert!(clock("clock instructions 2026-01-01 17M extra").is_err());
    }

    #[test]
    fn a_pack_reads_into_its_phases_steps_and_rules() {
        let p = parse(PACK).unwrap();
        assert_eq!(p.release, "TEST1");
        assert_eq!(p.clock, Clock::Instructions { tod_start: "2026-01-01".into(), rate: None });
        assert_eq!(p.chassis, vec![("log".into(), "keep_state_at_stop".into(), "true".into()), ("log".into(), "note".into(), "\"a text\"".into())]);
        assert_eq!(p.init, ["--serial", "10-12345", "--unique-id", "0004AC012345", "--station", "0.0=3179-2:9501"]);
        assert_eq!(p.medium("disc").map(|m| m.location.as_str()), Some("sub dir/disc.iso.bz2"));
        let one = &p.phases[0];
        assert_eq!((one.number, one.title.as_str(), one.budget), (1, "first", Duration::from_secs(1800)));
        assert_eq!(one.start, Start::Boot(Boot { ipl: Ipl::D, keylock: Some(Keylock::Manual), disc: Some("disc".into()), line: 16 }));
        assert_eq!(one.fails, vec![Matcher::Src("A6*".into())]);
        assert_eq!(one.rules.len(), 2, "the phase's own, then the pack's");
        assert_eq!(one.rules[1].when, Matcher::Text("Everywhere".into()));
        assert_eq!(p.phases[1].rules.len(), 1);
        assert_eq!(one.waits, vec![Matcher::Text("in Progress".into()), Matcher::Text("Always".into())]);
        assert_eq!(one.steps[1].waits, vec![Matcher::Text("Status".into())]);
        assert_eq!(one.steps[0].actions, vec![Action::Press(Key::Enter)]);
        assert_eq!(one.steps[1].goal, Matcher::All(vec![Matcher::Title("Menu".into()), Matcher::Not(Box::new(Matcher::Text("Error".into())))]));
        assert_eq!(one.steps[1].rules[0].when, Matcher::Row(24, "wait".into()));
        assert_eq!(one.steps[1].actions, vec![Action::Field(1, Arg::Text("1".into())), Action::Press(Key::Enter)]);
        assert_eq!((&one.end, one.keep.as_deref()), (&End::Stop(Class::Operator), Some("one")));
        let two = &p.phases[1];
        assert_eq!(two.from.as_deref(), Some("one"));
        assert_eq!(two.steps[0].actions, vec![Action::MediaLoad("next".into()), Action::Press(Key::Enter)]);
        assert_eq!(two.steps[1].actions[1], Action::Field(2, Arg::Var("PW".into())));
        assert_eq!(two.end, End::Exit(Class::Guest, None));
    }

    #[test]
    fn end_exit_may_name_the_text_of_the_stop() {
        let end = |line: &str| parse(&PACK.replace("  end exit GUEST\n", &format!("  {line}\n"))).map(|p| p.phases[1].end.clone());
        assert_eq!(end("end exit GUEST"), Ok(End::Exit(Class::Guest, None)));
        assert_eq!(end("end exit GUEST \"GUEST TERMINATED\""), Ok(End::Exit(Class::Guest, Some("GUEST TERMINATED".into()))));
        assert_eq!(end("end exit emulator \"NOT MODELLED\"  # a note"), Ok(End::Exit(Class::Emulator, Some("NOT MODELLED".into()))));
        assert!(end("end exit GUEST \"\"").unwrap_err().message.contains("an empty text names no stop"));
        assert!(end("end exit GUEST TERMINATED").unwrap_err().message.contains("quoted text"));
        assert!(end("end exit GUEST \"A\" \"B\"").is_err());
        // `end stop` takes no text
        assert!(end("end stop OPERATOR \"SIGINT\"").is_err());
    }

    #[test]
    fn a_phase_can_carry_on_in_the_run_the_one_before_it_left_going() {
        let p = parse("release X\nphase 1\n boot D M\n step \"a\"\n end continue\nphase 2\n boot continue\n step \"b\"\n end exit GUEST\n").unwrap();
        assert_eq!((&p.phases[0].end, &p.phases[1].start), (&End::Continue, &Start::Continue { line: 7 }));
    }

    #[test]
    fn the_media_a_phase_uses_and_the_ports_a_pack_fixes_are_named() {
        let p = parse(PACK).unwrap();
        assert_eq!(p.media_used(&[1]), ["disc"]);
        assert_eq!(p.media_used(&[1, 2]), ["disc", "next"]);
        assert!(p.fixed_ports(), "--station 0.0=3179-2:9501");
        let q = parse("release X\nmachine --station 1.0=3179-2 --printer 3.0\nphase 1\n boot D M\n step \"a\"\n end stop OPERATOR").unwrap();
        assert!(!q.fixed_ports());
        assert_eq!(locate(Some("https://host/x/ "), "V9 Dir/A.iso").unwrap(), "https://host/x/V9 Dir/A.iso");
        assert_eq!(locate(None, "/abs/a.iso").unwrap(), "/abs/a.iso");
        assert!(locate(None, "a.iso").is_err());
    }

    #[test]
    fn values_from_the_environment_must_be_set() {
        let p = parse(PACK).unwrap();
        let v = p.resolve(|k| (k == "QA_PW").then(|| "pw".to_string())).unwrap();
        assert_eq!((v["PW"].as_str(), v["USER"].as_str()), ("pw", "OPERATOR"));
        assert!(p.resolve(|_| None).unwrap_err().contains("QA_PW"));
    }

    #[test]
    fn a_mistake_names_its_line() {
        let cases = [
            ("release X\nphase 1\n boot D M\n step \"a\"\n key enterr\n end stop OPERATOR", 5, "no key"),
            ("release X\nphase 1\n boot D M nodisc\n step \"a\"\n end stop OPERATOR", 3, "no medium"),
            ("release X\nphase 1\n boot D M\n step \"a\"\n field 1 $NOPE\n end stop OPERATOR", 4, "no value"),
            ("release X\nphase 1\n boot D M\n step \"a\"\n fail src \"x\"\n end stop OPERATOR", 5, "before the phase's first step"),
            ("release X\nphase 1\n boot D M\n step \"a\n end stop OPERATOR", 4, "no closing quote"),
            ("release X\nphase 1\n boot D M\n step \"a\"\n end stop OPERATOR\n step \"b\"", 6, "has ended"),
            ("release X\nphase 1\n boot D M\n step \"a\"\n end stop OPERATOR\nphase 2\n from nothing\n boot D M\n step \"a\"\n end stop OPERATOR", 6, "no earlier phase keeps"),
            ("release X\nphase 1\n step \"a\"\n end stop OPERATOR", 2, "no boot line"),
            ("release X\nphase 1\n boot D M\n step \"a\" 5x\n end stop OPERATOR", 4, "not a duration"),
            ("release X\nstation 3477-FC\nphase 1\n boot D M\n step \"a\"\n end stop OPERATOR", 2, "on the machine line"),
            ("release X\nphase 1\n boot continue\n step \"a\"\n end stop OPERATOR", 3, "it is the first phase"),
            ("release X\nphase 1\n boot D M\n step \"a\"\n end stop OPERATOR\nphase 2\n boot continue\n end exit GUEST", 7, "phase 1 ends the run"),
            ("release X\nphase 1\n boot D M\n step \"a\"\n end continue", 2, "no phase after it continues"),
            ("release X\nphase 1\n boot D M\n step \"a\"\n end continue\n keep k", 6, "is not kept"),
            ("release X\nphase 1\n boot D M\n step \"a\"\n end stop OPERATOR\n keep k\nphase 2\n boot D M\n step \"a\"\n end continue\nphase 3\n from k\n boot continue\n end exit GUEST", 13, "starts from no kept disk"),
        ];
        for (src, line, says) in cases {
            let e = parse(src).unwrap_err();
            assert_eq!(e.line, line, "{src}: {e}");
            assert!(e.message.contains(says), "{src}: {e}");
        }
    }

    /// A pack's first phase may start from a disk another pack kept: the run names it with
    /// --from, and there is no earlier phase to keep it.
    #[test]
    fn a_first_phase_may_start_from_another_packs_keep() {
        let p = parse("release X\nphase 1\n from os\n boot A M\n step \"a\"\n end stop OPERATOR").unwrap();
        assert_eq!(p.phases[0].from.as_deref(), Some("os"));
    }

    /// `keep` replaces the directory its name leads to, so a name is one directory in the run's
    /// `kept/` and never a path out of it (or `kept/` itself), in either host's spelling.
    #[test]
    fn a_kept_disks_name_is_one_directory() {
        let keep = |k: &str| parse(&format!("release X\nphase 1\n boot A M\n step \"a\"\n end stop OPERATOR\n keep {k}"));
        let from = |k: &str| parse(&format!("release X\nphase 1\n from {k}\n boot A M\n step \"a\"\n end stop OPERATOR"));
        for bad in ["..", "../..", ".", "...", "/abs/dir", "a/b", "a/", "./a", r"..\..", r"\abs", "C:", r"C:\dir"] {
            for (got, line) in [(keep(bad), 6), (from(bad), 3)] {
                let e = got.unwrap_err();
                assert_eq!(e.line, line, "{bad}: {e}");
                assert!(e.message.contains("one directory's name"), "{bad}: {e}");
            }
        }
        for good in ["os", "v4r4-m1.2", "..os", ".os"] {
            assert_eq!(keep(good).unwrap().phases[0].keep.as_deref(), Some(good));
            assert_eq!(from(good).unwrap().phases[0].from.as_deref(), Some(good));
        }
    }

    /// A medium in the machine: `media load` takes it; the disc a run starts with, the machine
    /// line and a magazine position do not; its path stays under the machine's directory.
    #[test]
    fn a_medium_in_the_machine_is_loaded_and_nothing_else() {
        let tail = "\n step \"a\"\n  media load m\n end stop OPERATOR";
        let p = parse(&format!("release X\nmedia d = \"d.tap\"\nmedia m = in machine \"storage/model-unique-lic.tap\"\nphase 1\n boot D M d{tail}")).unwrap();
        assert_eq!(p.medium("m").unwrap().in_machine(), Some("storage/model-unique-lic.tap"));
        assert_eq!(p.medium("d").unwrap().in_machine(), None);
        assert_eq!(p.media_used(&[1]), ["d", "m"]);
        let e = parse(&format!("release X\nmedia m = in machine \"storage/x.tap\"\nphase 1\n boot D M m{tail}")).unwrap_err();
        assert!(e.message.contains("is in the machine (storage/x.tap)") && e.message.contains("media load m"), "{e}");
        let e = parse(&format!("release X\nmedia d = \"d.tap\"\nmedia m = in machine \"storage/x.tap\"\nmachine --factory-from $m\nphase 1\n boot D M d{tail}")).unwrap_err();
        assert!(e.message.contains("the machine line cannot name it"), "{e}");
        let e = parse("release X\nmedia m = in machine \"storage/x.tap\"\nphase 1\n boot D M\n step \"a\"\n  media diskette M1 m\n end stop OPERATOR").unwrap_err();
        assert!(e.message.contains("a diskette is a medium the pack brings"), "{e}");
        for bad in ["/etc/x.tap", "../x.tap", "storage/../../x.tap", "http://h/x.tap", ""] {
            let e = parse(&format!("release X\nmedia d = \"d.tap\"\nmedia m = in machine \"{bad}\"\nphase 1\n boot D M d{tail}")).unwrap_err();
            assert!(e.message.contains("under the machine's directory"), "{bad}: {e}");
        }
        let e = parse(&format!("release X\nmedia d = \"d.tap\"\nmedia m = in store \"x\"\nphase 1\n boot D M d{tail}")).unwrap_err();
        assert!(e.message.contains("in machine"), "{e}");
    }

    #[test]
    fn matchers_read_the_screen_and_srcs_read_events() {
        let rows: Vec<String> = ["  Title here", "", "", "bottom line"].iter().map(|s| s.to_string()).collect();
        assert!(Matcher::Title("Title".into()).on_screen(&rows));
        assert!(!Matcher::Title("bottom".into()).on_screen(&rows));
        assert!(Matcher::Row(4, "bottom".into()).on_screen(&rows));
        assert!(!Matcher::Row(9, "bottom".into()).on_screen(&rows));
        assert!(!Matcher::Src("*".into()).on_screen(&rows));
        assert!(Matcher::Src("A6??50*".into()).on_event(Some("A6005008"), None));
        assert!(!Matcher::Src("A6*".into()).on_event(Some("C6004031"), None));
        assert!(Matcher::Not(Box::new(Matcher::Src("B9*".into()))).on_event(Some("C6004031"), None));
        assert!(!Matcher::Not(Box::new(Matcher::Text("x".into()))).on_event(Some("C6004031"), None));
        assert!(Matcher::Ipl(2).on_event(None, Some(2)) && !Matcher::Ipl(2).on_event(None, Some(1)));
        assert!(!Matcher::Ipl(2).on_screen(&rows));
    }

    #[test]
    fn the_media_a_run_uses_count_the_plugin_disc_and_the_start_actions() {
        let p = parse("release X\nmedia d = \"d.iso\"\nmedia e = \"e.iso\"\nmedia f = \"f.iso\"\nphase 1\n boot plugin d\n start media load e; panel power on\n step \"a\"\n  media load f; key enter\n end standby").unwrap();
        assert_eq!(p.media_used(&[1]), ["d", "e", "f"]);
    }

    /// A System/38's magazines and I/O slots are changed in the run by name, or emptied; the
    /// medium counts as one the run uses; a place that is none is refused.  A plugin phase sets
    /// the magazine before its run, as a boot does.
    /// The media the runner builds: the installation diskette from a named medium, a text
    /// reel and a blank cartridge in a named container, a blank diskette in a named format;
    /// anything else is refused.
    #[test]
    fn built_media_name_their_source_or_their_container() {
        let p = parse("release X\nmedia t = \"t.tap\"\nmedia a = built from t\nmedia x = built text-tape aws\nmedia b = built blank tap\nmedia d = built blank-diskette 2d-1k\nphase 1\n diskette S1 d\n boot 50 x\n step \"a\"\n  media load b; media load a\n end stop OPERATOR").unwrap();
        assert_eq!(p.medium("a").unwrap().built, Some(Built::From("t".into())));
        assert_eq!((p.medium("a").unwrap().built_from(), p.medium("x").unwrap().built_from()), (Some("t"), None));
        assert_eq!(p.medium("x").unwrap().built, Some(Built::TextTape("aws".into())));
        assert_eq!(p.medium("b").unwrap().built, Some(Built::Blank("tap".into())));
        assert_eq!(p.medium("d").unwrap().built, Some(Built::BlankDiskette(solstice_formats::imd::Format::TwoD1K)));
        assert_eq!(p.media_used(&[1]), ["a", "b", "d", "t", "x"], "a built-from medium brings its source");
        let e = parse("release X\nmedia d = built blank-diskette 2d-2k\nphase 1\n boot 50 d\n step \"a\"\n end stop OPERATOR").unwrap_err();
        assert!(e.message.contains("1, 2d-256, 2d-512 or 2d-1k, not \"2d-2k\""), "{e}");
        let e = parse("release X\nmedia x = built text-tape het\nphase 1\n boot 50 x\n step \"a\"\n end stop OPERATOR").unwrap_err();
        assert!(e.message.contains("aws (AWSTAPE) or tap (SIMH), not \"het\""), "{e}");
        let e = parse("release X\nmedia x = built reel aws\nphase 1\n boot 50 x\n step \"a\"\n end stop OPERATOR").unwrap_err();
        assert!(e.message.contains("not built reel"), "{e}");
        let e = parse("release X\nmedia x = built text-tape aws\nmedia a = built from x\nphase 1\n boot 50 a\n step \"a\"\n end stop OPERATOR").unwrap_err();
        assert!(e.message.contains("which is itself built"), "{e}");
    }

    #[test]
    fn a_system_38_magazine_is_changed_in_the_run() {
        let p = parse("release X\nmedia m = \"M1\"\nmedia t = \"t.tap\"\nphase 1\n diskette M1.1 m\n boot plugin\n start panel switches 20M; panel power on\n step \"a\"\n  media diskette M1 m; media diskette S2 out; media load t\n end stop OPERATOR").unwrap();
        assert_eq!(p.phases[0].steps[0].actions[..2], [Action::MediaDiskette("M1".into(), Some("m".into())), Action::MediaDiskette("S2".into(), None)]);
        assert_eq!(p.media_used(&[1]), ["m", "t"]);
        let e = parse("release X\nmedia m = \"M1\"\nphase 1\n boot 20M\n step \"a\"\n  media diskette M3 m\n end stop OPERATOR").unwrap_err();
        assert!(e.message.contains("M1, M2 (the magazines), M1.1-M1.10 and M2.1-M2.10 (their slots), S1, S2 or S3"), "{e}");
        let e = parse("release X\nphase 1\n boot 20M\n step \"a\"\n  media diskette M1 none\n end stop OPERATOR").unwrap_err();
        assert!(e.message.contains("none"), "{e}");
    }

    /// Only a medium loaded into a whole magazine, and nowhere else, may be a directory of
    /// diskettes: the check before the run takes one there.
    #[test]
    fn a_magazine_medium_alone_may_be_a_directory() {
        let p = parse("release X\nmedia m = \"M1\"\nmedia n = \"M2\"\nmedia d = \"d.imd\"\nmedia both = \"B\"\nphase 1\n diskette M1 m\n diskette M2.3 d\n diskette M2 both\n boot plugin\n start panel switches 20M; panel power on\n step \"a\"\n  media diskette M2 n; media diskette S1 both\n end stop OPERATOR").unwrap();
        assert_eq!(p.magazine_media(&[1]), ["m", "n"], "a slot's medium and one loaded into a slot too are files");
        assert!(p.magazine_media(&[2]).is_empty(), "only the phases wanted");
    }

    #[test]
    fn a_diskette_line_names_a_magazine_a_slot_or_an_io_slot() {
        let p = parse("release X\nmedia m = \"M1\"\nmedia d = \"d.imd\"\nphase 1\n diskette all out\n diskette M1 m\n diskette M2.3 d\n diskette S1 d\n diskette M2 out\n boot 20M\n step \"a\"\n end stop OPERATOR").unwrap();
        assert_eq!(
            p.phases[0].diskettes,
            [Slot::EjectAll, Slot::Load(Location::M1, "m".into()), Slot::Load(Location::InMagazine(13), "d".into()), Slot::Load(Location::Slot(1), "d".into()), Slot::Eject(Location::M2)]
        );
        let e = parse("release X\nmedia m = \"M1\"\nphase 1\n diskette M3 m\n boot 20M\n step \"a\"\n end stop OPERATOR").unwrap_err();
        assert!(e.message.contains("M1 and M2 (the magazines)"), "{e}");
    }

    /// `drives N` makes a System/38's 62PC drives new; `drives N 9332` a 9332 model 400 with
    /// them, `drives N 9335` a 9335 model B01, `drives N 3370` a 3370 model 1.
    #[test]
    fn a_system_38s_drives_may_take_a_9332() {
        let pack = |drives: &str| parse(&format!("release X\n{drives}\nphase 1\n boot 20M\n step \"a\"\n end stop OPERATOR"));
        let p = pack("drives 1 9332").unwrap();
        assert_eq!((p.drives, p.dfc), (Some(1), Some("9332")));
        let p = pack("drives 1 9335").unwrap();
        assert_eq!((p.drives, p.dfc), (Some(1), Some("9335")));
        let p = pack("drives 2").unwrap();
        assert_eq!((p.drives, p.dfc), (Some(2), None));
        let p = pack("drives 1 3370 2").unwrap();
        assert_eq!((p.drives, p.dfc, p.dfc_units), (Some(1), Some("3370"), 2));
        assert!(pack("drives 1 3370 9").is_err(), "strings 1 and 2: eight 3370s");
        let p = pack("drives 1 3370-2 4").unwrap();
        assert_eq!((p.dfc, p.dfc_units), (Some("3370-2"), 4));
        assert!(pack("drives 1 3370-2 9").is_err());
        assert!(pack("drives 1 3350").is_err(), "only the 9332, the 9335 and the 3370");
        assert!(pack("drives 1 9332 9335").is_err(), "one of them");
        let p = pack("drives 6 9332").unwrap();
        assert_eq!((p.drives, p.dfc), (Some(6), Some("9332")));
        assert!(pack("drives 7").is_err(), "six 62PCs at most");
        let p = pack("drives 1 9335 8").unwrap();
        assert_eq!((p.drives, p.dfc, p.dfc_units), (Some(1), Some("9335"), 8));
        assert_eq!(pack("drives 2 9332").unwrap().dfc_units, 1);
        assert_eq!(pack("drives 6 9335 16").unwrap().dfc_units, 16);
        assert!(pack("drives 1 9335 17").is_err(), "four strings: sixteen units");
        assert!(pack("drives 0").is_err());
    }

    #[test]
    fn a_machine_standing_by_is_driven_from_the_panel() {
        let p = parse("release X\nmedia d = \"d.iso\"\nphase 1\n boot plugin d\n start panel keylock M; panel ipl-type D; sleep 1s; panel power on\n step ipl 1\n end standby\n keep one\nphase 2\n boot continue\n start panel keylock N; panel power on\n step ipl 2\n end standby").unwrap();
        assert_eq!(p.phases[0].start, Start::Plugin { disc: Some("d".into()), line: 4 });
        assert_eq!(p.phases[0].start_actions.len(), 4);
        assert_eq!((&p.phases[0].end, p.phases[0].keep.as_deref()), (&End::Standby, Some("one")));
        assert_eq!(p.phases[1].start, Start::Continue { line: 10 });
        assert_eq!(p.phases[1].start_actions[0], Action::Panel(vec!["keylock".into(), "N".into()]));
        let e = parse("release X\nphase 1\n boot plugin\n start key enter\n step \"a\"\n end standby").unwrap_err();
        assert!(e.message.contains("only panel, media and sleep"), "{e}");
        let e = parse("release X\nphase 1\n boot A N\n start panel power on\n step \"a\"\n end exit GUEST").unwrap_err();
        assert!(e.message.contains("standing by"), "{e}");
        let e = parse("release X\nphase 1\n boot A N\n step \"a\"\n end exit GUEST\nphase 2\n boot continue\n step \"b\"\n end exit GUEST").unwrap_err();
        assert!(e.message.contains("ends the run"), "{e}");
    }

    #[test]
    fn an_expect_reads_as_written() {
        let p = parse("release X\nphase 1\n boot A N\n step \"Jobs\"\n  expect time within 10s; sleep 30s; key f5\n step \"Again\"\n  expect time row 2 within 5s; key f3\n end exit GUEST").unwrap();
        assert_eq!(p.phases[0].steps[0].actions[0], Action::Expect(Expect::Time { row: None, within: Duration::from_secs(10) }));
        assert_eq!(p.phases[0].steps[1].actions[0], Action::Expect(Expect::Time { row: Some(2), within: Duration::from_secs(5) }));
        let p = parse("release X\nphase 1\n boot A N\n step \"Report\"\n  expect screen not \"B600FDC0\" and title \"Log Analysis\"; key f3\n end exit GUEST").unwrap();
        assert_eq!(p.phases[0].steps[0].actions[0], Action::Expect(Expect::Screen(Matcher::All(vec![Matcher::Not(Box::new(Matcher::Text("B600FDC0".into()))), Matcher::Title("Log Analysis".into())]))));
        let bad = parse("release X\nphase 1\n boot A N\n step \"Report\"\n  expect screen src \"B6*\"\n end exit GUEST").unwrap_err();
        assert!(bad.line == 5 && bad.message.contains("not an event"), "{bad}");
        let p = parse("release X\nphase 1\n boot 50\n step \"Done\"\n  expect file \"printers/30-31/000001.txt\" \"END OF LISTING\"\n end stop OPERATOR").unwrap();
        assert_eq!(p.phases[0].steps[0].actions[0], Action::Expect(Expect::File("printers/30-31/000001.txt".into(), Matcher::Text("END OF LISTING".into()))));
        for wrong in ["expect time 10s", "expect clock within 10s", "time within 10s", "expect screen", "expect file \"/etc/passwd\" \"root\"", "expect file \"../x\" \"a\"", "expect file \"a.txt\""] {
            let bad = parse(&format!("release X\nphase 1\n boot A N\n step \"Jobs\"\n  {wrong}\n end exit GUEST")).unwrap_err();
            assert_eq!(bad.line, 5, "{wrong}: {bad}");
        }
    }

    #[test]
    fn durations_read_as_written() {
        assert_eq!(parse_duration("90s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("1h30m"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("10"), None);
        assert_eq!(parse_duration("0m"), None);
    }
    #[test]
    fn a_displays_part_is_read_beside_the_consoles_and_two_files_can_be_compared() {
        let text = r#"release V1R1
display d2 2.1.0
display d3 2.2.6
phase 1 "together"
  boot B N
  on "Display Messages" key enter
  step "Sign On"
    field 1 "QSECOFR"; key enter
  with d2
    on "Work with" key f3
    step "Sign On"
      field 1 "QSECOFR"; key enter
    step "===>" 5m
      fill "===>" "DLYJOB DLY(10)"; key enter
  with d3
    step "Sign On"
  with console
  step "===>"
    expect same "printers/2.0.1/000002.txt" "printers/2.1.1/000002.txt"
  end exit GUEST
"#;
        let p = parse(text).unwrap();
        assert_eq!(p.displays, vec![("d2".to_string(), "2.1.0".to_string()), ("d3".to_string(), "2.2.6".to_string())]);
        let ph = &p.phases[0];
        assert_eq!(ph.steps.len(), 2, "the console's steps on either side of the displays' parts");
        assert_eq!(ph.steps[1].actions[0], Action::Expect(Expect::Same("printers/2.0.1/000002.txt".into(), "printers/2.1.1/000002.txt".into())));
        assert_eq!(ph.rules.len(), 1, "the console's rule");
        assert_eq!(ph.besides.len(), 2);
        assert_eq!((ph.besides[0].name.as_str(), ph.besides[0].steps.len(), ph.besides[0].rules.len()), ("d2", 2, 1));
        assert_eq!((ph.besides[1].name.as_str(), ph.besides[1].steps.len()), ("d3", 1));
        for (wrong, line, why) in [
            ("with d9\n    step \"x\"", 5, "no display line"),
            ("with d2\n    budget 5m", 6, "not a display's"),
            ("with d2\n    on \"x\" key f3", 5, "no step"),
        ] {
            let src = format!("release X\ndisplay d2 2.1.0\nphase 1\n  boot B N\n  {wrong}\n  end exit GUEST\n");
            let e = parse(&src).unwrap_err();
            assert!(e.line == line && e.message.contains(why), "{wrong}: {e}");
        }
        assert!(parse("release X\ndisplay console 2.0.0\nphase 1\n boot B N\n end exit GUEST").unwrap_err().message.contains("the console is the machine's"));
        assert!(parse("release X\ndisplay d2 2.1\nphase 1\n boot B N\n end exit GUEST").unwrap_err().message.contains("C.P.A"));
    }
    #[test]
    fn a_display_part_that_could_only_fail_at_run_time_is_refused_by_the_check() {
        let pack = |display: &str, with: &str, console: &str| {
            let src = format!("release V1R1\nmachine --own-code --station 2.0.0=3179-2:1 --station 2.0.3=3179-2:2 --printer 2.0.1=5225-1\n{display}\nphase 1\n boot B N\n step \"a\"\n{console}\n with d2\n step \"b\"\n{with}\n end stop OPERATOR");
            parse(&src).map(|_| ()).map_err(|e| e.message)
        };
        assert_eq!(pack("display d2 2.0.3", "  key enter", "  await d2"), Ok(()));
        for (display, with, console, why) in [
            ("display d2 2.0.1", "", "", "a printer"),
            ("display d2 2.5.5", "", "", "declares no display there"),
            ("display d2 2.0.0", "", "", "is the console"),
            ("display d2 2.0.3", "  media eject", "", "the console's part works the machine"),
            ("display d2 2.0.3", "  panel power off", "", "the console's part works the machine"),
            ("display d2 2.0.3", "  stop", "", "the console's part works the machine"),
            ("display d2 2.0.3", "  key pa1", "", "no PA keys"),
            ("display d2 2.0.3", "  await d2", "", "does not wait for itself"),
            ("display d2 2.0.3", "", "  await d9", "no part of a display d9"),
        ] {
            let e = pack(display, with, console).unwrap_err();
            assert!(e.contains(why), "{display} / {with} / {console}: {e}");
        }
    }

}
