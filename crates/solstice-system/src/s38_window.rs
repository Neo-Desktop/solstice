//! The System/38's operator/service panel in the window: what `solstice panel DIR --window` and
//! `boot` draw when the wire carries the `s38` fact (`s38_panel`), in place of the AS/400's
//! glass.
//!
//! The picture is the 5381's panel as photographs show it, drawn as flat shapes with hard
//! bevels and black outlines ([`vector`]), smooth at any size: the status lights (Control Supply; Power,
//! Thermal, SCA and Machine Check), Run, I/O and Manual beside the sixteen condition
//! indicators, 0-7 above 8-15; the two sixteen-position rotary switches, each position's label
//! a printed band that runs in from the side and turns to meet the knob's rim where the pointer
//! aims; and the button cluster: Power On, Load, the Auto-IMPL switch, the Attention light,
//! Display Intensity, Alarm Volume, the CE key and the Power Key Lock.  The lights' meanings
//! and the controls are the Operator's Guide's (SC21-7735-03 chapter 1).
//!
//! On its own card ([`draw`]: `--png`, a snapshot's picture) the panel has under it the window's
//! last word (a request made, or refused) and the maintenance mode switch, which on the machine
//! is behind the front cover.  In the window ([`contents`], beside the console's screen) the
//! window prints its last word on the moulding itself, and the switch is in its menu bar.
//!
//! What a click does:
//!
//! * a rotary switch's knob turns it one position on (back with Shift or the secondary
//!   button); a position's label turns it to that position.  Each is the `switches` request.
//! * Power On is the `power on` request; it does nothing while the system has power or the
//!   Power Key Lock is locked (p.1-7).
//! * Load does nothing without the control supply (no run attached).  The settings that need
//!   only the control supply are the window's own (p.1-17 ff.):
//!   3/B Lamp Test lights every light; 3/8 Present Fault shows condition indicators 10-15 (no
//!   power fault is recorded, "all faults indicated"), 3/9 Previous Fault none, 3/A Cable
//!   Test all sixteen (every cable group seated), until a switch turns.  Every other setting
//!   wants the power on: 3/4 Force Power Off is the `power off` request, the rest the `load`
//!   request, which the machine refuses for a setting it does not model.  Load's backlight
//!   lights for 0.4 s.
//! * the maintenance mode switch is the `switches` request with `maintenance`.
//! * the Auto-IMPL switch is the `auto-impl` request, with the power on or off: the machine
//!   reads it when the power returns after an interruption (`power fail`), and the switch shows
//!   where the wire says it is.
//! * Display Intensity (the screen's phosphor), Alarm Volume (the display's bell at each turn)
//!   and the Power Key Lock are the window's own.
//! * the Attention light is the alarm feature's (p.1-3, p.2-3): it is on while the console's
//!   Attention indicator is, and the alarm sounds when that comes on, and when a write turns the
//!   console's own alarm on, as the Alarm Volume switch is set ([`Alarm`]).  The
//!   window has both from its console's connection, not from the panel's wire.
//!
//! Control Supply is on while a run is attached ("usually on even when system power is off",
//! p.1-3); the other lights only while the system has power.  Without the control supply
//! nothing is lit.

use std::f64::consts::PI;

use crate::gtk::{rgb24 as rgb, Context, Image, Unavailable};
use crate::panel_feed::S38Line;

mod vector;

/// The picture's size: the panel on its moulding, and the page's strip under it.
pub const WIDTH: usize = 752;
pub const HEIGHT: usize = 762;
/// The console's moulding, on the page.
const STAGE: (f64, f64, f64, f64) = (8.0, 8.0, 730.0, 720.0);
/// Where the panel's own coordinates start: inside the moulding and the face's border.
const PX: f64 = 30.0;
const PY: f64 = 30.0;
/// The panel's size, inside the face's border.
const PANEL_W: f64 = 686.0;
const PANEL_H: f64 = 676.0;
/// The page strip's text line, under the moulding.
const STRIP_Y: f64 = 750.0;

/// The page's Helvetica, as a browser finds it on Linux and Windows: Arial, or a face with its
/// metrics (Liberation Sans).
const FONT: &str = "Arial";

const PAGE: u32 = 0xd9d6ce;
/// The console's moulding (the cream stage) and the dark face set into it, as the web console
/// has them: `crate::window` lays the same two down to hold the screen and the panel together.
pub(crate) const STAGE_CREAM: u32 = 0xe4dfd2;
pub(crate) const STAGE_HI: u32 = 0xf6f2e8;
pub(crate) const STAGE_LO: u32 = 0xb3ad9c;
pub(crate) const FACE_DARK: u32 = 0x1b1b1d;
pub(crate) const FACE_LO: u32 = 0x333336;
pub(crate) const PAGE_FG: u32 = 0x2a2a28;
pub(crate) const PAGE_MUTED: u32 = 0x6b6a64;
const LABEL: u32 = 0xececec;
/// A note stays dark this many seconds, then fades to the muted ink.
const NOTE_BRIGHT: f64 = 4.0;

/// A lamp's lens colours: lit bright and shaded, unlit bright and shaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lens {
    Amber,
    Green,
    Red,
}

impl Lens {
    const fn colours(self) -> [u32; 4] {
        match self {
            Lens::Amber => [0xffc23a, 0xe08a10, 0x5c3a16, 0x3c2510],
            Lens::Green => [0x6cff6c, 0x20b020, 0x1f3d1f, 0x132613],
            Lens::Red => [0xff5a48, 0xc4180c, 0x4e1c18, 0x30100e],
        }
    }
}

// ---- the rotary switches ----------------------------------------------------------------------

/// A band's printing: dark, light blue-grey, or grey, flat on the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shade {
    Dark,
    Light,
    Grey,
}

impl Shade {
    pub(crate) const fn colour(self) -> u32 {
        match self {
            Shade::Dark => 0x4e4e52,
            Shade::Light => 0x8a94a8,
            Shade::Grey => 0x85868d,
        }
    }

    /// The red a warning's lettering is printed in on this band.
    const fn warning(self) -> u32 {
        match self {
            Shade::Dark => 0xff6a5a,
            Shade::Grey => 0x8c0f08,
            Shade::Light => 0xa8180e,
        }
    }
}

