//! The operator at a twinax display's plain terminal: a telnet client of the terminal a display
//! on a twinax controller that runs its own code serves (`rawterm`), as a person at that
//! terminal is one.
//!
//! The terminal draws the whole glass at each change: the screen's rows, a rule, the status
//! line (input inhibited is a cross, U+2715), the key bar, and last the cursor.  The glass is
//! read back from those bytes by a small terminal of its own: the characters each cell holds
//! and whether it is underscored.  A twinax display has no field table (the controller's code
//! keeps the fields), so the input fields are what a person sees: the underscored runs of a
//! row.  A field the system shows without an underscore, or does not display, is not found.
//!
//! A screen is armed when the keyboard is not inhibited.  [`Glass::press`] does what a person
//! does: for each field typed, Home and Field Advance until the cursor is on it, a key at a time with the
//! cursor watched (a key repeated while keys still wait to be polled is lost, as on a real
//! display), the text, and Field Exit where the text did not fill the field; then it waits
//! until the field shows the text and the cursor has gone on, so that no key still waits when
//! the next field's are sent; then the aid key.

use std::fs::File;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use solstice_host::fs::Duplicate;
use solstice_system::rawterm::{key_bar_layout, Keymap};

use crate::operator::{InputField, Key, Snapshot};

const IAC: u8 = 255;
const DONT: u8 = 254;
const DO: u8 = 253;
const WONT: u8 = 252;
const WILL: u8 = 251;
const SB: u8 = 250;
const SE: u8 = 240;
const TTYPE: u8 = 24;
/// The terminal type the operator reports: a plain terminal (a TN5250 type is refused).
const TERMINAL_TYPE: &[u8] = b"xterm";
/// How long the keys sent may take to be taken (the display is polled; a loaded host is slow)
/// before the operator gives up on them.
const KEY_PATIENCE: Duration = Duration::from_secs(20);
/// How long the last field of a press, which showed its text before it was typed, is given
/// when nothing on the glass tells the keys were taken.
const SETTLE: Duration = Duration::from_secs(1);
/// How long the controller is given to put the cursor on a screen it has drawn, and Home to
/// move a cursor that may be where Home leaves it.
const PLACING: Duration = Duration::from_secs(3);
/// The most keys a field is looked for with.
const MOST_ADVANCES: usize = 64;

/// The glass as last drawn, and what the reader knows of the link.
#[derive(Default)]
struct State {
    snap: Snapshot,
    /// Where each distinct screen is written, and the last written.
    transcript: Option<File>,
    shown: Vec<String>,
    /// The key bar's row, 1-based, once drawn.
    bar_row: Option<u16>,
}

pub struct Glass {
    shared: Arc<(Mutex<State>, Condvar)>,
    writer: TcpStream,
    keymap: Keymap,
}

impl Glass {
    /// Connect to the terminal at `at`, trying for `patience`.  `keymap` is the controller's:
    /// the keys are sent as its host keys.
    pub fn connect(at: SocketAddr, keymap: Keymap, transcript: Option<File>, patience: Duration) -> Result<Glass, String> {
        let stream = solstice_host::net::connect(&at, patience).map_err(|e| format!("{at}: {e}"))?;
        let _ = stream.set_nodelay(true);
        let reader = stream.duplicate().map_err(|e| e.to_string())?;
        let writer = stream.duplicate().map_err(|e| e.to_string())?;
        let shared = Arc::new((Mutex::new(State { transcript, ..State::default() }), Condvar::new()));
        let s2 = Arc::clone(&shared);
        std::thread::spawn(move || read_link(reader, stream, s2));
        Ok(Glass { shared, writer, keymap })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write the screens from now on to `file`.
    pub fn transcript_to(&self, file: Option<File>) {
        let mut s = self.state();
        s.transcript = file;
        s.shown.clear();
    }

    /// Hang up.
    pub fn close(self) {
        solstice_host::net::end_connection(&self.writer);
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state().snap.clone()
    }

    /// Return once a frame after `frame` is up, or after `timeout`.
    pub fn wait_frame(&self, frame: u64, timeout: Duration) {
        let (lock, cv) = &*self.shared;
        let g = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = cv.wait_timeout_while(g, timeout, |s| s.snap.frame <= frame && s.snap.closed.is_none());
    }

    /// The bytes of the station key `name`: the keymap's host key, or a click on the key bar.
    fn key_bytes(&self, name: &str) -> Result<Vec<u8>, String> {
        if let Some(b) = self.keymap.bytes_of(name) {
            return Ok(b.to_vec());
        }
        let row = self.state().bar_row.ok_or_else(|| format!("the key {name}: not in the keymap, and no key bar drawn to click it on"))?;
        let (col, _, _) = key_bar_layout().into_iter().find(|(_, _, k)| *k == name).ok_or_else(|| format!("the key {name}: not in the keymap or on the key bar"))?;
        Ok(format!("\x1b[<0;{col};{row}M").into_bytes())
    }

    fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.writer.write_all(bytes).map_err(|e| format!("the terminal: {e}"))
    }

