//! What a display station is, from the workstation controller's side.
//!
//! A display knows nothing about SNA: it is handed the 5250 datastream with the
//! TH and RH already stripped, and it hands back an operator record.  Framing
//! the record as a PIU, pairing it with the write it answers and posting it on
//! the bus is the CONTROLLER's work.

/// The operator's record: cursor row, cursor column, the AID key, then the
/// modified fields verbatim (`11 rr cc <EBCDIC>` orders).
///
/// The three-scalar prefix is what the guest reads (three bytes, then a copy of
/// the rest); the naming row/column/AID is the 5250 input record's
/// (SA21-9247-06).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Inbound {
    pub row: u8,
    pub col: u8,
    pub aid: u8,
    /// The modified-field orders, already in wire form.
    pub fields: Vec<u8>,
}

impl Inbound {
    /// The RU a controller sends: the three scalars then the fields.
    pub fn to_ru(&self) -> Vec<u8> {
        let mut v = vec![self.row, self.col, self.aid];
        v.extend_from_slice(&self.fields);
        v
    }
    /// The no-input record a retract completes with (`01 01 00`): row 1,
    /// column 1, AID 0, no fields.  Inferred.
    pub fn no_input() -> Inbound {
        Inbound { row: 1, col: 1, aid: 0, fields: Vec::new() }
    }
}

/// AID codes (SA21-9247-06; RFC 1205).
pub mod aid {
    pub const ENTER: u8 = 0xf1;
    pub const CLEAR: u8 = 0xbd;
    pub const HELP: u8 = 0xf3;
    pub const ROLL_UP: u8 = 0xf5;
    pub const ROLL_DOWN: u8 = 0xf4;
    pub const PRINT: u8 = 0xf6;
    pub const PA1: u8 = 0x6c;
    pub const PA2: u8 = 0x6e;
    pub const PA3: u8 = 0x6b;
    pub const QUERY_REPLY: u8 = 0x88;
    pub const NONE: u8 = 0x00;
    /// F1–F12 are `0x31..=0x3c`, F13–F24 `0xb1..=0xbc`.
    pub fn function_key(n: u8) -> Option<u8> {
        match n {
            1..=12 => Some(0x30 + n),
            13..=24 => Some(0xb0 + (n - 12)),
            _ => None,
        }
    }
    /// The command function key an aid code is, `1..=24`: [`function_key`]'s inverse.
    pub fn function_key_number(aid: u8) -> Option<u8> {
        match aid {
            0x31..=0x3c => Some(aid - 0x30),
            0xb1..=0xbc => Some(aid - 0xb0 + 12),
            _ => None,
        }
    }
}

/// What the suffix of an outbound datastream asks the display to do.
///
/// This is the wire-visible form of the guest display's read-pending bit: the
/// guest appends the read command in the same call that sets the bit, so a
/// write whose datastream ends in one is a write that arms a read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ReadKind {
    /// `04 52 00 00` — Read MDT Fields.
    MdtFields,
    /// `04 42 00 00` — Read Input Fields.
    InputFields,
    /// `04 72` — Read Immediate (`ReadType 2`).
    Immediate,
    /// `04 02` — Save Screen.
    SaveScreen,
    /// `04 62` — Read Screen.
    ReadScreen,
    /// `04 f3 00 08 d9 32 00 80 00 00` — `ReadType 3`, Read Text Screen (SC30-3533-04
    /// Table 15-53).  On a station with Text Assist on ([`Display::set_text_assist`]) it
    /// is an OPERATOR read like Read MDT Fields: the client's answer is the cursor, the aid
    /// and the response's `D9 32` structured field, and goes to the host as it is.  A
    /// station without Text Assist rejects it ([`sense::STRUCTURED_FIELD_UNSUPPORTED`]).
    StructuredField,
    /// `04 f3 00 05 d9 70 00` — WSF Query; the device answers it ITSELF.
    Query,
}

impl ReadKind {
    /// Every read, for a name's lookup.
    pub const ALL: [ReadKind; 7] = [
        ReadKind::MdtFields,
        ReadKind::InputFields,
        ReadKind::Immediate,
        ReadKind::SaveScreen,
        ReadKind::ReadScreen,
        ReadKind::StructuredField,
        ReadKind::Query,
    ];

