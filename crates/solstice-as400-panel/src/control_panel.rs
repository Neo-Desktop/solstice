//! The AS/400's control panel, drawn after the 9404 system unit's: the picture this program's
//! window shows, and what a click on it means.
//!
//! Top to bottom, on the unit's cream case, as pixel art (two-pixel pixels, black outlines, hard
//! bevels):
//!
//! * the Power switch, the Power On lamp, and the Processor Active and System Attention lamps;
//! * the Function and Data displays -- two and eight 5 x 7 dot-matrix characters on yellow-green
//!   glass, dark while the processor has no power -- and under them the card of functions;
//! * the Select rocker (increment above, decrement below), the Enter button, and the keylock: a
//!   lock's face with its key slot, no key in it, among its four positions Manual, Normal, Auto
//!   and Secure.  The slot lies towards the position the keylock stands in, an arrowhead at
//!   that end;
//! * the Unit Emergency switch: a red paddle, up for On.
//!
//! The picture is [`draw`], a function of a [`View`]; where a click lands is [`target`]; what the
//! operator's presses add up to is [`Local`], the selector's state, whose [`Local::press`] answers
//! with the [`Request`] to make of the machine, if any.  Nothing here touches the control port or
//! the window: `main` reads the machine's facts into a `View` and carries out the requests.

use solstice_system::gtk::{Context, Rgb};

/// The picture's width and height, the unit's drop shadow included.
#[cfg(test)]
const WIDTH: usize = 352;
#[cfg(test)]
const HEIGHT: usize = 541;

/// The unit's own size: the shadow falls beyond it.
const UNIT_W: f64 = 348.0;
const UNIT_H: f64 = 537.0;
/// The unit's own size, for a window that shows the unit and no shadow.
pub const UNIT_WIDTH: usize = UNIT_W as usize;
pub const UNIT_HEIGHT: usize = UNIT_H as usize;

const FONT: &str = "DejaVu Sans";

// ---- the palette ----------------------------------------------------------------------------

pub(crate) const BLACK: u32 = 0x000000;
const CASE: u32 = 0xd9d4c3;
const CASE_HI: u32 = 0xf1ede1;
const CASE_LO: u32 = 0xa39d89;
const PLATE: u32 = 0xc9c5b8;
const PLATE_LO: u32 = 0x8f8a7b;
/// The ridge round each plate: the plate's own grey, and its lit and shaded edges.
const RIDGE: (u32, u32, u32) = (PLATE, 0xe6e2d6, PLATE_LO);
const INK: u32 = 0x262622;
const LED_TEXT: u32 = 0xf1ede1;

pub(crate) fn hex(c: u32) -> Rgb {
    (f64::from((c >> 16) & 0xff) / 255.0, f64::from((c >> 8) & 0xff) / 255.0, f64::from(c & 0xff) / 255.0)
}

// ---- where everything is --------------------------------------------------------------------

/// A rectangle of the panel: x, y, width, height.
pub(crate) type Rect = (f64, f64, f64, f64);

/// The upper plate is narrower than the main one, as the real panel's is: from where the
/// Function display's last cell starts to the main plate's right edge.
const POWER_SUB: Rect = (112.0, 12.0, 224.0, 124.0);
/// The power switch, a momentary rocker: its upper half Power On, its lower Delayed Off.
const POWER_SWITCH: Rect = (124.0, 25.0, 50.0, 46.0);
/// The dark ground the switch's two positions are named on, each beside its half: it runs from
/// the switch, nearly its height, to the plate's right margin, the Power On lamp at its end.
const POWER_NAMES: Rect = (174.0, 29.0, 150.0, 38.0);
/// The ground the two lamps are named on, each name in two lines over its lamp.
const LEDS: Rect = (124.0, 78.0, 200.0, 50.0);
// The main plate is laid out from a photograph of a 9404's panel, at about a third of a pixel
// to the photograph's: the widths of the displays' row, the card, the selector's and Enter's
// names and the keylock's square are in its proportions.
const MAIN_SUB: Rect = (12.0, 144.0, 324.0, 281.0);
const FUNCTION_WIN: Rect = (52.0, 169.0, 80.0, 46.0);
const DATA_WIN: Rect = (146.0, 169.0, 164.0, 46.0);
const LEGEND_BOX: Rect = (24.0, 223.0, 300.0, 76.0);
/// The selector, over the Enter button and on its centre line.
const ROCKER: Rect = (24.0, 305.0, 50.0, 46.0);
const ENTER: Rect = (27.0, 373.0, 44.0, 44.0);
/// The keylock's dark square: quartered, a position's name in each quarter, the lock on its centre.
const KEYBOX: Rect = (192.0, 307.0, 132.0, 108.0);
/// The lock's face: its centre and its radius.
const LOCK: (f64, f64, f64) = (258.0, 361.0, 30.0);
const EMERGENCY_SUB: Rect = (176.0, 433.0, 160.0, 92.0);
/// The label naming the machine, of the case's own colour: its corner under the main plate's bottom left one, and the
/// most room it has, across to the emergency switch's plate.
const NAMEPLATE: Rect = (12.0, 433.0, 156.0, 40.0);
/// The system unit this panel is the panel of.
const MACHINE_TYPE: &str = "9404";
/// The switch fills its side of the plate, inside the ridge: three pixels to an art pixel.
const EMERGENCY: Rect = (180.0, 437.0, 60.0, 84.0);

pub(crate) fn within(r: Rect, x: f64, y: f64) -> bool {
    x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3
}

// ---- the keylock ----------------------------------------------------------------------------

/// A position of the keylock, clockwise from the top left, the way the key turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Manual,
    Normal,
    Auto,
    Secure,
}

impl Position {
    pub const ALL: [Position; 4] = [Position::Manual, Position::Normal, Position::Auto, Position::Secure];

    /// The position's name as the panel prints it.
    pub fn label(self) -> &'static str {
        match self {
            Position::Manual => "Manual",
            Position::Normal => "Normal",
            Position::Auto => "Auto",
            Position::Secure => "Secure",
        }
    }

    /// The position the machine's panel fact names (`manual`, `normal` ...), if it names one.
    pub fn named(name: &str) -> Option<Position> {
        Position::ALL.into_iter().find(|p| p.label().eq_ignore_ascii_case(name))
    }

    /// The angle the slot lies at: towards the position's corner.
    fn angle(self) -> f64 {
        std::f64::consts::PI * (self as usize as f64 / 2.0 - 0.75)
    }
}

// ---- what a click lands on ------------------------------------------------------------------

/// Something on the panel a click works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The power switch's upper half.
    PowerOn,
    /// Its lower half: Delayed Off.
    PowerOff,
    /// The rocker's upper half: the next function.
    Up,
    /// The rocker's lower half: the function before.
    Down,
    Enter,
    /// The lock's face: the keylock turned one position on.
    Lock,
    /// A position's corner of the keylock's plate: the keylock turned to it.
    Position(Position),
    Emergency,
    /// A push button that is the whole power switch, as the 9401-150's is: power on from
    /// standby, power off with the power on.
    Power,
}