    /// Send one key and wait until the cursor has moved from `from`: where it is then, or
    /// `None` when nothing moved in `patience`.  A closed connection is an error.
    fn key_moving(&mut self, name: &str, from: (u8, u8), patience: Duration) -> Result<Option<(u8, u8)>, String> {
        let bytes = self.key_bytes(name)?;
        self.send(&bytes)?;
        let until = Instant::now() + patience;
        loop {
            let snap = self.snapshot();
            if let Some(why) = &snap.closed {
                return Err(why.clone());
            }
            if snap.cursor != from {
                return Ok(Some(snap.cursor));
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            self.wait_frame(snap.frame, Duration::from_millis(50));
        }
    }

    /// Put the cursor on `field`: Home, then Field Advance a key at a time until it is there.
    ///
    /// The controller draws a screen and only then puts the cursor on it, so a cursor seen to
    /// move is not proof that a key moved it.  Home goes first because it and that late
    /// placement end in the same place, in either order; after it the cursor is where the
    /// controller wants it, and each move is a Field Advance's.  No key of an earlier field
    /// still waits to be polled ([`Glass::taken`]).  Home is left out only where the cursor is
    /// already at the first field's start (it would move nothing there).
    fn reach(&mut self, field: &InputField) -> Result<(), String> {
        let want = (field.row, field.col);
        // the cursor on no field: the controller has not placed it yet; give it a moment
        let until = Instant::now() + PLACING;
        let mut snap = self.snapshot();
        while !snap.fields.iter().any(|f| f.contains(snap.cursor.0, snap.cursor.1)) && Instant::now() < until && snap.closed.is_none() {
            self.wait_frame(snap.frame, Duration::from_millis(50));
            snap = self.snapshot();
        }
        let mut at = snap.cursor;
        if at == want {
            return Ok(());
        }
        if snap.fields.first().map(|f| (f.row, f.col)) != Some(at) {
            at = self.key_moving("home", at, PLACING)?.unwrap_or(at);
        }
        for _ in 0..MOST_ADVANCES {
            if at == want {
                return Ok(());
            }
            at = self.key_moving("field-advance", at, KEY_PATIENCE)?.ok_or_else(|| format!("the key field-advance did not move the cursor from row {} column {}", at.0, at.1))?;
        }
        Err(format!("the field at row {} column {}: Field Advance never brought the cursor there (it is at row {} column {})", field.row, field.col, at.0, at.1))
    }

    /// Wait until the controller has taken all that was typed in `field` (`text`, and Field
    /// Exit where it leaves room): the field shows the text and the cursor has gone on from it.  The
    /// keys are taken as the display is polled, so until then some still wait, and a key sent
    /// now would be taken after them.  `was` is the glass before the text was sent.
    fn taken(&mut self, field: &InputField, text: &str, was: &Snapshot, last: bool) -> Result<(), String> {
        let n = text.chars().count();
        // where the text's end is typed: in the field's run, or in the next row's when the
        // text goes on there
        let (trow, tcol, tn) = match continued(was, field).filter(|_| n > usize::from(field.len)) {
            Some(next) => (next.row, next.col, n - usize::from(field.len)),
            None => (field.row, field.col, n),
        };
        // a field that showed the text already, typed again: only the cursor tells
        let showed = shows(was, field, text);
        let until = Instant::now() + KEY_PATIENCE;
        let settled = Instant::now() + SETTLE;
        loop {
            let snap = self.snapshot();
            if let Some(why) = &snap.closed {
                return Err(why.clone());
            }
            let typing = snap.cursor.0 == trow && (1..=tn).contains(&(usize::from(snap.cursor.1).wrapping_sub(usize::from(tcol))));
            // the text newly shown with the cursor off its end: all of it was taken, Field Exit
            // too (the cursor may be back at the field's start: the screen's only field, or a
            // field that goes on in the next row).  A field that showed the text before tells
            // only by the cursor going elsewhere.  Where it comes back to where it was nothing
            // tells: the press's last field is then given a moment, and the aid key waits
            // behind its keys anyway; an earlier field is not, since the next field's keys
            // must not be sent while these wait
            let told = !showed || snap.cursor != was.cursor || (last && Instant::now() >= settled);
            if shows(&snap, field, text) && !typing && told {
                return Ok(());
            }
            if Instant::now() >= until {
                return Err(format!("the text typed in the field at row {} column {} was not taken: the field shows {:?}, the cursor is at row {} column {}", field.row, field.col, shown(&snap, field), snap.cursor.0, snap.cursor.1));
            }
            self.wait_frame(snap.frame, Duration::from_millis(50));
        }
    }

    /// What a person sends: each field typed, then the aid key.
    pub fn press(&mut self, key: Key, typed: &[(InputField, String)]) -> Result<(), String> {
        for (k, (field, text)) in typed.iter().enumerate() {
            self.reach(field)?;
            let was = self.snapshot();
            // the text in one write (a person's typing; never taken for a held key), then Field
            // Exit, which clears what was there after it.  A text that fills the field needs
            // none: the cursor has gone on by itself, and Field Exit there would clear the
            // field it went on to -- this one again, where it is the screen's only field
            self.send(text.as_bytes())?;
            if leaves_room(text, field, continued(&was, field)) {
                let exit = self.key_bytes("field-exit")?;
                self.send(&exit)?;
            }
            self.taken(field, text, &was, k + 1 == typed.len())?;
        }
        let name = station_key_name(key)?;
        let bytes = self.key_bytes(&name)?;
        self.send(&bytes)
    }
}

/// What `field` shows on the glass, its blanks at either end left off.
fn shown(snap: &Snapshot, field: &InputField) -> String {
    let row = snap.rows.get(usize::from(field.row).wrapping_sub(1)).map(String::as_str).unwrap_or("");
    row.chars().skip(usize::from(field.col).saturating_sub(1)).take(usize::from(field.len)).collect::<String>().trim().to_string()
}

/// Whether `field` shows `text` as the system keeps a typed text: in either case, and at the
/// field's end where the field is adjusted to the right.  A text longer than the field's run on
/// the glass went on in the field's next row (a command line of two rows): the run holds its
/// start, and the first run of the next row the rest.
fn shows(snap: &Snapshot, field: &InputField, text: &str) -> bool {
    let len = usize::from(field.len);
    if text.chars().count() > len {
        let (start, rest): (String, String) = (text.chars().take(len).collect(), text.chars().skip(len).collect());
        let next = continued(snap, field);
        return shown(snap, field).to_uppercase() == start.trim().to_uppercase() && next.is_some_and(|f| shown(snap, f).to_uppercase() == rest.trim().to_uppercase());
    }
    let (shown, text) = (shown(snap, field).to_uppercase(), text.trim().to_uppercase());
    shown == text || (!text.is_empty() && shown.ends_with(&text) && shown[..shown.len() - text.len()].chars().all(|c| c == '0' || c == ' '))
}

/// The run a text longer than `field`'s goes on in: the first of the next row (a command line
/// of two rows is one field, and two underscored runs on the glass).
fn continued<'a>(snap: &'a Snapshot, field: &InputField) -> Option<&'a InputField> {
    snap.fields.iter().find(|f| f.row == field.row + 1)
}

