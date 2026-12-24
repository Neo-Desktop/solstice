//! The front panel in a terminal: `solstice panel DIR` draws a running machine's panel
//! with ANSI escapes, from the wire it serves on its control port (named in `control.port`, in the
//! session `DIR/sessions/current` names).
//!
//! The glass, top to bottom: function 11, the system reference code, on a row of 7-segment
//! digits -- the lit segments bright, the unlit ones faintly there -- with the step it was posted
//! at and the postings counted, and functions 12-19 beneath when the service processor was
//! handed them; the ACTIVITY meters, one ten-lamp bar per declared metric with a full scale
//! (the operation lamp that blinks, the peak-hold lamp, the rate and the full scale), and the
//! cells for the rest; the MACHINE, one row per chassis fact the wire has sent, with its lamp;
//! and in the rows the glass leaves free, the OPERATOR LOG, read from the `operator.log` of the
//! session `DIR/sessions/current` names as it is written (a new session's log starts it again),
//! its end followed until it is scrolled.
//! The keys are on the last line:
//!
//! ```text
//!     l   load a disc (a path is asked for)    -> media.request in the session, applied by the run
//!     e   eject the disc
//!     t   load a tape cartridge (a path)       (on a machine with a tape unit)
//!     u   unload the cartridge
//!   Tab   in either path, complete what is typed, as a shell does; the path opens as the
//!         disc (the cartridge) in the drive, or the one an empty drive last held; Ctrl-W drops
//!         its last name, Ctrl-U clears it
//!     p   the control panel: k turns the keylock (m n a s), t selects the IPL type the next
//!         IPL takes (a b d; function 02), i starts an IPL (function 03, asks first): the
//!         processor stops where it stands, with no shutdown, and the machine IPLs again;
//!         manual mode only
//!     s   stop the run (asks first)            -> SIGINT to the run's pid, its own clean stop
//!
//! A System/38's operator/service panel has its own controls in place of the disc's and the
//! AS/400 control panel's: `[` and `]` turn the left rotary switch a position back and on, `{`
//! and `}` the right one, `m` flips the maintenance mode switch, `a` the Auto-IMPL switch, `l` presses Load (asking first
//! when the left switch selects an IMPL: the processor stops where it stands; or Enable with the
//! right switch at Force Pwr Off: the power is removed), `p` is Power On from standby (power
//! off, asked first, while it runs), and `d` shows the diskette drive, where the arrows choose a
//! place and Enter a file for it (`diskettes`).
//!   ↑ ↓   scroll the operator log a line (Page Up and Page Down a page); End follows its end
//!         again
//!     /   search the operator log back for what is typed (case not regarded; empty repeats the
//!         last search); n searches back again, N forward; Esc clears the search
//!     q   quit the panel; the run is untouched (Ctrl-C too)
//! ```
//!
//! `solstice boot` and `solstice plugin` in a terminal draw this panel themselves ([`Host`]): the
//! process is the machine, the terminal its panel, and the operator log goes only to its file.
//! There `q` stops the machine (it asks first, unless the machine stands by with no power) and
//! leaves once the run has written its STOP block; a run that ends by itself leaves its last frame up until `q`.
//!
//! The panel may be opened before the machine: with no port it says so and tries again every
//! second.  When the run ends the last frame stays, ENDED, the meters falling to zero, until `q`.
//! The terminal is the panel's while it runs (the alternate screen, the cursor hidden, the
//! keyboard raw) and is given back on every way out: `q`, a signal, the end of the wire, an
//! error, a panic.
//!
//! [`render`] is the frame as a pure function of the [`Screen`] and the terminal's size, so it is
//! tested without a terminal.  Not a terminal, or `--once`: one frame as plain text, after a
//! second of the wire, for a script or an ssh command.  It fits 80x24 and uses more room when the
//! terminal has it: larger digits, wider lamps, longer paths.  Colour is 256-colour, or 16 where
//! the terminal says no more; none with `NO_COLOR` set or `TERM=dumb`.

mod diskettes;

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::Write;
use std::path::{is_separator, Path, PathBuf, MAIN_SEPARATOR, MAIN_SEPARATOR_STR};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::config::{IplType, Keylock};
use crate::control::{Ask, Client, Message, Reply};
use crate::media::{PanelFunction, PanelRequest, Unit};
use crate::sys::{self, Termios, Tty};
use crate::viewer::{commas, fmt_total, fmt_value, Fact, Kind, Readout, MAX_CELLS, PRINTER_BAR};

/// Seconds of the wire `--once` reads before it draws.
pub const SETTLE: f64 = 1.0;
/// Seconds between attempts to attach while no run serves the panel.
pub const RETRY: f64 = 1.0;
/// Seconds a note stays bright.
const NOTE_BRIGHT: f64 = 4.0;

// ---- the paint ------------------------------------------------------------------------------

/// How many colours the terminal takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colour {
    None,
    Ansi16,
    Ansi256,
}

/// What a piece of the glass is drawn in: the VFD's phosphor and its labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ink {
    /// A lit segment or lamp.
    Lit,
    /// The peak-hold lamp: lit, dimmer.
    Peak,
    /// An unlit segment or lamp, faintly there.
    Ghost,
    /// A lit dot of a dot-matrix character: a lamp's ink at four fifths.
    Dot,
    /// Half a cell lit over half unlit: a lit dot's ink on the unlit one's colour.
    DotOnGhost,
    Label,
    Bold,
    Dim,
    /// The run's state while the processor has power: reverse image, bright.
    Badge,
    /// The run's state in standby or stopped: reverse image, the labels' colour.
    BadgeDim,
}

/// How a frame is painted: the colours, whether lines are padded to the width (a screen) or
/// trimmed (plain text), and whether the glyphs are ASCII only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paint {
    pub colour: Colour,
    pub pad: bool,
    pub ascii: bool,
}

impl Paint {
    /// Plain text: no escapes, no padding.
    pub fn plain(ascii: bool) -> Paint {
        Paint { colour: Colour::None, pad: false, ascii }
    }

    /// The terminal's, as the host judges it from the environment `get` reads
    /// (`solstice_host::term::abilities_from`): `NO_COLOR` none, always.
    pub fn from_env(get: &dyn Fn(&str) -> Option<String>) -> Paint {
        use solstice_host::term::Colours;
        let a = solstice_host::term::abilities_from(get);
        let colour = match a.colours {
            Colours::None => Colour::None,
            Colours::Ansi16 => Colour::Ansi16,
            Colours::Ansi256 => Colour::Ansi256,
        };
        Paint { colour, pad: true, ascii: !a.unicode }
    }

    fn sgr(&self, ink: Ink) -> String {
        let code = match (self.colour, ink) {
            (Colour::None, _) => return String::new(),
            (Colour::Ansi256, Ink::Lit) => "1;38;5;159",
            (Colour::Ansi256, Ink::Peak) => "38;5;66",
            (Colour::Ansi256, Ink::Ghost) => "38;5;235",
            (Colour::Ansi256, Ink::Dot) => "38;5;116",
            (Colour::Ansi256, Ink::DotOnGhost) => "38;5;116;48;5;235",
            (Colour::Ansi256, Ink::Label) => "38;5;30",
            (Colour::Ansi256, Ink::Bold) => "1;38;5;30",
            (Colour::Ansi256, Ink::Dim) => "38;5;23",
            (Colour::Ansi256, Ink::Badge) => "1;7;38;5;159",
            (Colour::Ansi256, Ink::BadgeDim) => "1;7;38;5;30",
            (Colour::Ansi16, Ink::Lit) => "1;96",
            (Colour::Ansi16, Ink::Peak) => "36",
            (Colour::Ansi16, Ink::Ghost) => "90",
            (Colour::Ansi16, Ink::Dot) => "96",
            (Colour::Ansi16, Ink::DotOnGhost) => "96;100",
            (Colour::Ansi16, Ink::Label) => "36",
            (Colour::Ansi16, Ink::Bold) => "1;36",
            (Colour::Ansi16, Ink::Dim) => "2;36",
            (Colour::Ansi16, Ink::Badge) => "1;7;96",
            (Colour::Ansi16, Ink::BadgeDim) => "7;36",
        };
        let glass = if self.colour == Colour::Ansi256 { "48;5;232" } else { "40" };
        format!("\x1b[0;{glass};{code}m")
    }
}

/// One row of the glass: runs of text, each in its ink.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Line(Vec<(Ink, String)>);

impl Line {
    fn of(ink: Ink, text: &str) -> Line {
        Line(vec![(ink, text.to_string())])
    }

    fn then(mut self, ink: Ink, text: &str) -> Line {
        self.0.push((ink, text.to_string()));
        self
    }

    fn then_all(mut self, other: Line) -> Line {
        self.0.extend(other.0);
        self
    }

    fn width(&self) -> usize {
        self.0.iter().map(|(_, t)| t.chars().count()).sum()
    }

    /// `left`, and `right` against the right edge of `w` columns (after at least two spaces).
    fn spread(left: Line, right: Line, w: usize) -> Line {
        let (lw, rw) = (left.width(), right.width());
        let mut out = left;
        if rw != 0 && lw + 2 + rw <= w {
            out.0.push((Ink::Dim, " ".repeat(w - lw - rw)));
            out.0.extend(right.0);
        }
        out
    }

    /// The line as the terminal takes it: `w` columns at most, in its inks.
    fn paint(&self, w: usize, p: &Paint) -> String {
        let mut out = String::new();
        let mut used = 0;
        for (ink, text) in &self.0 {
            if used >= w {
                break;
            }
            let take: String = text.chars().take(w - used).collect();
            used += take.chars().count();
            out.push_str(&p.sgr(*ink));
            out.push_str(&take);
        }
        if p.pad && used < w {
            out.push_str(&p.sgr(Ink::Dim));
            out.push_str(&" ".repeat(w - used));
        }
        if p.colour != Colour::None {
            out.push_str("\x1b[0m");
        } else if !p.pad {
            out.truncate(out.trim_end().len());
        }
        out
    }
}

/// `text` right-aligned in `n` columns.
fn right(text: &str, n: usize) -> String {
    format!("{text:>n$}")
}

/// `text` cut to `n` columns and left-aligned in them.
fn left(text: &str, n: usize) -> String {
    let cut: String = text.chars().take(n).collect();
    format!("{cut:<n$}")
}

// ---- the dot-matrix characters --------------------------------------------------------------

/// The 5 x 7 dot patterns of the characters the glass shows: the hexadecimal digits of a
/// reference code, the IPL types and the keylock's positions, and the dash of an empty code.
/// Any other character lights nothing.
pub fn dots(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
        '3' => [0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        '-' => [0, 0, 0, 0b11111, 0, 0, 0],
        _ => [0; 7],
    }
}

/// The glass's characters across the terminal: the reference code's eight, then the IPL type
/// and the keylock's position, each under its header ([`MATRIX_HEADER`]).  `(spaces before,
/// character)`.
fn matrix_row(code: &str, ipl_type: Option<char>, keylock: Option<char>) -> Vec<(usize, char)> {
    let mut row: Vec<(usize, char)> = code.chars().chain(std::iter::repeat(' ')).take(8).enumerate().map(|(i, c)| (if i == 0 { 0 } else { 2 }, c)).collect();
    row.push((6, ipl_type.unwrap_or(' ')));
    row.push((6, keylock.unwrap_or(' ')));
    row
}

/// The headers over [`matrix_row`]'s characters.
const MATRIX_HEADER: &str = "SYSTEM REFERENCE CODE                                     IPL TYPE   KEYSWITCH";

/// Characters as 5 x 7 dot matrices.  Each terminal cell is two dots, one over the other, in
/// the half-block glyphs a terminal draws itself: four lines, the dots square.  The lit dots
/// are in `Dot`, the unlit ones in `Ghost` (left out with no colour to show them faint).  In
/// ASCII a dot is a cell: seven lines of `#`.
fn dot_matrix(row: &[(usize, char)], p: &Paint) -> Vec<Line> {
    let plain = p.colour == Colour::None;
    let mut lines = vec![Line::default(); if p.ascii { 7 } else { 4 }];
    for (gap, c) in row {
        let pattern = dots(*c);
        let lit = |r: usize, col: usize| pattern.get(r).is_some_and(|bits| bits & (0b10000 >> col) != 0);
        for (r, line) in lines.iter_mut().enumerate() {
            if *gap != 0 {
                line.0.push((Ink::Dim, " ".repeat(*gap)));
            }
            for col in 0..5 {
                let piece = if p.ascii {
                    match (lit(r, col), plain) {
                        (true, _) => (Ink::Dot, "#"),
                        (false, true) => (Ink::Dim, " "),
                        (false, false) => (Ink::Ghost, "."),
                    }
                } else {
                    // the dot above and the dot below; the seventh row has none below
                    let (top, bottom, last) = (lit(2 * r, col), lit(2 * r + 1, col), 2 * r + 1 >= 7);
                    match (top, bottom, plain, last) {
                        (true, true, _, _) => (Ink::Dot, "█"),
                        (true, false, false, false) => (Ink::DotOnGhost, "▀"),
                        (true, false, _, _) => (Ink::Dot, "▀"),
                        (false, true, false, _) => (Ink::DotOnGhost, "▄"),
                        (false, true, true, _) => (Ink::Dot, "▄"),
                        (false, false, true, _) => (Ink::Dim, " "),
                        (false, false, false, true) => (Ink::Ghost, "▀"),
                        (false, false, false, false) => (Ink::Ghost, "█"),
                    }
                };
                line.0.push((piece.0, piece.1.to_string()));
            }
        }
    }
    lines
}

// ---- the screen -----------------------------------------------------------------------------

/// What the operator is being asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// A path for the drive (`optical` or `tape`), as typed so far.
    Load { unit: Unit, text: String },
    /// A decimal control-panel function number, submitted on Enter.
    CpFunction(String),
    /// Whether to stop the run.
    Stop,
    /// Whether to stop the run this process is, and leave when it has stopped.
    Quit,
    /// Whether to start an IPL (the control panel's function 03).
    Ipl,
    /// Whether to remove the processor's power (no shutdown).
    PowerOff,
    /// What to search the operator log back for, as typed so far.
    Search(String),
    /// Whether to press a System/38's Load with the left rotary switch at an IMPL.
    S38Load {
        /// The setting is Eject Diskette (left 8, right 0): no IMPL follows the stop.
        eject: bool,
    },
    /// Whether to press a System/38's Load with the left rotary switch at an IMPL and the right
    /// at C, the address regeneration asked for.
    S38Regenerate,
    /// Whether to press a System/38's Load with the rotary switches at Force Pwr Off.
    S38ForceOff,
}

/// Everything a frame is drawn from.
#[derive(Clone, Debug)]
pub struct Screen {
    pub readout: Readout,
    /// The wall clock the frame is drawn at.
    pub wall: f64,
    pub paint: Paint,
    /// The machine directory as the operator named it.
    pub machine: String,
    /// Why there is no wire yet (no run serves the panel), while there is none.
    pub waiting: Option<String>,
    /// The panel's own last word: a request made, or refused; and when.
    pub note: String,
    pub note_wall: f64,
    pub prompt: Option<Prompt>,
    /// What Tab found when it could not choose (the names just above the prompt), until the next key.
    pub choices: Vec<String>,
    /// This process is the run ([`Host`]): quitting stops the machine.
    pub hosted: bool,
    /// The operator asked to quit: leave once the run has ended.
    pub leaving: bool,
    /// The operator log, in the rows the glass leaves free.
    pub log: Log,
    /// The way to ask the run attached to (`None`: none is).
    pub control: Option<Client>,
    /// A System/38's diskette drive, while `d` shows it in place of the glass.
    picker: Option<diskettes::Picker>,
    /// The directory the drive's file list last loaded from: where the next one opens.
    diskette_dir: Option<PathBuf>,
    /// The disc and the cartridge each drive last held: what its prompt opens with while the
    /// drive is empty.
    last_loaded: [Option<String>; 2],
}

impl Screen {
    pub fn new(machine: &str, paint: Paint) -> Screen {
        Screen {
            readout: Readout::default(),
            wall: 0.0,
            paint,
            machine: machine.to_string(),
            waiting: None,
            note: String::new(),
            note_wall: 0.0,
            prompt: None,
            choices: Vec::new(),
            hosted: false,
            leaving: false,
            log: Log::default(),
            control: None,
            picker: None,
            diskette_dir: None,
            last_loaded: [None, None],
        }
    }

    pub fn say(&mut self, text: &str) {
        self.note = text.to_string();
        self.note_wall = self.wall;
    }

    /// Whether the machine declares a tape unit (the wire carries its fact).
    pub fn has_tape(&self) -> bool {
        self.readout.machine.get("tape").is_some()
    }

    /// The path of the disc (`optical`) or the cartridge (`tape`) in the drive, as its MACHINE
    /// row shows it: what the drive's prompt opens with.
    pub fn loaded(&self, unit: Unit) -> Option<&str> {
        match self.readout.machine.get(unit.name()) {
            Some(Fact::Optical { path, .. } | Fact::Tape { path, .. }) => path.as_deref(),
            _ => None,
        }
    }

    /// What the drive's prompt opens with: the path in the drive, or, the drive empty (ejected,
    /// or unloaded by the system), the one it last held -- the next medium is most often beside
    /// it.
    pub fn opens_with(&self, unit: Unit) -> &str {
        self.loaded(unit).or(self.last_loaded[usize::from(unit == Unit::Tape)].as_deref()).unwrap_or("")
    }
}

/// The lines of the frame and how readily each gives way when the terminal is short: 0 never,
/// the highest first.
type Rows = Vec<(u8, Line)>;

