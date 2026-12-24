//! The 9401-150's control panel, in the style of the 9404's ([`control_panel`]): pixel art of
//! two-pixel pixels, black outlines, hard edges, after a photograph of a real one.
//!
//! On the unit's charcoal case, a grey band across its top carries
//!
//! * the Function/Data display: one row of eight 5 x 7 dot-matrix characters on yellow-green
//!   glass, each over its cursor row: the function's number in the first two cells and its data
//!   against the right edge, or a reference code alone in all eight;
//! * the increment and decrement buttons, round and black, each under its arrow;
//! * the Enter button, blue;
//! * the card of functions: 01 Display Selected IPL, 02 Select IPL, 03 Start IPL, 04 Lamp Test,
//!   11 System Ref. Code.
//!
//! Under the band, on the case: the machine's label, the System Attention lamp over its
//! lightning flash (amber), the Processor Active lamp over its stairs (green), the power button --
//! a square white push button in a black bezel -- and its Power On lamp (green) over the power
//! symbol.
//!
//! The 150 has no keylock: the mode an IPL runs in is chosen with function 02, together with
//! the IPL type, the rocker stepping through the eight pairs (`A N` ... `D M`); the machine's
//! own keylock, Manual or Normal, stands for the mode.  The selector's logic is
//! [`control_panel::Local`]'s, with `keyless` set.

use solstice_system::gtk::Context;

use crate::control_panel::{bevelled, fill, glass, hex, smooth_sprite, text, within, Rect, Set, Target, AMBER, BLACK, GREEN};

/// The unit's own size.
pub const UNIT_WIDTH: usize = 747;
pub const UNIT_HEIGHT: usize = 304;
const UNIT_W: f64 = UNIT_WIDTH as f64;
const UNIT_H: f64 = UNIT_HEIGHT as f64;

// ---- the palette ----------------------------------------------------------------------------

const CASE: u32 = 0x262628;
const CASE_HI: u32 = 0x3e3e41;
const CASE_LO: u32 = 0x131314;
const BAND: u32 = 0x4b4c50;
/// The band's lettering and the case's symbols.
const INK: u32 = 0xd8d9db;
const LABEL: u32 = 0xbebdb6;
const LABEL_INK: u32 = 0x2c2c2a;
/// The label is typed: each line centred, in a fixed-pitch face.
const LABEL_FONT: &str = "DejaVu Sans Mono";

// ---- where everything is --------------------------------------------------------------------

/// The grey band across the top, as far in from the case's left and right edges: the display's
/// bezel as far from its left edge as the bezel is from the up button's ring (55 pixels).
const BAND_R: Rect = (14.0, 12.0, 719.0, 142.0);
/// The display's black surround, and the glass inside it.
const BEZEL: Rect = (69.0, 50.0, 194.0, 92.0);
const GLASS: Rect = (87.0, 68.0, 158.0, 56.0);
/// Characters on the glass.
const CELLS: usize = 8;
/// The buttons: their centres, and the radius of their black rings.
const UP: (f64, f64) = (343.0, 100.0);
const DOWN: (f64, f64) = (421.0, 100.0);
const ENTER: (f64, f64) = (513.0, 100.0);
const RING: f64 = 24.0;
/// The card of functions: the heading's left, the numbers' left.
const CARD_X: f64 = 611.0;
const NUMBER_X: f64 = 587.0;
/// The lamps, each over its symbol: System Attention centred under the up button, Processor
/// Active under the down button, and Power On beside the power button.
const ATTENTION: Rect = (UP.0 - 14.0, 183.0, 28.0, 12.0);
const ACTIVE: Rect = (DOWN.0 - 14.0, 183.0, 28.0, 12.0);
const POWER_LAMP: Rect = (682.0, 183.0, 28.0, 12.0);
/// The power button's bezel, its middle under the card's numbers, and the button in it.
const POWER_BEZEL: Rect = (536.0, 172.0, 116.0, 116.0);
const POWER_CAP: Rect = (551.0, 187.0, 86.0, 86.0);
/// The power symbol: its centre (under the Power On lamp's) and radius.
const POWER_SYMBOL: (f64, f64, f64) = (696.0, 238.0, 15.0);
/// The label naming the machine, in its black recess, which starts where the display's glass does.
const NAMEPLATE: Rect = (87.0, 232.0, 152.0, 52.0);