/// A position's label: the text, the band's printing, whether it is printed as a warning.
type Position = (&'static str, Shade, bool);

const D: Shade = Shade::Dark;
const L: Shade = Shade::Light;
const G: Shade = Shade::Grey;

/// The left switch's positions 0-8 down the left, then F-9 up the right (SC21-7735-03 p.1-8 ff.).
const LEFT_SWITCH: ([Position; 9], [Position; 7]) = (
    [
        ("0 Normal", D, false),
        ("1 Alt IMPL Abbr", D, false),
        ("2 Alt IMPL", D, false),
        ("3 Enable", G, false),
        ("4 IMPL Abbr", D, false),
        ("5 IMPL", D, false),
        ("6 CPU Stop", D, false),
        ("7 CPU Start", D, false),
        ("8 Save/Restore", D, false),
    ],
    [
        ("F Reset SCA", L, false),
        ("E", D, false),
        ("D Status Display", L, false),
        ("C CPU Request", L, false),
        ("B IOC1 Adr Stop", L, false),
        ("A IOC1 Insn Step", L, false),
        ("9 Dump MS", D, false),
    ],
);

/// The right switch's positions, as the left's.
const RIGHT_SWITCH: ([Position; 9], [Position; 7]) = (
    [
        ("0 Normal", D, false),
        ("1 Options", L, false),
        ("2 AIPL", D, false),
        ("3 Stop", L, false),
        ("4 Force Pwr Off", G, true),
        ("5 Routine Stop", L, false),
        ("6 Loop", L, false),
        ("7 Continue", L, false),
        ("8 Present Fault/Search", G, false),
    ],
    [
        ("F CPU Diag", L, false),
        ("E No Retry", L, false),
        ("D Console Diag", L, false),
        ("C", D, false),
        ("B Lamp Test", G, false),
        ("A Cable Test", G, false),
        ("9 Previous Fault", G, false),
    ],
);

/// A position's label on the panel: where its lettering goes (it is clipped to it, and a click
/// in it turns the switch there).
#[derive(Clone, Debug, PartialEq)]
pub struct Strip {
    pub position: u8,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub text: &'static str,
    pub shade: Shade,
    pub warn: bool,
}

/// One band: the rectangles it covers, in panel coordinates `[x0, y0, x1, y1)`.
#[derive(Clone, Debug)]
struct Band {
    shade: Shade,
    rects: Vec<[f64; 4]>,
    level: bool,
    right: bool,
}

/// A rotary switch as the panel draws it: its knob's centre and radius, the pointer's angle at
/// each position, the labels, and its bands as shapes.
#[derive(Clone, Debug)]
pub struct Rotary {
    pub number: u8,
    pub kx: f64,
    pub ky: f64,
    pub r: f64,
    pub angle: [f64; 16],
    pub strips: Vec<Strip>,
    /// The switch's number, large, a little above its top band.
    pub number_at: (f64, f64),
    /// The bands: each the rectangles it covers.
    shapes: Vec<Band>,
}

/// Rows between the bands, and half a band's height.
const ROW: f64 = 24.0;
const HB: f64 = 11.0;

impl Rotary {
    /// Switch `number` with its knob at (kx, ky), radius `r`: the left-hand positions' bands
    /// run in from `left_x`, the right-hand ones out to `right_end`.  16 positions 22.5 degrees
    /// apart, 0 straight up, 0-8 down the left, 9-F up the right; only the outer two at each
    /// end run straight in to the knob, the rest turn up or down to meet its rim; the bands
    /// nest, outermost at the top and bottom.
    fn new(number: u8, kx: f64, ky: f64, r: f64, positions: &([Position; 9], [Position; 7]), left_x: f64, right_end: f64) -> Rotary {
        // RW: half a turn's width, set so the turns of 1, 0 and F (and 7, 8, 9) sit 2px apart
        let (rw, out) = (10.8, r + 10.0);
        let mut angle = [0.0; 16];
        let mut bands: Vec<Band> = Vec::new();
        let mut strips = Vec::new();
        let mut band = |i: usize, yc: f64, a: f64, (text, shade, warn): Position, right: bool| {
            angle[i] = a;
            // the risers stand just outside the rim
            let (rx, ry) = (kx + out * a.cos(), ky + r * a.sin());
            let level = (ry - yc).abs() <= 12.0;
            // straight bands run in under the knob's rim
            let inner = if level { kx } else { rx + if right { -rw } else { rw } };
            let mut rects = vec![if right { [inner, yc - HB, right_end, yc + HB] } else { [left_x, yc - HB, inner, yc + HB] }];
            if !level {
                rects.push([rx - rw, (yc - HB).min(ky), rx + rw, (yc + HB).max(ky)]);
            }
            bands.push(Band { shade, rects, level, right });
            // the right-hand labels share one column
            let tx = if right { kx + r + 8.0 } else { left_x };
            let tw = if right { right_end - tx } else { (if level { kx - r - 6.0 } else { rx - rw }) - left_x };
            strips.push(Strip { position: i as u8, x: tx, y: yc - HB, w: tw, h: 2.0 * HB, text, shade, warn });
        };
        let rad = |d: f64| d * PI / 180.0;
        for (i, p) in positions.0.iter().enumerate() {
            band(i, ky + (i as f64 - 4.0) * ROW, rad(-90.0 - i as f64 * 22.5), *p, false);
        }
        for (j, p) in positions.1.iter().enumerate() {
            let i = 15 - j;
            band(i, ky + (12.0 - i as f64) * ROW, rad(67.5 - (i as f64 - 9.0) * 22.5), *p, true);
        }
        // a straight band stops short of a turn on its side
        for b in 0..bands.len() {
            if !bands[b].level {
                continue;
            }
            for o in 0..bands.len() {
                if bands[o].rects.len() < 2 || bands[o].right != bands[b].right {
                    continue;
                }
                let (s, t) = (bands[b].rects[0], bands[o].rects[1]);
                if t[1] >= s[3] || t[3] <= s[1] {
                    continue;
                }
                if bands[b].right {
                    bands[b].rects[0][0] = s[0].max(t[2] + 2.0);
                } else {
                    bands[b].rects[0][2] = s[2].min(t[0] - 2.0);
                }
            }
        }
        strips.sort_by_key(|s| s.position);
        Rotary { number, kx, ky, r, angle, strips, number_at: (left_x + 2.0, ky - 4.0 * ROW - HB - 25.0), shapes: bands }
    }

    /// The knob's square, where a click turns it.
    fn knob_box(&self) -> [f64; 4] {
        [self.kx - self.r - 6.0, self.ky - self.r - 6.0, 2.0 * self.r + 12.0, 2.0 * self.r + 12.0]
    }
}

/// The two rotary switches, as the panel places them.
pub fn rotaries() -> [Rotary; 2] {
    [Rotary::new(1, 172.0, 344.0, 52.0, &LEFT_SWITCH, 22.0, 330.0), Rotary::new(2, 505.0, 344.0, 52.0, &RIGHT_SWITCH, 355.0, 668.0)]
}

// ---- the panel's places -----------------------------------------------------------------------

/// A light on the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Light {
    ControlSupply,
    PowerCheck,
    ThermalCheck,
    ScaCheck,
    MachineCheck,
    Run,
    Io,
    Manual,
    /// Condition indicator 0-15; 0 is the code's high-order bit.
    Indicator(u8),
}

/// Where each light is (its centre, in panel coordinates) and its lens.
pub fn lights() -> Vec<(Light, f64, f64, Lens)> {
    let mut v = vec![(Light::ControlSupply, 45.0, 58.0, Lens::Green)];
    for (i, l) in [Light::PowerCheck, Light::ThermalCheck, Light::ScaCheck, Light::MachineCheck].into_iter().enumerate() {
        v.push((l, 280.0 + i as f64 * 80.0, 58.0, Lens::Red));
    }
    for i in 0..16u8 {
        v.push((Light::Indicator(i), indicator_x(i), if i < 8 { 118.0 } else { 178.0 }, Lens::Amber));
    }
    for (l, x) in [(Light::Run, 40.0), (Light::Io, 105.0), (Light::Manual, 170.0)] {
        v.push((l, x, 178.0, Lens::Amber));
    }
    v
}

/// The condition indicators' columns: in fours, a gap between the groups.
fn indicator_x(i: u8) -> f64 {
    let c = f64::from(i % 8);
    238.0 + c * 40.0 + if i % 8 > 3 { 2.0 } else { 0.0 }
}

/// What a click on the picture lands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A rotary switch's knob (0 left, 1 right).
    Knob(usize),
    /// A position's label: the switch, the position.
    Position(usize, u8),
    PowerOn,
    Load,
    AutoImpl,
    Intensity,
    Volume,
    PowerKeyLock,
    Maintenance,
}

/// The buttons of the cluster: their top left; each is 78 x 68.
const POWER_ON: (f64, f64) = (22.0, 486.0);
const LOAD: (f64, f64) = (137.0, 486.0);
const AUTO_IMPL: (f64, f64) = (22.0, 588.0);
const ATTENTION: (f64, f64) = (137.0, 588.0);
const BUTTON: (f64, f64) = (78.0, 68.0);
const INTENSITY: (f64, f64) = (378.0, 506.0);
const VOLUME: (f64, f64) = (488.0, 506.0);
const SMALL_KNOB: f64 = 44.0;
const POWER_KEY_LOCK: (f64, f64, f64) = (457.0, 585.0, 80.0);
/// The maintenance mode switch, on the page under the panel: its box, in picture coordinates.
const MAINTENANCE: [f64; 4] = [WIDTH as f64 - 196.0, STRIP_Y - 14.0, 188.0, 20.0];

fn inside(x: f64, y: f64, [bx, by, bw, bh]: [f64; 4]) -> bool {
    x >= bx && x < bx + bw && y >= by && y < by + bh
}