    /// The read's name, as the trace and a snapshot spell it.
    pub const fn name(self) -> &'static str {
        match self {
            ReadKind::MdtFields => "MdtFields",
            ReadKind::InputFields => "InputFields",
            ReadKind::Immediate => "Immediate",
            ReadKind::SaveScreen => "SaveScreen",
            ReadKind::ReadScreen => "ReadScreen",
            ReadKind::StructuredField => "StructuredField",
            ReadKind::Query => "Query",
        }
    }
}

/// One field of a [`Rendered`] screen: where its data starts, the initial text
/// and the initial bytes, and whether its attribute is nondisplay.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderedField {
    pub row: u8,
    pub col: u8,
    pub text: String,
    pub data: Vec<u8>,
    /// The field's attribute is nondisplay ([`is_nondisplay`]): what the operator
    /// types there is not shown, and the operator log masks it.
    pub hidden: bool,
}

/// Everything a NARRATOR needs from a display, in one call.  The display that
/// drew the screen is the thing that knows what is on it, so it says so: the
/// rows, the attribute plane, the commands the datastream carried, the fields
/// it defined, the cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rendered {
    /// The screen's rows, cp037-decoded: 24 of 80 characters, or the rows and
    /// columns of the station's alternate presentation space (27 of 132).
    pub rows: Vec<String>,
    /// The attribute plane, row-major, rows × columns.
    pub attrs: Vec<u8>,
    /// `(name, control bytes)` per command; the name is `""` for a command no
    /// table names.
    pub commands: Vec<(String, Vec<u8>)>,
    pub fields: Vec<RenderedField>,
    /// 1-based (row, column), where the station draws its cursor: the display's cursor while
    /// the system is available, row 1 of the last column while it is not
    /// ([`Display::system_available`]).
    pub cursor: (u8, u8),
    /// The station's "system available" indicator ([`Display::system_available`]).
    pub system_available: bool,
}

/// A command the station refused, and the sense code of the negative response a real station
/// sends for it (SA21-9247-06 names the sense codes with each command's restrictions).
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Rejection {
    /// The command byte, the one after the `04` escape.
    pub command: u8,
    /// The negative response's four-byte sense code ([`sense`]).
    pub sense: u32,
    /// Why, in words: the station and what it refused.
    pub reason: String,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "04 {:02x} rejected with sense {:08X}: {}", self.command, self.sense, self.reason)
    }
}

impl std::error::Error for Rejection {}

/// The sense codes a station rejects a command with.
pub mod sense {
    /// Clear Unit Alternate to a station with no alternate presentation space: *"rejected with a
    /// 10030101 negative response if the addressed device does not support the alternate
    /// display mode"* (SA21-9247-06 2-10).
    pub const ALTERNATE_UNSUPPORTED: u32 = 0x1003_0101;
    /// Clear Unit Alternate whose parameter byte is neither `00` nor `40` (2-10: *"with a
    /// 10030105 if the parameter byte has an invalid value"*).
    pub const INVALID_PARAMETER: u32 = 0x1003_0105;
    /// A Write Structured Field the station does not support: `d9 32` Read Text Screen,
    /// one of the text structured fields OfficeVision/400's editor sends.  MEASURED: IBM
    /// Host On Demand rejects it with this code, and the system takes the negative
    /// response and ends the editor with "Internal error occurred."  (lib5250 uses
    /// `10050111` for an unknown class or type; the system's answer to it has not been
    /// seen.)
    pub const STRUCTURED_FIELD_UNSUPPORTED: u32 = 0x1005_0121;
    /// A text structured field whose length is not valid (SC30-3533-04 Table 13-26, `1005 0110`).
    pub const TEXT_LENGTH: u32 = 0x1005_0110;
    /// A structured field class or type that is not valid, among them `D9 38` Pending Data,
    /// which only a station sends (Table 13-26, `1005 0111`).
    pub const TEXT_CLASS_OR_TYPE: u32 = 0x1005_0111;
    /// A parameter that is not valid in a text structured field (Table 13-26, `1005 0112`).
    pub const TEXT_PARAMETER: u32 = 0x1005_0112;
    /// A text structured field's minor structure -- a line record -- whose length is not valid
    /// (Table 13-26, `1005 0113`).
    pub const TEXT_MINOR_LENGTH: u32 = 0x1005_0113;
    /// A command that is not valid in WP mode, the text screen a Define Text Screen Format
    /// put the station in: Write To Display, the field reads, Roll and the rest of
    /// [`crate::text::DP_ONLY_COMMANDS`] (Table 13-26, `1005 011B`).
    pub const NOT_VALID_IN_WP_MODE: u32 = 0x1005_011b;
    /// A text structured field that is not valid in DP mode: one of
    /// [`crate::text::sf::wp_only`] before any Define Text Screen Format (Table 13-26,
    /// `1005 011C`).
    pub const NOT_VALID_IN_DP_MODE: u32 = 0x1005_011c;
}