/// The rows, and where what the panel has to say begins (the operator log goes above it).
fn glass(s: &Screen, w: usize, big: bool) -> (Rows, usize) {
    let p = &s.paint;
    let r = &s.readout;
    let m = &r.meters;
    let now = m.clock(s.wall);
    let wide = w >= 100;
    let lamp = |on: bool| -> (Ink, &'static str) {
        match (on, p.ascii, p.colour == Colour::None) {
            (true, false, _) => (Ink::Lit, "●"),
            (true, true, _) => (Ink::Lit, "*"),
            (false, false, false) => (Ink::Ghost, "●"),
            (false, false, true) => (Ink::Dim, "○"),
            (false, true, _) => (Ink::Dim, "o"),
        }
    };
    let mut rows: Rows = Vec::new();

    // the title and the status
    let name = Path::new(&s.machine).file_name().map_or_else(|| s.machine.clone(), |n| n.to_string_lossy().to_string());
    let title = r.title().unwrap_or(name);
    let status = if s.waiting.is_some() { "NO RUN" } else { r.status.as_str() };
    let (head, built) = r.machine.version().unwrap_or(("solstice", None));
    rows.push((
        0,
        Line::spread(Line::of(Ink::Bold, head).then(Ink::Dim, "   ").then(Ink::Label, &title), Line::of(if r.live && !r.eof { Ink::Label } else { Ink::Dim }, status), w),
    ));
    // the processor's power, where it cannot be missed: the power lamp and the run's state;
    // and when the run's program was built
    if let (Some(state), Some(on)) = (r.machine.state(), r.machine.power_lamp(s.wall)) {
        let (ink, glyph) = lamp(on);
        let badge = if matches!(state, "booting" | "running") { Ink::Badge } else { Ink::BadgeDim };
        let power = Line::of(Ink::Dim, "  ").then(ink, glyph).then(Ink::Dim, " ").then(badge, &format!(" {} ", state.to_uppercase()));
        rows.push((0, Line::spread(power, Line::of(Ink::Dim, built.unwrap_or("")), w)));
    }
    rows.push((6, Line::default()));

    // a System/38: its operator/service panel, in place of the AS/400's reference code
    if let Some(Fact::S38(panel)) = r.machine.get("s38") {
        for line in s38_glass(panel, &lamp) {
            rows.push((0, line));
        }
    } else {
        // the reference code and where the control panel stands, the step, the postings,
        // functions 12-19
        let code = r.text.split_whitespace().last().unwrap_or("");
        let (keylock, ipl_type) = match r.machine.get("panel") {
            Some(Fact::Panel { keylock, ipl_type }) => (keylock.chars().next().map(|c| c.to_ascii_uppercase()), ipl_type.chars().next()),
            _ => (None, None),
        };
        if big {
            rows.push((0, Line::of(Ink::Dim, &format!("  {MATRIX_HEADER}"))));
            for line in dot_matrix(&matrix_row(code, ipl_type, keylock), p) {
                rows.push((0, Line::of(Ink::Dim, "  ").then_all(line)));
            }
        } else {
            // a short terminal: the same three, on one line
            let shown = |c: Option<char>| c.map_or("-".to_string(), |c| c.to_string());
            rows.push((
                0,
                Line::of(Ink::Dim, "  SRC ")
                    .then(Ink::Lit, code)
                    .then(Ink::Dim, "    IPL TYPE ")
                    .then(Ink::Lit, &shown(ipl_type))
                    .then(Ink::Dim, "    KEYSWITCH ")
                    .then(Ink::Lit, &shown(keylock)),
            ));
        }
        rows.push((6, Line::default()));
        let step = r.step.map_or_else(String::new, |n| format!("STEP {n}"));
        let postings = if r.count != 0 { format!("POSTINGS {}", r.count) } else { String::new() };
        rows.push((0, Line::spread(Line::of(Ink::Label, &format!("  {step}")), Line::of(Ink::Label, &postings), w)));
        let cls = format!("{}  {}", r.cls, r.poster).trim().to_string();
        if !cls.is_empty() {
            rows.push((5, Line::of(Ink::Dim, &format!("  {cls}"))));
        }
        if !r.extra.is_empty() {
            rows.push((2, Line::of(Ink::Label, &format!("  {}", r.extra))));
        }
    }

    // the activity meters
    let (bars, cells) = (m.bars(), m.cells());
    if !bars.is_empty() || !cells.is_empty() {
        rows.push((6, Line::default()));
        rows.push((4, Line::spread(Line::of(Ink::Bold, "ACTIVITY"), Line::of(Ink::Dim, "RATE / HIGHEST SEEN AT LED 10"), w)));
    }
    let pitch = if wide { 3 } else { 2 };
    for b in &bars {
        let (ink, glyph) = lamp(m.lamp(&b.key, now));
        let mut line = Line::of(Ink::Bold, &format!("  {} ", left(&b.label, 11))).then(ink, glyph).then(Ink::Dim, "  ");
        let (lit, peak) = (m.lit(&b.key), m.peak_led(&b.key));
        for j in 0..10 {
            let on = j < lit;
            let held = j + 1 == peak && peak > lit;
            let (ink, g) = match (on, held, p.ascii, p.colour == Colour::None) {
                (true, _, false, _) => (Ink::Lit, "█"),
                (true, _, true, _) => (Ink::Lit, "#"),
                (false, true, false, _) => (Ink::Peak, if p.colour == Colour::None { "▒" } else { "█" }),
                (false, true, true, _) => (Ink::Peak, "+"),
                (false, false, false, false) => (Ink::Ghost, "█"),
                (false, false, false, true) => (Ink::Dim, "·"),
                (false, false, true, _) => (Ink::Dim, "."),
            };
            line = line.then(ink, &g.repeat(pitch - 1)).then(Ink::Dim, " ");
        }
        let rate = if m.n != 0 { fmt_value(b, m.shown(&b.key)) } else { "--".to_string() };
        let fs = m.full_scale(&b.key).map_or_else(String::new, |v| fmt_value(b, v));
        line = line.then(Ink::Label, &right(&rate, 10));
        let scale = Line::of(Ink::Dim, &format!("  of {fs}"));
        // the printers' jobs and pages beside their bar: after the full scale when the row has
        // room, else in its place
        match (b.key == PRINTER_BAR).then(|| r.machine.printed()).flatten() {
            Some((jobs, pages)) => {
                let counts = Line::of(Ink::Dim, "   JOBS ").then(Ink::Label, &commas(jobs)).then(Ink::Dim, "   PAGES ").then(Ink::Label, &commas(pages));
                if line.width() + scale.width() + counts.width() <= w {
                    line = line.then_all(scale);
                }
                line = line.then_all(counts);
            }
            None => line = line.then_all(scale),
        }
        rows.push((0, line));
    }
    if !cells.is_empty() {
        let cols = if w >= 120 { 4 } else { 3 };
        let cw = (w.saturating_sub(2) / cols).max(16);
        let shown = &cells[..cells.len().min(MAX_CELLS)];
        for chunk in shown.chunks(cols) {
            let mut line = Line::of(Ink::Dim, "  ");
            for c in chunk {
                let (ink, glyph) = lamp(m.lamp(&c.key, now));
                let v = m.value.get(&c.key).copied();
                let text = match v {
                    _ if m.n == 0 => "--".to_string(),
                    _ if c.kind == Kind::Lamp => String::new(),
                    v if c.kind == Kind::Gauge => fmt_value(c, v.unwrap_or(0.0)),
                    v => fmt_total(v.unwrap_or(0.0)),
                };
                line = line.then(ink, glyph).then(Ink::Dim, &format!(" {}", left(&c.label, 12))).then(Ink::Label, &right(&text, cw - 16)).then(Ink::Dim, "  ");
            }
            rows.push((3, line));
        }
        if cells.len() > MAX_CELLS {
            rows.push((3, Line::of(Ink::Dim, &format!("  +{} more", cells.len() - MAX_CELLS))));
        }
    }

    // the machine
    let keep = w.saturating_sub(34).max(16);
    // the S/38 panel's row says what its glass above draws
    let chassis: Vec<_> = r.machine.chassis_rows(keep, s.wall).into_iter().filter(|row| row.label != crate::viewer::S38_ROW).collect();
    if !chassis.is_empty() {
        rows.push((6, Line::default()));
        let state = if r.machine.ended { "EMULATOR ENDED".to_string() } else { r.machine.state().unwrap_or("").to_uppercase() };
        rows.push((4, Line::spread(Line::of(Ink::Bold, "MACHINE"), Line::of(Ink::Dim, &state), w)));
    }
    for row in &chassis {
        let (ink, glyph) = lamp(row.lit);
        let mut line = Line::of(Ink::Dim, "  ").then(ink, glyph).then(Ink::Bold, &format!(" {} ", left(&row.label, 8)));
        // a disk unit row: each unit's activity lamp, then the text
        let lamps: Vec<bool> = row.units.iter().filter_map(|n| m.unit_lamp(*n, now)).collect();
        for on in &lamps {
            let (ink, glyph) = lamp(*on);
            line = line.then(ink, glyph).then(Ink::Dim, " ");
        }
        if !lamps.is_empty() {
            line = line.then(Ink::Dim, "  ");
        }
        rows.push((1, line.then(Ink::Label, &row.text)));
    }

    // what the panel has to say, and the keys
    let said = rows.len();
    if let Some(why) = &s.waiting {
        rows.push((1, Line::of(Ink::Label, why)));
    }
    if !s.note.is_empty() {
        rows.push((2, Line::of(if s.wall - s.note_wall < NOTE_BRIGHT { Ink::Label } else { Ink::Dim }, &s.note)));
    }
    if matches!(s.prompt, Some(Prompt::Load { .. })) {
        for line in choice_lines(&s.choices, w) {
            rows.push((1, Line::of(Ink::Label, &line)));
        }
    }
    rows.push((0, keys_line(s, w)));
    (rows, said)
}

/// The System/38's operator/service panel as the Operator's Guide draws it (SC21-7735-03
/// p.1-2): the status indicators -- Control Supply, then the four check lights -- and beneath
/// them Run, I/O and Manual beside the sixteen condition indicators, 0-7 above 8-15, grouped
/// in fours, with the code they read as; then the rotary switches by their positions' names,
/// the maintenance mode switch, the Auto-IMPL switch and the system's power (the Power On
/// switch's backlight).
fn s38_glass(p: &crate::panel_feed::S38Line, lamp: &dyn Fn(bool) -> (Ink, &'static str)) -> Vec<Line> {
    use crate::s38_panel::{position_name, LEFT, RIGHT};
    let checks: Vec<&str> = p.checks.split(',').collect();
    let check = |name: &str| checks.contains(&name);
    let lit = |on: bool| lamp(on);
    // the condition indicators' columns: three to a light, two more between the groups
    const AT: usize = 30;
    let col = |n: usize| AT + 3 * (n % 8) + 2 * ((n % 8) / 4);
    let numbers = |mut l: Line, from: usize| {
        for n in from..from + 8 {
            let pad = col(n).saturating_sub(l.width());
            l = l.then(Ink::Dim, &format!("{}{n}", " ".repeat(pad)));
        }
        l
    };
    let lights = |mut l: Line, from: usize| {
        for n in from..from + 8 {
            let on = (p.indicator >> (15 - n)) & 1 != 0;
            let pad = col(n).saturating_sub(l.width());
            let (ink, g) = lit(on);
            l = l.then(Ink::Dim, &" ".repeat(pad)).then(ink, g);
        }
        l
    };
    let lamp_at = |l: Line, at: usize, on: bool| {
        let pad = at.saturating_sub(l.width());
        let (ink, g) = lit(on);
        l.then(Ink::Dim, &" ".repeat(pad)).then(ink, g)
    };
    let mut rows = vec![
        Line::of(Ink::Bold, "  OPERATOR/SERVICE PANEL"),
        Line::of(Ink::Label, &format!("  {:<w$}Power  Thermal  SCA    Machine", "Control", w = AT - 2)),
        Line::of(Ink::Label, &format!("  {:<w$}Check  Check    Check  Check", "Supply", w = AT - 2)),
    ];
    let mut status = lamp_at(Line::default(), 4, true);
    for (at, name) in [(AT + 2, "power"), (AT + 9, "thermal"), (AT + 16, "sca"), (AT + 23, "machine")] {
        status = lamp_at(status, at, check(name));
    }
    rows.push(status);
    rows.push(numbers(Line::default(), 0));
    rows.push(lights(Line::default(), 0));
    rows.push(numbers(Line::of(Ink::Label, "  Run     I/O     Manual"), 8));
    let activity = lamp_at(lamp_at(lamp_at(Line::default(), 3, p.run), 11, p.io), 19, p.manual);
    let code = lights(activity, 8);
    let pad = (col(7) + 6).saturating_sub(code.width());
    rows.push(code.then(Ink::Dim, &" ".repeat(pad)).then(Ink::Lit, &format!("{:04X}", p.indicator)));
    rows.push(Line::default());
    rows.push(
        Line::of(Ink::Dim, "  LEFT ")
            .then(Ink::Lit, &format!("{:X} {}", p.left, position_name(&LEFT, p.left)))
            .then(Ink::Dim, "    RIGHT ")
            .then(Ink::Lit, &format!("{:X} {}", p.right, position_name(&RIGHT, p.right)))
            .then(Ink::Dim, "    MAINTENANCE MODE ")
            .then(Ink::Lit, if p.maintenance { "ON" } else { "OFF" }),
    );
    rows.push(
        Line::of(Ink::Dim, "  AUTO-IMPL ")
            .then(Ink::Lit, if p.auto_impl { "ON" } else { "OFF" })
            .then(Ink::Dim, "    POWER ")
            .then(Ink::Lit, if p.power { "ON" } else { "OFF" }),
    );
    rows
}

fn keys_line(s: &Screen, w: usize) -> Line {
    let cursor = if s.paint.ascii { "_" } else { "▏" };
    match &s.prompt {
        Some(Prompt::Load { unit, text }) => {
            let what = if *unit == Unit::Tape { "tape image to load" } else { "disc to load" };
            let label = format!("{what} (empty cancels): ");
            // a path longer than the room keeps its end, where it is edited, in view
            let room = w.saturating_sub(label.chars().count() + 1);
            let n = text.chars().count();
            let shown = if n > room && room > 1 {
                let cut: String = text.chars().skip(n + 1 - room).collect();
                format!("{}{cut}", if s.paint.ascii { "<" } else { "…" })
            } else {
                text.clone()
            };
            Line::of(Ink::Bold, &label).then(Ink::Lit, &shown).then(Ink::Lit, cursor)
        }
        Some(Prompt::CpFunction(text)) => Line::of(Ink::Bold, "Control Panel Function (0..255, Enter sends, Esc cancels): ").then(Ink::Lit, text).then(Ink::Lit, cursor),
        Some(Prompt::Stop) => Line::of(Ink::Bold, "stop the run (its own clean stop)?  y stops it, any other key does not"),
        Some(Prompt::Quit) => Line::of(Ink::Bold, "quit: this stops the machine (its own clean stop) and leaves when it has stopped?  y quits, any other key does not"),
        Some(Prompt::PowerOff) => Line::of(Ink::Bold, "remove the processor's power (the system is NOT shut down first)?  y removes it, any other key does not"),
        Some(Prompt::Ipl) => Line::of(Ink::Bold, "function 03, start an IPL (the system is NOT shut down first)?  y starts it, any other key does not"),
        Some(Prompt::Search(text)) => Line::of(Ink::Bold, "search the operator log back for: ").then(Ink::Lit, text).then(Ink::Lit, cursor),
        Some(Prompt::S38Load { eject: false }) => Line::of(Ink::Bold, "press Load: the processor stops where it stands (NO shutdown) and the IMPL starts?  y presses it, any other key does not"),
        Some(Prompt::S38Load { eject: true }) => Line::of(Ink::Bold, "press Load, Eject Diskette: the system is reset where it stands (NO shutdown), until an IMPL?  y presses it, any other key does not"),
        Some(Prompt::S38Regenerate) => {
            Line::of(Ink::Bold, "press Load: the IMPL asks for the address regeneration (the processor stops where it stands, NO shutdown)?  y presses it, any other key does not")
        }
        Some(Prompt::S38ForceOff) => Line::of(Ink::Bold, "press Load: Force Pwr Off removes the system's power (the system is NOT shut down first)?  y presses it, any other key does not"),
        None => {
            // the control panel's keys are the window's buttons: the power, the keyswitch, the
            // IPL type, function 03
            // (a System/38's panel has no keyswitch, IPL type or functions, and it no optical drive)
            let s38 = s.readout.machine.get("s38").is_some();
            let as400 = [(&["p"][..], "power"), (&["k"][..], "keyswitch"), (&["i"][..], "IPL type"), (&["f"][..], "Control Panel Function"), (&["3"][..], "fn 03"), (&["s"][..], "stop"), (&["q"][..], "quit")];
            let panel: Vec<(&[&str], &str)> = if s38 {
                vec![
                    (&["[", "]"][..], "left switch"),
                    (&["{", "}"][..], "right switch"),
                    (&["m"][..], "maintenance"),
                    (&["a"][..], "Auto-IMPL"),
                    (&["l"][..], "Load"),
                    (&["p"][..], "power"),
                    (&["d"][..], "diskettes"),
                    (&["s"][..], "stop"),
                    (&["q"][..], "quit"),
                ]
            } else {
                as400.to_vec()
            };
            let full: Vec<(&[&str], &str)> = [(&["l"][..], "load disc"), (&["e"][..], "eject")]
                .into_iter()
                .filter(|_| !s38)
                .chain(s.has_tape().then_some([(&["t"][..], "load tape"), (&["u"][..], "unload tape")]).into_iter().flatten())
                .chain(panel.iter().copied())
                .collect();
            let paired: Vec<(&[&str], &str)> =
                std::iter::once((&["l", "e"][..], "disc")).filter(|_| !s38).chain(s.has_tape().then_some((&["t", "u"][..], "tape"))).chain(panel.iter().copied()).collect();
            let line = |keys: &[(&[&str], &str)], gap: &str| {
                let mut line = Line::default();
                for (i, (ks, what)) in keys.iter().enumerate() {
                    line = line.then(Ink::Dim, if i == 0 { "" } else { gap });
                    for (j, k) in ks.iter().enumerate() {
                        line = line.then(Ink::Dim, if j == 0 { "" } else { "/" }).then(Ink::Bold, k);
                    }
                    line = line.then(Ink::Dim, &format!(" {what}"));
                }
                line
            };
            let wide = line(&full, "   ");
            if wide.width() <= w {
                wide
            } else if line(&paired, "  ").width() <= w {
                line(&paired, "  ")
            } else {
                let short: Vec<_> = paired.iter().map(|(keys, label)| (*keys, match *label {
                    "keyswitch" => "key",
                    "IPL type" => "IPL",
                    "Control Panel Function" => "function",
                    "left switch" => "left",
                    "right switch" => "right",
                    "maintenance" => "maint",
                    "Auto-IMPL" => "auto",
                    "diskettes" => "disk",
                    other => other,
                })).collect();
                // the keys bold, one space between them is still read: the last resort, as
                // a System/38 with a tape unit needs at 80 columns
                if line(&short, "  ").width() <= w {
                    line(&short, "  ")
                } else {
                    line(&short, " ")
                }
            }
        }
    }
}

/// Rows of the names Tab could not choose between: [`CHOICE_ROWS`] at most, the rest counted.
fn choice_lines(choices: &[String], w: usize) -> Vec<String> {
    let width = |row: &[&str]| row.iter().map(|c| c.chars().count() + 2).sum::<usize>();
    let mut rows: Vec<Vec<&str>> = vec![Vec::new()];
    let mut shown = 0;
    for c in choices {
        let last = rows.last().expect("a row");
        if !last.is_empty() && width(last) + c.chars().count() + 2 > w {
            if rows.len() == CHOICE_ROWS {
                break;
            }
            rows.push(Vec::new());
        }
        rows.last_mut().expect("a row").push(c);
        shown += 1;
    }
    // the count of the rest at the end of the last row, a name giving way to it if need be
    while shown < choices.len() {
        let tail = format!("  +{} more", choices.len() - shown).len();
        let last = rows.last_mut().expect("a row");
        if last.len() <= 1 || width(last) + tail <= w {
            break;
        }
        last.pop();
        shown -= 1;
    }
    let mut out: Vec<String> = rows.iter().filter(|r| !r.is_empty()).map(|r| r.iter().map(|c| format!("  {c}")).collect()).collect();
    if let Some(last) = out.last_mut().filter(|_| shown < choices.len()) {
        last.push_str(&format!("  +{} more", choices.len() - shown));
    }
    out
}

/// The frame: at most `height` lines of at most `width` columns (exactly that, padded, for a
/// screen).  What does not fit gives way in order -- the spacing, the poster, the section
/// heads, the cells, functions 12-19 and the note, the chassis -- and the keys stay last.  On a
/// screen the rows left free, two or more, show the operator log, above the panel's own words.
pub fn render(s: &Screen, width: usize, height: usize) -> Vec<String> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    // a System/38's diskette drive, shown in place of the glass: the keys on the last line
    if let Some(p) = &s.picker {
        let lines = diskettes::frame(s, p, width, height);
        let mut out: Vec<String> = lines.iter().map(|l| l.paint(width, &s.paint)).collect();
        if s.paint.pad {
            let keys = out.pop().expect("the keys line");
            while out.len() + 1 < height {
                out.push(Line::default().paint(width, &s.paint));
            }
            out.push(keys);
        }
        return out;
    }
    let (mut rows, said) = fitted(s, width, height);
    if let Some((gap, n)) = log_room(s, rows.len(), height) {
        let log: Rows = std::iter::repeat_with(Line::default).take(gap).chain(log_rows(s, width, n)).map(|l| (0, l)).collect();
        rows.splice(said..said, log);
    }
    let mut out: Vec<String> = rows.iter().map(|(_, l)| l.paint(width, &s.paint)).collect();
    if s.paint.pad {
        // the glass to the bottom of the screen, the keys on its last line
        let keys = out.pop().expect("the keys line");
        while out.len() + 1 < height {
            out.push(Line::default().paint(width, &s.paint));
        }
        out.push(keys);
    }
    out
}

