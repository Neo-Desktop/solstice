//! The text (word-processing, "WP mode") screen of a 5250 display station: what the
//! controller keeps for a station whose host runs an editor in the text data stream, Write
//! Structured Field class `D9` types `30`-`3B` (IBM 5494 Remote Control Unit Functions
//! Reference, SC30-3533-04, "Text Support Data Streams", pp. 15-140..15-154).
//!
//! OfficeVision/400's editor writes a document as LINE RECORDS -- flags, the row, a line ID,
//! margins, a scale-line ID and the line's image -- not as a format table, and the
//! CONTROLLER edits it locally (insert, word spill, tabs to the scale line's stops, the text
//! keys) until an aid key satisfies `D9 32` Read Text Screen, which returns the lines the
//! operator changed.  In this emulator the editing is the TN5250 client's: a client only ever
//! sends records, never keystrokes, so only it can.  What the station keeps is the state the
//! controller answers FOR the client from -- a Save Screen, a Read Screen, a repaint of a
//! client that attaches mid-edit -- and that is this module: the definitions as they were
//! received, and the last record of every row.
//!
//! **Byte layouts, all from SC30-3533-04.**  A structured field is `LL LL D9 tt ...`, LL
//! counting itself.  A line record (Table 15-60) is a length -- one byte, or two when the
//! Define Text Screen Format said the screen data has extended attributes (its F2 bit 1) --
//! counting itself, then thirteen header bytes, then the line's image:
//!
//! | offset after L | bytes | field |
//! |---|---|---|
//! | 0 | 1 | F1: null the line first, inhibit text changes, inhibit input, operator-modified, body-modified, inhibit word spill, spill |
//! | 1 | 1 | F2: formatted text, tabs outside the margins, line spacing |
//! | 2 | 2 | row, `01` to the screen height |
//! | 4 | 1 | F3: right to left, reverse, primary attribute, end attribute, word underscore, half index |
//! | 5 | 2 | page number (reserved) |
//! | 7 | 3 | line ID |
//! | 10 | 1 | left margin offset |
//! | 11 | 1 | indent offset |
//! | 12 | 1 | scale line ID |
//! | 13 | ... | line image, one byte per position, control characters mixed in |
//!
//! (Offsets count from F1.)  A full-width record is `5E` long: 1 + 13 + 80.  The Read Text
//! Screen response's lines (Table 15-55) have the same layout.
//!
//! The station never INTERPRETS an image beyond painting it: a byte `>= 0x40` is a character,
//! `20`-`3f` an attribute (bold, underscore and End are the ordinary 5250 attribute bytes in a
//! text line), and anything lower a text control (carrier return, tab, page end, ...), which
//! paints as a blank.

use std::collections::BTreeMap;

/// The structured field types of the text data stream (class [`CLASS`]).
pub mod sf {
    /// Define Audit Window Table (Table 15-51): a controller table.
    pub const AUDIT_WINDOW: u8 = 0x30;
    /// Define Command Key Function (Table 15-52): a controller table.
    pub const COMMAND_KEYS: u8 = 0x31;
    /// Read Text Screen (Table 15-53).
    pub const READ_TEXT: u8 = 0x32;
    /// Define Pending Operations (Table 15-56).
    pub const PENDING_OPERATIONS: u8 = 0x33;
    /// Define Text Screen Format (Table 15-57): enters WP mode.
    pub const FORMAT: u8 = 0x34;
    /// Define Scale Line (Table 15-58).
    pub const SCALE_LINE: u8 = 0x35;
    /// Write Text Screen (Table 15-59).
    pub const WRITE_TEXT: u8 = 0x36;
    /// Define Special Characters (Table 15-61).
    pub const SPECIAL_CHARACTERS: u8 = 0x37;
    /// Pending Data (Table 15-62): INBOUND only, a station's answer, never a command.
    pub const PENDING_DATA: u8 = 0x38;
    /// Define Operator Error Messages (Table 15-63): a controller table.
    pub const ERROR_MESSAGES: u8 = 0x39;
    /// Define Pitch Table (Table 15-64): a controller table.
    pub const PITCH_TABLE: u8 = 0x3a;
    /// Define Fake DP Command Key Function (Table 15-65).
    pub const FAKE_DP_KEYS: u8 = 0x3b;

    /// The text structured fields, `30` through `3B`.
    pub fn is_text(ty: u8) -> bool {
        (AUDIT_WINDOW..=FAKE_DP_KEYS).contains(&ty)
    }