pub trait Display {
    fn describe(&self) -> String;

    /// The station's state, for the machine's state file: the screen, its fields, the read
    /// armed, the keyboard's queue.  A display that does not say how is refused by name.
    fn save_state(&self, _w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        Err(solstice_formats::state::StateError::new(format!("the display '{}' cannot be saved", self.describe())))
    }

    /// The state [`Display::save_state`] wrote, read over a display of the same type.
    fn load_state(&mut self, _r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        Err(solstice_formats::state::StateError::new(format!("the display '{}' cannot be loaded", self.describe())))
    }

    /// A 5250 datastream from the controller, TH and RH already stripped.
    ///
    /// `Err` is a command the station REJECTS, the one a real station answers with a
    /// negative response ([`Rejection`]).  The commands before it stand; the rejected command
    /// changed nothing, the rest of the datastream was not applied, and the read its suffix
    /// would have armed is not armed.
    #[must_use = "a rejected command is a negative response the host is owed"]
    fn write(&mut self, datastream: &[u8]) -> Result<(), Rejection>;

    /// What the last write asked for, if anything.
    fn pending_read(&self) -> Option<ReadKind>;

    /// What the last write asked for, as a convenience — NOT "a read is
    /// outstanding".
    ///
    /// The two differ, and the difference matters.  The guest's own read-pending
    /// bit is STICKY: a write-read sets it and only the read's response or a
    /// retract clears it, so a definite-response status screen repainted while
    /// a read is outstanding — which an install does about ten times a second —
    /// does not take the read away.  A display is a pure function of the
    /// datastream it was handed and cannot know that; **the outstanding-read
    /// state belongs to the CONTROLLER**, which is the thing that knows when it
    /// delivered a record or answered a retract.
    fn read_armed(&self) -> bool {
        self.pending_read().is_some()
    }

    /// The operator's record for the armed read, if one is ready.  Taking it
    /// disarms the read.
    fn take_input(&mut self) -> Option<Inbound>;

    /// Queue an operator record — from a transport, or from a test.
    fn push_input(&mut self, record: Inbound);

    /// Empty the station's keyboard buffer: every record the operator typed
    /// that has NOT been delivered, discarded and handed back so the caller can
    /// say out loud what was lost.
    ///
    /// A station-down discards what is pending at the station, and a held
    /// record must not outlive the read it answers, the station, or the
    /// session: an operator's key queued against a read the host has since
    /// retracted would otherwise ride a station-down and an UNBIND/BIND and
    /// answer the next session's first read.
    fn discard_input(&mut self) -> Vec<Inbound>;

    /// How many operator records are queued and undelivered.
    fn queued_input(&self) -> usize;

    /// The image `04 02` Save Screen keeps, replayed verbatim on a Restore.
    /// It matters the first time DST restores a non-blank screen.
    fn save_image(&mut self) -> Vec<u8>;

    /// The regeneration buffer `04 62` Read Screen returns: one byte per screen
    /// position, row-major, **no AID/cursor header and no length**.
    ///
    /// A client's answer to this command is **exactly 1,920 bytes** (24×80) and
    /// **not one byte below `0x40`** — the characters as painted, a blank where a
    /// field attribute sits.  The guest parses nothing off the front: it sends the
    /// 2-byte command out of a `0x1000` buffer, reads the reply at *buffer + 2*,
    /// and takes the received length as the image's — a variable-length payload,
    /// ≤ 4,094 bytes, with no three-scalar prefix.
    fn screen_image(&self) -> Vec<u8>;

