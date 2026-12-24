//! The System/38 console as a terminal, for the console client (`solstice s38tn`): the operator's side of the
//! native protocol, run on the records the client is sent.
//!
//! The console's buffer, cursor and keyboard lock are a
//! [`ConsoleDevice`](solstice_machine_impi::s38_console::ConsoleDevice), and the system's records go through
//! the device's own functions: a write through [`ConsoleDevice::write`] and [`ConsoleDevice::keyboard`], a read's
//! byte B through `keyboard`, the reply through [`ConsoleDevice::read_modified_data`].  So the client holds the
//! buffer as the device does, the repeat-to-address order, the erase and reset-MDT bits, the address wrap and the
//! keyboard's lock and unlock included.  What is kept here is the operator's: the keys, the fields they type
//! into, Reset Required.  Marks: `[I]` inferred or chosen, not measured.
//!
//! - [`Console::write`]: a write (01) as the device gets it, command/response bytes A-F then the data.
//! - [`Console::read`]: a Read Modified begun, its command/response bytes (byte B X'10' unlocks the keyboard).
//! - [`Console::press`]: one key (Hex included: [`Key::Hex`]). An attention key returns the read-modified reply:
//!   the AID, the cursor's row and column, then `11 rr cc` and the cells of each field whose MDT is on (a field
//!   the operator typed into has its MDT set, as [`ConsoleDevice::key`] sets it).
//! - [`Console::load`]: the whole console from a screen record (a resync).
//!
//! Fields `[I]`, from the screens SM1 and CPF send: an input field is an attribute with [`FIELD`] (X'1A') and
//! not [`PROTECT`] (X'04'), up to the next attribute; [`MDT`] (X'08') sends a field back even if not keyed (28 38:
//! CPF's defaults *NO, G). 30 is SM1's prompt field (34 while it works on an entry), 28 the VMC's, 22 QCTL's
//! password field.

use solstice_formats::ebcdic::{cp037_byte, cp037_char};
use solstice_machine_impi::s38_console::{self, ConsoleDevice};

/// The buffer: 16 rows of 64 positions, addressed row x 64 + column.
pub const ROWS: usize = s38_console::ROWS;
pub const COLS: usize = s38_console::COLS;
pub const SIZE: usize = ROWS * COLS;

/// Attribute bits `[I]`.
pub const FIELD: u8 = 0x1A;
pub const PROTECT: u8 = 0x04;
pub const MDT: u8 = 0x08;

/// A blank cell.
const BLANK: u8 = 0x40;

pub fn is_attribute(b: u8) -> bool {
    (0x20..0x40).contains(&b)
}

/// An attention key, by its AID (SM1's key table, #S1C00MD +37C4).  System Request is not one: it is its own
/// record ([`native::SYS_REQ`](crate::native::SYS_REQ)), the device's
/// [`ConsoleDevice::sys_req`], and the client sends it as that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aid {
    Enter,
    Help,
    RollUp,
    RollDown,
    /// CF1-CF24.
    Cf(u8),
}

impl Aid {
    pub fn code(self) -> u8 {
        match self {
            Aid::Enter => 0xF1,
            Aid::Help => 0xF3,
            Aid::RollUp => 0xF5,
            Aid::RollDown => 0xF4,
            Aid::Cf(n) if n <= 12 => 0x30 + n,
            Aid::Cf(n) => 0xA4 + n,
        }
    }
}

/// One key as the operator presses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    /// A character, typed at the cursor.
    Char(char),
    Aid(Aid),
    Reset,
    Tab,
    Backtab,
    Newline,
    Left,
    /// Moves left, as Left (it erases nothing) `[I]`.
    Backspace,
    Right,
    Up,
    Down,
    /// A character keyed with Hex and two hex digits, by its EBCDIC code: it goes in at the cursor, which stays put
    /// (SC21-7735-3 ch.2: a diacritic can then be keyed over it). Outside an input field, a keyboard error.
    Hex(u8),
}

impl Key {
    /// A key by its name: `enter`, `help`, `rollup`, `rolldown`, `cf1` to `cf24`, `reset`, `tab`, `backtab`,
    /// `newline`, `left`, `backspace`, `right`, `up`, `down`.
    pub fn named(name: &str) -> Option<Key> {
        Some(match name {
            "enter" => Key::Aid(Aid::Enter),
            "help" => Key::Aid(Aid::Help),
            "rollup" => Key::Aid(Aid::RollUp),
            "rolldown" => Key::Aid(Aid::RollDown),
            "reset" => Key::Reset,
            "tab" => Key::Tab,
            "backtab" => Key::Backtab,
            "newline" => Key::Newline,
            "left" => Key::Left,
            "backspace" => Key::Backspace,
            "right" => Key::Right,
            "up" => Key::Up,
            "down" => Key::Down,
            _ => match name.strip_prefix("cf").and_then(|n| n.parse::<u8>().ok()) {
                Some(n @ 1..=24) => Key::Aid(Aid::Cf(n)),
                _ => return None,
            },
        })
    }
}