/// Whether `text` typed from the start of `field` leaves the cursor in it: Field Exit is wanted
/// then, and not when the text filled the field.  A text longer than the field's run goes on
/// in `next`, and leaves room there or not.
fn leaves_room(text: &str, field: &InputField, next: Option<&InputField>) -> bool {
    let (n, len) = (text.chars().count(), usize::from(field.len));
    n < len || (n > len && next.is_some_and(|f| n - len < usize::from(f.len)))
}

/// The station key an aid key is.
fn station_key_name(key: Key) -> Result<String, String> {
    Ok(match key {
        Key::Enter => "enter".into(),
        Key::Function(n) => format!("F{n}"),
        Key::Help => "help".into(),
        Key::Clear => "clear".into(),
        Key::Print => "print".into(),
        Key::RollUp => "page-down".into(),
        Key::RollDown => "page-up".into(),
        Key::SysReq => "sys-req".into(),
        Key::Attn => "attn".into(),
        Key::Pa(n) => return Err(format!("PA{n}: a twinax display's keyboard has no PA keys")),
    })
}

/// The link's reader: telnet answered, the glass read, each whole frame published.
fn read_link(mut reader: TcpStream, mut answer: TcpStream, shared: Arc<(Mutex<State>, Condvar)>) {
    let mut term = Term::default();
    let mut telnet = Vec::new();
    let mut buf = [0u8; 8192];
    let why = loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break "the terminal closed the connection".to_string(),
            Ok(n) => n,
            Err(e) => break format!("the terminal: {e}"),
        };
        let mut data = Vec::with_capacity(n);
        for &b in &buf[..n] {
            if telnet.is_empty() && b != IAC {
                data.push(b);
                continue;
            }
            telnet.push(b);
            if let Some(reply) = telnet_command(&telnet) {
                if !reply.is_empty() {
                    let _ = answer.write_all(&reply);
                }
                telnet.clear();
            }
        }
        if term.feed(&data) {
            let (lock, cv) = &*shared;
            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
            let frame = s.snap.frame + 1;
            s.snap = term.snapshot(frame);
            s.bar_row = term.bar_row();
            if s.transcript.is_some() && s.snap.rows != s.shown {
                s.shown = s.snap.rows.clone();
                let text = format!("--- frame {frame}{}\n{}\n", if s.snap.armed { " (armed)" } else { "" }, s.shown.join("\n"));
                if let Some(t) = s.transcript.as_mut() {
                    let _ = t.write_all(text.as_bytes());
                }
            }
            cv.notify_all();
        }
    };
    let (lock, cv) = &*shared;
    lock.lock().unwrap_or_else(|e| e.into_inner()).snap.closed = Some(why);
    cv.notify_all();
}

