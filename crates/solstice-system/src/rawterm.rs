//! A twinax display station on a raw terminal: `solstice twinax-station` serves a
//! [`TwinaxStation`] to any xterm-capable terminal client (telnet, or nc with the terminal in raw
//! mode), the screen drawn from the station's regeneration buffer and the operator's keys turned
//! into the station's keystrokes.
//!
//! The terminal is the station's glass and keyboard and nothing more.  It never edits a field:
//! a key press becomes the scan codes the station's keyboard would make, queued in the station
//! for its controller to poll, and the screen shows whatever the controller wrote.  That is why
//! this is not TN5250: a TN5250 client edits fields itself and sends only the aid key and the
//! fields, so it cannot stand in front of a controller that does the field work itself.  A
//! TN5250 client that connects here is told so in one line (the client announces an `IBM-`
//! terminal type) and the connection is closed.
//!
//! ## The glass
//!
//! The station's screen (24 x 80, or 27 x 132 on a 3180-2 that selected it), its message line
//! when one is shown, then the **status line**: the station's own indicators and nothing else
//! (input inhibited, insert, message waiting, shift, katakana, diacritic).  With `--key-bar` a
//! last row holds clickable keys (xterm mouse reporting) for the station keys a laptop has no
//! key for.  An attribute cell is drawn as a blank and sets the look of the cells after it, row
//! after row, until the next attribute; the cursor is the terminal's cursor, hidden when the
//! controller hides it.
//!
//! ## The keys
//!
//! A [`Keymap`] names, for each host key, the station key it presses ([`station_key`]); letters,
//! digits and punctuation press their own keys at their US positions ([`char_key`]) with Shift
//! around them where needed.  The keymaps ship as files (`keymaps/mac.toml`, the default, and
//! `keymaps/pc.toml`); `--keymap FILE` takes another.  Scan codes are the IBM Enhanced
//! Keyboard's; the function keys' codes are the ones the controller's own key map holds (Enter
//! 58, Field Exit 5A, Field+ 7B, Field- 7F, Reset 11, Attn 08).  Which character a key makes is
//! the controller's country map, not ours.
//!
//! ## The frame script
//!
//! In a machine the twinax controller's own code drives the station (a `[twinax_station]`'s
//! terminal is served by [`serve_glass_once`]).  On its own (`solstice twinax-station`), the
//! station has no controller: a [`Driver`] stands in for its line: it plays a
//! frame script into the station (a screen to look at), then polls the station as a controller
//! would, every 50 ms, and shows the scan codes it collects on the screen's last row.  It
//! interprets none of them.  Script lines:
//!
//! ```text
//! send 15 00 50 11 01 C1 62     one controller message, its frames' bytes in hex
//! clear                          the whole screen to nulls
//! text ROW COL "words"           characters (cp037) from ROW, COL (1-based)
//! attr ROW COL 22                one attribute byte
//! cursor ROW COL                 Load Cursor Register
//! indicators 02                  the indicator byte (02 input inhibited, 08 insert, ...)
//! wait 500                       milliseconds
//! ```

use solstice_host::fs::Duplicate;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use solstice_devices::display5250::{cp037_byte, cp037_char};
use solstice_devices::twinax_station::{indicator, Frame, TwinaxStation, KEY_BUFFER};

const ESC: u8 = 0x1B;
const SHIFT: u8 = 0x12;
const ALT: u8 = 0x19;
const BREAK: u8 = 0x80;
/// The longest escape sequence waited for: a terminal's are some twenty bytes at most.
const SEQUENCE_MAX: usize = 256;

/// The scan codes a station key makes: its make code, inside Shift or ALT when the key is a
/// shifted one (F13-F24 are Shift + F1-F12; Sys Req is ALT + Print).
pub fn station_key(name: &str) -> Option<Vec<u8>> {
    let plain = |s: u8| Some(vec![s]);
    let shifted = |s: u8| Some(vec![SHIFT, s, SHIFT | BREAK]);
    const F: [u8; 12] = [0x07, 0x0F, 0x17, 0x1F, 0x27, 0x2F, 0x37, 0x3F, 0x47, 0x4F, 0x56, 0x5E];
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<usize>().ok()) {
        return match n {
            1..=12 => plain(F[n - 1]),
            13..=24 => shifted(F[n - 13]),
            _ => None,
        };
    }
    match name {
        "enter" => plain(0x58),
        "field-exit" => plain(0x5A),
        "new-line" => shifted(0x5A),
        "field-plus" => plain(0x7B),
        "field-minus" => plain(0x7F),
        "reset" => plain(0x11),
        "attn" => plain(0x08),
        "sys-req" => Some(vec![ALT, 0x57, ALT | BREAK]),
        "print" => plain(0x57),
        "help" => plain(0x5F),
        "clear" => plain(0x62),
        "page-up" => plain(0x6F),
        "page-down" => plain(0x6D),
        "insert" => plain(0x67),
        "delete" => plain(0x64),
        "end" | "erase-input" => plain(0x65),
        "home" => plain(0x6E),
        "up" => plain(0x63),
        "down" => plain(0x60),
        "left" => plain(0x61),
        "right" => plain(0x6A),
        "backspace" => plain(0x66),
        "field-advance" => plain(0x0D),
        "field-backspace" => shifted(0x0D),
        _ => None,
    }
}

