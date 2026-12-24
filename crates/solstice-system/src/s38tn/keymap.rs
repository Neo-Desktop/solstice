//! PC keys to console keys: tn5250's layout, as any terminal sends it, plus a few of a PC's own (Alt+F1 for Help and
//! Shift+6 for the not sign) wherever a terminal reports them. The
//! keymap holds the state the keys need: Meta armed by Esc or `C-g`, and Hex waiting for its digits.

use solstice_console::{Aid, Key};
use super::keys::{Code, KeyIn};

/// What a key asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// A console key, for the core.
    Key(Key),
    /// Sys Req: the console's attention, sent as its own record (not through the core).
    SysReq,
    /// A keying error the keymap found (Hex's first digit below 4): Reset Required.
    KeyError,
    Redraw,
    Quit,
    ShowKeys,
    /// A tn5250 key the S/38 console has no counterpart for.
    NotConsole(NotConsole),
}

/// A tn5250 key the S/38 console has no counterpart for: the client sends nothing, the status line names it, and
/// the key table lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotConsole {
    Attn,
    Clear,
    Delete,
    Dup,
    End,
    EraseInput,
    FieldExit,
    FieldMinus,
    FieldPlus,
    Home,
    Insert,
    Print,
    TestRequest,
    Toggle,
}

impl NotConsole {
    pub const ALL: [NotConsole; 14] = [NotConsole::Attn, NotConsole::Clear, NotConsole::Delete, NotConsole::Dup, NotConsole::End, NotConsole::EraseInput, NotConsole::FieldExit, NotConsole::FieldMinus, NotConsole::FieldPlus, NotConsole::Home, NotConsole::Insert, NotConsole::Print, NotConsole::TestRequest, NotConsole::Toggle];

    /// The key's name, as tn5250 calls it.
    pub fn name(self) -> &'static str {
        match self {
            NotConsole::Attn => "Attn",
            NotConsole::Clear => "Clear",
            NotConsole::Delete => "Delete",
            NotConsole::Dup => "Dup",
            NotConsole::End => "End",
            NotConsole::EraseInput => "Erase Input",
            NotConsole::FieldExit => "Field Exit",
            NotConsole::FieldMinus => "Field-",
            NotConsole::FieldPlus => "Field+",
            NotConsole::Home => "Home",
            NotConsole::Insert => "Insert",
            NotConsole::Print => "Print",
            NotConsole::TestRequest => "Test Request",
            NotConsole::Toggle => "Toggle",
        }
    }
}

fn cf(n: u8) -> Action {
    Action::Key(Key::Aid(Aid::Cf(n)))
}

fn aid(a: Aid) -> Action {
    Action::Key(Key::Aid(a))
}

/// The keymap and its state.
#[derive(Default)]
pub struct Keymap {
    meta: bool,
    /// Hex for one character (`C-v`, `M-v`).
    hex: bool,
    hex_first: Option<u8>,
}

impl Keymap {
    /// What the status line shows of the keymap's state: `M-`, `HEX`, `HEX 4_`, or nothing.
    pub fn status(&self) -> String {
        match (self.hex, self.hex_first, self.meta) {
            (true, Some(d), _) => format!("HEX {d:X}_"),
            (true, None, _) => "HEX".to_string(),
            (false, _, true) => "M-".to_string(),
            _ => String::new(),
        }
    }

    /// One key event: what it asks for (none, one, or a cancelled key's nothing).
    pub fn feed(&mut self, ev: KeyIn) -> Vec<Action> {
        let (ctrl, alt, shift) = (ev.ctrl, ev.alt, ev.shift);
        if self.hex {
            return self.hex_key(&ev, ctrl || alt);
        }
        if (ev.code == Code::Esc && !ctrl && !alt) || (ctrl && ev.code == Code::Char('g')) {
            self.meta = !self.meta; // a second Esc or C-g cancels it
            return Vec::new();
        }
        if std::mem::take(&mut self.meta) || alt {
            if let Some(out) = self.meta_key(&ev, ctrl) {
                return out;
            }
        }
        self.plain(&ev, ctrl, shift)
    }

    fn start_hex(&mut self) -> Vec<Action> {
        self.hex = true;
        self.hex_first = None;
        Vec::new()
    }

