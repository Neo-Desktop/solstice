//! The console's screen in the host terminal: the 16 x 64 buffer framed and centred, the cursor, a status line for
//! the indicators, and the key pop-up, drawn with ANSI escapes (ECMA-48: CUP, ED, EL, SGR 4 underline and 7
//! reverse; DECTCEM for the cursor).  Only the cells that changed are drawn again.

use std::fmt::Write as _;
use std::io::Write;

use solstice_console::{cells, Cell, Console, COLS, ROWS};

/// The frame's size with the status line: 64 + 2 columns, 16 + 2 rows + 1.
pub const WIDTH: usize = COLS + 2;
pub const HEIGHT: usize = ROWS + 3;

/// What the status line shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub read_out: bool,
    pub inhibited: bool,
    pub reset: bool,
    /// The console's Attention indicator: the system has a message for the operator.
    pub attention: bool,
    /// The keymap's state: `M-`, `HEX 4_`.
    pub keys: String,
    /// A passing note ("not an S/38 console key: Dup").
    pub note: String,
    pub host: String,
}

/// The screen as last drawn.
#[derive(Default)]
pub struct Screen {
    prev: Vec<Cell>,
    prev_status: Option<Status>,
    size: (usize, usize),
    /// The key pop-up is up.
    pub popup: Option<&'static [String]>,
    drawn_popup: bool,
}

/// Cursor position, one-based (CUP).
fn at(s: &mut String, x: usize, y: usize) {
    let _ = write!(s, "\x1b[{};{}H", y + 1, x + 1);
}

impl Screen {
    /// Draw `con` and `status` on a terminal of `size` (columns, rows); `full` repaints everything (a resize,
    /// `C-l`).
    pub fn draw(&mut self, out: &mut dyn Write, size: (usize, usize), con: &Console, status: &Status, full: bool) -> std::io::Result<()> {
        let full = full || size != self.size || self.drawn_popup != self.popup.is_some();
        self.size = size;
        let mut s = String::from("\x1b[?25l");
        if size.0 < WIDTH || size.1 < HEIGHT {
            let _ = write!(s, "\x1b[2J\x1b[Hterminal too small: {WIDTH} x {HEIGHT} needed");
            self.prev.clear();
            self.prev_status = None;
            out.write_all(s.as_bytes())?;
            return out.flush();
        }
        let (x0, y0) = ((size.0 - WIDTH) / 2, (size.1 - HEIGHT) / 2);
        if full {
            s.push_str("\x1b[0m\x1b[2J");
            let bar = "-".repeat(COLS);
            at(&mut s, x0, y0);
            let _ = write!(s, "+{bar}+");
            for r in 0..ROWS {
                at(&mut s, x0, y0 + 1 + r);
                s.push('|');
                at(&mut s, x0 + WIDTH - 1, y0 + 1 + r);
                s.push('|');
            }
            at(&mut s, x0, y0 + ROWS + 1);
            let _ = write!(s, "+{bar}+");
            self.prev.clear();
            self.prev_status = None;
        }
        let now = cells(con);
        for (p, cell) in now.iter().enumerate() {
            if self.prev.get(p) == Some(cell) {
                continue;
            }
            at(&mut s, x0 + 1 + p % COLS, y0 + 1 + p / COLS);
            if cell.underline {
                s.push_str("\x1b[4m");
            }
            if cell.reverse {
                s.push_str("\x1b[7m");
            }
            s.push(cell.ch);
            if cell.underline || cell.reverse {
                s.push_str("\x1b[0m");
            }
        }
        self.prev = now;
        if self.prev_status.as_ref() != Some(status) {
            status_line(&mut s, x0, y0 + ROWS + 2, WIDTH, status);
            self.prev_status = Some(status.clone());
        }
        self.drawn_popup = self.popup.is_some();
        if let Some(lines) = self.popup {
            let w = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) + 4;
            let (px, py) = (x0 + WIDTH.saturating_sub(w) / 2, y0 + 1);
            for (i, l) in lines.iter().enumerate() {
                at(&mut s, px, py + i);
                let _ = write!(s, "\x1b[7m  {l:<width$}  \x1b[0m", width = w - 4);
            }
            self.prev.clear(); // the cells under it are drawn again when it goes
        } else {
            let (r, c) = con.cursor_rc();
            at(&mut s, x0 + 1 + c, y0 + 1 + r);
            s.push_str("\x1b[?25h");
        }
        out.write_all(s.as_bytes())?;
        out.flush()
    }
}