/// The scan codes of a typed character: the key at its US position, with Shift for the upper
/// row of the key.
pub fn char_key(c: char) -> Option<Vec<u8>> {
    // (unshifted, shifted, scan code), Enhanced Keyboard scan code set
    const KEYS: [(char, char, u8); 47] = [
        ('`', '~', 0x0E), ('1', '!', 0x16), ('2', '@', 0x1E), ('3', '#', 0x26), ('4', '$', 0x25),
        ('5', '%', 0x2E), ('6', '^', 0x36), ('7', '&', 0x3D), ('8', '*', 0x3E), ('9', '(', 0x46),
        ('0', ')', 0x45), ('-', '_', 0x4E), ('=', '+', 0x55), ('q', 'Q', 0x15), ('w', 'W', 0x1D),
        ('e', 'E', 0x24), ('r', 'R', 0x2D), ('t', 'T', 0x2C), ('y', 'Y', 0x35), ('u', 'U', 0x3C),
        ('i', 'I', 0x43), ('o', 'O', 0x44), ('p', 'P', 0x4D), ('[', '{', 0x54), (']', '}', 0x5B),
        ('\\', '|', 0x5C), ('a', 'A', 0x1C), ('s', 'S', 0x1B), ('d', 'D', 0x23), ('f', 'F', 0x2B),
        ('g', 'G', 0x34), ('h', 'H', 0x33), ('j', 'J', 0x3B), ('k', 'K', 0x42), ('l', 'L', 0x4B),
        (';', ':', 0x4C), ('\'', '"', 0x52), ('z', 'Z', 0x1A), ('x', 'X', 0x22), ('c', 'C', 0x21),
        ('v', 'V', 0x2A), ('b', 'B', 0x32), ('n', 'N', 0x31), ('m', 'M', 0x3A), (',', '<', 0x41),
        ('.', '>', 0x49), ('/', '?', 0x4A),
    ];
    if c == ' ' {
        return Some(vec![0x29]);
    }
    KEYS.iter().find_map(|&(lo, hi, s)| {
        if c == lo {
            Some(vec![s])
        } else if c == hi {
            Some(vec![SHIFT, s, SHIFT | BREAK])
        } else {
            None
        }
    })
}

/// The bytes a terminal sends for a host key, every spelling of it (xterm and the macOS
/// Terminal).  `Option-X` and `Alt-X` are Esc then X; `Esc Esc` is two of them.
pub fn host_key(name: &str) -> Option<Vec<Vec<u8>>> {
    let one = |s: &[u8]| Some(vec![s.to_vec()]);
    if let Some(rest) = name.strip_prefix("Option-").or_else(|| name.strip_prefix("Alt-")) {
        return host_key(rest).map(|v| v.into_iter().map(|s| [&[ESC][..], &s].concat()).collect());
    }
    const FKEYS: [&[u8]; 12] = [b"P", b"Q", b"R", b"S", b"15", b"17", b"18", b"19", b"20", b"21", b"23", b"24"];
    if let Some(n) = name.strip_prefix("Shift-F").and_then(|n| n.parse::<usize>().ok()).filter(|n| (1..=12).contains(n)) {
        let k = FKEYS[n - 1];
        return Some(if n <= 4 {
            vec![[&b"\x1b[1;2"[..], k].concat()]
        } else {
            vec![[&b"\x1b["[..], k, b";2~"].concat()]
        });
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<usize>().ok()).filter(|n| (1..=12).contains(n)) {
        let k = FKEYS[n - 1];
        return Some(if n <= 4 {
            let legacy = [b"11~", b"12~", b"13~", b"14~"][n - 1];
            vec![[&b"\x1bO"[..], k].concat(), [&b"\x1b["[..], legacy].concat()]
        } else {
            vec![[&b"\x1b["[..], k, b"~"].concat()]
        });
    }
    match name {
        "Return" => one(b"\r"),
        "Tab" => one(b"\t"),
        "Shift-Tab" => one(b"\x1b[Z"),
        "Esc" => one(b"\x1b"),
        "Esc Esc" => one(b"\x1b\x1b"),
        "Delete" => Some(vec![b"\x7f".to_vec(), b"\x08".to_vec()]),
        "fn-Delete" => one(b"\x1b[3~"),
        "Insert" => one(b"\x1b[2~"),
        "Up" => Some(vec![b"\x1b[A".to_vec(), b"\x1bOA".to_vec()]),
        "Down" => Some(vec![b"\x1b[B".to_vec(), b"\x1bOB".to_vec()]),
        "Right" => Some(vec![b"\x1b[C".to_vec(), b"\x1bOC".to_vec()]),
        "Left" => Some(vec![b"\x1b[D".to_vec(), b"\x1bOD".to_vec()]),
        "Home" => Some(vec![b"\x1b[H".to_vec(), b"\x1bOH".to_vec(), b"\x1b[1~".to_vec()]),
        "End" => Some(vec![b"\x1b[F".to_vec(), b"\x1bOF".to_vec(), b"\x1b[4~".to_vec()]),
        "PageUp" => one(b"\x1b[5~"),
        "PageDown" => one(b"\x1b[6~"),
        _ => {
            let mut c = name.chars();
            match (c.next(), c.next()) {
                (Some(ch), None) if ch.is_ascii_graphic() => one(ch.to_string().as_bytes()),
                _ => None,
            }
        }
    }
}

/// Host key bytes to station keys (the module note).
#[derive(Debug, Clone)]
pub struct Keymap {
    /// (the bytes the terminal sends, the scan codes, the station key's name)
    entries: Vec<(Vec<u8>, Vec<u8>, String)>,
}

/// The keymaps that ship with the program.
pub const MAC: &str = include_str!("../keymaps/mac.toml");
pub const PC: &str = include_str!("../keymaps/pc.toml");

impl Keymap {
    /// A keymap file's text: its `[keys]` table, host key = station key.
    pub fn parse(text: &str) -> Result<Keymap, String> {
        let doc = solstice_formats::toml::parse(text).map_err(|e| format!("the keymap is not TOML: {e}"))?;
        let keys = doc.table("keys").ok_or("the keymap has no [keys] table")?;
        let mut entries = Vec::new();
        for (host, station) in keys.iter() {
            let station = station.as_str().ok_or_else(|| format!("{host:?}: the station key must be a string"))?;
            let bytes = host_key(host).ok_or_else(|| format!("{host:?} is not a host key this program knows"))?;
            let scans = station_key(station).ok_or_else(|| format!("{station:?} (for {host:?}) is not a station key"))?;
            for b in bytes {
                entries.push((b, scans.clone(), station.to_string()));
            }
        }
        Ok(Keymap { entries })
    }

    /// The bytes a terminal sends for the station key `name` (the first host key the map
    /// gives it), for a program that types at a terminal as a person would.
    pub fn bytes_of(&self, name: &str) -> Option<&[u8]> {
        self.entries.iter().find(|(_, _, n)| n == name).map(|(b, _, _)| b.as_slice())
    }