/// An input field: its first cell (a buffer address) and its length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub start: usize,
    pub len: usize,
}

#[derive(Clone, Debug)]
pub struct Console {
    /// The buffer, the cursor and the keyboard lock (Input Inhibited), as the device holds them.
    dev: ConsoleDevice,
    reset_required: bool,
    /// The alarm came on, and the frontend has not been told yet ([`Console::take_sound`]).
    sound: bool,
}

impl Default for Console {
    fn default() -> Self {
        Self::new()
    }
}

impl Console {
    /// A blank console, its keyboard open until the system says otherwise.
    pub fn new() -> Console {
        let mut dev = ConsoleDevice::default();
        dev.keyboard_locked = false;
        Console { dev, reset_required: false, sound: false }
    }

    pub fn buffer(&self) -> &[u8; SIZE] {
        &self.dev.buffer
    }

    /// The cursor, a buffer address.
    pub fn cursor(&self) -> usize {
        self.dev.cursor
    }

    /// The cursor as (row, column).
    pub fn cursor_rc(&self) -> (usize, usize) {
        (self.dev.cursor / COLS, self.dev.cursor % COLS)
    }

    /// Input Inhibited: the device's keyboard lock, set by an attention key and by a write's or read's byte B X'20',
    /// cleared by its X'10'.
    pub fn inhibited(&self) -> bool {
        self.dev.keyboard_locked
    }

    /// The Attention indicator: the system has a message for the operator (SC21-7735-3 p.2-3).  A write's
    /// control value sets it on and off ([`ConsoleDevice::indicators`]).
    #[allow(clippy::misnamed_getters)] // the device's `attention` is the channel's, another thing
    pub fn attention(&self) -> bool {
        self.dev.attention_light
    }

    /// The audible alarm is on, as a write's control value last set it.  What it sounds like is the
    /// frontend's: the real console's sounds until the operator answers, a 5251's buzzes briefly
    /// (SC21-7735-3 p.11-8).
    pub fn alarm(&self) -> bool {
        self.dev.alarm
    }

    /// Whether the alarm came on since this was last asked: for a frontend that sounds it once (a
    /// terminal's bell), or begins to sound it.
    pub fn take_sound(&mut self) -> bool {
        std::mem::take(&mut self.sound)
    }

    /// A keyboard error: until Reset.
    pub fn reset_required(&self) -> bool {
        self.reset_required
    }

    /// A keying error the frontend finds itself (Hex's first digit below 4, SC21-7735-3 ch.2): Reset Required.
    pub fn keyboard_error(&mut self) {
        self.reset_required = true;
    }

    /// How many writes the console has taken.
    pub fn writes(&self) -> u64 {
        self.dev.writes
    }

    // ---- the system's side, through the device's own functions

    /// A write (01): its command/response bytes A-F (byte A the erase and reset-MDT bits, byte B the keyboard)
    /// and its data stream.  Missing bytes are zero.
    pub fn write(&mut self, cr: &[u8], stream: &[u8]) {
        let byte = |i: usize| cr.get(i).copied().unwrap_or(0);
        self.dev.write(byte(0), stream);
        self.dev.keyboard(byte(1));
        let was = self.dev.alarm;
        self.dev.indicators(byte(1));
        self.sound |= self.dev.alarm && !was;
    }

    /// A Read Modified begun: its command/response bytes A-F; byte B locks or unlocks the keyboard as a write's does.
    pub fn read(&mut self, cr: &[u8]) {
        self.dev.keyboard(cr.get(1).copied().unwrap_or(0));
    }

    /// The whole console from a screen record: the buffer (a shorter one fills from the start, the rest left
    /// blank), the cursor and the keyboard lock; the alarm and the Attention indicator stay as they are
    /// ([`Console::load_indicators`] sets them).  Reset Required is the operator's and stays.
    pub fn load(&mut self, buffer: &[u8], cursor: (usize, usize), locked: bool) {
        self.dev.buffer = [BLANK; SIZE];
        let n = buffer.len().min(SIZE);
        self.dev.buffer[..n].copy_from_slice(&buffer[..n]);
        self.dev.cursor = (cursor.0 * COLS + cursor.1) % SIZE;
        self.dev.keyboard_locked = locked;
    }