/// What (x, y), in picture coordinates, lands on: the topmost of what the panel draws there.
pub fn target(rot: &[Rotary; 2], x: f64, y: f64) -> Option<Target> {
    if inside(x, y, MAINTENANCE) {
        return Some(Target::Maintenance);
    }
    let (x, y) = (x - PX, y - PY);
    if !(0.0..PANEL_W).contains(&x) || !(0.0..PANEL_H).contains(&y) {
        return None;
    }
    let boxed = |(bx, by): (f64, f64), (w, h): (f64, f64)| inside(x, y, [bx, by, w, h]);
    // Attention is a lamp, not a button (Operator's Guide p.1-4), so it is not a click target
    for (k, t) in [(POWER_ON, Target::PowerOn), (LOAD, Target::Load), (AUTO_IMPL, Target::AutoImpl)] {
        if boxed(k, BUTTON) {
            return Some(t);
        }
    }
    if boxed(INTENSITY, (SMALL_KNOB, SMALL_KNOB)) {
        return Some(Target::Intensity);
    }
    if boxed(VOLUME, (SMALL_KNOB, SMALL_KNOB)) {
        return Some(Target::Volume);
    }
    if boxed((POWER_KEY_LOCK.0, POWER_KEY_LOCK.1), (POWER_KEY_LOCK.2, POWER_KEY_LOCK.2)) {
        return Some(Target::PowerKeyLock);
    }
    // the knobs lie over their labels
    for (n, r) in rot.iter().enumerate() {
        if inside(x, y, r.knob_box()) {
            return Some(Target::Knob(n));
        }
    }
    for (n, r) in rot.iter().enumerate() {
        if let Some(s) = r.strips.iter().find(|s| inside(x, y, [s.x, s.y, s.w, s.h])) {
            return Some(Target::Position(n, s.position));
        }
    }
    None
}

// ---- the window's own state -------------------------------------------------------------------

/// What Load's control-supply-only settings put on the lights until a switch turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Test {
    /// 3/B Lamp Test: every light.
    Lamp,
    /// 3/8, 3/9, 3/A: the condition indicators show these bits; the rest as they are.
    Indicators(u16),
}

/// The Alarm Volume control, as the window has it: a switch of three positions for how the
/// console's alarm sounds, the display's bell being of one loudness.  The console tells its
/// client that the alarm is on or off, and what that sounds like is the client's.  Turned fully
/// counterclockwise the real control makes the alarm inaudible (SC21-7735-03 p.1-6); the real
/// console's alarm sounds until the operator answers the message, a 5251's buzzes briefly
/// (p.11-8): the other two positions are those.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Alarm {
    /// Fully counterclockwise: no sound.
    Off,
    /// One sound each time the system turns the alarm on.
    #[default]
    Once,
    /// A sound each [`ALARM_REPEAT`] seconds while the alarm is on, until the system turns it off.
    Continuous,
}

impl Alarm {
    const ALL: [Alarm; 3] = [Alarm::Off, Alarm::Once, Alarm::Continuous];

    /// The next position clockwise (`back`: counterclockwise), round.
    fn turned(self, back: bool) -> Alarm {
        Alarm::ALL[(self as usize + if back { 2 } else { 1 }) % 3]
    }

    /// The knob's pointer at this position.
    fn angle(self) -> f64 {
        [SMALL_ANGLES[0], SMALL_ANGLES[2], SMALL_ANGLES[4]][self as usize]
    }
}

/// Seconds between the alarm's sounds while it is on, at [`Alarm::Continuous`].
pub const ALARM_REPEAT: f64 = 1.0;

/// What the panel keeps that the machine does not: the settings that are the window's own, the
/// lamp test, Load's backlight, the switch a click has asked to turn until the wire says it
/// turned, the button the mouse holds down.
#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    /// Display Intensity: 0-4.
    pub intensity: usize,
    /// The Alarm Volume switch, and when the alarm next sounds while it is on.
    pub alarm: Alarm,
    pub alarm_next: f64,
    pub power_key_locked: bool,
    /// The Auto-IMPL switch's position asked for, and when: shown until the wire has it, or a
    /// few seconds.
    pub asked_auto_impl: Option<(bool, f64)>,
    pub test: Option<Test>,
    /// Load's backlight is on until this wall-clock time.
    pub load_lit_until: f64,
    /// A switch's position asked for, and when: shown until the wire has it, or a few seconds.
    pub asked: [Option<(u8, f64)>; 2],
    /// What the mouse went down on, and whether it was to turn back (Shift, or the secondary
    /// button): a click acts when the button comes up.
    pub held: Option<Target>,
    pub back: bool,
    /// The display's bell is wanted (an Alarm Volume turn, the console's alarm).
    pub bell: bool,
    /// The console's Attention indicator is on: the alarm feature's Attention light follows it.
    pub attention: bool,
    /// The system's power as last seen: a change ends a test.
    pub power_seen: Option<bool>,
    /// The folder the last diskette or magazine was loaded from: the next dialog opens there.
    pub diskette_dir: Option<std::path::PathBuf>,
    /// What the last click the window answered itself did (a test, its own controls, a press
    /// that does nothing): the window's note, as a request's is (the status line shows it).
    pub said: Option<String>,
}

impl Default for Local {
    fn default() -> Local {
        Local {
            intensity: 3,
            alarm: Alarm::default(),
            alarm_next: 0.0,
            power_key_locked: false,
            asked_auto_impl: None,
            test: None,
            load_lit_until: 0.0,
            asked: [None, None],
            held: None,
            back: false,
            bell: false,
            attention: false,
            power_seen: None,
            diskette_dir: None,
            said: None,
        }
    }
}

/// Seconds a switch asked for is shown before the wire must have it.
const ASKED_SECONDS: f64 = 3.0;
/// Seconds Load's backlight stays on after a press.
const LOAD_LIT_SECONDS: f64 = 0.4;

impl Local {
    /// The positions the switches show: the one asked for while it is fresh, else the wire's.
    pub fn positions(&self, line: Option<&S38Line>, wall: f64) -> [u8; 2] {
        let wire = [line.map_or(0, |l| l.left), line.map_or(0, |l| l.right)];
        let mut at = wire;
        for (n, asked) in self.asked.iter().enumerate() {
            if let Some((p, when)) = asked {
                if wall - when < ASKED_SECONDS {
                    at[n] = *p;
                }
            }
        }
        at
    }

    /// The position the Auto-IMPL switch shows: the one asked for while it is fresh, else the
    /// wire's (off before the wire has said).
    pub fn auto_impl(&self, line: Option<&S38Line>, wall: f64) -> bool {
        match self.asked_auto_impl {
            Some((on, when)) if wall - when < ASKED_SECONDS => on,
            _ => line.is_some_and(|l| l.auto_impl),
        }
    }

    /// Whether the alarm sounds now, as the Alarm Volume switch is set: the console's alarm
    /// `came_on` since this was last asked, and is `on`.
    pub fn alarm_sounds(&mut self, came_on: bool, on: bool, wall: f64) -> bool {
        match self.alarm {
            Alarm::Off => false,
            Alarm::Once => came_on,
            Alarm::Continuous if on && (came_on || wall >= self.alarm_next) => {
                self.alarm_next = wall + ALARM_REPEAT;
                true
            }
            Alarm::Continuous => false,
        }
    }

    /// An ask the wire has not taken within [`ASKED_SECONDS`] is dropped: the switch shows the
    /// wire's position again, and a test Load started on the asked position ends, as its lights
    /// would show a position the machine never took.  The window calls this every tick; a click
    /// and a refusal call it first, so they see only the asks still pending.
    pub fn expire(&mut self, wall: f64) {
        let mut dropped = false;
        for asked in &mut self.asked {
            if asked.is_some_and(|(_, when)| wall - when >= ASKED_SECONDS) {
                *asked = None;
                dropped = true;
            }
        }
        if dropped {
            self.test = None;
        }
        if self.asked_auto_impl.is_some_and(|(_, when)| wall - when >= ASKED_SECONDS) {
            self.asked_auto_impl = None;
        }
    }

    /// The machine refused a request: no switch is shown where it was asked any more (a refusal
    /// of another request finds none pending), and a test Load started on switches the machine
    /// never took ends: its lights would show positions the wire does not.
    pub fn refused(&mut self, wall: f64) {
        self.expire(wall);
        if self.asked.iter().any(Option::is_some) {
            self.test = None;
        }
        self.asked = [None, None];
        self.asked_auto_impl = None;
    }

    /// The wire's latest panel: a switch it shows where it was asked is no longer pending, and a
    /// change of the system's power ends a test.
    pub fn seen(&mut self, line: &S38Line) {
        for (n, wire) in [line.left, line.right].into_iter().enumerate() {
            if matches!(self.asked[n], Some((p, _)) if p == wire) {
                self.asked[n] = None;
            }
        }
        if matches!(self.asked_auto_impl, Some((on, _)) if on == line.auto_impl) {
            self.asked_auto_impl = None;
        }
        if self.power_seen.is_some_and(|p| p != line.power) {
            self.test = None;
        }
        self.power_seen = Some(line.power);
    }
}

/// What a click asks of the machine; the window sends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Switches { left: Option<u8>, right: Option<u8>, maintenance: Option<bool> },
    Load,
    PowerOn,
    PowerOff,
    AutoImpl(bool),
}