    /// `mac`, `pc`, or a keymap file.
    pub fn named(arg: &str) -> Result<Keymap, String> {
        match arg {
            "mac" => Keymap::parse(MAC),
            "pc" => Keymap::parse(PC),
            path => {
                let text = std::fs::read_to_string(path).map_err(|e| format!("the keymap {path}: {e}"))?;
                Keymap::parse(&text).map_err(|e| format!("the keymap {path}: {e}"))
            }
        }
    }
}

/// What the terminal sent, decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A key: its scan codes.
    Key(Vec<u8>),
    /// A mouse press at (row, column), 1-based.
    Click(u16, u16),
}

/// The terminal's byte stream to [`Input`]s, by the keymap; a sequence split over two reads
/// waits for its end.
#[derive(Debug)]
pub struct Decoder {
    map: Keymap,
    pending: Vec<u8>,
}

impl Decoder {
    pub fn new(map: Keymap) -> Decoder {
        Decoder { map, pending: Vec::new() }
    }

    /// An escape sequence whose end has not come within [`SEQUENCE_MAX`] is none: dropped.
    fn give_up_past_max(&mut self) {
        if self.pending.len() > SEQUENCE_MAX {
            self.pending.clear();
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Input> {
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::new();
        while !self.pending.is_empty() {
            let p = &self.pending;
            // an SGR mouse report: ESC [ < b ; x ; y M
            if p.starts_with(b"\x1b[<") {
                match p.iter().position(|&b| b == b'M' || b == b'm') {
                    Some(end) => {
                        let body = String::from_utf8_lossy(&p[3..end]).to_string();
                        let press = p[end] == b'M';
                        self.pending.drain(..=end);
                        let v: Vec<u16> = body.split(';').filter_map(|s| s.parse().ok()).collect();
                        if press && v.len() == 3 && v[0] == 0 {
                            out.push(Input::Click(v[2], v[1]));
                        }
                        continue;
                    }
                    None => {
                        self.give_up_past_max();
                        break;
                    }
                }
            }
            // what is here may be the start of a longer sequence (Esc, Esc [, ...): wait for it
            if self.map.entries.iter().any(|(b, _, _)| b.len() > p.len() && b.starts_with(p)) {
                break;
            }
            let full = self.map.entries.iter().filter(|(b, _, _)| p.starts_with(b)).max_by_key(|(b, _, _)| b.len());
            if let Some((b, scans, _)) = full {
                let n = b.len();
                out.push(Input::Key(scans.clone()));
                self.pending.drain(..n);
                continue;
            }
            let b = self.pending.remove(0);
            if b == ESC && self.pending.first() == Some(&b'[') {
                // an escape sequence the keymap does not name: skip it whole
                let end = self.pending.iter().position(|c| (0x40..=0x7E).contains(c) && *c != b'[');
                match end {
                    Some(e) => {
                        self.pending.drain(..=e);
                    }
                    None => {
                        self.pending.insert(0, ESC);
                        self.give_up_past_max();
                        break;
                    }
                }
                continue;
            }
            if let Some(scans) = (b as char).is_ascii().then(|| char_key(b as char)).flatten() {
                out.push(Input::Key(scans));
            }
        }
        out
    }
}

/// The status line's text: System Available (a block) when `available`, then the station's
/// indicators that are on.  Input inhibited is a cross and message waiting an envelope; the
/// glyphs are each one terminal column wide, and the other indicators are words.
pub fn status_text(indicators: u8, available: bool) -> String {
    const NAMES: [(u8, &str); 6] = [
        (indicator::INPUT_INHIBITED, "\u{2715}"),
        (indicator::MESSAGE_WAITING, "\u{2709}"),
        (indicator::INSERT, "Insert"),
        (indicator::SHIFT, "Shift"),
        (indicator::KATAKANA, "Katakana"),
        (indicator::DIACRITIC, "Diacritic"),
    ];
    let lit = NAMES.iter().filter(|(bit, _)| indicators & bit != 0).map(|(_, n)| *n);
    available.then_some(SYSTEM_AVAILABLE).into_iter().chain(lit).collect::<Vec<_>>().join("  ")
}

/// The System Available glyph: a solid square, as IBM draws it.
pub const SYSTEM_AVAILABLE: &str = "\u{25A0}";

/// How long System Available stays lit after the last message addressed to the station (2.4,
/// after Figure 53 of IBM's attachment information).
pub const SYSTEM_AVAILABLE_FOR: Duration = Duration::from_millis(200);

/// The cursor's place as the status line shows it, right-justified: row/column, 1-based.
pub fn cursor_text(st: &TwinaxStation) -> String {
    let cols = st.size().1;
    let (_, cursor, _) = st.registers();
    format!("{:02}/{:03}", usize::from(cursor) / cols + 1, usize::from(cursor) % cols + 1)
}

/// The key bar's keys: (label, station key).  The labels and the one-column gaps between them
/// take 73 columns, inside the narrowest screen's 80; the function keys after F13 show their
/// number alone.
pub const KEY_BAR: [(&str, &str); 19] = [
    ("Attn", "attn"), ("SysRq", "sys-req"), ("Reset", "reset"), ("Help", "help"), ("Fld\u{21B5}", "field-exit"),
    ("Fld+", "field-plus"), ("Fld-", "field-minus"), ("F13", "F13"), ("14", "F14"), ("15", "F15"),
    ("16", "F16"), ("17", "F17"), ("18", "F18"), ("19", "F19"), ("20", "F20"), ("21", "F21"),
    ("22", "F22"), ("23", "F23"), ("24", "F24"),
];

/// The key bar laid out: (first column, last column, station key), 1-based columns, each key
/// its label's width with a blank column after it (a click on the gap presses nothing).
pub fn key_bar_layout() -> Vec<(u16, u16, &'static str)> {
    let mut col = 1u16;
    KEY_BAR
        .iter()
        .map(|(label, key)| {
            let w = label.chars().count() as u16;
            let cell = (col, col + w - 1, *key);
            col += w + 1;
            cell
        })
        .collect()
}

/// The status line's row, 1-based: after the screen, the message line when shown, and the rule
/// that separates them from it.  The key bar is the row after.
pub fn status_row(st: &TwinaxStation) -> usize {
    st.size().0 + usize::from(st.control().message_line) + 2
}

/// The whole glass as ANSI text, drawn from the top left: the screen (and its message line), a
/// thin rule, the status line -- System Available when `available`, the indicators, the cursor's
/// row/column at the right -- and with `key_bar` the clickable keys below it.
pub fn render(st: &TwinaxStation, key_bar: bool, available: bool) -> String {
    let (rows, cols) = st.size();
    let regen = st.regen();
    let control = st.control();
    let mut out = format!("\x1b[?25l{PHOSPHOR}\x1b[H");
    let mut look = 0x20u8;
    let mut shown = None;
    let mut row_of = |out: &mut String, start: usize, look: &mut u8| {
        for c in 0..cols {
            let b = regen.get(start + c).copied().unwrap_or(0);
            let is_attr = (0x20..=0x3F).contains(&b);
            if is_attr {
                *look = b;
            }
            // the attribute cell itself is a plain blank: its look starts at the next cell (an
            // underscored field drew an underscore before its first position)
            let want = (if is_attr { 0x20 } else { *look }, control.reverse_screen);
            if shown != Some(want) {
                out.push_str(&if st.model.colors { sgr_color(want.0) } else { sgr(want.0, control.reverse_screen) });
                shown = Some(want);
            }
            let hidden = *look & 7 == 7;
            out.push(if is_attr || hidden { ' ' } else { cp037_char(b) });
        }
        out.push_str(PHOSPHOR);
        out.push_str("\x1b[K\r\n");
        shown = None;
    };
    for r in 0..rows {
        row_of(&mut out, r * cols, &mut look);
    }
    if control.message_line {
        let mut l = 0x20;
        row_of(&mut out, rows * cols, &mut l);
    }
    out.push_str(&"\u{2500}".repeat(cols));
    out.push_str("\x1b[K\r\n");
    let left = format!(" {}", status_text(st.indicators(), available));
    let right = format!("{} ", cursor_text(st));
    let fill = cols.saturating_sub(left.chars().count() + right.chars().count()).max(1);
    out.push_str(&format!("{left}{:fill$}{right}\x1b[K", ""));
    if key_bar {
        out.push_str("\r\n");
        out.push_str(PHOSPHOR);
        for (i, (label, _)) in KEY_BAR.iter().enumerate() {
            let gap = if i == 0 { "" } else { " " };
            out.push_str(&format!("{gap}\x1b[0;32;40;7m{label}{PHOSPHOR}"));
        }
        out.push_str("\x1b[K");
    }
    let (_, cursor, _) = st.registers();
    let (r, c) = (usize::from(cursor) / cols, usize::from(cursor) % cols);
    if r < rows {
        out.push_str(&format!("\x1b[{};{}H", r + 1, c + 1));
        if !control.cursor_hidden {
            out.push_str("\x1b[?25h");
        }
    } else {
        // a cursor address below the screen: the frame still ends with the cursor placed (a
        // program reading the glass waits for that), at the screen's last cell and not shown
        out.push_str(&format!("\x1b[{rows};{cols}H"));
    }
    out
}

/// The glass's own colour: green phosphor on black, as a 3196's monochrome screen (every cell
/// starts from it, so a terminal's own colours never show through).
pub const PHOSPHOR: &str = "\x1b[0;32;40m";

/// The SGR for an attribute byte (`0x20`-`0x3F`), on the green phosphor: bit 0 reverse, 1 high
/// intensity (bright green), 2 underscore, 3 blink; 4 column separators (not drawn); `xx111` no
/// display.
fn sgr(look: u8, reverse_screen: bool) -> String {
    let mut s = String::from("\x1b[0;40");
    let a = look & 7;
    s.push_str(if a != 7 && a & 2 != 0 { ";1;92" } else { ";32" });
    if a != 7 {
        if a & 4 != 0 {
            s.push_str(";4");
        }
        if look & 8 != 0 {
            s.push_str(";5");
        }
    }
    if (a != 7 && a & 1 != 0) != reverse_screen {
        s.push_str(";7");
    }
    s.push('m');
    s
}

/// The SGR for an attribute byte on a color display, the 5292 family's seven colors (Figure 101
/// of IBM's attachment information): bits 3-4 and 1 pick the color -- green, white, red,
/// turquoise, yellow, pink, blue -- bit 0 reverse image, bit 2 underscore (blue, where the
/// terminal can color an underline); `xx111` no display.  Blink is red's alone (`2A`, `2B`,
/// `2E`), and column separators (`30`-`36`) are not drawn.
fn sgr_color(look: u8) -> String {
    const GREEN: &str = "32";
    const WHITE: &str = "97";
    const RED: &str = "91";
    const TURQUOISE: &str = "96";
    const YELLOW: &str = "93";
    const PINK: &str = "95";
    const BLUE: &str = "94";
    let a = look & 0x1F;
    if a & 7 == 7 {
        return format!("\x1b[0;40;{GREEN}m");
    }
    let (color, blink) = match a {
        0x00..=0x07 => (if a & 2 != 0 { WHITE } else { GREEN }, false),
        0x08..=0x0F => (RED, a & 2 != 0),
        0x10..=0x17 => (if a & 2 != 0 { YELLOW } else { TURQUOISE }, false),
        _ => (if a & 2 != 0 { BLUE } else { PINK }, false),
    };
    let mut s = format!("\x1b[0;40;{color}");
    // red's 2A-2B are blinking, without underscore; 2C-2E underscored, 2E blinking too
    let underscore = a & 4 != 0;
    if underscore {
        s.push_str(";4;58;5;12");
    }
    if blink {
        s.push_str(";5");
    }
    if a & 1 != 0 {
        s.push_str(";7");
    }
    s.push('m');
    s
}

// ---- the frame script and its driver ---------------------------------------------------------

/// One line of a frame script (the module note).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Send(Vec<u8>),
    Clear,
    Text { row: u16, col: u16, bytes: Vec<u8> },
    Attr { row: u16, col: u16, byte: u8 },
    Cursor { row: u16, col: u16 },
    Indicators(u8),
    Wait(u64),
}

/// A frame script's text; errors name the line.
pub fn parse_script(text: &str) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |why: &str| format!("script line {}: {why}: {line}", n + 1);
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let hex = |s: &str| u8::from_str_radix(s, 16).map_err(|_| bad("not a hex byte"));
        let num = |s: Option<&str>| s.and_then(|s| s.parse::<u16>().ok()).filter(|&v| v >= 1).ok_or_else(|| bad("a row and column from 1"));
        let mut words = rest.split_whitespace();
        steps.push(match word {
            "send" => Step::Send(rest.split_whitespace().map(hex).collect::<Result<_, _>>()?),
            "clear" => Step::Clear,
            "text" => {
                let (row, col) = (num(words.next())?, num(words.next())?);
                let q = rest.find('"').ok_or_else(|| bad("the text goes in quotes"))?;
                let t = rest[q + 1..].strip_suffix('"').ok_or_else(|| bad("the text goes in quotes"))?;
                Step::Text { row, col, bytes: t.chars().map(cp037_byte).collect() }
            }
            "attr" => Step::Attr { row: num(words.next())?, col: num(words.next())?, byte: hex(words.next().unwrap_or(""))? },
            "cursor" => Step::Cursor { row: num(words.next())?, col: num(words.next())? },
            "indicators" => Step::Indicators(hex(rest)?),
            "wait" => Step::Wait(rest.parse().map_err(|_| bad("milliseconds"))?),
            _ => return Err(bad("not a script word")),
        });
    }
    Ok(steps)
}