    /// The four tables a 5494 keeps once for all its displays ("changing a table entry
    /// affects all displays"), each with a primary- and a secondary-language copy chosen by
    /// the ID byte.  The host sends them before any text screen exists.
    pub fn is_controller_table(ty: u8) -> bool {
        matches!(ty, AUDIT_WINDOW | COMMAND_KEYS | ERROR_MESSAGES | PITCH_TABLE)
    }

    /// The text fields that are valid only in WP mode: in DP mode they are rejected with
    /// `1005011C`.  This is the IBM twinax workstation IOP's own split (its DP-mode dispatch
    /// table keeps a handler for `30`, `31`, `34`, `39` and `3A` and rejects the rest), which
    /// OfficeVision/400 relies on: its menu sends `D9 30` with a definite response before any
    /// text screen is defined, and a negative response to it ends the program.
    pub fn wp_only(ty: u8) -> bool {
        matches!(ty, READ_TEXT | PENDING_OPERATIONS | SCALE_LINE | WRITE_TEXT | SPECIAL_CHARACTERS | FAKE_DP_KEYS)
    }
}

/// The structured field class of the 5250 data stream.
pub const CLASS: u8 = 0xd9;

/// The commands a station in WP mode rejects with `1005011B` ("data stream command is not
/// valid in WP mode", SC30-3533-04 Table 13-26): the ones the IBM twinax workstation IOP
/// marks so in its WP-mode command table.  Write To Display, the field reads (Read Input
/// Fields, Read MDT Fields, Read MDT Alternate), Roll, Read Immediate and Read Modified
/// Immediate Alternate, Copy-to-Printer, Write Error Code to Window -- the commands that act
/// on a format table, which in WP mode does not control the screen (15-2).  Clear Unit, Clear
/// Unit Alternate, Clear Format Table, Write Error Code, the Read Screen family, Save and
/// Restore Screen and the structured-field commands stay valid.
pub const DP_ONLY_COMMANDS: [u8; 9] = [0x11, 0x42, 0x52, 0x82, 0x23, 0x72, 0x83, 0x16, 0x22];

/// The bytes before a line record's image, after its length (F1 through the scale line ID).
pub const LINE_HEADER: usize = 13;

/// A text structured field, checked: `bytes` is the whole field, LL first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field<'a> {
    pub ty: u8,
    pub bytes: &'a [u8],
}

impl Field<'_> {
    /// The byte at `at` (counted from the LL), or 0 for a short field.
    pub fn at(&self, at: usize) -> u8 {
        self.bytes.get(at).copied().unwrap_or(0)
    }
}

/// Why a text field was refused: the SC30-3533-04 Table 13-26 sense byte (`1005 01xx`), and
/// what was wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub code: u8,
    pub reason: String,
}

/// Table 13-26: structured field length is not valid.
pub const BAD_LENGTH: u8 = 0x10;
/// Table 13-26: structured field class or type is not valid.
pub const BAD_TYPE: u8 = 0x11;
/// Table 13-26: parameter is not valid in structured field.
pub const BAD_PARAMETER: u8 = 0x12;
/// Table 13-26: structured field minor structure length is not valid.
pub const BAD_MINOR_LENGTH: u8 = 0x13;

/// One line record: the row it is on and its bytes from F1 on (the length is not kept: it is
/// re-made to the screen's length form whenever the record is written out).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub row: u16,
    pub record: Vec<u8>,
}

impl Line {
    pub fn f1(&self) -> u8 {
        self.record[0]
    }

    /// The line's image, after the thirteen header bytes.
    pub fn image(&self) -> &[u8] {
        &self.record[LINE_HEADER.min(self.record.len())..]
    }

    /// The record with its length in front, one byte or two.
    pub fn encode(&self, two_byte: bool, out: &mut Vec<u8>) {
        if two_byte {
            out.extend_from_slice(&((self.record.len() + 2) as u16).to_be_bytes());
        } else {
            out.push((self.record.len() + 1) as u8);
        }
        out.extend_from_slice(&self.record);
    }
}

