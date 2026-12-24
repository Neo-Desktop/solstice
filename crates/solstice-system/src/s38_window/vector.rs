//! The panel's bands, lamps, knobs, locks and the Auto IMPL switch as cairo paths: flat shapes
//! with hard edges of light and shadow, lit from the upper left.  A path is anti-aliased and
//! keeps its edge at whatever size the window gives the picture.  The lamps, knobs and locks
//! are drawn in units of 2 pixels about their own centres ([`at`]).

use std::f64::consts::PI;

use super::{Lens, Rotary};
use crate::gtk::Context;

fn col(cx: &Context, c: u32) {
    cx.rgb(crate::gtk::rgb24(c));
}

fn disc(cx: &Context, r: f64, c: u32) {
    col(cx, c);
    cx.new_path();
    cx.arc(0.0, 0.0, r, 0.0, 2.0 * PI);
    cx.fill();
}

/// Clip to the half of the plane where x + y is over `t` (`over`) or under it.
fn half(cx: &Context, t: f64, over: bool) {
    let (b, s) = (1000.0, if over { 1.0 } else { -1.0 });
    cx.new_path();
    cx.move_to(t / 2.0 + b, t / 2.0 - b);
    cx.line_to(t / 2.0 - b, t / 2.0 + b);
    cx.line_to(t / 2.0 - b + s * 2.0 * b, t / 2.0 + b + s * 2.0 * b);
    cx.line_to(t / 2.0 + b + s * 2.0 * b, t / 2.0 - b + s * 2.0 * b);
    cx.close_path();
    cx.clip();
}

/// A disc's part on one side of x + y = `t`.
fn disc_half(cx: &Context, r: f64, t: f64, over: bool, c: u32) {
    cx.save();
    half(cx, t, over);
    disc(cx, r, c);
    cx.restore();
}

/// A wedge of a disc between two angles (degrees, clockwise from +x as the screen has it).
fn wedge(cx: &Context, r: f64, a1: f64, a2: f64, c: u32) {
    col(cx, c);
    cx.new_path();
    cx.move_to(0.0, 0.0);
    cx.arc(0.0, 0.0, r, a1 * PI / 180.0, a2 * PI / 180.0);
    cx.close_path();
    cx.fill();
}

/// A ring from `r0` to `r1`, one colour where x + y is under 0 and another where it is over.
fn ring(cx: &Context, r0: f64, r1: f64, under: u32, over: u32) {
    for (c, o) in [(under, false), (over, true)] {
        cx.save();
        half(cx, 0.0, o);
        col(cx, c);
        cx.line_width(r1 - r0);
        cx.new_path();
        cx.arc(0.0, 0.0, (r0 + r1) / 2.0, 0.0, 2.0 * PI);
        cx.stroke();
        cx.restore();
    }
}

/// Draw `f` with the origin at (x, y) and the sprites' 2-pixel pixel as the unit.
fn at(cx: &Context, x: f64, y: f64, f: impl FnOnce()) {
    cx.save();
    cx.translate(x, y);
    cx.scale(2.0, 2.0);
    f();
    cx.restore();
}

/// A lamp, its centre at (x, y).
pub fn lamp(cx: &Context, x: f64, y: f64, lens: Lens, on: bool) {
    let [hi, lo, ohi, olo] = lens.colours();
    at(cx, x, y, || {
        disc(cx, 7.7, 0x0b0b0c);
        disc_half(cx, 7.7, 0.0, true, 0x343438);
        disc(cx, 6.8, 0x2b2b2f);
        disc_half(cx, 6.8, -3.0, false, 0x111113);
        disc_half(cx, 6.8, 3.0, true, 0x55555b);
        disc(cx, 5.2, 0);
        if on {
            disc(cx, 4.3, lo);
            disc_half(cx, 4.3, -1.0, true, hi);
            disc_half(cx, 1.6, 0.0, true, 0xfff6d8);
        } else {
            disc(cx, 4.3, olo);
            disc_half(cx, 4.3, 1.0, true, ohi);
        }
    });
}

