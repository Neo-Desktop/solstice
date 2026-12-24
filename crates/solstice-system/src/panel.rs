//! The front panel and the console's panels, as the operator reads them.
//!
//! The system unit's control panel shows function 11, the SYSTEM REFERENCE CODE (SRC): eight
//! hex digits the service processor was handed, and functions 12 up for the words after it.
//! [`FrontPanel`] keeps the words and their history and raises an `SRC` event when they change.
//!
//! [`ConsolePanels`] reads a twinax display's panels the way the operator reads them: the panel's
//! title (and identifier) from its first row, what it says of progress, and whether it waits
//! for the operator, as `CONSOLE` events.

use solstice_formats::ebcdic;
use solstice_media::profile::{Profile, ProfileError};

use crate::run::Step;
use crate::sys;
use crate::topology::py_repr;

/// An AID byte's name.
pub fn aid_name(b: u8) -> String {
    match b {
        0xF1 => "Enter".to_string(),
        0xBD => "Clear".to_string(),
        0xF3 => "Help".to_string(),
        0xF5 => "Roll Up".to_string(),
        0xF4 => "Roll Down".to_string(),
        0xF6 => "Print".to_string(),
        0x6C => "PA1".to_string(),
        0x6E => "PA2".to_string(),
        0x6B => "PA3".to_string(),
        0x00 => "(no key: the retract completion)".to_string(),
        0x31..=0x3C => format!("F{}", b - 0x30),
        0xB1..=0xBC => format!("F{}", b - 0xB0 + 12),
        _ => format!("AID {b:#04x}"),
    }
}

/// The part of the system that posted a code, as the code's first two characters say: the
/// first is its family (A an intervention, B an error, C IPL status, D other status), the
/// second who posted it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SrcSource {
    /// The licensed internal code: x5, x6, x8.
    Lic,
    /// The operating system: x9.
    Os400,
}

impl SrcSource {
    /// Who posted `code`, when its family names one.
    pub fn of(code: u32) -> Option<SrcSource> {
        if !(0xA..=0xD).contains(&(code >> 28)) {
            return None;
        }
        match (code >> 24) & 0xF {
            5 | 6 | 8 => Some(SrcSource::Lic),
            9 => Some(SrcSource::Os400),
            _ => None,
        }
    }
}

impl std::fmt::Display for SrcSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(match self {
            SrcSource::Lic => "LIC",
            SrcSource::Os400 => "OS",
        })
    }
}

/// The SRC event's kind for `code`: `SRC`, and who posted it when its family says
/// (`SRC LIC`, `SRC OS`).
pub fn src_kind(code: u32) -> String {
    SrcSource::of(code).map_or_else(|| "SRC".to_string(), |s| format!("SRC {s}"))
}

/// The SRC event's text for a panel showing `words` (function 11 first): the code itself, then
/// each later word that is not zero, raw, in the function that shows it.
pub fn src_text(words: &[u32]) -> String {
    let code = words.first().copied().unwrap_or(0);
    let rest: String =
        words.iter().enumerate().skip(1).filter(|(_, w)| **w != 0).map(|(i, w)| format!("  fn{} {w:08X}", 11 + i)).collect();
    format!("{code:08X}{rest}  [front panel]")
}

/// Where a panel's events go: the operator log, and the last panel for the STOP block.
pub trait PanelLog {
    fn event(&mut self, kind: &str, text: &str);
    fn say(&mut self, line: &str);
    fn note_panel(&mut self, text: &str);
}

/// Nine words and their history.
#[derive(Clone, Debug, Default)]
pub struct FrontPanel {
    pub words: Vec<Option<u32>>,
    /// (step, words) of every display.
    pub history: Vec<(Step, Vec<u32>)>,
}

impl FrontPanel {
    pub fn new() -> FrontPanel {
        FrontPanel { words: vec![None; 9], history: Vec::new() }
    }