/// What is at (x, y) of the panel, if anything a click works.
pub fn target(x: f64, y: f64) -> Option<Target> {
    if within(POWER_SWITCH, x, y) {
        return Some(if y < POWER_SWITCH.1 + POWER_SWITCH.3 / 2.0 { Target::PowerOn } else { Target::PowerOff });
    }
    if within(ROCKER, x, y) {
        return Some(if y < ROCKER.1 + ROCKER.3 / 2.0 { Target::Up } else { Target::Down });
    }
    if within(ENTER, x, y) {
        return Some(Target::Enter);
    }
    if within(EMERGENCY, x, y) {
        return Some(Target::Emergency);
    }
    if within(KEYBOX, x, y) {
        if (x - LOCK.0).hypot(y - LOCK.1) <= LOCK.2 {
            return Some(Target::Lock);
        }
        let (right, low) = (x >= KEYBOX.0 + KEYBOX.2 / 2.0, y >= KEYBOX.1 + KEYBOX.3 / 2.0);
        return Some(Target::Position(match (right, low) {
            (false, false) => Position::Manual,
            (true, false) => Position::Normal,
            (true, true) => Position::Auto,
            (false, true) => Position::Secure,
        }));
    }
    None
}

// ---- the selector ---------------------------------------------------------------------------

/// The lowest and highest function the selector steps through.
const FIRST_FUNCTION: u8 = 1;
const LAST_FUNCTION: u8 = 99;
/// The function the reference code is shown under.
/// The lamp test, which the panel does itself.
const LAMP_TEST: u8 = 4;
const SRC_FUNCTION: u8 = 11;

/// What the displays show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Showing {
    /// What the machine last posted: function 11 and its reference code.
    #[default]
    Posted,
    /// A function the operator stepped to with the rocker, not entered yet: the Data display is
    /// blank.
    Selected(u8),
    /// A function entered whose answer the panel shows itself: 01 (the IPL selected) and 11-19
    /// (the words of the reference code).
    Entered(u8),
    /// Function 02 entered: the rocker steps the IPL type, Enter takes the panel back.  On a
    /// panel with no keylock the rocker steps the IPL type and the mode together, through the
    /// eight pairs `A N` ... `D N`, `A M` ... `D M`, and Enter takes the pair and leaves `02`.
    SelectIpl,
    /// Function 04 entered, the lamp test: every dot of the displays and every lamp is lit until
    /// the rocker or Enter is pressed again.
    LampTest,
}

/// What a press asks of the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// The Power switch, with the processor's power off: power on.
    PowerOn,
    /// The Power switch, with the power on: Delayed Off, which the keylock must allow.
    PowerOff,
    /// The emergency switch thrown to Off: the power removed whatever the keylock's position.
    EmergencyOff,
    /// Function 03.
    StartIpl,
    /// Function 02's rocker: the IPL type one on (`true`) or one back.
    IplType(bool),
    /// A function the machine is sent: any but 01-03 and 11-19.
    Function(u8),
    /// The keylock turned to a position.
    Keylock(Position),
    /// The keylock turned on to the next position the machine offers.
    KeylockOn,
    /// Function 02's rocker on a panel with no keylock: the pair of IPL type and mode one on
    /// (`true`) or one back.  The type steps as [`Request::IplType`]'s does, and where it wraps
    /// (D to A, A to D) the mode -- the machine's keylock -- turns to the other.
    Selection(bool),
}

/// The panel's own state: what the operator has done at it that the machine has not been told.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Local {
    pub showing: Showing,
    /// What the mouse button is down on.
    pub held: Option<Target>,
    /// The function selected was entered and sent to the machine: its next posting is the
    /// answer.  Not so once the rocker moves on.
    pub sent: bool,
    /// The machine has no code posted: with the power on the displays rest on function 01, and
    /// the rocker steps from there.
    pub no_code: bool,
    /// The emergency switch is thrown to Off: the Power switch does nothing.
    pub emergency_off: bool,
    /// The machine's serial number, for the label under the displays (`None`: it has none, or
    /// it is not known).
    pub serial: Option<String>,
    /// The panel has no keylock (the 9401-150's): function 02 selects the IPL type and the mode
    /// together.
    pub keyless: bool,
}

impl Local {
    /// The function the Function display shows while the panel shows its own: `None` while it
    /// shows what the machine posted.
    pub fn function(&self) -> Option<u8> {
        match self.showing {
            Showing::Posted => None,
            Showing::Selected(f) | Showing::Entered(f) => Some(f),
            Showing::SelectIpl => Some(2),
            Showing::LampTest => Some(LAMP_TEST),
        }
    }

    /// The machine posted a new code.  It answers a function that was sent to it, so the
    /// displays are the machine's again; a function the operator is still selecting, and the
    /// panel's own displays (the IPL selected, the reference code's words, the lamp test), stay
    /// as they are: an IPL posts code after code, and the selector is not to be pulled back
    /// to 11 under the operator's hand.
    pub fn posted(&mut self) {
        if self.sent {
            self.dark();
        }
    }

    /// The processor lost its power, or the run ended: the displays are the machine's again.
    pub fn dark(&mut self) {
        self.sent = false;
        self.showing = Showing::Posted;
    }

    /// A press on `t`, the processor's power being `powered`: what to ask of the machine, if
    /// anything.
    pub fn press(&mut self, t: Target, powered: bool) -> Option<Request> {
        match t {
            Target::PowerOn | Target::PowerOff if self.emergency_off => None,
            // the switch already stands where the press would put it
            Target::PowerOn => (!powered).then_some(Request::PowerOn),
            Target::PowerOff => powered.then_some(Request::PowerOff),
            // no unit with a power button has a Unit Emergency switch: kept for completeness
            Target::Power if self.emergency_off => None,
            Target::Power => Some(if powered { Request::PowerOff } else { Request::PowerOn }),
            Target::Emergency => {
                self.emergency_off = !self.emergency_off;
                (self.emergency_off && powered).then_some(Request::EmergencyOff)
            }
            Target::Lock => Some(Request::KeylockOn),
            Target::Position(p) => Some(Request::Keylock(p)),
            // the displays are dark without power: the selector does nothing
            Target::Up | Target::Down | Target::Enter if !powered => None,
            Target::Up | Target::Down => {
                let up = t == Target::Up;
                if self.showing == Showing::SelectIpl {
                    return Some(if self.keyless { Request::Selection(up) } else { Request::IplType(up) });
                }
                // from the function the displays show: the code's, or 01 where none is posted
                let f = self.function().unwrap_or(if self.no_code { FIRST_FUNCTION } else { SRC_FUNCTION });
                let f = match (up, f) {
                    (true, LAST_FUNCTION..) => FIRST_FUNCTION,
                    (true, f) => f + 1,
                    (false, ..=FIRST_FUNCTION) => LAST_FUNCTION,
                    (false, f) => f - 1,
                };
                self.showing = Showing::Selected(f);
                self.sent = false;
                None
            }
            Target::Enter => match self.showing {
                Showing::Posted | Showing::Entered(_) => None,
                Showing::LampTest => {
                    self.showing = Showing::Posted;
                    None
                }
                // with no keylock the pair is taken and the display goes back to 02
                Showing::SelectIpl if self.keyless => {
                    self.showing = Showing::Selected(2);
                    None
                }
                Showing::SelectIpl => {
                    self.showing = Showing::Entered(1);
                    None
                }
                Showing::Selected(f) => match f {
                    1 | 12..=19 => {
                        self.showing = Showing::Entered(f);
                        None
                    }
                    2 => {
                        self.showing = Showing::SelectIpl;
                        None
                    }
                    // asked of the machine, the number staying in the Function display until
                    // the machine posts a code or the rocker moves on
                    3 => {
                        self.sent = true;
                        Some(Request::StartIpl)
                    }
                    // the panel's own: nothing is asked of the machine
                    LAMP_TEST => {
                        self.showing = Showing::LampTest;
                        None
                    }
                    SRC_FUNCTION => {
                        self.showing = Showing::Entered(SRC_FUNCTION);
                        None
                    }
                    f => {
                        self.sent = true;
                        Some(Request::Function(f))
                    }
                },
            },
        }
    }
}