/// Split `data` into line records: each a length (one byte or two, counting itself), then
/// the record.  A record shorter than its twelve header bytes, or one that runs past the
/// data, is refused (`1005 0113`).
pub fn parse_lines(data: &[u8], two_byte: bool) -> Result<Vec<Line>, Refused> {
    let width = if two_byte { 2 } else { 1 };
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let len = if two_byte {
            match data.get(i..i + 2) {
                Some(b) => u16::from_be_bytes([b[0], b[1]]) as usize,
                None => return Err(minor(format!("a line record's two-byte length is cut off at byte {i}"))),
            }
        } else {
            data[i] as usize
        };
        if len < width + LINE_HEADER || i + len > data.len() {
            return Err(minor(format!(
                "a line record at byte {i} is {len} bytes long: it needs {} for its length and header, and {} remain",
                width + LINE_HEADER,
                data.len() - i
            )));
        }
        let record = data[i + width..i + len].to_vec();
        let row = u16::from_be_bytes([record[2], record[3]]);
        out.push(Line { row, record });
        i += len;
    }
    Ok(out)
}

fn minor(reason: String) -> Refused {
    Refused { code: BAD_MINOR_LENGTH, reason }
}

/// The text screen of a station in WP mode: every definition as received, the last line
/// record written to each row, and the Write Text Screen's own control bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextScreen {
    /// `D9 34` Define Text Screen Format, the whole field.
    pub format: Vec<u8>,
    /// `D9 35` Define Scale Line, the whole field.
    pub scale_lines: Option<Vec<u8>>,
    /// `D9 37` Define Special Characters.
    pub special: Option<Vec<u8>>,
    /// `D9 33` Define Pending Operations.
    pub pending_operations: Option<Vec<u8>>,
    /// `D9 3B` Define Fake DP Command Key Function.
    pub fake_dp_keys: Option<Vec<u8>>,
    /// The last Write Text Screen's F1, F2, F3.
    pub flags: [u8; 3],
    /// The home position the last Write Text Screen gave, (row, column), 1-based.
    pub home: (u16, u16),
    /// The last record of each row, by row.
    pub lines: BTreeMap<u16, Line>,
}

impl TextScreen {
    /// A text screen defined by the `D9 34` field `format`.
    pub fn defined(format: &[u8]) -> TextScreen {
        TextScreen { format: format.to_vec(), ..TextScreen::default() }
    }

    /// Define Text Screen Format F1 bit 5: "do not clear screen".
    pub fn keeps_screen(format: &[u8]) -> bool {
        format.get(5).is_some_and(|f1| f1 & 0x04 != 0)
    }

    /// Define Text Screen Format F2 bit 1: the screen data has extended attributes, and every
    /// line record carries a TWO-byte length (Table 15-60).
    pub fn two_byte_lengths(&self) -> bool {
        Self::two_byte_in(&self.format)
    }

    pub fn two_byte_in(format: &[u8]) -> bool {
        format.get(6).is_some_and(|f2| f2 & 0x40 != 0)
    }

    /// Keep a line record as the row's own.
    pub fn keep(&mut self, line: Line) {
        self.lines.insert(line.row, line);
    }