/// The status line at (`x`, `y`), `room` columns (the frame's width, so it sits under the frame): READ, INHIBITED,
/// RESET (reversed when lit), the keymap's state and a note, and the host at the frame's right edge (a long note
/// gives way).
fn status_line(s: &mut String, x: usize, y: usize, room: usize, st: &Status) {
    at(s, 0, y);
    s.push_str("\x1b[2K");
    at(s, x, y);
    let mut used = 0;
    for (name, on) in [("READ", st.read_out), ("INHIBITED", st.inhibited), ("RESET", st.reset), ("ATTN", st.attention)] {
        if on {
            let _ = write!(s, "\x1b[7m{name}\x1b[0m ");
        } else {
            let _ = write!(s, "{} ", " ".repeat(name.len()));
        }
        used += name.len() + 1;
    }
    let middle = if st.note.is_empty() { st.keys.clone() } else { format!("{} {}", st.keys, st.note) };
    let left = room.saturating_sub(used + st.host.chars().count() + 1);
    let middle: String = middle.chars().take(left).collect();
    let gap = left - middle.chars().count() + 1;
    let _ = write!(s, "{middle}{}{}", " ".repeat(gap), st.host);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draw_sends_only_what_changed() {
        let mut c = Console::new();
        c.write(&[0, 0], &[0x11, 0, 0, 0x24, 0xC1]);
        let (mut screen, st) = (Screen::default(), Status { host: "h:1".to_string(), ..Status::default() });
        let mut out = Vec::new();
        screen.draw(&mut out, (80, 24), &c, &st, false).unwrap();
        let first = String::from_utf8(out).unwrap();
        assert!(first.contains("\x1b[2J") && first.contains('A') && first.contains("h:1"), "the first draw is whole");
        c.write(&[0, 0], &[0x11, 0, 2, 0xC2]);
        let mut out = Vec::new();
        screen.draw(&mut out, (80, 24), &c, &st, false).unwrap();
        let second = String::from_utf8(out).unwrap();
        assert!(!second.contains("\x1b[2J") && !second.contains("h:1"), "no repaint, no status: {second:?}");
        assert!(second.contains("\x1b[4;11HB"), "the one cell, at row 1 col 2 inside the frame: {second:?}");
        // the status line under the frame: READ at its left edge, the host ending at its right one
        let st = Status { read_out: true, host: "127.0.0.1:23960".to_string(), ..Status::default() };
        let mut out = Vec::new();
        screen.draw(&mut out, (100, 30), &c, &st, false).unwrap();
        let drawn = String::from_utf8(out).unwrap();
        // a 100 x 30 terminal: the frame at column 18 (x0 17), the status line on row 24 (y0 5 + 18 + 1)
        let start = "\x1b[24;18H\x1b[7mREAD\x1b[0m";
        let at = drawn.find(start).expect("READ at the frame's left edge");
        let line = drawn[at + start.len()..].split("\x1b[").next().unwrap();
        let host_end = 17 + "READ".len() + line.find("127.0.0.1:23960").unwrap() + "127.0.0.1:23960".len();
        assert_eq!(host_end, 17 + WIDTH, "the host ends at the frame's right edge: {line:?}");
        // the Attention indicator, after the keyboard's three
        let mut out = Vec::new();
        screen.draw(&mut out, (100, 30), &c, &Status { attention: true, ..st.clone() }, false).unwrap();
        let drawn = String::from_utf8(out).unwrap();
        assert!(drawn.contains("\x1b[7mREAD\x1b[0m                 \x1b[7mATTN\x1b[0m "), "{drawn:?}");
        let mut out = Vec::new();
        screen.draw(&mut out, (60, 24), &c, &st, false).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("terminal too small"));
    }
}