/// A click the window answers itself: what it did, for the window's note, and nothing to ask.
fn say(local: &mut Local, what: &str) -> Option<Request> {
    local.said = Some(what.to_string());
    None
}

/// A click on `t` (`back`: Shift or the secondary button), with the panel as the wire last
/// showed it: what changes in `local`, and what to ask of the machine, if anything.
pub fn click(local: &mut Local, line: Option<&S38Line>, t: Target, back: bool, wall: f64) -> Option<Request> {
    local.expire(wall);
    let power = line.is_some_and(|l| l.power);
    let at = local.positions(line, wall);
    let turn = |local: &mut Local, n: usize, p: u8| {
        // turning a switch ends a lamp test or a fault display
        local.test = None;
        local.asked[n] = Some((p, wall));
        Some(if n == 0 { Request::Switches { left: Some(p), right: None, maintenance: None } } else { Request::Switches { left: None, right: Some(p), maintenance: None } })
    };
    match t {
        Target::Knob(n) => turn(local, n, (at[n] + if back { 15 } else { 1 }) % 16),
        Target::Position(n, p) => turn(local, n, p),
        // ignored while the power is on, and while the Power Key Lock is locked (p.1-7)
        Target::PowerOn if line.is_none() => say(local, "Power On: no run is attached (no control supply)"),
        Target::PowerOn if power => say(local, "Power On: ignored, the system's power is on (Load performs the switches' function)"),
        Target::PowerOn if local.power_key_locked => say(local, "Power On: ignored, the Power Key Lock is locked"),
        Target::PowerOn => Some(Request::PowerOn),
        // nothing works without the control supply: no run has said what the panel is
        Target::Load if line.is_none() => say(local, "Load: no run is attached (no control supply)"),
        Target::Load => match (at[0], at[1]) {
            // Lamp Test, Present and Previous Fault, Cable Test need only the control supply
            (3, 0xB) => {
                local.test = Some(Test::Lamp);
                say(local, "Load, 3/B Lamp Test: every light on until a rotary switch is turned")
            }
            (3, 8) => {
                local.test = Some(Test::Indicators(0x003F));
                say(local, "Load, 3/8 Present Fault/Search: no power fault recorded, condition indicators 10-15 on (all faults shown)")
            }
            (3, 9) => {
                local.test = Some(Test::Indicators(0x0000));
                say(local, "Load, 3/9 Previous Fault: no power fault recorded, no condition indicator on")
            }
            (3, 0xA) => {
                local.test = Some(Test::Indicators(0xFFFF));
                say(local, "Load, 3/A Cable Test: every cable group seated, all sixteen condition indicators on")
            }
            // everything else wants the power on
            _ if !power => say(local, "Load: ignored, the system's power is off (Power On starts the IMPL the rotary switches select)"),
            (3, 4) => {
                local.load_lit_until = wall + LOAD_LIT_SECONDS;
                Some(Request::PowerOff)
            }
            _ => {
                local.load_lit_until = wall + LOAD_LIT_SECONDS;
                Some(Request::Load)
            }
        },
        // the switch is the machine's, which takes it with the power on or off; with no run
        // attached there is no machine to tell
        Target::AutoImpl if line.is_none() => say(local, "Auto-IMPL switch: no run is attached"),
        Target::AutoImpl => {
            let on = !local.auto_impl(line, wall);
            local.asked_auto_impl = Some((on, wall));
            Some(Request::AutoImpl(on))
        }
        Target::Intensity => {
            local.intensity = (local.intensity + if back { 4 } else { 1 }) % 5;
            let n = local.intensity + 1;
            say(local, &format!("Display Intensity: {n} of 5"))
        }
        Target::Volume => {
            local.alarm = local.alarm.turned(back);
            // the turn is heard, but for the turn to off
            local.bell = local.alarm != Alarm::Off;
            local.alarm_next = wall + ALARM_REPEAT;
            let how = match local.alarm {
                Alarm::Off => "off",
                Alarm::Once => "once, as the alarm comes on",
                Alarm::Continuous => "once a second while the alarm is on",
            };
            say(local, &format!("Alarm Volume: {how}"))
        }
        Target::PowerKeyLock => {
            local.power_key_locked = !local.power_key_locked;
            say(local, if local.power_key_locked { "Power Key Lock: locked (Power On is ignored)" } else { "Power Key Lock: unlocked" })
        }
        Target::Maintenance => line.map(|l| Request::Switches { left: None, right: None, maintenance: Some(!l.maintenance) }),
    }
}

// ---- the picture ------------------------------------------------------------------------------

/// What the picture is drawn from, made once: the two rotary switches' geometry.  Everything is
/// drawn as paths ([`vector`]), smooth at any size the window is given.
pub struct Art {
    pub rotaries: [Rotary; 2],
}

/// The small knobs' pointer at each of their five settings.
const SMALL_ANGLES: [f64; 5] = [-2.4, -1.6, -0.8, 0.0, 0.8];

impl Art {
    pub fn new() -> Result<Art, Unavailable> {
        Ok(Art { rotaries: rotaries() })
    }
}

/// Everything the S/38 picture is drawn from.
pub struct View<'a> {
    /// The panel as the wire last carried it (`None`: not yet).
    pub line: Option<&'a S38Line>,
    /// A run is attached and has not ended: the control supply is on.
    pub supply: bool,
    pub local: &'a Local,
    /// The window's last word, and whether it is fresh.
    pub note: &'a str,
    pub note_bright: bool,
    pub wall: f64,
}

/// A box with a border and inset bevels, as the page's CSS draws one: `border` wide in
/// `edge`, `bg` inside, `tl` deep along the top and left inside it and `br` along the bottom and
/// right (the top and left over them where they meet).
#[allow(clippy::too_many_arguments)]
pub(crate) fn bevelled(cx: &Context, x: f64, y: f64, w: f64, h: f64, border: f64, edge: u32, bg: u32, tl: (f64, u32), br: (f64, u32)) {
    cx.rgb(rgb(edge));
    cx.rectangle(x, y, w, h);
    cx.fill();
    let (x, y, w, h) = (x + border, y + border, w - 2.0 * border, h - 2.0 * border);
    cx.rgb(rgb(bg));
    cx.rectangle(x, y, w, h);
    cx.fill();
    if br.0 > 0.0 {
        cx.rgb(rgb(br.1));
        cx.rectangle(x + w - br.0, y, br.0, h);
        cx.rectangle(x, y + h - br.0, w, br.0);
        cx.fill();
    }
    if tl.0 > 0.0 {
        cx.rgb(rgb(tl.1));
        cx.rectangle(x, y, tl.0, h);
        cx.rectangle(x, y, w, tl.0);
        cx.fill();
    }
}

/// Lines of text, each centred on `x` (or from it), the first line's box at `top`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn label(cx: &Context, x: f64, top: f64, lines: &[&str], size: f64, bold: bool, ink: u32, centred: bool) {
    spaced(cx, x, top, lines, size, size * 1.15, bold, ink, centred);
}

/// Lines of text `lh` apart, each centred on `x` (or from it), the first line's box at `top`.
#[allow(clippy::too_many_arguments)]
fn spaced(cx: &Context, x: f64, top: f64, lines: &[&str], size: f64, lh: f64, bold: bool, ink: u32, centred: bool) {
    cx.font(FONT, bold, size);
    cx.rgb(rgb(ink));
    for (i, l) in lines.iter().enumerate() {
        let dx = if centred { cx.text_advance(l) / 2.0 } else { 0.0 };
        cx.move_to(x - dx, top + (lh - size) / 2.0 + size * 0.78 + i as f64 * lh);
        cx.show_text(l);
    }
}

/// A soft halo round a lit button: the page's `0 0 14px` glow, its colour at two-thirds
/// strength, falling away over 14 pixels.
fn halo(cx: &Context, x: f64, y: f64, w: f64, h: f64, c: u32) {
    cx.line_width(1.0);
    for k in 1..=14 {
        let e = k as f64 - 0.5;
        let fall = 1.0 - e / 14.0;
        cx.rgba(rgb(c), 0.667 * 0.5 * fall * fall);
        rounded(cx, x - e, y - e, w + 2.0 * e, h + 2.0 * e, e.min(7.0));
        cx.stroke();
    }
}

/// A cluster button's face colours: fill, lit edge, shaded edge, lettering.
struct Face {
    c: u32,
    hi: u32,
    lo: u32,
    t: u32,
}