    /// The alarm and the Attention indicator from a screen record.  An alarm the record finds on and the
    /// console had off has come on, as when a write turns it on.
    pub fn load_indicators(&mut self, alarm: bool, attention: bool) {
        self.sound |= alarm && !self.dev.alarm;
        self.dev.alarm = alarm;
        self.dev.attention_light = attention;
    }

    // ---- the screen

    /// The input fields: the cells after an attribute with [`FIELD`] and not [`PROTECT`], up to the next attribute
    /// `[I]`. SM1 leaves nulls (00) in a field's empty cells.
    pub fn fields(&self) -> Vec<Field> {
        let s = &self.dev.buffer;
        let mut out = Vec::new();
        for (p, &a) in s.iter().enumerate() {
            if is_attribute(a) && a & FIELD != 0 && a & PROTECT == 0 {
                let mut e = p + 1;
                while e < SIZE && !is_attribute(s[e]) {
                    e += 1;
                }
                if e > p + 1 {
                    out.push(Field { start: p + 1, len: e - p - 1 });
                }
            }
        }
        out
    }

    pub fn field_at(&self, p: usize) -> Option<Field> {
        self.fields().into_iter().find(|f| f.start <= p && p < f.start + f.len)
    }

    /// The rows as text: bytes below X'40' (attributes, nulls) show as blanks.
    pub fn rows(&self) -> Vec<String> {
        self.dev
            .buffer
            .chunks(COLS)
            .map(|row| row.iter().map(|&b| if b < BLANK { ' ' } else { cp037_char(b) }).collect())
            .collect()
    }

    pub fn text(&self) -> String {
        self.rows().join("\n")
    }

    // ---- the operator, at the keyboard

    /// A character into the field at the cursor: the field's MDT goes on, as the device's
    /// [`ConsoleDevice::key`] sets it for typed data.  `None`: not in a field, or the keyboard is locked.
    fn key_in(&mut self, b: u8) -> Option<Field> {
        let f = self.field_at(self.dev.cursor).filter(|_| !self.dev.keyboard_locked)?;
        self.dev.buffer[self.dev.cursor] = b;
        self.dev.buffer[f.start - 1] |= MDT;
        Some(f)
    }

    /// One key. An attention key returns its read-modified reply, for the device to queue for the next read.
    pub fn press(&mut self, key: &Key) -> Option<Vec<u8>> {
        if *key == Key::Reset {
            // a keyboard error; Input Inhibited is the system's, until a write or read unlocks the keyboard `[I]`
            self.reset_required = false;
            return None;
        }
        if self.reset_required || self.dev.keyboard_locked && matches!(key, Key::Aid(_)) {
            return None;
        }
        match key {
            Key::Char(c) => {
                let Some(f) = cp037_byte(*c).and_then(|b| self.key_in(b)) else {
                    self.reset_required = true;
                    return None;
                };
                let p = self.dev.cursor;
                self.dev.cursor = if p + 1 < f.start + f.len { p + 1 } else { self.next_field(p, true) };
            }
            Key::Hex(b) => {
                if self.key_in(*b).is_none() {
                    self.reset_required = true;
                    return None;
                }
            }
            Key::Aid(aid) => {
                // the keyboard locks until the system unlocks it, as the device's does on a key
                self.dev.keyboard_locked = true;
                let (row, col) = self.cursor_rc();
                return Some(self.dev.read_modified_data(s38_console::Key { aid: aid.code(), row: row as u8, col: col as u8 }));
            }
            Key::Tab => self.dev.cursor = self.next_field(self.dev.cursor, true),
            Key::Backtab => {
                self.dev.cursor = match self.field_at(self.dev.cursor) {
                    Some(f) if self.dev.cursor > f.start => f.start,
                    _ => self.next_field(self.dev.cursor, false),
                }
            }
            Key::Newline => self.dev.cursor = self.next_field((self.dev.cursor / COLS + 1) * COLS - 1, true),
            Key::Left | Key::Backspace => self.dev.cursor = (self.dev.cursor + SIZE - 1) % SIZE,
            Key::Right => self.dev.cursor = (self.dev.cursor + 1) % SIZE,
            Key::Up => self.dev.cursor = (self.dev.cursor + SIZE - COLS) % SIZE,
            Key::Down => self.dev.cursor = (self.dev.cursor + COLS) % SIZE,
            Key::Reset => {}
        }
        None
    }