/// What the Function and Data displays show: two characters and eight.  `code` is the reference
/// code posted (function 11's word, eight characters or none), `words` the words of functions
/// 12-19 as the readout keeps them (`12 00000000  13 ...`), `ipl_type` and `keylock` where the
/// panel stands.  Without the processor's power (`powered` false) both are dark.
pub fn displays(powered: bool, showing: Showing, code: &str, words: &str, ipl_type: Option<char>, keylock: Option<Position>) -> (String, String) {
    displays_for(powered, showing, code, words, ipl_type, keylock, false)
}

/// What [`displays`] shows, on a panel whose IPL selection is `compact` or not: the 9401-150's
/// one row shows the IPL type and the mode a cell apart (` A M`), the 9404's Data display three
/// cells apart (`A   M`).
pub fn displays_for(powered: bool, showing: Showing, code: &str, words: &str, ipl_type: Option<char>, keylock: Option<Position>, compact: bool) -> (String, String) {
    if !powered {
        return (String::new(), String::new());
    }
    let selected_ipl = || {
        // the IPL type, then the mode the keylock gives the IPL
        let mode = match keylock {
            Some(Position::Manual) => 'M',
            Some(_) => 'N',
            None => ' ',
        };
        let ipl = ipl_type.unwrap_or(' ').to_ascii_uppercase();
        if compact {
            format!(" {ipl} {mode}")
        } else {
            format!("{ipl}   {mode}")
        }
    };
    match showing {
        // no code posted, with the power on: the panel rests on function 01, the IPL selected
        Showing::Posted if code.is_empty() => ("01".to_string(), selected_ipl()),
        Showing::Posted => (format!("{SRC_FUNCTION:02}"), code.to_string()),
        Showing::Selected(f) => (format!("{f:02}"), String::new()),
        Showing::Entered(1) => ("01".to_string(), selected_ipl()),
        // 11 entered: the code, or nothing where none is posted
        Showing::Entered(SRC_FUNCTION) => (format!("{SRC_FUNCTION:02}"), code.to_string()),
        Showing::SelectIpl => ("02".to_string(), selected_ipl()),
        // every dot is lit: the picture is drawn from `View::lamp_test`
        Showing::LampTest => (format!("{LAMP_TEST:02}"), String::new()),
        Showing::Entered(f) => {
            let mut it = words.split_whitespace();
            let mut word = String::new();
            while let (Some(n), Some(w)) = (it.next(), it.next()) {
                if n.parse::<u8>() == Ok(f) {
                    word = w.to_string();
                }
            }
            (format!("{f:02}"), word)
        }
    }
}

// ---- the picture ----------------------------------------------------------------------------

/// Everything the panel is drawn from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    /// The Power On lamp.
    pub power: bool,
    /// The processor has power: the displays are lit.
    pub lit: bool,
    pub active: bool,
    pub attention: bool,
    /// The lamp test: every lamp and every dot of the displays is lit.
    pub lamp_test: bool,
    /// The Function display's two characters and the Data display's eight.
    pub function: String,
    pub data: String,
    pub keylock: Option<Position>,
    pub emergency_off: bool,
    /// What the mouse button is down on.
    pub held: Option<Target>,
    /// The machine's serial number, on the label.
    pub serial: Option<String>,
}

pub(crate) fn fill(cx: &Context, r: Rect, c: u32) {
    cx.rgb(hex(c));
    cx.rectangle(r.0, r.1, r.2, r.3);
    cx.fill();
}

/// A box with a two-pixel black outline and a two-pixel bevel inside it: `hi` along its top and
/// left, `lo` along its bottom and right (`None`: no bevel on that side).
pub(crate) fn bevelled(cx: &Context, r: Rect, face: u32, hi: Option<u32>, lo: Option<u32>) {
    let (x, y, w, h) = r;
    fill(cx, r, BLACK);
    fill(cx, (x + 2.0, y + 2.0, w - 4.0, h - 4.0), face);
    if let Some(lo) = lo {
        fill(cx, (x + 2.0, y + h - 4.0, w - 4.0, 2.0), lo);
        fill(cx, (x + w - 4.0, y + 2.0, 2.0, h - 4.0), lo);
    }
    if let Some(hi) = hi {
        fill(cx, (x + 2.0, y + 2.0, w - 4.0, 2.0), hi);
        fill(cx, (x + 2.0, y + 2.0, 2.0, h - 4.0), hi);
    }
}

/// A plate of `face` inside a ridge of the same grey, about a millimetre wide,
/// standing out of the case round it and of the plate inside it alike: each of its four sides
/// is lit on the edge towards the top left and shaded on the other.
fn ridged(cx: &Context, r: Rect, face: u32) {
    const T: f64 = 4.0;
    let (x, y, w, h) = r;
    let (ridge, lit, shade) = RIDGE;
    fill(cx, r, ridge);
    fill(cx, (x + T, y + T, w - 2.0 * T, h - 2.0 * T), face);
    // the top and the left side: lit outside, shaded inside
    fill(cx, (x, y, w, 1.0), lit);
    fill(cx, (x, y, 1.0, h), lit);
    fill(cx, (x + T - 1.0, y + T - 1.0, w - 2.0 * T + 2.0, 1.0), shade);
    fill(cx, (x + T - 1.0, y + T - 1.0, 1.0, h - 2.0 * T + 2.0), shade);
    // the bottom and the right side: lit inside, shaded outside
    fill(cx, (x + T, y + h - T, w - 2.0 * T + 1.0, 1.0), lit);
    fill(cx, (x + w - T, y + T, 1.0, h - 2.0 * T + 1.0), lit);
    fill(cx, (x, y + h - 2.0, w, 2.0), shade);
    fill(cx, (x + w - 2.0, y, 2.0, h), shade);
    // and a dark line all round it, heavier where its shadow falls on the case
    const LINE: u32 = 0x4f4a3e;
    fill(cx, (x - 1.0, y - 1.0, w + 2.0, 1.0), LINE);
    fill(cx, (x - 1.0, y - 1.0, 1.0, h + 2.0), LINE);
    fill(cx, (x - 1.0, y + h, w + 3.0, 2.0), LINE);
    fill(cx, (x + w, y - 1.0, 2.0, h + 3.0), LINE);
}

/// How a piece of text sits on its x.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Set {
    Left,
    /// Centred on its x.
    Centre,
}

/// Text on the baseline `y`, in a font of a size, bold or not; its width.
pub(crate) fn text(cx: &Context, x: f64, y: f64, s: &str, c: u32, (size, bold): (f64, bool), set: Set) -> f64 {
    cx.font(FONT, bold, size);
    let w = cx.text_advance(s);
    let x = match set {
        Set::Left => x,
        Set::Centre => x - w / 2.0,
    };
    cx.rgb(hex(c));
    cx.move_to(x.round(), y);
    cx.show_text(s);
    w
}

