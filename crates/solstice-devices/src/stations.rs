//! The 5250 display stations the display driver can be: one row per station, the ONE place what
//! differs between them is described.
//!
//! [`Display5250`](crate::display5250::Display5250) is a generic 5250 station.  Everything it
//! does is the same for every row below except what the row says: the device type and model it
//! reports in its Query Reply, and the alternate presentation space a Clear Unit Alternate
//! switches it to -- or that it has none, and rejects the command.  Every station's primary
//! presentation space is 24 x 80 ([`ROWS`](crate::display5250::ROWS) x
//! [`COLS`](crate::display5250::COLS)).  A field joins [`StationModel`] only when the driver
//! consumes it; nothing in the driver tests a device type by name.
//!
//! The rows are the terminal types RFC 1205 (section 2, the Telnet options) lists with their
//! screen sizes, less the two 5555 stations (B01, C01): those are double-byte (DBCS) displays,
//! and the driver models single-byte EBCDIC (cp037) only.  One row is not in RFC 1205: the 3476
//! model EA, the console of a V4R5 system whose device description reads type 3476, model EA.
//! Its 24 x 80-only geometry is INFERRED: nothing here gives the 3476 a 27 x 132 space.
//!
//! ## Two spellings of the model
//!
//! The Query Reply carries the model as the station spells it, left-aligned and blank-padded to
//! three characters (`FC `, `2  `, `A1 `).  The Resource Scan Table the IOP reports -- a display
//! unit's `model` -- carries it right-aligned and zero-filled to three (`0FC`,
//! `002`, `0A1`).  [`lookup`] accepts either.  The pairing is MEASURED for one station only, the
//! 3477 whose resource entry is `0FC` and whose Query Reply says `FC` (the reference console);
//! for the other eight it is INFERRED by the same rule.

/// One 5250 display station, as the driver needs it described.
#[derive(Debug, PartialEq, Eq)]
pub struct StationModel {
    /// The device type, four characters, as the Query Reply and the Resource Scan Table both
    /// spell it (`3477`).
    pub devtype: &'static str,
    /// The model as the Query Reply spells it: `FC`, `2`, `A1`, `11`.  The Query Reply
    /// blank-pads it to three.
    pub model: &'static str,
    /// The alternate presentation space, (rows, columns), that `04 20` Clear Unit Alternate
    /// switches the station to (SA21-9247-06 2-10); `None` for a station that has none, which
    /// rejects the command with sense `10030101`.
    pub alternate: Option<(usize, usize)>,
}

impl StationModel {
    /// `TYPE-MODEL`, as RFC 1205 names the terminal type without its `IBM-` prefix: `3477-FC`.
    pub fn name(&self) -> String {
        format!("{}-{}", self.devtype, self.model)
    }

    /// The terminal type a TN5250 client of this station announces (RFC 1205, section 2):
    /// `IBM-3477-FC`, `IBM-3179-2`.  The console accepts a client that announces exactly this
    /// name and no other.
    pub fn terminal_type(&self) -> String {
        format!("IBM-{}", self.name())
    }

    /// The model as the Resource Scan Table spells it: right-aligned and zero-filled to three
    /// characters (`FC` -> `0FC`, `2` -> `002`).
    pub fn resource_model(&self) -> String {
        format!("{:0>3}", self.model)
    }

    /// Does `model` name this station's model, in either spelling?  Trailing blanks (the
    /// Query Reply's padding) are not part of it.
    fn answers_to(&self, model: &str) -> bool {
        let m = model.trim_end();
        m == self.model || m == self.resource_model()
    }
}

/// The catalog.  RFC 1205, section 2: the 3477 FC and FG and the 3180 2 are 27 x 132 stations,
/// the rest 24 x 80.  The 3476 EA, last, is outside RFC 1205 (the module note).
pub static STATIONS: [StationModel; 9] = [
    StationModel { devtype: "3477", model: "FC", alternate: Some((27, 132)) },
    StationModel { devtype: "3477", model: "FG", alternate: Some((27, 132)) },
    StationModel { devtype: "3180", model: "2", alternate: Some((27, 132)) },
    StationModel { devtype: "3179", model: "2", alternate: None },
    StationModel { devtype: "3196", model: "A1", alternate: None },
    StationModel { devtype: "5292", model: "2", alternate: None },
    StationModel { devtype: "5291", model: "1", alternate: None },
    StationModel { devtype: "5251", model: "11", alternate: None },
    StationModel { devtype: "3476", model: "EA", alternate: None },
];

/// The station a display is when nothing names its model: the 3477 model FC (its display unit
/// is `3477` / `0FC`).
pub static DEFAULT: &StationModel = &STATIONS[0];

/// The console `solstice init` declares on the built-in chassis: the 3179 model 2.
pub static CONSOLE: &StationModel = &STATIONS[3];

/// The catalog row for `devtype` and `model`, the model in either spelling (the module note).
pub fn lookup(devtype: &str, model: &str) -> Option<&'static StationModel> {
    STATIONS.iter().find(|s| s.devtype == devtype.trim_end() && s.answers_to(model))
}