    /// A key while Hex waits for its two digits (SC21-7735-3 ch.2: the first 4-F, the second 0-F). Anything else
    /// cancels Hex, and is not a key itself `[I]`.
    fn hex_key(&mut self, ev: &KeyIn, modified: bool) -> Vec<Action> {
        let digit = match ev.code {
            Code::Char(c) if !modified => c.to_digit(16).map(|d| d as u8),
            _ => None,
        };
        let Some(d) = digit else {
            self.hex = false;
            self.hex_first = None;
            return Vec::new();
        };
        match self.hex_first.take() {
            None if d < 4 => {
                self.hex = false;
                vec![Action::KeyError]
            }
            None => {
                self.hex_first = Some(d);
                Vec::new()
            }
            Some(f) => {
                self.hex = false;
                vec![Action::Key(Key::Hex(f * 16 + d))]
            }
        }
    }

    /// A key with Meta (Esc or `C-g` before it, or Alt): tn5250's `M-` keys. `None`: not one, the key as itself.
    fn meta_key(&mut self, ev: &KeyIn, ctrl: bool) -> Option<Vec<Action>> {
        let one = |a: Action| Some(vec![a]);
        match ev.code {
            Code::Char('j') if ctrl => one(Action::Key(Key::Newline)), // C-M-j
            Code::Enter => one(Action::Key(Key::Newline)),             // C-M-j as a terminal may send C-j
            Code::F(1) => one(aid(Aid::Help)),                         // Alt+F1, Help
            Code::Delete => one(Action::NotConsole(NotConsole::Insert)),
            Code::Char(c) if !ctrl => match c {
                '1'..='9' => one(cf(c as u8 - b'0')),
                '0' => one(cf(10)),
                '-' => one(cf(11)),
                '=' => one(cf(12)),
                '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*' | '(' | ')' | '_' | '+' => {
                    let n = "!@#$%^&*()_+".find(c).unwrap() as u8;
                    one(cf(13 + n))
                }
                'r' | 'R' => one(Action::Key(Key::Reset)),
                's' | 'S' => one(Action::SysReq),
                'h' | 'H' => one(aid(Aid::Help)),
                'l' | 'L' => one(Action::Redraw),
                'v' | 'V' => Some(self.start_hex()),
                '?' => one(Action::ShowKeys),
                'i' => one(Action::NotConsole(NotConsole::Insert)),
                'c' => one(Action::NotConsole(NotConsole::Clear)),
                'x' => one(Action::NotConsole(NotConsole::FieldExit)),
                't' => one(Action::NotConsole(NotConsole::Toggle)),
                'a' => one(Action::NotConsole(NotConsole::Attn)),
                'd' => one(Action::NotConsole(NotConsole::Dup)),
                'm' => one(Action::NotConsole(NotConsole::FieldMinus)),
                _ => Some(Vec::new()),
            },
            _ => None,
        }
    }

    fn plain(&mut self, ev: &KeyIn, ctrl: bool, shift: bool) -> Vec<Action> {
        let a = match ev.code {
            Code::Enter => aid(Aid::Enter),
            Code::Char(c) if ctrl => match c.to_ascii_lowercase() {
                'j' | 'm' => aid(Aid::Enter),
                'd' | 'f' => aid(Aid::RollUp),
                'b' | 'u' => aid(Aid::RollDown),
                'r' => Action::Key(Key::Reset),
                'c' => Action::SysReq,
                'i' => Action::Key(Key::Tab),
                'l' => Action::Redraw,
                'q' => Action::Quit,
                'v' => return self.start_hex(),
                'o' => Action::NotConsole(NotConsole::Home),
                'p' => Action::NotConsole(NotConsole::Print),
                'k' => Action::NotConsole(NotConsole::FieldExit),
                't' => Action::NotConsole(NotConsole::TestRequest),
                'e' => Action::NotConsole(NotConsole::EraseInput),
                'a' => Action::NotConsole(NotConsole::Attn),
                'x' => Action::NotConsole(NotConsole::FieldPlus),
                _ => return Vec::new(),
            },
            // Shift+6 is the not sign, as on a 5250 keyboard
            Code::Char('^') => Action::Key(Key::Char('¬')),
            Code::Char(c) => Action::Key(Key::Char(c)),
            Code::F(n @ 1..=12) => cf(if shift { n + 12 } else { n }),
            Code::F(n @ 13..=24) => cf(n),
            Code::PageDown => aid(Aid::RollUp),
            Code::PageUp => aid(Aid::RollDown),
            Code::Tab => Action::Key(Key::Tab),
            Code::BackTab => Action::Key(Key::Backtab),
            Code::Backspace => Action::Key(Key::Backspace),
            Code::Left => Action::Key(Key::Left),
            Code::Right => Action::Key(Key::Right),
            Code::Up => Action::Key(Key::Up),
            Code::Down => Action::Key(Key::Down),
            Code::Home => Action::NotConsole(NotConsole::Home),
            Code::End => Action::NotConsole(NotConsole::End),
            Code::Insert => Action::NotConsole(NotConsole::Insert),
            Code::Delete => Action::NotConsole(NotConsole::Delete),
            _ => return Vec::new(),
        };
        vec![a]
    }
}

