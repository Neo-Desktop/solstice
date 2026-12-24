//! The operator at the console: a TN5250 client of the machine's console link, as a person at a
//! terminal is one.
//!
//! It announces the station's own terminal type (`IBM-<type>-<model>`, RFC 1205), takes each
//! record the link sends into a [`Display5250`] of the same type -- the decoder the machine's
//! own station uses, so there is one reading of a 5250 datastream, not two -- and keeps what an
//! operator looks at: the screen, its input fields, and whether a read is armed (the keyboard
//! is unlocked).  [`Console::press`] sends what an operator sends: the cursor, the aid and each
//! field typed, as `SBA row col` and the EBCDIC text; the machine's display composes the answer
//! the read asked for.
//!
//! A frame is armed when its datastream ends in Read MDT Fields or Read Input Fields.  The
//! link's own frames while no session is bound (the "System not available" prompt's spinner,
//! a few bytes each) are applied to the screen and not counted as frames.
//!
//! Everything the operator was shown and everything it sent is written to the transcript, if it
//! has one: each distinct screen once, a typed value in a nondisplay field masked.

use solstice_host::fs::Duplicate;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use solstice_devices::display::{aid, is_nondisplay, Display, ReadKind};
use solstice_devices::display5250::Display5250;
use solstice_devices::stations::StationModel;
use solstice_formats::ebcdic;
use solstice_system::link::{DO, DONT, EOR, EOR_OPT, IAC, SB, SE, TTYPE, TTYPE_IS, TTYPE_SEND, WILL, WONT, BINARY};

/// The inbound GDS header's flags for the two keys that carry no aid record (RFC 1205).
const FLAG_SYSREQ: u16 = 0x0400;
const FLAG_ATTN: u16 = 0x4000;
/// A Start of Field's format word: the two bits that say it IS one, and the bypass bit.
const FFW_ID_MASK: u16 = 0xc000;
const FFW_ID: u16 = 0x4000;
const FFW_BYPASS: u16 = 0x2000;
/// A frame this short that arms no read and clears nothing is the link's spinner tick.
const SPINNER_MAX: usize = 16;

/// A key an operator presses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Enter,
    Function(u8),
    Help,
    Clear,
    Print,
    RollUp,
    RollDown,
    Pa(u8),
    SysReq,
    Attn,
}

impl Key {
    /// `enter`, `f1`..`f24`, `help`, `clear`, `print`, `rollup`/`pagedown`, `rolldown`/`pageup`,
    /// `pa1`..`pa3`, `sysreq`, `attn`; case aside.
    pub fn parse(name: &str) -> Option<Key> {
        let n = name.to_ascii_lowercase();
        let number = |prefix: &str| n.strip_prefix(prefix).and_then(|d| d.parse::<u8>().ok());
        match n.as_str() {
            "enter" => Some(Key::Enter),
            "help" => Some(Key::Help),
            "clear" => Some(Key::Clear),
            "print" => Some(Key::Print),
            "rollup" | "pagedown" => Some(Key::RollUp),
            "rolldown" | "pageup" => Some(Key::RollDown),
            "sysreq" => Some(Key::SysReq),
            "attn" => Some(Key::Attn),
            _ => match (number("f"), number("pa")) {
                (Some(k), _) if (1..=24).contains(&k) => Some(Key::Function(k)),
                (_, Some(k)) if (1..=3).contains(&k) => Some(Key::Pa(k)),
                _ => None,
            },
        }
    }

    /// The aid code the key sends; `None` for Sys Req and Attn, which send none.
    pub fn aid(self) -> Option<u8> {
        match self {
            Key::Enter => Some(aid::ENTER),
            Key::Function(k) => aid::function_key(k),
            Key::Help => Some(aid::HELP),
            Key::Clear => Some(aid::CLEAR),
            Key::Print => Some(aid::PRINT),
            Key::RollUp => Some(aid::ROLL_UP),
            Key::RollDown => Some(aid::ROLL_DOWN),
            Key::Pa(1) => Some(aid::PA1),
            Key::Pa(2) => Some(aid::PA2),
            Key::Pa(_) => Some(aid::PA3),
            Key::SysReq | Key::Attn => None,
        }
    }

    /// Whether the key needs an armed read: every key but Sys Req and Attn.
    pub fn needs_read(self) -> bool {
        self.aid().is_some()
    }