/// The demonstration screen `twinax-station` shows without `--script`.
pub const DEMO: &str = r#"# a screen to look at, drawn by frames alone
clear
attr 1 1 22
text 1 2 "Solstice twinax station"
attr 1 25 20
text 3 2 "This screen was written by frames into the station's buffer."
text 4 2 "No controller runs: keys you press are polled and listed on the last row."
attr 6 2 24
text 6 3 "underscored"
attr 6 14 21
text 6 15 "reverse"
attr 6 22 2A
text 6 23 "blink high"
attr 6 33 20
cursor 8 2
indicators 02
"#;

/// A stand-in for the controller's line (the module note).
pub struct Driver {
    station: Arc<Mutex<TwinaxStation>>,
    /// Scan codes collected from polls, oldest first.
    pub keys: Vec<u8>,
}

impl Driver {
    /// A driver for `station`, which it starts as a controller does (Set Mode).
    pub fn new(station: Arc<Mutex<TwinaxStation>>) -> Driver {
        let mut d = Driver { station, keys: Vec::new() };
        d.message(&[0x13, 0x00, 0x62]);
        d
    }

    /// One message to the station, then a poll for not busy (which ends the EOQ wait).
    fn message(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut st = self.station.lock().unwrap();
        let at = st.address;
        let n = bytes.len();
        let frames: Vec<Frame> =
            bytes.iter().enumerate().map(|(i, &b)| if n > 1 && i + 1 == n { Frame::last(b) } else { Frame::new(at, b) }).collect();
        let answer = st.receive(&frames).iter().map(|f| f.byte()).collect();
        st.receive(&[Frame::new(at, 0x10)]);
        answer
    }

