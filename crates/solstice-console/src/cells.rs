//! The buffer as cells a frontend can draw: the EBCDIC decoded, an attribute shown as a blank, non-display hidden,
//! an input field marked.  Both the terminal screen and the window's glass read from here, so the console looks
//! the same however it is drawn.

use crate::core::{is_attribute, Console, FIELD, PROTECT};
use solstice_formats::ebcdic::cp037_char;

const UNDERLINE: u8 = 0x10;
const NONDISPLAY: u8 = 0x02;

/// One cell as drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub underline: bool,
    pub reverse: bool,
}

/// The buffer as cells.  An attribute shows as a blank and sets the look of the cells after it, to the next
/// attribute: X'10' underlines, X'02' hides; a *displayed* input field (the core's rule) with no underline is
/// shown reversed `[I]`, so such a field can be seen.  A non-display field -- the sign-on's password field
/// (X'22') among them -- stays blank, as the real console shows it (no echo).  Bytes below X'40' show blank.
pub fn cells(con: &Console) -> Vec<Cell> {
    let mut out = Vec::with_capacity(con.buffer().len());
    let (mut underline, mut reverse, mut hidden) = (false, false, false);
    for &b in con.buffer().iter() {
        if is_attribute(b) {
            underline = b & UNDERLINE != 0;
            hidden = b & NONDISPLAY != 0;
            reverse = b & FIELD != 0 && b & PROTECT == 0 && !underline && !hidden;
            out.push(Cell { ch: ' ', underline: false, reverse: false });
            continue;
        }
        let ch = if hidden || b < 0x40 { ' ' } else { cp037_char(b) };
        out.push(Cell { ch, underline, reverse });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_show_blank_and_set_the_look_after_them() {
        let mut c = Console::new();
        // a protected heading, an underlined field, the password field (22: non-display, no underline), protected 24
        c.write(&[0, 0], &[0x11, 0, 0, 0x24, 0xC8, 0x11, 0, 3, 0x30, 0xC1, 0x11, 0, 6, 0x22, 0xE2, 0xE3, 0x24, 0x00]);
        let row = &cells(&c)[..18];
        let plain = |ch| Cell { ch, underline: false, reverse: false };
        assert_eq!(row[0], plain(' '), "an attribute is a blank");
        assert_eq!(row[1], plain('H'));
        assert_eq!(row[4], Cell { ch: 'A', underline: true, reverse: false });
        assert_eq!(row[7], plain(' '), "non-display field stays blank, not reversed (no echo)");
        assert_eq!(row[8], plain(' '));
        assert_eq!(row[10], plain(' '), "a null is a blank");
    }
}