/// The rows of the operator log's lines (its head not counted) a frame of this size has.
fn log_page(s: &Screen, width: usize, height: usize) -> usize {
    if width == 0 || height == 0 {
        return 0;
    }
    log_room(s, fitted(s, width, height).0.len(), height).map_or(0, |(_, n)| n - 1)
}

/// The rows free under the glass of `used` rows, for the log: a blank row before it when
/// there is room to spare, and its rows (its head and lines).
fn log_room(s: &Screen, used: usize, height: usize) -> Option<(usize, usize)> {
    let room = height.saturating_sub(used);
    let gap = usize::from(room >= 4);
    (s.paint.pad && room >= 2).then_some((gap, room - gap))
}

/// The glass fitted to the frame, and where the panel's own words begin in it.
fn fitted(s: &Screen, width: usize, height: usize) -> (Rows, usize) {
    // the dot-matrix characters when they fit: 80 columns, and room for them once the spacing,
    // the poster, the section heads and the cells have given way
    let large = glass(s, width, true);
    let (mut rows, said) = if width >= 80 && large.0.iter().filter(|(p, _)| *p < 3).count() <= height { large } else { glass(s, width, false) };
    while rows.len() > height {
        let Some(worst) = rows.iter().map(|(p, _)| *p).filter(|p| *p != 0).max() else { break };
        let at = rows.iter().rposition(|(p, _)| *p == worst).expect("a row of that priority");
        rows.remove(at);
    }
    if rows.len() > height {
        let keys = rows.pop().expect("the keys line");
        rows.truncate(height - 1);
        rows.push(keys);
    }
    // a frame with rows to spare has lost none, so where the panel's words begin still holds
    (rows, said)
}

/// A painted line's text, its escapes removed.
pub fn visible(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for e in chars.by_ref() {
                if e.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

// ---- the operator log -------------------------------------------------------------------------

/// Lines of the operator log the panel keeps to scroll and search; the oldest go first.
const LOG_KEEP: usize = 20_000;
/// Bytes of an operator log already written that the panel reads when it opens: the end of a
/// long one.
const LOG_FIRST_READ: u64 = 4 << 20;
/// How far a continued line of the log is indented.
const LOG_INDENT: usize = 4;

/// The operator log as the panel shows it, under the glass in the rows it leaves free: the end
/// of the log, or where the operator has scrolled or searched to.
#[derive(Clone, Debug, Default)]
pub struct Log {
    lines: VecDeque<String>,
    /// The line at the bottom of the view; `None` follows the end.
    at: Option<usize>,
    /// The last search, matched without regard to case.
    pub pattern: String,
    /// The rows the log had in the last frame: what a page is.
    pub page: usize,
}

impl Log {
    /// A line written to the log: its control characters shown as spaces.
    pub fn push(&mut self, line: &str) {
        self.lines.push_back(line.chars().map(|c| if c.is_control() { ' ' } else { c }).collect());
        if self.lines.len() > LOG_KEEP {
            self.lines.pop_front();
            self.at = self.at.map(|a| a.saturating_sub(1));
        }
    }

    /// A new log (a new session's).
    pub fn clear(&mut self) {
        self.lines.clear();
        self.at = None;
    }

    fn len(&self) -> usize {
        self.lines.len()
    }

    /// The line at the bottom of the view.
    fn bottom(&self) -> Option<usize> {
        self.at.or(self.lines.len().checked_sub(1))
    }

    pub fn following(&self) -> bool {
        self.at.is_none()
    }

    /// Back (`by` < 0) or on through the log by lines; on to the last follows the end again.
    pub fn scroll(&mut self, by: isize) {
        let Some(b) = self.bottom() else { return };
        let to = b.saturating_add_signed(by);
        self.at = (to + 1 < self.lines.len()).then_some(to);
    }

    /// Back to the end, following it.
    pub fn end(&mut self) {
        self.at = None;
    }

    /// The nearest line before the view's bottom (`older`), else after it, that holds the
    /// pattern; following the end, the last line is searched too.
    fn find(&self, older: bool) -> Option<usize> {
        let b = self.bottom()?;
        let held = |i: &usize| !matches(&self.lines[*i], &self.pattern).is_empty();
        if older {
            let from = if self.following() { self.lines.len() } else { b };
            (0..from).rev().find(held)
        } else {
            (b + 1..self.lines.len()).find(held)
        }
    }

    /// Search for the pattern (older or newer) and bring the line found to the bottom of the
    /// view; what to say when there is none.
    pub fn search(&mut self, older: bool) -> Option<String> {
        if self.pattern.is_empty() {
            return Some("no search yet: / searches the operator log".to_string());
        }
        match self.find(older) {
            Some(i) => {
                self.at = Some(i);
                None
            }
            None => Some(format!("{} \"{}\" in the operator log", if older { "nothing earlier matches" } else { "nothing later matches" }, self.pattern)),
        }
    }
}

/// Where `pattern` is in `line`, in characters, case not regarded (ASCII): the start of each
/// match and its length.
fn matches(line: &str, pattern: &str) -> Vec<(usize, usize)> {
    let (l, p): (Vec<char>, Vec<char>) = (line.chars().collect(), pattern.chars().collect());
    let mut out = Vec::new();
    if p.is_empty() || p.len() > l.len() {
        return out;
    }
    let mut i = 0;
    while i + p.len() <= l.len() {
        if l[i..i + p.len()].iter().zip(&p).all(|(a, b)| a.eq_ignore_ascii_case(b)) {
            out.push((i, p.len()));
            i += p.len();
        } else {
            i += 1;
        }
    }
    out
}

/// One line of the log in rows of `w` columns, each after the first indented: its stamp dim,
/// the search's matches in reverse image.
fn log_line(line: &str, pattern: &str, w: usize) -> Vec<Line> {
    let chars: Vec<char> = line.chars().collect();
    let stamp = if line.starts_with('[') { line.find(']').map_or(0, |at| line[..=at].chars().count()) } else { 0 };
    let mut inks: Vec<Ink> = (0..chars.len()).map(|i| if i < stamp { Ink::Dim } else { Ink::Label }).collect();
    for (at, n) in matches(line, pattern) {
        inks[at..at + n].fill(Ink::Badge);
    }
    let mut rows = Vec::new();
    let mut i = 0;
    loop {
        let indent = if i == 0 { 0 } else { LOG_INDENT.min(w.saturating_sub(1)) };
        let end = (i + w - indent).min(chars.len());
        let mut row = if indent == 0 { Line::default() } else { Line::of(Ink::Dim, &" ".repeat(indent)) };
        let mut j = i;
        while j < end {
            let k = (j..end).find(|&k| inks[k] != inks[j]).unwrap_or(end);
            row = row.then(inks[j], &chars[j..k].iter().collect::<String>());
            j = k;
        }
        rows.push(row);
        i = end;
        if i >= chars.len() {
            return rows;
        }
    }
}

/// The log in `n` rows of `w` columns: its head, and the lines up to the view's bottom, the
/// earliest giving way.
fn log_rows(s: &Screen, w: usize, n: usize) -> Vec<Line> {
    let log = &s.log;
    let (up, down) = if s.paint.ascii { ("Up", "Down") } else { ("↑", "↓") };
    let mut keys = if log.following() {
        format!("{up}{down} PgUp PgDn scroll   / search")
    } else {
        format!("line {} of {}   {up}{down} scroll   End follows", log.bottom().map_or(0, |b| b + 1), log.len())
    };
    if !log.pattern.is_empty() {
        // "Esc clears" where there is room for it
        let head = format!("n/N \"{}\"", log.pattern);
        let full = format!("{head}  Esc clears   {keys}");
        keys = if "OPERATOR LOG".len() + 2 + full.chars().count() <= w { full } else { format!("{head}   {keys}") };
    }
    let mut rows = vec![Line::spread(Line::of(Ink::Bold, "OPERATOR LOG"), Line::of(Ink::Dim, &keys), w)];
    let mut lines: Vec<Line> = Vec::new();
    if let Some(b) = log.bottom() {
        for i in (0..=b).rev() {
            if lines.len() + 1 >= n {
                break;
            }
            for row in log_line(&log.lines[i], &log.pattern, w).into_iter().rev() {
                if lines.len() + 1 >= n {
                    break;
                }
                lines.push(row);
            }
        }
    }
    rows.extend(lines.into_iter().rev());
    rows
}

/// The operator log of a machine's session, the one `DIR/sessions/current` names, read as it is
/// written: a new log (a new session's) starts the panel's again.
struct Tail {
    machine: PathBuf,
    /// The file read -- its session and its identity, where the host says it -- and how far;
    /// `None` before the first read.
    seen: Option<(PathBuf, Option<solstice_host::fs::FileId>)>,
    at: u64,
    /// A line not yet ended.
    partial: Vec<u8>,
}

impl Tail {
    fn new(machine: &Path) -> Tail {
        Tail { machine: machine.to_path_buf(), seen: None, at: 0, partial: Vec::new() }
    }

    /// What has been written since the last read, into `log`.
    fn read(&mut self, log: &mut Log) {
        use std::io::{Read, Seek, SeekFrom};
        let Some(session) = crate::session::current(&self.machine) else { return };
        let Ok(mut file) = std::fs::File::open(session.join("operator.log")) else { return };
        let Ok(meta) = file.metadata() else { return };
        let now = Some((session, solstice_host::fs::identity(&file)));
        if now != self.seen || meta.len() < self.at {
            let first = self.seen.is_none();
            log.clear();
            self.seen = now;
            self.partial.clear();
            // a long log already written: its end, from the start of a line
            self.at = if first { meta.len().saturating_sub(LOG_FIRST_READ) } else { 0 };
            if self.at != 0 {
                self.partial = b"\x00".to_vec(); // the line cut is not shown
            }
        }
        if meta.len() == self.at {
            return;
        }
        let mut buf = Vec::new();
        if file.seek(SeekFrom::Start(self.at)).and_then(|_| file.take(meta.len() - self.at).read_to_end(&mut buf)).is_err() {
            return;
        }
        self.at += buf.len() as u64;
        self.partial.extend_from_slice(&buf);
        let Some(last) = self.partial.iter().rposition(|&b| b == b'\n') else { return };
        let done: Vec<u8> = self.partial.drain(..=last).collect();
        for line in done[..last].split(|&b| b == b'\n') {
            if line.first() != Some(&0) {
                log.push(String::from_utf8_lossy(line).trim_end_matches('\r'));
            }
        }
    }
}

// ---- the wire -------------------------------------------------------------------------------

/// What the reader hands the panel (the terminal's or the window's).
pub(crate) enum Wire {
    Line(String),
    /// The machine's answer to a request the panel made.
    Answer(Reply),
    End,
}

/// Attach to the control port of the machine in `machine` and read it on a thread of its own:
/// the wire's lines and the answers, then the end; and the way to ask the machine.
pub(crate) fn attach(machine: &Path) -> Result<(Receiver<Wire>, Client), crate::feed::Unattached> {
    let (client, _, messages) = crate::control::connect(machine)?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for m in messages {
            let w = match m {
                Message::Wire(line) => Wire::Line(line),
                Message::Reply(r) => Wire::Answer(r),
                Message::Taken(_) => continue,
            };
            if tx.send(w).is_err() {
                return;
            }
        }
        let _ = tx.send(Wire::End);
    });
    Ok((rx, client))
}

/// The note a machine's answer leaves: the last thing it said of the request, or why it refused.
pub(crate) fn answered(r: &Reply) -> String {
    match (r.ok, r.said.last(), &r.error) {
        (true, Some(line), _) => line.clone(),
        (true, None, _) => "done".to_string(),
        (false, _, why) => format!("refused: {}", why.as_deref().unwrap_or("no reason given")),
    }
}

/// Why the panel cannot attach, as the operator reads it.
pub(crate) fn no_run(why: &crate::feed::Unattached) -> String {
    format!("no run yet, trying every second: {why}")
}

// ---- the operator's actions -----------------------------------------------------------------

/// `ask` sent to the run attached to (`None`: none is), and the note that says so -- the
/// machine's answer replaces it when it comes.
/// Control panel function `f` selected and Enter pressed (the window's FUNCTION selector),
/// asked of the run attached to, and what to say of it.
pub(crate) fn function_request(control: Option<&Client>, f: PanelFunction) -> String {
    ask(control, &Ask::Panel(PanelRequest::CpFunction(f)), &format!("control panel function {f}"))
}

fn ask(control: Option<&Client>, ask: &Ask, what: &str) -> String {
    let Some(client) = control else { return "no run is attached: there is nothing to ask".to_string() };
    match client.ask(ask) {
        Ok(_) => format!("asked: {what}"),
        Err(e) => format!("refused: the request could not be sent: {}", crate::link::strerror(&e)),
    }
}

/// A selection of the control panel's that a key or a button moves on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    Keylock,
    IplType,
}

/// The control panel's `which` moved one on from where the panel's fact says it stands -- the
/// keylock to its other position, the IPL type to the next (A, B, C, D, A ...): the window's
/// KEYLOCK and IPL TYPE buttons and the terminal's `k` and `i`.
pub(crate) fn panel_step(control: Option<&Client>, facts: &crate::viewer::Facts, which: Selection) -> String {
    let Some(Fact::Panel { keylock, ipl_type }) = facts.get("panel") else {
        return "the machine has not said where its panel stands yet".to_string();
    };
    // the keylock's other position, or the type after the panel's (A after D); manual and A
    // where the fact names none
    let (req, what) = match which {
        Selection::Keylock => {
            let next = if keylock.parse::<Keylock>() == Ok(Keylock::Manual) { Keylock::Normal } else { Keylock::Manual };
            (PanelRequest::Keylock(next), format!("keylock {next}"))
        }
        Selection::IplType => {
            let next = ipl_type.parse::<IplType>().map_or(IplType::A, |t| IplType::from_code(t.code() + 1));
            (PanelRequest::IplType(next), format!("IPL type {next}"))
        }
    };
    ask(control, &Ask::Panel(req), &what)
}

/// The control panel's power on or power off asked of the run attached to, and what to say of it.
pub(crate) fn power_request(control: Option<&Client>, on: bool) -> String {
    let req = if on { PanelRequest::PowerOn } else { PanelRequest::PowerOff };
    ask(control, &Ask::Panel(req), if on { "power on" } else { "power off" })
}

/// The System/38's rotary switches and maintenance mode switch, each one named set, asked of
/// the run attached to, and what to say of it.
pub(crate) fn s38_switches_request(control: Option<&Client>, left: Option<u8>, right: Option<u8>, maintenance: Option<bool>) -> String {
    let mut what = Vec::new();
    if let Some(l) = left {
        what.push(format!("left switch {l:X}"));
    }
    if let Some(r) = right {
        what.push(format!("right switch {r:X}"));
    }
    if let Some(on) = maintenance {
        what.push(format!("maintenance mode {}", if on { "on" } else { "off" }));
    }
    ask(control, &Ask::Panel(PanelRequest::Switches { left, right, maintenance }), &what.join(", "))
}

/// The System/38's Load switch asked of the run attached to, and what to say of it.
pub(crate) fn s38_load_request(control: Option<&Client>) -> String {
    ask(control, &Ask::Panel(PanelRequest::Load), "load")
}

/// The System/38's Auto-IMPL switch asked of the run attached to, and what to say of it.
pub(crate) fn s38_auto_impl_request(control: Option<&Client>, on: bool) -> String {
    ask(control, &Ask::Panel(PanelRequest::AutoImpl(on)), &format!("Auto-IMPL switch {}", if on { "on" } else { "off" }))
}

/// The control panel's function 03 asked of the run attached to, and what to say of it.
pub(crate) fn ipl_request(control: Option<&Client>) -> String {
    ask(control, &Ask::Panel(PanelRequest::StartIpl { ipl_type: None, keylock: None }), "function 03 (start IPL)")
}

/// A load of the image `named` into `unit` (`None`: its medium ejected) asked of the run
/// attached to, and what to say of it.  The machine resolves what is named, on its own host: a
/// path is made absolute here.
pub(crate) fn media_request(control: Option<&Client>, unit: Unit, named: Option<&str>) -> String {
    match named {
        None => ask(control, &Ask::Eject(unit), "eject"),
        Some(named) => {
            let media = if named.contains("://") { named.to_string() } else { solstice_media::medium::absolute(named).display().to_string() };
            let shown = Path::new(named).file_name().map_or_else(|| named.to_string(), |n| n.to_string_lossy().to_string());
            ask(control, &Ask::Load { unit, media }, &format!("load {shown}"))
        }
    }
}

/// A System/38's diskette change typed in the panel, `PLACE [PATH]`, asked of the run attached
/// to: a magazine (M1, M2: a directory of .imd files, or one) or one slot (M1.1-M2.10, S1-S3:
/// one .imd file) loaded, or with no path emptied.  A path is made absolute here, as `solstice media` makes it.
pub(crate) fn diskette_request(control: Option<&Client>, typed: &str) -> String {
    let (place, path) = typed.split_once(' ').map_or((typed, ""), |(p, rest)| (p, rest.trim()));
    let location = match place.parse::<crate::media::Location>() {
        Ok(l) => l,
        Err(why) => return why,
    };
    if path.is_empty() {
        return ask(control, &Ask::Diskette { location, media: None }, &format!("{location} emptied"));
    }
    let media = solstice_media::medium::absolute(&expand_home(path)).display().to_string();
    ask(control, &Ask::Diskette { location, media: Some(media) }, &format!("{location} loaded from {path}"))
}