/// Pixel art `w` x `h`, its top left at (x, y), whose art pixels are `px` of the picture's wide
/// and high: the colour of each from `f`, which is given the pixel's centre measured from the
/// art's.  The art pixels' edges land on whole pixels.
///
/// On a display scaled by a fraction those edges are not whole device pixels, and two rectangles
/// that only meet let what is under them show through as a thin line.  So a run of pixels laps a
/// pixel under the run that follows it, and under the row below where the art goes on there; the
/// later one is drawn over the lap.
pub(crate) fn sprite_sized(cx: &Context, (x, y): (f64, f64), (w, h): (usize, usize), px: f64, f: impl Fn(f64, f64) -> Option<u32>) {
    let edge = |at: f64, n: usize| (at + px * n as f64).round();
    let at = |col: usize, row: usize| f(col as f64 + 0.5 - w as f64 / 2.0, row as f64 + 0.5 - h as f64 / 2.0);
    for row in 0..h {
        // runs of one colour are one rectangle
        let mut run: Option<(usize, u32)> = None;
        for col in 0..=w {
            let c = if col < w { at(col, row) } else { None };
            match (run, c) {
                (Some((_, was)), Some(now)) if was == now => {}
                (was, now) => {
                    if let Some((from, colour)) = was {
                        let right = if now.is_some() { 1.0 } else { 0.0 };
                        let below = row + 1 < h && at(from, row + 1).is_some() && at(col - 1, row + 1).is_some();
                        let down = if below { 1.0 } else { 0.0 };
                        fill(cx, (edge(x, from), edge(y, row), edge(x, col) - edge(x, from) + right, edge(y, row + 1) - edge(y, row) + down), colour);
                    }
                    run = now.map(|c| (col, c));
                }
            }
        }
    }
}

/// A sprite of round art, its edges smoothed: every pixel of the picture (an art pixel is two
/// of them each way) is the mean of nine samples of the art, and covers what is under it only
/// as far as the art covers the pixel.  For a face whose outline and markings run at every
/// angle, where the art's own pixels show as steps.
pub(crate) fn smooth_sprite(cx: &Context, x: f64, y: f64, w: usize, h: usize, f: impl Fn(f64, f64) -> Option<u32>) {
    let (cols, rows) = (2 * w, 2 * h);
    // a pixel's colour and how much of it the art covers
    let sample = |col: usize, row: usize| {
        let (mut sum, mut n) = ([0.0f64; 3], 0.0);
        for sy in 0..3 {
            for sx in 0..3 {
                let ax = (col as f64 + (sx as f64 + 0.5) / 3.0) / 2.0 - w as f64 / 2.0;
                let ay = (row as f64 + (sy as f64 + 0.5) / 3.0) / 2.0 - h as f64 / 2.0;
                if let Some(c) = f(ax, ay) {
                    let c = hex(c);
                    sum = [sum[0] + c.0, sum[1] + c.1, sum[2] + c.2];
                    n += 1.0;
                }
            }
        }
        (n > 0.0).then(|| ((sum[0] / n, sum[1] / n, sum[2] / n), n / 9.0))
    };
    let pixels: Vec<Option<(Rgb, f64)>> = (0..rows * cols).map(|i| sample(i % cols, i / cols)).collect();
    let whole = |col: usize, row: usize| col < cols && row < rows && matches!(pixels[row * cols + col], Some((_, a)) if a >= 1.0);
    for row in 0..rows {
        for col in 0..cols {
            let Some((colour, alpha)) = pixels[row * cols + col] else { continue };
            // wholly covered pixels lap the wholly covered ones after them, as `sprite_sized`'s
            // runs do, so that a display scaled by a fraction shows no line between them
            let lap = |next: bool| if alpha >= 1.0 && next { 0.5 } else { 0.0 };
            cx.rgba(colour, alpha);
            cx.rectangle(x + col as f64, y + row as f64, 1.0 + lap(whole(col + 1, row)), 1.0 + lap(whole(col, row + 1)));
            cx.fill();
        }
    }
}

/// A lamp: 16 x 8, lit `on` or dark `off`.
fn lamp(cx: &Context, x: f64, y: f64, lit: bool, on: u32, off: u32) {
    fill(cx, (x, y, 16.0, 8.0), BLACK);
    fill(cx, (x + 2.0, y + 2.0, 12.0, 4.0), if lit { on } else { off });
    cx.rgba(if lit { (1.0, 1.0, 1.0) } else { (0.0, 0.0, 0.0) }, if lit { 0.6 } else { 0.2 });
    cx.rectangle(x + 2.0, y + 2.0, 12.0, 2.0);
    cx.fill();
}

pub(crate) const GREEN: (u32, u32) = (0x5dff5d, 0x2d4a2d);
pub(crate) const AMBER: (u32, u32) = (0xffa21f, 0x4a3418);

/// The glass of one display module: every one has four characters' cells, and stands
/// [`LCD_H`] high inside its black edge.
const LCD_W: f64 = 76.0;
const LCD_H: f64 = 42.0;

/// A display module at (x, y), `shown` from its first cell: two-pixel dots on a three-pixel
/// pitch, the unlit ones faintly there, as on the real glass.  `all` lights every dot.
fn lcd(cx: &Context, x: f64, y: f64, shown: &str, lit: bool, all: bool) {
    glass(cx, (x, y, LCD_W, LCD_H), (x + 4.0, y + 11.0), (4, false), shown, lit, all);
}

/// A display's glass `r` with `cells` characters on it, the first cell's top left at `at`:
/// `shown` from the first cell, as [`lcd`] draws it.
pub(crate) fn glass(cx: &Context, r: Rect, (left, top): (f64, f64), (cells, underline): (usize, bool), shown: &str, lit: bool, all: bool) {
    fill(cx, r, if lit { 0xb6dc1c } else { 0x5d6a2c });
    let dot = |on: bool| if on { 0x17220a } else if lit { 0xaed41a } else { 0x57632a };
    for (i, c) in shown.chars().chain(std::iter::repeat(' ')).take(cells).enumerate() {
        let rows = solstice_system::ansi::dots(c);
        for (row, bits) in rows.iter().enumerate() {
            for col in 0..5 {
                let on = lit && (all || bits & (0b10000 >> col) != 0);
                fill(cx, (left + (i * 6 + col) as f64 * 3.0, top + row as f64 * 3.0, 2.0, 2.0), dot(on));
            }
        }
        // a cursor row under the character, a dot's gap below it: lit only by the lamp test
        if underline {
            for col in 0..5 {
                fill(cx, (left + (i * 6 + col) as f64 * 3.0, top + (rows.len() + 1) as f64 * 3.0, 2.0, 2.0), dot(lit && all));
            }
        }
    }
}

/// The unit emergency switch, 22 x 30, face on: a red paddle in a grey well, up for On, down for
/// Off.
fn emergency_switch(on: bool) -> impl Fn(f64, f64) -> Option<u32> {
    move |x, y| {
        // whole pixels, from the art's top left
        let (x, y) = ((x + 10.5) as i32, (y + 14.5) as i32);
        if !(1..=20).contains(&x) || !(1..=28).contains(&y) {
            return Some(BLACK);
        }
        let (t, b, l, r) = (y - 1, 28 - y, x - 1, 20 - x);
        let m = t.min(b).min(l).min(r);
        if m < 3 {
            // the well's walls: top and bottom alike, catching the light
            let wall = if m == l {
                [0x8e897b, 0x9c9788, 0xaaa595]
            } else if m == r {
                [0xb5b0a0, 0xa6a191, 0x979282]
            } else {
                [0xe2dccb, 0xd6d0bf, 0xcac4b2]
            };
            return Some(wall[m as usize]);
        }
        // the paddle's rows: it spans the red box's full width
        let p0 = if on { 6 } else { 14 };
        let p1 = p0 + 9;
        if (p0..=p1).contains(&y) && (4..=17).contains(&x) {
            return Some(if y == p0 {
                0xff7a5c
            } else if y == p1 && !on {
                0x8e130c
            } else if x == 4 {
                0xff5a40
            } else if x == 17 {
                0xb81a10
            } else {
                0xe3261c
            });
        }
        // the red box under it shows only where the paddle moved away: up, a shaded join (red, as the paddle is, so that the two read as one piece) and then the
        // pivot, lit on top and shaded round like a cylinder
        let r0 = if on { p1 + 1 } else { p0 - 3 };
        let r1 = r0 + if on { 3 } else { 2 };
        if (r0..=r1).contains(&y) && (4..=17).contains(&x) {
            return Some(if on {
                [0xa3160d, 0xe0402e, 0xb01a10, 0x82110a][(y - r0) as usize]
            } else if y == r0 {
                0x8e130c
            } else {
                0xb81a10
            });
        }
        // the floor slopes down to the switch
        let (lo, hi) = (p0.min(r0), p1.max(r1));
        let dd = if y < lo { lo - y } else { y - hi };
        Some(match dd {
            1 => 0x7d7663,
            2 => 0x8f8875,
            3 => 0xa19a86,
            4 => 0xb2ab97,
            5 => 0xc2bba7,
            _ => 0xcfc8b4,
        })
    }
}