    pub fn name(self) -> String {
        match self {
            Key::Enter => "ENTER".to_string(),
            Key::Function(k) => format!("F{k}"),
            Key::Help => "HELP".to_string(),
            Key::Clear => "CLEAR".to_string(),
            Key::Print => "PRINT".to_string(),
            Key::RollUp => "ROLLUP".to_string(),
            Key::RollDown => "ROLLDOWN".to_string(),
            Key::Pa(k) => format!("PA{k}"),
            Key::SysReq => "SYSREQ".to_string(),
            Key::Attn => "ATTN".to_string(),
        }
    }
}

/// An input field of the screen: where its data starts (1-based), how long it is, and whether
/// what is typed there is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputField {
    pub row: u8,
    pub col: u8,
    pub len: u16,
    pub hidden: bool,
}

impl InputField {
    /// Whether (row, col), 1-based, is inside the field.
    pub fn contains(&self, row: u8, col: u8) -> bool {
        row == self.row && col >= self.col && (col as u32) < self.col as u32 + self.len as u32
    }
}

/// The screen as the operator sees it at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub rows: Vec<String>,
    /// A read is armed: the keyboard is unlocked and a key will be taken.
    pub armed: bool,
    /// How many frames the system has sent so far; this screen is the last of them.
    pub frame: u64,
    /// The input fields an operator can type in, in the format table's order (bypass fields
    /// left out).
    pub fields: Vec<InputField>,
    /// 1-based.
    pub cursor: (u8, u8),
    /// Why the connection ended, once it has.
    pub closed: Option<String>,
}

impl Snapshot {
    /// The rows, one line each.
    pub fn text(&self) -> String {
        self.rows.join("\n")
    }

    /// The first place `needle` is on the screen, 0-based (row, column); it does not span rows.
    pub fn find(&self, needle: &str) -> Option<(usize, usize)> {
        self.rows.iter().enumerate().find_map(|(r, row)| row.find(needle).map(|c| (r, row[..c].chars().count())))
    }

    /// The input field an operator types `label`'s value in: the first one on the label's row
    /// after it, or else the first one on a later row.
    pub fn field_after(&self, label: &str) -> Option<InputField> {
        let (r, c) = self.find(label)?;
        let (row, col) = ((r + 1) as u8, (c + 1) as u8);
        self.fields
            .iter()
            .find(|f| f.row == row && f.col > col)
            .or_else(|| self.fields.iter().find(|f| f.row > row))
            .copied()
    }

    /// The input field holding (row, col), 1-based.
    pub fn field_at(&self, row: u8, col: u8) -> Option<InputField> {
        self.fields.iter().find(|f| f.contains(row, col)).copied()
    }
}

