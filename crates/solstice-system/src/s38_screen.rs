//! The System/38 console's screen in the window: the CRT that sits to the left of the operator/service panel
//! (`s38_window`), drawn from the console core a client runs ([`solstice_console`]).  It is the screen half of
//! the Pacific project's browser console (`s38panel.html`) ported to cairo: a sloped black bezel round a rounded glass, the 16 x 64 buffer in
//! phosphor, the cursor, and the keyboard-state indicators (Attention, Input Inhibited, Reset Required, Upper
//! Shift) on the bezel's right-hand slope.  The glass is grey while the system has no power.
//!
//! Its own coordinates are the web console's: an 810 x 676 block, the glass from (60, 40) to (712, 588).  The
//! window places it with a translate and fills the page around it.

use solstice_console::{cells, Cell, Console, COLS};

use crate::gtk::{rgb24 as rgb, Context, Image, Unavailable};

/// The CRT block's size (the web console's `.crt`).
pub const WIDTH: f64 = 810.0;
pub const HEIGHT: f64 = 676.0;

/// The glass, in CRT coordinates: its corners.
// the glass is centred in the bezel block, so the bezel is the same thickness top and bottom
// (676 - 548) / 2 = 64 and the same left and right (810 - 652) / 2 = 79
const GX0: f64 = 79.0;
const GY0: f64 = 64.0;
const GX1: f64 = 731.0;
const GY1: f64 = 612.0;
const GLASS_W: f64 = GX1 - GX0; // 652
const GLASS_H: f64 = GY1 - GY0; // 548

/// The raster is inset this far inside the glass (the web's `.raster{inset:6px}`).
const INSET: f64 = 6.0;
/// The text's first row, below the glass top (the web's `.scr{top:26px}`); rows this far apart.
const TEXT_TOP: f64 = 26.0;
const ROW_PITCH: f64 = 31.0;
/// A monospace cell's width: the glass inside the raster, in 64 columns.
const COL_PITCH: f64 = (GLASS_W - 2.0 * INSET) / COLS as f64; // 10.0

/// The glass characters: IBM's 3270 terminal face, as the web console uses it ([`crate::gtk`]
/// loads it); a host without it falls back to the system monospace.
const FONT: &str = crate::gtk::CONSOLE_FONT;
/// The glyph's em size in the cell: at 18 the 3270 face's advance is the column pitch (10) and it
/// fills the 16 x 64 grid, as the web console's 18px/31px does.
const FONT_SIZE: f64 = 18.0;
/// The stroke added round each glyph's outline to thicken the single-weight 3270 face (glass
/// units): the weight the web console's characters have from their tight text-shadow, without
/// its blur.  The outline is unfitted ([`Context::unhinted`]), so the M's centre stays open.
const STROKE: f64 = 0.8;

/// Each phosphor intensity (Display Intensity 0-4): the text colour and the raster's faint lift (its alpha, the
/// phosphor colour behind the whole glass; 0 is none).  From the web console's `PHOSPHOR`.
const PHOSPHOR: [(u32, f64); 5] =
    [(0x1d6b31, 0.0), (0x2c9c48, 0.0), (0x3cd35f, 0.0), (0x4cff74, 0.03), (0xb4ffc4, 0.08)];
/// The glass with no power: a dead grey.
const GLASS_OFF_FG: u32 = 0x465049;

// ---- the bezel and the glass, a pixel to a pixel ---------------------------------------------

/// The glass's corners, as a tube's are: well rounded (Commons, S38 II.jpg).
const GLASS_R: f64 = 44.0;
/// The bezel's outer corners, where its slope meets the face: rounded, as the window draws its edge.
pub const BEZEL_R: f64 = 24.0;