/// A System/38's switches as its MACHINE line on the wire shows them, and whether the system
/// has power: `None` for any other machine.
fn s38_switches(r: &Readout) -> Option<(u8, u8, bool, bool, bool)> {
    match r.machine.get("s38") {
        Some(Fact::S38(p)) => Some((p.left, p.right, p.maintenance, p.power, p.auto_impl)),
        _ => None,
    }
}

/// The run's own clean stop, asked of the run attached to.
fn stop_run(control: Option<&Client>) -> String {
    ask(control, &Ask::Stop, "stop -- the run stops cleanly and writes its STOP block")
}

/// `~/x` as the operator means it.
fn expand_home(path: &str) -> String {
    solstice_host::user::expand_home(path)
}

// ---- Tab: the path completed --------------------------------------------------------------

/// What a load prompt's note says when it opens.
const PROMPT_KEYS: &str = "Tab completes   ^W drops the last name   ^U clears   Enter loads   Esc cancels";
/// What the search prompt's note says when it opens.
const SEARCH_KEYS: &str = "Enter searches back (empty: the last search again)   ^U clears   Esc cancels";

/// How many rows the names Tab could not choose between take, at most.
const CHOICE_ROWS: usize = 2;

/// The directory the drive's prompt lists when a path is typed: what Enter would hand the
/// request, `~` expanded by [`expand_home`] and made absolute as the request makes it (under the
/// working directory, `.` and `..` by name).
fn landing(typed: &str) -> PathBuf {
    solstice_media::medium::absolute(&expand_home(typed))
}

/// A directory's names and whether each is a directory.
type Names = std::io::Result<Vec<(OsString, bool)>>;

/// The names in `dir` and whether each is a directory (a link followed), as Tab lists them.
fn list_dir(dir: &Path) -> Names {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)?.flatten() {
        let is_dir = std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir());
        out.push((entry.file_name(), is_dir));
    }
    Ok(out)
}

/// The names a disc image ends in: ISO 9660 or UDF.
const DISC_FORMS: [&str; 2] = [".iso", ".udf"];

/// Whether the drive takes a file of this name: the optical drive a disc image (`.iso` or `.udf`,
/// or one compressed in a form the medium decompresses), the tape unit a SIMH `.tap` or an
/// AWSTAPE `.aws` image.
fn drive_takes(takes: Takes, name: &str) -> bool {
    let low = name.to_lowercase();
    match takes {
        Takes::Media(Unit::Tape) => crate::media::TAPE_FORMS.iter().any(|t| low.ends_with(t)),
        Takes::Media(Unit::Optical) => DISC_FORMS.iter().any(|d| low.ends_with(d) || solstice_media::medium::COMPRESSED.iter().any(|z| low.ends_with(&format!("{d}{z}")))),
    }
}

/// What the drive takes, as a note names it.
fn drive_files(takes: Takes) -> String {
    match takes {
        Takes::Media(Unit::Tape) => format!("tape image ({})", crate::media::TAPE_FORMS.join(" or ")),
        Takes::Media(Unit::Optical) => format!("disc image ({}, plain or {})", DISC_FORMS.join(" or "), solstice_media::medium::COMPRESSED.join(" or ")),
    }
}

/// What a path typed in a prompt is for, as Tab lists it: the disc or the cartridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Takes {
    Media(Unit),
}

impl From<Unit> for Takes {
    fn from(unit: Unit) -> Takes {
        Takes::Media(unit)
    }
}

/// What Tab made of the text: the text now, the names it could not choose between, and what the
/// note says (`None`: nothing to say).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Completion {
    text: String,
    choices: Vec<String>,
    note: Option<String>,
}

/// The longest prefix every name shares, by characters.
fn common_prefix<'a>(names: &[&'a str]) -> &'a str {
    let Some((first, rest)) = names.split_first() else { return "" };
    let mut end = first.len();
    for n in rest {
        let mut same = 0;
        for ((i, a), b) in first[..end].char_indices().zip(n.chars()) {
            if a != b {
                break;
            }
            same = i + a.len_utf8();
        }
        end = same;
    }
    &first[..end]
}

/// Tab in the `drive`'s prompt: the text split at its last separator (`/`, and any other the host
/// takes), the directory part listed where `resolve` lands it, the names starting with the rest
/// the candidates -- every directory, the files the drive takes, a hidden name only when the rest
/// starts with `.`.  One candidate is completed (a directory with the host's separator); several
/// to their longest common prefix, and shown; none, or a directory that cannot be listed, leave
/// the text as it was and say so.  A name that is not UTF-8 cannot be typed and is left out.
fn complete(
    text: &str, unit: impl Into<Takes>, resolve: &dyn Fn(&str) -> PathBuf, list: &dyn Fn(&Path) -> Names,
) -> Completion {
    let unit = unit.into();
    let unchanged = |note: String| Completion { text: text.to_string(), choices: Vec::new(), note: Some(note) };
    if text == "~" {
        return Completion { text: format!("~{MAIN_SEPARATOR}"), choices: Vec::new(), note: None };
    }
    let (dir_part, prefix) = match text.rfind(is_separator) {
        Some(at) => text.split_at(at + 1),
        None => ("", text),
    };
    let dir = resolve(dir_part);
    let names = match list(&dir) {
        Ok(names) => names,
        Err(e) => return unchanged(format!("tab: cannot list {}: {}", dir.display(), crate::link::strerror(&e))),
    };
    let mut skipped = 0;
    let mut found: Vec<(String, bool)> = Vec::new();
    for (name, is_dir) in names {
        let Ok(name) = name.into_string() else {
            skipped += 1;
            continue;
        };
        if !name.starts_with(prefix) || (name.starts_with('.') && !prefix.starts_with('.')) {
            continue;
        }
        if is_dir || drive_takes(unit, &name) {
            found.push((name, is_dir));
        }
    }
    found.sort();
    match found.as_slice() {
        [] => {
            let starting = if prefix.is_empty() { String::new() } else { format!(" starting {prefix:?}") };
            let odd = if skipped == 0 { String::new() } else { format!("; {skipped} not UTF-8, left out") };
            unchanged(format!("tab: no {} or directory in {}{starting}{odd}", drive_files(unit), dir.display()))
        }
        [(name, is_dir)] => {
            Completion { text: format!("{dir_part}{name}{}", if *is_dir { MAIN_SEPARATOR_STR } else { "" }), choices: Vec::new(), note: None }
        }
        several => {
            let names: Vec<&str> = several.iter().map(|(n, _)| n.as_str()).collect();
            Completion {
                text: format!("{dir_part}{}", common_prefix(&names)),
                choices: several.iter().map(|(n, d)| format!("{n}{}", if *d { MAIN_SEPARATOR_STR } else { "" })).collect(),
                note: None,
            }
        }
    }
}

/// What a key asked of the panel.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Stay,
    Quit,
    /// Draw the whole screen again.
    Redraw,
}

/// The keys typed (one read's bytes).
fn keys(s: &mut Screen, bytes: &[u8]) -> Outcome {
    if s.picker.is_some() {
        return diskettes::keys(s, bytes);
    }
    let sequence = bytes.len() > 1 && bytes[0] == 0x1b; // a cursor or function key: not ours
    match s.prompt.take() {
        Some(Prompt::Load { unit, mut text }) => {
            s.choices.clear();
            if sequence {
                s.prompt = Some(Prompt::Load { unit, text });
                return Outcome::Stay;
            }
            let mut pending = text.clone().into_bytes();
            for &b in bytes {
                match b {
                    b'\r' | b'\n' => {
                        let path = String::from_utf8_lossy(&pending).trim().to_string();
                        if path.is_empty() {
                            s.say("load cancelled");
                        } else {
                            let path = expand_home(&path);
                            let note = media_request(s.control.as_ref(), unit, Some(&path));
                            s.say(&note);
                        }
                        return Outcome::Stay;
                    }
                    0x1b | 0x03 => {
                        s.say("load cancelled");
                        return Outcome::Stay;
                    }
                    0x7f | 0x08 => {
                        let mut t = String::from_utf8_lossy(&pending).to_string();
                        t.pop();
                        pending = t.into_bytes();
                    }
                    0x15 => pending.clear(),
                    0x17 => {
                        // back to the separator before the last name, which stays
                        let sep = |c: &u8| c.is_ascii() && is_separator(char::from(*c));
                        let end = pending.len() - usize::from(pending.last().is_some_and(sep));
                        pending.truncate(pending[..end].iter().rposition(sep).map_or(0, |at| at + 1));
                    }
                    b'\t' => {
                        let typed = String::from_utf8_lossy(&pending).to_string();
                        let done = complete(&typed, unit, &landing, &list_dir);
                        pending = done.text.into_bytes();
                        s.say(done.note.as_deref().unwrap_or(""));
                        s.choices = done.choices;
                    }
                    b if b >= 0x20 => pending.push(b),
                    _ => {}
                }
            }
            text = String::from_utf8_lossy(&pending).to_string();
            s.prompt = Some(Prompt::Load { unit, text });
            Outcome::Stay
        }
        Some(Prompt::CpFunction(mut text)) => {
            if sequence {
                s.prompt = Some(Prompt::CpFunction(text));
                return Outcome::Stay;
            }
            for c in String::from_utf8_lossy(bytes).chars() {
                match c {
                    '\r' | '\n' => {
                        if text.is_empty() {
                            s.say("control panel function cancelled");
                        } else {
                            match text.parse::<PanelFunction>() {
                                Ok(f) => {
                                    let note = ask(s.control.as_ref(), &Ask::Panel(PanelRequest::CpFunction(f)), &format!("control panel function {f}"));
                                    s.say(&note);
                                }
                                Err(why) => {
                                    s.say(why);
                                    s.prompt = Some(Prompt::CpFunction(text));
                                }
                            }
                        }
                        return Outcome::Stay;
                    }
                    '\x1b' | '\x03' => {
                        s.say("control panel function cancelled");
                        return Outcome::Stay;
                    }
                    '\x7f' | '\x08' => { text.pop(); }
                    '\x15' => text.clear(),
                    c if !c.is_control() => text.push(c),
                    _ => {}
                }
            }
            s.prompt = Some(Prompt::CpFunction(text));
            Outcome::Stay
        }
        Some(Prompt::Stop) => {
            if matches!(bytes.first(), Some(b'y' | b'Y')) && !sequence {
                let note = stop_run(s.control.as_ref());
                s.say(&note);
            } else {
                s.say("stop cancelled");
            }
            Outcome::Stay
        }
        Some(Prompt::Quit) => {
            if matches!(bytes.first(), Some(b'y' | b'Y')) && !sequence {
                let note = stop_run(s.control.as_ref());
                s.say(&note);
                s.leaving = true;
            } else {
                s.say("the machine runs on");
            }
            Outcome::Stay
        }
        Some(Prompt::PowerOff) => {
            if matches!(bytes.first(), Some(b'y' | b'Y')) && !sequence {
                let note = power_request(s.control.as_ref(), false);
                s.say(&note);
            } else {
                s.say("the power stays on");
            }
            Outcome::Stay
        }
        Some(Prompt::Ipl) => {
            if matches!(bytes.first(), Some(b'y' | b'Y')) && !sequence {
                let note = ipl_request(s.control.as_ref());
                s.say(&note);
            } else {
                s.say("IPL cancelled");
            }
            Outcome::Stay
        }
        Some(Prompt::S38Load { .. } | Prompt::S38Regenerate | Prompt::S38ForceOff) => {
            if matches!(bytes.first(), Some(b'y' | b'Y')) && !sequence {
                let note = ask(s.control.as_ref(), &Ask::Panel(PanelRequest::Load), "Load");
                s.say(&note);
            } else {
                s.say("Load not pressed");
            }
            Outcome::Stay
        }
        Some(Prompt::Search(mut text)) => {
            if sequence {
                s.prompt = Some(Prompt::Search(text));
                return Outcome::Stay;
            }
            for c in String::from_utf8_lossy(bytes).chars() {
                match c {
                    '\r' | '\n' => {
                        if !text.is_empty() {
                            s.log.pattern = text;
                        }
                        let note = s.log.search(true);
                        s.say(note.as_deref().unwrap_or(""));
                        return Outcome::Stay;
                    }
                    '\x1b' | '\x03' => {
                        s.say("search cancelled");
                        return Outcome::Stay;
                    }
                    '\x7f' | '\x08' => {
                        text.pop();
                    }
                    '\x15' => text.clear(),
                    c if !c.is_control() => text.push(c),
                    _ => {}
                }
            }
            s.prompt = Some(Prompt::Search(text));
            Outcome::Stay
        }
        None => {
            if sequence {
                log_keys(&mut s.log, bytes);
                return Outcome::Stay;
            }
            let mut out = Outcome::Stay;
            let s38 = s38_switches(&s.readout);
            for (at, &b) in bytes.iter().enumerate() {
                let changes = matches!(b, b'l' | b'L' | b'e' | b'E' | b't' | b'T' | b'u' | b'U' | b's' | b'S' | b'p' | b'P' | b'k' | b'K' | b'i' | b'I' | b'f' | b'F' | b'3')
                    || (s38.is_some() && matches!(b, b'[' | b']' | b'{' | b'}' | b'm' | b'M' | b'd' | b'D'));
                let tape = matches!(b, b't' | b'T' | b'u' | b'U');
                if changes && !s.readout.can_change() {
                    s.say(if s.readout.eof { "the run has ended: there is nothing to change" } else { "no run is attached: there is nothing to change" });
                    continue;
                }
                if tape && !s.has_tape() {
                    s.say("this machine declares no tape unit");
                    continue;
                }
                // a System/38's operator/service panel: its switches, Load and the diskette drive
                if let Some((left, right, maintenance, powered, auto_impl)) = s38 {
                    let switches = |l: Option<u8>, r: Option<u8>, m: Option<bool>| Ask::Panel(PanelRequest::Switches { left: l, right: r, maintenance: m });
                    let turned = |p: u8, up: bool| if up { (p + 1) % 16 } else { (p + 15) % 16 };
                    let asked = match b {
                        b'[' | b']' => {
                            let to = turned(left, b == b']');
                            Some(ask(s.control.as_ref(), &switches(Some(to), None, None), &format!("left rotary switch to {to:X} ({})", crate::s38_panel::position_name(&crate::s38_panel::LEFT, to))))
                        }
                        b'{' | b'}' => {
                            let to = turned(right, b == b'}');
                            Some(ask(s.control.as_ref(), &switches(None, Some(to), None), &format!("right rotary switch to {to:X} ({})", crate::s38_panel::position_name(&crate::s38_panel::RIGHT, to))))
                        }
                        b'm' | b'M' => Some(ask(s.control.as_ref(), &switches(None, None, Some(!maintenance)), &format!("maintenance mode switch {}", if maintenance { "off" } else { "on" }))),
                        b'a' | b'A' => Some(s38_auto_impl_request(s.control.as_ref(), !auto_impl)),
                        // Load: an IMPL position stops the processor where it stands, and so does
                        // Eject Diskette (8 Save/Restore, 0 Normal), which starts none: asked first
                        b'l' | b'L' if powered && (matches!(left, 1 | 2 | 4 | 5) || (left, right) == (crate::s38_panel::SAVE_RESTORE, 0)) => {
                            s.prompt = Some(match (left, right) {
                                (crate::s38_panel::SAVE_RESTORE, _) => Prompt::S38Load { eject: true },
                                (_, crate::s38_panel::ADDRESS_REGENERATION) => Prompt::S38Regenerate,
                                _ => Prompt::S38Load { eject: false },
                            });
                            return out;
                        }
                        // Load at Force Pwr Off removes the power, asked first as the power key's off is
                        b'l' | b'L' if powered && left == crate::s38_panel::ENABLE && right == crate::s38_panel::FORCE_PWR_OFF => {
                            s.prompt = Some(Prompt::S38ForceOff);
                            return out;
                        }
                        b'l' | b'L' => Some(ask(s.control.as_ref(), &Ask::Panel(PanelRequest::Load), "Load")),
                        b'd' | b'D' => {
                            s.picker = Some(diskettes::Picker::new());
                            diskettes::keys(s, &bytes[at + 1..]);
                            return out;
                        }
                        _ => None,
                    };
                    if let Some(note) = asked {
                        s.say(&note);
                        continue;
                    }
                }
                match b {
                    // the panel of the run this process is: quitting stops the machine, at once
                    // in standby (the processor has no power: nothing to lose), else asked first
                    b'q' | b'Q' | 0x03 | 0x04 if s.hosted && !s.readout.eof && !s.leaving && s.readout.machine.state() == Some("standby") => {
                        let note = stop_run(s.control.as_ref());
                        s.say(&note);
                        s.leaving = true;
                    }
                    b'q' | b'Q' | 0x03 | 0x04 if s.hosted && !s.readout.eof && !s.leaving => {
                        s.prompt = Some(Prompt::Quit);
                        return out;
                    }
                    b'q' | b'Q' | 0x03 | 0x04 if s.hosted && !s.readout.eof => {
                        s.say("stopping: the panel leaves when the machine has stopped");
                    }
                    b'q' | b'Q' | 0x03 | 0x04 => return Outcome::Quit,
                    0x0c => out = Outcome::Redraw,
                    b'l' | b'L' | b't' | b'T' => {
                        let unit = if tape { Unit::Tape } else { Unit::Optical };
                        let text = s.opens_with(unit).to_string();
                        s.say(PROMPT_KEYS);
                        s.prompt = Some(Prompt::Load { unit, text });
                        return out;
                    }
                    b'e' | b'E' => {
                        let note = media_request(s.control.as_ref(), Unit::Optical, None);
                        s.say(&note);
                    }
                    b'u' | b'U' => {
                        let note = media_request(s.control.as_ref(), Unit::Tape, None);
                        s.say(&note);
                    }
                    b's' | b'S' => {
                        s.prompt = Some(Prompt::Stop);
                        return out;
                    }
                    b'p' | b'P' => {
                        // the power button: on from standby; off asks first, and is refused
                        // here when the run would refuse it
                        if s.readout.machine.state() == Some("standby") {
                            let note = power_request(s.control.as_ref(), true);
                            s.say(&note);
                        } else if let Some(why) = s.readout.machine.power_off_refused() {
                            s.say(&format!("power off is not enabled: {why}"));
                        } else {
                            s.prompt = Some(Prompt::PowerOff);
                            return out;
                        }
                    }
                    b'k' | b'K' | b'i' | b'I' => {
                        let which = if matches!(b, b'k' | b'K') { Selection::Keylock } else { Selection::IplType };
                        let note = panel_step(s.control.as_ref(), &s.readout.machine, which);
                        s.say(&note);
                    }
                    b'f' | b'F' => {
                        s.prompt = Some(Prompt::CpFunction(String::new()));
                        keys(s, &bytes[at + 1..]);
                        return out;
                    }
                    b'3' => {
                        s.prompt = Some(Prompt::Ipl);
                        return out;
                    }
                    b'/' => {
                        // what is typed after it in the same read is the search's
                        s.say(SEARCH_KEYS);
                        s.prompt = Some(Prompt::Search(String::new()));
                        keys(s, &bytes[at + 1..]);
                        return out;
                    }
                    b'n' | b'N' => {
                        let note = s.log.search(b == b'n');
                        s.say(note.as_deref().unwrap_or(""));
                    }
                    // the search goes, and its matches' reverse image; the view stays
                    0x1b if !s.log.pattern.is_empty() => {
                        s.log.pattern.clear();
                        s.say("search cleared");
                    }
                    _ => {}
                }
            }
            out
        }
    }
}