fn button(cx: &Context, (x, y): (f64, f64), text: &[&str], face: Face, glow: Option<u32>, held: bool) {
    let (x, y) = (PX + x, PY + y);
    if let Some(g) = glow {
        halo(cx, x, y, BUTTON.0, BUTTON.1, g);
    }
    // pressed, the button's top and left are in shadow and its lettering moves in
    let (tl, br) = if held { ((4.0, face.lo), (0.0, 0)) } else { ((4.0, face.hi), (4.0, face.lo)) };
    bevelled(cx, x, y, BUTTON.0, BUTTON.1, 2.0, 0, face.c, tl, br);
    // the lettering from the left padding, centred in the height the padding leaves (a
    // button centres its content)
    let (left, top, bottom) = if held { (10.0, 10.0, 6.0) } else { (9.0, 8.0, 8.0) };
    let room = BUTTON.1 - 4.0 - top - bottom;
    let lh = 12.0 * 1.15;
    label(cx, x + 2.0 + left, y + 2.0 + top + (room - lh * text.len() as f64) / 2.0, text, 12.0, false, face.t, false);
}

/// The picture, `WIDTH` x `HEIGHT`.
pub fn draw(cx: &Context, art: &Art, v: &View) {
    // the page, the console's moulding with its shadow, the face -- the panel as its own card
    cx.rgb(rgb(PAGE));
    cx.paint();
    let (sx, sy, sw, sh) = STAGE;
    cx.rgba((0.0, 0.0, 0.0), 0.33);
    cx.rectangle(sx + 6.0, sy + 6.0, sw, sh);
    cx.fill();
    bevelled(cx, sx, sy, sw, sh, 2.0, 0, STAGE_CREAM, (4.0, 0xf6f2e8), (4.0, 0xb3ad9c));
    bevelled(cx, PX - 2.0, PY - 2.0, PANEL_W + 4.0, PANEL_H + 4.0, 2.0, 0, FACE_DARK, (2.0, 0), (2.0, 0x333336));
    contents(cx, art, v);
    strip(cx, v);
}

/// The panel's contents -- the status lights, the rotary switches and the button cluster -- drawn
/// from (`PX`, `PY`) onto whatever moulding and face the caller has already laid down: the panel's
/// own card ([`draw`]), or the console's shared moulding, where the screen sits on the same face
/// to the panel's left (`crate::window`).  The page strip is [`strip`], drawn apart.
pub(crate) fn contents(cx: &Context, art: &Art, v: &View) {
    let local = v.local;
    // the lettering as the font draws it, not fitted to the pixel grid: the picture is scaled to
    // the window, and a letter fitted at one size loses a bar or gains a step at another
    cx.unhinted();
    // nothing is lit without the control supply: the last line a run that has ended left on the
    // wire still says the system has power, and the lamp test needs the supply too
    let power = v.supply && v.line.is_some_and(|l| l.power);
    let at = local.positions(v.line, v.wall);
    let test = local.test;
    let lamp_test = v.supply && test == Some(Test::Lamp);
    // the rotary switches' bands, under everything else
    for r in &art.rotaries {
        vector::bands(cx, PX, PY, r);
    }
    // the lights and their labels
    let lab = |x: f64, y: f64, lines: &[&str]| label(cx, PX + x, PY + y, lines, 11.0, false, LABEL, true);
    lab(45.0, 8.0, &["Control", "Supply"]);
    for (i, t) in ["Power", "Thermal", "SCA", "Machine"].iter().enumerate() {
        lab(280.0 + i as f64 * 80.0, 8.0, &[t, "Check"]);
    }
    for i in 0..16u8 {
        let y = if i < 8 { 118.0 } else { 178.0 };
        label(cx, PX + indicator_x(i), PY + y - 34.0, &[&i.to_string()], 10.0, false, LABEL, true);
    }
    cx.rgb(rgb(0xe8e8e8));
    // the group separator, centred in the gap between indicators 3 and 4 (centres 358 and 400,
    // so the midpoint is 379) and likewise 11 and 12
    for y in [103.0, 163.0] {
        cx.rectangle(PX + 378.0, PY + y, 2.0, 30.0);
    }
    cx.fill();
    for (t, x) in [("Run", 40.0), ("I/O", 105.0), ("Manual", 170.0)] {
        lab(x, 144.0, &[t]);
    }
    let line = v.line;
    let checks: Vec<&str> = line.map(|l| l.checks.split(',').collect()).unwrap_or_default();
    for (light, x, y, lens) in lights() {
        let wire = line.is_some_and(|l| match light {
            Light::ControlSupply => false,
            Light::PowerCheck => checks.contains(&"power"),
            Light::ThermalCheck => checks.contains(&"thermal"),
            Light::ScaCheck => checks.contains(&"sca"),
            Light::MachineCheck => checks.contains(&"machine"),
            Light::Run => l.run,
            Light::Io => l.io,
            Light::Manual => l.manual,
            Light::Indicator(i) => (l.indicator >> (15 - i)) & 1 != 0,
        });
        let mut on = if light == Light::ControlSupply { v.supply } else { lamp_test || (power && wire) };
        // a fault or cable display needs the control supply, as the lamp test does
        if let (true, Some(Test::Indicators(bits)), Light::Indicator(i)) = (v.supply, test, light) {
            on = (bits >> (15 - i)) & 1 != 0;
        }
        vector::lamp(cx, PX + x, PY + y, lens, on);
    }
    // the rotary switches: the labels' lettering, the knobs, the numbers
    for (n, r) in art.rotaries.iter().enumerate() {
        for s in &r.strips {
            if s.w <= 0.0 {
                continue;
            }
            cx.save();
            cx.rectangle(PX + s.x, PY + s.y, s.w, s.h);
            cx.clip();
            cx.font(FONT, false, 11.0);
            cx.rgb(rgb(if s.warn { s.shade.warning() } else { 0xf6f6f6 }));
            cx.move_to(PX + s.x + 7.0, PY + s.y + s.h / 2.0 + 4.0);
            cx.show_text(s.text);
            cx.restore();
        }
        vector::flush_knob(cx, PX + r.kx, PY + r.ky, r.r / 2.0, 4.6, 8.0, r.angle[usize::from(at[n] & 15)]);
        label(cx, PX + r.number_at.0, PY + r.number_at.1, &[&r.number.to_string()], 17.0, true, 0xf2f2f2, false);
    }
    // the button cluster
    // the cluster is level with the rest of the face: only a fine cutout round it, its corners a
    // little rounded, marks it as a section of its own (Commons, S38 II.jpg)
    cutout(cx, PX + 6.0, PY + 466.0, 668.0, 204.0, 7.0);
    let held = |t: Target| local.held == Some(t);
    let power_lit = power || lamp_test;
    let power_face = if power_lit { Face { c: 0xfff6cf, hi: 0xfffdf0, lo: 0xd8c890, t: 0x3a3a38 } } else { Face { c: 0xcfcfca, hi: 0xefefec, lo: 0x97978f, t: 0x3a3a38 } };
    button(cx, POWER_ON, &["Power On"], power_face, power_lit.then_some(0xfff2b0), held(Target::PowerOn));
    let load_lit = v.wall < local.load_lit_until || lamp_test;
    let load_face = if load_lit { Face { c: 0x6ff6e8, hi: 0xc8fff8, lo: 0x28b0a4, t: 0x0a3c38 } } else { Face { c: 0x17a69a, hi: 0x62d8ce, lo: 0x0a6c64, t: 0xeafffc } };
    button(cx, LOAD, &["Load"], load_face, load_lit.then_some(0x6ff6e8), held(Target::Load));
    // two inert grey switches sit beside Load and Attention on the real machine: raised grey
    // caps, no lettering and nothing behind them (no click target)
    for (x, y) in [(252.0, 486.0), (252.0, 588.0)] {
        bevelled(cx, PX + x, PY + y, BUTTON.0, BUTTON.1, 2.0, 0, 0xcfcfca, (4.0, 0xefefec), (4.0, 0x97978f));
    }
    // the Auto-IMPL switch (Operator's Guide p.1-5): "Auto IMPL" labels the up position at the
    // top, "Off" the down one at the foot, clearly apart; a tall slot on the right holds the
    // lever beside whichever position is set -- up (Auto-IMPL) when on, down (Off) when off
    {
        let (x, y) = (PX + AUTO_IMPL.0, PY + AUTO_IMPL.1);
        // the Auto-IMPL switch sits on the black bezel itself (System/38 Equipment and Programs
        // cover): the plate is the bezel's own colour, outlined by an inset cutout (shadow at the
        // top-left, a light catch at the lower-right) so it reads as flush, not protruding
        bevelled(cx, x, y, BUTTON.0, BUTTON.1, 2.0, 0, 0x1b1b1d, (2.0, 0x0c0c0d), (2.0, 0x2c2c30));
        let lx = x + 10.0;
        let lh = 11.0 * 1.2;
        spaced(cx, lx, y + 8.0, &["Auto", "IMPL"], 11.0, lh, false, 0xe4e4e4, false);
        spaced(cx, lx, y + 44.0, &["Off"], 11.0, lh, false, 0xe4e4e4, false);
        // a bat-handle toggle in a rounded well, right of the labels (SC21-7735-03 p.1-4's drawing)
        vector::bat_switch(cx, x + 56.0, y + BUTTON.1 / 2.0, local.auto_impl(v.line, v.wall));
    }
    let attention_lit = lamp_test || (power && local.attention);
    // the Attention cap is a solid golden-yellow (System/38 Equipment and Programs cover), lit
    // brighter under a lamp test
    let attention_face = if attention_lit { Face { c: 0xffc23a, hi: 0xffe08a, lo: 0xc88a10, t: 0x3a2808 } } else { Face { c: 0xd9a81e, hi: 0xf2c84a, lo: 0xa67e12, t: 0x3a2a06 } };
    button(cx, ATTENTION, &["Attention"], attention_face, attention_lit.then_some(0xffc23a), false);
    lab(400.0, 478.0, &["Display", "Intensity"]);
    vector::knob(cx, PX + INTENSITY.0 + 22.0, PY + INTENSITY.1 + 22.0, 9.0, 2.6, 0.0, SMALL_ANGLES[local.intensity % 5]);
    // Alarm Volume's cutout hangs from the cluster's own: its sides run up to meet that line
    cx.save();
    cx.rectangle(PX + 450.0, PY + 466.0, 120.0, 110.0);
    cx.clip();
    cutout(cx, PX + 458.0, PY + 452.0, 104.0, 113.0, 5.0);
    cx.restore();
    lab(510.0, 478.0, &["Alarm", "Volume"]);
    vector::knob(cx, PX + VOLUME.0 + 22.0, PY + VOLUME.1 + 22.0, 9.0, 2.6, 0.0, local.alarm.angle());
    vector::ce_lock(cx, PX + 400.0, PY + 622.0);
    vector::power_lock(cx, PX + POWER_KEY_LOCK.0 + 40.0, PY + POWER_KEY_LOCK.1 + 40.0, local.power_key_locked);
    // neither the CE key lock nor the Power Key Lock carries a label on a real machine
}