    /// One display the service processor took.  True when the panel changed.
    pub fn show(&mut self, log: &mut dyn PanelLog, step: Step, words: &[u32]) -> String {
        let changed = words.iter().map(|w| Some(*w)).ne(self.words.iter().take(words.len()).copied())
            || self.words.iter().skip(words.len()).any(Option::is_some);
        self.words = words.iter().map(|w| Some(*w)).chain(std::iter::repeat(None)).take(9).collect();
        self.history.push((step, words.to_vec()));
        let shown: Vec<String> = words.iter().enumerate().map(|(i, w)| format!("fn{} {w:08X}", 11 + i)).collect();
        let line = format!("PANEL| step {step:<10} {}{}", shown.join("  "), if changed { "" } else { "  (same)" });
        log.say(&line);
        if changed && !words.is_empty() {
            log.event(&src_kind(words[0]), &src_text(words));
        }
        line
    }

    /// The service processor cleared the display: nothing is shown until the next display.  The
    /// operator log says so, every time.
    pub fn clear(&mut self, log: &mut dyn PanelLog, step: Step) -> String {
        self.words = vec![None; 9];
        self.history.push((step, Vec::new()));
        let line = format!("PANEL| step {step:<10} clear");
        log.say(&line);
        log.event("SRC", "cleared  [front panel]");
        line
    }

    pub fn report_lines(&self) -> Vec<String> {
        let mut out = vec![format!("-- FRONT PANEL: {} display(s)", self.history.len())];
        for (step, words) in &self.history {
            let shown: Vec<String> = words.iter().map(|w| format!("{w:08X}")).collect();
            out.push(format!("   step {step:<10} {}", if words.is_empty() { "(cleared)".to_string() } else { shown.join(" ") }));
        }
        if let Some(Some(w)) = self.words.first() {
            out.push(format!("   panel now: fn11 {w:08X}"));
        }
        out
    }
}

/// What the console's panels are read by: the image's own text and panel identifiers, from the
/// image profile (`[image.console]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenText {
    pub logo_panel_id: String,
    pub estimated_time_label: String,
    pub elapsed_time_label: String,
    pub disk_selected_text: String,
    pub disk_serial_heading: String,
}

impl ScreenText {
    pub fn from_profile(profile: &Profile) -> Result<ScreenText, ProfileError> {
        let c = profile.layout("console")?;
        Ok(ScreenText {
            logo_panel_id: c.text("logo_panel_id")?.to_string(),
            estimated_time_label: c.text("estimated_time_label")?.to_string(),
            elapsed_time_label: c.text("elapsed_time_label")?.to_string(),
            disk_selected_text: c.text("disk_selected_text")?.to_string(),
            disk_serial_heading: c.text("disk_serial_heading")?.to_string(),
        })
    }
}

/// One input field of a screen: where it is (1-based), its text and data, and whether what is
/// typed there is not shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub row: u8,
    pub col: u8,
    pub text: String,
    pub data: Vec<u8>,
    pub hidden: bool,
}

/// The display's screen after a write, as the display drew it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub rows: Vec<String>,
    pub attrs: Vec<u8>,
    /// (name, bytes) of the commands the write carried.
    pub commands: Vec<(String, Vec<u8>)>,
    pub fields: Vec<Field>,
    pub cursor: (u8, u8),
}

impl Screen {
    /// The rows without their trailing blanks.
    pub fn text_rows(&self) -> Vec<String> {
        self.rows.iter().map(|r| r.trim_end().to_string()).collect()
    }
}

/// What the operator log writes for text typed into a nondisplay field.
pub const MASKED: &str = "**MASKED**";

/// `text` without whitespace at either end, the separators 0x1c-0x1f counted as whitespace.
pub fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

/// `text` after `label` and the colon that follows it: the number there, as the panel wrote it.
fn after_label(text: &str, label: &str) -> Option<String> {
    let at = text.find(label)? + label.len();
    let rest = &text[at..];
    let colon = rest.find(':')?;
    let value: String = rest[colon + 1..].trim_start().chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    (!value.is_empty()).then_some(value)
}