/// A whole telnet command in `cmd` (it starts with IAC): the answer to send (empty: none), or
/// `None` while it is not whole yet.  The operator is a plain terminal: it says what type it is
/// when asked, and declines the rest.
fn telnet_command(cmd: &[u8]) -> Option<Vec<u8>> {
    match cmd {
        [IAC] => None,
        [IAC, IAC] => Some(Vec::new()),
        [IAC, WILL | WONT | DO | DONT] => None,
        [IAC, DO, TTYPE] => Some(vec![IAC, WILL, TTYPE]),
        [IAC, DO, opt] => Some(vec![IAC, WONT, *opt]),
        [IAC, WILL, opt] => Some(vec![IAC, DO, *opt]),
        [IAC, WONT | DONT, _] => Some(Vec::new()),
        [IAC, SB, ..] => {
            if !cmd.ends_with(&[IAC, SE]) {
                return None;
            }
            if cmd.get(2) == Some(&TTYPE) && cmd.get(3) == Some(&1) {
                let mut r = vec![IAC, SB, TTYPE, 0];
                r.extend_from_slice(TERMINAL_TYPE);
                r.extend_from_slice(&[IAC, SE]);
                return Some(r);
            }
            Some(Vec::new())
        }
        [IAC, _] => Some(Vec::new()),
        _ => Some(Vec::new()),
    }
}

/// The cells of the terminal: a character and whether it is underscored.
const ROWS: usize = 40;
const COLS: usize = 140;

/// The small terminal the glass is read back with: cursor positioning, erase to the end of the
/// line or the whole screen, carriage return, line feed, and SGR's underscore; anything else is
/// skipped.
struct Term {
    cells: Vec<Vec<(char, bool)>>,
    row: usize,
    col: usize,
    underscore: bool,
    /// The bytes of an escape sequence not yet whole, or of a character not yet whole.
    partial: Vec<u8>,
    /// A frame has begun (`ESC [ H` with no parameters) and not yet ended (the cursor placed).
    drawing: bool,
}

impl Default for Term {
    fn default() -> Term {
        Term { cells: vec![vec![(' ', false); COLS]; ROWS], row: 0, col: 0, underscore: false, partial: Vec::new(), drawing: false }
    }
}