/// The key table's console keys.
const KEYS: &[&str] = &[
    "s38tn keys (tn5250's; M- is Esc or C-g first, or Alt)",
    "",
    "CF1-CF12   F1-F12, M-1 .. M-0 M-- M-=",
    "CF13-CF24  Shift+F1-F12, F13-F24, M-! .. M-) M-_ M-+",
    "Enter      Return, C-j, C-m      New Line   C-M-j",
    "Roll Up    PgDn, C-d, C-f        Roll Down  PgUp, C-b, C-u",
    "Reset      C-r, M-r              Sys Req    C-c, M-s",
    "Help       M-h, Alt+F1           Hex        C-v or M-v, 2 digits",
    "Field Adv  Tab, C-i              Field Back Shift+Tab",
    "Not sign   Shift+6               Cent sign  Hex 4A",
    "Redraw     C-l, M-l              Quit       C-q",
];

/// The key table the `M-?` pop-up shows: the console's keys, then the tn5250 keys it has none for ([`NotConsole`]).
pub fn help() -> &'static [String] {
    static HELP: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    HELP.get_or_init(|| {
        let mut out: Vec<String> = KEYS.iter().map(|l| l.to_string()).collect();
        let mut line = String::from("Not sent  ");
        for (i, k) in NotConsole::ALL.iter().enumerate() {
            let word = format!(" {}{}", k.name(), if i + 1 < NotConsole::ALL.len() { "," } else { "" });
            if line.len() + word.len() > 58 {
                out.push(std::mem::replace(&mut line, " ".repeat(10)));
            }
            line.push_str(&word);
        }
        out.push(line);
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key with modifiers: N none, C Ctrl, A Alt, S Shift.
    #[derive(Clone, Copy)]
    struct M(bool, bool, bool);
    const N: M = M(false, false, false);
    const C: M = M(true, false, false);
    const A: M = M(false, true, false);
    const S: M = M(false, false, true);

    fn ev(code: Code, m: M) -> KeyIn {
        KeyIn { code, ctrl: m.0, alt: m.1, shift: m.2 }
    }

    /// Esc pressed alone, then `e`: an M- key typed slowly.
    fn meta(k: &mut Keymap, e: KeyIn) -> Vec<Action> {
        assert!(k.feed(ev(Code::Esc, N)).is_empty());
        assert_eq!(k.status(), "M-");
        k.feed(e)
    }

    #[test]
    fn tn5250s_layout() {
        let mut k = Keymap::default();
        let ch = Code::Char;
        let rows: Vec<(KeyIn, Action)> = vec![
            (ev(Code::F(1), N), cf(1)),
            (ev(Code::F(12), N), cf(12)),
            (ev(Code::F(3), S), cf(15)),
            (ev(Code::F(24), N), cf(24)),
            (ev(Code::Enter, N), aid(Aid::Enter)),
            (ev(ch('j'), C), aid(Aid::Enter)),
            (ev(ch('m'), C), aid(Aid::Enter)),
            (ev(Code::PageDown, N), aid(Aid::RollUp)),
            (ev(ch('d'), C), aid(Aid::RollUp)),
            (ev(ch('f'), C), aid(Aid::RollUp)),
            (ev(Code::PageUp, N), aid(Aid::RollDown)),
            (ev(ch('b'), C), aid(Aid::RollDown)),
            (ev(ch('u'), C), aid(Aid::RollDown)),
            (ev(ch('r'), C), Action::Key(Key::Reset)),
            (ev(ch('c'), C), Action::SysReq),
            (ev(Code::Tab, N), Action::Key(Key::Tab)),
            (ev(ch('i'), C), Action::Key(Key::Tab)),
            (ev(Code::BackTab, S), Action::Key(Key::Backtab)),
            (ev(Code::Backspace, N), Action::Key(Key::Backspace)),
            (ev(Code::Left, N), Action::Key(Key::Left)),
            (ev(Code::Down, N), Action::Key(Key::Down)),
            (ev(ch('l'), C), Action::Redraw),
            (ev(ch('q'), C), Action::Quit),
            (ev(ch('^'), S), Action::Key(Key::Char('¬'))),
            (ev(ch('a'), N), Action::Key(Key::Char('a'))),
            (ev(ch('A'), S), Action::Key(Key::Char('A'))),
            (ev(ch('a'), C), Action::NotConsole(NotConsole::Attn)),
            (ev(ch('k'), C), Action::NotConsole(NotConsole::FieldExit)),
            (ev(ch('x'), C), Action::NotConsole(NotConsole::FieldPlus)),
            (ev(Code::Home, N), Action::NotConsole(NotConsole::Home)),
            (ev(Code::Insert, N), Action::NotConsole(NotConsole::Insert)),
        ];
        for (e, want) in rows {
            assert_eq!(k.feed(e), vec![want.clone()], "{e:?}");
        }
        assert!(k.feed(ev(ch('z'), C)).is_empty(), "a C- key tn5250 has no use for is nothing");
    }

    #[test]
    fn meta_keys_by_esc_by_c_g_and_by_alt() {
        let mut k = Keymap::default();
        let ch = Code::Char;
        let digits = ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '-', '=', '!', '@', '#', '$', '%', '^', '&', '*', '(', ')', '_', '+'];
        for (n, c) in digits.iter().enumerate() {
            assert_eq!(meta(&mut k, ev(ch(*c), N)), vec![cf(n as u8 + 1)], "M-{c}");
            assert_eq!(k.feed(ev(ch(*c), A)), vec![cf(n as u8 + 1)], "Alt+{c}");
        }
        assert_eq!(meta(&mut k, ev(ch('r'), N)), vec![Action::Key(Key::Reset)]);
        assert_eq!(meta(&mut k, ev(ch('s'), N)), vec![Action::SysReq]);
        assert_eq!(meta(&mut k, ev(ch('h'), N)), vec![aid(Aid::Help)]);
        assert_eq!(meta(&mut k, ev(ch('l'), N)), vec![Action::Redraw]);
        assert_eq!(meta(&mut k, ev(ch('?'), N)), vec![Action::ShowKeys]);
        assert_eq!(meta(&mut k, ev(ch('j'), C)), vec![Action::Key(Key::Newline)], "C-M-j");
        assert_eq!(meta(&mut k, ev(Code::Enter, N)), vec![Action::Key(Key::Newline)]);
        assert_eq!(meta(&mut k, ev(ch('d'), N)), vec![Action::NotConsole(NotConsole::Dup)]);
        assert_eq!(meta(&mut k, ev(ch('x'), N)), vec![Action::NotConsole(NotConsole::FieldExit)]);
        assert_eq!(k.feed(ev(Code::F(1), A)), vec![aid(Aid::Help)], "Alt+F1 is Help");
        assert_eq!(meta(&mut k, ev(Code::Left, N)), vec![Action::Key(Key::Left)], "M- on a key it means nothing for");
        // C-g arms it too, and a second Esc or C-g cancels it
        assert!(k.feed(ev(ch('g'), C)).is_empty());
        assert_eq!(k.feed(ev(ch('s'), N)), vec![Action::SysReq]);
        k.feed(ev(Code::Esc, N));
        k.feed(ev(Code::Esc, N));
        assert_eq!(k.status(), "");
        assert_eq!(k.feed(ev(ch('s'), N)), vec![Action::Key(Key::Char('s'))]);
        assert!(k.feed(ev(Code::Esc, S)).is_empty(), "Shift+Esc is Esc");
        assert_eq!(k.status(), "M-");
    }

    #[test]
    fn hex_by_c_v_takes_two_digits_once() {
        let mut k = Keymap::default();
        let ch = Code::Char;
        assert!(k.feed(ev(ch('v'), C)).is_empty());
        assert_eq!(k.status(), "HEX");
        assert!(k.feed(ev(ch('4'), N)).is_empty());
        assert_eq!(k.status(), "HEX 4_");
        assert_eq!(k.feed(ev(ch('a'), N)), vec![Action::Key(Key::Hex(0x4A))]);
        assert_eq!(k.status(), "");
        assert_eq!(k.feed(ev(ch('a'), N)), vec![Action::Key(Key::Char('a'))], "one character only");
        // M-v, a first digit below 4, a key that cancels
        meta(&mut k, ev(ch('v'), N));
        assert_eq!(k.feed(ev(ch('3'), N)), vec![Action::KeyError]);
        k.feed(ev(ch('v'), C));
        k.feed(ev(ch('C'), N));
        assert!(k.feed(ev(Code::Enter, N)).is_empty(), "Enter cancels Hex and is not itself");
        assert_eq!(k.status(), "");
    }
}