/// A knob, its centre at (x, y): the cap's radius `r`, the bar's half-width `bw`, the white
/// mark `tip` long (0: none), pointing at angle `a`.
pub fn knob(cx: &Context, x: f64, y: f64, r: f64, bw: f64, tip: f64, a: f64) {
    let (ux, uy) = (a.cos(), a.sin());
    // along the bar t, across it s
    let quad = |t0: f64, t1: f64, s0: f64, s1: f64, c: u32| {
        let p = |t: f64, s: f64| (t * ux + s * uy, t * uy - s * ux);
        col(cx, c);
        cx.new_path();
        for (i, (t, s)) in [(t0, s0), (t1, s0), (t1, s1), (t0, s1)].into_iter().enumerate() {
            let (px, py) = p(t, s);
            if i == 0 {
                cx.move_to(px, py);
            } else {
                cx.line_to(px, py);
            }
        }
        cx.close_path();
        cx.fill();
    };
    at(cx, x, y, || {
        // the hard shadow to the lower right, the black ring
        disc_half(cx, r + 3.4, 2.0, true, 0x0b0b0c);
        disc(cx, r + 2.2, 0);
        // the rim, lit from the upper left
        disc(cx, r, 0x252527);
        wedge(cx, r, 149.33, 300.67, 0x46464a);
        wedge(cx, r, -30.67, 120.67, 0x0d0d0e);
        disc(cx, r - 3.0, 0x19191b);
        wedge(cx, r - 3.0, 160.1, 289.9, 0x2e2e31);
        disc(cx, r - 6.0, 0x19191b);
        // the grip bar: its black outline, the ridge with its lit and shaded edges, the mark
        quad(-(r - 1.5), r - 1.5, -bw, bw, 0);
        let end = if tip != 0.0 { r - tip } else { r - 2.5 };
        quad(-(r - 2.5), end, -(bw - 1.0), bw - 1.0, 0x18181a);
        for sg in [-1.0, 1.0] {
            let c = if sg * (ux - uy) > 0.0 { 0x44444a } else { 0x0a0a0b };
            quad(-(r - 2.5), end, sg * (bw - 2.2).max(0.0), sg * (bw - 1.0), c);
        }
        if tip != 0.0 {
            quad(end, r - 2.5, -(bw - 1.0), bw - 1.0, 0xf2eee4);
        }
    });
}

/// A rotary switch's knob, centred at (x, y), radius `r`, its bar `bw` either side of the axis
/// and its white mark `tip` long, pointing at angle `a`.  The 5381's rotary switch is a flat disc
/// flush with the panel, with a raised grip ridge across it: the disc has no shadow and no lit or
/// shaded rim, only the seam round it; the ridge keeps its outline and its lit and shaded edges;
/// the white mark beyond the ridge's end is flush with the disc.
pub fn flush_knob(cx: &Context, x: f64, y: f64, r: f64, bw: f64, tip: f64, a: f64) {
    let (ux, uy) = (a.cos(), a.sin());
    let quad = |t0: f64, t1: f64, s0: f64, s1: f64, c: u32| {
        let p = |t: f64, s: f64| (t * ux + s * uy, t * uy - s * ux);
        col(cx, c);
        cx.new_path();
        for (i, (t, s)) in [(t0, s0), (t1, s0), (t1, s1), (t0, s1)].into_iter().enumerate() {
            let (px, py) = p(t, s);
            if i == 0 {
                cx.move_to(px, py);
            } else {
                cx.line_to(px, py);
            }
        }
        cx.close_path();
        cx.fill();
    };
    at(cx, x, y, || {
        // the seam between the disc and the panel, then the disc's face
        disc(cx, r + 1.2, 0x0b0b0c);
        disc(cx, r, 0x232325);
        // the raised ridge: its black outline, its face, and its edges lit from the upper left
        let end = r - tip;
        quad(-(r - 1.5), end, -bw, bw, 0);
        quad(-(r - 2.5), end - 1.0, -(bw - 1.0), bw - 1.0, 0x18181a);
        for sg in [-1.0, 1.0] {
            let c = if sg * (ux - uy) > 0.0 { 0x44444a } else { 0x0a0a0b };
            quad(-(r - 2.5), end - 1.0, sg * (bw - 2.2).max(0.0), sg * (bw - 1.0), c);
        }
        // the white mark at its pointing end, flush with the disc
        quad(end, r - 1.5, -(bw - 1.0), bw - 1.0, 0xf2eee4);
    });
}

fn cylinder(cx: &Context, r: f64, t: f64) {
    disc(cx, r, 0xf4f4f2);
    disc_half(cx, r, -t, true, 0xd4d4d0);
    disc_half(cx, r, 0.0, true, 0xadadaa);
    disc_half(cx, r, t, true, 0x7c7c78);
}

fn slot(cx: &Context, x: f64, y: f64, w: f64, h: f64) {
    col(cx, 0x0e0e0e);
    cx.new_path();
    cx.rectangle(x, y, w, h);
    cx.fill();
}