impl Term {
    /// Take the terminal's bytes; whether a frame ended in them.
    fn feed(&mut self, data: &[u8]) -> bool {
        let mut bytes = std::mem::take(&mut self.partial);
        bytes.extend_from_slice(data);
        let mut ended = false;
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b == 0x1B {
                let Some(len) = escape_len(&bytes[i..]) else {
                    self.partial = bytes[i..].to_vec();
                    return ended;
                };
                ended |= self.escape(&bytes[i..i + len]);
                i += len;
                continue;
            }
            match b {
                b'\r' => self.col = 0,
                b'\n' => self.row = (self.row + 1).min(ROWS - 1),
                0x00..=0x1F => {}
                _ => {
                    let len = utf8_len(b);
                    if i + len > bytes.len() {
                        self.partial = bytes[i..].to_vec();
                        return ended;
                    }
                    let c = std::str::from_utf8(&bytes[i..i + len]).ok().and_then(|s| s.chars().next()).unwrap_or('?');
                    if self.col < COLS {
                        self.cells[self.row][self.col] = (c, self.underscore);
                    }
                    self.col += 1;
                    i += len;
                    continue;
                }
            }
            i += 1;
        }
        ended
    }

    /// One whole escape sequence; whether it ended a frame (the cursor placed after a frame).
    fn escape(&mut self, seq: &[u8]) -> bool {
        if seq.len() < 3 || seq[1] != b'[' {
            return false;
        }
        let fin = seq[seq.len() - 1];
        let body = &seq[2..seq.len() - 1];
        if body.first() == Some(&b'?') || body.first() == Some(&b'<') {
            return false;
        }
        let params: Vec<usize> = std::str::from_utf8(body).unwrap_or("").split(';').map(|p| p.parse().unwrap_or(0)).collect();
        match fin {
            b'H' => {
                if body.is_empty() {
                    self.row = 0;
                    self.col = 0;
                    self.drawing = true;
                    return false;
                }
                self.row = params.first().copied().unwrap_or(1).clamp(1, ROWS) - 1;
                self.col = params.get(1).copied().unwrap_or(1).clamp(1, COLS) - 1;
                return std::mem::take(&mut self.drawing);
            }
            b'K' => {
                for c in self.col..COLS {
                    self.cells[self.row][c] = (' ', false);
                }
            }
            b'J' => {
                for r in &mut self.cells {
                    r.iter_mut().for_each(|c| *c = (' ', false));
                }
            }
            b'm' => {
                let mut k = 0;
                while k < params.len() {
                    match params[k] {
                        0 => self.underscore = false,
                        4 => self.underscore = true,
                        24 => self.underscore = false,
                        // a colour given by number or by RGB: its parameters are not attributes
                        38 | 48 | 58 => k += if params.get(k + 1) == Some(&2) { 4 } else { 2 },
                        _ => {}
                    }
                    k += 1;
                }
            }
            _ => {}
        }
        false
    }

    /// The rule's row, 0-based: the first row of box-drawing lines.
    fn rule_row(&self) -> Option<usize> {
        self.cells.iter().position(|r| r[0].0 == '\u{2500}' && r[1].0 == '\u{2500}')
    }

    fn bar_row(&self) -> Option<u16> {
        self.rule_row().map(|r| r as u16 + 3)
    }

    fn text(&self, r: usize) -> String {
        self.cells[r].iter().map(|c| c.0).collect::<String>().trim_end().to_string()
    }

    /// The glass as the engine reads it.  The screen's width is the rule's.
    fn snapshot(&self, frame: u64) -> Snapshot {
        let rule = self.rule_row().unwrap_or(24);
        let width = self.cells[rule].iter().take_while(|c| c.0 == '\u{2500}').count().max(1);
        let rows: Vec<String> = (0..rule).map(|r| self.cells[r][..width].iter().map(|c| c.0).collect()).collect();
        let status = if rule + 1 < ROWS { self.text(rule + 1) } else { String::new() };
        let mut fields = Vec::new();
        for (r, cells) in self.cells[..rule].iter().enumerate() {
            let mut c = 0;
            while c < width {
                if cells[c].1 {
                    let start = c;
                    while c < width && cells[c].1 {
                        c += 1;
                    }
                    fields.push(InputField { row: r as u8 + 1, col: start as u8 + 1, len: (c - start) as u16, hidden: false });
                } else {
                    c += 1;
                }
            }
        }
        Snapshot { rows, armed: !status.contains('\u{2715}'), frame, fields, cursor: (self.row as u8 + 1, self.col as u8 + 1), closed: None }
    }
}

/// The length of the escape sequence at the start of `b`, once it is whole.
fn escape_len(b: &[u8]) -> Option<usize> {
    match b.get(1)? {
        b'[' => b[2..].iter().position(|c| (0x40..=0x7E).contains(c)).map(|p| p + 3),
        _ => Some(2),
    }
}