    /// A 5250 datastream that REPAINTS this screen from nothing: Clear Unit, a
    /// Write To Display, and the orders that put the cells, the attributes, the
    /// fields and the cursor back.
    ///
    /// The same encoding as [`Display::save_image`] without the `04 12` Restore
    /// Screen a save leads with — so it can be sent to a client as an ordinary
    /// write.  It exists for a TN5250 client that ATTACHES MID-RUN: the last
    /// frame the guest wrote may be a 7-byte `04 02` Save Screen order — a
    /// command, not a picture — and the client would show a black screen until
    /// the next full repaint.
    ///
    /// The default is empty: a display that cannot describe its screen says so
    /// rather than describing it wrongly, and the transport falls back to the
    /// last frame.
    fn screen_datastream(&self) -> Vec<u8> {
        Vec::new()
    }

    /// The WSF Query Reply this device answers `04 f3 00 05 d9 70 00` with.
    fn query_reply(&self) -> Vec<u8>;

    /// Turn TEXT ASSIST on or off: the text (WP mode) data stream, Write Structured Field
    /// class `D9` types `30`-`3B` ([`crate::text`]).  With it on, the station keeps the text
    /// screen and the controller tables, enforces the DP/WP command rules, and arms `D9 32`
    /// Read Text Screen as a read; the editing itself is the TN5250 client's, so it is on only
    /// where the station's declaration says its client does it.  Off -- the default, and the
    /// only state of a display that models no text screen -- `D9 32` is rejected.
    fn set_text_assist(&mut self, _on: bool) {}

    /// Is Text Assist on ([`Display::set_text_assist`])?
    fn text_assist(&self) -> bool {
        false
    }

    /// The rendered screen, for a test or an operator log.
    fn screen(&self) -> Vec<String>;

    /// The rendered screen with everything a narrator needs beside it
    /// ([`Rendered`]).  The default gives the rows and nothing else, which is
    /// what a device that decodes no orders can honestly say.
    fn render(&self) -> Rendered {
        Rendered { rows: self.screen(), system_available: self.system_available(), ..Rendered::default() }
    }

    /// Set the station's "system available" state: the CONTROLLER's to set, true while the
    /// station is up and an LU-LU session is bound on it -- while the host can write it.  The
    /// default does nothing.
    fn set_system_available(&mut self, _available: bool) {}

    /// The station's "system available" state, as the controller last set it.  A 5250 station
    /// shows it as an indicator (a light, or a symbol on its status line), and draws no cursor
    /// of the host's until the controller has contacted it.  The default -- a display that
    /// models no indicator -- claims the system is available.
    fn system_available(&self) -> bool {
        true
    }

    /// Enter the SYSTEM REQUEST STATE (SA21-9247-06 2-127, "Sys Req"): save the
    /// error line, clear it, put a column-separator + underscore attribute in its
    /// column 1 and the cursor under column 2, so the operator can key a message
    /// there.  `false` if the display has no such state (the default) or is
    /// already in it.  The controller decides whether the key is operational;
    /// this is only what the screen does.
    fn begin_system_request(&mut self) -> bool {
        false
    }

    /// Leave the system request state: the saved error line comes back
    /// (SA21-9247-06 2-127, the LU-LU case).  A no-op outside it.
    fn end_system_request(&mut self) {}

    /// Is the display in the system request state?
    fn in_system_request(&self) -> bool {
        false
    }

    /// The row the error line is on now: [`ERROR_LINE`] unless the display is in
    /// a presentation space of another size (a station's alternate space, after
    /// Clear Unit Alternate).
    fn error_line(&self) -> u8 {
        ERROR_LINE
    }

    /// Post a message the host sent on the SS-LU flow on the error line
    /// (SA21-9247-06 2-127: *"Any replies sent on the SS-LU (FMD) session are
    /// posted on the error line"*).  The default paints nothing.
    fn post_error_line(&mut self, _text: &[u8]) {}
}