/// The CE key's lock, its centre at (x, y).
pub fn ce_lock(cx: &Context, x: f64, y: f64) {
    at(cx, x, y, || {
        disc(cx, 9.6, 0);
        cylinder(cx, 8.6, 5.0);
        ring(cx, 5.4, 6.3, 0x9a9a96, 0x5e5e5a);
        slot(cx, -1.0, -4.6, 2.0, 9.2);
        slot(cx, -2.0, -4.0, 4.0, 2.0);
    });
}

/// The Power Key Lock, its centre at (x, y).
pub fn power_lock(cx: &Context, x: f64, y: f64, locked: bool) {
    at(cx, x, y, || {
        ring(cx, 17.6, 19.4, 0x0c0c0d, 0x2e2e31);
        disc(cx, 12.0, 0);
        cylinder(cx, 11.0, 6.0);
        if locked {
            slot(cx, -1.2, -6.0, 2.4, 12.0);
        } else {
            slot(cx, -6.0, -1.2, 12.0, 2.4);
        }
    });
}

/// A switch's bands, in the panel's coordinates from (px, py): each a flat shape of its one
/// colour, printed flush with the panel.
pub fn bands(cx: &Context, px: f64, py: f64, r: &Rotary) {
    // printed on the panel, flush with it: each band one flat colour, no lit or shaded edge
    for b in &r.shapes {
        cx.new_path();
        for &[x0, y0, x1, y1] in &b.rects {
            cx.rectangle(px + x0, py + y0, x1 - x0, y1 - y0);
        }
        col(cx, b.shade.colour());
        cx.fill();
    }
}

/// A bat-handle toggle switch seen from the front, its centre at (x, y), in the
/// panel's own pixels (Operator's Guide's drawing of the Auto IMPL switch): an upright rounded
/// well sunk in the bezel, no nut or collar round it, and in it the dark bat leaning up (`up`)
/// or down, widening to its rounded end.  The well is 28 across and 42 high.
pub fn bat_switch(cx: &Context, x: f64, y: f64, up: bool) {
    cx.save();
    cx.translate(x, y);
    let (w, h) = (28.0, 42.0);
    let well = |d: f64, inset: f64| {
        super::rounded(cx, -w / 2.0 + inset + d, -h / 2.0 + inset + d, w - 2.0 * inset, h - 2.0 * inset, (w - 2.0 * inset) / 2.0);
    };
    // the well's lip: the bezel's edge in shadow at the upper left, catching light at the lower
    // right; then its floor
    well(0.0, 0.0);
    col(cx, 0x3c3c41);
    cx.fill();
    cx.save();
    well(0.0, 0.0);
    cx.clip();
    well(-1.5, 0.0);
    col(cx, 0x060607);
    cx.fill();
    cx.restore();
    well(0.0, 2.0);
    col(cx, 0x101011);
    cx.fill();
    // the bat: narrow at the pivot, wide and round at its end; drawn for up, mirrored for down
    let (len, wide, narrow) = (9.0, 8.0, 5.0);
    let bat = || {
        cx.new_path();
        cx.move_to(-narrow, 0.0);
        cx.line_to(-wide, -len);
        cx.arc(0.0, -len, wide, PI, 2.0 * PI);
        cx.line_to(narrow, 0.0);
        cx.arc(0.0, 0.0, narrow, 0.0, PI);
        cx.close_path();
    };
    let flip = if up { 1.0 } else { -1.0 };
    // its shadow on the floor of the well, to the lower right
    cx.save();
    well(0.0, 2.0);
    cx.clip();
    cx.translate(2.5, 2.5);
    cx.scale(1.0, flip);
    bat();
    cx.rgba((0.0, 0.0, 0.0), 0.6);
    cx.fill();
    cx.restore();
    cx.save();
    cx.scale(1.0, flip);
    bat();
    col(cx, 0x39393c);
    cx.fill_preserve();
    cx.clip();
    // lit down its left side, shaded down its right
    for (x0, bw, c) in [(-wide, 3.0, 0x77777c), (wide - 4.5, 4.5, 0x1b1b1d)] {
        col(cx, c);
        cx.new_path();
        cx.rectangle(x0, -len - wide, bw, len + wide + narrow);
        cx.fill();
    }
    cx.restore();
    // the rounded end catches a highlight
    cx.rgba((1.0, 1.0, 1.0), 0.3);
    cx.new_path();
    cx.arc(-2.5, flip * (-len - 2.0), 2.4, 0.0, 2.0 * PI);
    cx.fill();
    cx.restore();
}