fn utf8_len(b: u8) -> usize {
    match b {
        0xF0..=0xF7 => 4,
        0xE0..=0xEF => 3,
        0xC0..=0xDF => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_devices::twinax_station::{indicator, lookup, TwinaxStation};
    use solstice_system::rawterm::{parse_script, render, Driver};

    fn glass(script: &str, inhibited: bool) -> String {
        let st = Arc::new(Mutex::new(TwinaxStation::new(lookup("3196", "A1").unwrap(), 0)));
        let mut d = Driver::new(Arc::clone(&st));
        let mut text = script.to_string();
        if inhibited {
            text.push_str(&format!("\nindicators {:02X}", indicator::INPUT_INHIBITED));
        }
        for s in parse_script(&text).unwrap() {
            d.run(&s);
        }
        let g = render(&st.lock().unwrap(), true, true);
        g
    }

    #[test]
    fn the_glass_is_read_back_rows_fields_cursor_and_the_keyboard() {
        let g = glass("attr 1 1 20\ntext 1 2 \"Sign On\"\nattr 3 1 20\ntext 3 2 \"User\"\nattr 3 10 24\ntext 3 11 \"          \"\nattr 3 21 20\ncursor 3 11", false);
        let mut t = Term::default();
        // in two pieces, split inside an escape sequence: the frame ends with the second
        let cut = g.find("\x1b[0;40;32;4m").map(|p| p + 4).unwrap_or(g.len() / 2);
        assert!(!t.feed(&g.as_bytes()[..cut]), "no frame yet");
        assert!(t.feed(&g.as_bytes()[cut..]), "the frame ends with the cursor placed");
        let s = t.snapshot(1);
        assert_eq!(s.rows.len(), 24);
        assert!(s.rows[0].starts_with(" Sign On"), "{:?}", s.rows[0]);
        assert_eq!(s.cursor, (3, 11));
        assert!(s.armed);
        assert_eq!(s.fields, vec![InputField { row: 3, col: 11, len: 10, hidden: false }], "the underscored run");
        assert_eq!(t.bar_row(), Some(27), "the key bar after the rule and the status line");
        let mut t2 = Term::default();
        t2.feed(glass("text 1 1 \"busy\"", true).as_bytes());
        assert!(!t2.snapshot(1).armed, "input inhibited: not armed");
    }

    /// A terminal that takes its keys as a display is polled: `per_poll` keys every `poll`.
    /// It draws the glass at each change, and at the aid key reports what its fields hold.
    fn polled_terminal(fields: Vec<(u8, u8, u16)>, held: Vec<&str>, per_poll: usize, poll: Duration, late: Option<Duration>) -> (SocketAddr, std::sync::mpsc::Receiver<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut held: Vec<Vec<char>> = held.iter().zip(&fields).map(|(h, f)| format!("{h:<w$}", w = usize::from(f.2)).chars().collect()).collect();
        std::thread::spawn(move || {
            let (mut link, _) = listener.accept().unwrap();
            link.set_read_timeout(Some(poll.min(Duration::from_millis(5)))).unwrap();
            let mut next_poll = Instant::now() + poll;
            let map = Keymap::named("pc").unwrap();
            let keys: Vec<(&str, Vec<u8>)> = ["home", "field-advance", "field-exit", "enter"].iter().map(|k| (*k, map.bytes_of(k).unwrap().to_vec())).collect();
            let (mut queue, mut cursor, mut buf) = (Vec::<u8>::new(), if late.is_some() { (1, 2) } else { (fields[0].0, fields[0].1) }, [0u8; 256]);
            let mut place = late.map(|l| Instant::now() + l);
            let draw = |link: &mut TcpStream, held: &Vec<Vec<char>>, cursor: (u8, u8)| {
                let mut g = String::from("\x1b[H\x1b[2J");
                for r in 1..=24u8 {
                    let mut row = vec![' '; 80];
                    let mut line = String::new();
                    for (f, h) in fields.iter().zip(held).filter(|(f, _)| f.0 == r) {
                        row.splice(usize::from(f.1) - 1..usize::from(f.1) - 1 + h.len(), h.iter().copied());
                    }
                    for (c, ch) in row.iter().enumerate() {
                        let under = fields.iter().any(|f| f.0 == r && usize::from(f.1) - 1 <= c && c < usize::from(f.1) - 1 + usize::from(f.2));
                        line.push_str(if under { "\x1b[4m" } else { "\x1b[24m" });
                        line.push(*ch);
                    }
                    g.push_str(&line);
                    g.push_str("\x1b[0m\r\n");
                }
                g.push_str(&"\u{2500}".repeat(80));
                g.push_str(&format!("\r\n\r\n\x1b[{};{}H", cursor.0, cursor.1));
                let _ = link.write_all(g.as_bytes());
            };
            draw(&mut link, &held, cursor);
            loop {
                match link.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => queue.extend_from_slice(&buf[..n]),
                    Err(_) => {}
                }
                // keys are taken at the polls only, however they arrive
                if Instant::now() < next_poll {
                    continue;
                }
                next_poll += poll;
                let before = (held.clone(), cursor);
                // the controller puts the cursor on the screen it drew a while ago
                if place.is_some_and(|at| Instant::now() >= at) {
                    place = None;
                    cursor = (fields[0].0, fields[0].1);
                }
                for _ in 0..per_poll {
                    if queue.is_empty() {
                        break;
                    }
                    let inside = fields.iter().position(|f| f.0 == cursor.0 && f.1 <= cursor.1 && u16::from(cursor.1) < u16::from(f.1) + f.2);
                    let next = |i: Option<usize>| fields[i.map_or(0, |i| (i + 1) % fields.len())];
                    let key = keys.iter().find(|(_, b)| queue.starts_with(b)).map(|(k, b)| (*k, b.len()));
                    match key {
                        Some(("enter", _)) => {
                            let _ = tx.send(held.iter().map(|h| h.iter().collect::<String>().trim_end().to_string()).collect());
                            return;
                        }
                        Some(("home", len)) => {
                            cursor = (fields[0].0, fields[0].1);
                            queue.drain(..len);
                        }
                        Some((name, len)) => {
                            if let (true, Some(i)) = (name == "field-exit", inside) {
                                let from = usize::from(cursor.1 - fields[i].1);
                                held[i][from..].iter_mut().for_each(|c| *c = ' ');
                            }
                            let to = next(inside);
                            cursor = (to.0, to.1);
                            queue.drain(..len);
                        }
                        None => {
                            let ch = queue.remove(0) as char;
                            if let Some(i) = inside {
                                held[i][usize::from(cursor.1 - fields[i].1)] = ch;
                                cursor.1 += 1;
                                if u16::from(cursor.1) == u16::from(fields[i].1) + fields[i].2 {
                                    let to = next(Some(i));
                                    cursor = (to.0, to.1);
                                }
                            }
                        }
                    }
                }
                if before != (held.clone(), cursor) {
                    draw(&mut link, &held, cursor);
                }
            }
        });
        (at, rx)
    }

    fn typed_at_a_polled_terminal(fields: &[(u8, u8, u16)], held: &[&str], texts: &[(usize, &str)], per_poll: usize, poll: Duration) -> Vec<String> {
        typed_late(fields, held, texts, per_poll, poll, None)
    }

    fn typed_late(fields: &[(u8, u8, u16)], held: &[&str], texts: &[(usize, &str)], per_poll: usize, poll: Duration, late: Option<Duration>) -> Vec<String> {
        let (at, rx) = polled_terminal(fields.to_vec(), held.to_vec(), per_poll, poll, late);
        let mut g = Glass::connect(at, Keymap::named("pc").unwrap(), None, Duration::from_secs(5)).unwrap();
        g.wait_frame(0, Duration::from_secs(5));
        let typed: Vec<(InputField, String)> = texts.iter().map(|(i, t)| (InputField { row: fields[*i].0, col: fields[*i].1, len: fields[*i].2, hidden: false }, t.to_string())).collect();
        g.press(Key::Enter, &typed).unwrap();
        rx.recv_timeout(Duration::from_secs(60)).expect("the aid key arrives")
    }

    #[test]
    fn each_field_typed_in_one_press_gets_its_own_text_however_the_keys_are_polled() {
        let three = [(6, 20, 10), (7, 20, 10), (9, 5, 4)];
        for (per_poll, poll) in [(1, 2), (4, 2), (1, 30), (4, 30), (64, 30)] {
            let poll = Duration::from_millis(poll);
            let why = format!("{per_poll} key(s) a poll, a poll every {poll:?}");
            assert_eq!(typed_at_a_polled_terminal(&three[..2], &["", ""], &[(0, "QSECOFR"), (1, "PW")], per_poll, poll), ["QSECOFR", "PW"], "{why}");
            // out of order, one filling its field, one over a longer text held before
            assert_eq!(typed_at_a_polled_terminal(&three, &["", "LONGERTEXT", ""], &[(2, "2924"), (1, "B"), (0, "A")], per_poll, poll), ["A", "B", "2924"], "{why}");
            // the screen's only field: the cursor comes back to its start; and the text it held
            assert_eq!(typed_at_a_polled_terminal(&three[..1], &["OLD TEXT"], &[(0, "NEW")], per_poll, poll), ["NEW"], "{why}");
            assert_eq!(typed_at_a_polled_terminal(&three[..1], &["SAME"], &[(0, "SAME")], per_poll, poll), ["SAME"], "{why}");
            assert_eq!(typed_at_a_polled_terminal(&three[2..], &[""], &[(0, "2924")], per_poll, poll), ["2924"], "{why}");
            // a text that goes on in the field's next row, as on a command line of two rows
            assert_eq!(typed_at_a_polled_terminal(&[(6, 71, 10), (7, 1, 10)], &["", ""], &[(0, "ABCDEFGHIJKLM")], per_poll, poll), ["ABCDEFGHIJ", "KLM"], "{why}");
            // and over a longer text held there before: Field Exit clears what is after it
            assert_eq!(typed_at_a_polled_terminal(&[(6, 71, 10), (7, 1, 10)], &["", "OLDTEXTXYZ"], &[(0, "ABCDEFGHIJKLM")], per_poll, poll), ["ABCDEFGHIJ", "KLM"], "{why}");
            // the controller draws the screen with the cursor at row 1 column 2 and puts it on
            // the first field a while later: that move is not the operator's key's
            for late in [50, 300] {
                let late = Some(Duration::from_millis(late));
                assert_eq!(typed_late(&three, &["", "", ""], &[(0, "QSECOFR")], per_poll, poll, late), ["QSECOFR", "", ""], "{why}, the cursor placed after {late:?}");
                assert_eq!(typed_late(&three, &["", "", ""], &[(1, "B")], per_poll, poll, late), ["", "B", ""], "{why}, the cursor placed after {late:?}");
            }
        }
    }

    #[test]
    fn a_cursor_the_controller_places_after_the_operator_gave_up_waiting_is_met_by_home() {
        // placed later than the operator waits for it: Home is sent at row 1 column 2, the
        // cursor then moves by the controller's hand, and the keys are taken after that
        let three = [(6, 20, 10), (7, 20, 10), (9, 5, 4)];
        let late = Some(PLACING + Duration::from_millis(500));
        assert_eq!(typed_late(&three, &["", "", ""], &[(0, "QSECOFR")], 1, Duration::from_millis(1500), late), ["QSECOFR", "", ""]);
        assert_eq!(typed_late(&three, &["", "", ""], &[(1, "B")], 1, Duration::from_millis(1500), late), ["", "B", ""]);
    }

    #[test]
    fn a_field_that_showed_its_text_is_not_left_while_its_keys_still_wait() {
        // a key every 1.2 s, slower than the settle: the next field's keys wait for these
        let three = [(6, 20, 10), (7, 20, 10), (9, 5, 4)];
        assert_eq!(typed_at_a_polled_terminal(&three, &["QSECOFR", "", ""], &[(0, "QSECOFR"), (1, "PW")], 1, Duration::from_millis(1200)), ["QSECOFR", "PW", ""]);
    }

    #[test]
    fn a_terminal_that_hangs_up_ends_the_press_with_its_reason() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let t = std::thread::spawn(move || drop(listener.accept().unwrap()));
        let mut g = Glass::connect(at, Keymap::named("pc").unwrap(), None, Duration::from_secs(5)).unwrap();
        t.join().unwrap();
        let began = Instant::now();
        let e = g.press(Key::Enter, &[(InputField { row: 6, col: 20, len: 10, hidden: false }, "X".into())]).unwrap_err();
        assert!(e.contains("closed the connection"), "{e}");
        assert!(began.elapsed() < Duration::from_secs(3), "at once, not after the patience");
    }

    #[test]
    fn telnet_is_answered_as_a_plain_terminal() {
        assert_eq!(telnet_command(&[IAC, DO, TTYPE]), Some(vec![IAC, WILL, TTYPE]));
        assert_eq!(telnet_command(&[IAC, SB, TTYPE, 1, IAC]), None, "not whole yet");
        let mut want = vec![IAC, SB, TTYPE, 0];
        want.extend_from_slice(b"xterm");
        want.extend_from_slice(&[IAC, SE]);
        assert_eq!(telnet_command(&[IAC, SB, TTYPE, 1, IAC, SE]), Some(want));
        assert_eq!(telnet_command(&[IAC, DO, 31]), Some(vec![IAC, WONT, 31]), "no window size");
        assert_eq!(telnet_command(&[IAC, WILL, 1]), Some(vec![IAC, DO, 1]), "the server echoes");
    }

    #[test]
    fn field_exit_follows_only_a_text_that_leaves_room_in_its_field() {
        let field = InputField { row: 23, col: 8, len: 4, hidden: false };
        assert!(leaves_room("1", &field, None));
        assert!(leaves_room("", &field, None), "an emptied field is cleared by Field Exit");
        assert!(!leaves_room("2924", &field, None), "the cursor went on by itself");
        let next = InputField { row: field.row + 1, col: 1, len: 4, hidden: false };
        assert!(leaves_room("292412", &field, Some(&next)), "a text that goes on in the next row and leaves room there");
        assert!(!leaves_room("29241234", &field, Some(&next)), "and one that fills it");
    }

    #[test]
    fn an_aid_key_is_its_station_key() {
        assert_eq!(station_key_name(Key::Function(3)).unwrap(), "F3");
        assert_eq!(station_key_name(Key::RollUp).unwrap(), "page-down");
        assert!(station_key_name(Key::Pa(1)).is_err());
        let mac = Keymap::named("mac").unwrap();
        assert_eq!(mac.bytes_of("enter"), Some(&b"\r"[..]));
    }
}