    /// The `D9 36` Write Text Screen that writes every kept line again: F1 as last written, F2
    /// `20` (keyboard locked while the lines are written), and of F3 only what is screen state
    /// -- home the cursor, the blink, the keyboard unlock -- not the alarm or the message light,
    /// which a repaint must not repeat.  The cursor is the caller's (the station's own,
    /// after the operator's keying, is not the home position).
    pub fn write_text_screen(&self) -> Vec<u8> {
        let mut body = Vec::new();
        let two = self.two_byte_lengths();
        for line in self.lines.values() {
            line.encode(two, &mut body);
        }
        let mut out = Vec::with_capacity(12 + body.len());
        out.extend_from_slice(&((12 + body.len()) as u16).to_be_bytes());
        out.extend_from_slice(&[CLASS, sf::WRITE_TEXT, 0x00, self.flags[0], 0x20, self.flags[2] & 0x78]);
        out.extend_from_slice(&self.home.0.to_be_bytes());
        out.extend_from_slice(&self.home.1.to_be_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// The definitions and the text, as the one sequence of structured fields that rebuilds
    /// this screen from a cleared one: the format (with "do not clear" off), the scale lines,
    /// the special characters, the pending operations, the Fake DP keys, then the lines.
    pub fn structured_fields(&self) -> Vec<u8> {
        let mut out = self.format.clone();
        if let Some(f1) = out.get_mut(5) {
            *f1 &= !0x04;
        }
        for f in [&self.scale_lines, &self.special, &self.pending_operations, &self.fake_dp_keys].into_iter().flatten() {
            out.extend_from_slice(f);
        }
        out.extend_from_slice(&self.write_text_screen());
        out
    }
}

/// The controller's tables (`D9 30`, `31`, `39`, `3A`), each in its primary and secondary
/// copy, keyed by (type, secondary).  SC30-3533-04: an ID byte `00`-`7F` is the primary
/// language's table, `80`-`FE` the secondary's (Table 15-51 prints `B0`; its three sister
/// tables print `80`, which is taken as meant), `FF` empties both; a field whose ID matches
/// the table already held is discarded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ControllerTables {
    pub tables: BTreeMap<(u8, bool), Vec<u8>>,
}

impl ControllerTables {
    /// Take a table field.  Answers what happened, for the narration.
    pub fn take(&mut self, f: Field<'_>) -> &'static str {
        let id = f.at(4);
        if id == 0xff {
            self.tables.remove(&(f.ty, false));
            self.tables.remove(&(f.ty, true));
            self.tables.insert((f.ty, false), f.bytes.to_vec());
            return "both copies emptied (ID FF)";
        }
        let key = (f.ty, id >= 0x80);
        if self.tables.get(&key).is_some_and(|held| held.get(4) == Some(&id)) {
            return "discarded: its ID matches the table held";
        }
        self.tables.insert(key, f.bytes.to_vec());
        "kept"
    }

    /// Every table held, as structured fields to send again, in type order.
    pub fn structured_fields(&self) -> Vec<u8> {
        self.tables.values().flatten().copied().collect()
    }
}

/// Split the structured fields of one Write Structured Field.
///
/// A WSF carries ONE OR MORE fields back to back (OfficeVision/400's edit screen is one
/// `04 F3` holding `D9 34`, `D9 36`, `D9 33`, `D9 35`, `D9 37` and `D9 36`).  Where the
/// command's fields END is not marked: the next byte may be the `04` of the next command, or
/// the high byte of the next field's length -- a Write Text Screen of `0x046E` bytes opens
/// with exactly `04`.  So a further field is taken while the bytes after the last one read
/// as a field of class `D9` whose length fits; anything else is the next command.  Answers the
/// fields and the bytes consumed.
pub fn split_fields(b: &[u8]) -> (Vec<&[u8]>, usize) {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 <= b.len() {
        let ll = u16::from_be_bytes([b[i], b[i + 1]]) as usize;
        // The first field is the command's own: taken by its length whatever it says (a
        // degenerate length still advances).  A later one must look like a field.
        if !out.is_empty() && (ll < 4 || i + ll > b.len() || b.get(i + 2) != Some(&CLASS)) {
            break;
        }
        let end = (i + ll.max(2)).min(b.len());
        out.push(&b[i..end]);
        i = end;
    }
    (out, i)
}

/// The pieces of a Read Text Screen response's data (the bytes after the cursor and the aid,
/// Table 15-54): the response's line records, and the Pending Data field after them when F1
/// bit 3 says one follows.  `None` when the data is not a Read Text Screen response.
pub fn response_lines(data: &[u8], two_byte: bool) -> Option<Result<Vec<Line>, Refused>> {
    if data.len() < 12 || data[2] != CLASS || data[3] != sf::READ_TEXT {
        return None;
    }
    let ll = (u16::from_be_bytes([data[0], data[1]]) as usize).min(data.len());
    Some(parse_lines(&data[12.min(ll)..ll], two_byte))
}

solstice_formats::state_struct!(Line { row, record });
solstice_formats::state_struct!(TextScreen { format, scale_lines, special, pending_operations, fake_dp_keys, flags, home, lines });
solstice_formats::state_struct!(ControllerTables { tables });

#[cfg(test)]
mod tests {
    use super::*;

    /// A line record for row `row`, line ID `id`, image `image`, one-byte length.
    fn line(row: u16, id: u32, image: &[u8]) -> Vec<u8> {
        let mut r = vec![0u8];
        r.extend_from_slice(&[0x00, 0x00]);
        r.extend_from_slice(&row.to_be_bytes());
        r.push(0x00);
        r.extend_from_slice(&[0x00, 0x00]);
        r.extend_from_slice(&id.to_be_bytes()[1..]);
        r.extend_from_slice(&[0x00, 0x00, 0x01]);
        r.extend_from_slice(image);
        r[0] = r.len() as u8;
        r
    }