/// The page strip beneath the panel: the window's last word (a request made or refused) and the
/// maintenance mode switch.  Apart from [`contents`] so the console can keep it at the foot of the
/// shared moulding while the panel sits centred on the face.
pub(crate) fn strip(cx: &Context, v: &View) {
    let line = v.line;
    cx.save();
    cx.rectangle(STAGE.0, STRIP_Y - 14.0, MAINTENANCE[0] - STAGE.0 - 12.0, 20.0);
    cx.clip();
    label(cx, STAGE.0 + 2.0, STRIP_Y - 11.0, &[v.note], 11.0, false, if v.note_bright { PAGE_FG } else { PAGE_MUTED }, false);
    cx.restore();
    let [mx, my, mw, mh] = MAINTENANCE;
    let maint = line.map(|l| l.maintenance);
    label(cx, mx, my + 3.0, &["Maintenance mode"], 11.0, false, if maint.is_some() { PAGE_FG } else { PAGE_MUTED }, false);
    let (tx, tw) = (mx + mw - 56.0, 56.0);
    bevelled(cx, tx, my, tw, mh, 2.0, 0, 0xcfcfca, (2.0, 0xefefec), (2.0, 0x97978f));
    let word = match maint {
        Some(true) => "ON",
        Some(false) => "OFF",
        None => "--",
    };
    label(cx, tx + tw / 2.0, my + 3.0, &[word], 11.0, true, if maint == Some(true) { 0xa8180e } else { 0x3a3a38 }, true);
}

/// A fine cutout in the face round a box with rounded corners: a dark line, and beside it to
/// the lower right the cut's far edge catching the light.
fn cutout(cx: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cx.new_path();
    rounded(cx, x + 1.2, y + 1.2, w, h, r);
    cx.rgb(rgb(0x34343a));
    cx.line_width(1.2);
    cx.stroke();
    cx.new_path();
    rounded(cx, x, y, w, h, r);
    cx.rgb(rgb(0x040405));
    cx.line_width(1.8);
    cx.stroke();
}

pub(crate) fn rounded(cx: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cx.new_sub_path();
    cx.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cx.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cx.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cx.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cx.close_path();
}

/// A box whose left-hand corners are rounded on `rl` and its right-hand corners on `rr`.
pub(crate) fn rounded_sides(cx: &Context, x: f64, y: f64, w: f64, h: f64, rl: f64, rr: f64) {
    cx.new_sub_path();
    cx.arc(x + w - rr, y + rr, rr, -PI / 2.0, 0.0);
    cx.arc(x + w - rr, y + h - rr, rr, 0.0, PI / 2.0);
    cx.arc(x + rl, y + h - rl, rl, PI / 2.0, PI);
    cx.arc(x + rl, y + rl, rl, PI, 3.0 * PI / 2.0);
    cx.close_path();
}

/// The picture in memory.
pub fn image(art: &Art, v: &View) -> Result<Image, Unavailable> {
    let mut img = Image::new(WIDTH, HEIGHT)?;
    img.draw(|cx| draw(cx, art, v));
    Ok(img)
}

