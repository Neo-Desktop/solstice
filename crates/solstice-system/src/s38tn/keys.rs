//! The keyboard as a terminal sends it: bytes to keys.  Control bytes, UTF-8 characters, and the escape sequences
//! of xterm and its kind (ECMA-48 CSI `ESC [` and SS3 `ESC O`, with xterm's modifier parameter: 2 Shift, 3 Alt,
//! 5 Ctrl, and their sums) and of the Linux console (`ESC [ [ A`.. for F1-F5).
//!
//! An `ESC` that does not begin a sequence is the Esc key, and the bytes after it are keys of their own: Alt+x,
//! which such a terminal sends as `ESC x`, so arrives as Esc then x, and tn5250's Meta prefix reads both the same
//! way.  A sequence cut at the end of a read is kept for the next one, as are the first bytes of a UTF-8
//! character; an `ESC` alone at the end of a read is the Esc key.

/// A key, as the terminal names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Esc,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    F(u8),
}

/// A key and the modifiers the terminal said were held.  A control byte is its letter with `ctrl`
/// (`C-a` is `Char('a')`, ctrl).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyIn {
    pub code: Code,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl KeyIn {
    pub fn plain(code: Code) -> KeyIn {
        KeyIn { code, ctrl: false, alt: false, shift: false }
    }

    pub fn ctrl(c: char) -> KeyIn {
        KeyIn { code: Code::Char(c), ctrl: true, alt: false, shift: false }
    }

    /// xterm's modifier parameter: 1 + (1 Shift, 2 Alt, 4 Ctrl).
    fn modified(code: Code, m: u32) -> KeyIn {
        let bits = m.saturating_sub(1);
        KeyIn { code, shift: bits & 1 != 0, alt: bits & 2 != 0, ctrl: bits & 4 != 0 }
    }
}

const ESC: u8 = 0x1b;

/// The decoder, with what an earlier read left unfinished.
#[derive(Default)]
pub struct Keys {
    held: Vec<u8>,
}

impl Keys {
    /// The keys in `bytes`, with whatever the last read left.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<KeyIn> {
        let mut b = std::mem::take(&mut self.held);
        b.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            match decode(&b[i..]) {
                Step::Key(k, n) => {
                    out.push(k);
                    i += n;
                }
                Step::Skip(n) => i += n,
                Step::More => {
                    self.held = b[i..].to_vec();
                    break;
                }
            }
        }
        out
    }
}

enum Step {
    Key(KeyIn, usize),
    /// Bytes that are no key (a sequence not known, a stray byte).
    Skip(usize),
    /// The bytes so far begin a sequence or a character: wait for the rest.
    More,
}

fn decode(b: &[u8]) -> Step {
    let c = b[0];
    match c {
        ESC => escape(b),
        b'\r' => Step::Key(KeyIn::plain(Code::Enter), 1),
        b'\t' => Step::Key(KeyIn::plain(Code::Tab), 1),
        0x7f | 0x08 => Step::Key(KeyIn::plain(Code::Backspace), 1),
        // C-a .. C-z (C-j is 0A, C-m 0D: Return above, C-i Tab, C-h Backspace)
        0x01..=0x1a => Step::Key(KeyIn::ctrl((b'a' + c - 1) as char), 1),
        0x00 | 0x1c..=0x1f => Step::Skip(1),
        0x20..=0x7e => Step::Key(KeyIn::plain(Code::Char(c as char)), 1),
        _ => utf8(b),
    }
}

fn utf8(b: &[u8]) -> Step {
    let n = match b[0] {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => return Step::Skip(1),
    };
    if b.len() < n {
        return Step::More;
    }
    match std::str::from_utf8(&b[..n]).ok().and_then(|s| s.chars().next()) {
        Some(ch) => Step::Key(KeyIn::plain(Code::Char(ch)), n),
        None => Step::Skip(1),
    }
}