/// What is at (x, y) of the panel, if anything a click works.
pub fn target(x: f64, y: f64) -> Option<Target> {
    let on = |(cx, cy): (f64, f64)| (x - cx).hypot(y - cy) <= RING;
    if on(UP) {
        Some(Target::Up)
    } else if on(DOWN) {
        Some(Target::Down)
    } else if on(ENTER) {
        Some(Target::Enter)
    } else if within(POWER_BEZEL, x, y) {
        Some(Target::Power)
    } else {
        None
    }
}

/// Everything the panel is drawn from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    /// The Power On lamp.
    pub power: bool,
    /// The processor has power: the display is lit.
    pub lit: bool,
    pub active: bool,
    pub attention: bool,
    /// The lamp test: every lamp and every dot of the display is lit.
    pub lamp_test: bool,
    /// The display's row: the function's number, a blank, its data.
    pub line: String,
    /// What the mouse button is down on.
    pub held: Option<Target>,
    /// The machine's type and serial number, on the label.
    pub machine_type: String,
    pub serial: Option<String>,
}

/// The display's row from what [`control_panel::displays_for`] gives, in the glass's eight
/// cells: the function's two characters at the left, the data set against the right edge
/// (`01   A N`); data too long to follow the function (a reference code's eight characters)
/// fills the row alone.  Nothing at all while it is dark.
///
/// That a system reference code fills all eight cells, its function number not shown, is an
/// assumption: the photographs found of the 150's panel show only functions with short data
/// (`01   A N`), none with a code posted.  The 9404's two displays show `11` beside the code; a
/// photograph or manual page of a 150 with a code posted would settle which the 150 does.
pub fn line(function: &str, data: &str) -> String {
    // the data is right-aligned whole, blanks and all: an unknown value's blank cell keeps its place
    if function.is_empty() && data.is_empty() {
        String::new()
    } else if function.len().max(2) + 1 + data.chars().count() > CELLS {
        data.to_string()
    } else {
        format!("{function:2}{data:>w$}", w = CELLS - 2)
    }
}

/// A lamp `r`, lit `on` or dark `off`: a black edge round a lens with a highlight along its top.
fn lamp(cx: &Context, r: Rect, lit: bool, (on, off): (u32, u32)) {
    let (x, y, w, h) = r;
    fill(cx, r, BLACK);
    fill(cx, (x + 2.0, y + 2.0, w - 4.0, h - 4.0), if lit { on } else { off });
    cx.rgba(if lit { (1.0, 1.0, 1.0) } else { (0.0, 0.0, 0.0) }, if lit { 0.55 } else { 0.2 });
    cx.rectangle(x + 2.0, y + 2.0, w - 4.0, 2.0);
    cx.fill();
}

/// Strokes three pixels wide through the points, each run square-ended and on whole pixels: the
/// case's printed symbols.
fn strokes(cx: &Context, points: &[(f64, f64)]) {
    for pair in points.windows(2) {
        let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
        if x0 == x1 || y0 == y1 {
            fill(cx, (x0.min(x1) - 1.5, y0.min(y1) - 1.5, (x1 - x0).abs() + 3.0, (y1 - y0).abs() + 3.0), INK);
        } else {
            // a slant, in steps of whole pixels
            let n = (x1 - x0).abs().max((y1 - y0).abs()) as usize;
            for i in 0..=n {
                let t = i as f64 / n as f64;
                let (x, y) = ((x0 + (x1 - x0) * t).round(), (y0 + (y1 - y0) * t).round());
                fill(cx, (x - 1.5, y - 1.5, 3.0, 3.0), INK);
            }
        }
    }
}

/// An arrow over a button, up or down: a head and a shaft, its tip at `tip`.
fn arrow(cx: &Context, x: f64, tip: f64, up: bool) {
    let dir = if up { 1.0 } else { -1.0 };
    let base = tip + 9.0 * dir;
    cx.new_path();
    cx.move_to(x, tip);
    cx.line_to(x + 8.5, base);
    cx.line_to(x - 8.5, base);
    cx.close_path();
    cx.rgb(hex(INK));
    cx.fill();
    let tail = base + 10.0 * dir;
    fill(cx, (x - 2.0, base.min(tail), 4.0, 10.0), INK);
}