/// What the receive thread keeps: the display, the read gate, the count of frames.
struct State {
    display: Display5250,
    armed: bool,
    frames: u64,
    closed: Option<String>,
    transcript: Option<File>,
    last_written: Vec<String>,
    t0: Instant,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One TN5250 connection to the machine's console link.
pub struct Console {
    writer: Arc<Mutex<TcpStream>>,
    shared: Arc<Shared>,
    reader: Option<JoinHandle<()>>,
}

impl Console {
    /// Attach to the link at `addr` as the station `station`, trying again every half second
    /// for `patience` (a machine that fetches its disc first opens its console later).
    pub fn connect(addr: SocketAddr, station: &'static StationModel, transcript: Option<File>, patience: Duration) -> io::Result<Console> {
        let deadline = Instant::now() + patience;
        let stream = loop {
            match solstice_host::net::connect(&addr, Duration::from_secs(5)) {
                Ok(s) => break s,
                Err(e) if Instant::now() >= deadline => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        };
        let _ = stream.set_nodelay(true);
        let terminal_type = format!("IBM-{}", station.name());
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                display: Display5250::new(station),
                armed: false,
                frames: 0,
                closed: None,
                transcript,
                last_written: Vec::new(),
                t0: Instant::now(),
            }),
            changed: Condvar::new(),
        });
        let writer = Arc::new(Mutex::new(stream.duplicate()?));
        let (w, s) = (Arc::clone(&writer), Arc::clone(&shared));
        let reader = std::thread::spawn(move || receive(stream, w, s, terminal_type.into_bytes()));
        Ok(Console { writer, shared, reader: Some(reader) })
    }

    /// The screen now.
    pub fn snapshot(&self) -> Snapshot {
        let st = lock(&self.shared.state);
        let fields = st
            .display
            .fields()
            .iter()
            .filter(|f| f.ffw & FFW_ID_MASK == FFW_ID && f.ffw & FFW_BYPASS == 0)
            .map(|f| InputField { row: f.row, col: f.col, len: f.len, hidden: is_nondisplay(f.attr) })
            .collect();
        Snapshot { rows: st.display.screen(), armed: st.armed, frame: st.frames, fields, cursor: st.display.cursor(), closed: st.closed.clone() }
    }

    /// Wait until a frame after `frame` has arrived, the connection has ended, or `timeout`.
    pub fn wait_frame(&self, frame: u64, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut st = lock(&self.shared.state);
        while st.frames <= frame && st.closed.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            st = self.shared.changed.wait_timeout(st, left).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
        }
    }

    /// Press `key` with `typed` -- each field and its text -- as the record's field data, the
    /// cursor in the last field typed (or where the screen put it).  The read is disarmed until
    /// the system's next frame arms one.
    pub fn press(&self, key: Key, typed: &[(InputField, String)]) -> Result<(), String> {
        let record = match key.aid() {
            None => gds(&[], if key == Key::SysReq { FLAG_SYSREQ } else { FLAG_ATTN }),
            Some(code) => {
                let (row, col) = typed.last().map_or_else(|| self.snapshot().cursor, |(f, _)| (f.row, f.col));
                let mut rec = vec![row, col, code];
                for (f, text) in typed {
                    let bytes = ebcdic::cp037_encode(text).map_err(|c| format!("{c:?} has no EBCDIC (cp037) code"))?;
                    if bytes.len() > f.len as usize {
                        return Err(format!("{} characters do not fit the {}-character field at row {} column {}", bytes.len(), f.len, f.row, f.col));
                    }
                    rec.extend_from_slice(&[0x11, f.row, f.col]);
                    rec.extend_from_slice(&bytes);
                }
                gds(&rec, 0)
            }
        };
        {
            let mut st = lock(&self.shared.state);
            st.armed = false;
            let shown: Vec<String> = typed
                .iter()
                .map(|(f, t)| format!("({},{}) {}", f.row, f.col, if f.hidden { "*".repeat(t.chars().count()) } else { format!("{t:?}") }))
                .collect();
            let line = format!("{} sent {}{}", stamp(st.t0), key.name(), if shown.is_empty() { String::new() } else { format!(": {}", shown.join(", ")) });
            note(&mut st, &line);
        }
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        w.write_all(&record).map_err(|e| format!("the console link took no record: {e}"))
    }

    /// Write the transcript to `file` from now on (a phase that carries on in this run keeps
    /// its own).
    pub fn transcript_to(&self, file: Option<File>) {
        let mut st = lock(&self.shared.state);
        st.transcript = file;
        st.last_written.clear();
    }

    /// Hang up.
    pub fn close(mut self) {
        self.hang_up();
    }

    fn hang_up(&mut self) {
        if let Ok(w) = self.writer.lock() {
            solstice_host::net::end_connection(&w);
        }
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.hang_up();
    }
}

/// An inbound record: the 10-byte GDS header (`flags` in its variable part, opcode 3), the
/// record, 0xFF doubled, IAC EOR.
fn gds(rec: &[u8], flags: u16) -> Vec<u8> {
    let mut body = Vec::with_capacity(rec.len() + 10);
    body.extend_from_slice(&((rec.len() + 10) as u16).to_be_bytes());
    body.extend_from_slice(&[0x12, 0xa0, 0x00, 0x00, 0x04]);
    body.extend_from_slice(&flags.to_be_bytes());
    body.push(if rec.is_empty() { 0x00 } else { 0x03 });
    body.extend_from_slice(rec);
    let mut out = Vec::with_capacity(body.len() + 4);
    for &b in &body {
        out.push(b);
        if b == IAC {
            out.push(IAC);
        }
    }
    out.extend_from_slice(&[IAC, EOR]);
    out
}

fn stamp(t0: Instant) -> String {
    format!("[{:9.3} s]", t0.elapsed().as_secs_f64())
}

fn note(st: &mut State, line: &str) {
    if let Some(t) = st.transcript.as_mut() {
        let _ = writeln!(t, "{line}");
    }
}

/// The telnet stream, split as it arrives: option verbs, subnegotiations, and the data between
/// them gathered into records that end at IAC EOR.
#[derive(Default)]
struct Telnet {
    /// 0 data, 1 after IAC, 2 after a verb, 3 in SB, 4 IAC in SB
    st: u8,
    verb: u8,
    sb: Vec<u8>,
    record: Vec<u8>,
}

enum Item {
    Verb(u8, u8),
    Sub(Vec<u8>),
    Record(Vec<u8>),
}