fn escape(b: &[u8]) -> Step {
    match b.get(1) {
        // an Esc alone at the end of the read is the key: a sequence comes whole from a terminal
        None => Step::Key(KeyIn::plain(Code::Esc), 1),
        Some(b'[') => csi(b),
        Some(b'O') => ss3(b),
        // Esc, and the next byte a key of its own (Alt+x is ESC x)
        Some(_) => Step::Key(KeyIn::plain(Code::Esc), 1),
    }
}

/// `ESC [` parameters final.
fn csi(b: &[u8]) -> Step {
    // the Linux console's F1-F5: ESC [ [ A .. E
    if b.get(2) == Some(&b'[') {
        return match b.get(3) {
            None => Step::More,
            Some(f @ b'A'..=b'E') => Step::Key(KeyIn::plain(Code::F(f - b'A' + 1)), 4),
            Some(_) => Step::Skip(4),
        };
    }
    let mut i = 2;
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b';') {
        i += 1;
    }
    let Some(&fin) = b.get(i) else { return Step::More };
    let n = i + 1;
    let params: Vec<u32> = std::str::from_utf8(&b[2..i]).unwrap_or("").split(';').map(|p| p.parse().unwrap_or(0)).collect();
    let first = params.first().copied().unwrap_or(0);
    let m = params.get(1).copied().unwrap_or(1);
    let code = match fin {
        b'A' => Code::Up,
        b'B' => Code::Down,
        b'C' => Code::Right,
        b'D' => Code::Left,
        b'H' => Code::Home,
        b'F' => Code::End,
        b'Z' => return Step::Key(KeyIn { code: Code::BackTab, shift: true, ..KeyIn::plain(Code::BackTab) }, n),
        b'P' => Code::F(1),
        b'Q' => Code::F(2),
        b'R' => Code::F(3),
        b'S' => Code::F(4),
        b'~' => match first {
            1 | 7 => Code::Home,
            2 => Code::Insert,
            3 => Code::Delete,
            4 | 8 => Code::End,
            5 => Code::PageUp,
            6 => Code::PageDown,
            11..=15 => Code::F((first - 10) as u8),
            17..=21 => Code::F((first - 11) as u8),
            23..=26 => Code::F((first - 12) as u8),
            28 | 29 => Code::F((first - 13) as u8),
            31..=34 => Code::F((first - 14) as u8),
            _ => return Step::Skip(n),
        },
        _ => return Step::Skip(n),
    };
    Step::Key(KeyIn::modified(code, m), n)
}