/// A display no catalog row describes: the station asked for, and every station there is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownStation {
    pub devtype: String,
    pub model: String,
}

impl std::fmt::Display for UnknownStation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no 5250 display station {:?} model {:?} in the display catalog; it has {}",
            self.devtype,
            self.model,
            catalog_text()
        )
    }
}

impl std::error::Error for UnknownStation {}

/// The catalog in one line: every station, both spellings of its model, and its presentation
/// spaces.
pub fn catalog_text() -> String {
    STATIONS
        .iter()
        .map(|s| {
            let space = match s.alternate {
                Some((r, c)) => format!("24 x 80 and {r} x {c}"),
                None => "24 x 80 only".to_string(),
            };
            format!("{} (model {} or {}; {space})", s.name(), s.model, s.resource_model())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_answers_to_both_spellings_of_its_model() {
        for s in &STATIONS {
            assert_eq!(lookup(s.devtype, s.model), Some(s), "{}: the Query Reply spelling", s.name());
            let rm = s.resource_model();
            assert_eq!(lookup(s.devtype, &rm), Some(s), "{}: the resource spelling {rm}", s.name());
            assert_eq!(rm.len(), 3, "{rm}");
        }
        assert_eq!(lookup("3477", "0FC"), Some(DEFAULT), "the built-in chassis's display unit");
        assert_eq!(lookup("3477", "FC "), Some(DEFAULT), "the Query Reply's blank-padded form");
        assert_eq!(lookup("3179", "002").map(|s| s.name()), Some("3179-2".to_string()));
        assert_eq!(lookup("3196", "0A1").map(|s| s.name()), Some("3196-A1".to_string()));
        assert_eq!(lookup("5251", "011").map(|s| s.name()), Some("5251-11".to_string()));
        assert_eq!(lookup("3476", "0EA").map(|s| s.name()), Some("3476-EA".to_string()));
    }

    /// The catalog as the resource table spells it: the default station first, the console
    /// `init` declares where it is, and the one station outside RFC 1205 last.
    #[test]
    fn the_catalog_is_nine_stations_with_the_default_first_and_the_3476_last() {
        assert_eq!(STATIONS.len(), 9);
        assert_eq!((DEFAULT.name(), DEFAULT.resource_model(), DEFAULT.alternate), ("3477-FC".to_string(), "0FC".to_string(), Some((27, 132))));
        assert_eq!(CONSOLE.name(), "3179-2");
        let rm: Vec<String> = STATIONS.iter().map(StationModel::resource_model).collect();
        assert_eq!(rm, ["0FC", "0FG", "002", "002", "0A1", "002", "001", "011", "0EA"], "right-aligned, zero-filled to 3");
        let last = &STATIONS[8];
        assert_eq!((last.name(), last.terminal_type(), last.alternate), ("3476-EA".to_string(), "IBM-3476-EA".to_string(), None));
    }

    #[test]
    fn a_stations_terminal_type_is_rfc_1205s_spelling_and_the_3476_follows_it() {
        let names: Vec<String> = STATIONS.iter().map(|s| s.terminal_type()).collect();
        assert_eq!(
            names,
            [
                "IBM-3477-FC", "IBM-3477-FG", "IBM-3180-2", "IBM-3179-2", "IBM-3196-A1",
                "IBM-5292-2", "IBM-5291-1", "IBM-5251-11", "IBM-3476-EA",
            ]
        );
    }

    #[test]
    fn a_type_and_model_are_one_key_and_a_stranger_is_none() {
        assert_eq!(lookup("3477", "002"), None, "3477 has no model 2");
        assert_eq!(lookup("3179", "0FC"), None, "3179 has no model FC");
        assert_eq!(lookup("5555", "B01"), None, "the DBCS stations are not modelled");
        assert_eq!(lookup("3477", ""), None);
    }

    #[test]
    fn the_catalog_is_the_rfc_1205_single_byte_list_and_the_3476_with_its_geometry() {
        let rows: Vec<(String, Option<(usize, usize)>)> =
            STATIONS.iter().map(|s| (s.name(), s.alternate)).collect();
        let wide = Some((27, 132));
        assert_eq!(
            rows,
            vec![
                ("3477-FC".to_string(), wide),
                ("3477-FG".to_string(), wide),
                ("3180-2".to_string(), wide),
                ("3179-2".to_string(), None),
                ("3196-A1".to_string(), None),
                ("5292-2".to_string(), None),
                ("5291-1".to_string(), None),
                ("5251-11".to_string(), None),
                ("3476-EA".to_string(), None),
            ]
        );
    }

    #[test]
    fn an_unknown_station_names_what_was_asked_and_lists_the_catalog() {
        let e = UnknownStation { devtype: "3479".into(), model: "0FC".into() }.to_string();
        assert!(e.contains("\"3479\"") && e.contains("\"0FC\""), "{e}");
        for s in &STATIONS {
            assert!(e.contains(&s.name()), "{e} does not list {}", s.name());
        }
        assert!(e.contains("3179-2 (model 2 or 002; 24 x 80 only)"), "{e}");
        assert!(e.contains("3477-FC (model FC or 0FC; 24 x 80 and 27 x 132)"), "{e}");
    }
}