/// Whether the note is still fresh at `wall`.
pub fn note_bright(note_wall: f64, wall: f64) -> bool {
    wall - note_wall < NOTE_BRIGHT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(power: bool) -> S38Line {
        S38Line { left: 5, right: 0, maintenance: false, auto_impl: false, power, checks: "machine".into(), indicator: 0x0821, manual: true, run: false, io: false }
    }

    #[test]
    fn each_switch_has_sixteen_labelled_positions_round_its_knob() {
        for r in rotaries() {
            let at: Vec<u8> = r.strips.iter().map(|s| s.position).collect();
            assert_eq!(at, (0..16).collect::<Vec<u8>>());
            // 0 straight up, 4 to the left, 12 to the right, 22.5 degrees apart
            assert!((r.angle[0] + PI / 2.0).abs() < 1e-9 && (r.angle[4] + PI).abs() < 1e-9);
            assert!((r.angle[12] - 0.0).abs() < 1e-9, "{}", r.angle[12]);
            assert!(r.strips[0].text.starts_with("0 ") && r.strips[15].text.starts_with('F'));
            // every position has its band, and the band holds its label
            assert_eq!(r.shapes.len(), 16);
            let within = |x: f64, y: f64| r.shapes.iter().any(|b| b.rects.iter().any(|&[x0, y0, x1, y1]| x >= x0 && x < x1 && y >= y0 && y < y1));
            assert!(within(r.strips[0].x + 4.0, r.strips[0].y + 11.0), "the 0 Normal band");
            assert!(!within(r.kx, r.ky - 5.0 * ROW), "nothing above the top band");
        }
        assert_eq!(rotaries()[1].strips[4].text, "4 Force Pwr Off");
        assert!(rotaries()[1].strips[4].warn);
    }

    /// The console's alarm as the Alarm Volume switch has it sound: not at all, once as it
    /// comes on, or again and again until the system turns it off.
    #[test]
    fn the_alarm_sounds_as_its_switch_is_set() {
        let mut l = Local { alarm: Alarm::Off, ..Local::default() };
        assert!(!l.alarm_sounds(true, true, 10.0) && !l.alarm_sounds(false, true, 20.0));
        l.alarm = Alarm::Once;
        assert!(l.alarm_sounds(true, true, 10.0), "as it comes on");
        assert!(!l.alarm_sounds(false, true, 10.5) && !l.alarm_sounds(false, true, 99.0), "and not again while it is on");
        assert!(!l.alarm_sounds(false, false, 100.0));
        l.alarm = Alarm::Continuous;
        assert!(l.alarm_sounds(true, true, 200.0), "as it comes on");
        assert!(!l.alarm_sounds(false, true, 200.5), "not within the interval");
        assert!(l.alarm_sounds(false, true, 200.0 + ALARM_REPEAT), "again while it is on");
        assert!(!l.alarm_sounds(false, true, 200.1 + ALARM_REPEAT));
        assert!(l.alarm_sounds(false, true, 200.0 + 2.0 * ALARM_REPEAT));
        assert!(!l.alarm_sounds(false, false, 300.0), "the system turned it off");
        // turned to continuous while the alarm is on: the turn's own sound, then the alarm's
        let mut l = Local::default();
        click(&mut l, None, Target::Volume, false, 400.0);
        assert!(l.alarm == Alarm::Continuous && l.bell);
        assert!(!l.alarm_sounds(false, true, 400.2));
        assert!(l.alarm_sounds(false, true, 400.0 + ALARM_REPEAT));
    }

    #[test]
    fn a_click_lands_on_what_is_drawn_there() {
        let rot = rotaries();
        let on = |x: f64, y: f64| target(&rot, PX + x, PY + y);
        assert_eq!(on(172.0, 344.0), Some(Target::Knob(0)));
        assert_eq!(on(505.0, 344.0), Some(Target::Knob(1)));
        // a label beside the knob, and the one under the knob's square is the knob's
        assert_eq!(on(40.0, 344.0 - 4.0 * 24.0), Some(Target::Position(0, 0)));
        assert_eq!(on(40.0, 344.0 + 4.0 * 24.0), Some(Target::Position(0, 8)));
        assert_eq!(on(600.0, 344.0 - 3.0 * 24.0), Some(Target::Position(1, 15)));
        assert_eq!(on(30.0, 500.0), Some(Target::PowerOn));
        assert_eq!(on(150.0, 500.0), Some(Target::Load));
        assert_eq!(on(30.0, 600.0), Some(Target::AutoImpl));
        assert_eq!(on(400.0, 528.0), Some(Target::Intensity));
        assert_eq!(on(510.0, 528.0), Some(Target::Volume));
        assert_eq!(on(497.0, 625.0), Some(Target::PowerKeyLock));
        assert_eq!(on(300.0, 600.0), None, "a reserved position");
        assert_eq!(target(&rot, MAINTENANCE[0] + 5.0, MAINTENANCE[1] + 5.0), Some(Target::Maintenance));
        assert_eq!(target(&rot, 2.0, 2.0), None, "the page");
    }

    #[test]
    fn the_switches_turn_and_load_acts_as_the_operators_guide_says() {
        let mut local = Local::default();
        let on = line(true);
        // the knob turns one on, back with Shift, round at either end
        assert_eq!(click(&mut local, Some(&on), Target::Knob(0), false, 10.0), Some(Request::Switches { left: Some(6), right: None, maintenance: None }));
        assert_eq!(local.positions(Some(&on), 10.5), [6, 0], "shown where asked until the wire has it");
        assert_eq!(local.positions(Some(&on), 14.0), [5, 0], "the wire's again once the ask is stale");
        assert_eq!(click(&mut local, Some(&on), Target::Knob(1), true, 20.0), Some(Request::Switches { left: None, right: Some(15), maintenance: None }));
        local.seen(&S38Line { right: 15, ..line(true) });
        assert_eq!(local.asked[1], None, "the wire has it");
        // a refused turn goes back at once
        click(&mut local, Some(&on), Target::Knob(0), false, 25.0);
        assert_eq!(local.positions(Some(&on), 25.1), [6, 0]);
        local.refused(25.15);
        assert_eq!(local.positions(Some(&on), 25.2), [5, 0]);
        // a label turns the switch to it; Load at 3/B is the lamp test, until a switch turns
        click(&mut local, Some(&on), Target::Position(0, 3), false, 30.0);
        click(&mut local, Some(&on), Target::Position(1, 0xB), false, 30.0);
        assert_eq!(click(&mut local, Some(&on), Target::Load, false, 30.1), None);
        assert_eq!(local.test, Some(Test::Lamp));
        assert!(local.said.take().is_some_and(|n| n.contains("Lamp Test")), "the window says what it did itself");
        click(&mut local, Some(&on), Target::Position(1, 8), false, 31.0);
        assert_eq!(local.test, None);
        assert_eq!(click(&mut local, Some(&on), Target::Load, false, 31.1), None);
        assert_eq!(local.test, Some(Test::Indicators(0x003F)), "Present Fault");
        // 3/4 Force Power Off: the power removed; with the power off, Load does nothing
        click(&mut local, Some(&on), Target::Position(1, 4), false, 32.0);
        assert_eq!(click(&mut local, Some(&on), Target::Load, false, 32.1), Some(Request::PowerOff));
        assert!(local.load_lit_until > 32.1);
        let off = S38Line { left: 3, right: 4, ..line(false) };
        assert_eq!(click(&mut local, Some(&off), Target::Load, false, 40.0), None);
        assert!(local.said.take().is_some_and(|n| n.contains("power is off")), "and why a press did nothing");
        // 5/0: the IMPL, asked of the machine
        let mut fresh = Local::default();
        // with no run attached Load does nothing, the lamp test included
        click(&mut fresh, None, Target::Position(0, 3), false, 0.1);
        click(&mut fresh, None, Target::Position(1, 0xB), false, 0.1);
        assert_eq!(click(&mut fresh, None, Target::Load, false, 0.2), None);
        assert_eq!(fresh.test, None, "no control supply: no lamp test");
        let mut fresh = Local::default();
        assert_eq!(click(&mut fresh, Some(&on), Target::Load, false, 1.0), Some(Request::Load));
        // Power On: only with the power off and the Power Key Lock unlocked
        assert_eq!(click(&mut fresh, Some(&on), Target::PowerOn, false, 1.0), None);
        assert_eq!(click(&mut fresh, Some(&off), Target::PowerOn, false, 1.0), Some(Request::PowerOn));
        click(&mut fresh, Some(&off), Target::PowerKeyLock, false, 1.0);
        assert_eq!(click(&mut fresh, Some(&off), Target::PowerOn, false, 1.0), None);
        // the window's own: Display Intensity round five settings
        click(&mut fresh, None, Target::Intensity, false, 1.0);
        assert_eq!(fresh.intensity, 4);
        click(&mut fresh, None, Target::Intensity, false, 1.0);
        assert_eq!(fresh.intensity, 0);
        // the Alarm Volume switch round its three: once (as it comes), continuous, off; a turn
        // is heard, but for the turn to off
        assert_eq!(fresh.alarm, Alarm::Once);
        click(&mut fresh, None, Target::Volume, false, 1.0);
        assert!(fresh.alarm == Alarm::Continuous && std::mem::take(&mut fresh.bell));
        click(&mut fresh, None, Target::Volume, false, 1.0);
        assert!(fresh.alarm == Alarm::Off && !fresh.bell);
        click(&mut fresh, None, Target::Volume, true, 1.0);
        assert!(fresh.alarm == Alarm::Continuous && std::mem::take(&mut fresh.bell), "back from off");
        click(&mut fresh, None, Target::Volume, true, 1.0);
        assert_eq!(fresh.alarm, Alarm::Once);
        assert!(Alarm::Off.angle() < Alarm::Once.angle() && Alarm::Once.angle() < Alarm::Continuous.angle(), "off is fully counterclockwise");
        // the maintenance mode switch: the other position, once the wire has said where it is
        assert_eq!(click(&mut fresh, None, Target::Maintenance, false, 1.0), None);
        assert_eq!(click(&mut fresh, Some(&on), Target::Maintenance, false, 1.0), Some(Request::Switches { left: None, right: None, maintenance: Some(true) }));
    }

    /// The Auto-IMPL switch is the machine's: a click asks for the other position, with the power
    /// on or off, the switch shows it until the wire says, and goes back if the machine refuses.
    #[test]
    fn the_auto_impl_switch_is_the_machines() {
        let mut local = Local::default();
        assert_eq!(click(&mut local, None, Target::AutoImpl, false, 1.0), None, "no run attached: no machine to tell");
        assert!(!local.auto_impl(None, 1.0));
        let off = line(false);
        assert!(!local.auto_impl(Some(&off), 1.0), "the wire's: off");
        assert_eq!(click(&mut local, Some(&off), Target::AutoImpl, false, 2.0), Some(Request::AutoImpl(true)), "with the power off too");
        assert!(local.auto_impl(Some(&off), 2.5), "shown where asked until the wire has it");
        assert!(!local.auto_impl(Some(&off), 2.0 + ASKED_SECONDS), "the wire's again once the ask is stale");
        let on = S38Line { auto_impl: true, ..line(true) };
        local.seen(&on);
        assert_eq!(local.asked_auto_impl, None, "the wire has it");
        assert!(local.auto_impl(Some(&on), 3.0));
        assert_eq!(click(&mut local, Some(&on), Target::AutoImpl, false, 4.0), Some(Request::AutoImpl(false)));
        assert!(!local.auto_impl(Some(&on), 4.1));
        local.refused(4.15);
        assert!(local.auto_impl(Some(&on), 4.2), "a refused turn goes back at once");
    }

    #[test]
    fn a_test_started_on_refused_switches_ends_with_the_refusal() {
        let mut local = Local::default();
        let on = line(true);
        click(&mut local, Some(&on), Target::Position(0, 3), false, 1.0);
        click(&mut local, Some(&on), Target::Position(1, 0xB), false, 1.1);
        click(&mut local, Some(&on), Target::Load, false, 1.2);
        assert_eq!(local.test, Some(Test::Lamp), "Load on the positions asked");
        local.refused(1.3);
        assert_eq!(local.test, None, "the machine never took 3/B: no Lamp Test");
        // a refusal of another request leaves a test on switches the wire shows
        let at = S38Line { left: 3, right: 0xB, ..line(true) };
        click(&mut local, Some(&at), Target::Load, false, 2.0);
        assert_eq!(local.test, Some(Test::Lamp));
        click(&mut local, Some(&at), Target::AutoImpl, false, 2.1);
        local.refused(2.2);
        assert_eq!(local.test, Some(Test::Lamp), "the switches were the wire's");
    }

    #[test]
    fn an_ask_the_wire_never_takes_expires_and_ends_a_test_started_on_it() {
        // a turn the machine neither takes nor refuses: once stale, a later refusal of something
        // else does not end a test on the wire's own positions
        let mut local = Local::default();
        let at = S38Line { left: 3, right: 0xB, ..line(true) };
        click(&mut local, Some(&at), Target::Position(0, 5), false, 1.0);
        local.expire(1.0 + ASKED_SECONDS);
        assert_eq!(local.asked, [None, None], "dropped once stale");
        click(&mut local, Some(&at), Target::Load, false, 5.0);
        assert_eq!(local.test, Some(Test::Lamp), "Load on the wire's 3/B");
        click(&mut local, Some(&at), Target::AutoImpl, false, 5.1);
        local.refused(5.2);
        assert_eq!(local.test, Some(Test::Lamp), "the refusal was of Auto-IMPL, the test on the wire's positions");
        // a test Load started on asked positions the machine never takes ends when the ask goes stale
        let mut local = Local::default();
        let on = line(true);
        click(&mut local, Some(&on), Target::Position(0, 3), false, 10.0);
        click(&mut local, Some(&on), Target::Position(1, 0xB), false, 10.1);
        click(&mut local, Some(&on), Target::Load, false, 10.2);
        assert_eq!(local.test, Some(Test::Lamp));
        local.expire(10.5);
        assert_eq!(local.test, Some(Test::Lamp), "still pending");
        local.expire(10.0 + ASKED_SECONDS);
        assert_eq!(local.test, None, "the machine never took 3/B: the Lamp Test ends");
    }

    fn frame(v: &View) -> Option<(Image, Vec<u32>)> {
        let art = match Art::new() {
            Ok(a) => a,
            Err(e) => {
                eprintln!("skipped: {e}");
                return None;
            }
        };
        // the art is paths, made without cairo; the picture is cairo's, and a host without it
        // (the CI's runner) has no picture to look at
        let img = match image(&art, v) {
            Ok(i) => i,
            Err(e) => {
                eprintln!("skipped: {e}");
                return None;
            }
        };
        let px = img.pixels();
        Some((img, px))
    }

    /// The colour of a lamp's lens, read at its lit side.
    fn lens(px: &[u32], x: f64, y: f64) -> u32 {
        px[(PY + y + 3.0) as usize * WIDTH + (PX + x + 3.0) as usize] & 0xff_ffff
    }

    #[test]
    fn the_lights_show_the_wire_and_the_tests() {
        let (on, local) = (line(true), Local::default());
        let v = View { line: Some(&on), supply: true, local: &local, note: "", note_bright: false, wall: 0.0 };
        let Some((img, px)) = frame(&v) else { return };
        assert_eq!((img.width(), img.height()), (WIDTH, HEIGHT));
        assert!(px.iter().all(|p| p >> 24 == 0xff), "opaque everywhere");
        let (amber, amber_off) = (0xffc23a, 0x5c3a16);
        assert_eq!(lens(&px, 45.0, 58.0), 0x6cff6c, "Control Supply");
        assert_eq!(lens(&px, 520.0, 58.0), 0xff5a48, "Machine Check");
        assert_eq!(lens(&px, 280.0, 58.0), 0x4e1c18, "Power Check dark");
        assert_eq!((lens(&px, 170.0, 178.0), lens(&px, 40.0, 178.0)), (amber, amber_off), "Manual on, Run off");
        // 0821: indicators 4, 10, 15
        let lit: Vec<u8> = (0..16).filter(|&i| lens(&px, indicator_x(i), if i < 8 { 118.0 } else { 178.0 }) == amber).collect();
        assert_eq!(lit, [4, 10, 15]);
        // the lamp test lights them all; Cable Test all sixteen indicators; no power, none
        let test = Local { test: Some(Test::Lamp), ..Local::default() };
        let (_, px) = frame(&View { local: &test, ..v }).unwrap();
        assert!((0..16).all(|i| lens(&px, indicator_x(i), if i < 8 { 118.0 } else { 178.0 }) == amber));
        assert_eq!(lens(&px, 280.0, 58.0), 0xff5a48);
        let off = line(false);
        let (_, px) = frame(&View { line: Some(&off), supply: true, ..v }).unwrap();
        assert_eq!((lens(&px, 520.0, 58.0), lens(&px, 45.0, 58.0)), (0x4e1c18, 0x6cff6c), "only Control Supply without power");
        let (_, px) = frame(&View { supply: false, ..v }).unwrap();
        assert_eq!(lens(&px, 45.0, 58.0), 0x1f3d1f, "no run: no control supply");
        // the alarm feature's Attention light: on with the console's indicator, while the system has power
        let cap = |px: &[u32]| px[(PY + ATTENTION.1 + 50.0) as usize * WIDTH + (PX + ATTENTION.0 + 60.0) as usize] & 0xff_ffff;
        let waiting = Local { attention: true, ..Local::default() };
        let (_, lit) = frame(&View { local: &waiting, ..v }).unwrap();
        assert_eq!((cap(&px), cap(&lit)), (0xd9a81e, 0xffc23a), "the cap dull, then lit");
        let (_, dark) = frame(&View { local: &waiting, line: Some(&off), ..v }).unwrap();
        assert_eq!(cap(&dark), 0xd9a81e, "not without the system's power");
        // a cable test left up when the run ends: nothing is lit without the control supply
        let cable = Local { test: Some(Test::Indicators(0xFFFF)), ..Local::default() };
        let (_, px) = frame(&View { local: &cable, ..v }).unwrap();
        assert!((0..16).all(|i| lens(&px, indicator_x(i), if i < 8 { 118.0 } else { 178.0 }) == amber), "Cable Test: all sixteen");
        let (_, px) = frame(&View { local: &cable, supply: false, ..v }).unwrap();
        assert!((0..16).all(|i| lens(&px, indicator_x(i), if i < 8 { 118.0 } else { 178.0 }) == amber_off), "and none once the run has ended");
    }

    #[test]
    fn the_knob_points_at_its_position() {
        let local = Local::default();
        let at = |p: u8| {
            let l = S38Line { left: p, ..line(true) };
            let (_, px) = frame(&View { line: Some(&l), supply: true, local: &local, note: "", note_bright: false, wall: 0.0 })?;
            // the pointer's white tip, 22 pixels out from the centre along the position's angle
            let a = rotaries()[0].angle[usize::from(p)];
            let (x, y) = (PX + 172.0 + 44.0 * a.cos(), PY + 344.0 + 44.0 * a.sin());
            Some(px[y as usize * WIDTH + x as usize] & 0xff_ffff)
        };
        let Some(up) = at(0) else { return };
        assert_eq!(up, 0xf2eee4, "{up:06x}");
        assert_eq!(at(5), Some(0xf2eee4));
    }
}