    fn address(&self, row: u16, col: u16) -> u16 {
        let cols = self.station.lock().unwrap().size().1 as u16;
        (row - 1) * cols + (col - 1)
    }

    /// Bytes into the buffer from `at`: Load Address Counter, then Write Data and Load Cursor
    /// with its count frame, at most ten data frames a queue load; the cursor is put back.
    fn write(&mut self, at: u16, bytes: &[u8]) {
        let cursor = self.station.lock().unwrap().registers().1;
        for (i, chunk) in bytes.chunks(10).enumerate() {
            let a = at + (i * 10) as u16;
            let mut m = vec![0x15, (a >> 8) as u8, a as u8, 0x11, chunk.len() as u8];
            m.extend_from_slice(chunk);
            m.push(0x62);
            self.message(&m);
        }
        self.message(&[0x17, (cursor >> 8) as u8, cursor as u8, 0x62]);
    }

    pub fn run(&mut self, step: &Step) {
        match step {
            Step::Send(b) => {
                self.message(b);
            }
            Step::Clear => {
                let end = self.station.lock().unwrap().regen().len() as u16 - 1;
                self.message(&[0x15, 0, 0, 0x07, (end >> 8) as u8, end as u8, 0x12, 0x62]);
            }
            Step::Text { row, col, bytes } => self.write(self.address(*row, *col), bytes),
            Step::Attr { row, col, byte } => self.write(self.address(*row, *col), &[*byte]),
            Step::Cursor { row, col } => {
                let a = self.address(*row, *col);
                self.message(&[0x17, (a >> 8) as u8, a as u8, 0x62]);
            }
            Step::Indicators(b) => {
                // the indicators take their one data word alone (no count frame)
                self.message(&[0x51, *b, 0x62]);
            }
            Step::Wait(ms) => thread::sleep(Duration::from_millis(*ms)),
        }
    }

    /// One poll with ACK: a new keystroke is kept and the last row shows the latest ones.
    pub fn poll(&mut self) -> Option<u8> {
        let r = {
            let mut st = self.station.lock().unwrap();
            let at = st.address;
            st.receive(&[Frame::new(at, 0x30)])
        };
        let scan = r.get(1).map(|f| f.byte()).filter(|&k| k != 0)?;
        self.keys.push(scan);
        let (rows, cols) = self.station.lock().unwrap().size();
        let shown: Vec<String> = self.keys.iter().rev().take((cols - 16) / 3).rev().map(|k| format!("{k:02X}")).collect();
        let line = format!("Polled keys: {:<w$}", shown.join(" "), w = cols - 14);
        let at = ((rows - 1) * cols) as u16;
        self.write(at, &line.chars().map(cp037_byte).collect::<Vec<_>>());
        Some(scan)
    }
}

// ---- the QA control line ---------------------------------------------------------------------