/// How much of the pixel at (x, y) from a box's centre a rounded box covers: half-sizes `hw` and
/// `hh`, corner radius `r`; 1 inside, 0 outside, between on its edge (so the edge is smooth).
fn covered(x: f64, y: f64, hw: f64, hh: f64, r: f64) -> f64 {
    let (cx, cy) = ((x.abs() - (hw - r)).max(0.0), (y.abs() - (hh - r)).max(0.0));
    let edge = (r - cx.hypot(cy)).min(hw - x.abs()).min(hh - y.abs());
    (edge + 0.5).clamp(0.0, 1.0)
}

/// A colour with a coverage as its alpha (`Image::from_pixels` premultiplies it).
fn part(c: u32, a: f64) -> u32 {
    (((a * 255.0).round() as u32) << 24) | c
}

/// How far (x, y) from a box's centre is outside a rounded box (negative inside): half-sizes `hw` and `hh`,
/// corner radius `r`.
fn outside(x: f64, y: f64, hw: f64, hh: f64, r: f64) -> f64 {
    let (qx, qy) = (x.abs() - (hw - r), y.abs() - (hh - r));
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// The sloped bezel: four walls, each a little darker toward the glass in three bands; the top in shadow, the
/// bottom catching the light.  The bands follow the glass's rounded corners out to the bezel's edge, and round
/// each corner one wall's shade turns into the next's, as a moulded bezel's does: no seam runs in from the
/// corner.  A dark rim goes round the glass.  The outer corners are rounded on [`BEZEL_R`]; on the left the
/// console's opening is rounded to match (the window's).
fn bezel_pixels() -> (usize, usize, Vec<u32>) {
    // the three shades of each wall, lightest at the bezel's edge, darkest toward the glass
    const WALL: [[u32; 3]; 4] = [
        [0x262629, 0x212124, 0x1b1b1d], // top
        [0x2e2e31, 0x28282b, 0x222225], // left
        [0x202023, 0x1c1c1e, 0x18181a], // right
        [0x3a3a3e, 0x333336, 0x2b2b2e], // bottom
    ];
    // a band's edge is blended over this much of the wall's depth (about a pixel and a half)
    const SOFT: f64 = 0.02;
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    let (gcx, gcy) = ((GX0 + GX1) / 2.0, (GY0 + GY1) / 2.0);
    let rgb = |c: u32| [f64::from((c >> 16) & 0xff), f64::from((c >> 8) & 0xff), f64::from(c & 0xff)];
    let mut out = vec![0u32; w * h];
    for ly in 0..h {
        for lx in 0..w {
            let (x, y) = (lx as f64 + 0.5, ly as f64 + 0.5);
            let outer = covered(x - WIDTH / 2.0, y - HEIGHT / 2.0, WIDTH / 2.0, HEIGHT / 2.0, BEZEL_R);
            if outer == 0.0 {
                continue; // clear outside the bezel's corners: the face shows
            }
            // how far up the slope the point is: 0 at the glass, 1 at the bezel's edge.  The slope's contours
            // are rounded boxes, each between the glass's and the edge's in size and in its corners' radius,
            // so a band's edge is round at the corners all the way out; the point's contour is found by
            // halving
            let on = |m: f64| {
                let at = |a: f64, b: f64| a + (b - a) * m;
                outside(x - gcx, y - gcy, at(GLASS_W / 2.0, WIDTH / 2.0), at(GLASS_H / 2.0, HEIGHT / 2.0), at(GLASS_R, BEZEL_R))
            };
            let m = if on(0.0) <= 0.0 {
                0.0
            } else if on(1.0) >= 0.0 {
                1.0
            } else {
                let (mut lo, mut hi) = (0.0, 1.0);
                for _ in 0..16 {
                    let mid = (lo + hi) / 2.0;
                    if on(mid) > 0.0 {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                (lo + hi) / 2.0
            };
            // which band, its edges softened
            let step = |at: f64| ((m - at) / SOFT + 0.5).clamp(0.0, 1.0);
            let (mid, lo) = (step(1.0 / 3.0), step(2.0 / 3.0)); // past the dark band; past the middle one
            let band = [lo, mid * (1.0 - lo), 1.0 - mid];
            // which wall: the direction out of the glass's corner, so a wall's share turns smoothly into the
            // next's round the corner and is the whole of it along a straight run
            let dx = x - x.clamp(GX0 + GLASS_R, GX1 - GLASS_R);
            let dy = y - y.clamp(GY0 + GLASS_R, GY1 - GLASS_R);
            let share = [(-dy).max(0.0).powi(2), (-dx).max(0.0).powi(2), dx.max(0.0).powi(2), dy.max(0.0).powi(2)];
            let total: f64 = share.iter().sum();
            let mut c = [0.0f64; 3];
            for (k, &sh) in share.iter().enumerate() {
                for (b, &bw) in band.iter().enumerate() {
                    let col = rgb(WALL[k][b]);
                    for i in 0..3 {
                        c[i] += col[i] * bw * sh / total.max(f64::MIN_POSITIVE);
                    }
                }
            }
            // the dark rim round the glass, 3 wide
            let rim = covered(x - gcx, y - gcy, GLASS_W / 2.0 + 3.0, GLASS_H / 2.0 + 3.0, GLASS_R + 3.0);
            // the shades are close, so a blend between two of them has only a few whole values to take:
            // each pixel is rounded up or down by its place in a 4 x 4 pattern, which spreads the steps
            // instead of leaving them as rays round the corner
            const SPREAD: [[f64; 4]; 4] = [[0.0, 8.0, 2.0, 10.0], [12.0, 4.0, 14.0, 6.0], [3.0, 11.0, 1.0, 9.0], [15.0, 7.0, 13.0, 5.0]];
            let nudge = (SPREAD[ly % 4][lx % 4] + 0.5) / 16.0;
            let ch = |v: f64, s: u32| (((v * (1.0 - rim) + nudge).floor() as u32).min(255)) << s;
            out[ly * w + lx] = part(ch(c[0], 16) | ch(c[1], 8) | ch(c[2], 0), outer);
        }
    }
    (w, h, out)
}

/// The glass: a rounded rectangle, its corners on [`GLASS_R`].  `on` is lit (near-black, the raster lifts it) or
/// the dead grey of no power, with a faint reflection across it.
fn glass_pixels(on: bool) -> (usize, usize, Vec<u32>) {
    let (w, h) = (GLASS_W as usize, GLASS_H as usize);
    let (hw, hh) = (GLASS_W / 2.0, GLASS_H / 2.0);
    let mut out = vec![0u32; w * h];
    for ly in 0..h {
        for lx in 0..w {
            let (x, y) = (lx as f64 + 0.5 - hw, ly as f64 + 0.5 - hh);
            let a = covered(x, y, hw, hh, GLASS_R);
            if a == 0.0 {
                continue; // clear outside the rounded glass
            }
            // a darker edge just inside the glass, 5 wide
            let edge = covered(x, y, hw - 5.0, hh - 5.0, GLASS_R - 5.0) < 0.5;
            let c = if on {
                if edge { 0x0a100c } else { 0x0d1610 }
            } else if edge {
                0x38403c
            } else {
                let d = x / hw + y / hh; // a faint reflection across the grey glass
                if (-1.25..-1.05).contains(&d) || (-0.95..-0.9).contains(&d) { 0x56605a } else { GLASS_OFF_FG }
            };
            out[ly * w + lx] = part(c, a);
        }
    }
    (w, h, out)
}

/// The keyboard-state indicators, down the glass's right-hand side (the web console's fractions of the glass).
const INDICATORS: [(&str, f64); 4] = [("Attention", 0.20), ("Input\nInhibited", 0.41), ("Reset\nRequired", 0.51), ("Upper\nShift", 0.61)];

/// The pictures, made once: the bezel and the glass lit and dead, a pixel to a pixel.
pub struct Art {
    bezel: Image,
    glass: [Image; 2],
}

impl Art {
    pub fn new() -> Result<Art, Unavailable> {
        // the glass's characters are in the bundled 3270 face: only this picture uses it
        crate::gtk::register_console_font();
        let (bw, bh, bez) = bezel_pixels();
        let (gw, gh, off) = glass_pixels(false);
        let (_, _, on) = glass_pixels(true);
        Ok(Art { bezel: Image::from_pixels(bw, bh, &bez)?, glass: [Image::from_pixels(gw, gh, &off)?, Image::from_pixels(gw, gh, &on)?] })
    }
}

/// What the screen is drawn from.
pub struct View<'a> {
    pub con: &'a Console,
    /// The system has power: the glass is lit and the buffer shows (else a dead grey glass).
    pub power: bool,
    /// Display Intensity, 0-4 (the panel's knob): the phosphor's brightness.
    pub intensity: usize,
    /// The cursor's blink is in its on phase.
    pub cursor_on: bool,
    /// Upper Shift is held (Shift or Shift Lock): the window tracks it.
    pub shift: bool,
    /// The lamp test lights every indicator.
    pub lamp_test: bool,
}

/// Draw the CRT at the origin of `cx` (810 x 676).
pub fn draw(cx: &Context, art: &Art, v: &View) {
    let con = v.con;
    let (fg, raster_alpha) = PHOSPHOR[v.intensity.min(4)];
    // the bezel, then the glass
    cx.image(&art.bezel, 0.0, 0.0, 1.0);
    cx.image(&art.glass[usize::from(v.power)], GX0, GY0, 1.0);
    if !v.power {
        // a dead screen: the grey glass, the labels printed on the bezel, nothing else
        indicator_labels(cx);
        return;
    }
    // the raster's faint phosphor lift inside the glass
    if raster_alpha > 0.0 {
        cx.rgba(rgb(fg), raster_alpha);
        cx.new_path();
        crate::s38_window::rounded(cx, GX0 + INSET, GY0 + INSET, GLASS_W - 2.0 * INSET, GLASS_H - 2.0 * INSET, GLASS_R - INSET);
        cx.fill();
    }
    // the 16 x 64 buffer
    let cells = cells(con);
    let x0 = GX0 + INSET;
    let y0 = GY0 + TEXT_TOP;
    cx.save();
    cx.font(FONT, false, FONT_SIZE);
    // each cell's glyph is set on its own: unfitted, so all of them stand on one baseline
    cx.unhinted();
    // one centring offset for every cell: the 3270 face is monospaced, so a single measurement
    // puts every glyph on the same uniform grid.  Measuring (and clamping) per glyph wobbles the
    // spacing, because glyphs whose advance differs by a sub-pixel land at different offsets.
    let gdx = ((COL_PITCH - cx.text_advance("M")) / 2.0).max(0.0);
    for (p, cell) in cells.iter().enumerate() {
        let (r, c) = (p / COLS, p % COLS);
        let cx0 = x0 + c as f64 * COL_PITCH;
        let cy0 = y0 + r as f64 * ROW_PITCH;
        cell_at(cx, cell, cx0, cy0, fg, gdx);
    }
    cx.restore();
    // the cursor: an underline under its cell, blinking
    if v.cursor_on {
        let (r, c) = con.cursor_rc();
        cx.rgb(rgb(fg));
        cx.rectangle(x0 + c as f64 * COL_PITCH, y0 + r as f64 * ROW_PITCH + ROW_PITCH - 4.0, COL_PITCH, 3.0);
        cx.fill();
    }
    // the indicators and their labels
    indicator_labels(cx);
    for (i, (_, f)) in INDICATORS.iter().enumerate() {
        let on = match i {
            0 => con.attention(), // the system has a message for the operator
            1 => con.inhibited(),
            2 => con.reset_required(),
            _ => v.shift,
        } || v.lamp_test;
        if on {
            let y = GY0 + f * GLASS_H;
            cx.rgb(rgb(fg));
            cx.rectangle(GX1 - INSET - 10.0, y - 8.0, 10.0, 16.0);
            cx.fill();
        }
    }
}

/// One cell: the character in phosphor, a reverse-field cell as a filled block with the character in the glass's
/// dark, an underline attribute drawn under it.
fn cell_at(cx: &Context, cell: &Cell, x: f64, y: f64, fg: u32, gdx: f64) {
    if cell.reverse {
        cx.rgb(rgb(fg));
        cx.rectangle(x, y, COL_PITCH, ROW_PITCH);
        cx.fill();
    }
    if cell.underline {
        cx.rgb(rgb(fg));
        cx.rectangle(x, y + ROW_PITCH - 2.0, COL_PITCH, 1.5);
        cx.fill();
    }
    if cell.ch != ' ' {
        // centre the glyph in its cell
        let mut s = String::new();
        s.push(cell.ch);
        let (gx, gy) = (x + gdx, y + ROW_PITCH - 9.0);
        // the 3270 face ships in one (thin) weight; fill the glyph outline and stroke the SAME
        // path to thicken it.  Filling and stroking one unhinted outline keeps them in register --
        // a hinted fill under an unhinted stroke doubled the bars of E, F and B.
        cx.move_to(gx, gy);
        cx.text_path(&s);
        cx.line_join_round();
        cx.rgb(rgb(if cell.reverse { 0x0d1610 } else { fg }));
        cx.fill_preserve();
        cx.line_width(STROKE);
        cx.stroke();
    }
}

/// The indicators' labels, printed on the bezel's right-hand slope beside the glass (always shown; the lit bar
/// comes and goes).  Grey ink, as the web console's `.slab`.
fn indicator_labels(cx: &Context) {
    // the panel's own label renderer, so the bezel's labels are the same font as the panel's
    for (text, f) in INDICATORS {
        let y = GY0 + f * GLASS_H;
        let lines: Vec<&str> = text.split('\n').collect();
        crate::s38_window::label(cx, GX1 + 12.0, y - 11.4, &lines, 11.0, false, 0xd8d8d8, false);
    }
}

/// The CRT drawn into a picture of its own (810 x 676), for a test or a PNG.
pub fn image(art: &Art, v: &View) -> Result<Image, Unavailable> {
    let mut img = Image::new(WIDTH as usize, HEIGHT as usize)?;
    img.draw(|cx| draw(cx, art, v));
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn con_with(text: &str) -> Console {
        let mut c = Console::new();
        let mut rec = vec![0x11, 0, 0];
        rec.extend(solstice_formats::ebcdic::cp037_encode(text).unwrap());
        c.write(&[0, 0], &rec);
        c
    }

    #[test]
    fn the_glass_lights_only_with_power_and_shows_the_cursor() {
        let art = match Art::new() {
            Ok(a) => a,
            Err(e) => {
                eprintln!("skipped: {e}");
                return;
            }
        };
        let con = con_with("HELLO");
        // intensity 2 has no raster lift, so the glass reads its own colour exactly
        let lit = View { con: &con, power: true, intensity: 2, cursor_on: true, shift: false, lamp_test: false };
        let img = image(&art, &lit).unwrap();
        assert_eq!((img.width(), img.height()), (WIDTH as usize, HEIGHT as usize));
        let px = img.pixels();
        let at = |x: f64, y: f64| px[y as usize * WIDTH as usize + x as usize] & 0xff_ffff;
        // the glass centre is lit near-black, not the dead grey
        assert_eq!(at(380.0, 300.0), 0x0d1610, "lit glass");
        // the cursor's solid phosphor bar puts the intensity-2 phosphor colour on the glass
        assert!(px.iter().any(|p| p & 0xff_ffff == PHOSPHOR[2].0), "phosphor on the glass");
        // no power: the glass is the dead grey
        let dead = image(&art, &View { power: false, ..lit }).unwrap().pixels();
        assert_eq!(dead[300 * WIDTH as usize + 380] & 0xff_ffff, GLASS_OFF_FG, "dead glass grey");
    }
}