    #[test]
    fn line_records_split_by_their_lengths() {
        let mut data = line(3, 7, &[0x20, 0xc1, 0x0c]);
        data.extend(line(4, 8, &[0xc2]));
        let lines = parse_lines(&data, false).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0].row, lines[0].image()), (3, &[0x20, 0xc1, 0x0c][..]));
        assert_eq!((lines[1].row, lines[1].image()), (4, &[0xc2][..]));
        let mut back = Vec::new();
        for l in &lines {
            l.encode(false, &mut back);
        }
        assert_eq!(back, data, "a record re-encodes to its own bytes");
    }

    #[test]
    fn a_line_record_that_runs_past_the_data_is_refused() {
        let mut data = line(3, 7, &[0xc1]);
        data[0] += 5;
        assert_eq!(parse_lines(&data, false).unwrap_err().code, BAD_MINOR_LENGTH);
        assert_eq!(parse_lines(&[0x05, 0x00], false).unwrap_err().code, BAD_MINOR_LENGTH, "shorter than its header");
    }

    #[test]
    fn two_byte_lengths_follow_the_format() {
        let mut data = vec![0x00];
        data.extend(line(3, 7, &[0xc1]));
        let n = data.len() as u16;
        data[0..2].copy_from_slice(&n.to_be_bytes());
        // A one-byte record shifted by one: its first byte is now the two-byte length's low half.
        let lines = parse_lines(&data, true).unwrap();
        assert_eq!(lines[0].image(), &[0xc1]);
    }

    /// The field after a `D9 34` whose length's high byte is `04` is a field, not a command.
    #[test]
    fn a_field_length_that_opens_with_esc_is_still_a_field() {
        let mut b = vec![0x00, 0x07, 0xd9, 0x34, 0x00, 0x00, 0x80];
        let mut big = vec![0x04, 0x6e, 0xd9, 0x36];
        big.resize(0x046e, 0x00);
        b.extend(&big);
        b.extend_from_slice(&[0x04, 0x52, 0x00, 0x00]);
        let (fields, used) = split_fields(&b);
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[1].len(), 0x046e);
        assert_eq!(&b[used..], &[0x04, 0x52, 0x00, 0x00], "the read after them is the next command");
    }

    #[test]
    fn one_field_then_a_command() {
        let b = [0x00, 0x05, 0xd9, 0x70, 0x00, 0x04, 0x11, 0x00, 0x18];
        let (fields, used) = split_fields(&b);
        assert_eq!(fields, vec![&b[..5]]);
        assert_eq!(used, 5);
    }

    #[test]
    fn a_table_with_the_id_held_is_discarded_and_ff_empties_both() {
        let mut t = ControllerTables::default();
        let a = [0x00, 0x08, 0xd9, 0x30, 0x01, 0x03, 0xc1, 0xc2];
        assert_eq!(t.take(Field { ty: 0x30, bytes: &a }), "kept");
        let again = [0x00, 0x05, 0xd9, 0x30, 0x01];
        assert_eq!(t.take(Field { ty: 0x30, bytes: &again }), "discarded: its ID matches the table held");
        assert_eq!(t.tables[&(0x30, false)], a.to_vec());
        let secondary = [0x00, 0x05, 0xd9, 0x30, 0x81];
        t.take(Field { ty: 0x30, bytes: &secondary });
        assert_eq!(t.tables.len(), 2, "the secondary language's copy is its own");
        t.take(Field { ty: 0x30, bytes: &[0x00, 0x05, 0xd9, 0x30, 0xff] });
        assert_eq!(t.tables.len(), 1);
    }

    #[test]
    fn the_rebuilt_write_text_screen_drops_the_alarm_and_keeps_the_unlock() {
        let mut s = TextScreen::defined(&[0x00, 0x07, 0xd9, 0x34, 0x00, 0x04, 0x80]);
        s.flags = [0x80, 0x20, 0x18 | 0x04 | 0x01];
        s.home = (3, 2);
        s.keep(parse_lines(&line(3, 7, &[0xc1]), false).unwrap().remove(0));
        let w = s.write_text_screen();
        assert_eq!(&w[2..12], &[0xd9, 0x36, 0x00, 0x80, 0x20, 0x18, 0x00, 0x03, 0x00, 0x02]);
        assert_eq!(u16::from_be_bytes([w[0], w[1]]) as usize, w.len());
        let all = s.structured_fields();
        assert_eq!(all[5], 0x00, "the format's 'do not clear' bit is off in a rebuild");
    }
}