/// One control command (`--control PORT`), its one-line answer:
///
/// ```text
/// key 1C            press the key of scan code 1C (several codes: one after another)
/// row 24            the row's characters (1-based)
/// indicators        the indicator byte, hex
/// cursor            ROW COL of the cursor register, 1-based
/// keys              the scan codes the driver has polled, hex
/// ```
pub fn control_line(station: &Mutex<TwinaxStation>, polled: &Mutex<Vec<u8>>, line: &str) -> String {
    let mut words = line.split_whitespace();
    let st = || station.lock().unwrap();
    match words.next() {
        Some("key") => {
            let codes: Result<Vec<u8>, _> = words.map(|w| u8::from_str_radix(w, 16)).collect();
            match codes {
                Ok(c) if !c.is_empty() => {
                    let mut s = st();
                    c.iter().for_each(|&k| s.key(k));
                    "ok".to_string()
                }
                _ => "error: key takes hex scan codes".to_string(),
            }
        }
        Some("row") => match words.next().and_then(|r| r.parse::<usize>().ok()) {
            Some(r) if r >= 1 => {
                let s = st();
                let (rows, cols) = s.size();
                if r > rows {
                    return format!("error: the screen has {rows} rows");
                }
                s.regen()[(r - 1) * cols..r * cols].iter().map(|&b| cp037_char(b)).collect::<String>().trim_end().to_string()
            }
            _ => "error: row takes a row number from 1".to_string(),
        },
        Some("indicators") => format!("{:02X}", st().indicators()),
        Some("cursor") => {
            let s = st();
            let cols = s.size().1;
            let c = usize::from(s.registers().1);
            format!("{} {}", c / cols + 1, c % cols + 1)
        }
        Some("keys") => polled.lock().unwrap().iter().map(|k| format!("{k:02X}")).collect::<Vec<_>>().join(" "),
        _ => "error: key, row, indicators, cursor or keys".to_string(),
    }
}

// ---- the server ------------------------------------------------------------------------------

/// What `solstice twinax-station` serves.
pub struct Serve {
    pub station: TwinaxStation,
    pub listen: String,
    pub control: Option<String>,
    pub keymap: Keymap,
    pub script: Vec<Step>,
    pub key_bar: bool,
}

/// The connections one listener serves at once.
const CONNECTIONS_MAX: usize = 64;
/// The longest line the control line takes.
const LINE_MAX: u64 = 4096;
/// The keystrokes that may wait to be polled: past them what a client sends is lost.
const TYPEAHEAD_MAX: usize = 64 << 10;

