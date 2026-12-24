//! The front panel in a window: `solstice panel DIR --window` draws a running machine's
//! panel with GTK 4 and cairo, from the wire it serves on the panel's port (`ansi::attach`);
//! `boot` opens the same window on its own machine when a display is reachable (`--no-panel`:
//! none).
//!
//! The picture, top to bottom, on a bezel round dark glass:
//!
//! * the system reference code on a row of 5 x 7 dot-matrix VFD cells -- bright dots with a
//!   soft bloom, the unlit ones faintly there -- and beside it where the control panel stands,
//!   IPL TYPE and KEYSWITCH, a character each; beneath, the step the code was posted at and
//!   the postings counted, who posted it, functions 12-19, and LIVE / ENDED;
//! * ACTIVITY: one ten-lamp bar per declared metric with a full scale -- a drawn icon for the
//!   DASD (a disk pack), the optical drive (a disc), the tape unit (a cartridge) and the
//!   printer (a sheet in, a sheet out), the label for the rest; the round lamp that blinks per
//!   operation; the peak-hold lamp; the rate and the full scale -- and a cell (lamp, label,
//!   total) for each metric without one: the printer's jobs and pages among them;
//! * MACHINE: one row per chassis fact the wire has sent, with its lamp; the window's last word
//!   (a request made, or refused) under them.
//!
//! Under the picture, the controls: OPTICAL `LOAD DISC...` (a file chooser) and `EJECT`; TAPE
//! `LOAD TAPE...`, `SCRATCH...` (a new, empty cartridge) and `UNLOAD`, shown on a machine with a
//! tape unit.  Each is the request `solstice media` makes, applied by the run between laps; they
//! are live while a run is attached.  PANEL `KEYLOCK`, `IPL TYPE`, `IPL (FN 03)` and `POWER`;
//! FUNCTION `▼` and `▲` select a control panel function 01-99 (shown on the glass) and `ENTER`
//! presses it, as `solstice panel DIR cpfunction N` does: the CISC machine's install asks for 24.  The title names the machine and its 5250 console; Escape
//! closes the window, and the machine runs on.  The window may be opened before the machine (it
//! tries every second); when the run ends the last code stays up, ENDED, the meters falling to
//! zero, until the window is closed.
//!
//! On a System/38 (the wire carries the `s38` fact) the picture is its console instead: the
//! screen (`s38_screen`), a client of the console's own protocol that takes the keyboard, beside
//! the operator/service panel, worked with the mouse (`s38_window`).  The controls under the
//! picture are hidden, and a menu bar holds what the panel has no control for: the machine
//! (force power off, the maintenance mode switch, Quit), the tape unit, and the diskette drive
//! place by place.
//!
//! The picture is [`Picture::draw`]: a function of the [`Readout`] (the terminal panel's model of
//! the wire) and a cairo [`Context`], so it is drawn the same into the window, into a PNG
//! (`--png FILE`: one frame, no display) and into a test's picture in memory.  GTK and cairo are
//! the host's, loaded when asked for (`gtk`): a host without them builds and runs everything
//! else, and the window says plainly what is missing.

use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use crate::ansi::{self, Wire};
use crate::gtk::{self, Context, Control, Dialog, Entry, Face, Image, Menu, Rgb, Spec, Ui, Unavailable};
use crate::media::{PanelFunction, Unit};
use crate::s38_icon;
use crate::s38_screen;
use crate::s38_window;
use crate::sys;
use solstice_console::net::{self, Net};
use solstice_console::{Aid, Console, Key, Session};
use crate::viewer::{commas, fmt_total, fmt_value, ChassisRow, Kind, Readout, MAX_CELLS, PRINTER_BAR};

/// The picture's width.
pub const WIDTH: usize = 620;
/// The picture's height with nothing declared: it grows with the meters and the facts.
pub const HEIGHT: usize = 392;

/// A length of the picture's, in pixels, as the window's size takes it.
fn window_pixels(length: usize) -> i32 {
    length as i32
}
/// The display's glass keeps its frame; the meters sit below it.
const SRC_H: f64 = 236.0;
const CELL_COLS: usize = 3;
const BAR_PITCH: f64 = 36.0;
const CELL_PITCH: f64 = 20.0;
const CHASSIS_PITCH: f64 = 18.0;
/// The disk units' activity lamps, one beside the next.
const UNIT_LAMP_PITCH: f64 = 10.0;
/// Seconds the window's last word stays bright.
const NOTE_BRIGHT: f64 = 4.0;
const FONT: &str = "DejaVu Sans Mono";

// ---- the VFD palette ------------------------------------------------------------------------

pub const BEZEL: Rgb = (0.11, 0.12, 0.13);
pub const GLASS: Rgb = (0.016, 0.035, 0.043);
pub const GLASS_EDGE: Rgb = (0.04, 0.11, 0.13);
pub const GHOST: Rgb = (0.045, 0.11, 0.125);
/// The bloom's colour.
pub const PHOSPHOR: Rgb = (0.09, 0.64, 0.68);
/// A lit segment or lamp.
pub const CORE: Rgb = (0.66, 0.98, 1.0);
pub const LABEL: Rgb = (0.18, 0.56, 0.60);
pub const LABEL_DIM: Rgb = (0.11, 0.34, 0.36);

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ---- the picture ----------------------------------------------------------------------------

/// Everything the window's picture is drawn from: the readout, the wall clock, the window's own
/// last word, and why there is no run yet while there is none.
#[derive(Clone, Debug, Default)]
pub struct Picture {
    pub readout: Readout,
    pub wall: f64,
    pub note: String,
    pub note_wall: f64,
    pub waiting: Option<String>,
    /// The control panel function the window's selector shows (`None`: no selector).
    pub function: Option<Selected>,
}

/// The function a panel's selector shows: 01 to 99, stepping round at either end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selected(u8);

impl Selected {
    /// Where the selector starts: function 01.
    pub const FIRST: Selected = Selected(1);

    /// The function shown.
    pub const fn number(self) -> u8 {
        self.0
    }

    /// One up: 99 rounds to 01.
    pub const fn up(self) -> Selected {
        Selected(if self.0 >= 99 { 1 } else { self.0 + 1 })
    }

    /// One down: 01 rounds to 99.
    pub const fn down(self) -> Selected {
        Selected(if self.0 <= 1 { 99 } else { self.0 - 1 })
    }
}

/// How a piece of text is set: from its x, bold from its x, or ending at its x.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Set {
    Left,
    Bold,
    Right,
}

fn text(cx: &Context, x: f64, y: f64, s: &str, rgb: Rgb, size: f64, set: Set) {
    cx.font(FONT, set == Set::Bold, size);
    let x = if set == Set::Right { x - cx.text_advance(s) } else { x };
    cx.rgb(rgb);
    cx.move_to(x, y);
    cx.show_text(s);
}

fn rounded(cx: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cx.new_sub_path();
    cx.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cx.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cx.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cx.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cx.close_path();
}

/// A glass panel: the glass, its edge.
fn pane(cx: &Context, x: f64, y: f64, w: f64, h: f64) {
    rounded(cx, x, y, w, h, 6.0);
    cx.rgb(GLASS);
    cx.fill_preserve();
    cx.rgb(GLASS_EDGE);
    cx.line_width(2.0);
    cx.stroke();
}

/// Where the reference code's first character is, and how far apart its characters are.
const SRC_X: f64 = 38.0;
const SRC_PITCH: f64 = 48.0;

/// One 5 x 7 dot-matrix cell at (ox, oy), `cw` x `ch`, showing `c`: the lit dots bright with
/// a soft bloom, the unlit ones faintly there.
fn dot_cell(cx: &Context, ox: f64, oy: f64, cw: f64, ch: f64, c: char) {
    let (dx, dy) = (cw / 4.0, ch / 6.0);
    let r = dx.min(dy) * 0.36;
    let pattern = ansi::dots(c);
    let lit = |row: usize, col: usize| pattern[row] & (0b10000 >> col) != 0;
    let dot = |row: usize, col: usize| {
        cx.new_sub_path();
        cx.arc(ox + col as f64 * dx, oy + row as f64 * dy, r, 0.0, 2.0 * PI);
    };
    // the bloom of every lit dot first, so no dot is drawn over by its neighbour's
    for (row, col) in (0..7).flat_map(|row| (0..5).map(move |col| (row, col))).filter(|(row, col)| lit(*row, *col)) {
        dot(row, col);
        cx.rgba(PHOSPHOR, 0.18);
        cx.line_width(r * 3.2);
        cx.stroke_preserve();
        cx.rgba(PHOSPHOR, 0.45);
        cx.line_width(r * 1.3);
        cx.stroke();
    }
    for (row, col) in (0..7).flat_map(|row| (0..5).map(move |col| (row, col))) {
        dot(row, col);
        cx.rgb(if lit(row, col) { CORE } else { GHOST });
        cx.fill();
    }
}

/// Text centred on `x`.
fn centred(cx: &Context, x: f64, y: f64, s: &str, rgb: Rgb, size: f64) {
    cx.font(FONT, false, size);
    let x = x - cx.text_advance(s) / 2.0;
    cx.rgb(rgb);
    cx.move_to(x, y);
    cx.show_text(s);
}

/// One lamp of a bar: lit (bright, or dim for the peak hold), or there unlit.
fn led(cx: &Context, x: f64, y: f64, w: f64, h: f64, lit: bool, dim: bool) {
    rounded(cx, x, y, w, h, 2.5);
    if !lit {
        cx.rgb(GHOST);
        cx.fill();
        return;
    }
    let a = if dim { 0.5 } else { 1.0 };
    cx.rgba(PHOSPHOR, 0.18 * a);
    cx.line_width(9.0);
    cx.stroke_preserve();
    cx.rgba(PHOSPHOR, 0.45 * a);
    cx.line_width(4.0);
    cx.stroke_preserve();
    cx.rgb(if dim { (CORE.0 * 0.55, CORE.1 * 0.55, CORE.2 * 0.55) } else { CORE });
    cx.fill();
}

/// A round lamp.
fn lamp(cx: &Context, x: f64, y: f64, r: f64, lit: bool) {
    cx.new_sub_path();
    cx.arc(x, y, r, 0.0, 2.0 * PI);
    if !lit {
        cx.rgb(GHOST);
        cx.fill();
        return;
    }
    cx.rgba(PHOSPHOR, 0.25);
    cx.line_width(8.0);
    cx.stroke_preserve();
    cx.rgb(CORE);
    cx.fill();
}

/// The processor's power at the head's right: the power lamp and, large, the run's state --
/// bright while the processor has power.
fn power(cx: &Context, w: f64, state: &str, lit: bool) {
    let word = state.to_uppercase();
    let size = 18.0;
    cx.font(FONT, true, size);
    let x = w - 30.0 - cx.text_advance(&word);
    let powered = matches!(state, "booting" | "running");
    text(cx, w - 30.0, 42.0, &word, if powered { CORE } else { LABEL }, size, Set::Right);
    lamp(cx, x - 18.0, 35.5, 7.0, lit);
}

/// An ellipse's path, built under a transform and stroked after it, so the line stays even.
fn ellipse(cx: &Context, x: f64, y: f64, rx: f64, ry: f64) {
    cx.save();
    cx.translate(x, y);
    cx.scale(rx, ry);
    cx.new_sub_path();
    cx.arc(0.0, 0.0, 1.0, 0.0, 2.0 * PI);
    cx.restore();
}

/// Stroke the path as a VFD element: the bloom and the core when lit, dim when not.
fn glow(cx: &Context, lit: bool) {
    let width = 1.4;
    if !lit {
        cx.rgb(LABEL_DIM);
        cx.line_width(width);
        cx.stroke();
        return;
    }
    cx.rgba(PHOSPHOR, 0.20);
    cx.line_width(width + 5.0);
    cx.stroke_preserve();
    cx.rgba(PHOSPHOR, 0.45);
    cx.line_width(width + 2.0);
    cx.stroke_preserve();
    cx.rgb(CORE);
    cx.line_width(width);
    cx.stroke();
}

/// The unit icons a bar wears in place of its label: they brighten with the row's operation lamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    /// Three disks on a spindle.
    Dasd,
    /// A disc: rim, hub, a quarter-arc of shine.
    Optical,
    /// A cartridge: two reels in a shell, the tape between them.
    Tape,
    /// A printer: a sheet waiting in its top, its body, a printed sheet out the front with a
    /// line on it.
    Printer,
}

/// The icon a bar's metric wears, if any.
pub fn icon_of(key: &str) -> Option<Icon> {
    match key {
        "dasdb" => Some(Icon::Dasd),
        "optb" => Some(Icon::Optical),
        "tapeb" => Some(Icon::Tape),
        PRINTER_BAR => Some(Icon::Printer),
        _ => None,
    }
}

fn icon(cx: &Context, which: Icon, x: f64, y: f64, lit: bool) {
    cx.new_path();
    match which {
        Icon::Dasd => {
            cx.move_to(x, y - 8.4);
            cx.line_to(x, y + 8.4);
            for dy in [-5.6, 0.0, 5.6] {
                ellipse(cx, x, y + dy, 10.0, 2.8);
            }
        }
        Icon::Optical => {
            ellipse(cx, x, y, 9.0, 9.0);
            ellipse(cx, x, y, 2.4, 2.4);
            cx.new_sub_path();
            cx.arc(x, y, 5.8, PI * 1.15, PI * 1.6);
        }
        Icon::Tape => {
            cx.rectangle(x - 10.0, y - 7.0, 20.0, 14.0);
            for dx in [-4.6, 4.6] {
                cx.new_sub_path();
                cx.arc(x + dx, y - 1.0, 2.6, 0.0, 2.0 * PI);
            }
            cx.move_to(x - 7.0, y + 4.5);
            cx.line_to(x + 7.0, y + 4.5);
        }
        Icon::Printer => {
            cx.move_to(x - 6.0, y - 3.0);
            cx.line_to(x - 6.0, y - 9.0);
            cx.line_to(x + 6.0, y - 9.0);
            cx.line_to(x + 6.0, y - 3.0);
            cx.rectangle(x - 10.0, y - 3.0, 20.0, 7.0);
            cx.move_to(x - 6.0, y + 4.0);
            cx.line_to(x - 6.0, y + 9.0);
            cx.line_to(x + 6.0, y + 9.0);
            cx.line_to(x + 6.0, y + 4.0);
            cx.move_to(x - 3.5, y + 6.5);
            cx.line_to(x + 3.5, y + 6.5);
        }
    }
    glow(cx, lit);
}

impl Picture {
    /// The chassis rows, as the glass shows them.
    fn chassis_rows(&self) -> Vec<ChassisRow> {
        self.readout.machine.chassis_rows(44, self.wall)
    }

    /// What the last line of the machine's glass says: the window's word, else why there is no run.
    fn note(&self) -> &str {
        if !self.note.is_empty() {
            &self.note
        } else if self.waiting.is_none() && self.readout.eof {
            // said without being asked: a panel whose run has ended looks alive and does nothing
            "the run has ended: start the machine again to use the panel"
        } else {
            self.waiting.as_deref().unwrap_or("")
        }
    }

    /// Where the meters' glass ends.
    pub fn meters_bottom(&self) -> usize {
        let m = &self.readout.meters;
        let (bars, cells) = (m.bars().len(), m.cells().len().min(MAX_CELLS));
        let mut h = SRC_H - 4.0 + 44.0 + bars as f64 * BAR_PITCH;
        if cells != 0 {
            let rows = (cells + CELL_COLS - 1) / CELL_COLS;
            h += 8.0 + 12.0 + rows as f64 * CELL_PITCH;
        }
        HEIGHT.max(h as usize + 14) - 14
    }

    /// The machine's glass: a head, a row per fact sent, the note; none until the wire has said
    /// something about the chassis.
    pub fn chassis_height(&self) -> usize {
        let n = self.chassis_rows().len();
        let note = !self.note().is_empty();
        if n == 0 && !note {
            return 0;
        }
        30 + n * CHASSIS_PITCH as usize + if note { CHASSIS_PITCH as usize } else { 0 } + 6
    }

    /// The picture's height: it grows with the declarations and the facts.
    pub fn height(&self) -> usize {
        let ch = self.chassis_height();
        self.meters_bottom() + if ch != 0 { ch + 6 } else { 0 } + 14
    }

    /// One line of the wire, at the wall clock `wall`.
    pub fn take_line(&mut self, line: &str, wall: f64) {
        self.wall = wall;
        self.readout.apply(line, wall);
    }