/// A round button: a black ring of [`RING`] round a flat cap of `cap`, drawn as true circles,
/// as the 9404's Enter button is.  Held, the cap is `held`.
fn button(cx: &Context, (x, y): (f64, f64), cap: u32, rim: u32, held: Option<u32>) {
    cx.new_path();
    cx.arc(x, y, RING, 0.0, std::f64::consts::TAU);
    cx.rgb(hex(0x141415));
    cx.fill_preserve();
    cx.rgb(hex(BLACK));
    cx.line_width(2.0);
    cx.stroke();
    // the ring's lit edge, towards the top left
    cx.new_path();
    cx.arc(x, y, RING - 2.0, std::f64::consts::PI * 0.75, std::f64::consts::PI * 1.75);
    cx.rgb(hex(0x2e2e30));
    cx.line_width(1.0);
    cx.stroke();
    cx.new_path();
    cx.arc(x, y, 17.0, 0.0, std::f64::consts::TAU);
    cx.rgb(hex(held.unwrap_or(cap)));
    cx.fill_preserve();
    cx.rgb(hex(rim));
    cx.line_width(2.0);
    cx.stroke();
}

/// The power symbol, `r` pixels round its centre (x, y): a ring 3 pixels thick, drawn by cairo
/// so its edge is smoothed exactly, and a bar standing inside it on whole pixels, so it is sharp.
fn power_symbol(cx: &Context, (x, y): (f64, f64), r: f64) {
    // the centre on a pixel's centre, so that the 3-pixel bar falls on whole pixels
    let (x, y) = (x.floor() + 0.5, y.floor() + 0.5);
    cx.new_path();
    cx.arc(x, y, r - 1.5, 0.0, std::f64::consts::TAU);
    cx.rgb(hex(INK));
    cx.line_width(3.0);
    cx.stroke();
    fill(cx, (x - 1.5, y - r + 5.5, 3.0, 2.0 * r - 11.0), INK);
}

/// The power button's cap: white, a shallow dish pressed into its face -- shaded on the side the
/// light comes from, lit on the other, the more so towards its rim.
fn power_cap(held: bool) -> impl Fn(f64, f64) -> Option<u32> {
    move |x, y| {
        let face: f64 = if held { 200.0 } else { 237.0 };
        let d = x.hypot(y);
        const R: f64 = 17.5;
        if d > R {
            let v = face as u32;
            return Some(v << 16 | v << 8 | (v - 4));
        }
        // where the dish's wall faces: -1 towards the light (top left), +1 away from it
        let facing = (x + y) / (d.max(1e-9) * std::f64::consts::SQRT_2);
        let depth = (d / R).powi(2);
        let v = (face + 18.0 * facing * depth).clamp(0.0, 255.0) as u32;
        Some(v << 16 | v << 8 | v.saturating_sub(4))
    }
}

