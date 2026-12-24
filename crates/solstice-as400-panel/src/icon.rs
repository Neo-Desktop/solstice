//! The window's icons: the 9404 B10 system unit, face on, drawn small the way a 1990s desktop drew
//! its icons -- 32 pixels square, a black outline, a few flat colours, a light edge along the top
//! and left and a dark one under it.  The blank bay with the power box beside it, the tape unit
//! (a vent under it) with the control panel beside it (its displays lit), the badge, the Unit
//! Emergency switch, and the louvres below.  It is kept as its pixels ([`ROWS`]) and scaled up
//! whole pixels at a time, so it stays sharp at every size.  The 9401-150's ([`ROWS_150`]) is
//! drawn the same way: the black tower with its drive bays, the control panel behind its smoked
//! window (the display and the Processor Active and Power On lamps lit, the white power button),
//! the sloped ledge under it, the badge, and the red foot.

/// The icon's side, in its own pixels.
pub const SIDE: usize = 32;

/// The icon, a character a pixel: `.` clear, `K` the outline, `W` `C` `S` the case's cream (lit,
/// plain, in shadow), `P` a bay's face, `T` the panels' grey, `G` a display lit, `E` the Power On
/// lamp, `D` dark (the rocker, the badge), `H` white (the Power switch, Enter), `M` light
/// metal, `B` the tape unit's blue button, `R` the emergency switch, `O` its well, `L` a louvre's
/// shadow, `Q` the vent under the tape unit.
pub const ROWS: [&str; SIDE] = [
    "................................",
    "......KKKKKKKKKKKKKKKKKKKK......",
    "......KWWWWWWWWWWWWWWWWWWK......",
    "......KWSSSSSSSSSSSSSSSSCK......",
    "......KWSWWWWWWWWWWSHTESCK......",
    "......KWSPPPPPPPPPPSMTTSCK......",
    "......KWSPPPPPPPPPPSTTTSCK......",
    "......KWSSSSSSSSSSSSSSSSCK......",
    "......KWSSSSSSSSSSSSSSSSCK......",
    "......KWSWWWWWWWWWSGTGGSCK......",
    "......KWSPMMMMMMBPSTTTTSCK......",
    "......KWSPMMMMMMMPSDTTTSCK......",
    "......KWSSSSSSSSSSSDTMMSCK......",
    "......KWSSQSQSQSQSSTTMDSCK......",
    "......KWSSSSSSSSSSSHTTTSCK......",
    "......KWSSSSSSSSSSSSSSSSCK......",
    "......KWCCCCCCCCCCCCCCCCCK......",
    "......KWCCCCCCCCCCCCSRTCCK......",
    "......KWCDDCCCCCCCCCSROCCK......",
    "......KWCDDCCCCCCCCCSOOCCK......",
    "......KWCCCCCCCCCCCCCCCCCK......",
    "......KWCLLLLLLLLLLLLLLCCK......",
    "......KWCWWWWWWWWWWWWWWCCK......",
    "......KWCLLLLLLLLLLLLLLCCK......",
    "......KWCWWWWWWWWWWWWWWCCK......",
    "......KWCLLLLLLLLLLLLLLCCK......",
    "......KWCWWWWWWWWWWWWWWCCK......",
    "......KWCLLLLLLLLLLLLLLCCK......",
    "......KWCCCCCCCCCCCCCCCCCK......",
    "......KWSSSSSSSSSSSSSSSSSK......",
    "......KKKKKKKKKKKKKKKKKKKK......",
    "................................",
];