    pub fn say(&mut self, text: &str) {
        self.note = text.to_string();
        self.note_wall = self.wall;
    }

    /// The System/38's operator/service panel, when the wire has said the machine is one.
    pub fn s38(&self) -> Option<&crate::panel_feed::S38Line> {
        match self.readout.machine.get("s38") {
            Some(crate::viewer::Fact::S38(line)) => Some(line),
            _ => None,
        }
    }

    /// What the System/38's picture is drawn from, with the window's own state `local`.
    fn s38_view<'a>(&'a self, local: &'a s38_window::Local) -> s38_window::View<'a> {
        s38_window::View {
            line: self.s38(),
            supply: self.waiting.is_none() && !self.readout.eof,
            local,
            note: self.note(),
            note_bright: !self.note.is_empty() && s38_window::note_bright(self.note_wall, self.wall),
            wall: self.wall,
        }
    }

    /// The sample clock the lamps are read at.
    fn now(&self) -> f64 {
        self.readout.meters.clock(self.wall)
    }

    /// The picture, `w` wide and `h` high.
    pub fn draw(&self, cx: &Context, w: f64, h: f64) {
        let r = &self.readout;
        cx.rgb(BEZEL);
        cx.paint();
        pane(cx, 14.0, 14.0, w - 28.0, h - 28.0);
        // the head: the run's program and when it was built; the processor's power
        let (head, built) = r.machine.version().unwrap_or(("solstice", None));
        text(cx, 30.0, 36.0, head, LABEL, 11.0, Set::Bold);
        if let Some(built) = built {
            cx.font(FONT, true, 11.0);
            let x = 30.0 + cx.text_advance(head) + 10.0;
            text(cx, x, 36.0, built, LABEL_DIM, 8.5, Set::Left);
        }
        if let (Some(state), Some(lit)) = (r.machine.state(), r.machine.power_lamp(self.wall)) {
            power(cx, w, state, lit);
        }
        // the system reference code, and where the control panel stands -- the IPL type and
        // the keylock: 5 x 7 dot-matrix characters all
        let (cw, ch, top) = (30.0, 62.0, 64.0);
        let data = r.text.split_whitespace().last().unwrap_or("");
        text(cx, 36.0, top - 10.0, "SYSTEM REFERENCE CODE", LABEL_DIM, 8.0, Set::Left);
        for (i, c) in data.chars().chain(std::iter::repeat(' ')).take(8).enumerate() {
            dot_cell(cx, SRC_X + i as f64 * SRC_PITCH, top, cw, ch, c.to_ascii_uppercase());
        }
        let (keylock, ipl_type) = match r.machine.get("panel") {
            Some(crate::viewer::Fact::Panel { keylock, ipl_type }) => (keylock.chars().next(), ipl_type.chars().next()),
            _ => (None, None),
        };
        for (x, label, c) in [(458.0, "IPL TYPE", ipl_type), (544.0, "KEYSWITCH", keylock)] {
            centred(cx, x + cw / 2.0, top - 10.0, label, LABEL_DIM, 8.0);
            dot_cell(cx, x, top, cw, ch, c.map_or(' ', |c| c.to_ascii_uppercase()));
        }
        let y = 156.0;
        let step = r.step.map_or_else(String::new, |n| format!("STEP {n}"));
        text(cx, 30.0, y, &step, LABEL, 10.5, Set::Left);
        let postings = if r.count != 0 { format!("POSTINGS {}", r.count) } else { String::new() };
        text(cx, w - 30.0, y, &postings, LABEL, 10.5, Set::Right);
        text(cx, 30.0, y + 20.0, &cut(format!("{}  {}", r.cls, r.poster).trim(), 78), LABEL_DIM, 9.5, Set::Left);
        text(cx, 30.0, y + 42.0, &r.extra, LABEL, 10.5, Set::Left);
        if let Some(f) = self.function {
            text(cx, w - 30.0, y + 42.0, &format!("FUNCTION {:02}", f.number()), LABEL, 10.5, Set::Right);
        }
        let status = if self.waiting.is_some() { "NO RUN" } else { r.status.as_str() };
        text(cx, w - 30.0, y + 56.0, status, if r.live && !r.eof { LABEL } else { LABEL_DIM }, 9.5, Set::Right);
        let bottom = self.meters_bottom() as f64;
        self.draw_meters(cx, w, bottom + 14.0);
        if self.chassis_height() != 0 {
            self.draw_chassis(cx, w, bottom + 6.0, h - 14.0);
        }
    }

    fn draw_meters(&self, cx: &Context, w: f64, h: f64) {
        let top = SRC_H - 4.0;
        pane(cx, 14.0, top, w - 28.0, h - top - 14.0);
        let m = &self.readout.meters;
        let now = self.now();
        text(cx, 30.0, top + 20.0, "ACTIVITY", LABEL, 9.5, Set::Bold);
        text(cx, w - 30.0, top + 20.0, "RATE / HIGHEST SEEN AT LED 10", LABEL_DIM, 8.0, Set::Right);
        let (x0, lw, lh, pitch) = (118.0, 26.0, 15.0, 32.0);
        let mut y = top + 44.0;
        for b in m.bars() {
            let on = m.lamp(&b.key, now);
            match icon_of(&b.key) {
                Some(which) => icon(cx, which, 41.0, y + 7.5, on),
                None => text(cx, 30.0, y + 12.0, &cut(&b.label, 11), LABEL, 9.5, Set::Bold),
            }
            lamp(cx, 104.0, y + 7.5, 4.0, on);
            let (lit, peak) = (m.lit(&b.key), m.peak_led(&b.key));
            for j in 0..10 {
                let on = j < lit;
                led(cx, x0 + j as f64 * pitch, y, lw, lh, on || (j + 1 == peak && peak > lit), !on);
            }
            let rate = if m.n != 0 { fmt_value(b, m.shown(&b.key)) } else { "--".to_string() };
            text(cx, w - 30.0, y + 10.0, &rate, LABEL, 10.0, Set::Right);
            // each bar carries its own full scale: the highest it has read
            text(cx, w - 30.0, y + 22.0, &fmt_value(b, m.full_scale(&b.key).unwrap_or(0.0)), LABEL_DIM, 7.5, Set::Right);
            // the printers' jobs and pages, between the printer's lamps and its rate
            if let Some((jobs, pages)) = (b.key == PRINTER_BAR).then(|| self.readout.machine.printed()).flatten() {
                let x = x0 + 9.0 * pitch + lw + 14.0;
                text(cx, x, y + 10.0, &format!("JOBS {}", commas(jobs)), LABEL, 8.5, Set::Left);
                text(cx, x, y + 22.0, &format!("PAGES {}", commas(pages)), LABEL, 8.5, Set::Left);
            }
            y += BAR_PITCH;
        }
        self.draw_cells(cx, w, y + 4.0, now);
    }

    fn draw_cells(&self, cx: &Context, w: f64, y0: f64, now: f64) {
        let m = &self.readout.meters;
        let cells = m.cells();
        if cells.is_empty() {
            return;
        }
        cx.rgb(GLASS_EDGE);
        cx.line_width(1.0);
        cx.move_to(30.0, y0);
        cx.line_to(w - 30.0, y0);
        cx.stroke();
        let shown = &cells[..cells.len().min(MAX_CELLS)];
        let cw = (w - 60.0) / CELL_COLS as f64;
        for (i, c) in shown.iter().enumerate() {
            let x = 30.0 + (i % CELL_COLS) as f64 * cw;
            let y = y0 + 20.0 + (i / CELL_COLS) as f64 * 20.0;
            lamp(cx, x + 4.0, y - 4.0, 3.0, m.lamp(&c.key, now));
            text(cx, x + 14.0, y, &cut(&c.label, 12), LABEL_DIM, 8.5, Set::Left);
            let v = m.value.get(&c.key).copied().unwrap_or(0.0);
            let txt = if c.kind == Kind::Lamp {
                String::new()
            } else if m.n == 0 {
                "--".to_string()
            } else if c.kind == Kind::Gauge {
                fmt_value(c, v)
            } else {
                fmt_total(v)
            };
            text(cx, x + cw - 12.0, y, &txt, LABEL, 9.5, Set::Right);
        }
        if cells.len() > MAX_CELLS {
            let rows = (shown.len() + CELL_COLS - 1) / CELL_COLS;
            text(cx, w - 30.0, y0 + 20.0 + rows as f64 * 20.0, &format!("+{} more", cells.len() - MAX_CELLS), LABEL_DIM, 8.0, Set::Right);
        }
    }

    fn draw_chassis(&self, cx: &Context, w: f64, top: f64, bottom: f64) {
        pane(cx, 14.0, top, w - 28.0, bottom - top);
        let machine = &self.readout.machine;
        text(cx, 30.0, top + 20.0, "MACHINE", LABEL, 9.5, Set::Bold);
        let state = if machine.ended { "EMULATOR ENDED".to_string() } else { machine.state().unwrap_or("").to_uppercase() };
        text(cx, w - 30.0, top + 20.0, &state, LABEL_DIM, 8.0, Set::Right);
        let mut y = top + 30.0 + CHASSIS_PITCH - 6.0;
        let now = self.now();
        for row in self.chassis_rows() {
            lamp(cx, 34.0, y - 4.0, 3.0, row.lit);
            text(cx, 44.0, y, &row.label, LABEL_DIM, 8.5, Set::Bold);
            // a disk unit row: each unit's activity lamp, then the text in the room left
            let lit: Vec<bool> = row.units.iter().filter_map(|n| self.readout.meters.unit_lamp(*n, now)).collect();
            for (i, on) in lit.iter().enumerate() {
                lamp(cx, 122.0 + UNIT_LAMP_PITCH * i as f64, y - 4.0, 2.6, *on);
            }
            let lamps = if lit.is_empty() { 0.0 } else { UNIT_LAMP_PITCH * lit.len() as f64 + 8.0 };
            text(cx, 118.0 + lamps, y, &cut(&row.text, 70 - (lamps / 5.7).ceil() as usize), LABEL, 9.5, Set::Left);
            y += CHASSIS_PITCH;
        }
        let note = self.note();
        if !note.is_empty() {
            let bright = !self.note.is_empty() && self.wall - self.note_wall < NOTE_BRIGHT;
            text(cx, 44.0, y, &cut(note, 80), if bright || self.note.is_empty() { LABEL } else { LABEL_DIM }, 9.0, Set::Left);
        }
    }

    /// The picture in memory, at its own size.
    pub fn image(&self) -> Result<Image, Unavailable> {
        if self.s38().is_some() {
            let local = s38_window::Local::default();
            return s38_window::image(&s38_window::Art::new()?, &self.s38_view(&local));
        }
        let h = self.height();
        let mut img = Image::new(WIDTH, h)?;
        img.draw(|cx| self.draw(cx, WIDTH as f64, h as f64));
        Ok(img)
    }
}

// ---- the window -----------------------------------------------------------------------------

const OPTICAL: usize = 0;
const LOAD_DISC: usize = 1;
const EJECT: usize = 2;
const TAPE: usize = 3;
const LOAD_TAPE: usize = 4;
const SCRATCH: usize = 5;
const UNLOAD: usize = 6;
const PANEL: usize = 7;
const IPL: usize = 8;
const KEYLOCK: usize = 9;
const IPL_TYPE: usize = 10;
const POWER: usize = 11;
const FUNCTION: usize = 12;
const FN_DOWN: usize = 13;
const FN_UP: usize = 14;
const FN_ENTER: usize = 15;
// the System/38's menus
const FORCE_OFF: usize = 20;
const MAINTENANCE: usize = 21;
const QUIT: usize = 22;
const STATUS_LINE: usize = 23;
/// A diskette place's items: `DISKETTE + 3 * place + action`, the place an index into
/// [`diskette_places`], the action one of the three below.
const DISKETTE: usize = 100;
const DISKETTE_LOAD: usize = 0;
const DISKETTE_LOAD_FOLDER: usize = 1;
const DISKETTE_EJECT: usize = 2;

/// The System/38's diskette places as the run names them, each with the position its diskette
/// has on the wire (0: a whole magazine): M1 and M2, their slots M1.1-M2.10 (positions 1-20),
/// the I/O slots S1-S3 (21-23).
fn diskette_places() -> Vec<(String, u8)> {
    let mut out = vec![("M1".to_string(), 0), ("M2".to_string(), 0)];
    out.extend((1..=20u8).map(|p| (format!("M{}.{}", (p - 1) / 10 + 1, (p - 1) % 10 + 1), p)));
    out.extend((1..=3u8).map(|s| (format!("S{s}"), 20 + s)));
    out
}

/// How long the IPL button stays armed after its first click, in seconds.
const IPL_CONFIRM_SECONDS: f64 = 5.0;

// ---- the System/38's screen and panel, side by side -------------------------------------------

/// The bars a resized window leaves around the picture when its proportions do not match.
const LETTERBOX: Rgb = (0x12 as f64 / 255.0, 0x12 as f64 / 255.0, 0x12 as f64 / 255.0);
/// The cream moulding frames the dark face with an even border on every side.  The picture is as
/// tall as the panel (762), whose face is 684, so the border is (762 - 684) / 2 = 39 top and
/// bottom; the sides repeat it.
const S38_BORDER: f64 = 39.0;
/// The CRT's left edge (2 inside the face, as on the panel's own card), the gap to the panel, and
/// the panel's left edge, in the combined picture.
const S38_SCREEN_X: f64 = S38_BORDER + 2.0;
const S38_PANEL_X: f64 = S38_SCREEN_X + s38_screen::WIDTH + 8.0;
/// The dark face's right edge: the panel card's dark face is 738 wide from its x 8, so the panel's
/// content ends 2 before here, and the even border repeats to the picture's right edge.
const S38_FACE_RIGHT: f64 = S38_PANEL_X + 740.0;
/// The combined picture's size: the face plus the even cream border all round.
const S38_WIDTH: usize = (S38_FACE_RIGHT + S38_BORDER) as usize;
const S38_HEIGHT: usize = s38_window::HEIGHT;
/// The console's moulding (the cream stage) and the dark face set into it, which the screen and
/// the panel share, as the web console has them: the stage fills the picture to its edge -- a
/// single, even border -- and the face spans the CRT on the left and the panel to its right.
const S38_STAGE: (f64, f64, f64, f64) = (0.0, 0.0, S38_WIDTH as f64, S38_HEIGHT as f64);
/// The face sits inside the even border; its height holds the panel, the CRT centred down its
/// left column.
const S38_FACE: (f64, f64, f64, f64) =
    (S38_BORDER, S38_BORDER, S38_FACE_RIGHT - S38_BORDER, S38_HEIGHT as f64 - 2.0 * S38_BORDER);
/// The CRT, shorter than the face, is centred down its left column.
const S38_SCREEN_Y: f64 = S38_FACE.1 + (S38_FACE.3 - s38_screen::HEIGHT) / 2.0;
/// The panel's contents sit this far down the picture, so they centre on the shared face as they
/// do on their own card (whose face begins 28 below the card's top; here it begins at S38_FACE.1).
const S38_PANEL_Y: f64 = S38_FACE.1 - 28.0;
/// The status line's bar under the picture (Machine > Show status line): white, its height and
/// its ink, dark while the note is fresh, then muted.
const S38_STATUS_H: f64 = 28.0;
const S38_STATUS_BG: u32 = 0xffffff;
const S38_STATUS_FG: u32 = 0x1a1a18;
const S38_STATUS_MUTED: u32 = 0x6b6a64;
/// How often a retry reaches for the console port while the machine brings it up, in seconds.
const CONSOLE_RETRY: f64 = 1.0;

