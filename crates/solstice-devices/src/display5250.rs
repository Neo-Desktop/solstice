//! A generic 5250 display station: an EBCDIC screen, the 5250 commands and
//! orders that paint it, and the operator record it hands back.
//!
//! One driver serves every station of the catalog ([`crate::stations`]).  What
//! differs between them is the station's row there, never a test of its device
//! type here: the device type and model its Query Reply reports, and the
//! alternate presentation space `04 20` Clear Unit Alternate selects -- or that
//! it has none, in which case the command is REJECTED ([`Rejection`], sense
//! `10030101`, SA21-9247-06 2-10) and the write it arrived in is not applied.
//!
//! The station is handed the 5250 datastream with the TH and RH already
//! stripped ([`Display::write`]); framing the record it gives back as a PIU and
//! pairing it with the write it answers is the CONTROLLER's work, and so is
//! what to do about a rejection.
//!
//! What this type owns, and what it deliberately does not:
//!
//! * **The screen.**  1,920 EBCDIC cells plus an attribute plane, 24 × 80, or
//!   the station's alternate presentation space after a Clear Unit Alternate.
//!   [`Display::screen`] renders it as rows of characters (cp037 → Unicode); a
//!   cell below `0x40` — an attribute cell, a null — renders as a space, which
//!   is what an operator log and a test assert on.
//! * **The read gate**: a write whose datastream ends in a read command arms a
//!   read, and a record delivered while no read is armed is DROPPED by the
//!   guest, so [`Display::take_input`] refuses to hand one over
//!   ([`Display::pending_read`] is `None`).
//! * **The Query Reply**: `04 f3 00 05 d9 70 00` is answered by the DEVICE, out
//!   of its own device type and model.
//!
//! It owns no SNA, no LSID, no timing: no TH, no RH, no `TRIGGER_DELAY`, no
//! input freeze.
//!
//! ## The order set
//!
//! Inside a Write To Display:
//!
//! | order | meaning | here |
//! |---|---|---|
//! | `01` | Start of Header | skipped by its length byte ([`Display5250::decode`]) |
//! | `11` | Set Buffer Address | yes |
//! | `13` | Insert Cursor | yes |
//! | `02` | Repeat to Address | yes |
//! | `12` | Erase to Address | yes |
//! | `1d` | Start of Field | yes |
//! | `10` | Transparent Data | yes |
//! | `03` | named, one byte skipped | yes |
//! | `20`–`3f` | display attribute, one cell | yes |
//! | `>= 40` | EBCDIC text | yes |
//!
//! **`01` Start of Header** must be consumed by its length: a decoder that
//! falls through the header's own bytes reads the `10` that ends a prompt's
//! header as a Transparent Data order of length `0x1115` and paints the whole
//! rest of the panel as literal text from row 1 — and the `04 62` Read Screen
//! image is taken from these cells, so OS/400's F1 help, which redraws its
//! backdrop out of that image, would bring the garbage back.
//!
//! What the header bytes MEAN is **DECLARED**: lib5250/tn5250 reads the order
//! as a length byte then, for a length of 7, a resequence flag, two reserved
//! bytes, an error row, and a three-byte command-key (function-key) mask (the
//! 5250 functions reference, SA21-9247-06, documents it).  A prompt's header
//! `07 00 00 00 19 00 00 10` has fourth byte `0x19` = 25, the 5250 error line,
//! which fits that reading.  Nothing here depends on it: this decoder skips the
//! header by its length and paints nothing from it.
//!
//! ## Two rules this decoder keeps
//!
//! 1. **Unknown orders are counted** ([`Display5250::unknown_orders`]), never
//!    silently skipped: a skipped unknown is a screen that can be wrong in a way
//!    no test sees.
//! 2. **A Write Structured Field is consumed by its `LL` length** rather than
//!    abandoning the rest of the datastream: length-driven skipping is what the
//!    datastream says.
//!
//! ## The read gate is last-write-wins here
//!
//! The guest's own read-pending bit is STICKY: a write-read sets it and only
//! the read's response or a retract clears it, so a status screen painted
//! between the arming write and the operator's key does not disarm anything.
//! [`Display::pending_read`] is specified as "what the LAST write asked for"
//! (`display.rs`), so that is what this implements: a plain write following an
//! arming write disarms the read.  The outstanding-read bookkeeping belongs to
//! the controller, which keeps it.

use std::collections::VecDeque;

use crate::datastream::{self, command_name, Token, ESC};
use crate::display::{aid, read_kind_of, sense, Display, Inbound, ReadKind, Rejection, SYSREQ_ATTR};
use crate::stations::{self, StationModel, UnknownStation};
use crate::text::{self, ControllerTables, TextScreen};

/// Rows of every station's primary presentation space: the size a station
/// powers on in, and the size `04 40` Clear Unit sets (SA21-9247-06 2-9).
///
/// A station's ALTERNATE presentation space is its catalog row's
/// ([`StationModel::alternate`]): `04 20` Clear Unit Alternate sets it and `04 40`
/// Clear Unit sets 24 × 80 back (2-9/2-10).  The system switches a 27 × 132
/// station to it for its wide displays (a spooled report, the source editor),
/// each wide run ended by a bare `04 40`.
pub const ROWS: usize = 24;
/// Columns of every station's primary presentation space.
pub const COLS: usize = 80;
const CELLS: usize = ROWS * COLS;

/// EBCDIC blank.
const BLANK: u8 = 0x40;
/// EBCDIC null: the cell a cleared screen is full of (SA21-9247-06 2-9, 2-10).  It is painted as
/// a blank.
const NULL: u8 = 0x00;
/// The attribute a cleared screen carries.
const BLANK_ATTR: u8 = 0x20;

/// The field format word (SA21-9247-06 2-68): its first two bits are `01`, which is what
/// tells an input field's SF from an output field's.
const FFW_ID_MASK: u16 = 0xc000;
const FFW_ID: u16 = 0x4000;
/// The FFW's modified data tag.
const FFW_MDT: u16 = 0x0800;
/// The FFW's shift/edit specification (first byte, bits 5-7) and its signed numeric value.
const FFW_SHIFT_EDIT: u16 = 0x0700;
const FFW_SIGNED_NUMERIC: u16 = 0x0700;

/// EBCDIC minus: a signed numeric field's sign position when the value is negative.
const MINUS: u8 = 0x60;

/// The format table header's data-included switches (SOH header bytes 5-7, SA21-9247-06
/// 2-139): bit `n - 1` set masks command function key `n`, whose aid then returns the
/// cursor address and the aid code with no field data.  A header that does not code the
/// bytes, or no header at all, masks no key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CommandKeyMask(u32);

impl CommandKeyMask {
    /// The switches out of an SOH's header bytes (the bytes after its length byte).
    fn from_header(header: &[u8]) -> Self {
        let byte = |k: usize| header.get(k).copied().unwrap_or(0) as u32;
        CommandKeyMask((byte(4) << 16) | (byte(5) << 8) | byte(6))
    }

    fn masks(self, key: u8) -> bool {
        (1..=24).contains(&key) && self.0 & (1 << (key - 1)) != 0
    }
}

/// The two bytes a Save Screen image leads with: a Restore Screen command, so
/// that the guest's raw replay of the image IS a restore.
///
/// How the guest replays it:
///
/// * its Save copies the `04 02` halfword into the FIRST TWO BYTES of its
///   6,144-byte Save buffer, so the device's reply data lands at `buf+2`;
/// * its Restore points the request at `buf+2` and passes the saved length
///   through untouched, so the datastream it puts on the wire is **the
///   device's reply bytes, verbatim, first byte first**; nothing is prepended.
///   On the wire: `3c c0 03 80 00 04 12 04 40 04 11 00 00` — TH+RH plus the
///   eight bytes the station answered the Save Screen with.
///
/// So the image must itself rebuild the screen: an image that were only a
/// Clear Unit and an empty write would BLANK the screen it was supposed to put
/// back.  The image is built from the display's own state
/// ([`Display5250::build_save_image`]).
pub const SAVE_IMAGE_LEAD: [u8; 2] = [0x04, 0x12];

/// The most bytes a Save Screen reply may carry: the guest's Save buffer is
/// `0x1800` = 6,144 bytes and its Save has already stamped `04 02` into the
/// first two, so the reply lands in 6,142.
///
/// Past it the guest never writes to the console again — no SRC, no `-RSP`, no
/// exception.  So this is a HARD limit, not a target.  A controller holding an
/// image longer than this must HALT and say so: answering an I/O request with
/// bytes we know the guest cannot hold is the same class of mistake as
/// answering one we cannot decode.  Truncating would be worse — a truncated
/// datastream is a valid datastream that paints the wrong screen.
pub const SAVE_IMAGE_MAX: usize = 0x1800 - 2;

/// The first SPD bus state version (`solstice_bus::bus::STATE_VERSION`) whose 5250 displays
/// carry their Text Assist screen and tables.  A display's state read at an earlier version
/// (`Reader::layout`) is in no WP mode.
pub const TEXT_ASSIST_STATE_VERSION: u16 = 4;

/// cp037 for `0x40..=0xff`, the range a painted cell can hold.  `0xff` (cp037
/// U+009F, a control) is rendered as a space; every other entry is the code
/// page's own character.
#[rustfmt::skip]
const CP037_HIGH: [char; 192] = [
    ' ', ' ', 'â', 'ä', 'à', 'á', 'ã', 'å', // 0x40
    'ç', 'ñ', '¢', '.', '<', '(', '+', '|', // 0x48
    '&', 'é', 'ê', 'ë', 'è', 'í', 'î', 'ï', // 0x50
    'ì', 'ß', '!', '$', '*', ')', ';', '¬', // 0x58
    '-', '/', 'Â', 'Ä', 'À', 'Á', 'Ã', 'Å', // 0x60
    'Ç', 'Ñ', '¦', ',', '%', '_', '>', '?', // 0x68
    'ø', 'É', 'Ê', 'Ë', 'È', 'Í', 'Î', 'Ï', // 0x70
    'Ì', '`', ':', '#', '@', '\'', '=', '"', // 0x78
    'Ø', 'a', 'b', 'c', 'd', 'e', 'f', 'g', // 0x80
    'h', 'i', '«', '»', 'ð', 'ý', 'þ', '±', // 0x88
    '°', 'j', 'k', 'l', 'm', 'n', 'o', 'p', // 0x90
    'q', 'r', 'ª', 'º', 'æ', '¸', 'Æ', '¤', // 0x98
    'µ', '~', 's', 't', 'u', 'v', 'w', 'x', // 0xa0
    'y', 'z', '¡', '¿', 'Ð', 'Ý', 'Þ', '®', // 0xa8
    '^', '£', '¥', '·', '©', '§', '¶', '¼', // 0xb0
    '½', '¾', '[', ']', '¯', '¨', '´', '×', // 0xb8
    '{', 'A', 'B', 'C', 'D', 'E', 'F', 'G', // 0xc0
    'H', 'I', '\u{ad}', 'ô', 'ö', 'ò', 'ó', 'õ', // 0xc8
    '}', 'J', 'K', 'L', 'M', 'N', 'O', 'P', // 0xd0
    'Q', 'R', '¹', 'û', 'ü', 'ù', 'ú', 'ÿ', // 0xd8
    '\\', '÷', 'S', 'T', 'U', 'V', 'W', 'X', // 0xe0
    'Y', 'Z', '²', 'Ô', 'Ö', 'Ò', 'Ó', 'Õ', // 0xe8
    '0', '1', '2', '3', '4', '5', '6', '7', // 0xf0
    '8', '9', '³', 'Û', 'Ü', 'Ù', 'Ú', ' ', // 0xf8
];

/// One EBCDIC byte as it is painted: below `0x40` — attribute cell, null — is a
/// space, the rest is cp037.
pub fn cp037_char(b: u8) -> char {
    if b < 0x40 {
        ' '
    } else {
        CP037_HIGH[(b - 0x40) as usize]
    }
}

/// The cp037 byte for a character, by reverse lookup in the paint table;
/// anything outside it becomes a blank.  Used for the declared device type and
/// model of the Query Reply, and by the twinax frame scripts.
pub fn cp037_byte(c: char) -> u8 {
    match CP037_HIGH.iter().position(|&x| x == c) {
        Some(i) => 0x40 + i as u8,
        None => BLANK,
    }
}

/// A 5250 command as decoded: the command byte and the control bytes it carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub code: u8,
    pub control: Vec<u8>,
}

impl Command {
    /// The command's name; `""` for one no table names.
    pub fn name(&self) -> &'static str {
        command_name(self.code)
    }
}

/// A field a `1d` Start of Field order defined.  `col` is the column the
/// field's DATA starts in: the attribute byte occupies the cell before it, so a
/// field defined with the cursor in column 80 reports column 81 — off the
/// grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub row: u8,
    pub col: u8,
    pub ffw: u16,
    pub fcws: Vec<u16>,
    pub attr: u8,
    pub len: u16,
    pub data: Vec<u8>,
}

impl Field {
    /// The field's initial data, cp037-decoded, trailing blanks trimmed.
    pub fn text(&self) -> String {
        let s: String = self.data.iter().map(|&b| cp037_char(b)).collect();
        s.trim_end().to_string()
    }
}

/// A 5250 display station, of the type and model its catalog row describes.
#[derive(Debug, Clone)]
pub struct Display5250 {
    /// What this station is: its Query Reply's device type and model, and its
    /// alternate presentation space if it has one.
    station: &'static StationModel,
    /// The presentation space: [`ROWS`] × [`COLS`], or the station's alternate
    /// after a Clear Unit Alternate.  `cells`/`attrs` are always `rows * cols`
    /// long.
    rows: usize,
    cols: usize,
    cells: Vec<u8>,
    attrs: Vec<u8>,
    /// Linear buffer address, 0-based and MONOTONIC: an order's end address is
    /// compared against the raw `pos`, which wraps only when it paints, and the
    /// RA/EA fill rules fall out of that.
    pos: usize,
    cursor: (u8, u8),
    /// Did an order or a text screen place the cursor since the last clear?  While none
    /// has, the cursor is where a station puts it by itself ([`Display5250::home_default`]).
    cursor_placed: bool,
    /// `cursor_placed` as the System Request line found it, for when the line goes.
    placed_before_sysreq: bool,
    fields: Vec<Field>,
    /// The format table's header: the bytes of the last Start of Header order in force (those
    /// after its length byte), empty when there is none.  Its bytes 5-7 say which command
    /// function keys return no field data ([`CommandKeyMask`]); the screen's image writes the
    /// whole header back, so a restored or repainted screen keeps it.
    header: Vec<u8>,
    commands: Vec<Command>,
    unknown: Vec<(u8, usize)>,
    pending: Option<ReadKind>,
    queue: VecDeque<Inbound>,
    /// The Save Screen image — the DATASTREAM that rebuilds this screen, the
    /// same bytes that went on the wire.  There is no second, private copy of
    /// the grid: a restore replays this, so a restore can only put back what
    /// the guest was actually given.
    saved: Option<Vec<u8>>,
    /// The two control bytes of the last Write To Display, carried into the
    /// image's own `04 11` so a restored screen is written the way the saved
    /// one was.
    wtd_control: [u8; 2],
    /// Set while [`Display5250::restore`] is replaying the image through
    /// [`Display5250::decode`], so a malformed image holding its own `04 12`
    /// cannot recurse.
    replaying: bool,
    /// THE SYSTEM REQUEST STATE (SA21-9247-06 2-127): the
    /// screen as it was when the operator pressed Sys Req, put back whole when
    /// the state ends.  `None` outside the state.
    sysreq: Option<ScreenState>,
    /// The "system available" state the controller sets ([`Display::system_available`]):
    /// false at power-on, until the controller has an LU-LU session bound for the station.
    system_available: bool,
    /// Text Assist ([`Display::set_text_assist`]): the station takes the text data stream.
    text_assist: bool,
    /// WP mode: the text screen a `D9 34` Define Text Screen Format defined, until a Clear
    /// Unit, a Clear Unit Alternate or a Clear Format Table ends it.  `None` is DP mode.
    text: Option<TextScreen>,
    /// The controller's text tables (`D9 30`, `31`, `39`, `3A`), as the host last sent them.
    /// A 5494 keeps them once for every display it serves; this station keeps the copy its
    /// own host sent, which is what a client attaching to it needs to be sent again.
    tables: ControllerTables,
    /// The last command [`Display5250::decode`] took was a Write Structured Field carrying a
    /// `D9 32` Read Text Screen: the write arms the read.  Not state: it lives for one write.
    reads_text: bool,
}

/// Everything [`Display5250::end_system_request`] puts back.  Whole, not just
/// the error line: the system request line replaces any field defined on that
/// row, and the cursor moves to it.
#[derive(Debug, Clone)]
struct ScreenState {
    cells: Vec<u8>,
    attrs: Vec<u8>,
    fields: Vec<Field>,
    cursor: (u8, u8),
    pos: usize,
}

/// The default station, [`stations::DEFAULT`]: the 3477 model FC (display unit `3477` / `0FC`).
impl Default for Display5250 {
    fn default() -> Self {
        Self::new(stations::DEFAULT)
    }
}

impl Display5250 {
    /// The answer to a Read Input Fields (`04 42`, SA21-9247-06 2-6), composed out of the
    /// display's own format table as a 5250 display composes it: the contents of ALL input
    /// fields in format-table order, bypass fields included, with no orders, nulls as blanks,
    /// and a signed numeric field without its sign position (the zone of its last digit `D`
    /// when the sign is a minus, 2-70).  Field data goes only with Enter, Roll Up/Down and a
    /// command function key the format table's header does not mask, and only when the master
    /// MDT is on; otherwise the record is the cursor and the aid.
    ///
    /// A TN5250 client may report what the operator keyed the way Read MDT Fields answers --
    /// an SBA and the data for each field it chose to send, whatever read is armed.  Handed to
    /// the host as it is, every field the client left out (a hidden bypass field, say) shifts
    /// every later one, and the SBA bytes are read as field data.  So the client's keying goes
    /// into the presentation space first, and the answer is built from that.  A record that
    /// is already in this form (no SBA) is the client's own answer and passes through.
    fn input_fields_reply(&mut self, record: Inbound) -> Inbound {
        if record.fields.first().is_some_and(|&b| b != 0x11) {
            return record;
        }
        self.apply_keying(&record.fields);
        let data_key = match record.aid {
            aid::ENTER | aid::ROLL_UP | aid::ROLL_DOWN => true,
            a => aid::function_key_number(a).is_some_and(|key| !CommandKeyMask::from_header(&self.header).masks(key)),
        };
        if !data_key {
            return Inbound { fields: Vec::new(), ..record };
        }
        Inbound { fields: self.all_input_fields_data(), ..record }
    }

    /// The answer to a Read Immediate (`04 72`, SA21-9247-06 2-5), which the display executes
    /// when it receives it, with no aid key: the cursor address, aid code hex 00, and -- when
    /// the master MDT bit is set -- the contents of all input fields, as Read Input Fields
    /// returns them.  Queued Read commands and pending aid codes are not cleared, so a record
    /// the operator queued stays queued.
    fn read_immediate_reply(&self) -> Inbound {
        let (row, col) = self.cursor;
        Inbound { row, col, aid: aid::NONE, fields: self.all_input_fields_data() }
    }

    /// The contents of all input fields in format-table order, no orders, nulls as blanks, a
    /// signed numeric field without its sign position (2-70); empty when the master MDT bit is
    /// off (no input field has its MDT on).
    fn all_input_fields_data(&self) -> Vec<u8> {
        let master_mdt = self.input_fields().any(|f| f.ffw & FFW_MDT != 0);
        if !master_mdt {
            return Vec::new();
        }
        let mut out = Vec::new();
        for f in self.input_fields() {
            let start = self.field_start(f);
            let mut data: Vec<u8> = (start..start + f.len as usize)
                .map(|at| match self.cells.get(at).copied().unwrap_or(0x00) {
                    0x00 => BLANK,
                    b => b,
                })
                .collect();
            if f.ffw & FFW_SHIFT_EDIT == FFW_SIGNED_NUMERIC {
                let sign = data.pop();
                if let (Some(MINUS), Some(last)) = (sign, data.last_mut()) {
                    *last = 0xd0 | (*last & 0x0f);
                }
            }
            out.extend_from_slice(&data);
        }
        out
    }

    /// The operator's answer to a Read Text Screen, taken into the text screen: each line
    /// record it carries (SC30-3533-04 Table 15-55, the lines the operator changed) becomes its
    /// row's own, painted and with its operator-modified and body-modified flags (F1 bits 3
    /// and 4) cleared, because the host now has the change.  A later Save Screen or repaint
    /// shows what the operator typed, not the host's last write.  The record itself goes to
    /// the host as it is; a response the station cannot read changes nothing here.
    fn take_text_response(&mut self, record: &Inbound) {
        let Some(screen) = self.text.as_ref() else { return };
        let Some(Ok(lines)) = text::response_lines(&record.fields, screen.two_byte_lengths()) else { return };
        for mut line in lines {
            line.record[0] &= !0x18;
            if !self.paint_line(&line) {
                continue;
            }
            if let Some(s) = self.text.as_mut() {
                s.keep(line);
            }
        }
        self.cursor = (record.row, record.col);
        self.cursor_placed = true;
    }

    /// Put an SBA-form keying report into the presentation space: each SBA addresses a
    /// field's first data position and is followed by that field's contents less their
    /// trailing nulls, so the rest of the field is null.  A keyed input field's MDT goes on.
    fn apply_keying(&mut self, report: &[u8]) {
        let mut i = 0;
        while i + 3 <= report.len() && report[i] == 0x11 {
            let at = (report[i + 1] as usize).saturating_sub(1) * self.cols
                + (report[i + 2] as usize).saturating_sub(1);
            let data_start = i + 3;
            let data_end = report[data_start..]
                .iter()
                .position(|&b| b == 0x11)
                .map_or(report.len(), |p| data_start + p);
            let data = &report[data_start..data_end];
            let field = self.fields.iter().position(|f| f.ffw & FFW_ID_MASK == FFW_ID && self.field_start(f) == at);
            let width = field.map_or(data.len(), |k| self.fields[k].len as usize);
            for k in 0..width {
                if let Some(cell) = self.cells.get_mut(at + k) {
                    *cell = data.get(k).copied().unwrap_or(0x00);
                }
            }
            if let Some(k) = field {
                self.fields[k].ffw |= FFW_MDT;
            }
            i = data_end;
        }
    }

    /// The format table's input fields, in order: the fields whose SF carried an FFW.
    fn input_fields(&self) -> impl Iterator<Item = &Field> {
        self.fields.iter().filter(|f| f.ffw & FFW_ID_MASK == FFW_ID)
    }

    /// A field's first data position as a buffer index.  Linear, so a field whose attribute
    /// ends a row (its column is one past the last) starts the next row.
    fn field_start(&self, f: &Field) -> usize {
        (f.row as usize).saturating_sub(1) * self.cols + (f.col as usize).saturating_sub(1)
    }