/// The cursor keys in one read (several when a key repeats) scroll the operator log: up and
/// down a line, Page Up and Page Down a page, End back to the end.
fn log_keys(log: &mut Log, bytes: &[u8]) {
    let page = log.page.max(1) as isize;
    for key in bytes.split(|&b| b == 0x1b).skip(1) {
        match key {
            b"[A" | b"OA" => log.scroll(-1),
            b"[B" | b"OB" => log.scroll(1),
            b"[5~" => log.scroll(-page),
            b"[6~" => log.scroll(page),
            b"[F" | b"OF" | b"[4~" | b"[8~" => log.end(),
            _ => {}
        }
    }
}

/// One line of the wire into the screen.
fn take_line(s: &mut Screen, line: &str) {
    s.readout.apply(line, s.wall);
    for unit in [Unit::Optical, Unit::Tape] {
        if let Some(path) = s.loaded(unit).map(str::to_string) {
            s.last_loaded[usize::from(unit == Unit::Tape)] = Some(path);
        }
    }
}

// ---- the terminal ---------------------------------------------------------------------------

const ENTER: &str = "\x1b[?1049h\x1b[?25l\x1b[H\x1b[2J";
const LEAVE: &str = "\x1b[0m\x1b[?25h\x1b[?1049l";

/// The terminal's mode before the panel took it, and the descriptor: whoever gives it back
/// first (the guard's drop, the panic hook) takes it.
static TAKEN: Mutex<Option<(Tty, Termios)>> = Mutex::new(None);

/// Give the terminal back, once: its mode, the main screen, the cursor.
fn give_back(out: &mut dyn Write) {
    let taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some((tty, mode)) = taken {
        let _ = out.write_all(LEAVE.as_bytes());
        let _ = out.flush();
        let _ = sys::set_terminal_mode(tty, &mode);
    }
}

/// The terminal while the panel has it: the alternate screen, the cursor hidden, the keyboard
/// raw.  Dropping it gives the terminal back as it was.
pub struct Terminal {
    out: Box<dyn Write + Send>,
}

impl Terminal {
    /// Take the terminal whose keyboard is `tty` and whose screen `out` writes to.
    pub fn take(tty: Tty, mut out: Box<dyn Write + Send>) -> std::io::Result<Terminal> {
        let mode = sys::terminal_mode(tty)?;
        {
            let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
            if taken.is_some() {
                return Err(std::io::Error::new(std::io::ErrorKind::Other, "the terminal is already taken"));
            }
            *taken = Some((tty, mode));
        }
        if let Err(e) = sys::set_terminal_mode(tty, &mode.raw(1)) {
            *TAKEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err(e);
        }
        let mut term = Terminal { out: Box::new(std::io::sink()) };
        out.write_all(ENTER.as_bytes()).and_then(|_| out.flush())?; // a failure here gives it back (drop)
        term.out = out;
        Ok(term)
    }

    pub fn out(&mut self) -> &mut dyn Write {
        &mut *self.out
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        give_back(&mut *self.out);
    }
}

/// A panic gives the terminal back before it is reported, so the report is on the main screen.
pub(crate) fn hook_panics() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        give_back(&mut std::io::stdout());
        report(info);
    }));
}

/// Write `frame` over `shown` (what the screen has): the rows that differ, or all of it.
fn draw(out: &mut dyn Write, frame: &[String], shown: &mut Vec<String>, all: bool) -> std::io::Result<()> {
    let mut buf = String::new();
    if all {
        buf.push_str("\x1b[0m\x1b[H\x1b[2J");
        shown.clear();
    }
    for (i, line) in frame.iter().enumerate() {
        if shown.get(i) != Some(line) {
            buf.push_str(&format!("\x1b[{};1H{line}", i + 1));
        }
    }
    for i in frame.len()..shown.len() {
        buf.push_str(&format!("\x1b[{};1H\x1b[0m\x1b[2K", i + 1));
    }
    *shown = frame.to_vec();
    if !buf.is_empty() {
        out.write_all(buf.as_bytes())?;
        out.flush()?;
    }
    Ok(())
}

// ---- the command ------------------------------------------------------------------------------

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

/// `solstice panel DIR [--once]`: the panel in the terminal, or one frame of it as
/// plain text.  Returns the exit status.
pub fn cmd_panel(machine: &str, once: bool) -> i32 {
    use std::io::IsTerminal;
    let dir = PathBuf::from(machine);
    if !dir.is_dir() {
        eprintln!("panel: no machine directory {machine}");
        return 2;
    }
    if once || !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
        return print_once(machine, &dir, &mut std::io::stdout());
    }
    hook_panics();
    sys::install_stop_signals();
    let term = match Terminal::take(Tty::stdin(), Box::new(std::io::stdout())) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("panel: the terminal cannot be taken: {}", crate::link::strerror(&e));
            return 1;
        }
    };
    match run(term, machine, &dir, None) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("panel: {}", crate::link::strerror(&e));
            1
        }
    }
}