/// `ESC O` final, or with xterm's modifier `ESC O 1 ; m` final (some terminals' F1-F4).
fn ss3(b: &[u8]) -> Step {
    let mut i = 2;
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b';') {
        i += 1;
    }
    let Some(&fin) = b.get(i) else { return Step::More };
    let m = std::str::from_utf8(&b[2..i]).unwrap_or("").rsplit(';').next().and_then(|p| p.parse().ok()).unwrap_or(1);
    let code = match fin {
        b'P' => Code::F(1),
        b'Q' => Code::F(2),
        b'R' => Code::F(3),
        b'S' => Code::F(4),
        b'A' => Code::Up,
        b'B' => Code::Down,
        b'C' => Code::Right,
        b'D' => Code::Left,
        b'H' => Code::Home,
        b'F' => Code::End,
        b'M' => Code::Enter, // the keypad's Enter in application mode
        _ => return Step::Skip(i + 1),
    };
    Step::Key(KeyIn::modified(code, m), i + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(b: &[u8]) -> Vec<KeyIn> {
        Keys::default().feed(b)
    }
    fn p(c: Code) -> KeyIn {
        KeyIn::plain(c)
    }
    fn shift(c: Code) -> KeyIn {
        KeyIn { shift: true, ..p(c) }
    }

    #[test]
    fn control_bytes_are_their_keys() {
        assert_eq!(keys(b"\r\t\x7f\x08"), [p(Code::Enter), p(Code::Tab), p(Code::Backspace), p(Code::Backspace)]);
        assert_eq!(keys(b"\x01\x03\x0a\x11\x16"), [KeyIn::ctrl('a'), KeyIn::ctrl('c'), KeyIn::ctrl('j'), KeyIn::ctrl('q'), KeyIn::ctrl('v')]);
        assert_eq!(keys(b"\x00\x1c"), [], "C-@ and C-\\ are no keys here");
    }

    #[test]
    fn characters_ascii_and_utf8_even_split_across_reads() {
        assert_eq!(keys("a¬é".as_bytes()), [p(Code::Char('a')), p(Code::Char('¬')), p(Code::Char('é'))]);
        let mut k = Keys::default();
        let e = "é".as_bytes();
        assert_eq!(k.feed(&e[..1]), []);
        assert_eq!(k.feed(&e[1..]), [p(Code::Char('é'))]);
    }

    #[test]
    fn xterm_and_vt_sequences() {
        let rows: &[(&[u8], KeyIn)] = &[
            (b"\x1b[A", p(Code::Up)),
            (b"\x1b[D", p(Code::Left)),
            (b"\x1bOB", p(Code::Down)),
            (b"\x1b[H", p(Code::Home)),
            (b"\x1b[1~", p(Code::Home)),
            (b"\x1b[4~", p(Code::End)),
            (b"\x1b[2~", p(Code::Insert)),
            (b"\x1b[3~", p(Code::Delete)),
            (b"\x1b[5~", p(Code::PageUp)),
            (b"\x1b[6~", p(Code::PageDown)),
            (b"\x1b[Z", shift(Code::BackTab)),
            (b"\x1bOP", p(Code::F(1))),
            (b"\x1bOS", p(Code::F(4))),
            (b"\x1b[15~", p(Code::F(5))),
            (b"\x1b[17~", p(Code::F(6))),
            (b"\x1b[21~", p(Code::F(10))),
            (b"\x1b[23~", p(Code::F(11))),
            (b"\x1b[24~", p(Code::F(12))),
            (b"\x1b[25~", p(Code::F(13))),
            (b"\x1b[34~", p(Code::F(20))),
            (b"\x1b[1;2P", shift(Code::F(1))),
            (b"\x1bO2Q", shift(Code::F(2))),
            (b"\x1b[15;2~", shift(Code::F(5))),
            (b"\x1b[24;2~", shift(Code::F(12))),
            (b"\x1b[1;3P", KeyIn { alt: true, ..p(Code::F(1)) }),
            (b"\x1b[1;5C", KeyIn { ctrl: true, ..p(Code::Right) }),
            (b"\x1b[[A", p(Code::F(1))),
            (b"\x1b[[E", p(Code::F(5))),
            (b"\x1bOM", p(Code::Enter)),
        ];
        for (bytes, want) in rows {
            assert_eq!(keys(bytes), [*want], "{bytes:?}");
        }
        assert_eq!(keys(b"\x1b[99~x"), [p(Code::Char('x'))], "an unknown sequence is skipped whole");
    }

    #[test]
    fn esc_alone_and_alt_as_esc_then_the_key() {
        assert_eq!(keys(b"\x1b"), [p(Code::Esc)]);
        assert_eq!(keys(b"\x1br"), [p(Code::Esc), p(Code::Char('r'))]);
        assert_eq!(keys(b"\x1b\x1b"), [p(Code::Esc), p(Code::Esc)]);
        assert_eq!(keys(b"\x1b\x0a"), [p(Code::Esc), KeyIn::ctrl('j')], "C-M-j");
    }

    #[test]
    fn a_sequence_cut_at_the_end_of_a_read_waits_for_the_rest() {
        let mut k = Keys::default();
        assert_eq!(k.feed(b"a\x1b[1"), [p(Code::Char('a'))]);
        assert_eq!(k.feed(b"5~"), [p(Code::F(5))]);
        assert_eq!(k.feed(b"\x1bO"), []);
        assert_eq!(k.feed(b"P"), [p(Code::F(1))]);
    }
}