/// The lock's face, 30 x 30: a nickel collar round a brushed plug, the key slot across the plug
/// at the angle `a`, nothing in it, and a dot at the end of the slot that points.
fn lock_face(a: f64) -> impl Fn(f64, f64) -> Option<u32> {
    move |x, y| {
        let (ux, uy) = (a.cos(), a.sin());
        // along the slot, and across it
        let (t, s) = (x * ux + y * uy, (x * uy - y * ux).abs());
        let d = x.hypot(y);
        // how far the surface faces the light, from the top left
        let l = -(x + y) / (d.max(1e-9) * std::f64::consts::SQRT_2);
        if d > 14.6 {
            return None;
        }
        Some(if d > 13.4 {
            BLACK
        } else if d > 10.6 {
            // the collar: a ring turned on a lathe, bright towards the light
            if l > 0.55 {
                0xfbf9f2
            } else if l > 0.0 {
                0xd6d2c6
            } else if l > -0.55 {
                0xa9a598
            } else {
                0x7d796d
            }
        } else if d > 9.6 {
            // the gap between the collar and the plug
            0x3b3933
        } else if t > -7.0 && t < 4.0 && s < 1.5 {
            // the key slot, empty: dark all the way in
            if s < 0.6 && t > -6.0 && t < 3.0 {
                BLACK
            } else {
                0x1b1a17
            }
        } else if t > 5.6 && t < 9.0 && s < (9.0 - t) * 0.6 {
            // the pointer: a small dark arrowhead at the pointing end, its tip near the plug's edge
            0x3b3933
        } else {
            // the plug's face, brushed: lit from the top left
            match x + y {
                f if f < -8.0 => 0xfdfcf8,
                f if f < -3.0 => 0xeceae0,
                f if f < 5.0 => 0xd9d6ca,
                _ => 0xbdb9ab,
            }
        })
    }
}

/// A rocker's cap in its colours: pressed in and its sunk end, the shaded edges, the upper half
/// and its two darker bands towards the crease, the lit edges, the lower half and its darker end.
type Cap = [u32; 9];
const CAP_LIGHT: Cap = [0xb2aea2, 0x9a968a, 0x8a8679, 0xeceae0, 0xdedbd0, 0xcbc7bb, 0xffffff, 0xf6f4ec, 0xe4e1d6];
const CAP_DARK: Cap = [0x161616, 0x0c0c0c, 0x0a0a0a, 0x2e2e2e, 0x262626, 0x1c1c1c, 0x626262, 0x3a3a3a, 0x2c2c2c];

/// Which half of a rocker is held: its upper (`Some(true)`), its lower, or neither.
fn held_half(held: Option<Target>, upper: Target, lower: Target) -> Option<bool> {
    held.and_then(|t| if t == upper { Some(true) } else if t == lower { Some(false) } else { None })
}

/// A rocker switch in `r`: one cap, split across its middle where it rocks, a raised pad above
/// the split and one below.  It rests level.  While a half is `held` the whole cap tilts: that
/// end goes down into the well's shadow, the other end comes up into the light, and the face
/// shades from the one to the other -- the split still showing across it.
fn rocker(cx: &Context, r: Rect, held: Option<bool>, c: &Cap) {
    let [pressed, sunk, shade, upper, upper_mid, upper_low, lit, lower, lower_end] = *c;
    let (bx, by, bw, bh) = r;
    fill(cx, r, BLACK);
    let (x, y, w, h) = (bx + 2.0, by + 2.0, bw - 4.0, bh - 4.0);
    let (half, mid) = (h / 2.0, by + bh / 2.0);
    match held {
        None => {
            // the upper pad slopes down to the split, away from the light: darker as it nears it
            fill(cx, (x, y, w, half), upper);
            fill(cx, (x, mid - 8.0, w, 4.0), upper_mid);
            fill(cx, (x, mid - 4.0, w, 4.0), upper_low);
            fill(cx, (x, y, w, 2.0), lit);
            // the lower pad rises from the split, towards the light: bright at it, shaded at its end
            fill(cx, (x, mid, w, half), lower);
            fill(cx, (x, y + h - 8.0, w, 6.0), lower_end);
            fill(cx, (x, y + h - 2.0, w, 2.0), shade);
            fill(cx, (x, y, 2.0, h), lit);
            fill(cx, (x + w - 2.0, y, 2.0, h), shade);
        }
        Some(up) => {
            // tilted: bands from the end that is down to the end that is up
            let bands = [sunk, pressed, upper_mid, upper, lower];
            let step = h / bands.len() as f64;
            for (i, colour) in bands.into_iter().enumerate() {
                let k = if up { i } else { bands.len() - 1 - i };
                let top = (y + step * k as f64).round();
                fill(cx, (x, top, w, (y + step * (k + 1) as f64).round() - top), colour);
            }
            fill(cx, (x, y, 2.0, h), shade);
            fill(cx, (x + w - 2.0, y, 2.0, h), shade);
            // the end that is down lies in the well's shadow; the end that is up catches the
            // light, and stands a pixel out over the well's edge
            let (down_y, up_y) = if up { (y, y + h - 3.0) } else { (y + h - 3.0, y) };
            fill(cx, (x, down_y, w, 3.0), BLACK);
            fill(cx, (x, up_y, w, 3.0), lit);
            let over = if up { by + bh - 2.0 } else { by };
            fill(cx, (bx + 1.0, over, bw - 2.0, 2.0), lit);
        }
    }
    // the split: a thin shadow, and the light catching the edge under it
    fill(cx, (x, mid - 1.0, w, 1.0), shade);
    fill(cx, (x, mid, w, 1.0), lit);
}