/// The panel, its top left at the context's origin.
pub fn draw(cx: &Context, v: &View) {
    // the unit's case
    bevelled(cx, (0.0, 0.0, UNIT_W, UNIT_H), CASE, Some(CASE_HI), Some(CASE_LO));

    // the grey band, printed on the case: flush with it, no edge
    fill(cx, BAND_R, BAND);

    // the display: named over its surround's left edge
    text(cx, BEZEL.0 + 4.0, 40.0, "Function/Data", INK, (14.0, false), Set::Left);
    let (x, y, w, h) = BEZEL;
    fill(cx, BEZEL, BLACK);
    fill(cx, (x + 2.0, y + 2.0, w - 4.0, h - 4.0), 0x1a1a1b);
    // the surround slopes in to the glass: its top and left walls in shadow, the others lit
    let (gx, gy, gw, gh) = GLASS;
    for i in 0..8 {
        let k = f64::from(i);
        let (ox, oy, ow, oh) = (gx - 16.0 + 2.0 * k, gy - 16.0 + 2.0 * k, gw + 32.0 - 4.0 * k, gh + 32.0 - 4.0 * k);
        fill(cx, (ox, oy, ow, 2.0), 0x0e0e0f);
        fill(cx, (ox, oy, 2.0, oh), 0x0e0e0f);
        fill(cx, (ox, oy + oh - 2.0, ow, 2.0), 0x252527);
        fill(cx, (ox + ow - 2.0, oy, 2.0, oh), 0x252527);
    }
    fill(cx, (gx - 2.0, gy - 2.0, gw + 4.0, gh + 4.0), BLACK);
    // seven rows of character, a gap, the cursor row: 26 high
    let top = gy + ((gh - 26.0) / 2.0).floor();
    glass(cx, GLASS, (gx + 9.0, top), (CELLS, true), &v.line, v.lit, v.lamp_test);

    // the selector's buttons under their arrows, and Enter under its name
    for (at, up) in [(UP, true), (DOWN, false)] {
        arrow(cx, at.0, if up { 26.0 } else { 45.0 }, up);
    }
    text(cx, ENTER.0, 41.0, "Enter", INK, (14.0, false), Set::Centre);
    let held = |t: Target| v.held == Some(t);
    button(cx, UP, 0x0c0c0d, 0x2a2a2c, held(Target::Up).then_some(0x2a2a2c));
    button(cx, DOWN, 0x0c0c0d, 0x2a2a2c, held(Target::Down).then_some(0x2a2a2c));
    button(cx, ENTER, 0x6f8ae8, 0x4a63c0, held(Target::Enter).then_some(0x4d66c4));

    // the card of functions
    text(cx, CARD_X, 41.0, "Function", INK, (14.0, false), Set::Left);
    let rows = [("01", "Display Selected IPL"), ("02", "Select IPL"), ("03", "Start IPL"), ("04", "Lamp Test"), ("11", "System Ref. Code")];
    for (i, (number, what)) in rows.into_iter().enumerate() {
        let y = 66.0 + 15.0 * i as f64;
        text(cx, NUMBER_X, y, number, INK, (11.0, false), Set::Left);
        text(cx, CARD_X, y, what, INK, (11.0, false), Set::Left);
    }

    // the label, in its recess: the machine's type and its serial number where it has one
    let (nx, ny, nw, nh) = NAMEPLATE;
    fill(cx, NAMEPLATE, BLACK);
    fill(cx, (nx + 2.0, ny + 2.0, nw - 4.0, nh - 4.0), 0x161617);
    fill(cx, (nx + 2.0, ny + nh - 4.0, nw - 4.0, 2.0), 0x2c2c2e);
    // the label centred in the bezel's well, above its lit bottom edge
    let (lx, ly, lw, lh) = (nx + 8.0, ny + 6.0, nw - 16.0, nh - 14.0);
    fill(cx, (lx, ly, lw, lh), LABEL);
    fill(cx, (lx, ly, lw, 1.0), 0xd4d3cd);
    fill(cx, (lx, ly + lh - 1.0, lw, 1.0), 0x8e8d87);
    let lines = [format!("TYPE {}", v.machine_type), format!("S/N {}", v.serial.as_deref().unwrap_or(""))];
    for (i, line) in lines.iter().enumerate() {
        cx.font(LABEL_FONT, false, 11.0);
        cx.rgb(hex(LABEL_INK));
        cx.move_to((lx + (lw - cx.text_advance(line)) / 2.0).round(), ly + 16.0 + 13.0 * i as f64);
        cx.show_text(line);
    }

    // the two lamps over their symbols: System Attention's lightning flash, Processor Active's
    // stairs climbing to an arrow
    lamp(cx, ATTENTION, v.attention || v.lamp_test, AMBER);
    lamp(cx, ACTIVE, v.active || v.lamp_test, GREEN);
    // the flash: two uprights twice as thick as the step joining them, centred under the lamp
    let ax = ATTENTION.0 + 8.0;
    fill(cx, (ax, 212.0, 5.0, 21.0), INK);
    fill(cx, (ax, 230.0, 12.0, 3.0), INK);
    fill(cx, (ax + 7.0, 230.0, 5.0, 21.0), INK);
    let (sx, sy) = (ACTIVE.0 + 1.0, 249.0);
    let mut stairs = vec![(sx, sy)];
    // three steps, the top one included
    for step in 0..3 {
        let (x, y) = (sx + 9.0 * f64::from(step), sy - 9.0 * f64::from(step) - 9.0);
        stairs.extend([(x, y), (x + 9.0, y)]);
    }
    strokes(cx, &stairs);
    // the arrow at the top of the stairs, pointing on to the right: a solid head, its base
    // under the lamp's right end, the top step its shaft
    let (tx, ty) = (ACTIVE.0 + ACTIVE.2, sy - 27.0);
    cx.new_path();
    cx.move_to(tx, ty - 6.0);
    cx.line_to(tx + 8.0, ty);
    cx.line_to(tx, ty + 6.0);
    cx.close_path();
    cx.rgb(hex(INK));
    cx.fill();

    // the power button: a black bezel, a grey gap, the white cap; held, it goes in and greys
    let (px, py, pw, ph) = POWER_BEZEL;
    fill(cx, POWER_BEZEL, BLACK);
    fill(cx, (px + 2.0, py + 2.0, pw - 4.0, ph - 4.0), 0x101011);
    fill(cx, (px + 2.0, py + 2.0, pw - 4.0, 2.0), 0x2a2a2c);
    fill(cx, (px + 2.0, py + 2.0, 2.0, ph - 4.0), 0x2a2a2c);
    let (cx0, cy0, cw, ch) = POWER_CAP;
    fill(cx, (cx0 - 3.0, cy0 - 3.0, cw + 6.0, ch + 6.0), 0x5a5a5c);
    fill(cx, (cx0 - 1.0, cy0 - 1.0, cw + 2.0, ch + 2.0), BLACK);
    let pressed = held(Target::Power);
    smooth_sprite(cx, cx0, cy0, (cw / 2.0) as usize, (ch / 2.0) as usize, power_cap(pressed));
    if !pressed {
        // the cap's edges: lit along the top and left, shaded along the others
        fill(cx, (cx0, cy0, cw, 2.0), 0xffffff);
        fill(cx, (cx0, cy0, 2.0, ch), 0xffffff);
        fill(cx, (cx0, cy0 + ch - 2.0, cw, 2.0), 0xc4c4c0);
        fill(cx, (cx0 + cw - 2.0, cy0, 2.0, ch), 0xc4c4c0);
    }

    // the Power On lamp, over the power symbol
    lamp(cx, POWER_LAMP, v.power || v.lamp_test, GREEN);
    let (sx, sy, r) = POWER_SYMBOL;
    power_symbol(cx, (sx, sy), r);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_lands_on_what_is_drawn_there() {
        assert_eq!(target(UP.0, UP.1), Some(Target::Up));
        assert_eq!(target(DOWN.0, DOWN.1 + 15.0), Some(Target::Down));
        assert_eq!(target(ENTER.0, ENTER.1 - 16.0), Some(Target::Enter));
        assert_eq!(target(POWER_BEZEL.0 + 58.0, 230.0), Some(Target::Power));
        // the display, the card, the lamps and the label take no click
        assert_eq!(target(GLASS.0 + 50.0, 96.0), None);
        assert_eq!(target(CARD_X + 26.0, 80.0), None);
        assert_eq!(target(ATTENTION.0 + 4.0, 189.0), None);
        assert_eq!(target(NAMEPLATE.0 + 50.0, 258.0), None);
    }

    #[test]
    fn the_row_is_the_function_a_blank_and_the_data() {
        assert_eq!(line("01", " A M"), "01   A M", "the data against the right edge");
        assert_eq!(line("03", ""), "03      ");
        assert_eq!(line("01", " A  "), "01   A  ", "no mode known: its cell stays blank, the IPL type in its own");
        assert_eq!(line("11", "C6004031"), "C6004031", "too long to follow the function: alone");
        assert_eq!(line("", ""), "");
    }

    #[test]
    fn the_panel_draws_and_its_display_follows_the_power() {
        let Ok(mut img) = solstice_system::gtk::Image::new(UNIT_WIDTH, UNIT_HEIGHT) else {
            return;
        };
        let view = View { power: true, lit: true, active: true, line: "C6004031".into(), machine_type: "9401-150".into(), ..View::default() };
        img.draw(|cx| draw(cx, &view));
        let lit = img.pixels();
        let at = |p: &[u32], x: usize, y: usize| p[y * UNIT_WIDTH + x] & 0xff_ffff;
        assert_eq!(at(&lit, 6, 160), CASE);
        assert_eq!(at(&lit, 40, 20), BAND);
        // the glass's corner, lit; then dark
        assert_eq!(at(&lit, GLASS.0 as usize + 1, GLASS.1 as usize + 1), 0xb6dc1c);
        assert_eq!(at(&lit, POWER_LAMP.0 as usize + 8, POWER_LAMP.1 as usize + 6), GREEN.0);
        let dark = View { lit: false, power: false, line: String::new(), ..view.clone() };
        img.draw(|cx| draw(cx, &dark));
        let unlit = img.pixels();
        assert_eq!(at(&unlit, GLASS.0 as usize + 1, GLASS.1 as usize + 1), 0x5d6a2c);
        assert_eq!(at(&unlit, POWER_LAMP.0 as usize + 8, POWER_LAMP.1 as usize + 6), GREEN.1);
    }
}