impl Telnet {
    fn feed(&mut self, data: &[u8], out: &mut Vec<Item>) {
        for &c in data {
            match self.st {
                0 if c == IAC => self.st = 1,
                0 => self.record.push(c),
                1 => {
                    self.st = 0;
                    match c {
                        IAC => self.record.push(IAC),
                        EOR => out.push(Item::Record(std::mem::take(&mut self.record))),
                        WILL | WONT | DO | DONT => {
                            self.verb = c;
                            self.st = 2;
                        }
                        SB => {
                            self.sb.clear();
                            self.st = 3;
                        }
                        _ => {}
                    }
                }
                2 => {
                    out.push(Item::Verb(self.verb, c));
                    self.st = 0;
                }
                3 if c == IAC => self.st = 4,
                3 => self.sb.push(c),
                _ => {
                    if c == SE {
                        out.push(Item::Sub(std::mem::take(&mut self.sb)));
                        self.st = 0;
                    } else {
                        self.sb.push(c);
                        self.st = 3;
                    }
                }
            }
        }
    }
}

/// The receive thread: answer the options, fold each record into the display.
fn receive(mut stream: TcpStream, writer: Arc<Mutex<TcpStream>>, shared: Arc<Shared>, terminal_type: Vec<u8>) {
    let mut telnet = Telnet::default();
    let mut buf = vec![0u8; 65536];
    let mut items = Vec::new();
    let why = loop {
        let n = match stream.read(&mut buf) {
            Ok(0) => break "the console link closed the connection".to_string(),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => break format!("the console connection failed: {e}"),
        };
        telnet.feed(&buf[..n], &mut items);
        for item in items.drain(..) {
            let reply = match item {
                Item::Verb(DO, opt) => vec![IAC, if [BINARY, EOR_OPT, TTYPE].contains(&opt) { WILL } else { WONT }, opt],
                Item::Verb(WILL, opt) => vec![IAC, if [BINARY, EOR_OPT].contains(&opt) { DO } else { DONT }, opt],
                Item::Verb(..) => Vec::new(),
                Item::Sub(sb) if sb == [TTYPE, TTYPE_SEND] => {
                    let mut r = vec![IAC, SB, TTYPE, TTYPE_IS];
                    r.extend_from_slice(&terminal_type);
                    r.extend_from_slice(&[IAC, SE]);
                    r
                }
                Item::Sub(_) => Vec::new(),
                Item::Record(rec) => {
                    take_record(&shared, &rec);
                    Vec::new()
                }
            };
            if !reply.is_empty() {
                let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                let _ = w.write_all(&reply);
            }
        }
    };
    let mut st = lock(&shared.state);
    let line = format!("{} {why}", stamp(st.t0));
    note(&mut st, &line);
    st.closed = Some(why);
    shared.changed.notify_all();
}

/// One record from the link: its GDS header dropped, its datastream written to the display.
fn take_record(shared: &Shared, rec: &[u8]) {
    let mut st = lock(&shared.state);
    if rec.len() < 10 || rec[2..4] != [0x12, 0xa0] {
        let line = format!("{} a {}-byte record that is no 5250 record, ignored", stamp(st.t0), rec.len());
        note(&mut st, &line);
        return;
    }
    let ds = rec.get(6 + rec[6] as usize..).unwrap_or(&[]);
    let refused = st.display.write(ds).err();
    let read = st.display.pending_read();
    let cleared = st.display.commands().iter().any(|c| c.code == 0x40);
    let armed = matches!(read, Some(ReadKind::MdtFields | ReadKind::InputFields));
    if !armed && !cleared && ds.len() <= SPINNER_MAX {
        return;
    }
    st.armed = armed;
    st.frames += 1;
    let rows = st.display.screen();
    let names: Vec<&str> = st.display.commands().iter().map(|c| c.name()).filter(|n| !n.is_empty()).collect();
    let head = format!(
        "{} frame {} ({}){}{}",
        stamp(st.t0),
        st.frames,
        names.join(" + "),
        if armed { ", read armed" } else { "" },
        refused.map_or(String::new(), |r| format!(", REJECTED command {:#04x}", r.command))
    );
    if rows != st.last_written {
        let mut text = head;
        for r in &rows {
            text.push_str("\n  |");
            text.push_str(r);
        }
        note(&mut st, &text);
        st.last_written = rows;
    } else {
        note(&mut st, &format!("{head} (the screen unchanged)"));
    }
    shared.changed.notify_all();
}

/// The operator at a display, however the machine serves it: a TN5250 client, or a person at
/// an own-code twinax display's plain terminal.
pub enum Operator {
    Tn5250(Console),
    Glass(crate::glass::Glass),
}