/// The 1-based row a 5250 uses as its error line when nothing redefines it.
///
/// DECLARED: the Start of Header order can move it (its fourth byte, per lib5250),
/// and `Display5250` skips that order without reading it — a header carrying
/// `0x19` = 25, past the last row, reads as "the default".
pub const ERROR_LINE: u8 = 24;

/// The attribute the system request line opens with: *"A column separator and an
/// underscore field attribute are supplied for column 1 of the error line"*
/// (SA21-9247-06 2-127) — `0x20` base, `0x10` column separator, `0x04` underscore.
pub const SYSREQ_ATTR: u8 = 0x34;

/// The text a 5250 sends for a system request message, out of the data the
/// operator keyed on the error line (SA21-9247-06 2-127): *"embedded and leading
/// nulls are converted to blanks, and trailing nulls are stripped"*, and at most
/// 78 bytes (Figure 1-13's note: *"The controller truncates data allowed on the
/// display to 78 bytes"*).
pub fn system_request_text(keyed: &[u8]) -> Vec<u8> {
    let end = keyed.iter().rposition(|&b| b != 0x00).map(|i| i + 1).unwrap_or(0);
    keyed[..end].iter().take(78).map(|&b| if b == 0x00 { 0x40 } else { b }).collect()
}

/// The data of the modified field that starts at (`row`, `col`) in an operator
/// record's field orders (`11 rr cc <data>`, repeated), or `None` if the record
/// carries no such field.
pub fn field_data_at(fields: &[u8], row: u8, col: u8) -> Option<Vec<u8>> {
    let mut i = 0;
    while i + 3 <= fields.len() {
        if fields[i] != 0x11 {
            return None;
        }
        let (r, c) = (fields[i + 1], fields[i + 2]);
        let start = i + 3;
        let end = fields[start..].iter().position(|&b| b == 0x11).map(|p| start + p).unwrap_or(fields.len());
        if r == row && c == col {
            return Some(fields[start..end].to_vec());
        }
        i = end;
    }
    None
}

/// The suffix rule, as one function.
pub fn read_kind_of(datastream: &[u8]) -> Option<ReadKind> {
    const QUERY: &[u8] = &[0x04, 0xf3, 0x00, 0x05, 0xd9, 0x70, 0x00];
    const SF: &[u8] = &[0x04, 0xf3, 0x00, 0x08, 0xd9, 0x32, 0x00, 0x80, 0x00, 0x00];
    if datastream.ends_with(QUERY) {
        return Some(ReadKind::Query);
    }
    if datastream.ends_with(SF) {
        return Some(ReadKind::StructuredField);
    }
    // Read MDT Fields and Read Input Fields carry two control bytes, which the
    // display executes AFTER the field data is read (SA21-9247-06 2-6, 2-7): any
    // value arms the read.
    if let [.., 0x04, cmd @ (0x52 | 0x42), _, _] = datastream {
        return Some(if *cmd == 0x52 { ReadKind::MdtFields } else { ReadKind::InputFields });
    }
    if datastream.ends_with(&[0x04, 0x72]) {
        return Some(ReadKind::Immediate);
    }
    if datastream.ends_with(&[0x04, 0x02]) {
        return Some(ReadKind::SaveScreen);
    }
    if datastream.ends_with(&[0x04, 0x62]) {
        return Some(ReadKind::ReadScreen);
    }
    None
}