/// The GDK keyvals the console keymap needs (`gdk/gdkkeysyms.h`).
mod gdk {
    pub const ESCAPE: u32 = 0xff1b;
    pub const RETURN: u32 = 0xff0d;
    pub const KP_ENTER: u32 = 0xff8d;
    pub const SHIFT_L: u32 = 0xffe1;
    pub const SHIFT_R: u32 = 0xffe2;
    pub const CAPS_LOCK: u32 = 0xffe5;
    pub const CONTROL_L: u32 = 0xffe3;
    pub const CONTROL_R: u32 = 0xffe4;
    pub const ALT_R: u32 = 0xffea;
    pub const ISO_LEVEL3_SHIFT: u32 = 0xfe03;
    pub const TAB: u32 = 0xff09;
    pub const ISO_LEFT_TAB: u32 = 0xfe20;
    pub const BACKSPACE: u32 = 0xff08;
    pub const LEFT: u32 = 0xff51;
    pub const UP: u32 = 0xff52;
    pub const RIGHT: u32 = 0xff53;
    pub const DOWN: u32 = 0xff54;
    pub const PAGE_UP: u32 = 0xff55;
    pub const PAGE_DOWN: u32 = 0xff56;
    pub const F1: u32 = 0xffbe;
    pub const F24: u32 = 0xffd5;
    /// The modifier state bits.
    pub const SHIFT: u32 = 1;
    pub const LOCK: u32 = 2;
    pub const CONTROL: u32 = 4;
    pub const ALT: u32 = 8;
    /// The level-3 shift (AltGr), where Right Alt is that.
    pub const LEVEL3: u32 = 0x80;
    /// Latin-1 printable keyvals are their code points; other Unicode is this flag plus the code point.
    pub const UNICODE: u32 = 0x0100_0000;
}

/// The character a numeric keypad key types with Num Lock on: its digits, the decimal point and
/// the four operators.  The System/38 console's keyboard has no keypad, so these are only the
/// characters, typed as the main keys type them (`+` and `-` are not Field+ and Field-).
fn keypad(keyval: u32) -> Option<char> {
    match keyval {
        0xffb0..=0xffb9 => char::from_digit(keyval - 0xffb0, 10), // KP_0..KP_9
        0xffae => Some('.'),                                       // KP_Decimal
        0xffaa => Some('*'),                                       // KP_Multiply
        0xffab => Some('+'),                                       // KP_Add
        0xffad => Some('-'),                                       // KP_Subtract
        0xffaf => Some('/'),                                       // KP_Divide
        _ => None,
    }
}

/// The character a printable keyval stands for (`None` when it is not one).
fn printable(keyval: u32) -> Option<char> {
    match keyval {
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(keyval),
        k if k & gdk::UNICODE != 0 => char::from_u32(k & 0x00ff_ffff),
        k => keypad(k),
    }
}

/// Whether a key is a character as typed: a printable keyval with neither Control nor Alt held.
/// [`Window::key`] leaves such a key to the input method; a printable key with Alt it does not take
/// at all, and the input method judges it too -- on macOS a character a layout makes with Option,
/// which GDK reports with Alt held, is committed as that character, and elsewhere Alt+key types
/// nothing.  A key the input method lets by is typed only if it is such a one.
fn typed(keyval: u32, state: u32) -> bool {
    printable(keyval).is_some() && state & (gdk::CONTROL | gdk::ALT) == 0
}

/// A keyval as a hex digit, for Hex-keyed characters.
fn hex_digit(keyval: u32) -> Option<u8> {
    keypad(keyval).or_else(|| char::from_u32(keyval)).and_then(|c| c.to_digit(16)).map(|d| d as u8)
}

/// A key the console takes, from a GDK keyval and modifier state, as the Pacific project's browser console maps the
/// keyboard (IBM Client Access's convention).  `hex` is whether Hex is held (then Alt is the Hex key, not a
/// modifier).  `None` is a key the console has no use for (Escape among them: the window keeps it, [`Window::key`]).
fn console_key(keyval: u32, state: u32, hex: bool) -> Option<Key> {
    let shift = state & gdk::SHIFT != 0;
    let ctrl = state & gdk::CONTROL != 0;
    let alt = state & gdk::ALT != 0 && !hex;
    match keyval {
        gdk::CONTROL_R => Some(if shift { Key::Newline } else { Key::Aid(Aid::Enter) }),
        gdk::CONTROL_L => (!alt).then_some(Key::Reset),
        gdk::RETURN | gdk::KP_ENTER => Some(Key::Aid(Aid::Enter)),
        gdk::PAGE_DOWN => Some(Key::Aid(Aid::RollUp)),
        gdk::PAGE_UP => Some(Key::Aid(Aid::RollDown)),
        gdk::TAB => Some(if shift { Key::Backtab } else { Key::Tab }),
        gdk::ISO_LEFT_TAB => Some(Key::Backtab),
        gdk::BACKSPACE => Some(Key::Backspace),
        gdk::LEFT if !alt && !ctrl => Some(Key::Left),
        gdk::RIGHT if !alt && !ctrl => Some(Key::Right),
        gdk::UP if !alt && !ctrl => Some(Key::Up),
        gdk::DOWN if !alt && !ctrl => Some(Key::Down),
        gdk::F1..=gdk::F24 => {
            let n = (keyval - gdk::F1 + 1) as u8;
            if n == 1 && alt {
                Some(Key::Aid(Aid::Help))
            } else if n > 12 {
                Some(Key::Aid(Aid::Cf(n)))
            } else {
                Some(Key::Aid(Aid::Cf(if shift { n + 12 } else { n })))
            }
        }
        k if k == '2' as u32 && ctrl => Some(Key::Char(if shift { '|' } else { '¢' })),
        // Ctrl+Shift+2 as a keyboard sends it: with Shift the key is its upper character
        0x40 if ctrl => Some(Key::Char('|')),
        0x5e if !ctrl && !alt => Some(Key::Char('¬')), // Shift+6, the 5250's "not"
        _ if !ctrl && !alt => printable(keyval).map(Key::Char),
        _ => None,
    }
}

/// The window's connection to a running System/38's console: the session that drives the core from the wire, the
/// records the reader thread hands over, and the keyboard's own state (Upper Shift for the indicator -- a Shift
/// key held, or Shift Lock on -- and Hex held).
struct Console38 {
    session: Session,
    records: Receiver<Net>,
    shift_held: bool,
    shift_lock: bool,
    hex: bool,
    hex_digit: Option<u8>,
}

impl Console38 {
    fn new(sender: net::Sender, records: Receiver<Net>) -> Console38 {
        Console38 { session: Session::new(sender, None), records, shift_held: false, shift_lock: false, hex: false, hex_digit: None }
    }

    /// Upper Shift, as the indicator shows it.
    fn shift(&self) -> bool {
        self.shift_held || self.shift_lock
    }

    /// The keyboard's shift and Hex state kept in step with a key going down: `keyval` and the modifiers held
    /// before it.  A Shift key shifts from its own press, and Shift Lock turns over on its own; Hex ends when a
    /// key comes with neither Alt nor the level-3 shift held (Right Alt came up where the window did not see it).
    fn modifiers(&mut self, keyval: u32, state: u32) {
        self.shift_held = state & gdk::SHIFT != 0 || keyval == gdk::SHIFT_L || keyval == gdk::SHIFT_R;
        self.shift_lock = (state & gdk::LOCK != 0) != (keyval == gdk::CAPS_LOCK);
        if self.hex && !is_hex_key(keyval) && state & (gdk::ALT | gdk::LEVEL3) == 0 {
            self.hex = false;
            self.hex_digit = None;
        }
    }
}

/// The key that is Hex while it is held: Right Alt, as a keyboard has it or as the level-3 shift.
fn is_hex_key(keyval: u32) -> bool {
    keyval == gdk::ALT_R || keyval == gdk::ISO_LEVEL3_SHIFT
}

/// What the thread that reaches for the console's port hands over.
enum Reached {
    /// The connection, open.
    Open(net::Sender, Receiver<Net>),
    /// The port is declared but did not open (the machine is not up yet), or the chassis could not be read or
    /// did not parse (it may be being written): tried again.
    Down,
    /// There is no port to reach (not a System/38, no `[station."0.0"]` port): not tried again while the
    /// window is open.
    None,
}

/// Everything a System/38's picture in the window is drawn from, as it was last drawn: the window draws again
/// only when one of them has changed.
#[derive(Clone, Debug, PartialEq)]
struct S38Drawn {
    line: Option<crate::panel_feed::S38Line>,
    supply: bool,
    positions: [u8; 2],
    load_lit: bool,
    test: Option<s38_window::Test>,
    knobs: (usize, usize),
    power_key_locked: bool,
    auto_impl: bool,
    held: Option<s38_window::Target>,
    attention: bool,
    /// The status line, while it is shown: the note and whether it is fresh.
    status: Option<(String, bool)>,
    /// The console: whether one is reached, how many times it has changed, the cursor's phase, Upper Shift.
    console: Option<(u64, bool, bool)>,
}

/// The controls under the picture, in three rows: the drives' media, the control panel, the
/// function selector.
fn controls() -> Vec<Control> {
    [
        (0, OPTICAL, "OPTICAL", false),
        (0, LOAD_DISC, "LOAD DISC...", true),
        (0, EJECT, "EJECT", true),
        (0, TAPE, "   TAPE", false),
        (0, LOAD_TAPE, "LOAD TAPE...", true),
        (0, SCRATCH, "SCRATCH...", true),
        (0, UNLOAD, "UNLOAD", true),
        (1, PANEL, "PANEL", false),
        (1, KEYLOCK, "KEYLOCK", true),
        (1, IPL_TYPE, "IPL TYPE", true),
        (1, IPL, "IPL (FN 03)", true),
        (1, POWER, "POWER", true),
        (2, FUNCTION, "FUNCTION", false),
        (2, FN_DOWN, "▼", true),
        (2, FN_UP, "▲", true),
        (2, FN_ENTER, "ENTER", true),
    ]
    .into_iter()
    .map(|(row, id, text, button)| Control { id, text, button, row })
    .collect()
}