/// The panel, its top left at the context's origin.
pub fn draw(cx: &Context, v: &View) {
    // the unit's case, and the shadow it throws
    cx.rgba((0.0, 0.0, 0.0), 0.33);
    cx.rectangle(4.0, 4.0, UNIT_W, UNIT_H);
    cx.fill();
    bevelled(cx, (0.0, 0.0, UNIT_W, UNIT_H), CASE, Some(CASE_HI), Some(CASE_LO));

    // power: the button, its lamp, the two lamps under them
    ridged(cx, POWER_SUB, PLATE);
    // the switch is momentary: a half goes in only while it is held, and springs back
    rocker(cx, POWER_SWITCH, held_half(v.held, Target::PowerOn, Target::PowerOff), &CAP_LIGHT);
    // the two lamps under the switch, each under its name in two lines
    fill(cx, LEDS, PLATE_LO);
    for (i, (name, lit, colours)) in [(["Processor", "Active"], v.active, GREEN), (["System", "Attention"], v.attention, AMBER)].into_iter().enumerate() {
        let x = LEDS.0 + 10.0 + 100.0 * i as f64;
        for (row, line) in name.into_iter().enumerate() {
            text(cx, x, LEDS.1 + 14.0 + 13.0 * row as f64, line, LED_TEXT, (12.0, false), Set::Left);
        }
        lamp(cx, x, LEDS.1 + 35.0, lit || v.lamp_test, colours.0, colours.1);
    }
    // the switch's names, on a ground that runs to the right, the Power On lamp at its end
    fill(cx, POWER_NAMES, PLATE_LO);
    let (lx, ly) = (POWER_NAMES.0 + 10.0, POWER_NAMES.1 + 15.0);
    text(cx, lx, ly, "Power On", LED_TEXT, (12.0, false), Set::Left);
    lamp(cx, POWER_NAMES.0 + POWER_NAMES.2 - 10.0 - 16.0, ly - 9.0, v.power || v.lamp_test, GREEN.0, GREEN.1);
    text(cx, lx, ly + 17.0, "Delayed Off", LED_TEXT, (12.0, false), Set::Left);

    // the displays, the card of functions, the selector and the keylock
    ridged(cx, MAIN_SUB, PLATE);
    // a block of the names' dark ground left of Function and one right of Data carry the
    // displays' row out to the card's two edges; the plate shows between the two displays.
    // The three widths are in the real panel's proportions (about 3 : 2 : 2), and Function is
    // named from the row's left edge.
    text(cx, LEGEND_BOX.0, FUNCTION_WIN.1 - 4.0, "Function", INK, (11.0, false), Set::Left);
    text(cx, DATA_WIN.0, DATA_WIN.1 - 4.0, "Data", INK, (11.0, false), Set::Left);
    fill(cx, (LEGEND_BOX.0, FUNCTION_WIN.1, FUNCTION_WIN.0 - LEGEND_BOX.0, FUNCTION_WIN.3), PLATE_LO);
    let end = DATA_WIN.0 + DATA_WIN.2;
    fill(cx, (end, DATA_WIN.1, LEGEND_BOX.0 + LEGEND_BOX.2 - end, DATA_WIN.3), PLATE_LO);
    fill(cx, FUNCTION_WIN, BLACK);
    fill(cx, DATA_WIN, BLACK);
    // and the same ground parts Data's two halves, each keeping its black edge
    fill(cx, (DATA_WIN.0 + 2.0 + LCD_W + 2.0, DATA_WIN.1, 4.0, DATA_WIN.3), PLATE_LO);
    // Function's module is as wide as each of Data's: its two characters stand in its first cells
    lcd(cx, FUNCTION_WIN.0 + 2.0, FUNCTION_WIN.1 + 2.0, &v.function, v.lit, v.lamp_test);
    let data: Vec<char> = v.data.chars().chain(std::iter::repeat(' ')).take(8).collect();
    lcd(cx, DATA_WIN.0 + 2.0, DATA_WIN.1 + 2.0, &data[..4].iter().collect::<String>(), v.lit, v.lamp_test);
    lcd(cx, DATA_WIN.0 + 2.0 + LCD_W + 8.0, DATA_WIN.1 + 2.0, &data[4..].iter().collect::<String>(), v.lit, v.lamp_test);

    // the card of functions: a plain dark ground, as the other names have
    fill(cx, LEGEND_BOX, PLATE_LO);
    // as the real card lists them, in two columns: the heading over the left column's names,
    // and under Select IPL the note the card has there
    let (left, right) = (LEGEND_BOX.0 + 10.0, LEGEND_BOX.0 + 150.0);
    text(cx, left + 24.0, LEGEND_BOX.1 + 16.0, "Functions", LED_TEXT, (12.0, false), Set::Left);
    let rows = [
        (left, 0.0, "01", "Display Selected IPL"),
        (left, 1.0, "02", "Select IPL"),
        (left, 2.0, "", "A- IPL"),
        (left, 3.0, "03", "Start IPL"),
        (right, 0.0, "04", "Lamp Test"),
        (right, 1.0, "11", "System Reference Code"),
    ];
    for (x, row, number, what) in rows {
        let y = LEGEND_BOX.1 + 30.0 + 13.0 * row;
        text(cx, x, y, number, LED_TEXT, (10.0, false), Set::Left);
        text(cx, x + 24.0, y, what, LED_TEXT, (10.0, false), Set::Left);
    }

    // the selector and Enter, each named on a plain dark ground that runs from it towards the
    // keylock, nearly its own height: Select with a small triangle for each half of its
    // switch, up and down
    let right = KEYBOX.0 - 7.0;
    let lx = ROCKER.0 + ROCKER.2;
    // Select's ground has its top at Manual's, Enter's its bottom at Secure's; each control
    // is centred on its own
    let (top, high) = (KEYBOX.1, 41.0);
    fill(cx, (lx, top, right - lx, high), PLATE_LO);
    // an arrow over the name and one under it, up and down: a head and a tail
    for (up, tip, tail) in [(true, top + 3.0, top + 11.0), (false, top + high - 3.0, top + high - 11.0)] {
        let ax = lx + 14.0;
        let base = tip + if up { 4.0 } else { -4.0 };
        cx.new_path();
        cx.move_to(ax, tip);
        cx.line_to(ax + 4.0, base);
        cx.line_to(ax - 4.0, base);
        cx.close_path();
        cx.rgb(hex(LED_TEXT));
        cx.fill();
        fill(cx, (ax - 1.0, base.min(tail), 2.0, (base - tail).abs()), LED_TEXT);
    }
    text(cx, lx + 10.0, top + high / 2.0 + 4.0, "Select", LED_TEXT, (12.0, false), Set::Left);
    // the selector itself: the power switch's cap, in black
    rocker(cx, ROCKER, held_half(v.held, Target::Up, Target::Down), &CAP_DARK);
    // Enter's ground starts under the button, so it meets the button's round edge
    let ex = ENTER.0 + ENTER.2 / 2.0;
    fill(cx, (ex, KEYBOX.1 + KEYBOX.3 - 40.0, right - ex, 40.0), PLATE_LO);
    text(cx, lx + 10.0, ENTER.1 + ENTER.3 / 2.0 + 4.0, "Enter", LED_TEXT, (12.0, false), Set::Left);
    // the Enter button: a plain disc of the Power switch's off-white, with no shading, drawn as a true circle and not in
    // the art's pixels; one even grey while it is held, so that a press shows
    cx.new_path();
    cx.arc(ex, ENTER.1 + ENTER.3 / 2.0, 19.0, 0.0, std::f64::consts::TAU);
    cx.rgb(hex(if v.held == Some(Target::Enter) { 0xbdb9ad } else { 0xe4e1d6 }));
    cx.fill_preserve();
    cx.rgb(hex(BLACK));
    cx.line_width(2.0);
    cx.stroke();

    // the keylock: a dark square quartered by lines of the plate's colour, a position's name in each quarter, the
    // lock on the middle
    // no border round it, and the plate showing between the quarters: about a millimetre of it
    fill(cx, KEYBOX, PLATE_LO);
    fill(cx, (KEYBOX.0 + KEYBOX.2 / 2.0 - 2.0, KEYBOX.1, 4.0, KEYBOX.3), PLATE);
    fill(cx, (KEYBOX.0, KEYBOX.1 + KEYBOX.3 / 2.0 - 2.0, KEYBOX.2, 4.0), PLATE);
    for p in Position::ALL {
        let (right, low) = (matches!(p, Position::Normal | Position::Auto), matches!(p, Position::Auto | Position::Secure));
        // in its quarter's outer left corner: the top left of the upper two, the bottom left
        // of the lower two, each clear of the lock
        let x = if right { KEYBOX.0 + KEYBOX.2 / 2.0 + 2.0 } else { KEYBOX.0 } + 5.0;
        let y = if low { KEYBOX.1 + KEYBOX.3 - 8.0 } else { KEYBOX.1 + 15.0 };
        text(cx, x, y, p.label(), LED_TEXT, (11.0, false), Set::Left);
    }
    let angle = v.keylock.unwrap_or(Position::Manual).angle();
    smooth_sprite(cx, LOCK.0 - 30.0, LOCK.1 - 30.0, 30, 30, lock_face(angle));

    // the label: the machine's type, and its serial number where it has one; just wide enough
    // for them, and let into the case -- shaded along its top and left, lit along the others
    let lines = [format!("TYPE {MACHINE_TYPE}"), format!("S/N {}", v.serial.as_deref().unwrap_or(""))];
    let wide = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as f64;
    let (x, y, w, h) = (NAMEPLATE.0, NAMEPLATE.1, (16.0 + 7.0 * wide).min(NAMEPLATE.2), 36.0);
    fill(cx, (x, y, w, h), CASE_HI);
    fill(cx, (x, y, w - 2.0, h - 2.0), CASE_LO);
    fill(cx, (x + 2.0, y + 2.0, w - 4.0, h - 4.0), CASE);
    for (i, line) in lines.iter().enumerate() {
        text(cx, x + 8.0, y + 15.0 + 14.0 * i as f64, line, INK, (11.0, false), Set::Left);
    }

    // the unit emergency switch
    ridged(cx, EMERGENCY_SUB, PLATE);
    // the switch fills its side, without the black edge its art has; a ridge like the one round
    // the plate parts it from the side its name is on
    let art = emergency_switch(!v.emergency_off);
    sprite_sized(cx, (EMERGENCY.0, EMERGENCY.1), (20, 28), 3.0, art);
    let (rx, ry, rh) = (EMERGENCY.0 + EMERGENCY.2, EMERGENCY.1, EMERGENCY.3);
    fill(cx, (rx, ry, 4.0, rh), RIDGE.0);
    fill(cx, (rx, ry, 1.0, rh), RIDGE.1);
    fill(cx, (rx + 3.0, ry, 1.0, rh), RIDGE.2);
    let x = rx + 4.0 + 8.0;
    // its name in bold, starting level with the switch's top; what its two positions are under it
    for (i, (line, size, bold)) in [("Unit", 11.0, true), ("Emergency", 11.0, true), ("I  On", 10.0, false), ("O  Off", 10.0, false)].into_iter().enumerate() {
        // On beside where the paddle stands when on, Off down beside where it stands when off
        let y = match i {
            2 => EMERGENCY.1 + 48.0,
            3 => EMERGENCY.1 + EMERGENCY.3 - 8.0,
            _ => EMERGENCY.1 + 14.0 + 13.0 * i as f64,
        };
        text(cx, x, y, line, INK, (size, bold), Set::Left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_lands_on_what_is_drawn_there() {
        assert_eq!(target(140.0, 30.0), Some(Target::PowerOn));
        assert_eq!(target(140.0, 60.0), Some(Target::PowerOff));
        assert_eq!(target(40.0, 313.0), Some(Target::Up));
        assert_eq!(target(40.0, 338.0), Some(Target::Down));
        assert_eq!(target(40.0, 395.0), Some(Target::Enter));
        assert_eq!(target(200.0, 463.0), Some(Target::Emergency));
        // the lock in the middle of its plate, a position in each corner round it
        assert_eq!(target(258.0, 361.0), Some(Target::Lock));
        assert_eq!(target(196.0, 311.0), Some(Target::Position(Position::Manual)));
        assert_eq!(target(320.0, 311.0), Some(Target::Position(Position::Normal)));
        assert_eq!(target(320.0, 411.0), Some(Target::Position(Position::Auto)));
        assert_eq!(target(196.0, 411.0), Some(Target::Position(Position::Secure)));
        // the displays and the card of functions take no click
        assert_eq!(target(120.0, 192.0), None);
        assert_eq!(target(120.0, 262.0), None);
    }

    #[test]
    fn the_keylock_turns_on_or_to_a_position() {
        let mut l = Local::default();
        assert_eq!(l.press(Target::Lock, true), Some(Request::KeylockOn));
        assert_eq!(l.press(Target::Position(Position::Auto), false), Some(Request::Keylock(Position::Auto)));
        assert_eq!(Position::named("manual"), Some(Position::Manual));
        assert_eq!(Position::named("-"), None);
    }

    #[test]
    fn the_rocker_steps_the_function_and_enter_carries_it_out() {
        let mut l = Local::default();
        let show = |l: &Local| displays(true, l.showing, "C6004031", "12 00000001  13 ABCD0002", Some('b'), Some(Position::Normal));
        assert_eq!(show(&l), ("11".to_string(), "C6004031".to_string()));
        // down from the code's function: 10, its data blank until it is entered
        assert_eq!(l.press(Target::Down, true), None);
        assert_eq!(show(&l), ("10".to_string(), String::new()));
        assert_eq!(l.press(Target::Enter, true), Some(Request::Function(10)));
        // the number stays, and Enter asks again, until the machine posts a code
        assert_eq!(show(&l), ("10".to_string(), String::new()));
        assert_eq!(l.press(Target::Enter, true), Some(Request::Function(10)));
        l.posted();
        assert_eq!(l.showing, Showing::Posted);
        // 13: a word of the reference code, shown by the panel itself
        l.press(Target::Up, true);
        l.press(Target::Up, true);
        assert_eq!(l.press(Target::Enter, true), None);
        assert_eq!(show(&l), ("13".to_string(), "ABCD0002".to_string()));
        // a function with no word posted shows none
        l.showing = Showing::Entered(19);
        assert_eq!(show(&l), ("19".to_string(), String::new()));
        // round at either end
        l.showing = Showing::Selected(99);
        l.press(Target::Up, true);
        assert_eq!(l.showing, Showing::Selected(1));
        l.press(Target::Down, true);
        assert_eq!(l.showing, Showing::Selected(99));
    }

    #[test]
    fn functions_01_to_03_are_the_panels_own() {
        let mut l = Local { showing: Showing::Selected(1), ..Local::default() };
        let show = |l: &Local, ipl| displays(true, l.showing, "C6004031", "", Some(ipl), Some(Position::Manual));
        assert_eq!(l.press(Target::Enter, true), None);
        assert_eq!(show(&l, 'a'), ("01".to_string(), "A   M".to_string()));
        // 02: the rocker steps the IPL type, Enter ends the selection at 01's display
        l.press(Target::Up, true);
        assert_eq!(l.showing, Showing::Selected(2));
        assert_eq!(l.press(Target::Enter, true), None);
        assert_eq!(l.showing, Showing::SelectIpl);
        assert_eq!(l.press(Target::Up, true), Some(Request::IplType(true)));
        assert_eq!(l.press(Target::Down, true), Some(Request::IplType(false)));
        assert_eq!(show(&l, 'c'), ("02".to_string(), "C   M".to_string()));
        assert_eq!(l.press(Target::Enter, true), None);
        assert_eq!(l.showing, Showing::Entered(1));
        // 03 starts the IPL
        l.showing = Showing::Selected(3);
        assert_eq!(l.press(Target::Enter, true), Some(Request::StartIpl));
        assert_eq!(l.showing, Showing::Selected(3));
        // a new posting takes the displays back from a function the machine was sent, and
        // leaves a selection under way and the panel's own displays alone
        l.sent = false;
        for stays in [Showing::Selected(7), Showing::SelectIpl, Showing::Entered(1), Showing::Entered(14), Showing::LampTest] {
            l.showing = stays;
            l.posted();
            assert_eq!(l.showing, stays);
        }
        l.showing = Showing::Selected(20);
        assert_eq!(l.press(Target::Up, true), None);
        assert_eq!(l.press(Target::Enter, true), Some(Request::Function(21)));
        l.posted();
        assert_eq!(l.showing, Showing::Posted);
        // the power's loss takes them back whatever they show
        l.showing = Showing::Selected(7);
        l.dark();
        assert_eq!(l.showing, Showing::Posted);
    }

    #[test]
    fn with_no_keylock_function_02_steps_the_ipl_type_and_the_mode_together() {
        let mut l = Local { keyless: true, showing: Showing::Selected(2), ..Local::default() };
        assert_eq!(l.press(Target::Enter, true), None);
        assert_eq!(l.showing, Showing::SelectIpl);
        assert_eq!(displays_for(true, l.showing, "", "", Some('b'), Some(Position::Manual), true), ("02".to_string(), " B M".to_string()));
        // the rocker steps the pair, both ways
        assert_eq!(l.press(Target::Up, true), Some(Request::Selection(true)));
        assert_eq!(l.press(Target::Down, true), Some(Request::Selection(false)));
        assert_eq!(l.showing, Showing::SelectIpl);
        // one Enter takes the pair: the display goes back to 02
        assert_eq!(l.press(Target::Enter, true), None);
        assert_eq!(l.showing, Showing::Selected(2));
        assert_eq!(displays_for(true, l.showing, "", "", Some('b'), Some(Position::Manual), true), ("02".to_string(), String::new()));
        // the one power button: on from standby, off with the power on
        assert_eq!(l.press(Target::Power, false), Some(Request::PowerOn));
        assert_eq!(l.press(Target::Power, true), Some(Request::PowerOff));
    }

    #[test]
    fn without_power_the_selector_is_dead_and_the_button_powers_on() {
        let mut l = Local::default();
        assert_eq!(l.press(Target::Up, false), None);
        assert_eq!(l.press(Target::Enter, false), None);
        assert_eq!(l.showing, Showing::Posted);
        assert_eq!(displays(false, l.showing, "", "", Some('b'), Some(Position::Normal)), (String::new(), String::new()));
        // with the power on and no code posted the panel rests on 01, the IPL selected; 11
        // entered then shows that there is none
        assert_eq!(displays(true, l.showing, "", "", Some('b'), Some(Position::Normal)), ("01".to_string(), "B   N".to_string()));
        assert_eq!(displays(true, Showing::Entered(11), "", "", Some('b'), Some(Position::Normal)), ("11".to_string(), String::new()));
        // and the rocker steps from 01
        let mut idle = Local { no_code: true, ..Local::default() };
        idle.press(Target::Up, true);
        assert_eq!(idle.showing, Showing::Selected(2));
        assert_eq!(displays(true, Showing::Entered(11), "C6004031", "", Some('b'), Some(Position::Normal)), ("11".to_string(), "C6004031".to_string()));
        assert_eq!(l.press(Target::PowerOn, false), Some(Request::PowerOn));
        assert_eq!(l.press(Target::PowerOff, true), Some(Request::PowerOff));
        // the half the switch already rests on asks nothing
        assert_eq!(l.press(Target::PowerOn, true), None);
        assert_eq!(l.press(Target::PowerOff, false), None);
    }

    #[test]
    fn the_emergency_switch_cuts_the_power_and_kills_the_button() {
        let mut l = Local::default();
        assert_eq!(l.press(Target::Emergency, true), Some(Request::EmergencyOff));
        assert!(l.emergency_off);
        assert_eq!(l.press(Target::PowerOn, false), None);
        // back up: nothing is asked, the button lives again
        assert_eq!(l.press(Target::Emergency, false), None);
        assert!(!l.emergency_off);
        assert_eq!(l.press(Target::PowerOn, false), Some(Request::PowerOn));
        // thrown with the power already off: nothing to cut
        assert_eq!(l.press(Target::Emergency, false), None);
        assert!(l.emergency_off);
    }

    #[test]
    fn function_04_is_the_lamp_test_and_the_next_press_ends_it() {
        let mut l = Local { showing: Showing::Selected(4), ..Local::default() };
        assert_eq!(l.press(Target::Enter, true), None, "the panel's own: nothing is asked");
        assert_eq!(l.showing, Showing::LampTest);
        assert_eq!(displays(true, l.showing, "C6004031", "", Some('b'), None).0, "04");
        assert_eq!(l.press(Target::Enter, true), None);
        assert_eq!(l.showing, Showing::Posted);
        l.showing = Showing::LampTest;
        l.press(Target::Up, true);
        assert_eq!(l.showing, Showing::Selected(5));
        // every dot and every lamp is lit
        let Ok(mut img) = solstice_system::gtk::Image::new(WIDTH, HEIGHT) else { return };
        let view = View { power: true, lit: true, lamp_test: true, ..View::default() };
        img.draw(|cx| draw(cx, &view));
        let px = img.pixels();
        for cell in 0..4 {
            assert_eq!(px[(171 + 11) * WIDTH + 54 + 4 + cell * 18] & 0xff_ffff, 0x17220a, "cell {cell}");
        }
    }

    #[test]
    fn the_panel_draws_and_its_displays_follow_the_power() {
        let Ok(mut img) = solstice_system::gtk::Image::new(WIDTH, HEIGHT) else { return };
        let view = View { power: true, lit: true, active: true, function: "11".into(), data: "C6004031".into(), keylock: Some(Position::Normal), ..View::default() };
        img.draw(|cx| draw(cx, &view));
        let lit = img.pixels();
        let at = |p: &[u32], x: usize, y: usize| p[y * WIDTH + x] & 0xff_ffff;
        // the case, the lit glass between two dots, the Power On lamp
        assert_eq!(at(&lit, 6, 6), CASE);
        assert_eq!(at(&lit, 56, 172), 0xb6dc1c);
        // a dot of the "1" in the Function display is dark on the lit glass
        assert_eq!(at(&lit, 54 + 4 + 2 * 3, 171 + 11), 0x17220a);
        let dark = View { lit: false, power: false, ..view.clone() };
        img.draw(|cx| draw(cx, &dark));
        let unlit = img.pixels();
        assert_eq!(at(&unlit, 56, 172), 0x5d6a2c);
        assert_eq!(at(&unlit, 54 + 4 + 2 * 3, 171 + 11), 0x57632a);
        // the slot lies towards the position the keylock stands in: its pointer is at that end
        let dot = |p: Position| {
            let a = p.angle();
            ((LOCK.0 + 2.0 * 6.6 * a.cos()) as usize, (LOCK.1 + 2.0 * 6.6 * a.sin()) as usize)
        };
        let (x, y) = dot(Position::Normal);
        assert_eq!(at(&lit, x, y), 0x3b3933);
        let (x, y) = dot(Position::Secure);
        assert_ne!(at(&lit, x, y), 0x3b3933);
    }
}