impl Operator {
    /// Connect to the display `reach` names; `keymap` is the twinax displays' (a glass's keys).
    pub fn connect(reach: &crate::machine::Reach, keymap: &str, transcript: Option<File>, patience: Duration) -> Result<Operator, String> {
        match reach {
            crate::machine::Reach::Tn5250(at, station) => Console::connect(*at, station, transcript, patience).map(Operator::Tn5250).map_err(|e| e.to_string()),
            crate::machine::Reach::Glass(at) => {
                let map = solstice_system::rawterm::Keymap::named(keymap)?;
                crate::glass::Glass::connect(*at, map, transcript, patience).map(Operator::Glass)
            }
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        match self {
            Operator::Tn5250(c) => c.snapshot(),
            Operator::Glass(g) => g.snapshot(),
        }
    }

    pub fn wait_frame(&self, frame: u64, timeout: Duration) {
        match self {
            Operator::Tn5250(c) => c.wait_frame(frame, timeout),
            Operator::Glass(g) => g.wait_frame(frame, timeout),
        }
    }

    pub fn press(&mut self, key: Key, typed: &[(InputField, String)]) -> Result<(), String> {
        match self {
            Operator::Tn5250(c) => c.press(key, typed),
            Operator::Glass(g) => g.press(key, typed),
        }
    }

    pub fn transcript_to(&self, file: Option<File>) {
        match self {
            Operator::Tn5250(c) => c.transcript_to(file),
            Operator::Glass(g) => g.transcript_to(file),
        }
    }

    pub fn close(self) {
        match self {
            Operator::Tn5250(c) => c.close(),
            Operator::Glass(g) => g.close(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_named_as_drive_scripts_name_them() {
        assert_eq!(Key::parse("Enter"), Some(Key::Enter));
        assert_eq!(Key::parse("f12"), Some(Key::Function(12)));
        assert_eq!(Key::parse("F24").and_then(Key::aid), Some(0xbc));
        assert_eq!(Key::parse("pagedown"), Some(Key::RollUp));
        assert_eq!(Key::parse("pa2").and_then(Key::aid), Some(aid::PA2));
        assert_eq!(Key::parse("f25"), None);
        assert_eq!(Key::parse("sysreq").map(Key::needs_read), Some(false));
    }

    #[test]
    fn an_inbound_record_is_the_gds_header_the_record_and_eor_with_ff_doubled() {
        let wire = gds(&[6, 0xff, 0xf1], 0);
        assert_eq!(wire, vec![0x00, 0x0d, 0x12, 0xa0, 0x00, 0x00, 0x04, 0x00, 0x00, 0x03, 0x06, 0xff, 0xff, 0xf1, IAC, EOR]);
        assert_eq!(gds(&[], FLAG_ATTN), vec![0x00, 0x0a, 0x12, 0xa0, 0x00, 0x00, 0x04, 0x40, 0x00, 0x00, IAC, EOR]);
    }

    #[test]
    fn the_telnet_split_keeps_records_whole_across_reads() {
        let mut t = Telnet::default();
        let mut out = Vec::new();
        t.feed(&[IAC, DO, TTYPE, 1, 2, IAC], &mut out);
        t.feed(&[IAC, 3, IAC], &mut out);
        t.feed(&[EOR, IAC, SB, TTYPE, TTYPE_SEND, IAC, SE], &mut out);
        assert!(matches!(out[0], Item::Verb(DO, TTYPE)));
        assert!(matches!(&out[1], Item::Record(r) if r == &[1, 2, 0xff, 3]));
        assert!(matches!(&out[2], Item::Sub(s) if s == &[TTYPE, TTYPE_SEND]));
    }

    #[test]
    fn a_label_finds_the_field_after_it_or_on_a_later_row() {
        let snap = Snapshot {
            rows: vec!["Selection".to_string(), "".to_string(), "  User  . . .".to_string()],
            armed: true,
            frame: 1,
            fields: vec![
                InputField { row: 2, col: 7, len: 3, hidden: false },
                InputField { row: 3, col: 20, len: 10, hidden: false },
            ],
            cursor: (1, 1),
            closed: None,
        };
        assert_eq!(snap.field_after("User").map(|f| f.row), Some(3));
        assert_eq!(snap.field_after("Selection").map(|f| (f.row, f.col)), Some((2, 7)));
        assert_eq!(snap.field_at(3, 29).map(|f| f.col), Some(20));
        assert_eq!(snap.field_at(3, 30), None);
    }
}