/// The first `NN %` (one to three digits, blanks allowed before the sign) in `text`.
fn percent(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i - start <= 3 {
                let mut j = i;
                while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t' || bytes[j] == b'\n') {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'%') {
                    return Some(text[start..i].to_string());
                }
            } else {
                // a longer run of digits: the last three may still be the number
                let mut j = i;
                while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t' || bytes[j] == b'\n') {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'%') {
                    return Some(text[i - 3..i].to_string());
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

/// A twinax display's panels, read as the operator reads them.  `station` names a twinax
/// station other than the console ("1.0"): its events are kind TWINAX and say which station
/// they are.  What the operator types into a nondisplay field (a password) is written as
/// [`MASKED`] unless `show_hidden_input`.
pub struct ConsolePanels {
    pub look: ScreenText,
    pub station: Option<String>,
    /// The run's start, in seconds since the epoch (the logo panel says how long it took).
    pub t0: f64,
    pub last_frame: Option<Vec<u8>>,
    pub first_panel_t: Option<f64>,
    pub waiting: bool,
    pub show_hidden_input: bool,
    /// Where each nondisplay field's data starts on the screen, 1-based (row, column).
    pub hidden: Vec<(u8, u8)>,
}

impl ConsolePanels {
    pub fn new(look: ScreenText, t0: f64, station: Option<&str>, show_hidden_input: bool) -> ConsolePanels {
        ConsolePanels {
            look,
            station: station.map(str::to_string),
            t0,
            last_frame: None,
            first_panel_t: None,
            waiting: false,
            show_hidden_input,
            hidden: Vec::new(),
        }
    }

    pub fn event(&self, log: &mut dyn PanelLog, kind: &str, text: &str) {
        match &self.station {
            None => log.event(kind, text),
            Some(station) => log.event("TWINAX", &format!("Station {station}: {text}")),
        }
    }

    // -- the operator ---------------------------------------------------------------------

    /// The operator's answer (the 5250 inbound record: row, col, AID, then `11 rr cc data`
    /// per field) from the TN5250 client.
    pub fn operator(&mut self, log: &mut dyn PanelLog, rec: &[u8]) {
        self.input_arrived();
        let aid = rec.get(2).copied();
        let mut fields: Vec<String> = Vec::new();
        let mut i = 3;
        while i + 3 <= rec.len() {
            if rec[i] != 0x11 {
                break;
            }
            let mut j = i + 3;
            while j < rec.len() && rec[j] != 0x11 {
                j += 1;
            }
            let mut text = trim(&ebcdic::cp037_decode(&rec[i + 3..j])).to_string();
            if !text.is_empty() && !self.show_hidden_input && self.hidden.contains(&(rec[i + 1], rec[i + 2])) {
                text = MASKED.to_string();
            }
            fields.push(text);
            i = j;
        }
        let typed: Vec<&String> = fields.iter().filter(|t| !t.is_empty()).collect();
        let mut what = aid.map_or("?".to_string(), aid_name);
        if !typed.is_empty() {
            what = format!("{what}, typed {}", typed.iter().map(|t| py_repr(t)).collect::<Vec<_>>().join(", "));
            if typed.len() == 1 && typed[0].chars().all(|c| c.is_ascii_digit()) && typed[0].len() <= 2 {
                what = format!("option {} ({})", typed[0], aid.map_or("?".to_string(), aid_name));
            }
        }
        self.event(log, "OPERATOR", &format!("Operator: {what} (live client)."));
    }

    /// A key with no aid record -- Sys Req or Attn.
    pub fn operator_key(&mut self, log: &mut dyn PanelLog, name: &str) {
        self.last_frame = None;
        let shown = match name {
            "sysreq" => "Sys Req",
            "attn" => "Attn",
            other => other,
        };
        self.event(log, "OPERATOR", &format!("Operator: {shown} (live client)."));
    }

    pub fn operator_discarded(&self, log: &mut dyn PanelLog, rec: &[u8], reason: &str) {
        let what = rec.get(2).map_or_else(|| "keystroke".to_string(), |aid| aid_name(*aid));
        self.event(
            log,
            "OPERATOR",
            &format!(
                "The operator's {what} was DISCARDED: {reason}.  Nothing was sent to the guest; press the key again once the panel \
                 is awaiting input."
            ),
        );
    }

    /// The TN5250 listener's own lines: listening / the station's terminal type / client
    /// attached / refused / gone.
    pub fn link_line(&self, log: &mut dyn PanelLog, s: &str) {
        let whose = if self.station.is_none() { "console" } else { "station's" };
        if let Some(rest) = s.strip_prefix("ConsoleLink: listening") {
            self.event(
                log,
                "CONSOLE",
                &format!(
                    "The {} bridge is {}{rest} -- attach a TN5250 client; it shows 'System not available' while no session is \
                     bound on the display.",
                    if self.station.is_none() { "console" } else { "station" },
                    "listening"
                ),
            );
        } else if let Some(rest) = s.strip_prefix("ConsoleLink: the station is ") {
            self.event(
                log,
                "CONSOLE",
                &format!(
                    "The {} display station is an {} -- a TN5250 client must announce that terminal type.",
                    if whose == "console" { "console's" } else { whose },
                    rest.split(':').next().unwrap_or("")
                ),
            );
        } else if let Some(rest) = s.strip_prefix("ConsoleLink: client gone") {
            self.event(log, "CONSOLE", &format!("The TN5250 client detached (client gone{rest})."));
        } else if let Some(rest) = s.strip_prefix("ConsoleLink: client ") {
            self.event(log, "CONSOLE", &format!("A TN5250 client attached: {rest}."));
        } else if let Some(rest) = s.strip_prefix("ConsoleLink: refused ") {
            self.event(
                log,
                "CONSOLE",
                &format!("A TN5250 client was REFUSED -- {rest}; it was shown which terminal type to reconnect with, and closed."),
            );
        }
    }

    /// Operator input came in: the next write is a new panel even if its bytes repeat.
    pub fn input_arrived(&mut self) {
        self.waiting = false;
        self.last_frame = None;
    }

    /// A 5250 write reached the display: `scr` the display's screen after it, `reads` the
    /// read commands it carries.
    pub fn panel(&mut self, log: &mut dyn PanelLog, frame: &[u8], scr: Option<&Screen>, reads: &[String]) {
        if let Some(scr) = scr {
            self.hidden = scr.fields.iter().filter(|f| f.hidden).map(|f| (f.row, f.col)).collect();
        }
        if self.last_frame.as_deref() == Some(frame) {
            return;
        }
        self.last_frame = Some(frame.to_vec());
        let rows: Vec<String> = scr.map_or_else(Vec::new, Screen::text_rows);
        let text = rows.join("\n");
        let row1 = rows.first().map_or("", |r| r.trim());
        let (sid, title): (Option<String>, String) = match row1.get(..8) {
            Some(id) if id.bytes().all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c)) => {
                (Some(id.to_string()), row1[8..].trim().to_string())
            }
            _ => (None, row1.to_string()),
        };
        let is_clear = scr.is_some_and(|s| s.commands.iter().any(|(n, _)| n == "Clear Unit"));
        let look = &self.look;
        let mut extra = Vec::new();
        if let Some(pct) = percent(&text) {
            extra.push(format!("{pct} % complete"));
        }
        if let Some(est) = after_label(&text, &look.estimated_time_label) {
            extra.push(format!("{est} min estimated"));
        }
        if let Some(elapsed) = after_label(&text, &look.elapsed_time_label).filter(|e| e != "0" && e != "0.0") {
            extra.push(format!("{elapsed} min elapsed (the guest's clock)"));
        }
        if text.contains(&look.disk_selected_text) {
            if let Some(k) = rows.iter().position(|r| r.contains(&look.disk_serial_heading)) {
                if let Some(next) = rows.get(k + 1) {
                    let toks: Vec<&str> = next.split_whitespace().collect();
                    if toks.len() >= 3 {
                        extra.push(format!("{}-{} (serial {}) as the target disk", toks[1], toks[2], toks[0]));
                    }
                }
            }
        }
        let armed = !reads.is_empty();
        if armed {
            self.waiting = true;
        }
        let tail = if armed { "; the read is armed, waiting for the operator" } else { " (no read)" };
        let shown_id = sid.as_ref().map_or(String::new(), |s| format!("{s} "));
        if sid.as_deref() == Some(look.logo_panel_id.as_str()) {
            let fld: Vec<&str> = scr.map_or_else(Vec::new, |s| s.fields.iter().map(|f| f.text.as_str()).filter(|t| !t.is_empty()).collect());
            let now = sys::now();
            self.first_panel_t.get_or_insert(now);
            log.note_panel(&format!("{shown_id}the AS/400 logo panel ({:#x} bytes)", frame.len()));
            self.event(
                log,
                "CONSOLE",
                &format!(
                    "The AS/400 logo panel ({:#x} bytes) is on the display{}{tail}: press Enter.   [{:.0} s of run \
                     time to the first panel]",
                    frame.len(),
                    fld.first().map_or(String::new(), |f| format!(", language feature {f}")),
                    now - self.t0
                ),
            );
            return;
        }
        let extras = if extra.is_empty() { String::new() } else { extra.join(", ") };
        if title.is_empty() && !is_clear {
            let first = rows.iter().map(|r| r.trim()).find(|r| !r.is_empty()).unwrap_or("");
            let first: String = first.chars().take(60).collect();
            self.event(
                log,
                "CONSOLE",
                &format!(
                    "Display updated{}: '{first}'{tail}.",
                    if extra.is_empty() { String::new() } else { format!(" ({extras})") }
                ),
            );
            return;
        }
        let title = if title.is_empty() {
            rows.iter().skip(1).map(|r| r.trim()).find(|r| !r.is_empty()).unwrap_or("(untitled)").to_string()
        } else {
            title
        };
        log.note_panel(&format!("{shown_id}{title} ({:#x} bytes)", frame.len()));
        self.event(
            log,
            "CONSOLE",
            &format!(
                "Panel: {title}{} ({:#x} bytes{}){tail}.",
                if extra.is_empty() { String::new() } else { format!(" -- {extras}") },
                frame.len(),
                sid.as_ref().map_or(String::new(), |s| format!(", id {s}"))
            ),
        );
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(FrontPanel { words, history });

impl ConsolePanels {
    /// The narration's memory: the last frame shown, the read it waits on, the nondisplay
    /// fields it masks.  Its look and its station are the declaration's; when the first panel
    /// came is host time, carried with the run's wall time (`snapshot`'s `WALL`).
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.last_frame);
        w.bool(self.waiting);
        w.put(&self.hidden);
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.last_frame = r.get()?;
        self.waiting = r.bool()?;
        self.hidden = r.get()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_media::profile;

    #[derive(Default)]
    struct Log {
        events: Vec<String>,
        said: Vec<String>,
        noted: Vec<String>,
    }

    impl PanelLog for Log {
        fn event(&mut self, kind: &str, text: &str) {
            self.events.push(format!("{kind} {text}"));
        }

        fn say(&mut self, line: &str) {
            self.said.push(line.to_string());
        }

        fn note_panel(&mut self, text: &str) {
            self.noted.push(text.to_string());
        }
    }

    /// A clear from the service processor blanks the display: it says so on the wire and in the
    /// operator log -- every one, a blank display's too -- the stop report shows it, and the
    /// next code -- the same one again -- is a change.
    #[test]
    fn a_cleared_display_shows_nothing_until_the_next() {
        let (mut p, mut log) = (FrontPanel::new(), Log::default());
        p.clear(&mut log, Step(50));
        assert_eq!(log.events, ["SRC cleared  [front panel]"]);
        p.show(&mut log, Step(100), &[0xC600_4031]);
        assert_eq!(p.clear(&mut log, Step(150)), "PANEL| step 150        clear");
        assert_eq!(log.events[1..], ["SRC LIC C6004031  [front panel]", "SRC cleared  [front panel]"]);
        p.show(&mut log, Step(200), &[0xC600_4031]);
        assert_eq!(log.said[3], "PANEL| step 200        fn11 C6004031");
        assert_eq!(log.events.len(), 4, "the code shown again after a clear is a change");
        p.clear(&mut log, Step(300));
        assert_eq!(
            p.report_lines(),
            [
                "-- FRONT PANEL: 5 display(s)",
                "   step 50         (cleared)",
                "   step 100        C6004031",
                "   step 150        (cleared)",
                "   step 200        C6004031",
                "   step 300        (cleared)"
            ]
        );
    }

    #[test]
    fn the_front_panel_raises_an_src_event_when_its_words_change() {
        let (mut p, mut log) = (FrontPanel::new(), Log::default());
        assert_eq!(p.show(&mut log, Step(100), &[0xC600_4031]), "PANEL| step 100        fn11 C6004031");
        assert_eq!(log.events, ["SRC LIC C6004031  [front panel]"]);
        p.show(&mut log, Step(200), &[0xC600_4031]);
        assert_eq!(log.said[1], "PANEL| step 200        fn11 C6004031  (same)");
        assert_eq!(log.events.len(), 1);
        p.show(&mut log, Step(300), &[0xC600_4031, 0x1234_5678]);
        assert_eq!(log.events[1], "SRC LIC C6004031  fn12 12345678  [front panel]");
        p.show(&mut log, Step(400), &[0xC600_4031]);
        assert_eq!(log.events.len(), 3, "a word that went away is a change");
        assert_eq!(
            p.report_lines(),
            ["-- FRONT PANEL: 4 display(s)", "   step 100        C6004031", "   step 200        C6004031", "   step 300        C6004031 12345678", "   step 400        C6004031", "   panel now: fn11 C6004031"]
        );
        assert_eq!((aid_name(0xF1), aid_name(0x31), aid_name(0xB1), aid_name(0x99)), ("Enter".into(), "F1".into(), "F13".into(), "AID 0x99".into()));
    }

    /// The operator log names who posted a code in the event's kind, from the code's family, and
    /// gives the code itself, then only the later words that are not zero; the wire carries
    /// every word.
    #[test]
    fn an_src_event_says_who_posted_the_code_and_drops_zero_words() {
        let os400 = [0xD900_27C0, 0x60, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!((src_kind(os400[0]), src_text(&os400)), ("SRC OS".to_string(), "D90027C0  fn12 00000060  [front panel]".to_string()));
        assert_eq!((src_kind(0xD600_0484), src_text(&[0xD600_0484, 0x60, 0])), ("SRC LIC".to_string(), "D6000484  fn12 00000060  [front panel]".to_string()));
        assert_eq!(src_text(&[0xC900_2810, 0, 0, 7]), "C9002810  fn14 00000007  [front panel]");
        assert_eq!((src_kind(0xC500_1000), src_text(&[0xC500_1000])), ("SRC LIC".to_string(), "C5001000  [front panel]".to_string()));
        let sources = [0xA600_0000, 0xB800_0000, 0xA900_2000, 0xB900_0000, 0xC100_0000, 0x6380_3001, 0x0000_0000];
        assert_eq!(
            sources.map(SrcSource::of),
            [Some(SrcSource::Lic), Some(SrcSource::Lic), Some(SrcSource::Os400), Some(SrcSource::Os400), None, None, None]
        );
        assert_eq!((src_kind(0x6380_3001), src_text(&[0x6380_3001, 0])), ("SRC".to_string(), "63803001  [front panel]".to_string()), "a code of no family names no one");
        let (mut p, mut log) = (FrontPanel::new(), Log::default());
        assert_eq!(p.show(&mut log, Step(100), &os400), "PANEL| step 100        fn11 D90027C0  fn12 00000060  fn13 00000000  fn14 00000000  fn15 00000000  fn16 00000000  fn17 00000000  fn18 00000000  fn19 00000000");
        assert_eq!(log.events, ["SRC OS D90027C0  fn12 00000060  [front panel]"]);
    }

    fn screen(rows: &[&str], commands: &[&str], fields: &[(u8, u8, &str, bool)]) -> Screen {
        Screen {
            rows: rows.iter().map(|r| format!("{r:<80}")).collect(),
            attrs: vec![0x20; 80 * rows.len()],
            commands: commands.iter().map(|c| (c.to_string(), Vec::new())).collect(),
            fields: fields.iter().map(|(r, c, t, h)| Field { row: *r, col: *c, text: t.to_string(), data: Vec::new(), hidden: *h }).collect(),
            cursor: (1, 1),
        }
    }

    #[test]
    fn a_panel_is_read_by_its_first_row() {
        let look = ScreenText::from_profile(profile::default()).unwrap();
        let mut cp = ConsolePanels::new(look.clone(), sys::now(), None, false);
        let mut log = Log::default();
        let reads = vec!["Read MDT Fields".to_string()];
        cp.panel(&mut log, &[1, 2, 3], Some(&screen(&["05401001   Install Licensed Internal Code", "", "Select one of the following:"], &["Write To Display"], &[])), &reads);
        assert_eq!(log.events, ["CONSOLE Panel: Install Licensed Internal Code (0x3 bytes, id 05401001); the read is armed, waiting for the operator."]);
        assert_eq!(log.noted, ["05401001 Install Licensed Internal Code (0x3 bytes)"]);
        assert!(cp.waiting);
        // the same frame again is not a new panel; operator input makes it one
        cp.panel(&mut log, &[1, 2, 3], None, &[]);
        assert_eq!(log.events.len(), 1);
        cp.input_arrived();
        cp.panel(&mut log, &[1, 2, 3], Some(&screen(&["05401001   Install Licensed Internal Code"], &[], &[])), &[]);
        assert_eq!(log.events[1], "CONSOLE Panel: Install Licensed Internal Code (0x3 bytes, id 05401001) (no read).");

        // the logo, with its language feature and the run time
        let mut logo = log.events.len();
        cp.panel(&mut log, &vec![0u8; 0x400], Some(&screen(&[format!("{}   ", look.logo_panel_id).as_str(), "", "  AS/400"], &[], &[(10, 20, "2924", false)])), &reads);
        assert!(log.events[logo].starts_with("CONSOLE The AS/400 logo panel (0x400 bytes) is on the display, language feature 2924; the read is armed, waiting for the operator: press Enter.   ["), "{}", log.events[logo]);
        assert!(log.events[logo].ends_with(" s of run time to the first panel]"));
        assert_eq!(log.noted.last().unwrap(), &format!("{} the AS/400 logo panel (0x400 bytes)", look.logo_panel_id));

        // progress: a percentage and the time labels
        logo += 1;
        let rows = [
            "Install Licensed Internal Code - Status",
            "",
            "  Install of the LIC in progress",
            "",
            &format!("  {}:        42 %", "Percent complete"),
            &format!("  {} . . . :  12.5 minutes", look.estimated_time_label),
            &format!("  {} . . . . :  0.0 minutes", look.elapsed_time_label),
        ];
        cp.panel(&mut log, &[9, 9], Some(&screen(&rows, &[], &[])), &[]);
        assert_eq!(log.events[logo], "CONSOLE Panel: Install Licensed Internal Code - Status -- 42 % complete, 12.5 min estimated (0x2 bytes) (no read).");

        // no title: an update, with its first non-empty row
        cp.panel(&mut log, &[7], Some(&screen(&["", "", "     Working on it", &format!("{}: 3.0 min", look.elapsed_time_label)], &[], &[])), &[]);
        assert_eq!(log.events[logo + 1], "CONSOLE Display updated (3.0 min elapsed (the guest's clock)): 'Working on it' (no read).");
        // a clear with an untitled first row takes its title from the next
        cp.panel(&mut log, &[8], Some(&screen(&["", "  Sign On", ""], &["Clear Unit"], &[])), &[]);
        assert_eq!(log.events[logo + 2], "CONSOLE Panel: Sign On (0x1 bytes) (no read).");

        // the target disk, named from the row under the serial heading
        let disk = [
            "Select Load Source Device",
            "",
            &format!("  {}", look.disk_selected_text),
            "",
            &format!("  {}    Type   Model", look.disk_serial_heading),
            "  68-0C2E2A2      6607    050",
        ];
        cp.panel(&mut log, &[1], Some(&screen(&disk, &[], &[])), &[]);
        assert_eq!(log.events[logo + 3], "CONSOLE Panel: Select Load Source Device -- 6607-050 (serial 68-0C2E2A2) as the target disk (0x1 bytes) (no read).");

        // another station's events say which station they are
        let mut other = ConsolePanels::new(look, sys::now(), Some("1.0"), false);
        other.panel(&mut log, &[1], Some(&screen(&["Sign On"], &[], &[])), &[]);
        assert_eq!(log.events.last().unwrap(), "TWINAX Station 1.0: Panel: Sign On (0x1 bytes) (no read).");
    }

    // -- what the operator types into a nondisplay field ----------------------------------

    /// Sign On: the user profile at (6, 53), shown; the password at (7, 53), nondisplay.
    fn sign_on(password_hidden: bool) -> Screen {
        screen(&["Sign On"], &[], &[(6, 53, "", false), (7, 53, "", password_hidden)])
    }

    /// The inbound record of Enter with `user` typed at (6, 53) and `password` at (7, 53).
    fn enter(user: &str, password: &str) -> Vec<u8> {
        let mut rec = vec![0x06, 0x35, 0xF1, 0x11, 0x06, 0x35];
        rec.extend(ebcdic::cp037_encode(user).unwrap());
        rec.extend([0x11, 0x07, 0x35]);
        rec.extend(ebcdic::cp037_encode(password).unwrap());
        rec
    }

    /// The operator line the record `rec` writes, after the screens `screens` were shown.
    fn typed(show_hidden_input: bool, screens: &[Screen], rec: &[u8]) -> String {
        let look = ScreenText::from_profile(profile::default()).unwrap();
        let mut cp = ConsolePanels::new(look, sys::now(), None, show_hidden_input);
        let mut log = Log::default();
        let reads = vec!["Read MDT Fields".to_string()];
        for (k, s) in screens.iter().enumerate() {
            cp.panel(&mut log, &[k as u8], Some(s), &reads);
        }
        cp.operator(&mut log, rec);
        log.events.iter().rev().find(|e| e.starts_with("OPERATOR ")).cloned().unwrap()
    }

    #[test]
    fn the_password_is_masked_and_the_user_profile_is_not() {
        let line = typed(false, &[sign_on(true)], &enter("QSECOFR", "SECRET"));
        assert_eq!(line, "OPERATOR Operator: Enter, typed 'QSECOFR', '**MASKED**' (live client).");
        assert!(!line.contains("SECRET"));
    }

    #[test]
    fn show_hidden_input_writes_the_password_as_typed() {
        let line = typed(true, &[sign_on(true)], &enter("QSECOFR", "SECRET"));
        assert_eq!(line, "OPERATOR Operator: Enter, typed 'QSECOFR', 'SECRET' (live client).");
    }

    #[test]
    fn the_mask_follows_the_screen_the_record_answers() {
        // the same address on a later panel whose field there is shown is not masked
        let line = typed(false, &[sign_on(true), sign_on(false)], &enter("QSECOFR", "SECRET"));
        assert!(line.contains("'SECRET'"), "{line}");
        // and a panel that repeats the last frame still tells its fields
        let look = ScreenText::from_profile(profile::default()).unwrap();
        let mut cp = ConsolePanels::new(look, sys::now(), None, false);
        let mut log = Log::default();
        cp.panel(&mut log, &[1], Some(&sign_on(false)), &[]);
        cp.panel(&mut log, &[1], Some(&sign_on(true)), &[]);
        cp.operator(&mut log, &enter("QSECOFR", "SECRET"));
        assert!(log.events.last().unwrap().contains("'**MASKED**'"), "{:?}", log.events.last());
    }

    #[test]
    fn an_empty_hidden_field_is_not_named() {
        let mut rec = enter("QSECOFR", "");
        assert_eq!(rec.pop(), Some(0x35), "the record ends at the password field's address");
        rec.push(0x35);
        let line = typed(false, &[sign_on(true)], &rec);
        assert_eq!(line, "OPERATOR Operator: Enter, typed 'QSECOFR' (live client).");
        assert!(!line.contains("MASKED"));
    }

    #[test]
    fn masking_is_the_default() {
        assert!(!crate::config::default_chassis().log.show_hidden_input);
        assert!(!crate::config::LogSection::default().show_hidden_input);
    }
}