const CSS: &str = r#"
window.solstice { background-color: #1c1f21; }
box.controls { background-color: #1c1f21; padding: 0 14px 12px 14px; }
box.controls button { background: #0f1c1f; color: #2e8f99; border: 1px solid #0a1c21;
                      border-radius: 4px; font-family: "DejaVu Sans Mono"; font-size: 10px;
                      font-weight: bold; padding: 4px 12px; min-height: 0; }
box.controls button:hover { color: #a8faff; border-color: #17a3ad; }
box.controls button:disabled { color: #1c575c; }
box.controls label { color: #1c575c; font-family: "DejaVu Sans Mono"; font-size: 9px; }
"#;

/// Milliseconds between the window's ticks: the wire drained, the meters run on.
const TICK_MS: u32 = 40;

/// The window's side of a run: the picture, the wire it is fed from, what was last shown.
struct Window {
    pic: Picture,
    dir: PathBuf,
    wire: Option<Receiver<Wire>>,
    /// The way to ask the run attached to.
    control: Option<crate::control::Client>,
    next_try: f64,
    ended: bool,
    /// What the window last showed.
    shown: Shown,
    /// When the IPL button was armed by its first click (0: not armed).
    ipl_armed: f64,
    /// When the POWER button was armed to remove the processor's power (0: not armed).
    power_armed: f64,
    /// A System/38's panel: what the window keeps of its own, and what its picture is drawn from.
    s38: s38_window::Local,
    s38_art: Option<s38_window::Art>,
    /// The System/38's screen (CRT): its bezel and glass, once made.
    s38_screen_art: Option<s38_screen::Art>,
    /// The System/38's status line is shown: the window's last word (a request made, the machine's
    /// refusal, a run that ended) in a bar under the picture.  Off unless the operator turns it on
    /// (Machine > Show status line): the picture is the machine's alone.
    status_line: bool,
    /// The status line's bar in pixels, at the picture's scale when it was turned on: what the
    /// window grows by so the picture keeps its size.
    bar_px: i32,
    /// What the window has actually grown by for the bar, and takes away again when it is hidden:
    /// a maximized or fullscreen window is not grown ([`Ui::grow`]), and keeps its size.
    grown: i32,
    /// The machine directory's chassis says it is a System/38: the window is its console from the
    /// start, before a run has said so on the wire (and when none is attached).
    is_s38: bool,
    /// The connection to a running System/38's console, once it is reached.
    console: Option<Console38>,
    /// The next wall-clock time to reach for the console port (0: now).
    console_try: f64,
    /// A thread is reaching for the console's port: what it will hand over.
    console_pending: Option<Receiver<Reached>>,
    /// The console spoke a protocol this client does not know: it is not reached for again.
    console_refused: bool,
    /// How many times the console's screen or keyboard has changed.
    console_changes: u64,
    /// What the System/38's picture was last drawn from.
    s38_drawn: Option<S38Drawn>,
    /// How the last draw fit the picture into the window: the uniform scale and the letterbox
    /// offset, so a click maps back to the picture.
    view: Fit,
    /// File > Quit was chosen: the next tick closes the window.
    quit: bool,
}

/// A picture of `base` size fit into a window, keeping its proportions: scaled by `scale` about
/// the top left and shifted right and down by (`off_x`, `off_y`) so it sits centred, with equal
/// bars on the two sides that have room to spare.
#[derive(Clone, Copy)]
struct Fit {
    scale: f64,
    off_x: f64,
    off_y: f64,
}

impl Default for Fit {
    fn default() -> Self {
        Fit { scale: 1.0, off_x: 0.0, off_y: 0.0 }
    }
}

impl Fit {
    /// Fit a `base_w` x `base_h` picture into `width` x `height`: the largest uniform scale that
    /// holds it, centred.  A zero or negative extent leaves the identity.
    fn new(width: i32, height: i32, base_w: f64, base_h: f64) -> Fit {
        if width <= 0 || height <= 0 || base_w <= 0.0 || base_h <= 0.0 {
            return Fit::default();
        }
        let scale = (width as f64 / base_w).min(height as f64 / base_h).max(f64::MIN_POSITIVE);
        Fit { scale, off_x: (width as f64 - base_w * scale) / 2.0, off_y: (height as f64 - base_h * scale) / 2.0 }
    }

    /// The point (`x`, `y`) in the window, back in the picture's own coordinates.
    fn unmap(&self, x: f64, y: f64) -> (f64, f64) {
        ((x - self.off_x) / self.scale, (y - self.off_y) / self.scale)
    }
}

/// What the window last showed, so a tick changes only what changed: before the first tick,
/// nothing.
#[derive(Default)]
struct Shown {
    /// The picture's height.
    height: usize,
    title: String,
    /// Whether the tape controls are visible (`None`: not set yet).
    tape: Option<bool>,
    /// Whether the controls are live (`None`: not set yet).
    live: Option<bool>,
    /// Whether the note is bright.
    bright: bool,
    /// The power lamp (`None`: the run has not said its state).
    power: Option<bool>,
    /// Whether the System/38's panel is shown (`None`: not set yet).
    s38: Option<bool>,
}

/// The folder a dialog opens in: the one the drive's current medium is in.
fn folder(path: Option<&str>) -> Option<PathBuf> {
    let parent = Path::new(path?).parent()?;
    parent.is_dir().then(|| parent.to_path_buf())
}

impl Window {
    /// The window on the machine in `dir`, nothing attached yet.
    fn new(dir: PathBuf, is_s38: bool) -> Window {
        Window {
            pic: Picture { function: Some(Selected::FIRST), ..Picture::default() },
            dir,
            wire: None,
            control: None,
            next_try: 0.0,
            ended: false,
            shown: Shown::default(),
            ipl_armed: 0.0,
            power_armed: 0.0,
            s38: s38_window::Local::default(),
            s38_art: None,
            s38_screen_art: None,
            status_line: false,
            bar_px: 0,
            grown: 0,
            is_s38,
            console: None,
            console_try: 0.0,
            console_pending: None,
            console_refused: false,
            console_changes: 0,
            s38_drawn: None,
            view: Fit::default(),
            quit: false,
        }
    }

    /// The window is a System/38's console: its chassis says so, or the run has on the wire.
    fn s38_shown(&self) -> bool {
        self.is_s38 || self.pic.s38().is_some()
    }

    /// The system has power and the control supply is on: the screen is lit and takes the keyboard.
    fn s38_power(&self) -> bool {
        self.pic.waiting.is_none() && !self.pic.readout.eof && self.pic.s38().is_some_and(|l| l.power)
    }

    /// What the System/38's picture is drawn from now ([`S38Drawn`]).
    fn s38_drawn(&self) -> S38Drawn {
        let view = self.pic.s38_view(&self.s38);
        let wall = self.pic.wall;
        S38Drawn {
            line: view.line.cloned(),
            supply: view.supply,
            positions: self.s38.positions(view.line, wall),
            load_lit: wall < self.s38.load_lit_until,
            test: self.s38.test,
            knobs: (self.s38.intensity, self.s38.alarm as usize),
            power_key_locked: self.s38.power_key_locked,
            auto_impl: self.s38.auto_impl(view.line, wall),
            held: self.s38.held,
            attention: self.s38.attention,
            status: self.status_line.then(|| (view.note.to_string(), view.note_bright)),
            // the cursor blinks only on a lit screen
            console: self.console.as_ref().map(|c| (self.console_changes, self.s38_power() && cursor_blink(wall), c.shift())),
        }
    }

    /// The System/38's menus: the tape unit, the diskette drive place by place with what each
    /// holds, and the machine's own (what the panel's picture has no control for).
    fn s38_menus(&self) -> Vec<Menu> {
        let live = self.pic.readout.can_change();
        let item = |id: usize, text: String| Entry::Item { id, text, enabled: live };
        let mut menus = Vec::new();
        if self.pic.readout.machine.get("tape").is_some() {
            let reel = self.medium(Unit::Tape);
            let mounted = reel.as_deref().map_or("No reel mounted".to_string(), |p| format!("Mounted: {}", Path::new(p).file_name().map_or(p.to_string(), |n| n.to_string_lossy().to_string())));
            menus.push(Menu {
                title: "Tape".to_string(),
                entries: vec![
                    Entry::says(mounted),
                    Entry::Rule,
                    item(LOAD_TAPE, "Load tape…".to_string()),
                    item(SCRATCH, "New scratch tape…".to_string()),
                    Entry::Item { id: UNLOAD, text: "Unload".to_string(), enabled: live && reel.is_some() },
                ],
            });
        }
        // what each position holds, by the wire's facts
        let mut held: Vec<Option<String>> = vec![None; 24];
        for f in self.pic.readout.machine.diskettes() {
            let crate::viewer::Fact::Diskette { held: h, .. } = f else { continue };
            for d in h {
                if let Some(at) = held.get_mut(usize::from(d.position)) {
                    *at = Some(d.volume.clone().or_else(|| d.file.clone()).unwrap_or_else(|| "unlabelled".to_string()));
                }
            }
        }
        let places = diskette_places();
        let id_of = |place: &str, action: usize| DISKETTE + 3 * places.iter().position(|(p, _)| p == place).unwrap_or(0) + action;
        let one = |place: &str, position: u8, name: String| {
            let what = held[usize::from(position)].clone();
            let full = what.is_some();
            Entry::Sub(
                format!("{name}: {}", what.unwrap_or_else(|| "empty".to_string())),
                vec![item(id_of(place, DISKETTE_LOAD), "Load diskette…".to_string()), Entry::Item { id: id_of(place, DISKETTE_EJECT), text: "Eject".to_string(), enabled: live && full }],
            )
        };
        let mut drive = Vec::new();
        for m in 1..=2u8 {
            let place = format!("M{m}");
            let count = (1..=10u8).filter(|n| held[usize::from((m - 1) * 10 + n)].is_some()).count();
            let mut inner = vec![
                item(id_of(&place, DISKETTE_LOAD_FOLDER), "Load magazine from folder…".to_string()),
                Entry::Item { id: id_of(&place, DISKETTE_EJECT), text: "Eject magazine".to_string(), enabled: live && count > 0 },
                Entry::Rule,
            ];
            inner.extend((1..=10u8).map(|n| one(&format!("M{m}.{n}"), (m - 1) * 10 + n, format!("Position {n}"))));
            drive.push(Entry::Sub(format!("Magazine {m}: {}", match count { 0 => "empty".to_string(), 1 => "1 diskette".to_string(), n => format!("{n} diskettes") }), inner));
        }
        drive.push(Entry::Rule);
        drive.extend((1..=3u8).map(|s| one(&format!("S{s}"), 20 + s, format!("Slot S{s}"))));
        menus.push(Menu { title: "Diskette".to_string(), entries: drive });
        let line = self.pic.s38();
        // the machine menu comes first, where a File menu would be, and ends in Quit
        let machine = Menu {
            title: "Machine".to_string(),
            entries: vec![
                // asked twice by its place, not by a clock: a menu whose items changed while it
                // was open would be replaced under the pointer
                Entry::Sub(
                    "Force power off".to_string(),
                    vec![
                        Entry::says("Nothing is shut down first"),
                        Entry::Item { id: FORCE_OFF, text: "Remove the system's power now".to_string(), enabled: live && line.is_some_and(|l| l.power) },
                    ],
                ),
                Entry::Rule,
                item(MAINTENANCE, if line.is_some_and(|l| l.maintenance) { "Maintenance mode: turn off".to_string() } else { "Maintenance mode: turn on".to_string() }),
                Entry::Rule,
                // the window's own, whatever the run
                Entry::item(STATUS_LINE, if self.status_line { "Hide status line" } else { "Show status line" }),
                Entry::Rule,
                // Quit closes this window only: the run it is attached to goes on
                Entry::item(QUIT, "Quit"),
            ],
        };
        menus.insert(0, machine);
        menus
    }

    fn medium(&self, unit: Unit) -> Option<String> {
        match self.pic.readout.machine.get(unit.name()) {
            Some(crate::viewer::Fact::Optical { path, .. }) | Some(crate::viewer::Fact::Tape { path, .. }) => path.clone(),
            _ => None,
        }
    }

    fn request(&mut self, unit: Unit, named: Option<&str>) {
        let note = ansi::media_request(self.control.as_ref(), unit, named);
        self.pic.say(&note);
    }

    /// A click's request of the System/38's panel sent, and the note that says so.
    fn s38_request(&mut self, req: s38_window::Request) {
        let control = self.control.as_ref();
        let note = match req {
            s38_window::Request::Switches { left, right, maintenance } => ansi::s38_switches_request(control, left, right, maintenance),
            s38_window::Request::Load => ansi::s38_load_request(control),
            s38_window::Request::PowerOn => ansi::power_request(control, true),
            s38_window::Request::PowerOff => ansi::power_request(control, false),
            s38_window::Request::AutoImpl(on) => ansi::s38_auto_impl_request(control, on),
        };
        self.pic.say(&note);
    }

    /// The window grown by the status line's bar while it is shown and shrunk by what it grew
    /// while it is not: `grow` changes the window's height and says whether it did.  One that
    /// did not (maximized, fullscreen) is asked again at the next tick, so a window grows for the
    /// bar once it is a window again, and never shrinks by a bar it was not grown by.
    fn regrow(&mut self, grow: impl FnOnce(i32) -> bool) {
        if self.status_line && self.grown == 0 && self.bar_px > 0 {
            if grow(self.bar_px) {
                self.grown = self.bar_px;
            }
        } else if !self.status_line && self.grown != 0 && grow(-self.grown) {
            self.grown = 0;
        }
    }

    /// Reach for the System/38's console port and start a session on it, when one is not open and it is time to
    /// try again.  A directory that is not a System/38's, or whose console declares no port, has no console: the
    /// window shows the panel alone and does not look again.  A port not yet up, or a chassis that could not be
    /// read or did not parse, is tried again a second after the try ends.
    ///
    /// The chassis is read and the port opened on a thread of their own, one at a time: opening can wait on the
    /// network ([`net::CONNECT_WAIT`]), and the window must not wait with it.
    fn connect_console(&mut self, wall: f64) {
        if self.console.is_some() || self.console_refused {
            return;
        }
        if let Some(pending) = &self.console_pending {
            match pending.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Ok(Reached::Open(sender, records)) => {
                    self.console = Some(Console38::new(sender, records));
                    self.console_changes += 1;
                }
                Ok(Reached::None) => self.console_try = f64::INFINITY,
                Ok(Reached::Down) | Err(mpsc::TryRecvError::Disconnected) => self.console_try = wall + CONSOLE_RETRY,
            }
            self.console_pending = None;
            return;
        }
        if wall < self.console_try {
            return;
        }
        let (dir, (done, pending)) = (self.dir.clone(), mpsc::channel::<Reached>());
        std::thread::spawn(move || {
            let reached = match crate::s38tn::console_lookup(&dir) {
                Err(e) if e.lasting => Reached::None,
                Err(_) => Reached::Down,
                Ok(addr) => {
                    let (tx, rx) = mpsc::channel();
                    match net::connect(&addr, move |n| tx.send(n).is_ok()) {
                        Ok(sender) => Reached::Open(sender, rx),
                        Err(_) => Reached::Down,
                    }
                }
            };
            let _ = done.send(reached);
        });
        self.console_pending = Some(pending);
    }

    /// Take the console's records into the session.  The connection is dropped if it closed (a new one is
    /// reached for while the machine stays up), and for good if the host speaks a protocol this client does not
    /// know: the window says so, and shows the panel alone.
    fn drain_console(&mut self) {
        let Some(c) = &mut self.console else { return };
        let (mut changed, mut lost, mut refused) = (false, false, None);
        loop {
            match c.records.try_recv() {
                Ok(Net::Record(r)) => {
                    changed = true;
                    if let Err(why) = c.session.apply(&r) {
                        refused = Some(why);
                        break;
                    }
                }
                Ok(Net::Closed(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                    lost = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if let Some(why) = refused {
            self.console_refused = true;
            self.pic.say(&format!("console: {why}"));
            lost = true;
        }
        if lost {
            self.console = None;
            self.console_try = self.pic.wall + CONSOLE_RETRY;
        }
        if changed || lost {
            self.console_changes += 1;
        }
    }

    /// What the screen is drawn from: the console's buffer, or a blank one before it is reached.
    fn draw_screen(&self, cx: &Context, scr: &s38_screen::Art, power: bool) {
        let blank;
        let (con, shift) = match &self.console {
            Some(c) => (&c.session.con, c.shift()),
            None => {
                blank = Console::new();
                (&blank, false)
            }
        };
        let view = s38_screen::View {
            con,
            power,
            intensity: self.s38.intensity,
            cursor_on: self.console.is_some() && cursor_blink(self.pic.wall),
            shift,
            lamp_test: self.s38.test == Some(s38_window::Test::Lamp),
        };
        s38_screen::draw(cx, scr, &view);
    }
}

/// The cursor's blink: on for the first half of each second.
fn cursor_blink(wall: f64) -> bool {
    (wall * 2.0) as i64 % 2 == 0
}

impl Face for Window {
    fn draw(&mut self, cx: &Context, width: i32, height: i32) {
        if self.s38_shown() {
            if self.s38_art.is_none() {
                self.s38_art = s38_window::Art::new().ok();
            }
            if self.s38_screen_art.is_none() {
                self.s38_screen_art = s38_screen::Art::new().ok();
            }
            if let (Some(art), Some(scr)) = (&self.s38_art, &self.s38_screen_art) {
                // the screen is dark without the control supply, whatever the wire's last line said
                let power = self.s38_power();
                // fit the fixed picture into the window, keeping its proportions; the bars around it
                let bar = if self.status_line { S38_STATUS_H } else { 0.0 };
                self.view = Fit::new(width, height, S38_WIDTH as f64, S38_HEIGHT as f64 + bar);
                cx.rgb(LETTERBOX);
                cx.paint();
                cx.save();
                cx.translate(self.view.off_x, self.view.off_y);
                cx.scale(self.view.scale, self.view.scale);
                // the console's moulding (a single border to the picture's edge) and the dark face the two share
                let (stx, sty, stw, sth) = S38_STAGE;
                s38_window::bevelled(cx, stx, sty, stw, sth, 2.0, 0, s38_window::STAGE_CREAM, (4.0, s38_window::STAGE_HI), (4.0, s38_window::STAGE_LO));
                let (fx, fy, fw, fh) = S38_FACE;
                // the dark face is sunk into the cream moulding: a bevelled cream wall round the
                // opening, in shadow at the top-left and catching the light at the lower-right, so
                // the black section reads as recessed into the white, not flush (corestore photo)
                // The opening's corners are a little rounded (Commons, S38 II.jpg); on the left, where the
                // monitor fills the opening, they are rounded as the monitor's bezel is, the bezel's corner
                // lying in the opening's (inside the opening's black edge, 2 wide), so no face shows
                // between the moulding and the bezel there.
                let (wall, r) = (6.0, 12.0);
                let r_left = s38_screen::BEZEL_R + (S38_SCREEN_X - fx);
                let hex = gtk::rgb24;
                let shape = |d: f64, inset: f64| {
                    cx.new_path();
                    s38_window::rounded_sides(cx, fx + inset + d, fy + inset + d, fw - 2.0 * inset, fh - 2.0 * inset, r_left - inset, r - inset);
                };
                // the wall: lit along the bottom and right, in shadow along the top and left
                cx.save();
                shape(0.0, -wall);
                cx.rgb(hex(s38_window::STAGE_HI));
                cx.fill_preserve();
                cx.clip();
                shape(-wall, -wall);
                cx.rgb(hex(0x9b9484));
                cx.fill();
                cx.restore();
                // the face: a black edge, then the dark face with a faint light along its bottom and right
                shape(0.0, 0.0);
                cx.rgb((0.0, 0.0, 0.0));
                cx.fill();
                cx.save();
                shape(0.0, 2.0);
                cx.clip();
                shape(2.0, 2.0);
                cx.rgb(hex(s38_window::FACE_LO));
                cx.fill_preserve();
                cx.clip();
                shape(-2.0, 2.0);
                cx.rgb(hex(s38_window::FACE_DARK));
                cx.fill();
                cx.restore();
                // what is on the face stays within its rounded corners
                shape(0.0, 2.0);
                cx.clip();
                // the screen (CRT) on the face, to the left
                cx.save();
                cx.translate(S38_SCREEN_X, S38_SCREEN_Y);
                self.draw_screen(cx, scr, power);
                cx.restore();
                // where the monitor's recess meets the panel's face: the recess's own edge, rounding in at the
                // top and bottom, a dark line (Commons, S38 II.jpg)
                cx.save();
                cx.rectangle(S38_SCREEN_X + s38_screen::WIDTH / 2.0, fy, s38_screen::WIDTH, fh);
                cx.clip();
                cx.new_path();
                s38_window::rounded(cx, S38_SCREEN_X, S38_SCREEN_Y, s38_screen::WIDTH, s38_screen::HEIGHT, s38_screen::BEZEL_R);
                cx.rgb((0.0, 0.0, 0.0));
                cx.line_width(2.0);
                cx.stroke();
                cx.restore();
                // the operator/service panel's contents on the same face, to the right, centred on it;
                // clipped to its column
                cx.save();
                cx.rectangle(S38_PANEL_X, 0.0, s38_window::WIDTH as f64, s38_window::HEIGHT as f64);
                cx.clip();
                cx.translate(S38_PANEL_X, S38_PANEL_Y);
                let view = self.pic.s38_view(&self.s38);
                s38_window::contents(cx, art, &view);
                cx.restore();
                cx.restore();
                // the status line, when shown: a bar of its own under the picture, not on it (and
                // outside the face's clip, which ends with the picture)
                if self.status_line {
                    cx.save();
                    cx.translate(self.view.off_x, self.view.off_y);
                    cx.scale(self.view.scale, self.view.scale);
                    cx.rectangle(0.0, S38_HEIGHT as f64, S38_WIDTH as f64, S38_STATUS_H);
                    cx.clip();
                    cx.rgb(hex(S38_STATUS_BG));
                    cx.paint();
                    let ink = if view.note_bright { S38_STATUS_FG } else { S38_STATUS_MUTED };
                    s38_window::label(cx, S38_BORDER, S38_HEIGHT as f64 + (S38_STATUS_H - 14.0 * 1.15) / 2.0, &[view.note], 14.0, false, ink, false);
                    cx.restore();
                }
                return;
            }
        }
        // the plain panel keeps its proportions too, fit into whatever room the window gives it
        self.view = Fit::new(width, height, WIDTH as f64, self.pic.height() as f64);
        cx.rgb(LETTERBOX);
        cx.paint();
        cx.save();
        cx.translate(self.view.off_x, self.view.off_y);
        cx.scale(self.view.scale, self.view.scale);
        self.pic.draw(cx, WIDTH as f64, self.pic.height() as f64);
        cx.restore();
    }

    fn pressed(&mut self, x: f64, y: f64, back: bool) {
        self.pic.wall = sys::now();
        // the click lands on the window; take it back to the picture's own coordinates
        let (x, y) = self.view.unmap(x, y);
        // the panel takes clicks; the screen column (left of the panel) takes none
        if !self.s38_shown() || self.s38_art.is_none() || x < S38_PANEL_X {
            return;
        }
        let rot = &self.s38_art.as_ref().expect("drawn").rotaries;
        // the console does not show the maintenance switch (it lives behind the machine's cover),
        // so a click where it would be does nothing
        self.s38.held = s38_window::target(rot, x - S38_PANEL_X, y - S38_PANEL_Y)
            .filter(|t| *t != s38_window::Target::Maintenance);
        self.s38.back = back;
    }

    fn clickable(&self, x: f64, y: f64) -> bool {
        // only the System/38 console has clickable things painted on its picture (the panel's
        // switches, knobs, buttons and locks); the plain panel's controls are real GTK buttons
        let (x, y) = self.view.unmap(x, y);
        if !self.s38_shown() || self.s38_art.is_none() || x < S38_PANEL_X {
            return false;
        }
        let rot = &self.s38_art.as_ref().expect("drawn").rotaries;
        s38_window::target(rot, x - S38_PANEL_X, y - S38_PANEL_Y)
            .is_some_and(|t| t != s38_window::Target::Maintenance)
    }

    fn released(&mut self) {
        self.pic.wall = sys::now();
        let Some(t) = self.s38.held.take() else { return };
        // with no run to ask (none attached, or it has ended) only the window's own controls turn
        let own = matches!(t, s38_window::Target::Intensity | s38_window::Target::Volume | s38_window::Target::PowerKeyLock);
        if !self.pic.readout.can_change() && !own {
            return;
        }
        let back = self.s38.back;
        let line = self.pic.s38().cloned();
        if let Some(req) = s38_window::click(&mut self.s38, line.as_ref(), t, back, self.pic.wall) {
            self.s38_request(req);
        }
        if let Some(said) = self.s38.said.take() {
            self.pic.say(&said);
        }
    }

    fn tick(&mut self, ui: &mut Ui) {
        if self.quit {
            ui.close();
            return;
        }
        self.regrow(|dh| ui.grow(dh));
        let wall = sys::now();
        self.pic.wall = wall;
        // reach for the System/38's console while its panel is shown, and take whatever it has sent
        let s38_shown = self.s38_shown();
        if s38_shown {
            self.connect_console(wall);
        }
        self.drain_console();
        let mut changed = false;
        let p = &mut self.pic;
        if self.wire.is_none() && !self.ended && p.wall >= self.next_try {
            self.next_try = p.wall + ansi::RETRY;
            match ansi::attach(&self.dir) {
                Ok((rx, client)) => {
                    self.wire = Some(rx);
                    self.control = Some(client);
                    p.waiting = None;
                }
                Err(why) => p.waiting = Some(ansi::no_run(&why)),
            }
            changed = true;
        }
        if let Some(rx) = &self.wire {
            loop {
                match rx.try_recv() {
                    Ok(Wire::Line(line)) => {
                        let wall = p.wall;
                        p.take_line(&line, wall);
                        changed = true;
                    }
                    Ok(Wire::Answer(r)) => {
                        p.say(&ansi::answered(&r));
                        if !r.ok {
                            // a switch the machine would not turn shows where it stands
                            self.s38.refused(p.wall);
                        }
                        changed = true;
                    }
                    Ok(Wire::End) | Err(mpsc::TryRecvError::Disconnected) => {
                        p.readout.ended();
                        self.ended = true;
                        changed = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if self.ended {
                self.wire = None;
                self.control = None;
            }
        }
        let now = p.now();
        changed |= p.readout.meters.animate(now) || p.readout.meters.live;
        if let Some(line) = p.s38().cloned() {
            self.s38.seen(&line);
        }
        // an ask the wire has not taken in time is dropped (and a test started on it ends)
        self.s38.expire(p.wall);
        // the alarm feature's Attention light follows the console's indicator, and the console's
        // alarm sounds as the Alarm Volume switch is set, while the system has power
        let powered = p.waiting.is_none() && !p.readout.eof && p.s38().is_some_and(|l| l.power);
        let (attention, came_on, on) = match &mut self.console {
            Some(c) => (c.session.con.attention(), c.session.con.take_sound(), c.session.con.alarm()),
            None => (false, false, false),
        };
        self.s38.attention = attention;
        if self.s38.alarm_sounds(came_on && powered, on && powered, p.wall) {
            self.s38.bell = true;
        }
        if std::mem::take(&mut self.s38.bell) {
            ui.beep();
        }
        let (w, h) = if s38_shown { (S38_WIDTH, S38_HEIGHT) } else { (WIDTH, p.height()) };
        let machine_name = || self.dir.file_name().map_or_else(|| self.dir.display().to_string(), |n| n.to_string_lossy().to_string());
        let title = if s38_shown {
            // the System/38's window is its console, not a plain 5250 session; name it as such
            format!("System/38 Console — {}", machine_name())
        } else {
            p.readout.title().unwrap_or_else(machine_name)
        };
        // a System/38's tape unit is in its menu bar, not in the strip under the picture
        let tape = p.readout.machine.get("tape").is_some() && !s38_shown;
        let live = p.readout.can_change();
        let bright = !p.note.is_empty() && p.wall - p.note_wall < NOTE_BRIGHT;
        let power = p.readout.machine.power_lamp(p.wall);
        if h != self.shown.height || Some(s38_shown) != self.shown.s38 {
            let (nw, nh) = (window_pixels(w), window_pixels(h));
            if self.is_s38 {
                // the console's window scales to any size: let it shrink to a third of its natural size
                ui.set_min(nw / 3, nh / 3);
            } else {
                // any other window is the size of its picture, and follows it (a System/38 the
                // chassis did not name among them: its window was not opened to scale)
                ui.set_min(nw, nh);
            }
        }
        if Some(s38_shown) != self.shown.s38 {
            // a System/38's panel has no keylock, IPL type or functions, and no optical drive
            for id in [OPTICAL, LOAD_DISC, EJECT, PANEL, KEYLOCK, IPL_TYPE, IPL, POWER, FUNCTION, FN_DOWN, FN_UP, FN_ENTER] {
                ui.set_visible(id, !s38_shown);
            }
        }
        if title != self.shown.title {
            ui.set_title(&title);
        }
        if Some(tape) != self.shown.tape {
            for id in [TAPE, LOAD_TAPE, SCRATCH, UNLOAD] {
                ui.set_visible(id, tape);
            }
        }
        if Some(live) != self.shown.live {
            for id in [LOAD_DISC, EJECT, LOAD_TAPE, SCRATCH, UNLOAD, KEYLOCK, IPL_TYPE, IPL, POWER, FN_DOWN, FN_UP, FN_ENTER] {
                ui.set_sensitive(id, live);
            }
        }
        if s38_shown {
            // the System/38's picture moves with the wire, the console, the clicks and the clock
            // (the cursor's blink, Load's backlight, a switch asked for): it is drawn again when
            // what it is drawn from has changed, not at every tick
            let drawn = Some(self.s38_drawn());
            if drawn != self.s38_drawn || Some(s38_shown) != self.shown.s38 {
                ui.redraw();
                self.s38_drawn = drawn;
            }
        } else if changed || bright != self.shown.bright || h != self.shown.height || power != self.shown.power || Some(s38_shown) != self.shown.s38 {
            ui.redraw();
        }
        self.shown = Shown { height: h, title, tape: Some(tape), live: Some(live), bright, power, s38: Some(s38_shown) };
        ui.set_menus(if s38_shown { self.s38_menus() } else { Vec::new() });
    }

    fn clicked(&mut self, id: usize) -> Option<Dialog> {
        self.pic.wall = sys::now();
        if id == QUIT {
            // the window goes; the machine it shows runs on
            self.quit = true;
            return None;
        }
        if id == STATUS_LINE {
            // the window's own, with a run to ask or not: a run that ended says so on it.  The bar
            // goes under the picture and the window grows by it, so the console keeps its size.
            self.status_line = !self.status_line;
            if self.status_line {
                self.bar_px = (S38_STATUS_H * self.view.scale).round() as i32;
            }
            return None;
        }
        if !self.pic.readout.can_change() {
            return None;
        }
        if id >= DISKETTE {
            let (place, _) = diskette_places().into_iter().nth((id - DISKETTE) / 3)?;
            let folder = self.s38.diskette_dir.clone().filter(|d| d.is_dir());
            return match (id - DISKETTE) % 3 {
                DISKETTE_LOAD => Some(Dialog::Open {
                    title: format!("Load a diskette into {place}"),
                    filter: ("Diskette images (ImageDisk .imd)".to_string(), vec!["*.imd".to_string(), "*.IMD".to_string()]),
                    folder,
                }),
                DISKETTE_LOAD_FOLDER => Some(Dialog::Folder { title: format!("Load magazine {place} from a folder of .imd files"), folder }),
                _ => {
                    let note = ansi::diskette_request(self.control.as_ref(), &place);
                    self.pic.say(&note);
                    None
                }
            };
        }
        match id {
            FORCE_OFF => {
                // nothing is shut down first: the item is a menu's deep, under its own warning
                self.s38_request(s38_window::Request::PowerOff);
                None
            }
            MAINTENANCE => {
                let on = self.pic.s38().is_some_and(|l| l.maintenance);
                self.s38_request(s38_window::Request::Switches { left: None, right: None, maintenance: Some(!on) });
                None
            }
            LOAD_DISC => Some(Dialog::Open {
                title: "Load a disc into the optical drive".to_string(),
                filter: ("Disc images".to_string(), ["*.iso", "*.ISO", "*.udf", "*.UDF"].map(String::from).to_vec()),
                folder: folder(self.medium(Unit::Optical).as_deref()),
            }),
            LOAD_TAPE => Some(Dialog::Open {
                title: "Load a cartridge into the tape unit".to_string(),
                filter: crate::media::tape_filter(),
                folder: folder(self.medium(Unit::Tape).as_deref()),
            }),
            SCRATCH => Some(Dialog::Save { title: "New scratch tape".to_string(), name: "scratch.tap".to_string(), folder: folder(self.medium(Unit::Tape).as_deref()) }),
            EJECT => {
                self.request(Unit::Optical, None);
                None
            }
            UNLOAD => {
                self.request(Unit::Tape, None);
                None
            }
            KEYLOCK | IPL_TYPE => {
                // each click moves the selection one on from what the panel's fact shows
                let which = if id == KEYLOCK { ansi::Selection::Keylock } else { ansi::Selection::IplType };
                let note = ansi::panel_step(self.control.as_ref(), &self.pic.readout.machine, which);
                self.pic.say(&note);
                None
            }
            IPL => {
                // function 03 shuts nothing down: the first click arms it, a second within
                // IPL_CONFIRM_SECONDS starts the IPL
                if self.pic.wall - self.ipl_armed <= IPL_CONFIRM_SECONDS {
                    self.ipl_armed = 0.0;
                    let note = ansi::ipl_request(self.control.as_ref());
                    self.pic.say(&note);
                } else {
                    self.ipl_armed = self.pic.wall;
                    self.pic.say(&format!(
                        "function 03, start an IPL: the system is NOT shut down first -- click IPL again within {IPL_CONFIRM_SECONDS:.0} s to start it"
                    ));
                }
                None
            }
            FN_DOWN | FN_UP => {
                // the selector runs 01..99 and round: what the glass shows is what ENTER sends
                let shown = self.pic.function.unwrap_or(Selected::FIRST);
                let f = if id == FN_UP { shown.up() } else { shown.down() };
                self.pic.function = Some(f);
                self.pic.say(&format!("function {:02} selected: ENTER presses it", f.number()));
                None
            }
            FN_ENTER => {
                let note = match PanelFunction::try_from(self.pic.function.unwrap_or(Selected::FIRST).number()) {
                    Ok(f) => ansi::function_request(self.control.as_ref(), f),
                    Err(why) => why.to_string(),
                };
                self.pic.say(&note);
                None
            }
            POWER => {
                // in standby the button powers the processor on; with the power on it removes
                // it, which shuts nothing down: the first click arms it, a second within
                // IPL_CONFIRM_SECONDS does it
                let standby = matches!(self.pic.readout.machine.get("state"), Some(crate::viewer::Fact::State { state, .. }) if state == "standby");
                if standby {
                    self.power_armed = 0.0;
                    let note = ansi::power_request(self.control.as_ref(), true);
                    self.pic.say(&note);
                } else if let Some(why) = self.pic.readout.machine.power_off_refused() {
                    // said at the click, not only in the run's log
                    self.power_armed = 0.0;
                    self.pic.say(&format!("power off is not enabled: {why}"));
                } else if self.pic.wall - self.power_armed <= IPL_CONFIRM_SECONDS {
                    self.power_armed = 0.0;
                    let note = ansi::power_request(self.control.as_ref(), false);
                    self.pic.say(&note);
                } else {
                    self.power_armed = self.pic.wall;
                    self.pic.say(&format!(
                        "power off: the system is NOT shut down first -- click POWER again within {IPL_CONFIRM_SECONDS:.0} s to remove the processor's power"
                    ));
                }
                None
            }
            _ => None,
        }
    }

    fn chosen(&mut self, id: usize, path: Option<PathBuf>) {
        self.pic.wall = sys::now();
        let Some(path) = path else { return }; // cancelled
        if id >= DISKETTE {
            let Some((place, _)) = diskette_places().into_iter().nth((id - DISKETTE) / 3) else { return };
            // the next dialog opens where this one chose: beside a file, or the magazine's folder's parent
            self.s38.diskette_dir = path.parent().map(Path::to_path_buf);
            let note = ansi::diskette_request(self.control.as_ref(), &format!("{place} {}", path.display()));
            self.pic.say(&note);
            return;
        }
        let mut path = path.display().to_string();
        match id {
            LOAD_DISC => self.request(Unit::Optical, Some(&path)),
            LOAD_TAPE => self.request(Unit::Tape, Some(&path)),
            SCRATCH => {
                if !path.to_lowercase().ends_with(".tap") {
                    path.push_str(".tap");
                }
                // a fresh, empty, writable cartridge
                if let Err(e) = std::fs::File::create(&path) {
                    self.pic.say(&format!("scratch tape: {}", crate::link::strerror(&e)));
                    return;
                }
                self.request(Unit::Tape, Some(&path));
            }
            _ => {}
        }
    }

    fn key(&mut self, keyval: u32, state: u32) -> bool {
        // a System/38's console keeps Escape: a slip beside Sys Req (Shift+Escape) must not close
        // the window, which Quit and the window's own close do
        let escape = keyval == gdk::ESCAPE && self.s38_shown();
        // only a System/38's console takes keys, and only once the system has power
        let power = self.s38_power();
        let Some(c) = &mut self.console else { return escape };
        let shift = c.shift();
        c.modifiers(keyval, state);
        if c.shift() != shift {
            self.console_changes += 1; // the Upper Shift indicator
        }
        if !power {
            return escape;
        }
        self.console_changes += 1;
        // Hex: Right Alt holds it down; two hex digits make a character at the cursor
        if is_hex_key(keyval) {
            c.hex = true;
            c.hex_digit = None;
            return true;
        }
        if c.hex {
            if let Some(d) = hex_digit(keyval) {
                match c.hex_digit {
                    None if d < 4 => c.session.keyboard_error(), // a bad first digit (SC21-7735-3 ch.2)
                    None => c.hex_digit = Some(d),
                    Some(hi) => {
                        c.hex_digit = None;
                        let _ = c.session.press(&Key::Hex(hi * 16 + d));
                    }
                }
                return true;
            }
            if printable(keyval) == Some(' ') {
                let _ = c.session.press(&Key::Right); // Space moves on without blanking what Hex keyed
                return true;
            }
        }
        // Sys Req is not a key of the console's core: it is its own record on the wire
        if keyval == gdk::ESCAPE && state & gdk::SHIFT != 0 {
            let _ = c.session.sys_req();
            return true;
        }
        match console_key(keyval, state, c.hex) {
            // a character as typed is the input method's to make (a dead key's composition, a
            // character a layout makes with Option or AltGr), and comes back as text
            Some(Key::Char(_)) if typed(keyval, state) && !c.hex => false,
            Some(k) => {
                let _ = c.session.press(&k);
                true
            }
            None => escape, // not a console key: the window has it, Escape apart
        }
    }

    fn takes_text(&self) -> bool {
        self.console.is_some()
    }

    fn text(&mut self, text: &str) -> bool {
        let power = self.s38_power();
        let Some(c) = &mut self.console else { return false };
        if !power || text.is_empty() {
            return false;
        }
        self.console_changes += 1;
        for ch in text.chars() {
            let key = match ch {
                ' ' if c.hex => Key::Right, // Space moves on without blanking what Hex keyed
                '^' => Key::Char('¬'),      // Shift+6, the 5250's "not"
                ch => Key::Char(ch),
            };
            let _ = c.session.press(&key);
        }
        true
    }

    fn key_unfiltered(&mut self, keyval: u32, state: u32) -> bool {
        // no input method made text of a character key: it is typed as it is
        match printable(keyval) {
            Some(ch) if typed(keyval, state) => self.text(&ch.to_string()),
            _ => false,
        }
    }

    fn key_up(&mut self, keyval: u32) {
        let Some(c) = &mut self.console else { return };
        let shift = c.shift();
        match keyval {
            gdk::SHIFT_L | gdk::SHIFT_R => c.shift_held = false,
            k if is_hex_key(k) => {
                c.hex = false;
                c.hex_digit = None;
            }
            _ => {}
        }
        if c.shift() != shift {
            self.console_changes += 1;
        }
    }
}

/// What the operator is told when the window cannot open, and the exit status.  `variables`
/// are the host's that name a display, listed when there are any.
fn refusal(machine: &str, why: &Unavailable, variables: &[&str]) -> (String, i32) {
    match why {
        Unavailable::Display => {
            let named = if variables.is_empty() { String::new() } else { format!(" ({})", variables.join(" / ")) };
            (format!("panel: the window needs a display and none is reachable{named}; `solstice panel {machine}` draws the panel in the terminal"), 1)
        }
        Unavailable::Library(what) => (
            format!(
                "panel: the window needs GTK 4 (4.10 or later) and cairo, and this host lacks them: {what}; `solstice panel {machine}` draws the panel in the terminal"
            ),
            3,
        ),
        Unavailable::Unsupported(why) => (format!("panel: {why}; `solstice panel {machine}` draws it, and `--once` prints one frame"), 3),
    }
}

/// Tell the operator why the window cannot open: the exit status.
fn refused(machine: &str, why: &Unavailable) -> i32 {
    let (text, status) = refusal(machine, why, solstice_host::display::variables());
    eprintln!("{text}");
    status
}

/// Whether the machine in `dir` is a System/38, whose console window is the screen beside the
/// operator panel.  A directory without a readable chassis is taken to be some other machine.
fn is_s38(dir: &Path) -> bool {
    let path = dir.join(crate::assets::CHASSIS_FILE);
    crate::config::load(&path.to_string_lossy())
        .map(|c| matches!(c.machine.image, solstice_environment::cisc::ImageKind::S38 | solstice_environment::cisc::ImageKind::S38Toy))
        .unwrap_or(false)
}

/// `solstice panel DIR --window`: the panel in a window until it is closed.  Returns
/// the exit status: 0, 1 no display, 2 no machine directory, 3 no GTK 4 or no window on this
/// host.
pub fn cmd_window(machine: &str) -> i32 {
    let dir = PathBuf::from(machine);
    if !dir.is_dir() {
        eprintln!("panel: no machine directory {machine}");
        return 2;
    }
    let name = dir.file_name().map_or_else(|| machine.to_string(), |n| n.to_string_lossy().to_string());
    // a System/38's console opens at its combined screen-and-panel size and scales down to a third;
    // any other machine's panel opens at its natural size and grows with its facts
    let s38 = is_s38(&dir);
    let title = if s38 { format!("System/38 Console — {name}") } else { name };
    let (w, h) = if s38 { (S38_WIDTH, S38_HEIGHT) } else { (WIDTH, HEIGHT) };
    let (min_w, min_h) = if s38 { (w / 3, h / 3) } else { (w, h) };
    let face = Window::new(dir, s38);
    // the desktop names a window and gives it its icon by its application id's desktop entry: the
    // console's own id, its entry and icon kept in the user's data directory -- on a desktop that
    // has such entries, the ones a variable names the display of (X11's and Wayland's)
    if s38 && !solstice_host::display::variables().is_empty() {
        s38_icon::install();
    }
    let spec = Spec {
        app_id: if s38 { s38_icon::APP_ID } else { "org.solstice.panel" },
        title,
        width: window_pixels(w),
        height: window_pixels(h),
        min_width: window_pixels(min_w),
        min_height: window_pixels(min_h),
        css: CSS,
        controls: controls(),
        tick_ms: TICK_MS,
        icon: if s38 { s38_icon::png(8).ok() } else { None },
    };
    match gtk::run(spec, Box::new(face)) {
        Ok(status) => status,
        Err(why) => refused(machine, &why),
    }
}

/// `solstice panel DIR --png FILE`: one frame as the window draws it, after
/// [`ansi::SETTLE`] seconds of the wire, written as a PNG; no display.  Returns the exit status
/// (0, 2 nothing to attach to, 3 no cairo, 1 the file not written).
pub fn cmd_png(machine: &str, out: &Path) -> i32 {
    if let Err(why) = gtk::cairo_available() {
        return refused(machine, &why);
    }
    let Some(rx) = ansi::attach_once(Path::new(machine)) else { return 2 };
    let mut p = Picture::default();
    ansi::settle(&rx, &mut |line, wall| match line {
        Some(line) => p.take_line(line, wall),
        None => p.readout.ended(),
    });
    p.wall = sys::now();
    let now = p.now();
    p.readout.meters.animate(now);
    let img = match p.image() {
        Ok(img) => img,
        Err(why) => return refused(machine, &why),
    };
    if let Err(e) = img.write_png(out) {
        eprintln!("panel: {e}");
        return 1;
    }
    let m = &p.readout.meters;
    let bars: Vec<String> = m.bars().iter().map(|b| format!("{} {}/10", b.key, m.lit(&b.key))).collect();
    println!("wrote {} ({}x{}): {}   {}", out.display(), img.width(), img.height(), p.readout.text, bars.join("  "));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{IplType, Keylock};
    use crate::control::Command;
    use crate::media::{MediaRequest, PanelRequest, Unit};

    const WIRE: &str = include_str!("../testdata/panel-wire.txt");

    #[test]
    fn the_picture_scales_to_fit_the_window_and_is_letterboxed() {
        // the picture opens at its natural size: the fit is the identity
        let nat = Fit::new(S38_WIDTH as i32, S38_HEIGHT as i32, S38_WIDTH as f64, S38_HEIGHT as f64);
        assert!((nat.scale - 1.0).abs() < 1e-9);
        assert_eq!((nat.off_x, nat.off_y), (0.0, 0.0));
        // a window a third the size: the picture shrinks uniformly to a third
        let small = Fit::new(S38_WIDTH as i32 / 3, S38_HEIGHT as i32 / 3, S38_WIDTH as f64, S38_HEIGHT as f64);
        assert!((small.scale - 1.0 / 3.0).abs() < 0.01, "{}", small.scale);
        assert!(small.off_x.abs() < 1.0 && small.off_y.abs() < 1.0, "a matching shape needs no bars");
        // a window of a different shape: the picture keeps its proportions and sits centred, with
        // equal bars on the two sides that have room
        let wide = Fit::new(S38_WIDTH as i32 * 2, S38_HEIGHT as i32, S38_WIDTH as f64, S38_HEIGHT as f64);
        assert!((wide.scale - 1.0).abs() < 1e-9, "height binds: {}", wide.scale);
        assert!((wide.off_x - S38_WIDTH as f64 / 2.0).abs() < 1.0, "a bar each side: {}", wide.off_x);
        assert!(wide.off_y.abs() < 1.0);
        // the inverse maps a point in the window back to the picture
        let (x, y) = small.unmap(small.off_x + small.scale * 100.0, small.off_y + small.scale * 50.0);
        assert!((x - 100.0).abs() < 1e-6 && (y - 50.0).abs() < 1e-6);
    }

    #[test]
    fn each_refusal_is_told_with_its_exit_status() {
        let named = ["ONE", "TWO"];
        // no display named, or one GTK cannot open: the same words
        assert_eq!(
            refusal("m", &Unavailable::Display, &named),
            (
                "panel: the window needs a display and none is reachable (ONE / TWO); `solstice panel m` draws the panel in the terminal"
                    .to_string(),
                1
            )
        );
        assert_eq!(
            refusal("m", &Unavailable::Display, &[]),
            ("panel: the window needs a display and none is reachable; `solstice panel m` draws the panel in the terminal".to_string(), 1)
        );
        assert_eq!(
            refusal("m", &Unavailable::Library("no such library".to_string()), &named),
            (
                "panel: the window needs GTK 4 (4.10 or later) and cairo, and this host lacks them: no such library; `solstice panel m` draws the panel in the terminal"
                    .to_string(),
                3
            )
        );
        assert_eq!(
            refusal("m", &Unavailable::Unsupported("no window here".to_string()), &[]),
            ("panel: no window here; `solstice panel m` draws it, and `--once` prints one frame".to_string(), 3)
        );
    }

    /// The run's wire, a hundredth of a second a line, then a twentieth of a second on.
    fn picture() -> Picture {
        let mut p = Picture::default();
        for (i, line) in WIRE.lines().enumerate() {
            p.take_line(line, 1000.0 + i as f64 * 0.01);
        }
        p.wall += 0.05;
        let now = p.now();
        p.readout.meters.animate(now);
        p
    }

    /// The picture, or `None` (and a note) on a host without cairo.
    fn frame(p: &Picture) -> Option<Image> {
        match p.image() {
            Ok(img) => Some(img),
            Err(e) => {
                eprintln!("skipped: {e}");
                None
            }
        }
    }

    fn at(img: &Image, px: &[u32], x: usize, y: usize) -> (u8, u8, u8) {
        let v = px[y * img.width() + x];
        (((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8)
    }

    /// Whether a pixel is the colour, to a step of the 8-bit channel.
    fn is(got: (u8, u8, u8), want: Rgb) -> bool {
        let ch = |v: f64| (v * 255.0).round() as i32;
        [(got.0, want.0), (got.1, want.1), (got.2, want.2)].iter().all(|(g, w)| (i32::from(*g) - ch(*w)).abs() <= 1)
    }

    fn digest(px: &[u32]) -> u64 {
        px.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, v| (h ^ u64::from(*v)).wrapping_mul(0x100_0000_01b3))
    }

    const DIM_CORE: Rgb = (CORE.0 * 0.55, CORE.1 * 0.55, CORE.2 * 0.55);

    /// Where dot (`col`, `row`) of the reference code's character `i` is drawn.
    fn dot_at(i: usize, col: usize, row: usize) -> (usize, usize) {
        ((SRC_X + i as f64 * SRC_PITCH + col as f64 * 7.5) as usize, (64.0 + row as f64 * 62.0 / 6.0) as usize)
    }

    #[test]
    fn the_frame_of_the_run_wire() {
        let p = picture();
        // 6 bars, 9 cells in 3 rows, 6 chassis rows: the window's frame for it
        assert_eq!((p.meters_bottom(), p.chassis_height(), p.height()), (572, 126, 718));
        let Some(img) = frame(&p) else { return };
        assert_eq!((img.width(), img.height()), (620, 718));
        let px = img.pixels();
        assert!(px.iter().all(|v| v >> 24 == 0xff), "opaque everywhere");
        assert!(is(at(&img, &px, 2, 2), BEZEL) && is(at(&img, &px, 617, 715), BEZEL));
        assert!(is(at(&img, &px, 300, 30), GLASS), "{:?}", at(&img, &px, 300, 30));
        // "11   C6004100": the code's first character is a C, its last a 0
        let dot = |i: usize, col: usize, row: usize| {
            let (x, y) = dot_at(i, col, row);
            at(&img, &px, x, y)
        };
        // the wire names no panel: the IPL type's and the keylock's dots are all there, unlit
        assert!([458.0, 544.0].iter().all(|x| (0..7).all(|row| (0..5).all(|col| {
            is(at(&img, &px, (x + col as f64 * 7.5) as usize, (64.0 + row as f64 * 62.0 / 6.0) as usize), GHOST)
        }))), "the selections' cells are all ghost");
        // (an unlit dot is read away from the lit ones: their bloom reaches their neighbours)
        assert!(is(dot(0, 1, 0), CORE) && is(dot(0, 0, 1), CORE) && is(dot(0, 3, 3), GHOST) && is(dot(0, 4, 3), GHOST), "the C");
        assert!(is(dot(7, 2, 6), CORE) && is(dot(7, 2, 1), GHOST), "the last 0's foot");
        // the processor's bar: its lit lamps bright, the peak dimmer, the rest ghost
        let m = &p.readout.meters;
        let (lit, peak) = (m.lit("cpu"), m.peak_led("cpu"));
        assert!(lit >= 1, "the processor is busy");
        for j in 0..10 {
            let c = at(&img, &px, 131 + 32 * j, 283);
            let want = if j < lit { CORE } else if j + 1 == peak && peak > lit { DIM_CORE } else { GHOST };
            assert!(is(c, want), "processor lamp {j}: {c:?}, lit {lit} peak {peak}");
        }
        // the DASD row wears the disk pack: its spindle at x 41
        let bars: Vec<&str> = m.bars().iter().map(|b| b.key.as_str()).collect();
        let dasd = bars.iter().position(|k| *k == "dasdb").unwrap();
        let spindle = at(&img, &px, 41, 276 + 36 * dasd + 7);
        assert!(!is(spindle, GLASS), "the icon is drawn: {spindle:?}");
        // the chassis lamps: MACHINE CONSOLE DASD OPTICAL TAPE
        let lamps: Vec<bool> = (0..5).map(|i| is(at(&img, &px, 34, 616 + 18 * i), CORE)).collect();
        assert_eq!(lamps, [true, false, true, true, false]);
        assert!((0..5).all(|i| is(at(&img, &px, 34, 616 + 18 * i), CORE) || is(at(&img, &px, 34, 616 + 18 * i), GHOST)));
        // text is drawn: the AS/400 label, and nothing where there is none
        assert!((30..80).any(|x| (26..37).any(|y| !is(at(&img, &px, x, y), GLASS))), "the name");
        // the same state draws the same picture
        assert_eq!(digest(&px), digest(&frame(&p).unwrap().pixels()));
    }

    #[test]
    fn the_first_frame_is_the_empty_glass() {
        let p = Picture::default();
        assert_eq!(p.height(), HEIGHT);
        assert_eq!(p.chassis_height(), 0);
        let Some(img) = frame(&p) else { return };
        let px = img.pixels();
        // every cell's g lit (dashes) on the digits, the blanks ghost
        let dot = |i: usize, col: usize, row: usize| {
            let (x, y) = dot_at(i, col, row);
            at(&img, &px, x, y)
        };
        assert!((0..8).all(|i| (0..5).all(|col| is(dot(i, col, 3), CORE) && is(dot(i, col, 0), GHOST))), "--------");
        assert!(is(at(&img, &px, 300, 300), GLASS), "no meters");
        // a run attached late: the status says there is none, and the note says why
        let mut q = Picture { waiting: Some("no run yet, trying every second: no session of it names a panel port".to_string()), ..Picture::default() };
        assert_eq!(q.chassis_height(), 30 + 18 + 6);
        q.waiting = None;
        assert_eq!(q.height(), HEIGHT);
    }

    #[test]
    fn the_frame_grows_with_declarations_and_facts() {
        let mut p = picture();
        let h0 = p.height();
        p.take_line("MACHINE| lan sol0 mac 02:00:35:27:23:01 link up", 1001.0);
        assert_eq!(p.height(), h0 + 18, "a LAN row");
        p.take_line("MACHINE| sp serial 10-0DEM0 model 150", 1001.0);
        p.take_line("MACHINE| dasd /d/dasd1.img free unit 6607-050 n 1", 1001.0);
        assert_eq!(p.height(), h0 + 3 * 18);
        let rows: Vec<String> = p.chassis_rows().into_iter().map(|r| r.label).collect();
        assert_eq!(rows, ["DIR", "CONSOLE", "DASD", "DASD", "OPTICAL", "TAPE", "LAN", "SP"]);
        p.take_line("ACT| M lanin counter frames 4000 lan - LAN IN", 1001.0);
        assert_eq!(p.height(), h0 + 3 * 18 + 36, "a bar");
        for i in 0..30 {
            p.take_line(&format!("ACT| M x{i} counter things - console - X{i}"), 1001.0);
        }
        assert_eq!(p.readout.meters.cells().len(), 39);
        let rows = (MAX_CELLS + CELL_COLS - 1) / CELL_COLS;
        assert_eq!(p.meters_bottom(), (SRC_H - 4.0 + 44.0 + 7.0 * 36.0 + 20.0 + rows as f64 * 20.0) as usize, "24 cells at most");
        p.say("asked: eject");
        assert_eq!(p.chassis_height(), 30 + 8 * 18 + 18 + 6, "the note's line");
        let Some(img) = frame(&p) else { return };
        assert_eq!(img.height(), p.height());
    }

    #[test]
    fn the_end_keeps_the_code_and_the_meters_fall() {
        let mut p = picture();
        let Some(live) = frame(&p) else { return };
        p.readout.ended();
        for dt in [0.2, 0.5, 1.0, 3.0] {
            p.wall += dt;
            let now = p.now();
            p.readout.meters.animate(now);
        }
        assert_eq!((p.readout.meters.lit("cpu"), p.readout.meters.peak_led("cpu")), (0, 0));
        let img = frame(&p).unwrap();
        let px = img.pixels();
        assert!((0..10).all(|j| is(at(&img, &px, 131 + 32 * j, 283), GHOST)), "every processor lamp out");
        let dot = |i: usize, col: usize, row: usize| {
            let (x, y) = dot_at(i, col, row);
            at(&img, &px, x, y)
        };
        assert!(is(dot(0, 1, 0), CORE), "the last code stays up");
        assert_ne!(digest(&px), digest(&live.pixels()));
    }

    #[test]
    fn a_printer_wears_its_icon_and_has_a_machine_row() {
        let mut p = picture();
        for line in [
            "ACT| M prtb counter bytes 45056 printer - PRINTER",
            "ACT| M prto counter writes - printer prtb PRINTER OPS",
            "MACHINE| printer 3.0 3812-1 bound jobs 3 pages 14 output /srv/solstice/machines/building2/ansi-1/printers/3.0",
        ] {
            p.take_line(line, p.wall);
        }
        let bars: Vec<String> = p.readout.meters.bars().iter().map(|b| b.key.clone()).collect();
        let row = bars.iter().position(|k| k == "prtb").unwrap();
        assert_eq!(bars[row - 1], "tapeb", "after the units: {bars:?}");
        assert_eq!(icon_of("prtb"), Some(Icon::Printer));
        let y = 276 + 36 * row;
        let Some(quiet) = frame(&p) else { return };
        let qpx = quiet.pixels();
        let (t, wall) = (p.readout.meters.t, p.wall);
        for (dt, sample) in [(0.6, "prtb:0 prto:0"), (1.2, "prtb:0 prto:0"), (1.3, "prtb:4096 prto:2")] {
            p.take_line(&format!("ACT| S {:.3} cpu:29200000 {sample}", t + dt), wall + dt);
        }
        assert!(p.readout.meters.lamp("prtb", p.now()) && p.readout.meters.lit("prtb") >= 1);
        let busy = frame(&p).unwrap();
        let bpx = busy.pixels();
        assert!(is(at(&busy, &bpx, 104, y + 7), CORE) && is(at(&quiet, &qpx, 104, y + 7), GHOST), "the operation lamp");
        // the printer's body: its top edge at y - 3 from the icon's centre, x 41 +- 10
        let body = |img: &Image, px: &[u32]| at(img, px, 41 + 8, y + 7 - 3);
        assert!(!is(body(&quiet, &qpx), GLASS), "the icon is drawn: {:?}", body(&quiet, &qpx));
        assert!(body(&busy, &bpx).1 > body(&quiet, &qpx).1, "brighter printing: {:?} vs {:?}", body(&busy, &bpx), body(&quiet, &qpx));
        // no cells for it: its jobs and pages are beside its bar, between the lamps and the rate,
        // where the quiet frame has nothing; the MACHINE row has its address and folder
        assert!(p.readout.meters.cells().iter().all(|c| c.group != "printer"));
        let counts = |img: &Image, px: &[u32]| (446..500).any(|x| (y + 2..y + 24).any(|y| !is(at(img, px, x, y), GLASS)));
        assert!(counts(&busy, &bpx), "the counts are drawn");
        let mut none = picture();
        none.take_line("ACT| M prtb counter bytes 45056 printer - PRINTER", none.wall);
        let row = none.readout.meters.bars().iter().position(|b| b.key == "prtb").unwrap();
        let img = frame(&none).unwrap();
        let ypx = img.pixels();
        assert!(!(446..500).any(|x| (276 + 36 * row + 2..276 + 36 * row + 24).any(|yy| !is(at(&img, &ypx, x, yy), GLASS))), "no printer fact, no counts");
        let printer = p.chassis_rows().into_iter().find(|r| r.label == "PRINTER").unwrap();
        assert!(printer.lit && printer.text.starts_with("3.0   3812-1   ") && printer.text.ends_with("/printers/3.0"), "{printer:?}");
    }

    #[test]
    fn each_disk_unit_has_an_activity_lamp_on_its_row() {
        let mut p = picture();
        for n in 0..3 {
            p.take_line(&format!("ACT| M dasd{n} counter ops - dasd-unit - DASD {}", n + 1), p.wall);
        }
        for n in 1..3 {
            p.take_line(&format!("MACHINE| dasd /srv/solstice/machines/building2/ansi-1/storage/dasd{n}.img locked unit 6607-050 n {n}"), p.wall);
        }
        let rows = p.chassis_rows();
        let dasd = rows.iter().position(|r| r.label == "DASD").unwrap();
        assert_eq!((rows[dasd].text.as_str(), rows[dasd].units.as_slice()), ("6607-050 x3   LOCKED", &[0, 1, 2][..]));
        let Some(quiet) = frame(&p) else { return };
        // unit 2 (the third) reads and writes; units 1 and 2 do not
        // (the first sample that carries them moves them all; the next is a quiet one)
        let (t, wall) = (p.readout.meters.t, p.wall);
        p.take_line(&format!("ACT| S {:.3} cpu:29200000 dasd0:0 dasd1:0 dasd2:0", t + 0.05), wall + 0.05);
        p.take_line(&format!("ACT| S {:.3} cpu:29200000 dasd0:0 dasd1:0 dasd2:4", t + 0.4), wall + 0.4);
        assert_eq!((0..4).map(|n| p.readout.meters.unit_lamp(n, p.now())).collect::<Vec<_>>(), [Some(false), Some(false), Some(true), None]);
        let busy = frame(&p).unwrap();
        let (qpx, bpx) = (quiet.pixels(), busy.pixels());
        let y = (p.meters_bottom() as f64 + 6.0 + 30.0 + CHASSIS_PITCH - 6.0 + CHASSIS_PITCH * dasd as f64 - 4.0) as usize;
        let lamp_at = |img: &Image, px: &[u32], i: usize| at(img, px, 122 + 10 * i, y);
        assert!(is(lamp_at(&busy, &bpx, 2), CORE) && is(lamp_at(&quiet, &qpx, 2), GHOST), "unit 3's lamp: {:?}", lamp_at(&busy, &bpx, 2));
        assert!(is(lamp_at(&busy, &bpx, 0), GHOST) && is(lamp_at(&busy, &bpx, 1), GHOST), "the others dark");
    }

    #[test]
    fn an_icon_brightens_with_its_operations() {
        let mut p = picture();
        let Some(_) = frame(&p) else { return };
        let row = |p: &Picture, key: &str| p.readout.meters.bars().iter().position(|b| b.key == key).unwrap();
        let y = 276 + 36 * row(&p, "optb");
        let quiet = frame(&p).unwrap();
        let qpx = quiet.pixels();
        assert!(!p.readout.meters.lamp("optb", p.now()));
        // an optical read: the operation count moves and the disc and its lamp light
        let t = p.readout.meters.t + 0.1;
        p.take_line(&format!("ACT| S {t:.3} cpu:29200000 optb:200000 opto:11"), p.wall + 0.1);
        assert!(p.readout.meters.lamp("optb", p.now()));
        let busy = frame(&p).unwrap();
        let bpx = busy.pixels();
        assert!(is(at(&busy, &bpx, 104, y + 7), CORE) && is(at(&quiet, &qpx, 104, y + 7), GHOST), "the operation lamp");
        let rim = |img: &Image, px: &[u32]| at(img, px, 41 + 9, y + 7);
        assert!(rim(&busy, &bpx).1 > rim(&quiet, &qpx).1, "the disc's rim brighter: {:?} vs {:?}", rim(&busy, &bpx), rim(&quiet, &qpx));
    }

    #[test]
    fn the_png_is_one_frame_from_the_panels_port() {
        if gtk::cairo_available().is_err() {
            eprintln!("skipped: no cairo on this host");
            return;
        }
        let dir = std::env::temp_dir().join(format!("solstice-window-png-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let session = dir.join("sessions").join("s");
        std::fs::create_dir_all(&session).unwrap();
        crate::session::point_current(&dir, "s").unwrap();
        // the run holds the machine's lock while it serves the panel
        let lock = std::fs::File::create(dir.join(crate::session::LOCK)).unwrap();
        assert!(crate::sys::lock_exclusive(&lock));
        let file = session.join(crate::feed::PORT_FILE);
        let feed = crate::feed::PanelPort::open(Some((&crate::config::Listen::default(), &file)), &dir, &mut |_| {});
        for line in WIRE.lines().take(26) {
            feed.feed(line);
        }
        let f2 = feed.clone();
        let t = std::thread::spawn(move || {
            for i in 0..6 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                f2.feed(&format!("ACT| S {:.3} cpu:{} dasdo:{i}", 5.0 + i as f64 * 0.1, 28_000_000 + i * 400_000));
            }
        });
        let out = dir.join("panel.png");
        assert_eq!(cmd_png(dir.to_str().unwrap(), &out), 0);
        t.join().unwrap();
        feed.close();
        let png = std::fs::read(&out).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        // the IHDR: 620 wide, the frame's height
        assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 620);
        assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 718);
        assert_eq!(cmd_png(dir.to_str().unwrap(), &dir.join("x.png")), 2, "no machine any more");
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn the_buttons_ask_for_dialogs_and_make_requests() {
        let srv = crate::control::testing::Served::new("window-keys");
        let dir = srv.dir.clone();
        let (rx, client) = ansi::attach(&dir).unwrap();
        let mut w = Window { pic: picture(), control: Some(client), ..Window::new(dir.clone(), false) };
        match w.clicked(LOAD_DISC) {
            Some(Dialog::Open { filter, .. }) => assert_eq!(filter.1, ["*.iso", "*.ISO", "*.udf", "*.UDF"]),
            other => panic!("{other:?}"),
        }
        assert!(matches!(w.clicked(SCRATCH), Some(Dialog::Save { ref name, .. }) if name == "scratch.tap"));
        w.chosen(LOAD_DISC, None);
        assert_eq!(w.pic.note, "", "a cancelled dialog says nothing");
        w.chosen(LOAD_DISC, Some(PathBuf::from("/no/such/disc.iso")));
        assert_eq!(w.pic.note, "asked: load disc.iso");
        // the machine's refusal, when it comes, is the note
        let answer = loop {
            if let Wire::Answer(r) = rx.recv_timeout(std::time::Duration::from_secs(2)).expect("an answer") {
                break r;
            }
        };
        let named = solstice_media::medium::absolute("/no/such/disc.iso");
        assert!(ansi::answered(&answer).starts_with(&format!("refused: media load: {}", named.display())), "{answer:?}");
        assert!(srv.none());
        assert_eq!(w.clicked(EJECT), None);
        assert_eq!(w.pic.note, "asked: eject");
        assert_eq!(srv.command(), Command::Media(MediaRequest::Eject(Unit::Optical)));
        // the keylock and IPL-type buttons: nothing to move on from until the machine says
        // where its panel stands; then each click asks for the next selection
        assert_eq!(w.clicked(KEYLOCK), None);
        assert_eq!(w.pic.note, "the machine has not said where its panel stands yet");
        w.pic.take_line(&crate::panel_feed::line_panel("manual", "B"), 1001.0);
        assert_eq!(w.clicked(KEYLOCK), None);
        assert_eq!(w.pic.note, "asked: keylock normal");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::Keylock(Keylock::Normal)));
        assert_eq!(w.clicked(IPL_TYPE), None);
        assert_eq!(w.pic.note, "asked: IPL type C");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::IplType(IplType::C)));
        // the IPL button: one click arms it and asks nothing of the machine, the second starts it
        assert_eq!(w.clicked(IPL), None);
        assert!(w.pic.note.starts_with("function 03, start an IPL: the system is NOT shut down first"), "{}", w.pic.note);
        assert!(srv.none());
        assert_eq!(w.clicked(IPL), None);
        assert_eq!(w.pic.note, "asked: function 03 (start IPL)");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::StartIpl { ipl_type: None, keylock: None }));
        // the function selector: ▼ from 01 rounds to 99, ▲ counts up, ENTER presses what is shown
        w.pic.function = Some(Selected::FIRST);
        assert_eq!(w.clicked(FN_DOWN), None);
        assert_eq!((w.pic.function.map(Selected::number), w.pic.note.as_str()), (Some(99), "function 99 selected: ENTER presses it"));
        assert_eq!(w.clicked(FN_UP), None);
        assert_eq!(w.pic.function, Some(Selected::FIRST));
        for _ in 0..23 {
            w.clicked(FN_UP);
        }
        assert_eq!((w.pic.function.map(Selected::number), w.pic.note.as_str()), (Some(24), "function 24 selected: ENTER presses it"));
        assert!(srv.none(), "selecting asks nothing of the machine");
        assert_eq!(w.clicked(FN_ENTER), None);
        assert_eq!(w.pic.note, "asked: control panel function 24");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::CpFunction(PanelFunction::try_from(24).unwrap())));
        // the POWER button: with the power on, one click arms it and the second removes the
        // power; in standby one click powers the processor on
        assert_eq!(w.clicked(POWER), None);
        assert!(w.pic.note.starts_with("power off: the system is NOT shut down first"), "{}", w.pic.note);
        assert!(srv.none());
        assert_eq!(w.clicked(POWER), None);
        assert_eq!(w.pic.note, "asked: power off");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::PowerOff));
        w.pic.take_line(&crate::panel_feed::line_state("standby", 0, 12.0), 1002.0);
        assert_eq!(w.clicked(POWER), None);
        assert_eq!(w.pic.note, "asked: power on");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::PowerOn));
        w.chosen(SCRATCH, Some(dir.join("blank")));
        assert!(dir.join("blank.tap").is_file(), "a new cartridge");
        assert_eq!(w.pic.note, "asked: load blank.tap");
        let Command::Media(MediaRequest::LoadCartridge(c)) = srv.command() else { panic!("not a load") };
        assert_eq!(c.path(), dir.join("blank.tap").display().to_string());
        w.pic.readout.ended();
        assert_eq!(w.clicked(LOAD_TAPE), None, "nothing to change once the run has ended");
    }
    #[test]
    fn a_system_38_draws_its_panel_and_its_clicks_ask_the_machine() {
        let srv = crate::control::testing::Served::new("window-s38");
        let (_rx, client) = ansi::attach(&srv.dir).unwrap();
        let mut w = Window { pic: picture(), control: Some(client), ..Window::new(srv.dir.clone(), false) };
        assert!(w.pic.s38().is_none());
        w.pic.take_line("MACHINE| s38 switches 5 0 maintenance off power on checks - indicator 0000 manual off run on io off", 1001.0);
        assert!(w.pic.s38().is_some());
        // the picture is the panel's, from the PNG as from the window
        let Some(img) = frame(&w.pic) else { return };
        assert_eq!((img.width(), img.height()), (s38_window::WIDTH, s38_window::HEIGHT));
        // a click acts when the button comes up: before the art is made, nothing is hit
        w.pressed(S38_PANEL_X + 202.0, S38_PANEL_Y + 374.0, false);
        assert_eq!(w.s38.held, None);
        w.s38_art = s38_window::Art::new().ok();
        // the left knob, at panel (172, 344): one position on
        w.pressed(S38_PANEL_X + 202.0, S38_PANEL_Y + 374.0, false);
        assert!(srv.none(), "nothing asked until the button comes up");
        w.released();
        assert_eq!(w.pic.note, "asked: left switch 6");
        assert_eq!(srv.command(), Command::Panel(PanelRequest::Switches { left: Some(6), right: None, maintenance: None }));
        // Shift on the right knob: one back, round to F
        w.pressed(S38_PANEL_X + 535.0, S38_PANEL_Y + 374.0, true);
        w.released();
        assert_eq!(srv.command(), Command::Panel(PanelRequest::Switches { left: None, right: Some(15), maintenance: None }));
        // Load, at 6/F: the machine's to refuse
        w.pressed(S38_PANEL_X + 30.0 + 150.0, S38_PANEL_Y + 30.0 + 500.0, false);
        w.released();
        assert_eq!((w.pic.note.as_str(), srv.command()), ("asked: load", Command::Panel(PanelRequest::Load)));
        w.pic.readout.ended();
        w.pressed(S38_PANEL_X + 202.0, S38_PANEL_Y + 374.0, false);
        w.released();
        assert!(srv.none(), "nothing to change once the run has ended");
        // but the window's own controls still turn: Display Intensity, at panel (400, 528)
        let intensity = w.s38.intensity;
        w.pressed(S38_PANEL_X + 30.0 + 400.0, S38_PANEL_Y + 30.0 + 528.0, false);
        w.released();
        assert_eq!(w.s38.intensity, (intensity + 1) % 5, "the window's own, with no run to ask");
        assert!(srv.none());
    }

    /// The status line is a white bar under the picture, its note in dark ink, and the picture
    /// above it as it was: drawn by the window's own face, at the size that holds both.
    #[test]
    fn the_status_line_is_a_white_bar_under_the_picture() {
        let srv = crate::control::testing::Served::new("window-s38-status");
        let (_rx, client) = ansi::attach(&srv.dir).unwrap();
        let mut w = Window { pic: picture(), control: Some(client), ..Window::new(srv.dir.clone(), false) };
        w.pic.take_line("MACHINE| s38 switches 5 0 maintenance off power on checks - indicator 0000 manual off run on io off", 1001.0);
        let (wd, ht) = (S38_WIDTH, S38_HEIGHT + S38_STATUS_H as usize);
        let Ok(mut img) = Image::new(wd, ht) else {
            eprintln!("skipped: no cairo here");
            return;
        };
        w.status_line = true;
        w.pic.say("asked: load");
        img.draw(|cx| w.draw(cx, wd as i32, ht as i32));
        let px = img.pixels();
        assert!((w.view.scale - 1.0).abs() < 1e-9, "the picture at its own size: {}", w.view.scale);
        let bar: Vec<u32> = px[S38_HEIGHT * wd..].iter().map(|p| p & 0xff_ffff).collect();
        assert_eq!(bar[3 * wd + wd - 4], S38_STATUS_BG, "the bar is white, to its right-hand end");
        assert!(bar.iter().any(|&p| p < 0x40_40_40), "the note's dark ink on it");
        assert_ne!(px[(S38_HEIGHT - 1) * wd + wd / 2] & 0xff_ffff, S38_STATUS_BG, "the picture's moulding above it, not the bar");
    }

    /// A console on a connection to a listener of the test's own, which is kept open with it.
    fn console38() -> (Console38, std::net::TcpListener) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (tx, rx) = mpsc::channel();
        let sender = net::connect(&listener.local_addr().unwrap().to_string(), move |n| tx.send(n).is_ok()).unwrap();
        (Console38::new(sender, rx), listener)
    }

    #[test]
    fn upper_shift_follows_the_shift_keys_and_hex_ends_when_right_alt_is_no_longer_held() {
        use gdk::*;
        let (mut c, _listener) = console38();
        // a Shift key shifts from its own press (its state does not have Shift yet), until it comes up
        c.modifiers(SHIFT_L, 0);
        assert!(c.shift());
        c.modifiers('A' as u32, SHIFT);
        assert!(c.shift());
        c.modifiers('a' as u32, 0);
        assert!(!c.shift(), "a key with no Shift held: it came up unseen");
        // Shift Lock turns over at its own press, and stays with the keys after
        c.modifiers(CAPS_LOCK, 0);
        assert!(c.shift());
        c.modifiers('A' as u32, LOCK);
        assert!(c.shift());
        c.modifiers(CAPS_LOCK, LOCK);
        assert!(!c.shift());
        // Hex is held with Right Alt: a digit keyed with it held keeps it, one keyed with it up ends it
        c.hex = true;
        c.modifiers('C' as u32, ALT);
        assert!(c.hex);
        c.modifiers('1' as u32, LEVEL3);
        assert!(c.hex, "Right Alt as the level-3 shift");
        c.hex_digit = Some(12);
        c.modifiers('1' as u32, 0);
        assert!(!c.hex && c.hex_digit.is_none(), "Right Alt came up where the window did not see it");
    }

    #[test]
    fn a_system_38s_window_is_its_console_before_a_run_says_so_and_keeps_escape() {
        let dir = std::env::temp_dir();
        let mut w = Window::new(dir.clone(), true);
        assert!(w.pic.s38().is_none() && w.s38_shown(), "the chassis says it is a System/38");
        assert!(!w.s38_power(), "and nothing is lit: no run has said the system has power");
        assert!(w.key(gdk::ESCAPE, 0), "Escape does not close a System/38's console");
        let mut other = Window::new(dir, false);
        assert!(!other.s38_shown());
        assert!(!other.key(gdk::ESCAPE, 0), "any other window closes on it");
        // once the wire says so, any window is one
        other.pic.take_line("MACHINE| s38 switches 5 0 maintenance off power on checks - indicator 0000 manual off run on io off", 1001.0);
        assert!(other.s38_shown() && other.key(gdk::ESCAPE, 0));
    }

    #[test]
    fn a_system_38s_picture_is_drawn_again_only_when_what_it_shows_has_changed() {
        let mut w = Window::new(std::env::temp_dir(), true);
        w.pic.take_line("MACHINE| s38 switches 5 0 maintenance off power on checks - indicator 0000 manual off run on io off", 1001.0);
        w.pic.wall = 2000.1;
        let drawn = w.s38_drawn();
        w.pic.wall = 2000.9;
        assert_eq!(w.s38_drawn(), drawn, "nothing moved: the clock alone does not draw it again");
        // Load's backlight is on for a moment, then out
        w.s38.load_lit_until = 2001.2;
        let lit = w.s38_drawn();
        assert_ne!(lit, drawn);
        w.pic.wall = 2001.3;
        assert_eq!(w.s38_drawn(), drawn, "the backlight out");
        // a switch asked for, a held button and the wire each show
        w.s38.asked[0] = Some((6, 2001.3));
        assert_ne!(w.s38_drawn(), drawn);
        w.s38.asked[0] = None;
        w.s38.held = Some(s38_window::Target::Load);
        assert_ne!(w.s38_drawn(), drawn);
        w.s38.held = None;
        // the window's last word is not drawn, so a new one draws nothing again -- until the status
        // line is turned on (Machine > Show status line), and then it does
        w.pic.say("asked: load");
        assert_eq!(w.s38_drawn(), drawn, "no status line: the note is not on the picture");
        assert!(w.s38_menus()[0].entries.contains(&Entry::item(STATUS_LINE, "Show status line")));
        assert!(w.clicked(STATUS_LINE).is_none());
        assert!(w.status_line && w.s38_menus()[0].entries.contains(&Entry::item(STATUS_LINE, "Hide status line")));
        let bar = (S38_STATUS_H * w.view.scale).round() as i32;
        let mut asked = Vec::new();
        w.regrow(|dh| {
            asked.push(dh);
            true
        });
        assert_eq!((asked.as_slice(), w.grown), ([bar].as_slice(), bar), "the window grows by the bar: the picture keeps its size");
        w.regrow(|_| unreachable!("grown once"));
        let shown = w.s38_drawn();
        assert_ne!(shown, drawn, "the status line shown");
        w.pic.say("asked: power on");
        assert_ne!(w.s38_drawn(), shown, "a new note on the status line");
        w.clicked(STATUS_LINE);
        assert!(!w.status_line);
        let mut asked = Vec::new();
        w.regrow(|dh| {
            asked.push(dh);
            true
        });
        assert_eq!((asked.as_slice(), w.grown), ([-bar].as_slice(), 0), "and shrinks by it again");
        // maximized: the window is not grown, and so not shrunk either; once it is a window again
        // it grows for the bar
        w.clicked(STATUS_LINE);
        w.regrow(|_| false);
        assert_eq!(w.grown, 0);
        w.clicked(STATUS_LINE);
        w.regrow(|_| unreachable!("never grown: nothing to take away"));
        w.clicked(STATUS_LINE);
        w.regrow(|_| false);
        w.regrow(|dh| dh == bar);
        assert_eq!(w.grown, bar, "grown once it could be");
        w.clicked(STATUS_LINE);
        w.regrow(|dh| dh == -bar);
        assert_eq!(w.grown, 0);
        // the console: a change counted, and the cursor's two phases a second while the screen is lit
        let (c, _listener) = console38();
        w.console = Some(c);
        w.pic.waiting = None;
        let (a, b) = (w.s38_drawn(), { w.pic.wall += 0.5; w.s38_drawn() });
        assert_ne!(a.console, b.console, "the cursor blinks");
        w.console_changes += 1;
        assert_ne!(w.s38_drawn().console, b.console);
    }

    #[test]
    fn a_console_of_another_protocol_is_said_and_not_reached_for_again() {
        let (c, listener) = console38();
        let mut w = Window::new(std::env::temp_dir(), true);
        w.console = Some(c);
        // the host's screen record, of a version this client does not know
        let (mut host, _) = listener.accept().unwrap();
        let mut rec = vec![solstice_console::native::SCREEN, 9, 16, 64, 0, 0, 0];
        rec.extend_from_slice(&[0x40; 1024]);
        std::io::Write::write_all(&mut host, &net::frame(&rec)).unwrap();
        let t0 = std::time::Instant::now();
        while w.console.is_some() && t0.elapsed().as_secs() < 5 {
            w.drain_console();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(w.console.is_none() && w.console_refused);
        assert!(w.pic.note.starts_with("console: the host's console protocol is version 9"), "{}", w.pic.note);
        w.connect_console(1.0e12);
        assert!(w.console_pending.is_none(), "not reached for again");
    }

    #[test]
    fn characters_go_through_the_input_method_and_the_consoles_own_keys_do_not() {
        use gdk::*;
        let mut w = Window::new(std::env::temp_dir(), true);
        assert!(!w.takes_text(), "no console: the window has no use for text");
        let (c, _listener) = console38();
        w.console = Some(c);
        assert!(w.takes_text());
        assert!(!w.text("a"), "no power: nothing types");
        w.pic.take_line("MACHINE| s38 switches 5 0 maintenance off power on checks - indicator 0000 manual off run on io off", 1001.0);
        w.pic.waiting = None;
        // a character as typed is the input method's: it may be the second key of a dead key's
        // composition, and comes back as text
        assert!(!w.key('e' as u32, 0), "a character: to the input method");
        assert!(!w.key(0xfe51, 0), "dead_acute: to the input method, which composes");
        assert!(w.text("é"), "what it composed types");
        // a character a layout makes with Option (macOS: German Option+L is @) is reported with
        // Alt held: not a key of the console's, so the input method has it and commits the @
        assert!(!w.key('@' as u32, ALT));
        assert!(w.text("@"));
        assert!(w.text("^"), "Shift+6 types the 5250's not");
        // the console's own keys, and the 5250's spare characters on Ctrl, are taken as keys
        assert!(w.key(RETURN, 0));
        assert!(w.key('2' as u32, CONTROL), "Ctrl+2 is the cent sign");
        assert!(w.key(F1, ALT), "Alt+F1 is Help");
        // with no input method (or one that lets a key by) a plain character types as it is; one
        // with Alt or Ctrl does not
        assert!(w.key_unfiltered('a' as u32, 0));
        assert!(w.key_unfiltered(0xffb7, 0), "KP_7");
        assert!(!w.key_unfiltered('a' as u32, ALT), "Alt+a types nothing off a Mac");
        assert!(!w.key_unfiltered('a' as u32, CONTROL));
        assert!(!w.key_unfiltered(0xfe51, 0), "a dead key alone types nothing");
        // Hex: Right Alt held, the digits are Hex's and never the input method's
        assert!(w.key(ALT_R, 0));
        assert!(w.key('c' as u32, ALT), "a Hex digit");
        assert!(w.key('1' as u32, ALT), "and the second");
        assert!(w.text(" "), "Space under Hex moves on");
    }

    #[test]
    fn the_keyboard_maps_to_the_consoles_keys() {
        use gdk::*;
        // the attention and edit keys, as the browser console lays them out
        assert_eq!(console_key(RETURN, 0, false), Some(Key::Aid(Aid::Enter)));
        assert_eq!(console_key(CONTROL_R, 0, false), Some(Key::Aid(Aid::Enter)));
        assert_eq!(console_key(CONTROL_R, SHIFT, false), Some(Key::Newline));
        assert_eq!(console_key(CONTROL_L, 0, false), Some(Key::Reset));
        assert_eq!(console_key(PAGE_DOWN, 0, false), Some(Key::Aid(Aid::RollUp)));
        assert_eq!(console_key(PAGE_UP, 0, false), Some(Key::Aid(Aid::RollDown)));
        assert_eq!(console_key(TAB, 0, false), Some(Key::Tab));
        assert_eq!(console_key(TAB, SHIFT, false), Some(Key::Backtab));
        assert_eq!(console_key(LEFT, 0, false), Some(Key::Left));
        assert_eq!(console_key(BACKSPACE, 0, false), Some(Key::Backspace));
        // Escape is not a console key: the window keeps it, and Shift+Escape is Sys Req
        assert_eq!(console_key(ESCAPE, 0, false), None);
        assert_eq!(console_key(ESCAPE, SHIFT, false), None, "Sys Req is the session's, not a key");
        // CF1-CF12 lower, CF13-CF24 on Shift, Alt+F1 is Help
        assert_eq!(console_key(F1, 0, false), Some(Key::Aid(Aid::Cf(1))));
        assert_eq!(console_key(F1 + 11, 0, false), Some(Key::Aid(Aid::Cf(12))));
        assert_eq!(console_key(F1, SHIFT, false), Some(Key::Aid(Aid::Cf(13))));
        assert_eq!(console_key(F1, ALT, false), Some(Key::Aid(Aid::Help)));
        // a character types; Ctrl or Alt cancels it, unless Alt is the Hex key held down
        assert_eq!(console_key('A' as u32, 0, false), Some(Key::Char('A')));
        assert_eq!(console_key('A' as u32, CONTROL, false), None);
        assert_eq!(console_key('a' as u32, ALT, false), None);
        assert_eq!(console_key('a' as u32, ALT, true), Some(Key::Char('a')));
        // the 5250's spare characters: Shift+6 "not", Ctrl+2 cent, Ctrl+Shift+2 split bar
        assert_eq!(console_key(0x5e, 0, false), Some(Key::Char('¬')));
        assert_eq!(console_key('2' as u32, CONTROL, false), Some(Key::Char('¢')));
        assert_eq!(console_key('2' as u32, CONTROL | SHIFT, false), Some(Key::Char('|')));
        assert_eq!(console_key('@' as u32, CONTROL | SHIFT, false), Some(Key::Char('|')), "as a US keyboard sends Ctrl+Shift+2");
        assert_eq!(console_key('@' as u32, SHIFT, false), Some(Key::Char('@')));
        // Hex's digits
        assert_eq!(hex_digit('c' as u32), Some(12));
        assert_eq!(hex_digit('F' as u32), Some(15));
        assert_eq!(hex_digit(RETURN), None);
        // the numeric keypad, with Num Lock on: its characters, as the main keys type them
        assert_eq!(console_key(0xffb7, 0, false), Some(Key::Char('7')), "KP_7");
        assert_eq!(console_key(0xffae, 0, false), Some(Key::Char('.')), "KP_Decimal");
        assert_eq!(console_key(0xffab, 0, false), Some(Key::Char('+')), "KP_Add: a plus, not Field+");
        assert_eq!(console_key(0xffad, 0, false), Some(Key::Char('-')), "KP_Subtract: a minus, not Field-");
        assert_eq!(console_key(0xffaa, 0, false), Some(Key::Char('*')));
        assert_eq!(console_key(0xffaf, 0, false), Some(Key::Char('/')));
        assert_eq!(console_key(KP_ENTER, 0, false), Some(Key::Aid(Aid::Enter)));
        assert_eq!(hex_digit(0xffb9), Some(9), "KP_9 as a Hex digit");
        assert_eq!(console_key(0xff95, 0, false), None, "KP_Home, Num Lock off: not taken yet");
    }
}