    /// A station of the type and model `station` describes, powered on: a
    /// cleared 24 × 80 screen (nulls, drawn as blanks), no fields, no read armed.
    pub fn new(station: &'static StationModel) -> Self {
        Display5250 {
            station,
            rows: ROWS,
            cols: COLS,
            cells: vec![NULL; CELLS],
            attrs: vec![BLANK_ATTR; CELLS],
            pos: 0,
            cursor: (1, 1),
            cursor_placed: false,
            placed_before_sysreq: true,
            fields: Vec::new(),
            header: Vec::new(),
            commands: Vec::new(),
            unknown: Vec::new(),
            pending: None,
            queue: VecDeque::new(),
            saved: None,
            wtd_control: [0x00, 0x00],
            replaying: false,
            sysreq: None,
            system_available: false,
            text_assist: false,
            text: None,
            tables: ControllerTables::default(),
            reads_text: false,
        }
    }

    /// The text screen, while the station is in WP mode.
    pub fn text_screen(&self) -> Option<&TextScreen> {
        self.text.as_ref()
    }

    /// The station a declaration names: its device type (a display unit's
    /// CCIN) and its model, in either spelling ([`stations::lookup`]).  A
    /// station the catalog does not describe is refused, naming what was asked
    /// and listing what there is.
    pub fn declared(devtype: &str, model: &str) -> Result<Self, UnknownStation> {
        match stations::lookup(devtype, model) {
            Some(station) => Ok(Self::new(station)),
            None => Err(UnknownStation { devtype: devtype.to_string(), model: model.to_string() }),
        }
    }