    /// The next field's first cell after `p` (or before it, backwards), wrapping; `p` with no fields.
    fn next_field(&self, p: usize, forward: bool) -> usize {
        let starts: Vec<usize> = self.fields().iter().map(|f| f.start).collect();
        let (Some(&first), Some(&last)) = (starts.first(), starts.last()) else { return p };
        if forward {
            starts.iter().copied().find(|&s| s > p).unwrap_or(first)
        } else {
            starts.iter().copied().rev().find(|&s| s < p).unwrap_or(last)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SBA: u8 = 0x11;
    const IC: u8 = 0x13;
    const RA: u8 = 0x02;

    fn keys(c: &mut Console, ks: &[Key]) -> Vec<Vec<u8>> {
        ks.iter().filter_map(|k| c.press(k)).collect()
    }

    /// SM1's "1 0101" prompt: a field of two cells after attribute 30, a protected 34 below it, the cursor in the
    /// field; byte B X'10' opens the keyboard.
    fn sm1_prompt() -> Console {
        let mut c = Console::new();
        c.write(&[0, 0x10], &[SBA, 4, 0, 0x30, 0x40, 0x40, 0x24, SBA, 6, 0, 0x34, 0x40, 0x24, SBA, 4, 1, IC]);
        c
    }

    #[test]
    fn the_operator_keys_02_and_enter_at_sm1s_prompt() {
        let mut c = sm1_prompt();
        assert_eq!(c.fields(), vec![Field { start: 4 * 64 + 1, len: 2 }], "34 is protected, not a field");
        assert_eq!(c.cursor(), 4 * 64 + 1);
        let r = keys(&mut c, &[Key::Char('0'), Key::Char('2'), Key::Aid(Aid::Enter)]);
        assert_eq!(r, vec![vec![0xF1, 4, 1, SBA, 4, 1, 0xF0, 0xF2]]);
        assert!(c.inhibited());
    }

    #[test]
    fn reset_clears_a_keyboard_error_but_not_input_inhibited() {
        let mut c = sm1_prompt();
        keys(&mut c, &[Key::Aid(Aid::Enter), Key::Char('X')]);
        assert!(c.reset_required());
        c.press(&Key::Reset);
        assert!(!c.reset_required() && c.inhibited());
        assert!(keys(&mut c, &[Key::Aid(Aid::Enter)]).is_empty(), "keys meanwhile are lost");
        c.write(&[0, 0], &[SBA, 4, 0, 0x30]);
        assert!(c.inhibited(), "a write without byte B X'10' leaves the keyboard locked");
        c.read(&[0, 0x30, 0, 0, 0, 0]);
        assert!(!c.inhibited(), "the operator's read (B X'30') unlocks it");
    }

    #[test]
    fn cf_keys_have_sm1s_aids() {
        assert_eq!([1, 12, 13, 24].map(|n| Aid::Cf(n).code()), [0x31, 0x3C, 0xB1, 0xBC]);
        assert_eq!(Key::named("cf13"), Some(Key::Aid(Aid::Cf(13))));
        assert_eq!(Key::named("cf25"), None);
        assert_eq!(Key::named("sysreq"), None, "System Request is its own record, not a key");
    }

    #[test]
    fn a_screen_loads_back() {
        let mut c = sm1_prompt();
        keys(&mut c, &[Key::Char('7')]);
        let mut d = Console::new();
        d.load(c.buffer(), c.cursor_rc(), c.inhibited());
        assert_eq!((d.buffer(), d.cursor(), d.inhibited()), (c.buffer(), c.cursor(), c.inhibited()));
        assert_eq!(d.press(&Key::Aid(Aid::Enter)), c.press(&Key::Aid(Aid::Enter)));
    }

    /// The same writes, given to the device and to the client, leave the same buffer, cursor and keyboard: the
    /// repeat-to-address order, byte A's erase (X'04'), erase unprotected (X'02') and reset MDTs (X'01'), an
    /// address past the buffer, byte B's lock (X'20') and unlock (X'10'), and a write with no IC (the cursor
    /// stays).
    #[test]
    fn the_client_holds_the_buffer_the_device_does() {
        let writes: Vec<(Vec<u8>, Vec<u8>)> = vec![
            // a whole screen: a heading, RA of dashes across row 1, a field at row 3 with data, the cursor in it
            (vec![0x04, 0x10, 0, 0, 0, 0], vec![SBA, 0, 0, 0x24, 0xC8, 0xC9, RA, 1, 63, 0x60, SBA, 3, 0, 0x38, 0xC1, 0xC2, 0x40, 0x24, SBA, 3, 1, IC]),
            // the message line, no IC, the keyboard locked
            (vec![0x00, 0x20, 0, 0, 0, 0], vec![SBA, 15, 0, 0x24, 0xD4, 0xE2, 0xC7]),
            // reset MDTs, then unlock
            (vec![0x01, 0x10, 0, 0, 0, 0], vec![]),
            // erase unprotected: the field's data goes, the heading stays
            (vec![0x02, 0x00, 0, 0, 0, 0], vec![SBA, 0, 3, 0xC1]),
            // an address past the buffer wraps (SM1's SBA FF 00 + IC), and RA wraps through the buffer's end
            (vec![0x00, 0x30, 0, 0, 0, 0], vec![SBA, 15, 60, RA, 0, 2, 0x5C, SBA, 0xFF, 0, IC]),
        ];
        let mut dev = ConsoleDevice::default();
        let mut c = Console::new();
        for (cr, stream) in &writes {
            dev.write(cr[0], stream);
            dev.keyboard(cr[1]);
            c.write(cr, stream);
            assert_eq!(c.buffer(), &dev.buffer, "after write {cr:02X?}");
            assert_eq!((c.cursor(), c.inhibited()), (dev.cursor, dev.keyboard_locked), "after write {cr:02X?}");
        }
        assert_eq!(c.cursor(), 15 * COLS, "row FF col 0 is row 15");
        assert_eq!(&c.buffer()[15 * COLS + 60..], &[0x5C; 4], "the repeat to the buffer's end");
        assert_eq!(&c.buffer()[..3], &[0x5C; 3], "and on from its start");
    }

    /// The client holds the alarm and the Attention indicator as the device does, from the writes it is relayed
    /// and from a screen record, and has what came on to sound once.
    #[test]
    fn the_alarm_and_the_attention_indicator_follow_the_writes_and_a_screen() {
        let mut c = Console::new();
        assert!(!c.attention() && !c.alarm() && !c.take_sound());
        c.write(&[0x00, 0x22], &[]);
        assert!(c.attention() && !c.alarm() && c.inhibited(), "an inquiry: lock, Attention on");
        assert!(!c.take_sound(), "the Attention indicator sounds nothing");
        c.write(&[0x04, 0x18], &[SBA, 0, 0, 0x24]);
        assert!(c.attention() && c.alarm() && !c.inhibited(), "a break message: unlock, alarm on");
        assert!(c.take_sound() && !c.take_sound(), "the alarm came on, told once");
        c.write(&[0x00, 0x14], &[]);
        c.write(&[0x00, 0x21], &[]);
        assert!(!c.attention() && !c.alarm() && !c.take_sound());
        // a read's byte B is the keyboard's alone
        c.read(&[0, 0x3A, 0, 0, 0, 0]);
        assert!(!c.attention() && !c.alarm());
        // a screen record: an alarm it finds on that was off has come on; one on already has not
        c.load_indicators(false, true);
        assert!(c.attention() && !c.take_sound());
        c.load_indicators(true, true);
        assert!(c.alarm() && c.take_sound());
        c.load_indicators(true, false);
        assert!(!c.attention() && !c.take_sound());
        c.load_indicators(false, false);
        assert!(!c.alarm() && !c.take_sound());
    }

    /// A field the operator typed into goes back with the reply until a write resets the MDTs; one the program
    /// wrote with its MDT on goes back untyped, as the device's read gives it.
    #[test]
    fn the_reply_is_the_devices_read_modified() {
        let mut c = Console::new();
        c.write(&[0x04, 0x10], &[SBA, 0, 0, 0x30, 0x40, 0x40, 0x24, SBA, 1, 0, 0x38, 0xC7, 0x24, SBA, 0, 1, IC]);
        let r = keys(&mut c, &[Key::Char('A'), Key::Aid(Aid::Enter)]);
        assert_eq!(r, vec![vec![0xF1, 0, 2, SBA, 0, 1, 0xC1, 0x40, SBA, 1, 1, 0xC7]], "the typed field and the MDT one");
        c.write(&[0x01, 0x10], &[]);
        assert_eq!(keys(&mut c, &[Key::Aid(Aid::Enter)]), vec![vec![0xF1, 0, 2]], "the MDTs reset: no fields");
        c.write(&[0x00, 0x10], &[]);
        assert_eq!(keys(&mut c, &[Key::Aid(Aid::Help)]), vec![vec![0xF3, 0, 2]], "Help brings no fields");
    }

    #[test]
    fn cp037_is_one_to_one() {
        for b in 0..=255u8 {
            assert_eq!(cp037_byte(cp037_char(b)), Some(b));
        }
        assert_eq!(cp037_byte('A'), Some(0xC1));
        assert_eq!(cp037_byte('€'), None);
    }
}