/// The 9401-150, a character a pixel as [`ROWS`] is: `K` the outline, `U` `A` `N` the case's
/// black (lit, plain, in shadow), `Y` the bays' surround, `F` a drive's face, `B` its blue
/// button, `X` the panel window's ledge (and the tape unit's button), `Z` the smoked window,
/// `G` the display lit, `E` a lamp lit, `H` the power button, `I` the badge, `R` the red foot.
pub const ROWS_150: [&str; SIDE] = [
    "................................",
    "........KKKKKKKKKKKKKKKK........",
    "........KUUUUUUUUUUUUUUK........",
    "........KUYYYYYYYYYYYYNK........",
    "........KUYFFFFFFFFFFYNK........",
    "........KUYFYYYYYYYYFYNK........",
    "........KUYFFFFFFFFBFYNK........",
    "........KUYYYYYYYYYYYYNK........",
    "........KUYFFFFFFFFBFYNK........",
    "........KUYFFFFFFFFFFYNK........",
    "........KUYFXFFFFFFFFYNK........",
    "........KUYYYYYYYYYYYYNK........",
    "........KUYFFFFFFFFFFYNK........",
    "........KUYFFFFFFFFFFYNK........",
    "........KUYYYYYYYYYYYYNK........",
    "........KUYXXXXXXXXXXYNK........",
    "........KUYZGGGZZZZZEYNK........",
    "........KUYZZZZZZZHHZYNK........",
    "........KUYZZZZEZZHHZYNK........",
    "........KUYZZZZZZZZZZYNK........",
    "........KUYYYYYYYYYYYYNK........",
    "........KUUUUUUUUUUUUUNK........",
    "........KUAAAAAAAAAAAANK........",
    "........KUAAAAAAAAAAAANK........",
    "........KUAIIIAIIIIAAANK........",
    "........KUAAAAAAAAAAAANK........",
    "........KUAAAAAAAAAAAANK........",
    "........KUAARRRRRRRRAANK........",
    "........KUAARRRRRRRRAANK........",
    "........KUAARRRRRRRRAANK........",
    "......KKKKKKKKKKKKKKKKKKKK......",
    "................................",
];

/// A character's colour, 0xRRGGBB; 0 for one the icon does not use.
fn colour(c: u8) -> u32 {
    match c {
        b'K' => 0x01_0101,
        b'W' => 0xfb_f8ee,
        b'C' => 0xe2_dccb,
        b'S' => 0xa8_a290,
        b'P' => 0xcf_c8b4,
        b'T' => 0x8f_8979,
        b'G' => 0xae_d41a,
        b'E' => 0x35_d23c,
        b'D' => 0x3b_3933,
        b'H' => 0xff_ffff,
        b'R' => 0xe3_261c,
        b'L' => 0x8f_8875,
        b'B' => 0x2f_6fd6,
        b'M' => 0xd6_d2c6,
        b'Q' => 0x6f_6b5f,
        b'O' => 0xb9_b29e,
        b'U' => 0x56_575c,
        b'A' => 0x2c_2c2f,
        b'N' => 0x18_181a,
        b'Y' => 0x0b_0b0c,
        b'F' => 0x3a_3a3e,
        b'X' => 0x5c_5d62,
        b'Z' => 0x1e_2024,
        b'I' => 0xd0_d0d0,
        _ => 0,
    }
}

/// The icon drawn by `rows`, `scale` times its size: its side, and its pixels as 0xAARRGGBB,
/// clear where it is.
pub fn pixels(rows: &[&str; SIDE], scale: usize) -> (usize, Vec<u32>) {
    let side = SIDE * scale;
    let mut out = Vec::with_capacity(side * side);
    for row in rows {
        let line: Vec<u32> = row.bytes().flat_map(|c| std::iter::repeat(if c == b'.' { 0 } else { 0xff00_0000 | colour(c) }).take(scale)).collect();
        for _ in 0..scale {
            out.extend_from_slice(&line);
        }
    }
    (side, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_is_square_and_every_pixel_has_a_colour() {
        for row in ROWS.iter().chain(ROWS_150.iter()) {
            assert_eq!(row.len(), SIDE, "{row}");
            assert!(row.bytes().all(|c| c == b'.' || colour(c) != 0), "{row}");
        }
        // scaled, each pixel is a block of its colour: the outline's corner, then clear outside it
        let (side, px) = pixels(&ROWS, 4);
        assert_eq!((side, px.len()), (128, 128 * 128));
        assert_eq!(px[4 * 128 + 6 * 4], 0xff01_0101);
        assert_eq!(px[0], 0);
    }
}