/// A nondisplay field attribute (SA21-9247-06): bits 5-7 of the attribute byte all
/// on -- `0x27`, `0x2f`, `0x37`, `0x3f`.  The station shows nothing typed into the
/// field: a password.
pub fn is_nondisplay(attr: u8) -> bool {
    attr & 0x07 == 0x07
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nondisplay_attribute_has_bits_5_to_7_on() {
        for attr in [0x27, 0x2f, 0x37, 0x3f] {
            assert!(is_nondisplay(attr), "{attr:#04x}");
        }
        for attr in [0x20, 0x22, 0x24, 0x26, 0x2e, 0x3e] {
            assert!(!is_nondisplay(attr), "{attr:#04x}");
        }
    }

    #[test]
    fn the_suffix_rule_recognises_every_read_command() {
        let panel = [0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0xc1, 0xc2];
        assert_eq!(read_kind_of(&panel), None, "a plain write arms nothing");
        let mut w = panel.to_vec();
        w.extend_from_slice(&[0x04, 0x52, 0x00, 0x00]);
        assert_eq!(read_kind_of(&w), Some(ReadKind::MdtFields));
        let mut w = panel.to_vec();
        w.extend_from_slice(&[0x04, 0x42, 0x00, 0x00]);
        assert_eq!(read_kind_of(&w), Some(ReadKind::InputFields));
        assert_eq!(read_kind_of(&[0x04, 0x02]), Some(ReadKind::SaveScreen));
        assert_eq!(read_kind_of(&[0x04, 0x62]), Some(ReadKind::ReadScreen));
        // The control bytes are executed after the field data is read, so they do not
        // decide whether a read is armed: the hardware service tools read with
        // `04 52 20 00` (clear master MDT, reset pending aid, lock keyboard).
        let mut w = panel.to_vec();
        w.extend_from_slice(&[0x04, 0x52, 0x20, 0x00]);
        assert_eq!(read_kind_of(&w), Some(ReadKind::MdtFields));
        let mut w = panel.to_vec();
        w.extend_from_slice(&[0x04, 0x42, 0x60, 0x08]);
        assert_eq!(read_kind_of(&w), Some(ReadKind::InputFields));
        assert_eq!(read_kind_of(&[0x04, 0x52, 0x20]), None, "a read needs both control bytes");
        assert_eq!(
            read_kind_of(&[0x04, 0xf3, 0x00, 0x05, 0xd9, 0x70, 0x00]),
            Some(ReadKind::Query),
            "the WSF Query the device answers itself"
        );
        assert_eq!(
            read_kind_of(&[0x04, 0xf3, 0x00, 0x08, 0xd9, 0x32, 0x00, 0x80, 0x00, 0x00]),
            Some(ReadKind::StructuredField)
        );
    }

    #[test]
    fn an_operator_record_is_three_scalars_then_the_fields_verbatim() {
        let r = Inbound { row: 5, col: 7, aid: aid::ENTER, fields: vec![0x11, 0x05, 0x07, 0xf2] };
        assert_eq!(r.to_ru(), vec![5, 7, 0xf1, 0x11, 0x05, 0x07, 0xf2]);
        assert_eq!(Inbound::no_input().to_ru(), vec![1, 1, 0]);
    }

    #[test]
    fn a_system_request_message_is_the_keyed_text_with_the_manuals_null_rules() {
        // SA21-9247-06 2-127: leading and embedded nulls become blanks, trailing nulls go.
        assert_eq!(system_request_text(&[0x00, 0xf6, 0x00, 0xf1, 0x00, 0x00]), vec![0x40, 0xf6, 0x40, 0xf1]);
        assert_eq!(system_request_text(&[0x00; 79]), Vec::<u8>::new(), "nothing keyed, nothing sent");
        assert_eq!(system_request_text(&[0xf1; 79]).len(), 78, "the controller truncates to 78");
    }

    #[test]
    fn the_field_at_an_address_is_found_among_several() {
        let f = [0x11, 0x05, 0x07, 0xf2, 0xf3, 0x11, 0x18, 0x02, 0xf6];
        assert_eq!(field_data_at(&f, 0x18, 0x02), Some(vec![0xf6]));
        assert_eq!(field_data_at(&f, 0x05, 0x07), Some(vec![0xf2, 0xf3]));
        assert_eq!(field_data_at(&f, 0x18, 0x03), None);
        assert_eq!(field_data_at(&[], 0x18, 0x02), None);
    }

    #[test]
    fn function_keys_use_the_two_inferred_ranges() {
        assert_eq!(aid::function_key(1), Some(0x31));
        assert_eq!(aid::function_key(12), Some(0x3c));
        assert_eq!(aid::function_key(13), Some(0xb1));
        assert_eq!(aid::function_key(24), Some(0xbc));
        assert_eq!(aid::function_key(25), None);
    }
}

// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Inbound { row, col, aid, fields });
solstice_formats::state_enum!(ReadKind { MdtFields, InputFields, Immediate, SaveScreen, ReadScreen, StructuredField, Query });