    /// The catalog row this station is.
    pub fn station(&self) -> &'static StationModel {
        self.station
    }

    /// How many order or command bytes this station could not decode, over its
    /// whole life.  A non-zero count is not a failure — the golden AS/400 frame
    /// pads with nulls — but it is never zero by accident either.
    pub fn unknown_orders(&self) -> usize {
        self.unknown.iter().map(|&(_, n)| n).sum()
    }

    /// The distinct bytes [`Display5250::unknown_orders`] counted, with their
    /// counts, in the order first seen.
    pub fn unknown_order_codes(&self) -> &[(u8, usize)] {
        &self.unknown
    }

    /// The commands decoded from the most recent [`Display::write`], in order.
    pub fn commands(&self) -> &[Command] {
        &self.commands
    }

    /// The fields the current screen's Start of Field orders defined; a Clear
    /// Unit forgets them.
    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    /// The cursor, 1-based (row, column): where the last Insert Cursor order placed it, or,
    /// when none has since the screen was cleared, the first position of the first input
    /// field that is not bypass, or (1, 1) on a screen with no such field.
    pub fn cursor(&self) -> (u8, u8) {
        self.cursor
    }

    /// Where the station DRAWS its cursor: [`Display5250::cursor`] while the system is
    /// available, the upper-right corner -- row 1, the last column -- while it is not.
    ///
    /// The upper-right corner is how real 5250 stations show that no controller has
    /// contacted them (no host session): observed on the stations themselves, not taken from
    /// the functions reference, whose power-on and Clear Unit states put the cursor at row 1,
    /// column 2 -- a different state.  Once the controller contacts the station it draws the
    /// cursor where the controller says and turns its "system available" indicator on.
    pub fn drawn_cursor(&self) -> (u8, u8) {
        if self.system_available {
            self.cursor
        } else {
            (1, self.cols as u8)
        }
    }

    /// 1-based (row, column) of the first occurrence of `needle` in the
    /// rendered screen, or `None`.
    pub fn find(&self, needle: &str) -> Option<(usize, usize)> {
        let want: Vec<char> = needle.chars().collect();
        if want.is_empty() {
            return None;
        }
        for r in 0..self.rows {
            let row: Vec<char> =
                (0..self.cols).map(|c| cp037_char(self.cells[r * self.cols + c])).collect();
            for start in 0..row.len().saturating_sub(want.len() - 1) {
                if row[start..start + want.len()] == want[..] {
                    return Some((r + 1, start + 1));
                }
            }
        }
        None
    }

    /// Put the saved image back on the screen, by REPLAYING IT: the image is a
    /// datastream, and this decodes it, exactly as the guest's own raw replay
    /// of it does ([`SAVE_IMAGE_LEAD`]).  There is no private copy to fall back
    /// on, so this cannot succeed where a client would fail.  With no save
    /// taken it does nothing and answers `false`.
    ///
    /// The image's own first two bytes are its `04 12` lead, skipped here: they
    /// are the command that got us here, and decoding them would be the
    /// restore calling itself.
    ///
    /// An image is this station's own, so it carries only commands the station
    /// accepts; a rejection from one is passed on all the same.
    pub fn restore(&mut self) -> Result<bool, Rejection> {
        let Some(image) = self.saved.clone() else {
            return Ok(false);
        };
        if self.replaying {
            return Ok(false);
        }
        self.replaying = true;
        // The commands the caller is decoding are its own; a replay's Clear
        // Unit and Write To Display are not commands the guest sent.
        let outer = std::mem::take(&mut self.commands);
        let body = &image[SAVE_IMAGE_LEAD.len().min(image.len())..];
        let replayed = self.decode(body);
        self.commands = outer;
        self.replaying = false;
        replayed.map(|()| true)
    }

    /// The Save Screen image: a datastream that rebuilds THIS screen, cells,
    /// attributes, fields and cursor, for a client that has never seen it.
    ///
    /// **ONE PASS, ROW-MAJOR.**  The buffer is
    /// walked once from cell 0 to cell 1,919 and every cell is written by
    /// exactly one order; nothing writes over anything an earlier order already
    /// placed.  `04 12` (the lead the guest replays into a Restore Screen),
    /// then:
    ///
    /// 1. `04 40` Clear Unit — a known starting point, and every cell it does
    ///    not mention afterwards is a null for free;
    /// 2. `04 11 <cc1> <cc2>` Write To Display, carrying the control bytes of
    ///    none).  **DECLARED**: a panel painted by several writes has several
    ///    sets — a command prompt's three are `00 20`, `00 10`, `00 08` — and
    ///    the image is one write, so it can only carry one.  The last is the one
    ///    in force when the screen was saved.  What the control bytes MEAN is
    ///    SA21-9247-06 2-39/2-40: first byte bits 0-2 lock the keyboard for every
    ///    value but `000`, second byte bit 4 (`0x08`) unlocks it and clears
    ///    unserviced aid requests.  The guest arms its own read after a restore
    ///    (`04 52 00 00` in the write that follows the replay).
    /// 3. the walk.  At each cell, in this order:
    ///    * a field's ATTRIBUTE cell (the cell before [`Field::col`]) —
    ///      `1d` Start of Field, FFW verbatim (MDT bit and all), the FCWs, the
    ///      attribute, the length, then the field's data taken FROM THE CELLS
    ///      AS THEY ARE NOW, raw, nulls included, and the walk resumes AFTER
    ///      the field;
    ///    * a null — skipped, step 1 painted it (a Clear Unit writes nulls,
    ///      SA21-9247-06 2-9);
    ///    * a standalone attribute byte `20`–`3f` — written literally, one
    ///      byte, which is both the cell and the plane (a Repeat to Address
    ///      does not touch the attribute plane, so an attribute cell is never
    ///      a run);
    ///    * any other byte below `0x40` — an `02` Repeat to Address over its
    ///      whole run;
    ///    * text — the run of `>= 0x40` bytes, written literally, blanks
    ///      INLINE while a gap is shorter than the 3-byte Set Buffer Address
    ///      that would skip it, and a long run of one repeated byte (blanks
    ///      included) as a Repeat to Address;
    ///
    ///    an `11` Set Buffer Address is emitted only where the walk has skipped
    ///    cells, so every SBA in the image strictly increases the address;
    /// 4. `13 <row> <col>` Insert Cursor.
    ///
    /// **`10` Transparent Data is never emitted**: OS/400 sends TD in no panel,
    /// a client need not implement it, and the same cell is a Repeat to Address
    /// in the panel's own datastream.  A byte-level lint below asserts no `0x10`
    /// order is in the image.
    ///
    /// **One pass, because two passes corrupt.**  An encoder that emitted every
    /// field as `SBA + SF` and THEN walked the cells writing text and attributes
    /// over the same positions would land data bytes on attribute cells; a
    /// station with a separate attribute plane survives that, a real terminal
    /// applies the writes literally and the field comes apart.
    ///
    /// **Runs are not an optimisation, they are the fit.**  The system's IPL
    /// status panel's own write is `11 01 01 20 02 18 50 00`: one Repeat to
    /// Address filling all 1,920 cells with `0x00`, four bytes on the wire.  A
    /// cell-per-byte encoder answers it with more than the guest's 6,144-byte
    /// Save buffer holds ([`SAVE_IMAGE_MAX`]); the runs give it back as the four
    /// bytes it arrived as.
    ///
    /// The one state this could not express — a cell whose attribute plane
    /// still carried an older attribute the cell itself no longer holds — is
    /// gone by construction: [`Display5250::put`] makes the plane follow the
    /// cell, because a real 5250 has one buffer and a data byte written over an
    /// attribute replaces it.
    pub fn build_save_image(&self) -> Vec<u8> {
        if let Some(screen) = &self.text {
            // WP mode: the text screen rebuilds itself ([`Display5250::text_image`]).
            let mut out = SAVE_IMAGE_LEAD.to_vec();
            out.extend(self.text_image(screen, false));
            return out;
        }
        self.build_image(false)
    }

    /// The image walk.  A Clear Unit leaves every cell a null (SA21-9247-06
    /// 2-9), here and on a client, so a run of nulls outside a field is never
    /// written: the image's own Clear Unit already put it there, and a Set
    /// Buffer Address skips it.  IBM Host On Demand MEASURABLY mishandles a
    /// Repeat to Address of nulls between fields: on DFU's record panel
    /// (WRKMBRPDM option 18 over QUSRSYS/QATOCSTART, a record shown) the labels
    /// vanished and the fields ran together in one wrapping line, and the same
    /// image with each such order turned into a Set Buffer Address painted
    /// correctly.  The guest's own write paints the same cells with a Set Buffer
    /// Address per row.
    ///
    /// `blanks_skipped` is the client's form ([`Display5250::screen_datastream`]):
    /// a blank outside a field is skipped too, as a null is -- the two look the
    /// same and no key or read tells them apart outside a field.  The Save
    /// Screen image writes the blanks, so a restore puts back every cell byte.
    fn build_image(&self, blanks_skipped: bool) -> Vec<u8> {
        /// Blanks cheaper to write inline than to skip with a 3-byte Set
        /// Buffer Address.
        const GAP: usize = 3;

        let (cols, cells_n) = (self.cols, self.cells.len());
        let mut out = SAVE_IMAGE_LEAD.to_vec();
        // The command that gives a station THIS presentation space: a restore of a
        // screen in the alternate space must put the station back in it
        // (SA21-9247-06 2-10), and a 24 x 80 one must take it out.  `00` =
        // "maintain currently defined partition", the byte the guest itself
        // sends.  A station with no alternate space is never in one, so its image
        // never carries the command it would reject.
        if self.in_alternate() {
            out.extend_from_slice(&[0x04, 0x20, 0x00]); // Clear Unit Alternate
        } else {
            out.extend_from_slice(&[0x04, 0x40]); // Clear Unit
        }
        out.extend_from_slice(&[0x04, 0x11, self.wtd_control[0], self.wtd_control[1]]);
        // The format table's header, as the write that defined the screen sent it: a Clear
        // Unit takes the header away and leaves every command function key returning data
        // (SA21-9247-06 2-139), so an image without it would restore a screen whose masked
        // keys now send their fields.
        if !self.header.is_empty() {
            out.extend_from_slice(&[0x01, self.header.len() as u8]);
            out.extend_from_slice(&self.header);
        }

        // Where each field's Start of Field goes: its ATTRIBUTE cell, the cell
        // before its data.  `Field::col` is the DATA column and is 1-based, so
        // it is at least 2 and the subtraction cannot underflow.
        let mut field_at: Vec<Option<&Field>> = vec![None; cells_n];
        for f in &self.fields {
            let p = (f.row as usize - 1) * cols + f.col as usize - 2;
            if p < cells_n {
                field_at[p] = Some(f);
            }
        }

        // The buffer address the decoder will be at when it reads the next
        // order, so a Set Buffer Address is emitted only where one is needed.
        let mut at: Option<usize> = None;
        let sba = |out: &mut Vec<u8>, at: &mut Option<usize>, i: usize| {
            if *at != Some(i) {
                out.extend_from_slice(&[0x11, (i / cols) as u8 + 1, (i % cols) as u8 + 1]);
                *at = Some(i);
            }
        };
        // A byte a field's data may carry: text, or a null.  Anything else in
        // `01..3f` is an ORDER to the decoder and cannot be field data.
        let data_byte = |b: u8| b >= BLANK || b == 0x00;

        let mut i = 0usize;
        while i < cells_n {
            if let Some(f) = field_at[i] {
                sba(&mut out, &mut at, i);
                out.extend_from_slice(&[0x1d, (f.ffw >> 8) as u8, f.ffw as u8]);
                for w in &f.fcws {
                    out.extend_from_slice(&[(w >> 8) as u8, *w as u8]);
                }
                // The attribute IN THE CELL, not the one the Start of Field
                // carried: the system defines a menu's command line with a
                // plain `0x20` and then writes a `0x24` UNDERLINE over that same
                // cell.  The cell is the screen.  A text byte over the cell has
                // no attribute to offer, so the field's own stands.
                let cell = self.cells[i];
                let attr = if (0x20..=0x3f).contains(&cell) {
                    cell
                } else if cell == BLANK {
                    self.attrs[i]
                } else {
                    f.attr
                };
                out.push(attr);
                out.extend_from_slice(&[(f.len >> 8) as u8, f.len as u8]);
                // The field's data is the cells_n, not the initial data it was
                // defined with: a panel repainted in place is what is on the
                // screen now.  It stops at the next field's attribute cell or
                // at a byte no field data can carry; the walk picks those up.
                let span = (f.len as usize).min(cells_n - i - 1);
                let mut k = 0;
                while k < span && field_at[i + 1 + k].is_none() && data_byte(self.cells[i + 1 + k])
                {
                    out.push(self.cells[i + 1 + k]);
                    k += 1;
                }
                i += 1 + k;
                at = Some(i);
                continue;
            }
            let b = self.cells[i];
            if b == NULL || (blanks_skipped && b == BLANK) {
                // the image's Clear Unit put a null here; a blank looks the same to a client
                i += 1;
                continue;
            }
            if (0x20..=0x3f).contains(&b) {
                sba(&mut out, &mut at, i);
                out.push(b);
                i += 1;
                at = Some(i);
                continue;
            }
            // The run of this byte, stopping at the next field's attribute cell.
            let mut run_end = i;
            while run_end < cells_n && field_at[run_end].is_none() && self.cells[run_end] == b {
                run_end += 1;
            }
            // A Repeat to Address is four bytes and paints any byte; below
            // `0x40` it is the ONLY way to paint the cell (a raw `00` outside a
            // field is not data, it is an order the decoder does not know), and
            // above it, it wins on a run of more than four.
            if b < BLANK || run_end - i > 4 {
                sba(&mut out, &mut at, i);
                let last = run_end - 1;
                out.extend_from_slice(&[
                    0x02,
                    (last / cols) as u8 + 1,
                    (last % cols) as u8 + 1,
                    b,
                ]);
                i = run_end;
                at = Some(i);
                continue;
            }
            // Text: through the next field or the next gap of blanks longer
            // than a Set Buffer Address, and trimmed back to the last cell
            // that is not a blank.
            let mut end = i + 1;
            let mut k = i + 1;
            let mut blanks = 0usize;
            while k < cells_n && field_at[k].is_none() && self.cells[k] >= BLANK {
                if self.cells[k] == BLANK {
                    blanks += 1;
                    if blanks > GAP {
                        break;
                    }
                } else {
                    blanks = 0;
                    end = k + 1;
                }
                k += 1;
            }
            sba(&mut out, &mut at, i);
            out.extend_from_slice(&self.cells[i..end]);
            i = end;
            at = Some(i);
        }
        out.extend_from_slice(&[0x13, self.cursor.0, self.cursor.1]);
        out
    }

    /// The attribute plane, row-major, rows × columns.
    pub fn attributes(&self) -> &[u8] {
        &self.attrs
    }

    /// The presentation space's positions, row-major, one byte each: an attribute byte, a
    /// null, or a character; a Start of Field's position holds a blank.
    pub fn cells(&self) -> &[u8] {
        &self.cells
    }

    // ---------------------------------------------------------------- paint

    fn snapshot(&mut self) {
        self.saved = Some(self.build_save_image());
    }

    /// `04 02` Save Screen.  In WP mode the image carries the host's own text screen, which a
    /// host can make larger than the guest's Save buffer ([`SAVE_IMAGE_MAX`]); such a Save
    /// Screen is refused, with `1005 0110` (a text structured field's length not valid) [I]: no
    /// sense for it is documented.  Nothing is saved and no read is armed.  In DP mode the
    /// image is the encoder's, and one past the buffer stops the run where the IOP sends it.
    fn save_screen(&mut self) -> Result<(), Rejection> {
        let image = self.build_save_image();
        if self.text.is_some() && image.len() > SAVE_IMAGE_MAX {
            return Err(Rejection {
                command: 0x02,
                sense: sense::TEXT_LENGTH,
                reason: format!(
                    "04 02 (Save Screen) in WP mode: the text screen's image is {} bytes and the \
                     guest's Save buffer holds {SAVE_IMAGE_MAX}",
                    image.len()
                ),
            });
        }
        self.saved = Some(image);
        Ok(())
    }

    /// Is the station in its alternate presentation space?
    pub fn in_alternate(&self) -> bool {
        (self.rows, self.cols) != (ROWS, COLS)
    }

    /// The presentation space, (rows, columns).
    pub fn size(&self) -> (usize, usize) {
        (self.rows, self.cols)
    }

    /// `04 40` Clear Unit: *"If the display supports an alternate presentation
    /// space size, the display is reset to 24 x 80 mode"* (SA21-9247-06 2-9).
    fn clear_unit(&mut self) {
        self.clear_to(ROWS, COLS);
    }

    /// `04 20 pp` Clear Unit Alternate: *"performs all the normal Clear Unit
    /// functions and also sets the display mode to 132 x 27"* (2-10) -- the
    /// station's alternate presentation space, out of its catalog row.
    ///
    /// Rejected, changing nothing (2-10's restrictions):
    ///
    /// * sense `10030101` by a station whose row has no alternate space.  This is
    ///   tested FIRST: a station without the mode rejects the command whatever
    ///   its parameter says;
    /// * sense `10030105` for a parameter byte other than `00` or `40`.  A
    ///   datastream that ENDS after the command byte is the same rejection: the
    ///   command is defined with its parameter byte, and a missing byte is not
    ///   one of the two valid values.
    fn clear_unit_alternate(&mut self, parameter: Option<u8>) -> Result<(), Rejection> {
        let reject = |sense: u32, reason: String| Rejection { command: 0x20, sense, reason };
        let Some((rows, cols)) = self.station.alternate else {
            return Err(reject(
                sense::ALTERNATE_UNSUPPORTED,
                format!(
                    "Clear Unit Alternate to the {} station, which has no alternate \
                     presentation space (24 x 80 only)",
                    self.station.name()
                ),
            ));
        };
        match parameter {
            Some(0x00 | 0x40) => {}
            Some(p) => {
                return Err(reject(
                    sense::INVALID_PARAMETER,
                    format!("Clear Unit Alternate with parameter byte {p:02x}: only 00 and 40 are valid"),
                ))
            }
            None => {
                return Err(reject(
                    sense::INVALID_PARAMETER,
                    "Clear Unit Alternate with no parameter byte: the datastream ends after \
                     the command"
                        .to_string(),
                ))
            }
        }
        self.clear_to(rows, cols);
        Ok(())
    }

    /// A command this station refuses in the mode it is in, before the command does
    /// anything: in WP mode (Text Assist on, a text screen defined) every command of
    /// [`text::DP_ONLY_COMMANDS`] is rejected with `1005011B` (SC30-3533-04 Table 13-26).
    fn check_mode(&self, cmd: u8) -> Result<(), Rejection> {
        if self.text.is_some() && text::DP_ONLY_COMMANDS.contains(&cmd) {
            return Err(Rejection {
                command: cmd,
                sense: sense::NOT_VALID_IN_WP_MODE,
                reason: format!(
                    "04 {cmd:02x} ({}) in WP mode: the station's text screen is defined and the \
                     command acts on a format table (SC30-3533-04 Table 15-1)",
                    command_name(cmd)
                ),
            });
        }
        Ok(())
    }

    /// `04 f3` Write Structured Field, its fields checked before any is applied: a rejected
    /// command changes nothing.
    ///
    /// **Without Text Assist** only `d9 32` Read Text Screen is rejected, with sense
    /// `10050121` ([`sense::STRUCTURED_FIELD_UNSUPPORTED`]).  That is the rejection the
    /// system is MEASURED to take: for `d9 32` it ends OfficeVision/400's editor with
    /// "Internal error occurred."  A rejection of `d9 30` Define Audit Window Table, which
    /// the editor's menu sends with a definite response, is not: the program ends in a
    /// function check (CPF24BC, unmonitored by QOERT).  Every other field is taken.
    ///
    /// **With Text Assist** the fields are checked as the IBM twinax workstation IOP checks
    /// them (SC30-3533-04 Table 13-26 sense codes): a text field that is valid only in WP mode
    /// ([`text::sf::wp_only`]) before a `d9 34` puts the station there is `1005011C`; `d9 38`
    /// Pending Data, which only a station sends, is `10050111`; a `d9 34` of a length the
    /// manual does not list, a `d9 32` that is not eight bytes, and a `d9 36` whose line
    /// records do not fit are refused by name.  The mode is followed through the command: a
    /// `d9 34` makes the fields after it valid.  Fields of other classes and types are taken.
    fn check_structured_fields(&self, cmd: u8, fields: &[&[u8]]) -> Result<(), Rejection> {
        let reject = |sense: u32, reason: String| Rejection { command: cmd, sense, reason };
        let is = |f: &[u8], ty: u8| f.len() >= 4 && f[2] == text::CLASS && f[3] == ty;
        if !self.text_assist {
            if fields.iter().any(|f| is(f, text::sf::READ_TEXT)) {
                return Err(reject(
                    sense::STRUCTURED_FIELD_UNSUPPORTED,
                    "Write Structured Field class D9 type 32 (Read Text Screen): the station has no \
                     Text Assist"
                        .to_string(),
                ));
            }
            return Ok(());
        }
        let mut wp = self.text.is_some();
        let mut two_byte = self.text.as_ref().is_some_and(TextScreen::two_byte_lengths);
        for f in fields {
            if f.len() < 4 || f[2] != text::CLASS || !(text::sf::is_text(f[3])) {
                continue;
            }
            let ty = f[3];
            let ll = u16::from_be_bytes([f[0], f[1]]) as usize;
            if ll != f.len() {
                return Err(reject(
                    sense::STRUCTURED_FIELD_UNSUPPORTED,
                    format!("D9 {ty:02x}: its length says {ll} bytes and the command ends after {}", f.len()),
                ));
            }
            if ty == text::sf::PENDING_DATA {
                return Err(reject(
                    sense::TEXT_CLASS_OR_TYPE,
                    "D9 38 (Pending Data) from the host: only a station sends it (SC30-3533-04 Table 15-62)".to_string(),
                ));
            }
            if text::sf::wp_only(ty) && !wp {
                return Err(reject(
                    sense::NOT_VALID_IN_DP_MODE,
                    format!("D9 {ty:02x} in DP mode: no Define Text Screen Format (D9 34) has put the station in WP mode"),
                ));
            }
            match ty {
                text::sf::FORMAT => {
                    if ![7, 9, 0x0b, 0x0c, 0x0d, 0x0e].contains(&ll) {
                        return Err(reject(
                            sense::TEXT_LENGTH,
                            format!("D9 34 (Define Text Screen Format) of {ll} bytes: SC30-3533-04 Table 15-57 lists 7, 9 and 11-14"),
                        ));
                    }
                    wp = true;
                    two_byte = TextScreen::two_byte_in(f);
                }
                text::sf::READ_TEXT if ll != 8 => {
                    return Err(reject(sense::TEXT_LENGTH, format!("D9 32 (Read Text Screen) of {ll} bytes: it is 8")));
                }
                text::sf::WRITE_TEXT => {
                    if ll < 12 {
                        return Err(reject(sense::TEXT_LENGTH, format!("D9 36 (Write Text Screen) of {ll} bytes: its header is 12")));
                    }
                    text::parse_lines(&f[12..], two_byte)
                        .map_err(|r| reject(sense::TEXT_MINOR_LENGTH, format!("D9 36 (Write Text Screen): {}", r.reason)))?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Apply one CHECKED structured field ([`Display5250::check_structured_fields`]).
    fn apply_structured_field(&mut self, f: &[u8]) {
        if f.len() < 4 || f[2] != text::CLASS || !text::sf::is_text(f[3]) {
            return;
        }
        let ty = f[3];
        if text::sf::is_controller_table(ty) {
            self.tables.take(text::Field { ty, bytes: f });
            return;
        }
        if ty == text::sf::FORMAT {
            // Define Text Screen Format: WP mode, and a cleared screen unless F1 bit 5 says
            // not to (SC30-3533-04 15-145).  A redefinition keeps the definitions it does not
            // replace; a clear forgets the text.
            let keep = TextScreen::keeps_screen(f);
            let mut screen = TextScreen::defined(f);
            if let Some(old) = self.text.take() {
                screen.scale_lines = old.scale_lines;
                screen.special = old.special;
                screen.pending_operations = old.pending_operations;
                screen.fake_dp_keys = old.fake_dp_keys;
                if keep {
                    screen.flags = old.flags;
                    screen.home = old.home;
                    screen.lines = old.lines;
                }
            }
            if !keep {
                let (rows, cols) = (self.rows, self.cols);
                self.clear_to(rows, cols);
            }
            self.text = Some(screen);
            return;
        }
        let Some(screen) = self.text.as_mut() else { return };
        match ty {
            text::sf::SCALE_LINE => screen.scale_lines = Some(f.to_vec()),
            text::sf::SPECIAL_CHARACTERS => screen.special = Some(f.to_vec()),
            text::sf::PENDING_OPERATIONS => screen.pending_operations = Some(f.to_vec()),
            text::sf::FAKE_DP_KEYS => screen.fake_dp_keys = Some(f.to_vec()),
            text::sf::WRITE_TEXT => {
                // Write Text Screen (SC30-3533-04 Table 15-59): F1 F2 F3, the home position,
                // the lines.  F3 bit 1 homes the cursor.
                screen.flags = [f[5], f[6], f[7]];
                screen.home = (u16::from_be_bytes([f[8], f[9]]), u16::from_be_bytes([f[10], f[11]]));
                let lines = text::parse_lines(&f[12..], screen.two_byte_lengths()).unwrap_or_default();
                let home = (f[7] & 0x40 != 0).then_some(screen.home);
                for line in lines {
                    // a row off the screen is neither painted nor kept: a host cannot grow
                    // the text screen past the station's rows
                    if !self.paint_line(&line) {
                        continue;
                    }
                    if let Some(s) = self.text.as_mut() {
                        s.keep(line);
                    }
                }
                if let Some((r, c)) = home {
                    self.cursor = (r.min(255) as u8, c.min(255) as u8);
                    self.cursor_placed = true;
                }
            }
            _ => {}
        }
    }

    /// Paint a line record on its row: the row nulled first when F1 bit 0 says so, then the
    /// image from column 1, one position a byte, as far as the row goes.  An image byte
    /// `20`-`3f` is an attribute cell, as in a Write To Display; a text control below `20`
    /// (carrier return, tab, page end, ...) holds its position and renders as a blank.
    /// Paint a line record on its row; `false` (nothing painted) for a row off the screen.
    fn paint_line(&mut self, line: &text::Line) -> bool {
        let row = line.row as usize;
        if row == 0 || row > self.rows {
            return false;
        }
        let start = (row - 1) * self.cols;
        if line.f1() & 0x80 != 0 {
            for k in start..start + self.cols {
                self.cells[k] = 0x00;
                self.attrs[k] = BLANK_ATTR;
            }
        }
        for (k, &b) in line.image().iter().take(self.cols).enumerate() {
            self.cells[start + k] = b;
            self.attrs[start + k] = if (0x20..=0x3f).contains(&b) { b } else { BLANK_ATTR };
        }
        true
    }

    /// The text screen's own datastream, for a Save Screen image or a client's repaint: a
    /// Clear Unit, then ONE Write Structured Field holding `tables` (the controller tables,
    /// for a client; none in a Save Screen image, whose restore goes to a station that has
    /// them) and the text screen's definitions and lines ([`TextScreen::structured_fields`]).
    fn text_image(&self, screen: &TextScreen, tables: bool) -> Vec<u8> {
        let mut out = vec![0x04, 0x40, 0x04, 0xf3];
        if tables {
            out.extend(self.tables.structured_fields());
        }
        out.extend(screen.structured_fields());
        out
    }

    /// Paint the station's OWN Write To Display -- the system request line, a message on
    /// the error line: not the guest's write, so its commands and control bytes are not
    /// recorded.  In WP mode the text screen is set aside while it paints and kept: the
    /// line is the station's, drawn over the text screen, and a Write To Display the HOST
    /// sent in WP mode would be rejected.
    fn paint_own(&mut self, ds: &[u8]) {
        let outer = std::mem::take(&mut self.commands);
        let control = self.wtd_control;
        let text = self.text.take();
        self.decode(ds).expect("a Write To Display and its orders: nothing a station rejects");
        self.text = text;
        self.commands = outer;
        self.wtd_control = control;
    }

    fn clear_to(&mut self, rows: usize, cols: usize) {
        self.rows = rows;
        self.cols = cols;
        // nulls, not blanks: 2-9, 2-10
        self.cells = vec![NULL; rows * cols];
        self.attrs = vec![BLANK_ATTR; rows * cols];
        self.fields.clear();
        self.header.clear();
        self.cursor = (1, 1);
        self.cursor_placed = false;
        self.pos = 0;
    }

    /// Addresses are 1-based.  A row or column of 0 is not a thing a 5250
    /// datastream says; it is clamped to the first row/column here.
    fn set_address(&mut self, row: u8, col: u8) {
        self.pos = (row.saturating_sub(1) as usize) * self.cols + col.saturating_sub(1) as usize;
    }

    /// Paint one cell and advance the buffer address.
    ///
    /// **THE PLANE FOLLOWS THE CELL.**  A real 5250 has ONE buffer in which an
    /// attribute OCCUPIES A POSITION, so a data byte written over an attribute
    /// cell REPLACES the attribute.  This decoder keeps the plane as a separate
    /// array for convenience; were that array sticky it would hold states no
    /// terminal can hold — a cell nulled by a Repeat to Address whose plane
    /// still carried a field attribute — which [`Display5250::build_save_image`]
    /// could not express, and every round trip over such a screen would "lose"
    /// an attribute that was never really there.
    fn put(&mut self, byte: u8, attr: Option<u8>) {
        let at = self.pos % self.cells.len();
        self.cells[at] = byte;
        match attr {
            Some(a) => self.attrs[at] = a,
            None => self.attrs[at] = BLANK_ATTR,
        }
        self.pos += 1;
    }

    /// The 1-based (row, column) of the current buffer address.
    fn rowcol(&self) -> (u8, u8) {
        let at = self.pos % self.cells.len();
        ((at / self.cols) as u8 + 1, (at % self.cols) as u8 + 1)
    }

    fn count_unknown(&mut self, byte: u8) {
        match self.unknown.iter_mut().find(|(b, _)| *b == byte) {
            Some(slot) => slot.1 += 1,
            None => self.unknown.push((byte, 1)),
        }
    }

    // --------------------------------------------------------------- decode

    /// Apply a datastream, command by command.  A command the station rejects
    /// stops it there: the commands before it stand, the rejected one changes
    /// nothing, and nothing after it is applied.
    fn decode(&mut self, b: &[u8]) -> Result<(), Rejection> {
        let r = self.decode_tokens(b);
        // Whatever the datastream defined before it ended (or was rejected) stands, and with
        // it where the cursor goes when no order has said.
        if !self.cursor_placed {
            self.cursor = self.home_default();
        }
        r
    }

    /// Where a station puts the cursor when no Insert Cursor order has given an address:
    /// *"the first position of the first nonbypass input field ... If there is no nonbypass
    /// field, it defaults to row 1, column 1"* (SA21-9247-06 2-40, note 2d; 2-9 for the
    /// Clear Unit that forgets an earlier order's address).  1-based (row, column).
    fn home_default(&self) -> (u8, u8) {
        // The bypass switch of a field format word: bit 2 of its first byte (2-48).
        const BYPASS: u16 = 0x2000;
        match self.fields.iter().find(|f| f.ffw & BYPASS == 0) {
            // an attribute in the last column has its first data cell on the next row
            Some(f) if usize::from(f.col) > self.cols => (if usize::from(f.row) >= self.rows { 1 } else { f.row + 1 }, 1),
            Some(f) => (f.row, f.col),
            None => (1, 1),
        }
    }

    fn decode_tokens(&mut self, b: &[u8]) -> Result<(), Rejection> {
        for (_, token) in datastream::tokens(b) {
            match token {
                Token::Command { code, control, fields } => self.command(code, control, &fields)?,
                // Outside a Write To Display there is nothing to paint; these
                // bytes are skipped, and not counted.
                Token::Outside(bytes) => {
                    // but a Write Error Code's text goes on the error line (2-12)
                    if self.commands.last().is_some_and(|c| c.code == 0x21) {
                        self.write_error_text(bytes);
                    }
                }
                // The header paints nothing; reading its bytes as orders would
                // swallow the panel (module note).  Its data-included switches go
                // into the format table, and the image writes the header back.
                Token::Header(header) => self.header = header.to_vec(),
                Token::SetAddress { row, col } => self.set_address(row, col),
                Token::InsertCursor { row, col } => {
                    self.cursor = (row, col);
                    self.cursor_placed = true;
                }
                Token::Repeat { row, col, byte } => self.fill_through(row, col, byte),
                // The attribute types after the address are control bytes, not cells.
                Token::Erase { row, col, .. } => self.fill_through(row, col, BLANK),
                Token::Field { ffw, fcws, attr, len, data } => {
                    // The attribute takes a cell of its own; the initial data is
                    // ordinary text after it.
                    let (row, col) = self.rowcol();
                    self.put(BLANK, Some(attr));
                    // A NULL IS FIELD DATA.  An empty or part-filled input
                    // field's initial data is `len` bytes of which the tail is
                    // `0x00` — a command prompt's first field is
                    // `1d 40 00 26 00 0a` then ten nulls.  A decoder that stops
                    // at the first null and skips it without advancing the
                    // buffer address lands the field's ENDING attribute on its
                    // FIRST DATA CELL, and every attribute in the row is `len`
                    // cells early — invisible on screen (a null cell and an
                    // attribute cell both render as a space) until a save image
                    // built from those cells reaches a real 5250 client, which
                    // splits the field.
                    for byte in data {
                        self.put(*byte, None);
                    }
                    // The station supplies the ending attribute, hex 20, at the position after
                    // the field's last (2-138 step 5); not when the order redefines a field
                    // already defined at this address (note 1d).  The display address does
                    // not move for it.
                    let start = (usize::from(row) - 1) * self.cols + usize::from(col);
                    let redefines = self.fields.iter().any(|f| (f.row, f.col) == (row, col.saturating_add(1)));
                    let end = start + usize::from(len);
                    if !redefines && end < self.cells.len() {
                        self.cells[end] = BLANK_ATTR;
                        self.attrs[end] = BLANK_ATTR;
                    }
                    self.fields.push(Field { row, col: col.saturating_add(1), ffw, fcws, attr, len, data: data.to_vec() });
                }
                // A NULL IS DATA in a Write To Display too, not only inside a
                // field: a real 5250 gives a null a position (it renders as a
                // blank).  An OS/400 status panel written as one linear text
                // run with null cells inside it paints every later cell early
                // if the nulls are skipped.  The trailing null padding of a
                // DST write lands on cells past its last text the same way.
                Token::Transparent(bytes) | Token::Text(bytes) => {
                    for byte in bytes {
                        self.put(*byte, None);
                    }
                }
                // A display attribute: one cell, painted as a space.
                Token::Attribute(attr) => self.put(attr, Some(attr)),
                Token::Skipped(_) => {}
                // A byte below hex 40 that is no order and belongs to none: it is data, written
                // at the display address, which moves on by one (2-39, note 2 of the Write To
                // Display's format).  It is painted as a blank, and COUNTED: the host should
                // send none but hex 00 and hex 1C there.
                Token::Unknown(byte) => {
                    self.count_unknown(byte);
                    self.put(byte, None);
                }
                // An order the end of the datastream cut short.  COUNTED.
                Token::Truncated(byte) => self.count_unknown(byte),
            }
        }
        Ok(())
    }

    /// A Write Error Code's data (2-12): an Insert Cursor order moves the cursor and nothing
    /// else; every other byte is written on the error line from its first column, an attribute
    /// byte as an attribute, at most a line of them.
    fn write_error_text(&mut self, bytes: &[u8]) {
        let line = (usize::from(self.error_line()) - 1) * self.cols;
        let (mut i, mut col) = (0, 0);
        while i < bytes.len() {
            if bytes[i] == 0x13 && i + 2 < bytes.len() {
                self.cursor = (bytes[i + 1], bytes[i + 2]);
                i += 3;
                continue;
            }
            if col < self.cols {
                let b = bytes[i];
                let is_attr = (0x20..=0x3f).contains(&b);
                self.cells[line + col] = b;
                self.attrs[line + col] = if is_attr { b } else { BLANK_ATTR };
                col += 1;
            }
            i += 1;
        }
    }

    /// `byte` in every cell from the buffer address through (`row`, `col`), inclusive.
    fn fill_through(&mut self, row: u8, col: u8, byte: u8) {
        let end = (row.saturating_sub(1) as usize) * self.cols + col.saturating_sub(1) as usize;
        while self.pos <= end {
            self.put(byte, None);
        }
    }

    /// Take one command: `control` the bytes it carried after its code, `fields` a Write
    /// Structured Field's fields.
    fn command(&mut self, cmd: u8, control: &[u8], fields: &[&[u8]]) -> Result<(), Rejection> {
        let wsf = datastream::is_structured_field(cmd);
        if command_name(cmd).is_empty() {
            self.count_unknown(cmd);
        }
        // Before anything is recorded: a rejected command changes nothing.
        self.check_mode(cmd)?;
        if wsf {
            self.check_structured_fields(cmd, fields)?;
        }
        if cmd == 0x20 {
            // Clear Unit Alternate carries ONE parameter byte (2-10).
            self.clear_unit_alternate(control.first().copied())?;
        }
        if cmd == 0x11 && control.len() == 2 {
            self.wtd_control = [control[0], control[1]];
        }
        self.commands.push(Command { code: cmd, control: control.to_vec() });
        if matches!(cmd, 0x40 | 0x20 | 0x50) {
            // Clear Unit, Clear Unit Alternate and Clear Format Table end WP
            // mode: the IBM twinax workstation IOP's Clear Unit and Clear Format
            // Table both clear its WP-mode flag.
            self.text = None;
        }
        if wsf && self.text_assist {
            for f in fields {
                self.apply_structured_field(f);
            }
        }
        match cmd {
            0x40 => self.clear_unit(),
            0x02 => self.save_screen()?,
            0x12 => {
                self.restore()?;
            }
            _ => {}
        }
        // After a Restore's replay, so only this datastream's own last command counts.
        // `check_structured_fields` took the D9 32 (8 bytes, Text Assist on); its flags
        // and its place among the WSF's fields do not matter.
        self.reads_text = cmd == 0xf3 && self.text_assist && fields.iter().any(|f| f.get(2..4) == Some(&[0xd9, 0x32][..]));
        Ok(())
    }
}

impl Display for Display5250 {
    /// The station's type and model (it must be this one's), its screen and fields, the read
    /// armed, the keyboard's queue, the saved screens.
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        w.str(self.station.devtype);
        w.str(self.station.model);
        w.put(&self.rows);
        w.put(&self.cols);
        w.bytes(&self.cells);
        w.bytes(&self.attrs);
        w.put(&self.pos);
        w.put(&self.cursor);
        w.put(&self.fields);
        w.put(&self.commands);
        w.put(&self.unknown);
        w.put(&self.pending);
        w.put(&self.queue);
        w.put(&self.saved);
        w.put(&self.wtd_control);
        w.bool(self.replaying);
        w.put(&self.sysreq);
        w.bool(self.system_available);
        // Text Assist itself is the chassis file's (`set_text_assist`, before a restore), not
        // the state's; the text screen and tables follow from bus state version 4.
        if w.layout().map_or(true, |v| v >= TEXT_ASSIST_STATE_VERSION) {
            w.put(&self.text);
            w.put(&self.tables);
        }
        Ok(())
    }

    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let (devtype, model) = (r.str()?, r.str()?);
        if devtype != self.station.devtype || model != self.station.model {
            return Err(r.error(&format!(
                "the station is a {devtype}-{model} in the state, a {}-{} here",
                self.station.devtype, self.station.model
            )));
        }
        self.rows = r.get()?;
        self.cols = r.get()?;
        self.cells = r.bytes()?.to_vec();
        self.attrs = r.bytes()?.to_vec();
        self.pos = r.get()?;
        self.cursor = r.get()?;
        // the state keeps the cursor, not how it came to be there: it stands until a clear
        self.cursor_placed = true;
        self.fields = r.get()?;
        self.commands = r.get()?;
        self.unknown = r.get()?;
        self.pending = r.get()?;
        self.queue = r.get()?;
        self.saved = r.get()?;
        self.wtd_control = r.get()?;
        self.replaying = r.bool()?;
        self.sysreq = r.get()?;
        self.system_available = r.bool()?;
        if r.layout().map_or(true, |v| v >= TEXT_ASSIST_STATE_VERSION) {
            self.text = r.get()?;
            self.tables = r.get()?;
        } else {
            // a state from before Text Assist: no display was in WP mode
            self.text = None;
            self.tables = Default::default();
        }
        // a station whose chassis file has no Text Assist is in no WP mode, whatever was saved
        if !self.text_assist {
            self.text = None;
        }
        Ok(())
    }

    fn describe(&self) -> String {
        let armed = match self.pending {
            Some(k) => format!("{k:?}"),
            None => "none".to_string(),
        };
        format!(
            "5250 display {}{} {}×{}, {}, read armed: {}, queued records: {}, unknown orders: {}",
            self.station.name(),
            match (self.text_assist, self.text.is_some()) {
                (true, true) => " (Text Assist, WP mode)",
                (true, false) => " (Text Assist)",
                _ => "",
            },
            self.rows,
            self.cols,
            if self.system_available { "system available" } else { "system not available" },
            armed,
            self.queue.len(),
            self.unknown_orders()
        )
    }

    fn write(&mut self, datastream: &[u8]) -> Result<(), Rejection> {
        // A host write in the system request state: SA21-9247-06 REJECTS a Write To
        // Display there (2-13, "contention state error") and a Clear Unit clears the
        // state (2-9).  This model ends the state for EVERY write and then applies it --
        // the rejection's sense code is not modelled.  The controller narrates which.
        self.end_system_request();
        self.commands.clear();
        self.reads_text = false;
        self.decode(datastream)?;
        // The write that arms the read is the one whose datastream ends in a
        // read command.  `read_kind_of` is the suffix rule; see the module note
        // on last-write-wins.  A Read Text Screen is a structured field and may
        // sit anywhere in its Write Structured Field, so the decode says whether
        // the last command carried one.  A rejected write arms nothing: its read
        // command was never reached.
        self.pending = if self.reads_text { Some(ReadKind::StructuredField) } else { read_kind_of(datastream) };
        Ok(())
    }

    fn pending_read(&self) -> Option<ReadKind> {
        self.pending
    }

    fn set_text_assist(&mut self, on: bool) {
        self.text_assist = on;
        if !on {
            self.text = None;
        }
    }

    fn text_assist(&self) -> bool {
        self.text_assist
    }

    fn take_input(&mut self) -> Option<Inbound> {
        // With no read armed the guest drops the record, so the controller
        // must not be handed one.
        let kind = self.pending?;
        if kind == ReadKind::Query {
            // The DEVICE answers the Query, out of its own declaration; an
            // operator record queued meanwhile stays queued.
            self.pending = None;
            let ru = self.query_reply();
            return Some(Inbound {
                row: ru[0],
                col: ru[1],
                aid: ru[2],
                fields: ru[3..].to_vec(),
            });
        }
        if kind == ReadKind::Immediate {
            // An immediate command: the DISPLAY answers it at once, out of its own format
            // table, with aid 00 (SA21-9247-06 2-5).  Waiting for an operator key instead
            // hangs the system that issued it: V2R1's Help reads the screen this way.
            self.pending = None;
            return Some(self.read_immediate_reply());
        }
        let record = self.queue.pop_front()?;
        // The read stays armed while there is nothing to answer it with.
        self.pending = None;
        // Read Input Fields is answered out of the format table, where the read kind, the
        // fields and their contents are all known; every other read passes the client's
        // record through.
        if kind == ReadKind::StructuredField {
            self.take_text_response(&record);
        }
        Some(if kind == ReadKind::InputFields { self.input_fields_reply(record) } else { record })
    }

    fn push_input(&mut self, record: Inbound) {
        self.queue.push_back(record);
    }

    /// The keyboard buffer, emptied.  The station keeps nothing the controller
    /// has told it to forget (see the trait's note).
    fn discard_input(&mut self) -> Vec<Inbound> {
        self.queue.drain(..).collect()
    }

    fn queued_input(&self) -> usize {
        self.queue.len()
    }

    /// The `04 02` Save Screen reply: the datastream that rebuilds this screen
    /// ([`Display5250::build_save_image`]).  What goes on the wire and what a
    /// later `04 12` replays are THE SAME BYTES — the station keeps no private
    /// copy of the grid, so it can restore exactly what the guest can.
    fn save_image(&mut self) -> Vec<u8> {
        self.snapshot();
        self.saved.clone().unwrap_or_default()
    }

    /// The 1,920-byte regeneration buffer of a `04 62` Read Screen: the painted
    /// cells, row-major.
    ///
    /// A cell holding a field attribute (`0x20..=0x3f`, put there by a
    /// standalone attribute byte; a Start of Field already leaves `BLANK` in
    /// the cell and the attribute in the plane) reads back as an EBCDIC blank.
    /// A client's own answer to this command carries 1,920 bytes and zero bytes
    /// below `0x40`, at positions where the panel's datastream certainly placed
    /// attributes.
    fn screen_image(&self) -> Vec<u8> {
        self.cells.iter().map(|&b| if b < BLANK { BLANK } else { b }).collect()
    }

    /// The repaint datastream: [`Display5250::build_save_image`] without its
    /// `04 12` lead and with its runs of nulls skipped, not repeated (see
    /// `build_image`), so a client that attaches mid-run can be handed the
    /// screen as an ordinary write — **and ending in the read the screen is
    /// waiting on**, when one is armed.
    ///
    /// The read suffix is not decoration: the last frame of a panel awaiting the
    /// operator ENDS IN ITS READ COMMAND, and that suffix is what unlocks a 5250
    /// client's keyboard.  A bare Clear Unit and Write To Display paints the
    /// panel and leaves the joining client's keyboard locked while the guest
    /// waits on the read.
    ///
    /// Only an OPERATOR read is appended — `04 52 00 00` Read MDT Fields,
    /// `04 42 00 00` Read Input Fields, `04 72` Read Immediate, the three the
    /// controller arms the station for.  A Save Screen, a Read Screen or a WSF
    /// Query is answered by the controller out of the display and is no business
    /// of the client's; replaying one would ask the client for a reply nobody
    /// wants.
    fn screen_datastream(&self) -> Vec<u8> {
        if let (Some(screen), None) = (&self.text, &self.sysreq) {
            // WP mode: the controller tables, the text screen, and the Read Text Screen when
            // one is armed -- a client that attaches mid-edit is in the edit with the host.
            let mut out = self.text_image(screen, true);
            if self.pending == Some(ReadKind::StructuredField) {
                out.extend_from_slice(&[0x04, 0xf3, 0x00, 0x08, 0xd9, 0x32, 0x00, 0x80, 0x00, 0x00]);
            }
            return out;
        }
        let image = self.build_image(true);
        let mut out = image[SAVE_IMAGE_LEAD.len().min(image.len())..].to_vec();
        if self.sysreq.is_some() {
            // The system request line is the STATION'S OWN request for input, not the
            // host's: whatever the host has armed, the client is asked for the modified
            // fields, which is how the line's text comes back.
            out.extend_from_slice(&[0x04, 0x52, 0x00, 0x00]);
            return out;
        }
        match self.pending {
            Some(ReadKind::MdtFields) => out.extend_from_slice(&[0x04, 0x52, 0x00, 0x00]),
            Some(ReadKind::InputFields) => out.extend_from_slice(&[0x04, 0x42, 0x00, 0x00]),
            Some(ReadKind::Immediate) => out.extend_from_slice(&[0x04, 0x72]),
            _ => {}
        }
        out
    }

    /// The 61-byte Query Reply record, AID `0x88`.
    ///
    /// The layout is **DECLARED** from lib5250's `tn5250_session_query_reply`
    /// (SA21-9247-06 §15.26.1).  Byte for byte:
    ///
    /// | offset | bytes | meaning |
    /// |---|---|---|
    /// | 0–2 | `00 00 88` | cursor row, cursor column, AID = inbound WSF |
    /// | 3–4 | `00 3a` | structured-field length, 58 |
    /// | 5–7 | `d9 70 80` | class `D9`, type `70`, flag: this is a reply |
    /// | 8–9 | `06 00` | controller hardware class |
    /// | 10–12 | `01 01 00` | controller code level 1.1.0 |
    /// | 29 | `01` | device class: display |
    /// | 30–33 | EBCDIC | **device type**, blank-padded to 4 (`3477`) |
    /// | 34–36 | EBCDIC | **model**, blank-padded to 3 (`FC `) |
    /// | 37 | `02` | keyboard id |
    /// | 40–43 | `00 61 50 00` | display serial number |
    /// | 44–45 | `01 00` | maximum input fields, 256 |
    /// | 49 | `23` | device capabilities byte 0 |
    /// | 50 | `31` or `11` | device capabilities byte 1: the screen sizes and colour |
    ///
    /// Every other byte is zero.
    ///
    /// The device type and model are the STATION's, from its catalog row, and so is
    /// byte 50's bit 2 (`0x20`): SC30-3533-04 Table 89, device capabilities byte 1,
    /// *"Bit 2: Indicates 27 x 132 screen size is supported"*, bit 3 24 x 80 (always
    /// set), bits 6-7 the colour.  It is set only for a station with an alternate
    /// presentation space.  MEASURED: with it set for the 24 x 80 3179-2, the system
    /// (OfficeVision/400's editor) sent Clear Unit Alternate, the station rejected it
    /// (10030101) and the editor ended; the 2661 twinax controller's own code answers
    /// `7f 10 90 08 01 30` from byte 49 for its 24 x 80 3196, bit 2 clear.
    /// Every other byte is a driver constant, the same for every station.
    fn query_reply(&self) -> Vec<u8> {
        let mut rec = vec![0u8; 61];
        rec[0..3].copy_from_slice(&[0x00, 0x00, crate::display::aid::QUERY_REPLY]);
        rec[3..5].copy_from_slice(&[0x00, 0x3a]);
        rec[5..8].copy_from_slice(&[0xd9, 0x70, 0x80]);
        rec[8..10].copy_from_slice(&[0x06, 0x00]);
        rec[10..13].copy_from_slice(&[0x01, 0x01, 0x00]);
        rec[29] = 0x01;
        for (k, slot) in rec[30..34].iter_mut().enumerate() {
            *slot = cp037_byte(self.station.devtype.chars().nth(k).unwrap_or(' '));
        }
        for (k, slot) in rec[34..37].iter_mut().enumerate() {
            *slot = cp037_byte(self.station.model.chars().nth(k).unwrap_or(' '));
        }
        rec[37] = 0x02;
        rec[40..44].copy_from_slice(&[0x00, 0x61, 0x50, 0x00]);
        rec[44..46].copy_from_slice(&[0x01, 0x00]);
        rec[49] = 0x23;
        rec[50] = if self.station.alternate.is_some() { 0x31 } else { 0x11 };
        rec
    }

    fn screen(&self) -> Vec<String> {
        (0..self.rows)
            .map(|r| (0..self.cols).map(|c| cp037_char(self.cells[r * self.cols + c])).collect())
            .collect()
    }

    /// Everything the operator's narration reads, from the display that drew it.
    fn render(&self) -> crate::display::Rendered {
        crate::display::Rendered {
            rows: self.screen(),
            attrs: self.attrs.clone(),
            commands: self
                .commands
                .iter()
                .map(|c| (c.name().to_string(), c.control.clone()))
                .collect(),
            fields: self
                .fields
                .iter()
                .map(|f| crate::display::RenderedField {
                    row: f.row,
                    col: f.col,
                    text: f.text(),
                    data: f.data.clone(),
                    hidden: crate::display::is_nondisplay(f.attr),
                })
                .collect(),
            cursor: self.drawn_cursor(),
            system_available: self.system_available,
        }
    }

    /// A session that ends leaves the station blank: IBM's controller code clears the
    /// station when the host's LU-LU session goes (MEASURED with the 2661 twinax controller's own code
    /// under OS/400 V1R1: at the UNBIND before "Installing data base files" the station's
    /// screen went blank, and the status line the host wrote next stood alone on it).
    fn set_system_available(&mut self, available: bool) {
        if self.system_available && !available {
            self.clear_unit();
            self.text = None;
        }
        self.system_available = available;
    }

    fn system_available(&self) -> bool {
        self.system_available
    }

    /// SA21-9247-06 2-127: *"Data on the error line is saved.  The error line is
    /// cleared.  A column separator and an underscore field attribute are supplied
    /// for column 1 of the error line.  The cursor is located under column 2."*
    ///
    /// Painted by DECODING the orders that say exactly that -- SBA to column 1 of
    /// the error line, a Start of Field with that attribute over the 79 cells to the
    /// end of the row (nulls: nothing keyed yet), Insert Cursor at column 2 -- so the
    /// line is a field like any other and the repaint a client is sent
    /// ([`Display::screen_datastream`]) carries it with no second encoder.
    fn begin_system_request(&mut self) -> bool {
        if self.sysreq.is_some() {
            return false;
        }
        self.placed_before_sysreq = self.cursor_placed;
        self.sysreq = Some(ScreenState {
            cells: self.cells.clone(),
            attrs: self.attrs.clone(),
            fields: self.fields.clone(),
            cursor: self.cursor,
            pos: self.pos,
        });
        // The line replaces whatever field the error row held.
        let line = self.error_line();
        self.fields.retain(|f| f.row != line);
        let len = (self.cols - 1) as u16;
        let mut ds = vec![ESC, 0x11, 0x00, 0x00, 0x11, line, 1, 0x1d, 0x40, 0x00, SYSREQ_ATTR];
        ds.extend_from_slice(&len.to_be_bytes());
        ds.extend(std::iter::repeat(0x00u8).take(self.cols - 1));
        ds.extend_from_slice(&[0x13, line, 2]);
        self.paint_own(&ds);
        true
    }

    fn end_system_request(&mut self) {
        if let Some(s) = self.sysreq.take() {
            self.cells = s.cells;
            self.attrs = s.attrs;
            self.fields = s.fields;
            self.cursor = s.cursor;
            self.cursor_placed = self.placed_before_sysreq;
            self.pos = s.pos;
        }
    }

    fn in_system_request(&self) -> bool {
        self.sysreq.is_some()
    }

    /// The last row: 24, or 27 in the alternate presentation space.  DECLARED --
    /// 2-9 says Clear Unit sets *"the default error line ... to line 24"*; the
    /// manual names no line for 27 × 132, and the last row is what the 24-row
    /// rule generalises to.
    fn error_line(&self) -> u8 {
        self.rows as u8
    }

    /// The host's SS-LU message, painted on the error line from column 1.  Bytes
    /// below `0x40` would be ORDERS to the decoder, so they are painted as blanks.
    fn post_error_line(&mut self, text: &[u8]) {
        let mut ds = vec![ESC, 0x11, 0x00, 0x00, 0x11, self.error_line(), 1];
        ds.extend(text.iter().take(self.cols).map(|&b| if b < BLANK { BLANK } else { b }));
        self.paint_own(&ds);
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Command { code, control });
solstice_formats::state_struct!(Field { row, col, ffw, fcws, attr, len, data });
solstice_formats::state_struct!(ScreenState { cells, attrs, fields, cursor, pos });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::datastream::WITH_CONTROL;
    use crate::display::ERROR_LINE;
    use crate::stations::STATIONS;

    /// The default station's alternate presentation space: the 3477 FC is a
    /// 27 × 132 station.
    const WIDE_ROWS: usize = 27;
    const WIDE_COLS: usize = 132;

    /// The composed banner panel, TH + RH + the datastream: the sparse screen --
    /// block letters, one populated input field, two Repeat to Address fills, a
    /// write padded with nulls.
    const GOLDEN_HEX: &str = include_str!("../testdata/frames/banner-frame.hex");

    /// The composed form panel: the dense screen.  It opens its Write To
    /// Display with a Start of Header order and ends in the `04 52 00 00` a
    /// mis-decoded header would swallow; thirteen input fields.
    const PROMPT_HEX: &str = include_str!("../testdata/frames/form-frame.hex");

    /// Two rows of the banner's block letters.
    const BANNER: [&str; 2] = [
        " SSSS    OOO   L       SSSS  TTTTT  III   CCCC  EEEEE ",
        "SSSS     OOO   LLLLL  SSSS     T    III   CCCC  EEEEE ",
    ];

    fn from_hex(text: &str) -> Vec<u8> {
        let hex: String = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect::<Vec<_>>()
            .join("")
            .split_whitespace()
            .collect();
        (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    }

    fn golden_frame() -> Vec<u8> {
        from_hex(GOLDEN_HEX)
    }

    /// The datastream, with the 2-byte TH and 3-byte RH stripped: what the
    /// controller hands a `Display`.
    fn datastream_of(frame: &[u8]) -> Vec<u8> {
        assert_eq!(&frame[..5], &[0x3c, 0xc0, 0x03, 0x90, 0x20], "TH+RH of a golden frame");
        frame[5..].to_vec()
    }

    fn golden_datastream() -> Vec<u8> {
        datastream_of(&golden_frame())
    }

    fn painted() -> Display5250 {
        let mut d = Display5250::default();
        d.write(&golden_datastream()).unwrap();
        d
    }

    /// The composed form painted onto a fresh station.
    fn prompted() -> Display5250 {
        let mut d = Display5250::default();
        d.write(&datastream_of(&from_hex(PROMPT_HEX))).unwrap();
        d
    }

    #[test]
    fn the_golden_frame_renders_its_three_parts() {
        let d = painted();
        let rows = d.screen();
        assert_eq!(rows.len(), ROWS);
        assert!(rows.iter().all(|r| r.chars().count() == COLS));
        for want in BANNER {
            assert!(
                rows.iter().any(|r| r.contains(want)),
                "the block-letter banner is missing {want:?}\n{}",
                rows.join("\n")
            );
        }
        let (prompt_row, _) = d.find("STATION CODE ===>").expect("the STATION CODE ===> prompt");
        let line = &rows[prompt_row - 1];
        assert!(line.contains("0042"), "the station code field is not populated 0042: {line:?}");
        assert!(rows.iter().any(|r| r.contains("Medium unit ready")), "the status line");
    }

    #[test]
    fn the_golden_frame_puts_each_part_on_the_row_the_write_painted_it() {
        let d = painted();
        assert_eq!(d.find("SYN00001"), Some((1, 2)), "col 1 is the 0x27 nondisplay attribute");
        assert_eq!(d.find("STATION CODE ===>").map(|(r, _)| r), Some(22));
        assert_eq!(d.find("Medium unit ready").map(|(r, _)| r), Some(24));
        let f: Vec<&Field> = d.fields().iter().filter(|f| f.text() == "0042").collect();
        assert_eq!(f.len(), 1, "one input field holding 0042: {:?}", d.fields());
        assert_eq!((f[0].row, f[0].len, f[0].ffw), (22, 4, 0x4000));
    }

    #[test]
    fn the_golden_frame_is_a_clear_a_write_to_display_and_a_read_mdt() {
        let d = painted();
        let names: Vec<&str> = d.commands().iter().map(|c| c.name()).collect();
        assert_eq!(&names[..2], &["Clear Unit", "Write To Display"]);
        assert!(names.contains(&"Read MDT Fields"), "{names:?}");
        assert_eq!(d.commands()[1].control, vec![0x00, 0x18]);
        assert_eq!(d.pending_read(), Some(ReadKind::MdtFields));
    }

    #[test]
    fn the_golden_frames_null_padding_is_painted_not_silently_skipped() {
        // The write ends in 49 null pad bytes inside the WTD.  A null is DATA
        // (a cell), so nothing is left undecoded and the pad lands on the
        // cells past the last text.
        let d = painted();
        assert_eq!(d.unknown_order_codes(), &[] as &[(u8, usize)]);
        assert_eq!(d.unknown_orders(), 0);
    }

    /// The second golden frame, against a reference render of the same bytes.
    ///
    /// The four rows and the whole attribute plane below are an independent
    /// reader's output for `testdata/frames/form-frame.hex`.
    ///
    /// A decoder with no `01` Start of Header arm reads the header's bytes as
    /// orders and text.
    #[test]
    fn the_prompt_frame_renders_the_reference_rows_and_attributes() {
        let d = prompted();
        let rows = d.screen();
        let want: [(usize, &str); 4] = [
            (1, " WDG0001          Enter Widget Details (ENTWDG)                                 "),
            (3, " Fill in the values, then press Enter.                                          "),
            (21, "                                                                       End      "),
            (22, " F3=Leave   F4=List   F5=Redraw   F10=More settings   F12=Back                  "),
        ];
        for (r, text) in want {
            assert_eq!(rows[r - 1], text, "row {r}");
        }
        // The attribute plane: every cell the reference gives a non-default
        // attribute, by linear position, and nothing else.
        let want_attrs: [(usize, u8); 19] = [
            (0, 0x27), (17, 0x22), (80, 0x27), (160, 0x3a), (355, 0x26), (435, 0x24), (515, 0x24),
            (595, 0x24), (675, 0x24), (755, 0x24), (835, 0x24), (915, 0x24), (995, 0x24),
            (1075, 0x24), (1155, 0x24), (1235, 0x24), (1315, 0x24), (1680, 0x22), (1742, 0x3a),
        ];
        let got: Vec<(usize, u8)> = d
            .attributes()
            .iter()
            .enumerate()
            .filter(|&(_, &a)| a != BLANK_ATTR)
            .map(|(i, &a)| (i, a))
            .collect();
        assert_eq!(got, want_attrs.to_vec(), "the attribute plane");
        assert_eq!(d.cursor(), (5, 37), "the reader: cursor (5, 37)");
        assert_eq!(d.fields().len(), 13, "the reader: 13 fields");
        assert_eq!(d.fields()[1].text(), "*DEFAULT");
        assert_eq!(d.fields()[9].text(), "FRONT");
        // Nulls, and only nulls: this panel's writes pad the same way the
        // banner does.  Nothing else is left undecoded.
        assert_eq!(d.unknown_order_codes(), &[] as &[(u8, usize)], "nulls are cells; nothing is left over");
    }

    /// The order the panel above opens with, on its own: a length byte and that
    /// many header bytes, painting nothing.  The header is
    /// `01 07 00 00 00 19 00 00 10` — note its last byte, `0x10`, which read as
    /// a Transparent Data order would take the next two bytes as a length of
    /// `0x1115` and swallow the panel.
    #[test]
    fn a_start_of_header_order_is_skipped_by_its_length_and_paints_nothing() {
        let mut d = Display5250::default();
        d.write(&[
            0x04, 0x11, 0x00, 0x20, // WTD
            0x01, 0x07, 0x00, 0x00, 0x00, 0x19, 0x00, 0x00, 0x10, // SOH, 7 header bytes
            0x11, 0x01, 0x01, 0xc1, 0xc2, 0xc3, // SBA 1,1 "ABC"
        ]).unwrap();
        assert_eq!(&d.screen()[0][..3], "ABC", "the text after the header paints at row 1");
        assert_eq!(d.unknown_orders(), 0, "the header is consumed, not stumbled over");
        // A zero-length header consumes only its own two bytes.
        let mut d = Display5250::default();
        d.write(&[0x04, 0x11, 0x00, 0x20, 0x01, 0x00, 0x11, 0x01, 0x01, 0xc1]).unwrap();
        assert_eq!(&d.screen()[0][..1], "A");
        assert_eq!(d.unknown_orders(), 0);
        // A header running off the end of the datastream ends the decode.
        let mut d = Display5250::default();
        d.write(&[0x04, 0x11, 0x00, 0x20, 0x11, 0x01, 0x01, 0xc1, 0x01, 0x40]).unwrap();
        assert_eq!(&d.screen()[0][..1], "A", "what came before it still stands");
        assert_eq!(d.unknown_orders(), 0);
    }

    #[test]
    fn a_write_with_no_read_suffix_arms_nothing_and_no_record_is_delivered() {
        let mut d = Display5250::default();
        d.push_input(Inbound { row: 3, col: 4, aid: aid::ENTER, fields: vec![] });
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0xc1, 0xc2]).unwrap();
        assert_eq!(d.pending_read(), None);
        assert!(!d.read_armed());
        assert_eq!(d.take_input(), None, "the guest drops a record delivered with no read armed");
        assert_eq!(d.screen()[0][..2].to_string(), "AB", "the screen was still painted");
    }

    #[test]
    fn every_read_suffix_arms_and_taking_the_record_disarms() {
        let panel: &[u8] = &[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0xc1];
        let cases: &[(&[u8], ReadKind)] = &[
            (&[0x04, 0x52, 0x00, 0x00], ReadKind::MdtFields),
            (&[0x04, 0x42, 0x00, 0x00], ReadKind::InputFields),
            // the control bytes are executed after the read (SA21-9247-06 2-6, 2-7):
            // the hardware service tools' menus read with `04 52 20 00`
            (&[0x04, 0x52, 0x20, 0x00], ReadKind::MdtFields),
            (&[0x04, 0x42, 0x20, 0x00], ReadKind::InputFields),
            (&[0x04, 0x72], ReadKind::Immediate),
            (&[0x04, 0x02], ReadKind::SaveScreen),
            (&[0x04, 0x62], ReadKind::ReadScreen),
        ];
        for (suffix, kind) in cases {
            let mut d = Display5250::default();
            let mut stream = panel.to_vec();
            stream.extend_from_slice(suffix);
            d.write(&stream).unwrap();
            assert_eq!(d.pending_read(), Some(*kind), "suffix {suffix:02x?} arms {kind:?}");
            let record =
                Inbound { row: 9, col: 2, aid: aid::ENTER, fields: vec![0x11, 0x09, 0x02] };
            d.push_input(record.clone());
            // Read Input Fields is answered out of the format table (this panel has no input
            // field, so there is no field data); every other read passes the record through.
            let expected = match kind {
                ReadKind::InputFields => Inbound { fields: vec![], ..record.clone() },
                // Read Immediate is answered by the display itself with aid 00 (2-5): the
                // operator's queued record is not taken.
                ReadKind::Immediate => Inbound { row: d.cursor().0, col: d.cursor().1, aid: aid::NONE, fields: vec![] },
                _ => record.clone(),
            };
            assert_eq!(d.take_input(), Some(expected), "the armed read is answered");
            assert_eq!(d.pending_read(), None, "taking the record disarms {kind:?}");
            assert_eq!(d.take_input(), None, "and the read is not answered twice");
            let left = if *kind == ReadKind::Immediate { 1 } else { 0 };
            assert_eq!(d.queued_input(), left, "{kind:?}: the operator's record queued or taken");
        }
    }

    /// Read Immediate (SA21-9247-06 2-5) is an immediate command: the display answers it when
    /// it receives it -- no operator key -- with the cursor address, aid hex 00 and, the master
    /// MDT bit being set, the contents of ALL input fields (no orders, nulls as blanks); with
    /// the master MDT off, the cursor and aid alone.  A queued operator record is left queued.
    #[test]
    fn read_immediate_is_answered_by_the_display_at_once_with_aid_00() {
        // the master MDT off: cursor and aid only
        let mut d = Display5250::default();
        let mut ds = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18];
        ds.extend(sf(2, 1, 0x4000, 0x20, 3, &[]));
        ds.extend_from_slice(&[0x13, 0x02, 0x02]); // Insert Cursor at (2, 2)
        d.write(&ds).unwrap();
        d.write(&[0x04, 0x72]).unwrap();
        assert_eq!(d.pending_read(), Some(ReadKind::Immediate));
        assert_eq!(d.take_input(), Some(Inbound { row: 2, col: 2, aid: aid::NONE, fields: vec![] }));
        assert_eq!(d.pending_read(), None);
        // the prompter's fields (MDT on): every input field's contents, as Read Input Fields
        let mut d = prompter(None);
        d.push_input(Inbound { row: 4, col: 2, aid: aid::ENTER, fields: vec![] });
        d.write(&[0x04, 0x72]).unwrap();
        let r = d.take_input().unwrap();
        // the two selections and the three hidden fields, null -> blank; "001", "FF", "Y"
        let want = [0x40, 0x40, 0x40, 0x40, 0x40, 0xf0, 0xf0, 0xf1, 0xc6, 0xc6, 0xe8];
        assert_eq!((r.aid, &r.fields[..]), (aid::NONE, &want[..]));
        assert_eq!(d.queued_input(), 1, "the operator's queued record stays queued");
    }

    /// A Read Input Fields (0x42) answer carries each input field's content, padded to the
    /// field width, with NO SBA orders between fields (SA21-9247-06 2-6).  A client that
    /// answers in the Read-MDT (SBA-prefixed) form must not have its SBA bytes read as field
    /// data -- the type C IPL's sign-on, where "QSECOFR" was hashed as "\x11\x07\x35QSECOF".
    #[test]
    fn read_input_fields_strips_sba_and_pads_to_width() {
        let mut d = Display5250::default();
        let ds = [
            0x04, 0x40, 0x04, 0x11, 0x00, 0x18, // Clear Unit, Write To Display
            0x11, 0x07, 0x34, 0x1d, 0x40, 0x00, 0x27, 0x00, 0x0a, // password field, 10 wide
            0x04, 0x42, 0x00, 0x00, // Read Input Fields
        ];
        d.write(&ds).unwrap();
        assert_eq!(d.pending_read(), Some(ReadKind::InputFields));
        let pw_col = d.fields()[0].col; // the data column the field is addressed by
        // The client answers in the (wrong, for 0x42) MDT form: SBA + "QSECOFR" (7 bytes).
        let mut fields = vec![0x11, 0x07, pw_col];
        fields.extend_from_slice(&[0xd8, 0xe2, 0xc5, 0xc3, 0xd6, 0xc6, 0xd9]);
        d.push_input(Inbound { row: 7, col: pw_col, aid: aid::ENTER, fields });
        let got = d.take_input().unwrap();
        assert_eq!(
            got.fields,
            vec![0xd8, 0xe2, 0xc5, 0xc3, 0xd6, 0xc6, 0xd9, 0x40, 0x40, 0x40],
            "the SBA order is gone and the content is blank-padded to the 10-byte field width"
        );
    }

    /// One SF defining an input field: its attribute at (`row`, `col`), its data from the
    /// next column, `data` as its initial contents.
    fn sf(row: u8, col: u8, ffw: u16, attr: u8, len: u16, data: &[u8]) -> Vec<u8> {
        let mut v = vec![0x11, row, col, 0x1d, (ffw >> 8) as u8, ffw as u8, attr];
        v.extend_from_slice(&len.to_be_bytes());
        v.extend_from_slice(data);
        v
    }

    /// A prompter shaped like the type C IPL's exerciser panels: two selection fields, then
    /// three hidden bypass fields (nondisplay, MDT on) holding rows for devices the machine
    /// does not have, then option fields prefilled with their defaults (MDT on).
    fn prompter(header: Option<&[u8]>) -> Display5250 {
        let mut ds = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18];
        if let Some(h) = header {
            ds.push(0x01);
            ds.push(h.len() as u8);
            ds.extend_from_slice(h);
        }
        ds.extend(sf(4, 1, 0x4800, 0x24, 1, &[0x00])); //       selection, row 4
        ds.extend(sf(5, 1, 0x4800, 0x24, 1, &[0x00])); //       selection, row 5
        for row in 6..9 {
            ds.extend(sf(row, 3, 0x6800, 0x27, 1, &[])); //     hidden bypass placeholders
        }
        ds.extend(sf(16, 30, 0x4820, 0x24, 3, &[0xf0, 0xf0, 0xf1])); // "001"
        ds.extend(sf(16, 67, 0x4820, 0x24, 2, &[0xc6, 0xc6])); //       "FF"
        ds.extend(sf(21, 8, 0x4820, 0x24, 1, &[0xe8])); //              "Y"
        ds.extend_from_slice(&[0x04, 0x42, 0x00, 0x00]);
        let mut d = Display5250::default();
        d.write(&ds).unwrap();
        assert_eq!(d.pending_read(), Some(ReadKind::InputFields));
        d
    }

    /// The client's SBA-form report of the prompter: the selection and option fields, the
    /// bypass fields left out, as 5250ng sends it; the operator keyed "1" on row 4 and "N".
    fn prompter_report() -> Vec<u8> {
        let mut r = vec![0x11, 4, 2, 0xf1, 0x11, 5, 2, 0x40];
        r.extend_from_slice(&[0x11, 16, 31, 0xf0, 0xf0, 0xf1]);
        r.extend_from_slice(&[0x11, 16, 68, 0xc6, 0xc6]);
        r.extend_from_slice(&[0x11, 21, 9, 0xd5]);
        r
    }

    /// SA21-9247-06 2-6: the answer is ALL input fields in format-table order, bypass fields
    /// included, not just the ones the client reported.  Concatenating only the reported
    /// fields made the host read every later field early: on a 28-field prompter whose nine
    /// hidden fields the client left out, "001064 50" landed in the hidden fields and the
    /// first option read "FF3".
    #[test]
    fn read_input_fields_answers_every_input_field_the_client_left_out_included() {
        let mut d = prompter(None);
        d.push_input(Inbound { row: 4, col: 2, aid: aid::ENTER, fields: prompter_report() });
        let r = d.take_input().unwrap();
        let mut want = vec![0xf1, 0x40]; //                        the selections
        want.extend_from_slice(&[0x40; 3]); //                     the hidden fields, as blanks
        want.extend_from_slice(&[0xf0, 0xf0, 0xf1, 0xc6, 0xc6]); // "001", "FF"
        want.push(0xd5); //                                        "N", keyed over "Y"
        assert_eq!(r.fields, want);
        assert_eq!((r.row, r.col, r.aid), (4, 2, aid::ENTER));
        assert_eq!(r.fields.len(), d.fields().iter().map(|f| f.len as usize).sum::<usize>());
    }

    #[test]
    fn read_input_fields_sends_no_field_data_for_a_non_data_key_or_with_master_mdt_off() {
        for key in [aid::CLEAR, aid::HELP, aid::PRINT, aid::PA1] {
            let mut d = prompter(None);
            d.push_input(Inbound { row: 4, col: 2, aid: key, fields: prompter_report() });
            assert_eq!(d.take_input().unwrap().fields, Vec::<u8>::new(), "aid {key:02x}");
        }
        // No field has its MDT on and nothing was keyed: cursor and aid only.
        let mut d = Display5250::default();
        let mut ds = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18];
        ds.extend(sf(2, 1, 0x4000, 0x20, 3, &[]));
        ds.extend_from_slice(&[0x04, 0x42, 0x00, 0x00]);
        d.write(&ds).unwrap();
        d.push_input(Inbound { row: 2, col: 2, aid: aid::ENTER, fields: vec![] });
        assert_eq!(d.take_input().unwrap().fields, Vec::<u8>::new());
    }

    /// SOH header bytes 5-7 mask command function keys (SA21-9247-06 2-139); with no header
    /// every key returns the fields, and a Clear Unit takes the header away.
    #[test]
    fn read_input_fields_honours_the_headers_command_key_mask() {
        let f3 = aid::function_key(3).unwrap();
        let f5 = aid::function_key(5).unwrap();
        let header: &[u8] = &[0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x04]; // CF3 masked
        let answer = |d: &mut Display5250, key: u8| {
            d.push_input(Inbound { row: 4, col: 2, aid: key, fields: prompter_report() });
            d.take_input().unwrap().fields.len()
        };
        assert_eq!(answer(&mut prompter(Some(header)), f3), 0, "F3 is masked");
        assert_eq!(answer(&mut prompter(Some(header)), f5), 11, "F5 is not");
        assert_eq!(answer(&mut prompter(None), f3), 11, "no header masks nothing");
    }

    /// The screen's image carries the format table's header: a Save Screen taken over a
    /// screen with a Start of Header gives it back in the write that rebuilds the screen, and
    /// a Restore Screen after the System Request's Clear Unit masks the same keys again.
    #[test]
    fn a_restored_screen_keeps_the_headers_command_key_mask() {
        let f3 = aid::function_key(3).unwrap();
        let header: &[u8] = &[0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x14]; // CF3 and CF5 masked
        let mut d = prompter(Some(header));
        let image = d.save_image();
        let mut soh = vec![0x04, 0x11, 0x00, 0x18, 0x01, header.len() as u8];
        soh.extend_from_slice(header);
        assert!(image.windows(soh.len()).any(|w| w == soh), "the header follows the image's Write To Display");
        // a screen of the station's own over it, then the guest's raw replay of the image
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x04, 0x42, 0x00, 0x00]).unwrap();
        d.push_input(Inbound { row: 1, col: 1, aid: f3, fields: vec![] });
        let _ = d.take_input();
        d.write(&image).unwrap();
        d.write(&[0x04, 0x42, 0x00, 0x00]).unwrap();
        d.push_input(Inbound { row: 4, col: 2, aid: f3, fields: prompter_report() });
        assert_eq!(d.take_input().unwrap().fields.len(), 0, "F3 is masked after the restore");
    }

    /// A client repainted from the screen is sent the header too, and a screen with none is
    /// sent none.
    #[test]
    fn the_client_repaint_carries_the_header_in_force() {
        let header: &[u8] = &[0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x14];
        let mut want = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x01, header.len() as u8];
        want.extend_from_slice(header);
        assert!(prompter(Some(header)).screen_datastream().starts_with(&want));
        assert!(prompter(None).screen_datastream().starts_with(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11]));
    }

    /// SA21-9247-06 2-70: a signed numeric field's sign position is not sent; a minus there
    /// makes the zone of the last digit D.
    #[test]
    fn read_input_fields_drops_the_sign_position_and_zones_a_negative() {
        let mut d = Display5250::default();
        let mut ds = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18];
        ds.extend(sf(10, 1, 0x4700, 0x20, 4, &[]));
        ds.extend_from_slice(&[0x04, 0x42, 0x00, 0x00]);
        d.write(&ds).unwrap();
        d.push_input(Inbound {
            row: 10,
            col: 2,
            aid: aid::ENTER,
            fields: vec![0x11, 10, 2, 0xf0, 0xf1, 0xf2, MINUS],
        });
        assert_eq!(d.take_input().unwrap().fields, vec![0xf0, 0xf1, 0xd2]);
    }

    /// A client that already answers in the Read Input Fields form (no SBA) is passed through.
    #[test]
    fn a_read_input_fields_answer_already_in_form_passes_through() {
        let mut d = prompter(None);
        let fields = vec![0xf1, 0x40, 0x40, 0x40, 0x40, 0xf0, 0xf0, 0xf1, 0xc6, 0xc6, 0xe8];
        d.push_input(Inbound { row: 4, col: 2, aid: aid::ENTER, fields: fields.clone() });
        assert_eq!(d.take_input().unwrap().fields, fields);
    }

    /// OfficeVision/400's editor, measured: a Clear Unit, then `d9 32` Read Text Screen.
    /// It is rejected with 10050121 at the structured field: the Clear Unit before it
    /// stands, and nothing is armed.
    #[test]
    fn read_text_screen_is_rejected_and_what_came_before_stands() {
        let mut d = Display5250::default();
        d.write(&[0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc1]).unwrap();
        assert!(d.screen_image().contains(&0xc1));
        let r = d.write(&[0x04, 0x40, 0x04, 0xf3, 0x00, 0x08, 0xd9, 0x32, 0x00, 0x80, 0x00, 0x00]).unwrap_err();
        assert_eq!((r.command, r.sense), (0xf3, sense::STRUCTURED_FIELD_UNSUPPORTED));
        assert!(r.reason.contains("type 32 (Read Text Screen)"), "{}", r.reason);
        assert_eq!(d.pending_read(), None, "a rejected write arms nothing");
        assert!(d.screen_image().iter().all(|&b| b == BLANK), "the Clear Unit before it stands");
    }

    /// The editor's other text structured fields are taken: a rejection of `d9 30`, on
    /// the editor's menu, ends the program in a function check (CPF24BC, measured).
    #[test]
    fn the_other_structured_fields_are_taken() {
        let mut d = Display5250::default();
        d.write(&[0x04, 0xf3, 0x00, 0x05, 0xd9, 0x70, 0x00]).unwrap();
        assert_eq!(d.pending_read(), Some(ReadKind::Query), "the Query the display answers");
        for ty in [0x30u8, 0x33, 0x34, 0x36, 0x3f, 0x50] {
            d.write(&[0x04, 0xf3, 0x00, 0x08, 0xd9, ty, 0x00, 0x80, 0x00, 0x00])
                .unwrap_or_else(|r| panic!("d9 {ty:02x}: {r}"));
        }
    }

    #[test]
    fn an_armed_read_with_nothing_queued_stays_armed() {
        let mut d = Display5250::default();
        d.write(&[0x04, 0x52, 0x00, 0x00]).unwrap();
        assert_eq!(d.take_input(), None, "the operator has not pressed a key yet");
        assert_eq!(d.pending_read(), Some(ReadKind::MdtFields), "the read is still outstanding");
    }

    #[test]
    fn a_byte_below_hex_40_that_is_no_order_is_data_and_takes_a_position() {
        let mut d = Display5250::default();
        //                     WTD      SBA 1,1  A     ??    B     ??    C
        d.write(&[0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc1, 0x14, 0xc2, 0x0a, 0xc3]).unwrap();
        assert_eq!(&d.screen()[0][..5], "A B C", "each is written at the display address and painted as a blank");
        assert_eq!(d.unknown_order_codes(), &[(0x14, 1), (0x0a, 1)], "and counted");
        assert_eq!(d.unknown_orders(), 2);
    }

    /// The system pads each line of a message list to the screen's width and writes the list as
    /// one run of text.  A message whose substitution data holds bytes below hex 40 must still
    /// fill its line, or every line after it starts early.
    #[test]
    fn a_text_run_with_low_bytes_in_it_keeps_every_later_line_at_column_1() {
        let mut d = Display5250::default();
        let mut ds = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x05, 0x01];
        for first in [0xd9u8, 0xe2, 0xe3] {
            // "R", ten bytes of hex 1F, then the same letter to the line's end
            let mut line = vec![first];
            line.extend([0x1f; 10]);
            line.resize(80, first);
            ds.extend(line);
        }
        d.write(&ds).unwrap();
        let rows = d.screen();
        for (row, letter) in [(4, 'R'), (5, 'S'), (6, 'T')] {
            let want = format!("{letter}{}{}", " ".repeat(10), letter.to_string().repeat(69));
            assert_eq!(rows[row], want, "row {}", row + 1);
        }
        assert_eq!(d.cells[4 * 80 + 1], 0x1f, "the buffer holds the byte as written");
        // a save and a restore put the bytes back where they were
        let cells = d.cells.clone();
        let image = d.save_image();
        d.write(&[0x04, 0x40]).unwrap();
        d.write(&image).unwrap();
        assert_eq!(d.cells, cells);
    }

    #[test]
    fn a_field_ends_with_the_normal_attribute_the_station_supplies() {
        let mut d = Display5250::default();
        // a sign-on display's user field: SBA (6, 52), an underscored input field of 10, its
        // nulls, and no attribute after it from the host
        let mut ds = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x06, 0x34, 0x1d, 0x40, 0x20, 0x24, 0x00, 0x0a];
        ds.extend([0u8; 10]);
        d.write(&ds).unwrap();
        let at = |col: usize| 5 * 80 + col - 1;
        assert_eq!((d.cells[at(52)], d.attributes()[at(52)]), (BLANK, 0x24), "the field's own attribute");
        assert_eq!((d.cells[at(63)], d.attributes()[at(63)]), (0x20, 0x20), "the ending attribute after its tenth position (2-138)");
        assert_eq!(d.cells[at(62)], NULL);
        // the same order again redefines the field: no second ending attribute is written
        d.write(&[0x04, 0x11, 0x00, 0x18, 0x11, 0x06, 0x3f, 0xc1, 0x11, 0x06, 0x34, 0x1d, 0x40, 0x20, 0x24, 0x00, 0x0a]).unwrap();
        assert_eq!(d.screen()[5].chars().nth(62), Some('A'), "what the host wrote there stays (note 1d)");
    }

    #[test]
    fn a_write_error_code_writes_its_text_on_the_error_line_and_moves_the_cursor() {
        let mut d = Display5250::default();
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x08, 0x11, 0x05, 0x09, 0x1d, 0x40, 0x00, 0x20, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00]).unwrap();
        // Write Error Code: an Insert Cursor to (5, 10), an attribute, "NO", an attribute; then a read
        d.write(&[0x04, 0x21, 0x13, 0x05, 0x0a, 0x22, 0xd5, 0xd6, 0x20, 0x04, 0x52, 0x00, 0x00]).unwrap();
        assert!(d.screen()[23].starts_with(" NO "), "{:?}", d.screen()[23]);
        assert_eq!(d.attributes()[23 * 80], 0x22, "the text's attribute is an attribute");
        assert_eq!(d.cursor(), (5, 10));
        assert_eq!(d.pending_read(), Some(ReadKind::MdtFields), "the read after it is armed");
        assert_eq!(d.fields().len(), 1, "and the format table stands");
    }

    #[test]
    fn losing_system_available_blanks_the_screen() {
        let mut d = Display5250::default();
        d.set_system_available(true);
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x08, 0x11, 0x02, 0x02, 0xc8, 0xc9, 0x11, 0x05, 0x09, 0x1d, 0x40, 0x00, 0x20, 0x00, 0x04]).unwrap();
        assert!(d.screen()[1].contains("HI"));
        d.set_system_available(true);
        assert!(d.screen()[1].contains("HI"), "no transition, nothing cleared");
        d.set_system_available(false);
        assert!(d.screen().iter().all(|r| r.trim().is_empty()), "blank");
        assert!(d.fields().is_empty());
    }

    #[test]
    fn a_cleared_screen_is_nulls() {
        let mut d = painted();
        d.write(&[0x04, 0x40]).unwrap();
        assert!(d.cells.iter().all(|&c| c == NULL), "nulls, not blanks (2-9)");
        assert!(Display5250::default().cells.iter().all(|&c| c == NULL), "and at power on");
    }

    #[test]
    fn an_unknown_command_is_counted_too() {
        let mut d = Display5250::default();
        d.write(&[0x04, 0x11, 0x00, 0x18, 0xc1, 0x04, 0x99, 0x04, 0x11, 0x00, 0x18, 0xc2]).unwrap();
        assert_eq!(d.unknown_order_codes(), &[(0x99, 1)]);
        assert_eq!(&d.screen()[0][..2], "AB", "the second WTD still paints");
    }

    /// SA21-9247-06 2-40 (note 2d): with no Insert Cursor order the cursor goes to the first
    /// position of the first input field that is not bypass, and to (1, 1) when there is none.
    /// A sign-on panel is such a screen, and a client that joins late is sent the cursor.
    #[test]
    fn with_no_insert_cursor_the_cursor_is_at_the_first_field_that_is_not_bypass() {
        let wtd = [0x04u8, 0x40, 0x04, 0x11, 0x00, 0x18];
        // text only: no field, no order
        let mut d = Display5250::default();
        d.write(&[&wtd[..], &[0x11, 0x02, 0x03, 0xc8, 0xc9]].concat()).unwrap();
        assert_eq!(d.cursor(), (1, 1), "no field at all");

        // a bypass field first, then two input fields
        let mut screen = wtd.to_vec();
        screen.extend(sf(4, 10, 0x6000, 0x20, 5, &[]));
        screen.extend(sf(6, 52, 0x4000, 0x24, 10, &[]));
        screen.extend(sf(8, 52, 0x4000, 0x24, 10, &[]));
        let mut d = Display5250::default();
        d.write(&screen).unwrap();
        assert_eq!(d.cursor(), (6, 53), "the cell after the first input field's attribute");
        let img = d.screen_datastream();
        assert_eq!(&img[img.len() - 3..], &[0x13, 0x06, 0x35], "and a joining client is sent it there");
        let mut client = Display5250::default();
        client.write(&img).unwrap();
        assert_eq!(client.cursor(), (6, 53));

        // a later write that adds no order leaves it; one with an order moves it, and a
        // write after that does not take it back
        d.write(&[0x04, 0x11, 0x00, 0x18, 0x11, 0x0a, 0x01, 0xc1]).unwrap();
        assert_eq!(d.cursor(), (6, 53));
        d.write(&[0x04, 0x11, 0x00, 0x18, 0x13, 0x08, 0x35]).unwrap();
        assert_eq!(d.cursor(), (8, 53), "an Insert Cursor order is the address from then on");
        d.write(&[0x04, 0x11, 0x00, 0x18, 0x11, 0x0b, 0x01, 0xc2]).unwrap();
        assert_eq!(d.cursor(), (8, 53));

        // Clear Unit forgets the order's address (2-9); the fields written after it decide
        let mut again = vec![0x04u8, 0x40, 0x04, 0x11, 0x00, 0x18];
        again.extend(sf(3, 80, 0x4000, 0x24, 4, &[]));
        d.write(&again).unwrap();
        assert_eq!(d.cursor(), (4, 1), "an attribute in the last column: the field starts on the next row");

        // only bypass fields: (1, 1)
        let mut only = wtd.to_vec();
        only.extend(sf(4, 10, 0x6000, 0x20, 5, &[]));
        let mut d = Display5250::default();
        d.write(&only).unwrap();
        assert_eq!(d.cursor(), (1, 1));
    }

    #[test]
    fn sba_places_ra_fills_and_ea_erases_to_the_address() {
        let mut d = Display5250::default();
        d.write(&[
            0x04, 0x11, 0x00, 0x18, // WTD
            0x11, 0x02, 0x03, // SBA row 2 col 3
            0xc8, 0xc9, // "HI"
            0x11, 0x03, 0x01, // SBA row 3 col 1
            0x02, 0x03, 0x05, 0x5c, // RA '*' through row 3 col 5
            0x11, 0x04, 0x01, // SBA row 4 col 1
            0xc1, 0xc2, 0xc3, 0xc4, // "ABCD"
            0x11, 0x04, 0x02, // SBA row 4 col 2
            0x12, 0x04, 0x03, // EA through row 4 col 3
            0x13, 0x02, 0x04, // IC row 2 col 4
        ]).unwrap();
        let s = d.screen();
        assert_eq!(&s[1][..6], "  HI  ", "SBA placed the text at row 2 col 3");
        assert_eq!(&s[2][..6], "***** ", "RA filled columns 1..5 inclusive");
        assert_eq!(&s[3][..5], "A  D ", "EA erased columns 2..3 and left the rest");
        assert_eq!(d.cursor(), (2, 4));
        assert_eq!(d.unknown_orders(), 0);
    }

    #[test]
    fn clear_unit_blanks_the_screen_and_forgets_the_fields() {
        let mut d = painted();
        assert!(!d.fields().is_empty());
        d.write(&[0x04, 0x40]).unwrap();
        assert!(d.screen().iter().all(|r| r.trim().is_empty()), "every row blank");
        assert!(d.fields().is_empty());
        assert_eq!(d.pending_read(), None);
    }

    #[test]
    fn a_save_then_a_restore_puts_the_screen_back() {
        let mut d = painted();
        let before = d.screen();
        let image = d.save_image();
        assert_eq!(&image[..2], &SAVE_IMAGE_LEAD, "the image leads with a Restore Screen");
        assert!(image.len() > 200, "an image of the real screen, not a stub: {} bytes", image.len());
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0xe2, 0xe3, 0xe4, 0xe5]).unwrap(); // a status screen
        assert_ne!(d.screen(), before);
        d.write(&[0x04, 0x12]).unwrap(); // Restore Screen
        assert_eq!(d.screen(), before, "the restore put the saved screen back");
        assert_eq!(d.find("STATION CODE ===>").map(|(r, _)| r), Some(22));
    }

    /// The `04 62` reply: 1,920 bytes, the painted characters, a blank where an
    /// attribute sits, nothing before them — as a client answers it.
    #[test]
    fn the_read_screen_image_is_the_painted_cells_one_byte_a_position() {
        let mut d = painted();
        let img = d.screen_image();
        assert_eq!(img.len(), ROWS * COLS, "24×80, no header and no length");
        assert!(img.iter().all(|&b| b >= BLANK), "no byte below 0x40: an attribute reads as a blank");
        // Row for row, the image decodes to exactly what the screen shows.
        let rows: Vec<String> = (0..ROWS)
            .map(|r| img[r * COLS..(r + 1) * COLS].iter().map(|&b| cp037_char(b)).collect())
            .collect();
        assert_eq!(rows, d.screen(), "the image IS the screen");
        // An attribute byte painted into a cell comes back blank.
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0x22, 0xc1]).unwrap();
        let img = d.screen_image();
        assert_eq!(&img[..2], &[BLANK, 0xc1], "the 0x22 attribute cell reads back as 0x40");
    }

    /// What the guest does with the image (`SAVE_IMAGE_LEAD`): its Restore
    /// hands the device's own reply bytes back verbatim.  A station that has
    /// never seen the panel must be able to paint it from them, so this replays
    /// the image into a SECOND, empty station.
    #[test]
    fn the_save_image_repaints_the_screen_on_a_station_that_never_saw_it() {
        for (what, mut saver) in [("the form", prompted()), ("the banner", painted())]
        {
            let image = saver.save_image();
            let mut fresh = Display5250::default();
            fresh.write(&image).unwrap();
            assert_eq!(fresh.screen(), saver.screen(), "{what}: a cold station paints the panel");
            assert_eq!(fresh.cells, saver.cells, "{what}: every cell BYTE, not just its glyph");
            assert_eq!(fresh.attributes(), saver.attributes(), "{what}: the attribute plane");
            // The FFW carries the MDT bit; `Field` compares it with everything else.
            assert_eq!(fresh.fields(), saver.fields(), "{what}: the format table");
            assert_eq!(fresh.cursor(), saver.cursor(), "{what}: the cursor");
            assert_eq!(fresh.unknown_orders(), 0, "{what}: the image is orders, not garbage");
        }
    }

    /// A joining client's keyboard: the repaint a mid-run client is handed must
    /// end in the read the panel is waiting on, or the client paints the screen
    /// with a locked keyboard and the run stops dead.
    #[test]
    fn the_repaint_for_a_joining_client_ends_in_the_armed_read_and_only_then() {
        let panel: &[u8] = &[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc1, 0xc2];
        let cases: &[(&[u8], &[u8])] = &[
            (&[0x04, 0x52, 0x00, 0x00], &[0x04, 0x52, 0x00, 0x00]),
            (&[0x04, 0x42, 0x00, 0x00], &[0x04, 0x42, 0x00, 0x00]),
            (&[0x04, 0x72], &[0x04, 0x72]),
        ];
        for (suffix, want) in cases {
            let mut d = Display5250::default();
            let mut stream = panel.to_vec();
            stream.extend_from_slice(suffix);
            d.write(&stream).unwrap();
            let img = d.screen_datastream();
            assert!(d.read_armed(), "{suffix:02x?} arms a read");
            assert!(img.ends_with(want), "{suffix:02x?}: the repaint ends {:02x?}", &img[img.len() - 4..]);
            // The screen itself is still in there, and the cursor before the read.
            assert!(img.starts_with(&[0x04, 0x40, 0x04, 0x11]), "Clear Unit then a write");
            let ic = img.len() - want.len() - 3;
            assert_eq!(img[ic], 0x13, "an Insert Cursor sits just before the read command");

            // Answering the read takes the suffix away with it.
            d.push_input(Inbound { row: 1, col: 1, aid: aid::ENTER, fields: vec![] });
            d.take_input();
            assert!(!d.screen_datastream().ends_with(want), "answered: no read to replay");
        }
        // A write with no read arms nothing and the repaint carries no command.
        let mut d = Display5250::default();
        d.write(panel).unwrap();
        let img = d.screen_datastream();
        assert_eq!(&img[img.len() - 3..], &[0x13, 0x01, 0x01], "it ends at the Insert Cursor");

        // A Save Screen or a Read Screen is the CONTROLLER's to answer: never
        // handed to a client as something to reply to.
        for cmd in [[0x04u8, 0x02], [0x04, 0x62]] {
            let mut d = Display5250::default();
            let mut stream = panel.to_vec();
            stream.extend_from_slice(&cmd);
            d.write(&stream).unwrap();
            let img = d.screen_datastream();
            assert_eq!(&img[img.len() - 3..], &[0x13, 0x01, 0x01], "{cmd:02x?} is not replayed");
        }
    }

    /// A status panel's own write can be
    /// `11 01 01 20 02 18 50 00` — a Repeat to Address that fills all 1,920
    /// cells with `0x00` in four bytes.  A four-byte transparent order per cell
    /// would answer the Save Screen with 6,743 bytes, past the guest's
    /// 6,144-byte Save buffer.  The image must be a handful of bytes, and it
    /// must still round-trip.
    #[test]
    fn a_screen_filled_by_one_repeat_order_is_saved_as_a_run_not_a_cell_at_a_time() {
        let mut d = Display5250::default();
        d.write(&[
            0x04, 0x40, 0x04, 0x11, 0x00, 0x18, //
            0x11, 0x01, 0x01, 0x20, // SBA 1,1, attribute 0x20
            0x02, 0x18, 0x50, 0x00, // RA 0x00 through row 24 column 80
        ]).unwrap();
        assert_eq!(d.cells[1], 0x00, "the fill really is null cells, not blanks");
        let cells = d.cells.clone();
        let image = d.save_image();
        assert!(image.len() < 40, "the whole fill is one run: {} bytes", image.len());
        assert!(image.len() <= SAVE_IMAGE_MAX);
        let mut fresh = Display5250::default();
        fresh.write(&image).unwrap();
        assert_eq!(fresh.cells, cells, "and it still puts every cell back");
        assert_eq!(fresh.attributes(), d.attributes());
    }

    /// Both composed panels, and the size the controller is allowed to send.
    #[test]
    fn a_golden_panels_save_image_fits_the_guests_buffer_with_room_to_spare() {
        // The sizes are pinned, not merely bounded: an encoder change that
        // doubles an image is a step back towards the 6,743-byte failure.  (321 and 978 while
        // the model's Clear Unit left blanks: now its nulls are skipped and the blanks the
        // panel wrote are written; the form's 942 grew by the 9 bytes of its Start of Header
        // once the image carried the header.)
        for (what, want, mut d) in [
            ("the banner", 368, painted()),
            ("the form", 951, prompted()),
        ] {
            let image = d.save_image();
            assert!(
                image.len() <= SAVE_IMAGE_MAX,
                "{what}: {} bytes, past the {SAVE_IMAGE_MAX}-byte Save buffer",
                image.len()
            );
            // Not merely under the limit: comfortably under it, so a panel a
            // little denser than these does not creep over it unnoticed.
            assert_eq!(image.len(), want, "{what}: the image size moved");
        }
    }

    /// The round trip the help window needs: paint, save, clear, restore.
    /// Nothing is kept but the image itself, so this passes only if the image
    /// is honest.
    #[test]
    fn save_clear_restore_puts_back_every_cell_attribute_field_and_the_cursor() {
        let mut d = prompted();
        let cells = d.cells.clone();
        let attrs = d.attrs.clone();
        let fields = d.fields.clone();
        let cursor = d.cursor();
        let image = d.save_image();
        assert!(image.len() > 500, "{} bytes", image.len());

        // The help window: a Clear Unit and a panel of its own.
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc8, 0xc5, 0xd3, 0xd7]).unwrap();
        assert_eq!(&d.screen()[0][..4], "HELP");
        assert!(d.fields().is_empty(), "the help panel defined no fields");

        // F12: the guest replays the image, `04 12` first.
        d.write(&image).unwrap();
        assert_eq!(d.cells, cells, "every cell byte is back");
        assert_eq!(d.attrs, attrs, "the whole attribute plane is back");
        assert_eq!(d.fields, fields, "the format table is back, FFW/FCW/attr/len/data");
        assert_eq!(d.cursor(), cursor, "and the cursor");
        assert_eq!(d.find("Enter Widget Details (ENTWDG)").map(|(r, _)| r), Some(1));
    }

    /// The composed menu's command line gets its UNDERLINE from a plain `0x24`
    /// written over the field's attribute cell after the Start of Field put
    /// `0x20` there (`testdata/frames/menu-frame.hex`).  A client that attaches mid-run is sent THIS image, and the
    /// underline must survive it: the screen a fresh station decodes from the
    /// image is the screen, attribute for attribute.
    #[test]
    fn the_main_menus_underline_survives_the_repaint_a_joining_client_gets() {
        const MENU_HEX: &str = include_str!("../testdata/frames/menu-frame.hex");
        let mut d = Display5250::default();
        d.write(&datastream_of(&from_hex(MENU_HEX))).unwrap();
        let at = (20 - 1) * COLS + (6 - 1);
        assert_eq!(d.attrs[at], 0x24, "the control: the panel itself underlines the command line");
        let mut fresh = Display5250::default();
        fresh.write(&d.screen_datastream()).unwrap();
        assert_eq!(fresh.attrs[at], 0x24, "the repaint keeps the underline");
        assert_eq!(fresh.attrs, d.attrs, "and every other attribute");
        assert_eq!(fresh.screen(), d.screen());
        // The Save/Restore round trip is the same encoder.
        let image = d.save_image();
        d.write(&[0x04, 0x40]).unwrap();
        d.write(&image).unwrap();
        assert_eq!(d.attrs[at], 0x24, "a restored menu is underlined too");
    }

    /// IBM Host On Demand painted this panel's repaint with its labels gone and
    /// its fields run together while the image reached each row by a Repeat to
    /// Address of nulls; the same image with Set Buffer Addresses painted it
    /// whole.
    #[test]
    fn a_clients_repaint_and_the_save_image_skip_null_runs_and_a_restore_is_exact() {
        const DFU_HEX: &str = include_str!("../testdata/frames/dfu-record-datastream.hex");
        let mut d = Display5250::default();
        d.write(&from_hex(DFU_HEX)).unwrap();
        assert_eq!(d.fields().len(), 9, "the control: the record panel's nine fields");

        let repaint = d.screen_datastream();
        let orders = walk(&repaint);
        let null_ras: Vec<_> = orders.iter().filter(|(_, k, what, _)| *k == "RA" && what.starts_with("00 ")).collect();
        assert!(null_ras.is_empty(), "no Repeat to Address of nulls goes to a client: {null_ras:?}");
        let mut client = Display5250::default();
        client.write(&repaint).unwrap();
        assert_eq!(client.screen(), d.screen(), "every label and every field's data where the panel put it");
        assert_eq!(client.attrs, d.attrs);
        let place = |f: &Field| (f.row, f.col, f.ffw, f.attr, f.len);
        assert_eq!(client.fields().iter().map(place).collect::<Vec<_>>(), d.fields().iter().map(place).collect::<Vec<_>>());

        // The Save Screen image skips them too -- its own Clear Unit writes nulls (2-9) -- and
        // a restore still puts back every cell, nulls included.
        let cells = d.cells.clone();
        let image = d.save_image();
        assert!(!walk(&image).iter().any(|(_, k, what, _)| *k == "RA" && what.starts_with("00 ")));
        d.write(&[0x04, 0x40]).unwrap();
        d.write(&image).unwrap();
        assert_eq!(d.cells, cells, "a restore is exact, nulls included");
    }

    /// A 27 × 132 panel shaped like a report page: Clear Unit Alternate, text in the
    /// far corner, an underlined input field on row 26 that runs past column 80,
    /// and a read.  Built, not captured.
    fn wide_panel() -> Vec<u8> {
        let mut ds = vec![0x04, 0x20, 0x00, 0x04, 0x11, 0x00, 0x18];
        ds.extend_from_slice(&[0x11, 0x01, 0x01, 0xc4, 0xe2, 0xd7]); // "DSP" at (1,1)
        ds.extend_from_slice(&[0x11, 0x01, 0x82, 0xe2, 0xd7, 0xd3]); // "SPL" at (1,130)
        // An underlined input field, attribute at (26,95), data (26,96) for 20 -- past
        // column 80 -- with 20 nulls of initial data following the field.
        ds.extend_from_slice(&[0x11, 0x1a, 0x5f, 0x1d, 0x40, 0x00, 0x24, 0x00, 0x14]);
        ds.extend_from_slice(&[0x00; 20]);
        ds.extend_from_slice(&[0x11, 0x1b, 0x84, 0xc5]); // "E" at (27,132), the last cell
        ds.extend_from_slice(&[0x13, 0x1a, 0x60]);
        ds.extend_from_slice(&[0x04, 0x52, 0x00, 0x00]);
        ds
    }

    /// SA21-9247-06 2-10: Clear Unit Alternate sets 27 × 132, Clear Unit sets it
    /// back.  Addresses land by the WIDE geometry: (1,130) and (27,132) are real
    /// cells, not wraps of an 80-column row.
    #[test]
    fn clear_unit_alternate_is_27_by_132_and_clear_unit_puts_it_back() {
        assert_eq!(crate::stations::DEFAULT.alternate, Some((WIDE_ROWS, WIDE_COLS)));
        let mut d = Display5250::default();
        d.write(&wide_panel()).unwrap();
        assert_eq!(d.size(), (WIDE_ROWS, WIDE_COLS));
        let rows = d.screen();
        assert_eq!(rows.len(), 27);
        assert!(rows.iter().all(|r| r.chars().count() == 132));
        assert_eq!(d.find("SPL"), Some((1, 130)), "not wrapped into row 2");
        assert_eq!(&rows[26][131..], "E", "the last cell of a 27 x 132 screen");
        assert_eq!(d.fields().len(), 1);
        assert_eq!((d.fields()[0].row, d.fields()[0].col), (26, 96));
        assert_eq!(d.screen_image().len(), 27 * 132, "Read Screen is the WIDE buffer");
        d.write(&[0x04, 0x40]).unwrap();
        assert_eq!(d.size(), (ROWS, COLS), "Clear Unit: back to 24 x 80");
        assert_eq!(d.screen_image().len(), 24 * 80);
    }

    /// Help on a wide page: wide panel, `04 02` Save Screen, `04 62` Read Screen,
    /// the help panel (Clear Unit: 24 x 80), then `04 12` + the image on return.  An
    /// 80-column picture of the wide screen opening with Clear Unit would put the
    /// client in 80 columns and paint it wrapped.  The image must put back the
    /// wide screen, cell for cell.
    #[test]
    fn a_wide_screen_saved_for_help_comes_back_wide_and_whole() {
        let mut d = Display5250::default();
        d.write(&wide_panel()).unwrap();
        let (cells, attrs, fields, cursor) = (d.cells.clone(), d.attrs.clone(), d.fields.clone(), d.cursor());
        let image = d.save_image();
        assert!(image.starts_with(&[0x04, 0x12, 0x04, 0x20, 0x00]), "the image leads with Clear Unit Alternate");
        assert!(image.len() <= SAVE_IMAGE_MAX, "{} bytes", image.len());
        assert_eq!(d.screen_image().len(), 27 * 132);
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc8, 0xc5, 0xd3, 0xd7]).unwrap();
        assert_eq!(d.size(), (ROWS, COLS), "the help panel is 24 x 80");
        d.write(&image).unwrap();
        assert_eq!(d.size(), (WIDE_ROWS, WIDE_COLS), "F12: wide again");
        assert_eq!(d.cells, cells);
        assert_eq!(d.attrs, attrs);
        assert_eq!(d.fields, fields);
        assert_eq!(d.cursor(), cursor);
        // What a client is handed is the same encoder: a fresh station decodes it wide.
        let mut fresh = Display5250::default();
        fresh.write(&d.screen_datastream()).unwrap();
        assert_eq!(fresh.size(), (WIDE_ROWS, WIDE_COLS));
        assert_eq!(fresh.screen(), d.screen());
        assert_eq!(fresh.attrs, d.attrs);
    }

    /// The same round trip on the composed report page (`testdata/frames/wide-frame.hex`):
    /// a Start of Header, three writes, a field with a Field Control Word.  Its
    /// Save image is 2,259 bytes (2,142 while the model's Clear Unit left blanks, 2,250 before
    /// the image carried the page's 9-byte Start of Header) and its Read Screen 3,564.
    #[test]
    fn the_composed_wide_page_survives_help_and_return() {
        const PAGE_HEX: &str = include_str!("../testdata/frames/wide-frame.hex");
        let mut d = Display5250::default();
        d.write(&datastream_of(&from_hex(PAGE_HEX))).unwrap();
        assert_eq!(d.size(), (WIDE_ROWS, WIDE_COLS));
        assert_eq!(d.unknown_orders(), 0, "every byte of the wide page decodes");
        // The format table WITHOUT `Field::data`: that is the data the SF was followed by,
        // and this page fills field (4,20) with nulls by a separate order -- after a round
        // trip the same nulls arrive as the field's own data.  A 5250 keeps cells, not an
        // initial-data copy, so the cells are compared whole below instead.
        let table = |d: &Display5250| -> Vec<(u8, u8, u16, Vec<u16>, u8, u16)> {
            d.fields.iter().map(|f| (f.row, f.col, f.ffw, f.fcws.clone(), f.attr, f.len)).collect()
        };
        let (rows, cells, attrs, fields) = (d.screen(), d.cells.clone(), d.attrs.clone(), table(&d));
        let image = d.save_image();
        assert_eq!(image.len(), 2_259, "the size of the page's Save Screen reply");
        assert!(image.starts_with(&[0x04, 0x12, 0x04, 0x20, 0x00]));
        assert!(image.len() <= SAVE_IMAGE_MAX);
        assert_eq!(d.screen_image().len(), 3_564);
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc8, 0xc5, 0xd3, 0xd7]).unwrap();
        d.write(&image).unwrap();
        assert_eq!(d.size(), (WIDE_ROWS, WIDE_COLS));
        assert_eq!(d.screen(), rows);
        // An ATTRIBUTE POSITION is one thing on a 5250 however it was written, but this
        // model keeps a plain attribute byte IN the cell and a Start of Field's as a
        // blank cell (the plane carries it either way).  This page has one of each
        // shape on the same cell, (4,19), so the cells are compared with attribute
        // bytes read as the blank they display as; the PLANE is compared exactly.
        let norm = |c: &[u8]| -> Vec<u8> {
            c.iter().map(|&b| if (0x20..=0x3f).contains(&b) { BLANK } else { b }).collect()
        };
        let (was, now) = (norm(&cells), norm(&d.cells));
        let diff: Vec<(usize, usize, u8, u8)> = was
            .iter()
            .zip(now.iter())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, (a, b))| (i / WIDE_COLS + 1, i % WIDE_COLS + 1, *a, *b))
            .collect();
        assert!(diff.is_empty(), "every cell, nulls included -- (row, col, was, now): {diff:02x?}");
        assert_eq!(d.attrs, attrs);
        assert_eq!(table(&d), fields, "the format table");
    }

    #[test]
    fn the_system_request_line_is_the_last_row_of_a_wide_screen() {
        let mut d = Display5250::default();
        d.write(&wide_panel()).unwrap();
        assert_eq!(d.error_line(), 27);
        assert!(d.begin_system_request());
        let line: Vec<&Field> = d.fields.iter().filter(|f| f.row == 27).collect();
        assert_eq!((line.len(), line[0].col, line[0].len), (1, 2, 131));
        d.end_system_request();
        assert_eq!(d.size(), (WIDE_ROWS, WIDE_COLS));
    }

    /// THE PLANE FOLLOWS THE CELL, and a CONTROL that the test can fail.
    #[test]
    fn writing_data_over_an_attribute_cell_takes_the_attribute_with_it() {
        let mut d = Display5250::default();
        // An attribute at (1,1), then text over it.
        d.write(&[0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0x22, 0xc1]).unwrap();
        assert_eq!((d.cells[0], d.attributes()[0]), (0x22, 0x22), "the control: it IS there first");
        assert_eq!((d.cells[1], d.attributes()[1]), (0xc1, BLANK_ATTR));
        d.write(&[0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc2]).unwrap();
        assert_eq!(d.cells[0], 0xc2, "the cell took the data byte");
        assert_eq!(d.attributes()[0], BLANK_ATTR, "and the attribute went with it");

        // The shape that matters: a Repeat to Address nulls over an attribute cell.
        let mut d = Display5250::default();
        d.write(&[0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0x22, 0xc1]).unwrap();
        d.write(&[0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0x02, 0x01, 0x04, 0x00]).unwrap();
        assert_eq!(&d.cells[..4], &[0, 0, 0, 0], "the run of nulls landed");
        assert_eq!(&d.attributes()[..4], &[BLANK_ATTR; 4], "and no ghost attribute is left");
        // Which is exactly the state the image could not express: now it round-trips.
        let image = d.save_image();
        let mut fresh = Display5250::default();
        fresh.write(&image).unwrap();
        assert_eq!(fresh.cells, d.cells);
        assert_eq!(fresh.attributes(), d.attributes());
    }

    #[test]
    fn a_restore_with_nothing_saved_leaves_the_screen_alone() {
        let mut d = painted();
        let before = d.screen();
        assert!(!d.restore().unwrap());
        assert_eq!(d.screen(), before);
    }

    #[test]
    fn the_query_is_answered_by_the_device_itself() {
        let mut d = Display5250::default();
        d.write(&[0x04, 0xf3, 0x00, 0x05, 0xd9, 0x70, 0x00]).unwrap();
        assert_eq!(d.pending_read(), Some(ReadKind::Query));
        let answer = d.take_input().expect("the device answers its own Query");
        assert_eq!(answer.to_ru(), d.query_reply(), "the record IS the Query Reply");
        assert_eq!(answer.aid, aid::QUERY_REPLY);
        assert_eq!(d.pending_read(), None);
        assert_eq!(d.unknown_orders(), 0, "the WSF is consumed by its LL, not stumbled over");
    }

    #[test]
    fn the_query_reply_carries_the_device_type_and_model_where_the_record_says_they_go() {
        let d = Display5250::default();
        let rec = d.query_reply();
        assert_eq!(rec.len(), 61);
        assert_eq!(&rec[0..3], &[0x00, 0x00, 0x88]);
        assert_eq!(&rec[3..8], &[0x00, 0x3a, 0xd9, 0x70, 0x80]);
        assert_eq!(rec[29], 0x01);
        // "3477" and "FC " in cp037, at 30..34 and 34..37.
        assert_eq!(&rec[30..34], &[0xf3, 0xf4, 0xf7, 0xf7]);
        assert_eq!(&rec[34..37], &[0xc6, 0xc3, 0x40]);
        assert_eq!(rec[37], 0x02);
        assert_eq!(&rec[40..46], &[0x00, 0x61, 0x50, 0x00, 0x01, 0x00]);
        assert_eq!(&rec[49..51], &[0x23, 0x31]);
    }

    #[test]
    fn only_a_station_with_a_27_by_132_space_says_so_in_its_query_reply() {
        // SC30-3533-04 Table 89, device capabilities byte 1 bit 2 (0x20): 27 x 132 supported
        let wide = Display5250::declared("3477", "FC").unwrap().query_reply();
        assert_eq!(wide[50] & 0x20, 0x20, "the 3477-FC has the 27 x 132 space");
        let narrow = Display5250::declared("3179", "2").unwrap().query_reply();
        assert_eq!(narrow[50], 0x11, "the 3179-2 is 24 x 80 only (bit 3), colour (bit 7), no 27 x 132");
    }

    /// cp037 for the characters a device type or model is spelled in, written
    /// out here rather than taken from the paint table the Query Reply is built
    /// with: digits `F0`–`F9`, `A`–`I` `C1`–`C9`, `J`–`R` `D1`–`D9`, `S`–`Z`
    /// `E2`–`E9`, blank `40`.
    fn cp037_of(text: &str, width: usize) -> Vec<u8> {
        let mut v: Vec<u8> = text
            .chars()
            .map(|c| match c {
                '0'..='9' => 0xf0 + (c as u8 - b'0'),
                'A'..='I' => 0xc1 + (c as u8 - b'A'),
                'J'..='R' => 0xd1 + (c as u8 - b'J'),
                'S'..='Z' => 0xe2 + (c as u8 - b'S'),
                _ => panic!("{c:?} is not in a station's name"),
            })
            .collect();
        v.resize(width, 0x40);
        v
    }

    #[test]
    fn every_catalog_station_constructs_and_its_query_reply_names_it() {
        for s in &STATIONS {
            let d = Display5250::new(s);
            assert_eq!(d.station(), s);
            assert_eq!(d.size(), (ROWS, COLS), "{}: every station powers on 24 x 80", s.name());
            let rec = d.query_reply();
            assert_eq!(rec.len(), 61);
            assert_eq!(&rec[30..34], &cp037_of(s.devtype, 4)[..], "{}: the device type", s.name());
            assert_eq!(&rec[34..37], &cp037_of(s.model, 3)[..], "{}: the model, blank-padded", s.name());
            // Everything else is the driver's, the same for every station, but the 27 x 132 bit
            // (byte 50, 0x20), which is the station's alternate space.
            assert_eq!(rec[50] & 0x20 != 0, s.alternate.is_some(), "{}: the 27 x 132 bit", s.name());
            let mut rest = rec.clone();
            rest[30..37].fill(0);
            rest[50] &= !0x20;
            let mut default = Display5250::default().query_reply();
            default[30..37].fill(0);
            default[50] &= !0x20;
            assert_eq!(rest, default, "{}: only the type, model and screen sizes differ", s.name());
            assert!(d.describe().contains(&s.name()), "{}", d.describe());
        }
        // The two the operator is most likely to declare, byte for byte.
        let rec = Display5250::declared("3179", "002").unwrap().query_reply();
        assert_eq!(&rec[30..37], &[0xf3, 0xf1, 0xf7, 0xf9, 0xf2, 0x40, 0x40], "3179, 2");
        let rec = Display5250::default().query_reply();
        assert_eq!(&rec[30..37], &[0xf3, 0xf4, 0xf7, 0xf7, 0xc6, 0xc3, 0x40], "3477, FC");
    }

    #[test]
    fn a_declared_station_answers_to_either_model_spelling_and_a_stranger_is_refused() {
        for (devtype, model, name) in [
            ("3477", "0FC", "3477-FC"),
            ("3477", "FC", "3477-FC"),
            ("3477", "FC ", "3477-FC"),
            ("3179", "002", "3179-2"),
            ("3179", "2", "3179-2"),
            ("3196", "0A1", "3196-A1"),
            ("5251", "011", "5251-11"),
            ("5251", "11", "5251-11"),
        ] {
            let d = Display5250::declared(devtype, model).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(d.station().name(), name, "{devtype} / {model:?}");
        }
        assert_eq!(Display5250::default().station(), crate::stations::DEFAULT);
        assert_eq!(Display5250::default().station().name(), "3477-FC");
        let e = Display5250::declared("3477", "0FX").unwrap_err();
        assert_eq!((e.devtype.as_str(), e.model.as_str()), ("3477", "0FX"));
        let text = e.to_string();
        for s in &STATIONS {
            assert!(text.contains(&s.name()), "the refusal lists {}: {text}", s.name());
        }
    }

    /// A 24 × 80 painted screen on `station`: the form panel, fields and cursor.
    fn narrow(devtype: &str, model: &str) -> Display5250 {
        let mut d = Display5250::declared(devtype, model).unwrap();
        d.write(&datastream_of(&from_hex(PROMPT_HEX))).unwrap();
        d
    }

    /// SA21-9247-06 2-10: a station that does not support the alternate display
    /// mode rejects Clear Unit Alternate with `10030101`.  The command changes
    /// nothing and the rest of the write -- here a Write To Display with text
    /// and the read that would arm -- is not applied.
    #[test]
    fn a_24_by_80_station_rejects_clear_unit_alternate_and_nothing_changes() {
        for s in STATIONS.iter().filter(|s| s.alternate.is_none()) {
            let mut d = narrow(s.devtype, s.model);
            let (cells, attrs, fields, cursor) = (d.cells.clone(), d.attrs.clone(), d.fields.clone(), d.cursor());
            let pending = d.pending_read();
            assert_eq!(pending, Some(ReadKind::MdtFields), "the form arms Read MDT Fields");
            // A different read at the end, so arming it would show.
            let mut ds = vec![0x04, 0x20, 0x00, 0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc1, 0xc2];
            ds.extend_from_slice(&[0x04, 0x42, 0x00, 0x00]);
            let r = d.write(&ds).unwrap_err();
            assert_eq!((r.command, r.sense), (0x20, 0x1003_0101), "{}: {r}", s.name());
            assert!(r.reason.contains(&s.name()), "the rejection names the station: {r}");
            assert!(r.to_string().contains("10030101"), "{r}");
            assert_eq!(d.size(), (ROWS, COLS), "{}: still 24 x 80", s.name());
            assert_eq!(d.cells, cells, "{}: every cell as it was; the text after it never landed", s.name());
            assert_eq!(d.attrs, attrs);
            assert_eq!(d.fields, fields, "{}: the format table as it was", s.name());
            assert_eq!(d.cursor(), cursor);
            assert_eq!(d.pending_read(), pending, "{}: the read at its end was not armed", s.name());
            assert!(d.commands().iter().all(|c| c.code != 0x20), "a rejected command is not recorded");
            // Whatever the parameter byte: the mode is what the station lacks.
            let r = d.write(&[0x04, 0x20, 0x05]).unwrap_err();
            assert_eq!(r.sense, 0x1003_0101, "{}: tested before the parameter", s.name());
        }
    }

    /// The commands BEFORE a rejected one stand: the station applies a chain in
    /// order and stops at the command it refuses.
    #[test]
    fn the_commands_before_a_rejected_one_stand() {
        let mut d = narrow("3179", "002");
        let r = d
            .write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc1, 0x04, 0x20, 0x00, 0xc2])
            .unwrap_err();
        assert_eq!(r.sense, 0x1003_0101);
        assert!(d.fields().is_empty(), "the Clear Unit before it was applied");
        assert_eq!(&d.screen()[0][..2], "A ", "and the text before it; nothing after it");
        let names: Vec<&str> = d.commands().iter().map(|c| c.name()).collect();
        assert_eq!(names, ["Clear Unit", "Write To Display"]);
    }

    /// A 27 × 132 station: `00` and `40` are the two valid parameter bytes (2-10,
    /// *"Both values result in the same action"*); any other, or none, is
    /// `10030105`, and changes nothing.
    #[test]
    fn a_wide_station_takes_00_and_40_and_rejects_any_other_parameter() {
        for s in STATIONS.iter().filter(|s| s.alternate.is_some()) {
            for p in [0x00u8, 0x40] {
                let mut d = Display5250::new(s);
                d.write(&[0x04, 0x20, p]).unwrap();
                assert_eq!(Some(d.size()), s.alternate, "{} with {p:02x}", s.name());
                assert!(d.in_alternate());
                assert_eq!(d.commands()[0].control, vec![p], "the parameter byte is the command's control");
            }
            let mut d = narrow(s.devtype, s.model);
            let cells = d.cells.clone();
            for bad in [&[0x04u8, 0x20, 0x05][..], &[0x04, 0x20, 0x04, 0x40][..], &[0x04, 0x20][..]] {
                let r = d.write(bad).unwrap_err();
                assert_eq!((r.command, r.sense), (0x20, 0x1003_0105), "{} {bad:02x?}: {r}", s.name());
                assert_eq!(d.size(), (ROWS, COLS), "{bad:02x?} changed nothing");
                assert_eq!(d.cells, cells);
            }
        }
    }

    /// A 24 × 80 station is never in an alternate space, so the image it answers a
    /// Save Screen with -- and the repaint a joining client is sent -- never holds
    /// the command it would reject.
    #[test]
    fn a_24_by_80_stations_save_image_never_holds_clear_unit_alternate() {
        const MENU_HEX: &str = include_str!("../testdata/frames/menu-frame.hex");
        for hex in [GOLDEN_HEX, PROMPT_HEX, MENU_HEX] {
            let mut d = Display5250::declared("3179", "2").unwrap();
            d.write(&datastream_of(&from_hex(hex))).unwrap();
            let image = d.save_image();
            assert!(image.starts_with(&[0x04, 0x12, 0x04, 0x40, 0x04, 0x11]), "Restore, Clear Unit, a write");
            assert!(!image.windows(2).any(|w| w == [0x04, 0x20]), "no 04 20 anywhere in the image");
            assert!(!d.screen_datastream().windows(2).any(|w| w == [0x04, 0x20]));
            // And it replays on the station that took it.
            let mut fresh = Display5250::declared("3179", "2").unwrap();
            fresh.write(&image).unwrap();
            assert_eq!(fresh.screen(), d.screen());
        }
        // The control: the same encoder on a wide station in its wide space does emit it.
        let mut wide = Display5250::default();
        wide.write(&wide_panel()).unwrap();
        assert!(wide.save_image().starts_with(&[0x04, 0x12, 0x04, 0x20, 0x00]));
    }

    /// Sign On's two input fields: the user profile's attribute `0x24` shows what is typed,
    /// the password's `0x27` is nondisplay.  `render()` says which field is hidden, where its
    /// data starts -- the address an operator record names the field by.
    #[test]
    fn the_stations_state_round_trips_byte_identically() {
        use solstice_formats::state::{Reader, Writer};
        let mut d = Display5250::default();
        let ds = [
            0x04, 0x40, 0x04, 0x11, 0x00, 0x18, // Clear Unit, Write To Display
            0x11, 0x06, 0x34, 0x1d, 0x40, 0x00, 0x24, 0x00, 0x0a, // user: attribute 0x24
            0x11, 0x07, 0x34, 0x1d, 0x40, 0x00, 0x27, 0x00, 0x0a, // password: 0x27
        ];
        d.write(&ds).unwrap();
        d.set_system_available(true);
        let save = |d: &Display5250| {
            let mut w = Writer::new();
            d.save_state(&mut w).unwrap();
            w.into_bytes()
        };
        let a = save(&d);
        let mut fresh = Display5250::default();
        let mut r = Reader::new(&a, "DSPL");
        fresh.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(save(&fresh), a);
        assert_eq!(fresh.render(), d.render());
        let other = Display5250::new(&crate::stations::STATIONS[1]);
        let mut r = Reader::new(&a, "DSPL");
        let mut other = other;
        assert!(other.load_state(&mut r).unwrap_err().0.contains("in the state"));
    }

    #[test]
    fn render_marks_a_nondisplay_field_hidden() {
        let mut d = Display5250::default();
        let ds = [
            0x04, 0x40, 0x04, 0x11, 0x00, 0x18, // Clear Unit, Write To Display
            0x11, 0x06, 0x34, 0x1d, 0x40, 0x00, 0x24, 0x00, 0x0a, // user: attribute 0x24
            0x11, 0x07, 0x34, 0x1d, 0x40, 0x00, 0x27, 0x00, 0x0a, // password: 0x27
        ];
        d.write(&ds).unwrap();
        let got: Vec<(u8, u8, bool)> = d.render().fields.iter().map(|f| (f.row, f.col, f.hidden)).collect();
        assert_eq!(got, vec![(6, 53, false), (7, 53, true)]);
    }

    /// The "system available" state is the station's, set by a controller; `render()` carries
    /// it, and the cursor the station DRAWS follows it: the upper-right corner until the
    /// system is available, the display's own cursor once it is.  The repaint a client is
    /// sent at that moment puts the client's cursor on the display's.
    #[test]
    fn render_carries_the_system_available_state_and_the_cursor_the_station_draws() {
        let mut d = prompted();
        assert!(!d.system_available(), "a station powers on with the system not available");
        let r = d.render();
        assert_eq!((r.system_available, r.cursor), (false, (1, 80)), "the upper-right corner");
        assert_eq!(d.cursor(), (5, 37), "the display's own cursor is kept meanwhile");
        assert!(d.describe().contains("system not available"), "{}", d.describe());
        d.set_system_available(true);
        let r = d.render();
        assert_eq!((r.system_available, r.cursor), (true, (5, 37)));
        assert!(!d.describe().contains("not available"), "{}", d.describe());
        let mut client = Display5250::default();
        client.write(&d.screen_datastream()).unwrap();
        assert_eq!(client.cursor(), d.cursor(), "the repaint ends with the display's cursor");
        d.set_system_available(false);
        assert_eq!(d.render().cursor, (1, 80));
        // A wide screen's upper-right corner is its last column.
        let mut w = Display5250::default();
        w.write(&wide_panel()).unwrap();
        assert_eq!(w.render().cursor, (1, 132));
    }

    #[test]
    fn a_transparent_order_paints_its_own_length_of_bytes() {
        let mut d = Display5250::default();
        d.write(&[
            0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0x10, 0x00, 0x03, 0xc1, 0xc2, 0xc3, 0xc4,
        ]).unwrap();
        assert_eq!(&d.screen()[0][..4], "ABCD");
        assert_eq!(d.unknown_orders(), 0);
    }

    #[test]
    fn a_truncated_order_is_counted_and_stops_the_decode() {
        let mut d = Display5250::default();
        d.write(&[0x04, 0x11, 0x00, 0x18, 0xc1, 0x11, 0x02]).unwrap(); // SBA missing its column
        assert_eq!(&d.screen()[0][..1], "A");
        assert_eq!(d.unknown_order_codes(), &[(0x11, 1)]);
    }

    /// SA21-9247-06 2-127, the Sys Req key, on a real panel: the error line is
    /// saved and cleared, a column-separator + underscore attribute sits in its
    /// column 1, the cursor is under column 2 -- and ending the state puts back
    /// every cell, attribute, field and the cursor.
    #[test]
    fn the_system_request_line_replaces_the_error_line_and_ending_it_puts_the_screen_back() {
        let mut d = prompted();
        let (rows, attrs, fields, cursor) = (d.screen(), d.attrs.clone(), d.fields.clone(), d.cursor);
        let (commands, control) = (d.commands.clone(), d.wtd_control);
        assert!(d.begin_system_request(), "a 3477 has the state");
        assert!(d.in_system_request());
        assert!(!d.begin_system_request(), "pressing Sys Req again does not nest it");
        let at = (ERROR_LINE as usize - 1) * COLS;
        assert_eq!(d.attrs[at], SYSREQ_ATTR, "the line's attribute in column 1");
        assert!(d.cells[at + 1..at + COLS].iter().all(|&b| b == 0x00), "the error line is cleared");
        assert_eq!(d.cursor, (ERROR_LINE, 2), "the cursor is under column 2");
        let line: Vec<&Field> = d.fields.iter().filter(|f| f.row == ERROR_LINE).collect();
        assert_eq!(line.len(), 1, "one field on the error line: the system request line");
        assert_eq!((line[0].col, line[0].len, line[0].ffw), (2, 79, 0x4000));
        assert_eq!(d.commands, commands, "the line is not a command the guest sent");
        assert_eq!(d.wtd_control, control, "nor are its control bytes");
        d.end_system_request();
        assert!(!d.in_system_request());
        assert_eq!(d.screen(), rows);
        assert_eq!(d.attrs, attrs);
        assert_eq!(d.fields, fields);
        assert_eq!(d.cursor, cursor);
    }

    /// The repaint a client is handed in the state asks it for the modified fields
    /// -- the line's text comes back that way -- and carries the line as a field, so
    /// a REAL decoder (this one, from nothing) sees an input field at (24, 2).
    #[test]
    fn the_repaint_in_the_system_request_state_carries_the_line_and_asks_for_its_text() {
        let mut d = painted();
        assert_eq!(d.pending_read(), Some(ReadKind::MdtFields), "the golden panel arms a read");
        d.begin_system_request();
        let ds = d.screen_datastream();
        assert!(ds.ends_with(&[0x04, 0x52, 0x00, 0x00]), "Read MDT Fields, exactly once at the end");
        let mut fresh = Display5250::default();
        fresh.write(&ds).unwrap();
        let f = fresh.fields.iter().find(|f| f.row == ERROR_LINE).expect("the line survives the repaint");
        assert_eq!((f.col, f.len, f.attr), (2, 79, SYSREQ_ATTR));
        assert_eq!(fresh.cursor, (ERROR_LINE, 2));
        // With no read armed by the host, the line still asks for one.
        let mut quiet = Display5250::default();
        quiet.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x00, 0xc1]).unwrap();
        assert!(!quiet.screen_datastream().ends_with(&[0x04, 0x52, 0x00, 0x00]));
        quiet.begin_system_request();
        assert!(quiet.screen_datastream().ends_with(&[0x04, 0x52, 0x00, 0x00]));
    }

    /// A host write in the state ends it first (the manual rejects a Write To
    /// Display there; this model does not send the rejection) and then lands on
    /// the screen as it was.
    #[test]
    fn a_host_write_in_the_system_request_state_ends_it_and_then_applies() {
        let mut d = Display5250::default();
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x00, 0x11, 0x18, 0x01, 0xc1, 0xc2]).unwrap();
        d.begin_system_request();
        d.write(&[0x04, 0x11, 0x00, 0x00, 0x11, 0x01, 0x01, 0xc3]).unwrap();
        assert!(!d.in_system_request());
        assert_eq!(&d.screen()[23][..2], "AB", "the saved error line came back under the write");
        assert_eq!(&d.screen()[0][..1], "C", "and the write landed");
    }

    #[test]
    fn a_host_message_on_the_error_line_is_painted_and_never_decoded_as_orders() {
        let mut d = Display5250::default();
        d.post_error_line(&[0xc8, 0x11, 0xc9]);
        assert_eq!(&d.screen()[23][..3], "H I");
        assert_eq!(d.fields.len(), 0, "an 0x11 in the text is not an SBA");
    }

    #[test]
    fn describe_names_the_station_and_what_it_is_waiting_for() {
        let mut d = Display5250::default();
        d.write(&[0x04, 0x52, 0x00, 0x00]).unwrap();
        let s = d.describe();
        assert!(s.contains("3477"), "{s}");
        assert!(s.contains("MdtFields"), "{s}");
    }

    // -- the Save image, linted ---------------------------------------------------------------
    //
    // The image is graded by a decoder of its own, not the station's: every order as
    // (position, kind, detail, positions it writes), one forward pass.

    const ORD_SOH: u8 = 0x01;
    const ORD_RA: u8 = 0x02;
    const ORD_EA: u8 = 0x03;
    const ORD_TD: u8 = 0x10;
    const ORD_SBA: u8 = 0x11;
    const ORD_IC: u8 = 0x13;
    const ORD_SF: u8 = 0x1D;
    const CMD_CLEAR_UNIT: u8 = 0x40;
    const CMD_CLEAR_UNIT_ALTERNATE: u8 = 0x20;
    const CMD_WRITE_TO_DISPLAY: u8 = 0x11;

    type Order = (usize, &'static str, String, Vec<usize>);

    fn walk(b: &[u8]) -> Vec<Order> {
        let (mut out, mut i, n, mut pos, mut in_wtd, mut cols): (Vec<Order>, usize, usize, usize, bool, usize) = (Vec::new(), 0, b.len(), 0, false, 80);
        let span = |a: usize, k: usize| (a..a + k).collect::<Vec<usize>>();
        let at = |r: u8, c: u8, cols: usize| (r as usize - 1) * cols + (c as usize - 1);
        while i < n {
            let x = b[i];
            if x == ESC {
                let cmd = b[i + 1];
                i += 2;
                if WITH_CONTROL.contains(&cmd) {
                    i += 2;
                } else if cmd == CMD_CLEAR_UNIT_ALTERNATE {
                    i += 1;
                    cols = 132;
                }
                out.push((pos, "CMD", format!("{cmd:02x}"), Vec::new()));
                if cmd == CMD_CLEAR_UNIT || cmd == CMD_CLEAR_UNIT_ALTERNATE {
                    pos = 0;
                }
                if cmd == CMD_CLEAR_UNIT {
                    cols = 80;
                }
                in_wtd = cmd == CMD_WRITE_TO_DISPLAY;
                continue;
            }
            if !in_wtd {
                i += 1;
                continue;
            }
            match x {
                ORD_SOH => {
                    out.push((pos, "SOH", String::new(), Vec::new()));
                    i += 2 + b[i + 1] as usize;
                }
                ORD_SBA => {
                    out.push((pos, "SBA", format!("{},{}", b[i + 1], b[i + 2]), Vec::new()));
                    pos = at(b[i + 1], b[i + 2], cols);
                    i += 3;
                }
                ORD_IC => {
                    out.push((pos, "IC", format!("{},{}", b[i + 1], b[i + 2]), Vec::new()));
                    i += 3;
                }
                ORD_RA => {
                    let end = at(b[i + 1], b[i + 2], cols);
                    out.push((pos, "RA", format!("{:02x} ->{},{}", b[i + 3], b[i + 1], b[i + 2]), span(pos, end + 1 - pos)));
                    pos = end + 1;
                    i += 4;
                }
                ORD_EA => {
                    let end = at(b[i + 1], b[i + 2], cols);
                    out.push((pos, "EA", String::new(), span(pos, end + 1 - pos)));
                    pos = end + 1;
                    i += 3;
                    while i < n && b[i] < 0x20 && ![ORD_RA, ORD_SBA, ORD_IC, ORD_SF, ORD_EA, ESC].contains(&b[i]) {
                        i += 1;
                    }
                }
                ORD_SF => {
                    let ffw = (b[i + 1] as u16) << 8 | b[i + 2] as u16;
                    i += 3;
                    while i + 1 < n && b[i] & 0xC0 == 0x80 {
                        i += 2;
                    }
                    let (attr, len) = (b[i], (b[i + 1] as usize) << 8 | b[i + 2] as usize);
                    i += 3;
                    let mut k = 0;
                    while k < len && i + k < n && (b[i + k] >= 0x40 || b[i + k] == 0x00) {
                        k += 1;
                    }
                    // the field OWNS its whole declared length, not just the data bytes sent
                    out.push((pos, "SF", format!("ffw={ffw:04x} attr={attr:02x} len={len} data={k}"), span(pos, 1 + len)));
                    pos += 1 + k;
                    i += k;
                }
                ORD_TD => {
                    let len = (b[i + 1] as usize) << 8 | b[i + 2] as usize;
                    out.push((pos, "TD", format!("len={len}"), span(pos, len)));
                    pos += len;
                    i += 3 + len;
                }
                0x20..=0x3F => {
                    out.push((pos, "ATTR", format!("{x:02x}"), vec![pos]));
                    pos += 1;
                    i += 1;
                }
                0x40..=0xFF => {
                    let mut j = i;
                    while j < n && b[j] >= 0x40 {
                        j += 1;
                    }
                    out.push((pos, "TEXT", format!("{} bytes", j - i), span(pos, j - i)));
                    pos += j - i;
                    i = j;
                }
                _ => {
                    out.push((pos, "PAD", format!("{x:02x}"), Vec::new()));
                    i += 1;
                }
            }
        }
        out
    }

    /// Every position an order writes that an earlier order wrote: (position, the later
    /// order, the earlier).
    fn clashes(orders: &[Order], cells: usize) -> Vec<(usize, String, String)> {
        let mut owner: Vec<Option<String>> = vec![None; cells];
        let mut out = Vec::new();
        for (_, kind, detail, span) in orders {
            for c in span.iter().copied().filter(|c| *c < cells) {
                let me = format!("{kind} {detail}");
                if let Some(earlier) = &owner[c] {
                    out.push((c, me.clone(), earlier.clone()));
                }
                owner[c] = Some(me);
            }
        }
        out
    }

    fn sbas(orders: &[Order], cols: usize) -> Vec<usize> {
        orders
            .iter()
            .filter(|(_, k, _, _)| *k == "SBA")
            .map(|(_, _, d, _)| {
                let (r, c) = d.split_once(',').unwrap();
                (r.parse::<usize>().unwrap() - 1) * cols + c.parse::<usize>().unwrap() - 1
            })
            .collect()
    }

    /// The four composed panels: (name, datastream, rows, columns).
    fn composed() -> Vec<(&'static str, Vec<u8>, usize, usize)> {
        [
            ("banner", GOLDEN_HEX, ROWS, COLS),
            ("form", PROMPT_HEX, ROWS, COLS),
            ("menu", include_str!("../testdata/frames/menu-frame.hex"), ROWS, COLS),
            ("wide", include_str!("../testdata/frames/wide-frame.hex"), WIDE_ROWS, WIDE_COLS),
        ]
        .into_iter()
        .map(|(name, hex, rows, cols)| (name, datastream_of(&from_hex(hex)), rows, cols))
        .collect()
    }

    fn image_of(datastream: &[u8]) -> Vec<u8> {
        let mut d = Display5250::default();
        d.write(datastream).unwrap();
        d.save_image()
    }

    #[test]
    fn every_composed_panels_image_is_a_restore_a_clear_and_one_forward_pass_written_once() {
        for (name, ds, rows, cols) in composed() {
            let img = image_of(&ds);
            assert_eq!(img[..2], SAVE_IMAGE_LEAD, "{name}: the lead the system replays into a Restore Screen");
            let clear: &[u8] = if cols == WIDE_COLS { &[0x04, 0x20, 0x00] } else { &[0x04, 0x40] };
            assert_eq!(&img[2..2 + clear.len()], clear, "{name}: a clear");
            assert_eq!(&img[2 + clear.len()..4 + clear.len()], &[0x04, 0x11], "{name}: then Write to Display");
            assert!(img.len() <= SAVE_IMAGE_MAX, "{name}: {} bytes, past the {SAVE_IMAGE_MAX}-byte Save buffer", img.len());
            let orders = walk(&img);
            // a client need not implement Transparent Data, and the image never needs it
            assert!(!orders.iter().any(|(_, k, _, _)| *k == "TD"), "{name}: {orders:?}");
            // ONE PASS: no order writes over a position an earlier order wrote
            let twice = clashes(&orders, rows * cols);
            assert!(twice.is_empty(), "{name}: positions written twice: {:?}", &twice[..twice.len().min(20)]);
            let seen = sbas(&orders, cols);
            assert!(seen.windows(2).all(|w| w[1] > w[0]), "{name}: {seen:?}");
        }
    }

    #[test]
    fn the_dense_panels_image_is_smaller_than_its_frame() {
        let (_, ds, _, _) = composed().into_iter().find(|(n, ..)| *n == "form").unwrap();
        let img = image_of(&ds);
        assert!(img.len() < ds.len(), "{} vs {}", img.len(), ds.len());
        let n = walk(&img).iter().filter(|(_, k, _, _)| *k == "SBA").count();
        assert!(n < 40, "{n} Set Buffer Addresses: one per blank again?");
    }

    #[test]
    fn the_lint_catches_the_defect_it_was_written_for() {
        // the fields first, then a pass that seeks back over them, drops a Transparent Data null
        // on a field's attribute position and an attribute inside the field's first data position
        let bad = [
            0x04, 0x40, 0x04, 0x11, 0x00, 0x00, //
            0x11, 0x05, 0x24, 0x1d, 0x40, 0x00, 0x26, 0x00, 0x0a, // SBA 5,36 + SF len 10
            0x11, 0x05, 0x01, 0x20, // SBA 5,1: BACKWARDS
            0x11, 0x05, 0x24, 0x10, 0x00, 0x01, 0x00, // TD null ON the attribute
            0x11, 0x05, 0x25, 0x20, // an attribute INSIDE the field
        ];
        let orders = walk(&bad);
        assert!(orders.iter().any(|(_, k, _, _)| *k == "TD"));
        assert_eq!(clashes(&orders, CELLS).iter().map(|(c, _, _)| (c / COLS, c % COLS)).collect::<Vec<_>>(), [(4, 35), (4, 36)]);
        assert!(sbas(&orders, COLS).windows(2).any(|w| w[1] <= w[0]));
    }

    // ------------------------------------------------------------ text assist

    /// EBCDIC (cp037) for an upper-case ASCII text.
    fn ebcdic(text: &str) -> Vec<u8> {
        text.chars().map(cp037_byte).collect()
    }

    /// A line record (SC30-3533-04 Table 15-60), one-byte length: row, line ID, F1, image.
    fn line(row: u16, id: u32, f1: u8, image: &[u8]) -> Vec<u8> {
        let mut r = vec![0u8, f1, 0x00];
        r.extend_from_slice(&row.to_be_bytes());
        r.extend_from_slice(&[0x00, 0x00, 0x00]);
        r.extend_from_slice(&id.to_be_bytes()[1..]);
        r.extend_from_slice(&[0x00, 0x00, 0x01]);
        r.extend_from_slice(image);
        r[0] = r.len() as u8;
        r
    }

    /// A structured field `D9 ty` with `body` after its type byte.
    fn wsf(ty: u8, body: &[u8]) -> Vec<u8> {
        let mut f = vec![0, 0, 0xd9, ty];
        f.extend_from_slice(body);
        let n = f.len() as u16;
        f[0..2].copy_from_slice(&n.to_be_bytes());
        f
    }

    /// A Write Text Screen: F1 `80` (5250 format), F2 `20`, F3, home (3, 2), the lines.
    fn write_text(f3: u8, lines: &[Vec<u8>]) -> Vec<u8> {
        let mut body = vec![0x00, 0x80, 0x20, f3, 0x00, 0x03, 0x00, 0x02];
        for l in lines {
            body.extend_from_slice(l);
        }
        wsf(0x36, &body)
    }

    const READ_TEXT_SCREEN: [u8; 10] = [0x04, 0xf3, 0x00, 0x08, 0xd9, 0x32, 0x00, 0x80, 0x00, 0x00];

    /// The shape of an editor's first screen: Clear Unit, then ONE Write Structured Field
    /// holding the format (a 14-row body from row 3, status row 1, scale row 2), a Write Text
    /// Screen big enough that its length's high byte is `04` (a status line, a text line, and
    /// empty no-input rows), the pending operations, a scale line, the special characters, and
    /// a second Write Text Screen that unlocks the keyboard.
    fn edit_screen() -> Vec<u8> {
        let mut status = vec![0x20];
        status.extend(ebcdic("DOCUMENT ONE"));
        status.resize(80, 0x40);
        let mut body = vec![0x20];
        body.extend(ebcdic("HELLO"));
        body.push(0x0c); // page end
        body.resize(80, 0x00);
        let mut lines = vec![line(1, 0, 0x20, &status), line(3, 7, 0x00, &body)];
        for row in 4..14 {
            lines.push(line(row, 0, 0x60, &[0x00; 80]));
        }
        let first = write_text(0x00, &lines);
        assert_eq!(first[0], 0x04, "the length's high byte is ESC, the trap the decoder must not fall into");
        let mut ds = vec![0x04, 0x40, 0x04, 0xf3];
        ds.extend(wsf(0x34, &[0x00, 0x10, 0x89, 0x00, 0x0e, 0x01, 0x02, 0x00, 0x11]));
        ds.extend(first);
        ds.extend(wsf(0x33, &[0x00, 0xa7, 0x00]));
        ds.extend(wsf(0x35, &[0x00, 0x00, 0x00, 0x00, 0x08, 0x00, 0x01, 0x02, 0x01, 0x4a, 0x02]));
        ds.extend(wsf(0x37, &[0x00, 0x00, 0x00, 0x01, 0x06]));
        ds.extend(write_text(0x18, &[]));
        ds
    }

    fn text_station() -> Display5250 {
        let mut d = Display5250::default();
        d.set_text_assist(true);
        d
    }

    #[test]
    fn a_text_screen_is_entered_painted_and_every_field_of_the_command_is_taken() {
        let mut d = text_station();
        d.write(&edit_screen()).unwrap();
        let t = d.text_screen().expect("WP mode");
        assert_eq!(t.lines.len(), 12);
        assert!(t.scale_lines.is_some() && t.special.is_some() && t.pending_operations.is_some());
        assert_eq!(t.flags[2], 0x18, "the last Write Text Screen's F3");
        assert_eq!(d.unknown_orders(), 0, "no byte of the fields was read as a command");
        assert!(d.screen()[2].starts_with(" HELLO"), "{:?}", d.screen()[2]);
        assert!(d.screen()[0].contains("DOCUMENT ONE"));
        d.write(&READ_TEXT_SCREEN).unwrap();
        assert_eq!(d.pending_read(), Some(ReadKind::StructuredField), "Read Text Screen is an operator read");
    }

    #[test]
    fn without_text_assist_the_same_screen_is_taken_and_read_text_screen_is_rejected() {
        let mut d = Display5250::default();
        d.write(&edit_screen()).unwrap();
        assert!(d.text_screen().is_none());
        let r = d.write(&READ_TEXT_SCREEN).unwrap_err();
        assert_eq!(r.sense, sense::STRUCTURED_FIELD_UNSUPPORTED);
    }

    #[test]
    fn dp_commands_are_rejected_in_wp_mode_and_a_clear_ends_it() {
        for (cmd, rest) in [(0x11u8, &[0x00u8, 0x18][..]), (0x52, &[0x00, 0x00]), (0x42, &[0x00, 0x00]), (0x72, &[])] {
            let mut d = text_station();
            d.write(&edit_screen()).unwrap();
            let mut ds = vec![0x04, cmd];
            ds.extend_from_slice(rest);
            let r = d.write(&ds).unwrap_err();
            assert_eq!((r.command, r.sense), (cmd, sense::NOT_VALID_IN_WP_MODE), "04 {cmd:02x}");
            assert!(d.text_screen().is_some(), "a rejected command changes nothing");
        }
        for clear in [&[0x04u8, 0x40][..], &[0x04, 0x50], &[0x04, 0x20, 0x00]] {
            let mut d = text_station();
            d.write(&edit_screen()).unwrap();
            d.write(clear).unwrap();
            assert!(d.text_screen().is_none(), "{clear:02x?} ends WP mode");
            d.write(&[0x04, 0x11, 0x00, 0x18]).unwrap();
        }
    }

    #[test]
    fn wp_only_fields_are_rejected_in_dp_mode_and_the_tables_are_taken() {
        let mut d = text_station();
        let audit = wsf(0x30, &[0x01, 0x05, 0xc1, 0xc1, 0xc2, 0xc3]);
        let mut ds = vec![0x04, 0xf3];
        ds.extend(&audit);
        d.write(&ds).unwrap();
        for ty in [0x32u8, 0x33, 0x35, 0x36, 0x37, 0x3b] {
            let mut ds = vec![0x04, 0xf3];
            ds.extend(if ty == 0x32 { wsf(0x32, &[0x00, 0x80, 0x00, 0x00]) } else { wsf(ty, &[0x00; 8]) });
            let r = d.write(&ds).unwrap_err();
            assert_eq!(r.sense, sense::NOT_VALID_IN_DP_MODE, "D9 {ty:02x}");
        }
        let mut ds = vec![0x04, 0xf3];
        ds.extend(wsf(0x38, &[0x00; 12]));
        assert_eq!(d.write(&ds).unwrap_err().sense, sense::TEXT_CLASS_OR_TYPE);
        // A bad line record is refused before anything is applied.
        let mut ds = vec![0x04, 0xf3];
        ds.extend(wsf(0x34, &[0x00, 0x10, 0x89, 0x00, 0x0e, 0x01, 0x02, 0x00, 0x11]));
        ds.extend(write_text(0x00, &[vec![0x40, 0x00, 0x00, 0x00, 0x03]]));
        assert_eq!(d.write(&ds).unwrap_err().sense, sense::TEXT_MINOR_LENGTH);
        assert!(d.text_screen().is_none(), "the format before the bad field was not applied either");
    }

    #[test]
    fn a_save_screen_in_wp_mode_restores_the_text_screen() {
        let mut d = text_station();
        d.write(&edit_screen()).unwrap();
        let (before, text) = (d.screen(), d.text_screen().cloned());
        d.write(&[0x04, 0x02]).unwrap();
        let image = d.save_image();
        assert_eq!(&image[..6], &[0x04, 0x12, 0x04, 0x40, 0x04, 0xf3]);
        assert!(image.len() <= SAVE_IMAGE_MAX);
        // A help panel over it, then the host's Restore Screen.
        d.write(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0xc8]).unwrap();
        assert!(d.text_screen().is_none());
        d.write(&image).unwrap();
        assert_eq!(d.screen(), before);
        let mut after = d.text_screen().cloned().unwrap();
        let text = text.unwrap();
        assert_eq!(after.lines, text.lines);
        assert_eq!(after.format[6], text.format[6]);
        after.format = text.format.clone();
        after.flags = text.flags;
        assert_eq!(after, text);
        // And a fresh station takes the image as a datastream.
        let mut other = text_station();
        other.write(&image[2..]).unwrap();
        assert_eq!(other.screen(), before);
    }

    #[test]
    fn the_operators_lines_become_the_stations_own() {
        let mut d = text_station();
        d.write(&edit_screen()).unwrap();
        d.write(&READ_TEXT_SCREEN).unwrap();
        let mut typed = vec![0x20];
        typed.extend(ebcdic("WORLD"));
        typed.push(0x0c);
        typed.resize(80, 0x00);
        let mut resp = vec![0x00, 0x00, 0xd9, 0x32, 0x00, 0xc0, 0x00, 0x00, 0x00, 0x03, 0x00, 0x02];
        resp.extend(line(3, 7, 0x18, &typed));
        let n = resp.len() as u16;
        resp[0..2].copy_from_slice(&n.to_be_bytes());
        let rec = Inbound { row: 3, col: 7, aid: aid::ENTER, fields: resp.clone() };
        d.push_input(rec.clone());
        assert_eq!(d.take_input(), Some(rec), "the response goes to the host as it is");
        assert!(d.screen()[2].starts_with(" WORLD"));
        let kept = &d.text_screen().unwrap().lines[&3];
        assert_eq!(kept.f1(), 0x00, "the modified flags are the host's now");
        assert_eq!(d.cursor(), (3, 7));
    }

    #[test]
    fn a_clients_repaint_carries_the_tables_the_text_and_the_armed_read() {
        let mut d = text_station();
        let mut ds = vec![0x04, 0xf3];
        ds.extend(wsf(0x39, &[0x01, 0x07, 0x00, 0x12, 0xc5, 0xd9, 0xd9]));
        d.write(&ds).unwrap();
        d.write(&edit_screen()).unwrap();
        d.write(&READ_TEXT_SCREEN).unwrap();
        let paint = d.screen_datastream();
        assert!(paint.ends_with(&READ_TEXT_SCREEN));
        let mut client = text_station();
        client.write(&paint).unwrap();
        assert_eq!(client.screen(), d.screen());
        assert_eq!(client.tables, d.tables, "the error messages went with it");
        assert_eq!(client.pending_read(), Some(ReadKind::StructuredField));
    }

    #[test]
    fn the_text_state_is_saved_and_loaded() {
        use solstice_formats::state::{Reader, Writer};
        let mut d = text_station();
        d.write(&edit_screen()).unwrap();
        let mut w = Writer::new();
        d.save_state(&mut w).unwrap();
        let bytes = w.into_bytes();
        let mut back = Display5250::default();
        back.set_text_assist(true);
        back.load_state(&mut Reader::new(&bytes, "test")).unwrap();
        assert!(back.text_assist());
        assert_eq!(back.text_screen(), d.text_screen());
        // the chassis file decides Text Assist: a station declared without it is in no WP mode
        let mut off = Display5250::default();
        off.load_state(&mut Reader::new(&bytes, "test")).unwrap();
        assert!(!off.text_assist(), "Text Assist is not taken from the state");
        assert!(off.text_screen().is_none(), "no WP mode without Text Assist");
        // at the bus's own version the same bytes, at version 4
        let mut w4 = Writer::with_layout(TEXT_ASSIST_STATE_VERSION);
        d.save_state(&mut w4).unwrap();
        assert_eq!(w4.into_bytes(), bytes);
    }

    #[test]
    fn read_text_screen_arms_whatever_its_flags_and_wherever_it_sits_in_the_last_wsf() {
        let arms = |ds: &[u8]| {
            let mut d = text_station();
            d.write(&edit_screen()).unwrap();
            d.write(ds).unwrap();
            d.pending_read()
        };
        let wsf_of = |fs: &[&[u8]]| {
            let mut ds = vec![0x04, 0xf3];
            for f in fs {
                ds.extend_from_slice(f);
            }
            ds
        };
        assert_eq!(arms(&READ_TEXT_SCREEN), Some(ReadKind::StructuredField));
        let other_flags = wsf(0x32, &[0x00, 0xc0, 0x00, 0x00]);
        assert_eq!(arms(&wsf_of(&[&other_flags])), Some(ReadKind::StructuredField), "other flag bytes");
        let pending = wsf(0x37, &[0x00, 0x00, 0x00, 0x01, 0x06]);
        assert_eq!(arms(&wsf_of(&[&pending, &other_flags])), Some(ReadKind::StructuredField), "last of several fields");
        assert_eq!(arms(&wsf_of(&[&other_flags, &pending])), Some(ReadKind::StructuredField), "first of several fields");
        let mut then_other = wsf_of(&[&other_flags]);
        then_other.extend(wsf_of(&[&pending]));
        assert_eq!(arms(&then_other), None, "a later Write Structured Field without one is the last command");
        assert_eq!(arms(&wsf_of(&[&pending])), None, "no D9 32, no read");
    }

    #[test]
    fn a_wp_save_screen_past_the_guests_buffer_is_refused_and_saves_nothing() {
        let mut fits = text_station();
        fits.write(&edit_screen()).unwrap();
        fits.write(&[0x04, 0x02]).expect("the editor's screen fits");
        assert_eq!(fits.pending_read(), Some(ReadKind::SaveScreen));
        let mut d = text_station();
        d.write(&edit_screen()).unwrap();
        let mut scale = wsf(0x35, &[0x00; 8]);
        scale.resize(SAVE_IMAGE_MAX, 0x00);
        d.text.as_mut().unwrap().scale_lines = Some(scale);
        let r = d.write(&[0x04, 0x02]).unwrap_err();
        assert_eq!((r.command, r.sense), (0x02, sense::TEXT_LENGTH), "{}", r.reason);
        assert_eq!(d.pending_read(), None, "no Save Screen read armed");
        assert_eq!(d.saved, None, "nothing saved");
    }

    #[test]
    fn a_line_record_off_the_screen_is_neither_painted_nor_kept() {
        let mut d = text_station();
        d.write(&edit_screen()).unwrap();
        let before = d.screen();
        let rows = d.text_screen().unwrap().lines.len();
        let mut ds = vec![0x04, 0xf3];
        ds.extend(write_text(0x00, &[line(0, 0, 0x00, &[0xc1; 80]), line(25, 0, 0x00, &[0xc1; 80]), line(300, 0, 0x00, &[0xc1; 80])]));
        d.write(&ds).unwrap();
        assert_eq!(d.text_screen().unwrap().lines.len(), rows, "rows 0, 25 and 300 are not the screen's");
        assert_eq!(d.screen(), before);
    }

    #[test]
    fn a_display_state_from_before_text_assist_reads_back_with_no_wp_mode() {
        use solstice_formats::state::{Reader, Writer};
        let mut d = text_station();
        d.write(&edit_screen()).unwrap();
        // what bus state version 3 wrote: everything up to the system-available flag
        let mut w = Writer::with_layout(TEXT_ASSIST_STATE_VERSION - 1);
        d.save_state(&mut w).unwrap();
        let v3 = w.into_bytes();
        let mut back = Display5250::default();
        back.set_text_assist(true);
        let mut r = Reader::with_layout(&v3, "v3", TEXT_ASSIST_STATE_VERSION - 1);
        back.load_state(&mut r).unwrap();
        r.finish().expect("a version-3 display reads to its end and no further");
        assert!(back.text_assist(), "the chassis file's Text Assist stays");
        assert!(back.text_screen().is_none(), "no station was in WP mode before version 4");
        assert_eq!(back.screen(), d.screen(), "the screen itself comes back");
        let mut again = Writer::with_layout(TEXT_ASSIST_STATE_VERSION - 1);
        back.save_state(&mut again).unwrap();
        assert_eq!(again.into_bytes(), v3, "saved again at version 3 as it was read");
    }

    #[test]
    fn the_system_request_line_and_an_error_line_message_paint_over_a_text_screen() {
        let mut d = text_station();
        d.write(&edit_screen()).unwrap();
        d.write(&READ_TEXT_SCREEN).unwrap();
        let before = d.screen();
        assert!(d.begin_system_request());
        assert!(d.text_screen().is_some(), "the station is still in WP mode under the line");
        assert!(!d.screen_datastream().ends_with(&READ_TEXT_SCREEN), "the client is shown the system request line");
        d.end_system_request();
        assert_eq!(d.screen(), before);
        assert!(d.screen_datastream().ends_with(&READ_TEXT_SCREEN), "and is put back in the edit after it");
        d.post_error_line(&ebcdic("MESSAGE"));
        assert!(d.screen()[23].starts_with("MESSAGE"));
        assert!(d.text_screen().is_some());
    }
}