/// The panel until `q`: the wire into the screen, the keys, a frame when anything changed.
/// `host` is the run's state when this process is the run ([`Host`]).
fn run(mut term: Terminal, machine: &str, dir: &Path, host: Option<&AtomicU8>) -> std::io::Result<()> {
    let mut s = Screen::new(machine, Paint::from_env(&env));
    s.hosted = host.is_some();
    let retry = if s.hosted { HOSTED_RETRY } else { RETRY };
    let mut wire: Option<Receiver<Wire>> = None;
    let mut next_try = 0.0;
    let mut ended = false;
    let mut shown: Vec<String> = Vec::new();
    let mut size = (0, 0);
    let mut buf = [0u8; 512];
    let mut tail = Tail::new(dir);
    loop {
        s.wall = sys::now();
        tail.read(&mut s.log);
        if wire.is_none() && !ended && s.wall >= next_try {
            next_try = s.wall + retry;
            match attach(dir) {
                Ok((rx, client)) => {
                    wire = Some(rx);
                    s.control = Some(client);
                    s.waiting = None;
                }
                Err(why) => s.waiting = Some(if s.hosted { "the machine is coming up".to_string() } else { no_run(&why) }),
            }
        }
        if let Some(rx) = &wire {
            loop {
                match rx.try_recv() {
                    Ok(Wire::Line(line)) => take_line(&mut s, &line),
                    Ok(Wire::Answer(r)) => s.say(&answered(&r)),
                    Ok(Wire::End) | Err(mpsc::TryRecvError::Disconnected) => {
                        s.readout.ended();
                        ended = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if ended {
                wire = None;
                s.control = None;
            }
        }
        // the run this process is: over (ENDED until `q`, or at once when the operator asked to
        // quit), or ended under the panel
        match host.map(|h| h.load(Ordering::Acquire)) {
            Some(HOST_LEAVE) => return Ok(()),
            Some(HOST_OVER) if !ended => {
                if let Some(rx) = wire.take() {
                    while let Ok(w) = rx.try_recv() {
                        match w {
                            Wire::Line(line) => take_line(&mut s, &line),
                            Wire::Answer(r) => s.say(&answered(&r)),
                            Wire::End => break,
                        }
                    }
                }
                s.control = None;
                s.waiting = None;
                s.readout.ended();
                ended = true;
            }
            _ => {}
        }
        if s.leaving && ended && host.map_or(true, |h| h.load(Ordering::Acquire) != HOST_LIVE) {
            return Ok(());
        }
        let now = s.readout.meters.clock(s.wall);
        s.readout.meters.animate(now);
        // a signal is the run's while it is live; the panel leaves on one after
        if (host.is_none() || ended) && sys::take_signal().is_some() {
            return Ok(());
        }
        // a panic elsewhere gave the terminal back: draw nothing over its report
        if TAKEN.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            return Ok(());
        }
        let wsize = sys::window_size(Tty::stdout()).unwrap_or((80, 24));
        let frame = render(&s, wsize.0, wsize.1);
        draw(term.out(), &frame, &mut shown, wsize != size)?;
        size = wsize;
        // the keyboard, or a tenth of a second
        let n = solstice_host::term::read_keys(Tty::stdin(), &mut buf)?;
        if n != 0 {
            s.wall = sys::now();
            s.log.page = log_page(&s, wsize.0, wsize.1);
            match keys(&mut s, &buf[..n]) {
                // the wire ended before the run has: leave once it has
                Outcome::Quit if host.is_some_and(|h| h.load(Ordering::Acquire) == HOST_LIVE) => s.leaving = true,
                Outcome::Quit => return Ok(()),
                Outcome::Redraw => size = (0, 0),
                Outcome::Stay => {}
            }
        }
    }
}

// ---- the panel of the run this process is -----------------------------------------------------

/// Seconds between attempts to attach while the run this process is comes up.
const HOSTED_RETRY: f64 = 0.1;
const HOST_LIVE: u8 = 0;
/// The run is over: the panel shows it ENDED until `q`.
const HOST_OVER: u8 = 1;
/// The panel leaves at once.
const HOST_LEAVE: u8 = 2;

/// The front panel of the run this process is (`solstice boot`, `solstice plugin` in a
/// terminal): the terminal is taken before the run begins and the panel is drawn on a thread of
/// its own from the run's port, as `solstice panel` draws it.  `q` stops the machine.  When
/// the panel goes for any other reason (an error, a panic) the run is stopped too: a run with no
/// face would go on unseen.
pub struct Host {
    term: Option<Terminal>,
    state: Arc<AtomicU8>,
    thread: Option<JoinHandle<()>>,
}

impl Host {
    /// The terminal, for the panel, when the keyboard and the screen are one; `None` leaves the
    /// terminal to the run's own lines.
    pub fn take() -> Option<Host> {
        use std::io::IsTerminal;
        if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
            return None;
        }
        hook_panics();
        let term = Terminal::take(Tty::stdin(), Box::new(std::io::stdout())).ok()?;
        Some(Host { term: Some(term), state: Arc::new(AtomicU8::new(HOST_LIVE)), thread: None })
    }

    /// Draw the panel of the run of the machine in `dir` (its session open; the port comes up
    /// when power is applied).  `machine` is the directory as the operator named it.
    pub fn start(&mut self, machine: &str, dir: &Path) {
        let Some(term) = self.term.take() else { return };
        let (machine, dir, state) = (machine.to_string(), dir.to_path_buf(), self.state.clone());
        self.thread = Some(std::thread::spawn(move || {
            let drawn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(term, &machine, &dir, Some(&state))));
            if let Ok(Err(e)) = &drawn {
                eprintln!("panel: {}", crate::link::strerror(e));
            }
            if state.load(Ordering::Acquire) == HOST_LIVE {
                let _ = sys::interrupt(std::process::id() as i32);
            }
        }));
    }

    /// The run is over: the panel shows it ENDED until the operator quits (at once when they
    /// already asked to).
    pub fn finish(mut self) {
        self.state.store(HOST_OVER, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Host {
    /// A run that went without [`Host::finish`] (a panic): the panel leaves at once.
    fn drop(&mut self) {
        self.state.store(HOST_LEAVE, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Attach to the panel of the machine in `machine` for one picture, or say on stderr why there
/// is nothing to attach to.
pub(crate) fn attach_once(machine: &Path) -> Option<Receiver<Wire>> {
    match attach(machine) {
        Ok((rx, _)) => Some(rx),
        Err(why) => {
            eprintln!("{}", crate::feed::unattached_message(machine, &why));
            None
        }
    }
}

/// [`SETTLE`] seconds of the wire, or until it ends: each line to `take` with the wall clock it
/// arrived at, and `None` for the end.
pub(crate) fn settle(rx: &Receiver<Wire>, take: &mut dyn FnMut(Option<&str>, f64)) {
    let start = sys::now();
    loop {
        let left = start + SETTLE - sys::now();
        if left <= 0.0 {
            break;
        }
        match rx.recv_timeout(Duration::from_secs_f64(left)) {
            Ok(Wire::Line(line)) => take(Some(&line), sys::now()), // a sample is stamped when it arrives
            Ok(Wire::Answer(_)) => {}
            Ok(Wire::End) | Err(RecvTimeoutError::Disconnected) => {
                take(None, sys::now());
                break;
            }
            Err(RecvTimeoutError::Timeout) => break,
        }
    }
}

/// One frame as plain text of the panel of the machine in `dir`, after [`SETTLE`] seconds of
/// the wire; `machine` is the directory as the operator named it.
pub fn print_once(machine: &str, dir: &Path, out: &mut dyn Write) -> i32 {
    let Some(rx) = attach_once(dir) else { return 2 };
    let mut paint = Paint::from_env(&env);
    paint.colour = Colour::None;
    paint.pad = false;
    let mut s = Screen::new(machine, paint);
    settle(&rx, &mut |line, wall| {
        s.wall = wall;
        match line {
            Some(line) => take_line(&mut s, line),
            None => s.readout.ended(),
        }
    });
    s.wall = sys::now();
    let now = s.readout.meters.clock(s.wall);
    s.readout.meters.animate(now);
    let width = sys::window_size(Tty::stdout()).map(|(c, _)| c).or_else(|| env("COLUMNS").and_then(|c| c.parse().ok())).unwrap_or(80);
    for line in render(&s, width, usize::MAX) {
        if writeln!(out, "{line}").is_err() {
            break;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIRE: &str = include_str!("../testdata/panel-wire.txt");

    /// The run's wire, its first seconds, read at a tenth of a second a line.
    fn screen(paint: Paint) -> Screen {
        let mut s = Screen::new("/srv/solstice/machines/building2/ansi-1", paint);
        for (i, line) in WIRE.lines().enumerate() {
            s.wall = 1000.0 + i as f64 * 0.01;
            take_line(&mut s, line);
        }
        s.wall += 0.05;
        let now = s.readout.meters.clock(s.wall);
        s.readout.meters.animate(now);
        s
    }

    fn plain() -> Paint {
        Paint { colour: Colour::None, pad: false, ascii: false }
    }

    #[test]
    fn the_frame_at_80_by_24() {
        let s = screen(plain());
        let f = render(&s, 80, 24);
        assert!(f.len() <= 24, "{}", f.join("\n"));
        assert!(f.iter().all(|l| l.chars().count() <= 80), "{}", f.join("\n"));
        assert!(f[0].starts_with("solstice   ansi-1 - 5250 console 127.0.0.1:2381") && f[0].ends_with("LIVE"), "{}", f[0]);
        // C6004100 on the glass, in 5 x 7 dots under its header, two dots to a cell; the wire
        // names no panel, so the IPL type's and the keylock's characters are dark
        let head = f.iter().position(|l| l.starts_with("  SYSTEM REFERENCE CODE")).expect("the glass's headers");
        assert!(f[head].contains("IPL TYPE") && f[head].ends_with("KEYSWITCH"), "{}", f[head]);
        assert_eq!(
            f[head + 1..head + 5],
            [
                "  ▄▀▀▀▄   ▄▀▀   ▄▀▀▀▄  ▄▀▀▀▄    ▄█    ▄█    ▄▀▀▀▄  ▄▀▀▀▄",
                "  █      █▄▄▄   █ ▄▀█  █ ▄▀█  ▄▀ █     █    █ ▄▀█  █ ▄▀█",
                "  █   ▄  █   █  █▀  █  █▀  █  ▀▀▀█▀    █    █▀  █  █▀  █",
                "   ▀▀▀    ▀▀▀    ▀▀▀    ▀▀▀      ▀    ▀▀▀    ▀▀▀    ▀▀▀",
            ],
            "{}",
            f.join("\n")
        );
        assert!(f.iter().any(|l| l.starts_with("  STEP 20662981") && l.ends_with("POSTINGS 1")), "{}", f.join("\n"));
        let cpu = f.iter().find(|l| l.starts_with("  PROCESSOR")).expect("the processor's bar");
        assert_eq!(cpu.matches('█').count(), s.readout.meters.lit("cpu"));
        assert!(s.readout.meters.lit("cpu") >= 1);
        // lamp 10 is the highest the bar has read, not the declared 32.0M/s
        assert!(cpu.contains("  of ") && !cpu.ends_with("of 32.0M/s"), "{cpu}");
        assert!(f.iter().any(|l| l.trim_end() == "  ●  RUNNING"), "the state in the head: {}", f.join("\n"));
        assert!(!f.iter().any(|l| l.starts_with("  ● STATE")), "and not again among the chassis's rows");
        assert!(f.iter().any(|l| l == "  ● DIR      /srv/solstice/machines/building2/ansi-1"), "the machine's directory whole: {}", f.join("\n"));
        assert!(f.iter().any(|l| l == "  ● DASD     6607-050   LOCKED"), "its image in the machine's directory; no per-unit metric, no lamp: {}", f.join("\n"));
        assert!(f.iter().any(|l| l.starts_with("  ○ TAPE     no cartridge")));
        assert_eq!(f.last().unwrap(), "l/e disc  t/u tape  p power  k key  i IPL  f function  3 fn 03  s stop  q quit", "80 columns: the drives' keys paired");
    }

    /// A System/38's wire: its operator/service panel drawn in IBM's layout in place of the
    /// reference code, its MACHINE row left out.
    #[test]
    fn a_system_38s_panel_is_drawn_in_its_layout() {
        let mut s = screen(plain());
        take_line(&mut s, "MACHINE| s38 switches 5 0 maintenance off power on checks machine indicator 0821 manual on run off io off");
        let f = render(&s, 80, 40);
        let top = f.iter().position(|l| l == "  OPERATOR/SERVICE PANEL").expect("the panel's title");
        assert_eq!(
            f[top + 1..top + 11],
            [
                "  Control                     Power  Thermal  SCA    Machine",
                "  Supply                      Check  Check    Check  Check",
                "    ●                           ○      ○      ○      ●",
                "                              0  1  2  3    4  5  6  7",
                "                              ○  ○  ○  ○    ●  ○  ○  ○",
                "  Run     I/O     Manual      8  9  10 11   12 13 14 15",
                "   ○       ○       ●          ○  ○  ●  ○    ○  ○  ○  ●     0821",
                "",
                "  LEFT 5 IMPL    RIGHT 0 Normal    MAINTENANCE MODE OFF",
                "  AUTO-IMPL OFF    POWER ON",
            ],
            "{}",
            f.join("\n")
        );
        assert!(!f.iter().any(|l| l.contains("SYSTEM REFERENCE CODE")), "no SRC on a System/38");
        assert!(!f.iter().any(|l| l.contains(" S/38 ")), "nor the panel's MACHINE row");
        assert!(f.len() <= 40 && f.iter().all(|l| l.chars().count() <= 80));
        assert_eq!(f.last().unwrap(), "t/u tape [/] left {/} right m maint a auto l Load p power d disk s stop q quit", "its keys: its switches, Load and diskettes; no disc, keyswitch, IPL type or function");
    }

    #[test]
    fn the_frame_at_132_by_43_uses_the_room() {
        let s = screen(Paint { colour: Colour::Ansi256, pad: true, ascii: false });
        let f = render(&s, 132, 43);
        assert_eq!(f.len(), 43);
        let text: Vec<String> = f.iter().map(|l| visible(l)).collect();
        assert!(text.iter().all(|l| l.chars().count() == 132), "every line the screen's width");
        assert!(f[0].contains("\x1b[0;48;5;232;"), "{:?}", f[0]);
        // the dot-matrix characters: four rows of half blocks under the headers, the lit dots
        // bright, the unlit ones there in the ghost ink, and a cell half lit in the one on the other
        // the processor's power under the head: the lamp lit, the state in reverse image
        assert!(text[1].starts_with("  ●  RUNNING "), "{}", text[1]);
        assert!(f[1].contains("\x1b[0;48;5;232;1;7;38;5;159m RUNNING "), "{:?}", f[1]);
        assert!(text[3].trim_start().starts_with("SYSTEM REFERENCE CODE"), "{}", text[3]);
        assert!(f[4..8].iter().all(|l| l.contains("\x1b[0;48;5;232;38;5;116m") && l.contains("\x1b[0;48;5;232;38;5;235m")), "the lit dots in their ink, the unlit ones in the ghost ink");
        assert!(f[4].contains("\x1b[0;48;5;232;38;5;116;48;5;235m"), "a cell half lit: {:?}", f[4]);
        assert!(text[4..8].iter().all(|l| l.chars().filter(|c| "█▀▄".contains(*c)).count() == 50), "ten characters of five cells a row, lit or not");
        assert!(text.iter().any(|l| l.contains("IDLE") && l.contains("FAULTS")), "four cells a row");
        assert!(text.iter().any(|l| l.starts_with("ACTIVITY") && l.trim_end().ends_with("RATE / HIGHEST SEEN AT LED 10")));
        assert!(text.iter().any(|l| l.starts_with("MACHINE") && l.trim_end().ends_with("RUNNING")));
        assert!(text.iter().any(|l| l.trim_end() == "  ● DIR      /srv/solstice/machines/building2/ansi-1"), "the whole path");
        let cpu = f.iter().find(|l| visible(l).starts_with("  PROCESSOR")).unwrap();
        assert_eq!(cpu.matches("\x1b[0;48;5;232;1;38;5;159m██").count(), s.readout.meters.lit("cpu"), "lit lamps two wide: {cpu:?}");
        assert_eq!(cpu.matches("\x1b[0;48;5;232;38;5;235m██").count(), 10 - s.readout.meters.lit("cpu"), "the rest there, unlit");
        assert_eq!(text.last().unwrap().trim_end(), "l/e disc  t/u tape  p power  k keyswitch  i IPL type  f Control Panel Function  3 fn 03  s stop  q quit", "paired drives leave room for the full panel labels");
    }

    #[test]
    fn a_short_terminal_keeps_the_glass_the_bars_and_the_keys() {
        let s = screen(plain());
        for (w, h) in [(80, 24), (80, 20), (60, 14), (40, 6), (20, 2)] {
            let f = render(&s, w, h);
            assert!(f.len() <= h && f.iter().all(|l| l.chars().count() <= w), "{w}x{h}:\n{}", f.join("\n"));
            assert!(f.last().unwrap().starts_with("l/e disc"), "{w}x{h}");
        }
        let f = render(&s, 80, 16);
        assert!(f.iter().any(|l| l.starts_with("  SRC C6004100")), "the code on one line when the characters do not fit");
        assert!(f.iter().any(|l| l.starts_with("  PROCESSOR")) && f.iter().any(|l| l.starts_with("  BUS")));
        assert!(f[1].starts_with("  ●  RUNNING"), "the processor's power is kept: {}", f[1]);
        assert!(f.iter().any(|l| l.starts_with("  ○ TAPE")));
        assert!(!f.iter().any(|l| l.contains("IDLE") || l.starts_with("ACTIVITY")), "the cells and the heads give way first:\n{}", f.join("\n"));
    }

    #[test]
    fn without_colour_or_utf8_the_frame_degrades() {
        let s = screen(Paint { colour: Colour::None, pad: true, ascii: true });
        let f = render(&s, 80, 24);
        assert!(f.iter().all(|l| l.is_ascii() && !l.contains('\x1b') && l.chars().count() == 80), "{}", f.join("\n"));
        // the characters in # where a dot is lit; with no colour an unlit dot is not drawn
        let head = f.iter().position(|l| l.starts_with("  SYSTEM REFERENCE CODE")).expect("the glass's headers");
        assert_eq!(f[head + 1].trim_end(), "   ###     ##    ###    ###      #     #     ###    ###");
        assert_eq!(f[head + 4].trim_end(), "  #      ####   # # #  # # #  #  #     #    # # #  # # #");
        let env = |k: &str| match k {
            "TERM" => Some("xterm-256color".to_string()),
            "NO_COLOR" => Some("1".to_string()),
            "LANG" => Some("en_US.UTF-8".to_string()),
            _ => None,
        };
        assert_eq!(Paint::from_env(&env), Paint { colour: Colour::None, pad: true, ascii: false });
        // no locale: the characters are ASCII where the host judges by the locale (a Unix
        // host); a Windows console shows every character
        let env = |k: &str| (k == "TERM").then(|| "xterm".to_string());
        let ascii = !solstice_host::term::abilities_from(&env).unicode;
        assert_eq!(Paint::from_env(&env), Paint { colour: Colour::Ansi16, pad: true, ascii });
    }

    /// The run's wire with a printer declared, and a sample of a job printing.
    fn printing(s: &mut Screen) {
        for line in [
            "ACT| M prtb counter bytes 45056 printer - PRINTER",
            "ACT| M prto counter writes - printer prtb PRINTER OPS",
            "MACHINE| printer 3.0 3812-1 bound jobs 3 pages 14 output /srv/solstice/machines/building2/ansi-1/printers/3.0",
        ] {
            take_line(s, line);
        }
        let (t, wall) = (s.readout.meters.t, s.wall);
        for (dt, sample) in [(0.6, "prtb:0 prto:0"), (1.2, "prtb:0 prto:0"), (1.3, "prtb:4096 prto:2")] {
            s.wall = wall + dt;
            take_line(s, &format!("ACT| S {:.3} cpu:29200000 {sample}", t + dt));
        }
    }

    #[test]
    fn a_printers_jobs_and_pages_are_beside_its_bar_and_its_folder_on_its_machine_row() {
        let mut s = screen(plain());
        printing(&mut s);
        let f = render(&s, 132, 43);
        let row = |label: &str| f.iter().position(|l| l.starts_with(&format!("  {label} "))).unwrap_or_else(|| panic!("{label}: {}", f.join("\n")));
        assert!(row("TAPE") < row("PRINTER") && row("PRINTER") < row("BUS"), "{}", f.join("\n"));
        let bar = &f[row("PRINTER")];
        assert!(bar.starts_with("  PRINTER     ●"), "a write blinked the lamp: {bar}");
        assert!(s.readout.meters.lit("prtb") >= 1 && bar.contains("KB/s"), "{bar}");
        assert!(bar.contains("  of ") && bar.trim_end().ends_with("JOBS 3   PAGES 14"), "with room, after the full scale: {bar}");
        // at 80 columns, counts that do not fit beside the full scale take its place
        let narrow = render(&s, 80, 43);
        let bar = narrow.iter().find(|l| l.starts_with("  PRINTER ")).unwrap();
        assert!(bar.contains("  of ") && bar.trim_end().ends_with("JOBS 3   PAGES 14") && bar.chars().count() <= 80, "{bar}");
        take_line(&mut s, "MACHINE| printer 3.0 3812-1 bound jobs 1234 pages 123456 output /srv/solstice/machines/building2/ansi-1/printers/3.0");
        let narrow = render(&s, 80, 43);
        let bar = narrow.iter().find(|l| l.starts_with("  PRINTER ")).unwrap();
        assert!(!bar.contains("  of ") && bar.trim_end().ends_with("JOBS 1,234   PAGES 123,456") && bar.chars().count() <= 80, "{bar}");
        // the MACHINE row: its address, device and folder, lit while a writer holds it
        let machine = f.iter().find(|l| l.starts_with("  ● PRINTER ")).unwrap_or_else(|| panic!("{}", f.join("\n")));
        assert_eq!(machine.trim_end(), "  ● PRINTER  3.0   3812-1   /srv/solstice/machines/building2/ansi-1/printers/3.0");
        assert!(!f.iter().any(|l| l.contains("PRINT JOBS") || l.contains("PRINTER OPS")), "no cells for the printer");
    }

    #[test]
    fn a_disk_units_lamp_lights_when_it_is_used() {
        let mut s = screen(plain());
        for n in 0..2 {
            take_line(&mut s, &format!("ACT| M dasd{n} counter ops - dasd-unit - DASD {}", n + 1));
        }
        take_line(&mut s, "MACHINE| dasd /srv/solstice/machines/building2/ansi-1/storage/dasd1.img locked unit 6607-050 n 1");
        let (t, wall) = (s.readout.meters.t, s.wall);
        for (dt, sample) in [(0.05, "dasd0:0 dasd1:0"), (0.4, "dasd0:3 dasd1:0")] {
            s.wall = wall + dt;
            take_line(&mut s, &format!("ACT| S {:.3} cpu:29200000 {sample}", t + dt));
        }
        let f = render(&s, 80, 43);
        let dasd = f.iter().find(|l| l.starts_with("  ● DASD ")).unwrap_or_else(|| panic!("{}", f.join("\n")));
        assert_eq!(dasd.trim_end(), "  ● DASD     ● ○   6607-050 x2   LOCKED", "unit 1 busy, unit 2 quiet");
    }

    #[test]
    fn the_end_of_the_wire_keeps_the_frame_and_the_meters_fall() {
        let mut s = screen(plain());
        assert!(s.readout.meters.lit("cpu") >= 1);
        s.readout.ended();
        for dt in [0.2, 0.5, 1.0, 3.0] {
            s.wall += dt;
            let now = s.readout.meters.clock(s.wall);
            s.readout.meters.animate(now);
        }
        assert_eq!(s.readout.meters.lit("cpu"), 0);
        assert_eq!(s.readout.meters.peak_led("cpu"), 0);
        let f = render(&s, 80, 24);
        assert!(f[0].ends_with("EMULATOR ENDED"), "{}", f[0]);
        assert!(f.iter().any(|l| l.contains("SYSTEM REFERENCE CODE")) && f.iter().any(|l| l.contains("▄▀▀▀▄")), "the last display stays");
        // (at 24 lines the section heads give way to the characters; with room they say it too)
        let f = render(&s, 80, 32);
        assert!(f.iter().any(|l| l.starts_with("MACHINE") && l.ends_with("EMULATOR ENDED")), "{}", f.join("\n"));
    }

    /// The panel of the run this process is: `q` (and Ctrl-C) stops the machine, asking first,
    /// and the panel leaves once the run has ended; a viewer's `q` only leaves.
    #[test]
    fn quitting_the_hosted_panel_stops_the_machine() {
        let srv = crate::control::testing::Served::new("ansi-quit");
        let mut s = screen(plain());
        assert_eq!(keys(&mut s, b"q"), Outcome::Quit, "a viewer leaves at once");
        s.hosted = true;
        s.control = Some(attach(&srv.dir).unwrap().1);
        assert_eq!(keys(&mut s, b"q"), Outcome::Stay);
        assert_eq!(s.prompt, Some(Prompt::Quit));
        assert!(render(&s, 80, 24).last().unwrap().starts_with("quit: this stops the machine"));
        keys(&mut s, b"n");
        assert_eq!((s.prompt.clone(), s.note.as_str(), s.leaving), (None, "the machine runs on", false));
        keys(&mut s, &[0x03]);
        assert_eq!(s.prompt, Some(Prompt::Quit), "Ctrl-C is the same key");
        keys(&mut s, b"y");
        assert!(s.leaving && s.prompt.is_none());
        assert_eq!(srv.command(), crate::control::Command::Stop, "the run's own clean stop, asked on its port");
        assert_eq!(keys(&mut s, b"q"), Outcome::Stay, "already stopping");
        assert_eq!(s.note, "stopping: the panel leaves when the machine has stopped");
        s.readout.ended();
        assert_eq!(keys(&mut s, b"q"), Outcome::Quit, "the run has ended: q leaves");
        // in standby the processor has no power: q stops the run and leaves, unasked
        let mut s = screen(plain());
        s.hosted = true;
        s.control = Some(attach(&srv.dir).unwrap().1);
        take_line(&mut s, "MACHINE| state standby 0 3.0");
        assert_eq!(keys(&mut s, b"q"), Outcome::Stay);
        assert!(s.prompt.is_none() && s.leaving, "{:?}", s.prompt);
        assert_eq!(srv.command(), crate::control::Command::Stop);
    }

    /// A screen of a run whose operator log has `n` lines, `line 1` the oldest.
    fn logged(n: usize) -> Screen {
        let mut s = screen(Paint { colour: Colour::None, pad: true, ascii: false });
        for i in 1..=n {
            s.log.push(&format!("[2026-10-09T10:00:00    {i:>4}.0s     0.00M] RUN      line {i}"));
        }
        s
    }

    #[test]
    fn the_free_rows_show_the_end_of_the_operator_log() {
        let s = logged(100);
        let f = render(&s, 132, 43);
        assert_eq!(f.len(), 43);
        let head = f.iter().position(|l| l.starts_with("OPERATOR LOG")).expect("the log's head");
        assert!(f[head].trim_end().ends_with("↑↓ PgUp PgDn scroll   / search"), "{}", f[head]);
        assert!(f[head - 1].trim().is_empty() && visible(&f[head - 2]).starts_with("  "), "a blank row before it, the glass above");
        assert!(f[41].trim_end().ends_with("RUN      line 100"), "the last line just above the keys: {}", f[41]);
        assert_eq!(log_page(&s, 132, 43), 41 - head);
        assert!(f[head + 1].trim_end().ends_with(&format!("line {}", 100 - (41 - head) + 1)));
        // no free rows: no log; one frame as plain text: none either
        assert!(!render(&s, 80, 20).iter().any(|l| l.starts_with("OPERATOR LOG")));
        let mut once = logged(3);
        once.paint.pad = false;
        assert!(!render(&once, 132, usize::MAX).iter().any(|l| l.starts_with("OPERATOR LOG")));
    }

    #[test]
    fn a_long_log_line_wraps_indented_and_its_matches_are_marked() {
        let rows = log_line("[stamp] 0123456789abcdefghij", "", 12);
        let text: Vec<String> = rows.iter().map(|r| r.paint(12, &plain())).collect();
        assert_eq!(text, ["[stamp] 0123", "    456789ab", "    cdefghij"]);
        assert_eq!(rows[0].0[0], (Ink::Dim, "[stamp]".to_string()), "the stamp dim");
        let rows = log_line("[t] Disc LOADED, disc", "DISC", 80);
        let marked: Vec<&str> = rows[0].0.iter().filter(|(ink, _)| *ink == Ink::Badge).map(|(_, t)| t.as_str()).collect();
        assert_eq!(marked, ["Disc", "disc"], "case not regarded");
    }

    #[test]
    fn the_cursor_keys_scroll_the_log_and_end_follows_it() {
        let mut s = logged(100);
        s.log.page = 10;
        assert!(s.log.following());
        keys(&mut s, b"\x1b[A\x1b[A\x1b[A"); // up, repeated in one read
        assert_eq!(s.log.bottom(), Some(96));
        keys(&mut s, b"\x1b[5~");
        assert_eq!(s.log.bottom(), Some(86));
        let f = render(&s, 132, 43);
        assert!(f.iter().any(|l| l.contains("line 87 of 100   ↑↓ scroll   End follows")), "{}", f.join("\n"));
        // new lines do not move the view
        s.log.push("line 101");
        assert_eq!(s.log.bottom(), Some(86));
        keys(&mut s, b"\x1bOB");
        assert_eq!(s.log.bottom(), Some(87));
        keys(&mut s, b"\x1b[F");
        assert!(s.log.following() && s.log.bottom() == Some(100));
        // down at the end, up at the start: no further
        keys(&mut s, b"\x1b[B");
        assert!(s.log.following());
        s.log.scroll(-1000);
        assert_eq!(s.log.bottom(), Some(0));
    }

    #[test]
    fn slash_searches_the_log_back_and_n_again() {
        let mut s = logged(100);
        keys(&mut s, b"n");
        assert!(s.note.starts_with("no search yet"), "{}", s.note);
        keys(&mut s, b"/");
        assert_eq!((s.prompt.clone(), s.note.as_str()), (Some(Prompt::Search(String::new())), SEARCH_KEYS));
        keys(&mut s, b"LINE 9x");
        keys(&mut s, &[0x7f]);
        assert!(render(&s, 80, 24).last().unwrap().starts_with("search the operator log back for: LINE 9"));
        keys(&mut s, b"\r");
        assert_eq!((s.prompt.clone(), s.log.bottom()), (None, Some(98)), "line 99, the latest match, the end searched too");
        keys(&mut s, b"n");
        assert_eq!(s.log.bottom(), Some(97));
        keys(&mut s, b"N");
        assert_eq!(s.log.bottom(), Some(98));
        for _ in 0..10 {
            keys(&mut s, b"n");
        }
        assert_eq!(s.log.bottom(), Some(8), "line 9, after lines 98 to 90");
        keys(&mut s, b"n");
        assert_eq!(s.log.bottom(), Some(8));
        assert_eq!(s.note, "nothing earlier matches \"LINE 9\" in the operator log");
        // an empty search repeats the last; Esc cancels
        keys(&mut s, b"\x1b[F");
        keys(&mut s, b"/");
        keys(&mut s, b"\r");
        assert_eq!(s.log.bottom(), Some(98));
        keys(&mut s, b"/");
        keys(&mut s, b"\x1b");
        assert_eq!((s.prompt.clone(), s.note.as_str()), (None, "search cancelled"));
        // typed fast, in one read
        keys(&mut s, b"/line 42\r");
        assert_eq!((s.prompt.clone(), s.log.bottom()), (None, Some(41)));
        // Esc clears the search, its matches drawn plain again, and leaves the view where it is
        assert!(render(&s, 100, 40).iter().any(|row| row.contains("Esc clears")));
        assert!(render(&s, 80, 40).iter().any(|row| row.contains("n/N \"line 42\"   line 42 of 100")), "no room for it at 80 columns, scrolled back");
        keys(&mut s, b"\x1b");
        assert_eq!((s.log.pattern.as_str(), s.log.bottom(), s.note.as_str()), ("", Some(41), "search cleared"));
        assert!(!render(&s, 100, 40).iter().any(|row| row.contains("Esc clears")));
        keys(&mut s, b"n");
        assert!(s.note.starts_with("no search yet"), "{}", s.note);
    }

    #[test]
    fn the_tail_reads_the_log_as_it_is_written_and_a_new_sessions_afresh() {
        let dir = std::env::temp_dir().join(format!("solstice-ansi-tail-{}", std::process::id()));
        let sessions = dir.join(crate::session::SESSIONS);
        std::fs::create_dir_all(sessions.join("a")).unwrap();
        std::fs::create_dir_all(sessions.join("b")).unwrap();
        let path = sessions.join("a").join("operator.log");
        let mut tail = Tail::new(&dir);
        let mut log = Log::default();
        tail.read(&mut log);
        assert_eq!(log.len(), 0, "no session yet");
        crate::session::point_current(&dir, "a").unwrap();
        std::fs::write(&path, "one\ntwo\nthr").unwrap();
        tail.read(&mut log);
        assert_eq!(log.lines, ["one", "two"], "a line not yet ended waits");
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"ee\tx\r\n").unwrap();
        tail.read(&mut log);
        assert_eq!(log.lines, ["one", "two", "three x"]);
        // the next session writes its own, and current names it
        std::fs::write(sessions.join("b").join("operator.log"), "new\n").unwrap();
        crate::session::point_current(&dir, "b").unwrap();
        tail.read(&mut log);
        assert_eq!(log.lines, ["new"]);
        // a long log already written when the panel first reads: its last LOG_FIRST_READ bytes,
        // the line they cut not shown
        let n = LOG_FIRST_READ / 1024 + 100;
        let long: String = (0..n).map(|i| format!("{:<1023}\n", format!("line {i}"))).collect();
        std::fs::write(sessions.join("a").join("operator.log"), &long).unwrap();
        crate::session::point_current(&dir, "a").unwrap();
        let mut fresh = Tail::new(&dir);
        let mut log = Log::default();
        fresh.read(&mut log);
        let shown: Vec<&str> = log.lines.iter().map(|l| l.trim_end()).collect();
        let from = 100 + 1; // the cut falls at a line's start, and that line is not shown
        let expected: Vec<String> = (from..n).map(|i| format!("line {i}")).collect();
        assert_eq!(shown, expected);
        crate::remove_test_dir(&dir);
    }

    /// A System/38's panel: `[` `]` turn the left rotary switch, `{` `}` the right, `m` flips
    /// the maintenance mode switch, `l` presses Load (asking first at an IMPL position with the
    /// power on), `d` changes a magazine or a slot; each asked of the run as the control port's
    /// request.  An AS/400's panel has none of these.
    #[test]
    fn a_system_38_panel_turns_its_switches_and_presses_load() {
        use crate::control::Command;
        use crate::media::{Location, MediaRequest};
        let srv = crate::control::testing::Served::new("ansi-s38");
        let mut s = screen(plain());
        let (rx, client) = attach(&srv.dir).unwrap();
        s.control = Some(client);
        let answer = || loop {
            if let Wire::Answer(_) = rx.recv_timeout(Duration::from_secs(2)).expect("an answer") {
                return;
            }
        };
        let switches = |l: Option<u8>, r: Option<u8>, m: Option<bool>| Command::Panel(PanelRequest::Switches { left: l, right: r, maintenance: m });
        // an AS/400's panel: the S/38's keys do nothing
        keys(&mut s, b"[]{}m");
        assert!(srv.none());
        // standby, both switches at 0 Normal
        take_line(&mut s, "MACHINE| s38 switches 0 0 maintenance off power off checks - indicator 0000 manual off run off io off");
        keys(&mut s, b"]");
        assert_eq!(s.note, "asked: left rotary switch to 1 (Alt IMPL Abbr)");
        assert_eq!(srv.command(), switches(Some(1), None, None));
        answer();
        keys(&mut s, b"[");
        assert_eq!(srv.command(), switches(Some(15), None, None), "back from 0 is F");
        answer();
        keys(&mut s, b"}");
        assert_eq!(srv.command(), switches(None, Some(1), None));
        answer();
        keys(&mut s, b"m");
        assert_eq!(srv.command(), switches(None, None, Some(true)));
        answer();
        // Load with the power off goes to the run, which refuses it; with the power on at an
        // IMPL position it asks first
        keys(&mut s, b"l");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::Load));
        answer();
        take_line(&mut s, "MACHINE| s38 switches 2 0 maintenance on power on checks - indicator 0000 manual off run on io off");
        keys(&mut s, b"l");
        assert_eq!(s.prompt, Some(Prompt::S38Load { eject: false }));
        assert!(render(&s, 80, 24).last().unwrap().starts_with("press Load: the processor stops where it stands"));
        keys(&mut s, b"n");
        assert_eq!((s.prompt.clone(), s.note.as_str()), (None, "Load not pressed"));
        assert!(srv.none());
        keys(&mut s, b"l");
        keys(&mut s, b"y");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::Load));
        answer();
        keys(&mut s, b"m");
        assert_eq!(srv.command(), switches(None, None, Some(false)), "the switch flips from where the wire says it stands");
        answer();
        // Eject Diskette (8 Save/Restore, 0 Normal) resets the system: asked first, in its own words
        take_line(&mut s, "MACHINE| s38 switches 8 0 maintenance off power on checks - indicator 0000 manual off run on io off");
        keys(&mut s, b"l");
        assert_eq!(s.prompt, Some(Prompt::S38Load { eject: true }));
        assert!(render(&s, 80, 24).last().unwrap().starts_with("press Load, Eject Diskette: the system is reset where it stands"));
        keys(&mut s, b"n");
        assert_eq!((s.prompt.clone(), s.note.as_str()), (None, "Load not pressed"));
        // Load at an IMPL with the right switch at C says what the IMPL is asked for
        take_line(&mut s, "MACHINE| s38 switches 5 C maintenance off power on checks - indicator 0000 manual off run on io off");
        keys(&mut s, b"l");
        assert_eq!(s.prompt, Some(Prompt::S38Regenerate));
        assert!(render(&s, 80, 24).last().unwrap().starts_with("press Load: the IMPL asks for the address regeneration"));
        keys(&mut s, b"y");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::Load));
        answer();
        // Load at 3 Enable, 4 Force Pwr Off asks first too, and y presses it
        take_line(&mut s, "MACHINE| s38 switches 3 4 maintenance off power on checks - indicator 0000 manual off run on io off");
        keys(&mut s, b"l");
        assert_eq!(s.prompt, Some(Prompt::S38ForceOff));
        assert!(render(&s, 80, 24).last().unwrap().starts_with("press Load: Force Pwr Off removes the system's power"));
        keys(&mut s, b"n");
        assert_eq!((s.prompt.clone(), s.note.as_str()), (None, "Load not pressed"));
        assert!(srv.none());
        keys(&mut s, b"l");
        keys(&mut s, b"y");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::Load));
        answer();
        // off 0 Normal the right switch makes it another setting: the run's to refuse, not asked
        take_line(&mut s, "MACHINE| s38 switches 8 2 maintenance off power on checks - indicator 0000 manual off run on io off");
        keys(&mut s, b"l");
        assert_eq!((s.prompt.clone(), srv.command()), (None, Command::Panel(PanelRequest::Load)));
        answer();
        // the keys line names them; at 80 columns, short
        let line = render(&s, 80, 24).last().unwrap().clone();
        assert!(line.contains("[/] left") && line.contains("{/} right") && line.contains("m maint") && line.contains("l Load") && line.contains("d disk"), "{line}");
        // the diskette drive: `d` shows it in place of the glass, every line within 80 columns
        take_line(&mut s, "MACHINE| diskette M2 13 SLV2C SLV2C.imd");
        keys(&mut s, b"d");
        assert!(s.picker.is_some());
        let f = render(&s, 80, 24);
        assert!(f.len() <= 24 && f.iter().all(|l| visible(l).chars().count() <= 80), "{}", f.join("\n"));
        assert!(f[0].starts_with("DISKETTE DRIVE"), "{}", f[0]);
        assert!(f.iter().any(|l| l.contains("  M2    1 -") && l.contains(" 3 SLV2C")), "{}", f.join("\n"));
        assert!(f.last().unwrap().contains("Enter load") && f.last().unwrap().contains("e eject"), "{}", f.join("\n"));
        // down twice, left: magazine 2 whole; e empties it
        keys(&mut s, b"\x1b[B\x1b[B\x1b[D");
        assert!(render(&s, 80, 24).iter().any(|l| l.starts_with("  M2    magazine M2: 1 diskette")), "{}", render(&s, 80, 24).join("\n"));
        keys(&mut s, b"e");
        assert_eq!(srv.command(), Command::Media(MediaRequest::Diskettes { location: Location::M2, files: Vec::new() }));
        answer();
        keys(&mut s, b"\x1b");
        assert!(s.picker.is_none(), "Esc closes the drive");
        // a file for I/O slot 1: the list opens where the last load was, its diskettes by volume
        let dir = std::env::temp_dir().join(format!("solstice-ansi-picker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        solstice_media::s38_diskette::blank(&dir.join("blank.imd"), solstice_formats::imd::Format::TwoD1K, "01/01/2026 00:00:00").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        s.diskette_dir = Some(dir.clone());
        keys(&mut s, b"d\x1b[B\x1b[B\x1b[B\x1b[B\r");
        let f = render(&s, 80, 24);
        assert!(f.iter().all(|l| visible(l).chars().count() <= 80), "{}", f.join("\n"));
        assert!(f.iter().any(|l| l.contains("load S1: one .imd file")), "{}", f.join("\n"));
        assert!(f.iter().any(|l| l.contains("sub/")) && f.iter().any(|l| l.contains("blank.imd") && l.contains("unlabeled")) && !f.iter().any(|l| l.contains("notes.txt")), "{}", f.join("\n"));
        // the path line: a name typed narrows the list, and Enter loads the one it names
        keys(&mut s, b"bla");
        assert!(render(&s, 80, 24).iter().any(|l| l.starts_with("  path ") && l.contains("/bla")), "{}", render(&s, 80, 24).join("\n"));
        keys(&mut s, b"\r");
        assert_eq!(srv.command(), Command::Media(MediaRequest::Diskettes { location: Location::Slot(1), files: vec![(21, dir.join("blank.imd"))] }));
        answer();
        assert!(s.picker.as_ref().is_some_and(|p| *p == diskettes::Picker::new_at(4, 1)), "back on the grid, the place still chosen");
        keys(&mut s, b"q");
        assert!(s.picker.is_none());
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn the_keys_ask_and_refuse() {
        use crate::control::Command;
        use crate::media::MediaRequest;
        let srv = crate::control::testing::Served::new("ansi-keys");
        let mut s = screen(plain());
        keys(&mut s, b"e");
        assert_eq!(s.note, "no run is attached: there is nothing to ask");
        let (rx, client) = attach(&srv.dir).unwrap();
        s.control = Some(client);
        // the machine's answer, when it comes, is the panel's note
        let answer = |s: &mut Screen| loop {
            if let Wire::Answer(r) = rx.recv_timeout(Duration::from_secs(2)).expect("an answer") {
                s.say(&answered(&r));
                return;
            }
        };
        assert_eq!(keys(&mut s, b"l"), Outcome::Stay);
        assert_eq!(s.prompt, Some(Prompt::Load { unit: Unit::Optical, text: "/srv/solstice/media/originals/V4R5/I_BASE_01.iso".to_string() }));
        keys(&mut s, &[0x15]);
        assert_eq!(s.prompt, Some(Prompt::Load { unit: Unit::Optical, text: String::new() }));
        keys(&mut s, b"/no/such/discx");
        keys(&mut s, &[0x7f]);
        assert_eq!(s.prompt, Some(Prompt::Load { unit: Unit::Optical, text: "/no/such/disc".to_string() }));
        assert!(render(&s, 80, 24).last().unwrap().starts_with("disc to load (empty cancels): /no/such/disc"));
        keys(&mut s, b"\r");
        assert_eq!((s.prompt.clone(), s.note.as_str()), (None, "asked: load disc"));
        // the machine resolves what is named, and refuses an image it cannot have
        answer(&mut s);
        let named = solstice_media::medium::absolute("/no/such/disc");
        assert!(s.note.starts_with(&format!("refused: media load: {}", named.display())), "{}", s.note);
        assert!(srv.none());
        keys(&mut s, b"e");
        assert_eq!(s.note, "asked: eject");
        assert_eq!(srv.command(), Command::Media(MediaRequest::Eject(Unit::Optical)));
        answer(&mut s);
        assert_eq!(s.note, "done");
        keys(&mut s, b"s");
        assert_eq!(s.prompt, Some(Prompt::Stop));
        keys(&mut s, b"n");
        assert_eq!((s.prompt.clone(), s.note.as_str()), (None, "stop cancelled"));
        // function 03 asks first, and its request is the control panel's
        keys(&mut s, b"f");
        assert_eq!(s.prompt, Some(Prompt::CpFunction(String::new())));
        keys(&mut s, b"256\r");
        assert_eq!(s.prompt, Some(Prompt::CpFunction("256".into())));
        assert!(srv.none(), "out-of-range input must not send a truncated function");
        keys(&mut s, &[0x15]);
        for invalid in ["-1", "+1", "1.5", "0xff", "a255", "２1", "21 ", "256", "2", "03"] {
            keys(&mut s, invalid.as_bytes());
            keys(&mut s, b"\r");
            assert_eq!(s.prompt, Some(Prompt::CpFunction(invalid.into())));
            assert!(srv.none(), "malformed input must never deliver a different function: {invalid}");
            keys(&mut s, &[0x15]);
        }
        keys(&mut s, b"255\r");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::CpFunction(PanelFunction::try_from(255).unwrap())));
        answer(&mut s);
        keys(&mut s, b"f0\r");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::CpFunction(PanelFunction::try_from(0).unwrap())));
        answer(&mut s);
        keys(&mut s, b"f21\x1b");
        assert!(s.prompt.is_none());
        assert!(srv.none(), "Escape cancels without notification");
        keys(&mut s, b"f\r");
        assert!(s.prompt.is_none());
        assert!(srv.none(), "empty input cancels");
        keys(&mut s, b"f22\x7f1");
        keys(&mut s, b"\x1b[A");
        assert_eq!(s.prompt, Some(Prompt::CpFunction("21".into())));
        keys(&mut s, b"\r");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::CpFunction(PanelFunction::try_from(21).unwrap())));
        answer(&mut s);
        keys(&mut s, b"3");
        assert_eq!(s.prompt, Some(Prompt::Ipl));
        keys(&mut s, b"n");
        assert_eq!((s.prompt.clone(), s.note.as_str()), (None, "IPL cancelled"));
        assert!(srv.none());
        keys(&mut s, b"3");
        keys(&mut s, b"y");
        assert_eq!(s.note, "asked: function 03 (start IPL)");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::StartIpl { ipl_type: None, keylock: None }));
        // the keyswitch and the IPL type move one on from where the panel stands, as the
        // window's buttons do: one key, one request
        keys(&mut s, b"k");
        assert_eq!(s.note, "the machine has not said where its panel stands yet");
        assert!(srv.none());
        take_line(&mut s, "MACHINE| panel keylock manual ipl D");
        keys(&mut s, b"k");
        assert_eq!(s.note, "asked: keylock normal");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::Keylock(Keylock::Normal)));
        keys(&mut s, b"i");
        assert_eq!(s.note, "asked: IPL type A", "D, then A");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::IplType(IplType::A)));
        // the power: off refused at the key in normal, asked first in manual; on from standby
        take_line(&mut s, "MACHINE| panel keylock normal ipl B");
        keys(&mut s, b"p");
        assert_eq!((s.prompt.clone(), s.note.as_str()), (None, "power off is not enabled: the keylock is in normal, not manual -- turn it to manual first"));
        take_line(&mut s, "MACHINE| panel keylock manual ipl B");
        keys(&mut s, b"p");
        assert_eq!(s.prompt, Some(Prompt::PowerOff));
        keys(&mut s, b"x");
        assert_eq!((s.prompt.clone(), s.note.as_str()), (None, "the power stays on"));
        assert!(srv.none());
        keys(&mut s, b"p");
        keys(&mut s, b"y");
        assert_eq!(s.note, "asked: power off");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::PowerOff));
        take_line(&mut s, "MACHINE| state standby 0 3.0");
        keys(&mut s, b"p");
        assert!(s.prompt.is_none() && s.note == "asked: power on", "{}", s.note);
        assert_eq!(srv.command(), Command::Panel(PanelRequest::PowerOn));
        keys(&mut s, b"s");
        keys(&mut s, b"y");
        assert_eq!(s.note, "asked: stop -- the run stops cleanly and writes its STOP block");
        assert_eq!(srv.command(), Command::Stop);
        assert_eq!(keys(&mut s, b"\x1b[A"), Outcome::Stay, "a cursor key is not a key of ours");
        s.readout.ended();
        keys(&mut s, b"e");
        assert_eq!(s.note, "the run has ended: there is nothing to change");
        assert_eq!(keys(&mut s, b"q"), Outcome::Quit);
        assert_eq!(keys(&mut s, &[0x03]), Outcome::Quit, "Ctrl-C");
    }

    /// A directory tree for Tab: each directory's names, `/` ending a directory's.
    fn tree(dirs: &[(&str, &[&str])]) -> impl Fn(&Path) -> Names {
        let dirs: Vec<(PathBuf, Vec<(OsString, bool)>)> = dirs
            .iter()
            .map(|(d, names)| (PathBuf::from(d), names.iter().map(|n| (OsString::from(n.trim_end_matches('/')), n.ends_with('/'))).collect()))
            .collect();
        move |dir: &Path| match dirs.iter().find(|(d, _)| d == dir) {
            Some((_, names)) => Ok(names.clone()),
            None => Err(locked()),
        }
    }

    /// Where a typed path lands for the pure tests, as [`landing`] lands it with the home
    /// directory `/srv/home/op` and the working directory `/srv/work`.
    fn at(typed: &str) -> PathBuf {
        let p = match typed.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with(is_separator) => format!("/srv/home/op{rest}"),
            _ => typed.to_string(),
        };
        let p = Path::new("/srv/work").join(p);
        PathBuf::from(p.to_string_lossy().trim_end_matches('/'))
    }

    /// What listing a directory outside the tree fails with: EACCES.
    fn locked() -> std::io::Error {
        std::io::Error::from_raw_os_error(13)
    }

    fn tab(text: &str, unit: Unit) -> Completion {
        let list = tree(&[
            ("/srv/discs", &["I_BASE_01.iso", "I_BASE_02.iso.bz2", "I_BASE_03.ISO.GZ", "U_DATA_01.udf", "U_DATA_02.UDF.bz2", "SAVSYS.tap", "RPG.AWS", "readme.txt", "old/", ".spare.iso"]),
            ("/srv/discs/old", &["v4r4.iso"]),
            ("/srv/home/op", &["media/", "notes"]),
            ("/srv/work", &["here.iso", "there.tap", "trip/"]),
        ]);
        complete(text, unit, &at, &list)
    }

    fn done(text: &str) -> Completion {
        Completion { text: text.to_string(), choices: Vec::new(), note: None }
    }

    #[test]
    fn tab_completes_one_candidate_in_full() {
        assert_eq!(tab("/srv/discs/I_BASE_01", Unit::Optical), done("/srv/discs/I_BASE_01.iso"));
        assert_eq!(tab("/srv/discs/o", Unit::Optical), done(&format!("/srv/discs/old{MAIN_SEPARATOR}")), "a directory gets its separator");
        assert_eq!(tab("/srv/discs/old/", Unit::Optical), done("/srv/discs/old/v4r4.iso"));
        assert_eq!(tab("/srv/disc", Unit::Optical).text, "/srv/disc", "/srv is not in the tree: no completion");
        assert_eq!(tab("/srv/discs/S", Unit::Tape), done("/srv/discs/SAVSYS.tap"));
        // ~ is the home directory, as Enter takes it; the typed form stays
        assert_eq!(tab("~", Unit::Optical), done(&format!("~{MAIN_SEPARATOR}")));
        assert_eq!(tab("~/m", Unit::Optical), done(&format!("~/media{MAIN_SEPARATOR}")));
        // a relative path is under the working directory, as the request takes it
        assert_eq!(tab("he", Unit::Optical), done("here.iso"));
        assert_eq!(tab("t", Unit::Optical), done(&format!("trip{MAIN_SEPARATOR}")), "there.tap is no disc");
        assert_eq!(tab("./th", Unit::Tape), done("./there.tap"));
    }

    #[test]
    fn tab_takes_the_hosts_separator_as_typed() {
        let typed = |path: &[&str]| path.join(MAIN_SEPARATOR_STR);
        assert_eq!(tab(&typed(&["", "srv", "discs", "o"]), Unit::Optical), done(&typed(&["", "srv", "discs", "old", ""])));
        assert_eq!(tab(&typed(&["", "srv", "discs", "old", "v"]), Unit::Optical), done(&typed(&["", "srv", "discs", "old", "v4r4.iso"])));
        assert_eq!(tab(&typed(&["~", "m"]), Unit::Optical), done(&typed(&["~", "media", ""])));
        let c = tab(&typed(&["", "srv", "discs", "I"]), Unit::Optical);
        assert_eq!(c.text, typed(&["", "srv", "discs", "I_BASE_0"]));
    }

    #[test]
    fn tab_completes_several_to_their_common_prefix_and_shows_them() {
        let c = tab("/srv/discs/I", Unit::Optical);
        assert_eq!(c.text, "/srv/discs/I_BASE_0");
        assert_eq!(c.choices, ["I_BASE_01.iso", "I_BASE_02.iso.bz2", "I_BASE_03.ISO.GZ"], "the compressed discs are discs");
        assert_eq!(c.note, None);
        let c = tab("/srv/discs/U", Unit::Optical);
        assert_eq!(c.text, "/srv/discs/U_DATA_0");
        assert_eq!(c.choices, ["U_DATA_01.udf", "U_DATA_02.UDF.bz2"], "a UDF disc is a disc");
        let c = tab("/srv/discs/", Unit::Optical);
        assert_eq!(c.text, "/srv/discs/", "nothing in common");
        assert_eq!(
            c.choices,
            ["I_BASE_01.iso", "I_BASE_02.iso.bz2", "I_BASE_03.ISO.GZ", "U_DATA_01.udf", "U_DATA_02.UDF.bz2", &format!("old{MAIN_SEPARATOR}")],
            "no hidden name, no tape, no text"
        );
        assert_eq!(tab("/srv/discs/", Unit::Tape).choices, ["RPG.AWS", "SAVSYS.tap", &format!("old{MAIN_SEPARATOR}")], "an AWSTAPE reel is a tape");
        assert_eq!(tab("/srv/discs/.", Unit::Optical), done("/srv/discs/.spare.iso"), "a hidden name when the prefix asks");
    }

    #[test]
    fn tab_with_nothing_to_offer_leaves_the_text_and_says_so() {
        let c = tab("/srv/discs/x", Unit::Optical);
        assert_eq!((c.text.as_str(), c.choices.len()), ("/srv/discs/x", 0));
        assert_eq!(c.note.as_deref(), Some("tab: no disc image (.iso or .udf, plain or .bz2 or .gz) or directory in /srv/discs starting \"x\""));
        let c = tab("/srv/discs/r", Unit::Tape);
        assert_eq!(c.note.as_deref(), Some("tab: no tape image (.tap or .aws) or directory in /srv/discs starting \"r\""));
        let c = tab("/srv/locked/a", Unit::Optical);
        assert_eq!(c.text, "/srv/locked/a");
        assert_eq!(c.note, Some(format!("tab: cannot list /srv/locked: {}", crate::link::strerror(&locked()))));
        // a name that is not UTF-8 cannot be typed: left out, and counted when nothing is left
        // (a host whose names are not bytes has no such name)
        let Some(odd_name) = solstice_host::fs::name_from_bytes(b"disc\xff.iso") else { return };
        let odd = |_: &Path| Ok(vec![(odd_name.clone(), false), (OsString::from("disc.iso"), false)]);
        assert_eq!(complete("/srv/odd/d", Unit::Optical, &at, &odd), done("/srv/odd/disc.iso"));
        let only = |_: &Path| Ok(vec![(solstice_host::fs::name_from_bytes(b"\xfe.iso").unwrap(), false)]);
        let c = complete("/srv/odd/", Unit::Optical, &at, &only);
        assert_eq!(c.note.as_deref(), Some("tab: no disc image (.iso or .udf, plain or .bz2 or .gz) or directory in /srv/odd; 1 not UTF-8, left out"));
    }

    #[test]
    fn the_names_tab_shows_fit_two_rows_and_count_the_rest() {
        let few: Vec<String> = ["a.iso", "b.iso", "old/"].iter().map(|n| n.to_string()).collect();
        assert_eq!(choice_lines(&few, 80), ["  a.iso  b.iso  old/"]);
        let many: Vec<String> = (0..40).map(|i| format!("disc{i:02}.iso")).collect();
        let rows = choice_lines(&many, 40);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.chars().count() <= 40), "{rows:?}");
        assert_eq!(rows[0], "  disc00.iso  disc01.iso  disc02.iso");
        assert_eq!(rows[1], "  disc03.iso  disc04.iso  +35 more");
        assert!(choice_lines(&[], 80).is_empty());
        assert_eq!(common_prefix(&["ab\u{e9}c", "ab\u{e9}d", "ab\u{e9}"]), "ab\u{e9}", "by characters");
    }

    #[test]
    fn tab_in_the_prompts_through_the_keys() {
        let srv = crate::control::testing::Served::new("ansi-tab");
        let dir = srv.dir.clone();
        let media = dir.join("media");
        std::fs::create_dir_all(media.join("discs")).unwrap();
        for f in ["v4r5.iso", "v4r5-extra.iso.gz", "savsys.tap", "notes.txt"] {
            std::fs::write(media.join(f), b"").unwrap();
        }
        // some file systems (macOS's) refuse a name that is not UTF-8; the non-UTF-8
        // completion case is exercised separately with a synthetic directory listing.
        if solstice_host::fs::accepts_non_utf8_names() {
            std::fs::write(media.join(solstice_host::fs::name_from_bytes(b"odd\xff.iso").unwrap()), b"").unwrap();
        }
        let typed = |s: &Screen| match &s.prompt {
            Some(Prompt::Load { text, .. }) => text.clone(),
            other => panic!("no load prompt: {other:?}"),
        };
        let mut s = screen(plain());
        keys(&mut s, b"l");
        keys(&mut s, &[0x15]);
        keys(&mut s, format!("{}{MAIN_SEPARATOR}v4", media.display()).as_bytes());
        keys(&mut s, b"\t");
        assert_eq!(typed(&s), format!("{}{MAIN_SEPARATOR}v4r5", media.display()));
        assert_eq!(s.choices, ["v4r5-extra.iso.gz", "v4r5.iso"]);
        let f = render(&s, 80, 24);
        assert_eq!(f[f.len() - 2], "  v4r5-extra.iso.gz  v4r5.iso", "the names just above the prompt");
        assert!(f.last().unwrap().starts_with("disc to load (empty cancels): "), "the prompt as it was");
        keys(&mut s, b".");
        assert!(s.choices.is_empty(), "the next key puts the names away");
        keys(&mut s, b"\t");
        assert_eq!(typed(&s), format!("{}{MAIN_SEPARATOR}v4r5.iso", media.display()));
        keys(&mut s, &[0x15]);
        keys(&mut s, format!("{}{MAIN_SEPARATOR}d\t", media.display()).as_bytes());
        assert_eq!(typed(&s), format!("{}{MAIN_SEPARATOR}discs{MAIN_SEPARATOR}", media.display()), "one directory, its separator");
        keys(&mut s, b"\t");
        assert_eq!(typed(&s), format!("{}{MAIN_SEPARATOR}discs{MAIN_SEPARATOR}", media.display()));
        assert!(s.note.starts_with("tab: no disc image"), "{}", s.note);
        keys(&mut s, &[0x15]);
        keys(&mut s, format!("{}{MAIN_SEPARATOR}nowhere{MAIN_SEPARATOR}x\t", dir.display()).as_bytes());
        let gone = std::fs::read_dir(dir.join("nowhere")).unwrap_err();
        assert_eq!(gone.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(s.note, format!("tab: cannot list {}: {}", dir.join("nowhere").display(), crate::link::strerror(&gone)));
        keys(&mut s, &[0x1b]);
        assert_eq!(s.prompt, None);
        // the tape unit's prompt takes its own images
        keys(&mut s, b"t");
        keys(&mut s, format!("{}{MAIN_SEPARATOR}s\t", media.display()).as_bytes());
        assert_eq!(typed(&s), format!("{}{MAIN_SEPARATOR}savsys.tap", media.display()));
        keys(&mut s, &[0x1b]);
        // the path the prompt opens with is completed as typed: the disc's own name is one
        // candidate, its directory lists the images there
        take_line(&mut s, &format!("MACHINE| optical {}{MAIN_SEPARATOR}v4r5.iso volume V4R5", media.display()));
        keys(&mut s, b"l");
        keys(&mut s, b"\t");
        assert_eq!(typed(&s), format!("{}{MAIN_SEPARATOR}v4r5.iso", media.display()));
        assert!(s.choices.is_empty());
        keys(&mut s, &[0x17, b'\t']);
        assert_eq!(typed(&s), format!("{}{MAIN_SEPARATOR}", media.display()));
        assert_eq!(s.choices, [format!("discs{MAIN_SEPARATOR}"), "v4r5-extra.iso.gz".to_string(), "v4r5.iso".to_string()]);
        keys(&mut s, b"v4r5-\t");
        assert_eq!(typed(&s), format!("{}{MAIN_SEPARATOR}v4r5-extra.iso.gz", media.display()));
        keys(&mut s, &[0x1b]);
        // the cartridge in the unit, submitted unchanged, is requested again as any load is
        take_line(&mut s, &format!("MACHINE| tape {}{MAIN_SEPARATOR}savsys.tap volume -", media.display()));
        keys(&mut s, b"t");
        assert_eq!(typed(&s), format!("{}{MAIN_SEPARATOR}savsys.tap", media.display()));
        s.control = Some(attach(&dir).unwrap().1);
        keys(&mut s, b"\r");
        assert_eq!(s.note, "asked: load savsys.tap");
        let crate::control::Command::Media(crate::media::MediaRequest::LoadCartridge(c)) = srv.command() else { panic!("not a load") };
        assert_eq!(c.path(), format!("{}{MAIN_SEPARATOR}savsys.tap", media.display()));
    }

    #[test]
    fn the_load_prompts_open_with_what_the_drive_holds() {
        let typed = |s: &Screen| match &s.prompt {
            Some(Prompt::Load { text, .. }) => text.clone(),
            other => panic!("no load prompt: {other:?}"),
        };
        let mut s = screen(plain());
        keys(&mut s, b"l");
        assert_eq!(typed(&s), "/srv/solstice/media/originals/V4R5/I_BASE_01.iso", "the OPTICAL row's path");
        assert_eq!(s.note, PROMPT_KEYS);
        let f = render(&s, 80, 24);
        assert_eq!(f.last().unwrap(), "disc to load (empty cancels): /srv/solstice/media/originals/V4R5/I_BASE_01.iso▏");
        assert_eq!(f[f.len() - 2], PROMPT_KEYS, "the keys just above the prompt");
        // a terminal too narrow for the path keeps its end in view
        let f = render(&s, 60, 24);
        assert_eq!(f.last().unwrap(), "disc to load (empty cancels): …originals/V4R5/I_BASE_01.iso▏");
        let f = render(&Screen { paint: Paint { colour: Colour::None, pad: false, ascii: true }, ..s.clone() }, 60, 24);
        assert_eq!(f.last().unwrap(), "disc to load (empty cancels): <originals/V4R5/I_BASE_01.iso_");
        // Ctrl-W drops the last name and keeps the slash before it, a directory's too
        keys(&mut s, &[0x17]);
        assert_eq!(typed(&s), "/srv/solstice/media/originals/V4R5/");
        keys(&mut s, &[0x17]);
        assert_eq!(typed(&s), "/srv/solstice/media/originals/");
        keys(&mut s, b"V4R4/I_BASE_01.iso");
        keys(&mut s, &[0x17, 0x17]);
        assert_eq!(typed(&s), "/srv/solstice/media/originals/");
        keys(&mut s, &[0x15]);
        assert_eq!(typed(&s), "", "Ctrl-U clears");
        for (text, after) in [("disc.iso", ""), ("/", ""), ("~/", ""), ("~/discs/a", "~/discs/"), ("", "")] {
            keys(&mut s, &[0x15]);
            keys(&mut s, text.as_bytes());
            keys(&mut s, &[0x17]);
            assert_eq!(typed(&s), after, "Ctrl-W in {text:?}");
        }
        keys(&mut s, &[0x1b]);
        assert_eq!((s.prompt.clone(), s.note.as_str()), (None, "load cancelled"));
        // an empty drive opens an empty prompt
        keys(&mut s, b"t");
        assert_eq!(s.prompt, Some(Prompt::Load { unit: Unit::Tape, text: String::new() }), "the wire's tape is none");
        keys(&mut s, &[0x1b]);
        take_line(&mut s, "MACHINE| tape /srv/tapes/SAV 001.tap volume SAV001");
        keys(&mut s, b"t");
        assert_eq!(s.prompt, Some(Prompt::Load { unit: Unit::Tape, text: "/srv/tapes/SAV 001.tap".to_string() }), "a space in the path");
        keys(&mut s, &[0x1b]);
        // an emptied drive's prompt opens with what the drive last held
        take_line(&mut s, "MACHINE| tape none volume -");
        keys(&mut s, b"t");
        assert_eq!(s.prompt, Some(Prompt::Load { unit: Unit::Tape, text: "/srv/tapes/SAV 001.tap".to_string() }), "the cartridge the system unloaded");
        keys(&mut s, &[0x1b]);
        take_line(&mut s, "MACHINE| optical none volume -");
        keys(&mut s, b"l");
        assert_eq!(s.prompt, Some(Prompt::Load { unit: Unit::Optical, text: "/srv/solstice/media/originals/V4R5/I_BASE_01.iso".to_string() }), "the disc ejected: the prompt opens with it");
    }

    #[test]
    fn the_terminal_is_given_back_on_drop() {
        let (_master, slave) = match sys::open_pty() {
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => return, // (Windows has none)
            other => other.expect("a pseudo-terminal"),
        };
        let fd = Tty::of(&slave);
        let before = sys::terminal_mode(fd).unwrap();
        assert!(!before.is_raw());
        let written = std::sync::Arc::new(Mutex::new(Vec::new()));
        struct Shared(std::sync::Arc<Mutex<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        {
            let _term = Terminal::take(fd, Box::new(Shared(written.clone()))).unwrap();
            assert!(sys::terminal_mode(fd).unwrap().is_raw());
            assert!(Terminal::take(fd, Box::new(std::io::sink())).is_err(), "one taker at a time");
        }
        assert!(sys::terminal_mode(fd).unwrap().same_mode(&before), "the mode as it was");
        let w = String::from_utf8(written.lock().unwrap().clone()).unwrap();
        assert_eq!(w, format!("{ENTER}{LEAVE}"));
        // a panic while the panel has the terminal gives it back too
        let outcome = std::panic::catch_unwind(move || {
            let _term = Terminal::take(fd, Box::new(Shared(written))).unwrap();
            panic!("a bug");
        });
        assert!(outcome.is_err());
        assert!(sys::terminal_mode(fd).unwrap().same_mode(&before));
    }

    #[test]
    fn once_draws_one_plain_frame_from_the_panels_port() {
        let dir = std::env::temp_dir().join(format!("solstice-ansi-once-{}", std::process::id()));
        let session = dir.join(crate::session::SESSIONS).join("s");
        std::fs::create_dir_all(&session).unwrap();
        crate::session::point_current(&dir, "s").unwrap();
        // the run holds the machine's lock while it serves the panel
        let lock = std::fs::File::create(dir.join(crate::session::LOCK)).unwrap();
        assert!(sys::lock_exclusive(&lock));
        let mut said = Vec::new();
        let at = (crate::config::Listen::default(), session.join(crate::feed::PORT_FILE));
        let feed = crate::feed::PanelPort::open(Some((&at.0, &at.1)), &dir, &mut |l| said.push(l.to_string()));
        for line in WIRE.lines().take(26) {
            feed.feed(line);
        }
        let f2 = feed.clone();
        let t = std::thread::spawn(move || {
            for i in 0..6 {
                std::thread::sleep(Duration::from_millis(100));
                f2.feed(&format!("ACT| S {:.3} cpu:{} dasdo:{i}", 5.0 + i as f64 * 0.1, 28_000_000 + i * 400_000));
            }
        });
        let mut out = Vec::new();
        assert_eq!(print_once("/x/ansi-1", &dir, &mut out), 0);
        t.join().unwrap();
        feed.close();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains('\x1b'), "{text}");
        assert!(text.lines().any(|l| l.starts_with("  PROCESSOR") && l.contains('█')), "{text}");
        assert!(text.lines().any(|l| l.starts_with("  ● DIR      /srv/solstice/machines/building2/ansi-1")), "{text}");
        assert!(!text.lines().any(|l| l.ends_with(' ')), "plain lines are trimmed");
        assert_eq!(print_once("/x", &dir, &mut Vec::new()), 2, "the run is over");
        assert_eq!(print_once("/x", &dir.join("nothing"), &mut Vec::new()), 2);
        crate::remove_test_dir(&dir);
    }
}