/// A connection's place among the [`CONNECTIONS_MAX`], free again when its thread ends.
struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Serve each connection to `listener` on a thread of its own, for as long as the process runs:
/// one that could not be taken (no file descriptor free) does not end it, and one past
/// [`CONNECTIONS_MAX`] is closed.
fn accept_each(listener: &TcpListener, serve: impl Fn(TcpStream) + Send + Sync + 'static) -> ! {
    let (serve, served) = (Arc::new(serve), Arc::new(AtomicUsize::new(0)));
    loop {
        let Ok((c, _)) = listener.accept() else {
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        let full = served.fetch_add(1, Ordering::Relaxed) >= CONNECTIONS_MAX;
        let place = Place(Arc::clone(&served));
        if full {
            solstice_host::net::end_connection(&c);
            continue;
        }
        let serve = Arc::clone(&serve);
        let _ = thread::Builder::new().spawn(move || {
            let _place = place;
            serve(c);
        });
    }
}

/// Telnet: IAC and the commands this server uses.
const IAC: u8 = 255;
const SB: u8 = 250;
const SE: u8 = 240;
const WILL: u8 = 251;
const DO: u8 = 253;
const TTYPE: u8 = 24;
/// NAWS, the client's window size: a client that takes the option reports each change of it.
const NAWS: u8 = 31;

/// The bytes of a telnet client's stream that are the operator's, the telnet commands taken
/// out; a terminal type the client reported in the meantime.
#[derive(Default)]
struct Telnet {
    state: u8,
    verb: u8,
    sub: Vec<u8>,
    after_cr: bool,
    /// The client reported its window's size since this was last taken: its picture is to be
    /// drawn afresh.
    resized: bool,
}

impl Telnet {
    /// (the operator's bytes, a terminal type reported, a WILL TERMINAL-TYPE seen)
    fn feed(&mut self, bytes: &[u8]) -> (Vec<u8>, Option<String>, bool) {
        let (mut out, mut ttype, mut will) = (Vec::new(), None, false);
        for &b in bytes {
            match self.state {
                0 if b == IAC => self.state = 1,
                0 => {
                    // Return arrives as CR NUL or CR LF from a telnet client
                    if self.after_cr && (b == 0 || b == b'\n') {
                        self.after_cr = false;
                        continue;
                    }
                    self.after_cr = b == b'\r';
                    out.push(b);
                }
                1 => {
                    self.state = match b {
                        IAC => {
                            out.push(IAC);
                            0
                        }
                        SB => {
                            self.sub.clear();
                            3
                        }
                        251..=254 => {
                            self.verb = b;
                            2
                        }
                        _ => 0,
                    }
                }
                2 => {
                    will |= self.verb == WILL && b == TTYPE;
                    self.state = 0;
                }
                3 if b == IAC => self.state = 4,
                3 if self.sub.len() >= crate::link::SUBNEGOTIATION_MAX => {}
                3 => self.sub.push(b),
                4 if b == SE => {
                    if self.sub.first() == Some(&TTYPE) && self.sub.get(1) == Some(&0) {
                        ttype = Some(String::from_utf8_lossy(&self.sub[2..]).to_string());
                    }
                    self.resized |= self.sub.first() == Some(&NAWS);
                    self.state = 0;
                }
                _ => self.state = 3,
            }
        }
        (out, ttype, will)
    }
}

/// The one line a TN5250 client is told.
pub fn refusal(ttype: &str) -> Option<String> {
    ttype.to_uppercase().starts_with("IBM-").then(|| {
        format!(
            "this is a raw twinax station: it takes a plain terminal (telnet, or nc in raw mode), not a TN5250 client ({ttype})\r\n"
        )
    })
}

/// Serve until the process ends.
pub fn serve(cfg: Serve) -> Result<(), String> {
    let listener = TcpListener::bind(&cfg.listen).map_err(|e| format!("the station cannot listen on {}: {e}", cfg.listen))?;
    let name = cfg.station.model.name();
    let station = Arc::new(Mutex::new(cfg.station));
    let polled = Arc::new(Mutex::new(Vec::new()));
    let keymap = cfg.keymap;
    let key_bar = cfg.key_bar;
    {
        let (station, polled, script) = (Arc::clone(&station), Arc::clone(&polled), cfg.script);
        thread::spawn(move || {
            let mut d = Driver::new(station);
            for s in &script {
                d.run(s);
            }
            loop {
                if let Some(k) = d.poll() {
                    polled.lock().unwrap().push(k);
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
    }
    if let Some(addr) = cfg.control {
        let control = TcpListener::bind(&addr).map_err(|e| format!("the control line cannot listen on {addr}: {e}"))?;
        eprintln!("twinax-station: control line on {addr}");
        let (station, polled) = (Arc::clone(&station), Arc::clone(&polled));
        thread::spawn(move || {
            accept_each(&control, move |c| {
                let mut text = String::new();
                let mut w = match c.duplicate() {
                    Ok(w) => w,
                    Err(_) => return,
                };
                let mut r = std::io::BufReader::new(c);
                while std::io::BufRead::read_line(&mut (&mut r).take(LINE_MAX), &mut text).map(|n| n > 0).unwrap_or(false) {
                    if text.len() as u64 >= LINE_MAX && !text.ends_with('\n') {
                        let _ = writeln!(w, "error: the line is too long");
                        return;
                    }
                    let answer = control_line(&station, &polled, text.trim());
                    if writeln!(w, "{answer}").is_err() {
                        return;
                    }
                    text.clear();
                }
            })
        });
    }
    eprintln!("twinax-station: {name} on {} (connect with: telnet {})", cfg.listen, cfg.listen.replace(':', " "));
    accept_each(&listener, move |c| client(c, Screen::Station(Arc::clone(&station)), keymap.clone(), key_bar))
}

/// One terminal client: telnet into character mode, the glass redrawn as it changes, the keys
/// queued in the station.
/// What a terminal client shows and types into: a station of its own (the frame-script driver's),
/// or the glass of a controller card running in a machine.
#[derive(Clone)]
pub enum Screen {
    Station(Arc<Mutex<TwinaxStation>>),
    Glass(solstice_wsc::glass::SharedGlass),
}

impl Screen {
    /// The station as it is now; `None` before a card has published one.
    fn now(&self) -> Option<TwinaxStation> {
        match self {
            Screen::Station(s) => Some(s.lock().unwrap().clone()),
            Screen::Glass(g) => g.lock().unwrap().station.clone(),
        }
    }

    /// Typed keys onward: into the station's four-key buffer as it has room (`ahead` holds
    /// the rest), or to the card, which does the same.
    fn feed(&self, ahead: &mut std::collections::VecDeque<u8>) {
        match self {
            Screen::Station(s) => {
                let mut st = s.lock().unwrap();
                while st.keys_waiting() < 4 {
                    match ahead.pop_front() {
                        Some(k) => st.key(k),
                        None => break,
                    }
                }
            }
            Screen::Glass(g) => g.lock().unwrap().keys.append(ahead),
        }
    }

    /// How many keystrokes typed are still waiting to be polled: in `ahead`, queued for the card,
    /// and in the station's buffer (as the card last published it, so up to a poll behind).
    fn waiting(&self, ahead: &std::collections::VecDeque<u8>) -> usize {
        ahead.len()
            + match self {
                Screen::Station(s) => s.lock().unwrap().keys_waiting(),
                Screen::Glass(g) => {
                    let g = g.lock().unwrap();
                    g.keys.len() + g.station.as_ref().map_or(0, TwinaxStation::keys_waiting)
                }
            }
    }
}

/// Reads closer together than this are one burst the host split (a paste across the read
/// buffer's end), not a held key: a host repeats a key at most some 30 times a second.
const ONE_BURST: Duration = Duration::from_millis(10);

/// A held key's repeats, told from typing.  A real station keeps four keystrokes for the
/// controller and loses the rest (2.4.3.2), so letting go of a key stops it within four; here
/// keys wait in a queue in front of the station, so a key held while the controller polls
/// slower than the host repeats would go on long after it is let go.  A key is lost when it
/// came alone in its read, apart from the read before (`ONE_BURST`), as the same key at least
/// four times in a row already, and the station's four are waiting ahead of it.  A key typed
/// twice or three times in a row ("ff", "1000") is always taken, and so is a key-bar click.
#[derive(Default)]
pub struct Repeats {
    previous: Option<Vec<u8>>,
    at: Option<Instant>,
    /// How many times in a row `previous` came alone, the first included.
    run: usize,
}

impl Repeats {
    /// Whether the keys of one read (`read`, at `now`) are a held key's repeat to lose, with
    /// `waiting` keystrokes not yet polled; the read is counted either way.
    pub fn lost(&mut self, read: &[Vec<u8>], now: Instant, waiting: usize, clicked: bool) -> bool {
        let apart = self.at.map_or(true, |at| now.saturating_duration_since(at) >= ONE_BURST);
        let again = !clicked && apart && matches!(read, [only] if self.previous.as_deref() == Some(only.as_slice()));
        let lost = again && self.run >= KEY_BUFFER && waiting >= KEY_BUFFER;
        if let Some(last) = read.last() {
            self.run = if again { self.run + 1 } else { usize::from(!clicked && read.len() == 1) };
            self.previous = if clicked { None } else { Some(last.clone()) };
            self.at = Some(now);
        }
        lost
    }
}

/// What a display's terminal listener tells as its clients come and go: how many it has.
pub type ClientCount = Arc<dyn Fn(usize) + Send + Sync>;

/// Serve the glass of a display the twinax controller runs (`key` names it, the same at every
/// IPL) on each of `listen`, once per display per process: the machine builds a new card at every
/// IPL, the glass and its terminals stay.  What to tell the operator log: a line per listener,
/// none when the display is served already.
pub fn serve_glass_once(key: u32, what: &str, listen: &[String], keymap: &Keymap, glass: solstice_wsc::glass::SharedGlass, clients: Option<ClientCount>) -> Result<Vec<String>, String> {
    static STARTED: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    if started.contains(&key) {
        return Ok(Vec::new());
    }
    // every address bound before the display counts as served: a bind that fails drops the
    // ones before it, and the next IPL tries them all again
    let listeners = listen
        .iter()
        .map(|at| TcpListener::bind(at).map(|l| (at, l)).map_err(|e| format!("{what}: its terminal cannot listen on {at}: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    started.push(key);
    drop(started);
    let mut said = Vec::new();
    // the clients of every address together, none yet (a later IPL's call finds the listeners
    // started and tells nothing: the count goes on)
    let count = Arc::new(Mutex::new(0usize));
    if let Some(f) = &clients {
        f(0);
    }
    for (at, listener) in listeners {
        said.push(format!("{what}: its terminal listens on {at} (a plain terminal: telnet {})", at.rsplit_once(':').map_or(at.clone(), |(h, p)| format!("{h} {p}"))));
        let (glass, keymap, count, clients) = (Arc::clone(&glass), keymap.clone(), Arc::clone(&count), clients.clone());
        thread::spawn(move || {
            accept_each(&listener, move |c| {
                // told under the count's lock, so two clients coming or going together
                // are told in the order the count went
                let tell = |up: bool| {
                    let mut n = count.lock().unwrap_or_else(|e| e.into_inner());
                    *n = if up { *n + 1 } else { *n - 1 };
                    if let Some(f) = &clients {
                        f(*n)
                    }
                };
                tell(true);
                client(c, Screen::Glass(Arc::clone(&glass)), keymap.clone(), true);
                tell(false);
            })
        });
    }
    Ok(said)
}

fn client(stream: TcpStream, screen: Screen, keymap: Keymap, key_bar: bool) {
    let Ok(mut reader) = stream.duplicate() else { return };
    let mut w = stream;
    // character mode: the server echoes (it never does) and suppresses go-ahead; ask the type,
    // and the window's size for the word of each change (a resized window is drawn afresh)
    let mut hello = vec![IAC, WILL, 1, IAC, WILL, 3, IAC, DO, TTYPE, IAC, DO, NAWS];
    hello.extend_from_slice(b"\x1b[?1049h\x1b[0;32;40m\x1b[2J");
    if key_bar {
        hello.extend_from_slice(b"\x1b[?1000h\x1b[?1006h");
    }
    if w.write_all(&hello).is_err() {
        return;
    }
    let gone = Arc::new(AtomicBool::new(false));
    let resized = Arc::new(AtomicBool::new(false));
    // the keys the terminal sent, handed to the station while its four-key buffer has room: a
    // keyboard is not typed faster than it is polled, a terminal's paste or burst can be
    let typeahead = Arc::new(Mutex::new(std::collections::VecDeque::new()));
    {
        let (screen, gone, resized, typeahead) = (screen.clone(), Arc::clone(&gone), Arc::clone(&resized), Arc::clone(&typeahead));
        let mut w2 = match w.duplicate() {
            Ok(w2) => w2,
            Err(_) => return,
        };
        thread::spawn(move || {
            let mut telnet = Telnet::default();
            let mut keys = Decoder::new(keymap);
            let mut buf = [0u8; 512];
            let mut repeats = Repeats::default();
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let (bytes, ttype, will) = telnet.feed(&buf[..n]);
                if std::mem::take(&mut telnet.resized) {
                    resized.store(true, Ordering::Relaxed);
                }
                if will {
                    let _ = w2.write_all(&[IAC, SB, TTYPE, 1, IAC, SE]);
                }
                if let Some(line) = ttype.as_deref().and_then(refusal) {
                    let _ = w2.write_all(b"\x1b[0m\x1b[?1049l");
                    let _ = w2.write_all(line.as_bytes());
                    break;
                }
                let bar_row = screen.now().map_or(26, |st| status_row(&st) as u16 + 1);
                // a click on the key bar is never a held key's repeat
                let mut clicked = false;
                let read: Vec<Vec<u8>> = keys
                    .feed(&bytes)
                    .into_iter()
                    .filter_map(|i| match i {
                        Input::Key(s) => Some(s),
                        Input::Click(row, col) if key_bar && row == bar_row => {
                            clicked = true;
                            key_bar_layout().iter().find(|(a, b, _)| (*a..=*b).contains(&col)).map(|(_, _, k)| station_key(k).unwrap_or_default())
                        }
                        Input::Click(..) => None,
                    })
                    .collect();
                let mut ahead = typeahead.lock().unwrap();
                let waiting = screen.waiting(&ahead);
                if !repeats.lost(&read, Instant::now(), waiting, clicked) && waiting < TYPEAHEAD_MAX {
                    for scans in &read {
                        ahead.extend(scans);
                    }
                }
            }
            gone.store(true, Ordering::Relaxed);
            solstice_host::net::end_connection(&w2);
        });
    }
    let mut last = String::new();
    // the station's message count as last seen, and when it last went up: System Available's
    // clock (a station first seen is not lit until a message reaches it)
    let (mut seen, mut lit_at): (Option<u64>, Option<Instant>) = (None, None);
    while !gone.load(Ordering::Relaxed) {
        screen.feed(&mut typeahead.lock().unwrap());
        let station = screen.now();
        let count = station.as_ref().map(TwinaxStation::addressed);
        if seen.is_some() && count > seen {
            lit_at = Some(Instant::now());
        }
        seen = count.or(seen);
        let available = lit_at.is_some_and(|at| at.elapsed() <= SYSTEM_AVAILABLE_FOR);
        let glass = match station {
            Some(st) => render(&st, key_bar, available),
            None => "\x1b[H\x1b[2J waiting for the workstation controller to start ...".to_string(),
        };
        // a window whose size changed has lost or moved what was drawn: clear it and draw all
        if resized.swap(false, Ordering::Relaxed) {
            last.clear();
            if w.write_all(b"\x1b[0;32;40m\x1b[2J").is_err() {
                break;
            }
        }
        if glass != last {
            if w.write_all(glass.as_bytes()).is_err() {
                break;
            }
            last = glass;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
#[path = "rawterm_tests.rs"]
mod tests;
