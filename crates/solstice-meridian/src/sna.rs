//! A path information unit (format 2 header, request header, request unit) in a few words, for a
//! log or a status screen: `session 01.02 BIND`, `session 01.02 +RSP(BIND)`, `session 02.01 Attach
//! SNADS (21F0F0F2)`, `session 02.01 data, middle of a chain, 512 B`.  Reference: SNA Formats (GA27-3136), chapters 2-5.

/// The unit in words, and whether it is worth a line of its own (a chain's middle units are not).
pub fn label(piu: &[u8]) -> (String, bool) {
    let [th0, _, daf, oaf, _, _, rh0, rh1, rh2, ru @ ..] = piu else {
        return (format!("{} bytes, no format 2 header", piu.len()), true);
    };
    if th0 >> 4 != 2 {
        return (
            format!("format {} header, {} bytes", th0 >> 4, piu.len()),
            true,
        );
    }
    let (p, s) = session(*oaf, *daf);
    let who = format!(
        "session {p:02x}.{s:02x}{}",
        if th0 & 0x01 != 0 { " (expedited)" } else { "" }
    );
    let category = rh0 >> 5 & 3;
    let mut flags = Vec::new();
    if rh2 & 0x80 != 0 {
        flags.push("begin bracket");
    }
    if rh2 & 0x40 != 0 {
        flags.push("end bracket");
    }
    if rh2 & 0x20 != 0 {
        flags.push("change direction");
    }
    if rh0 & 0x80 == 0 && rh1 & 0x01 != 0 {
        flags.push("PI");
    }
    let flags = if flags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", flags.join(", "))
    };
    // a response
    if rh0 & 0x80 != 0 {
        if *rh0 == 0x83 && rh1 & 0x01 != 0 && ru.len() == 3 {
            return (
                format!(
                    "{who} IPM: pacing window {}",
                    u16::from_be_bytes([ru[1], ru[2]]) & 0x7FFF
                ),
                true,
            );
        }
        if rh1 & 0x10 != 0 {
            let sense: String = ru.iter().take(4).map(|b| format!("{b:02X}")).collect();
            let what = ru
                .get(4)
                .map_or(String::new(), |c| format!("({})", request(category, *c)));
            return (format!("{who} -RSP{what} sense {sense}{flags}"), true);
        }
        let what = match ru.first() {
            Some(c) if category != 0 => format!("({})", request(category, *c)),
            _ => String::new(),
        };
        return (format!("{who} +RSP{what}{flags}"), true);
    }
    match category {
        3 | 2 => {
            let Some(c) = ru.first() else {
                return (format!("{who} empty request"), true);
            };
            let mut s = format!("{who} {}", request(category, *c));
            if category == 3 && *c == 0x32 {
                s += &ru
                    .get(1)
                    .map_or(String::new(), |t| format!(" type {t:02X}"));
            }
            if category == 2 && *c == 0x04 && ru.len() >= 3 {
                s += &format!(" {:02X}{:02X}", ru[1], ru[2]);
            }
            (s + &flags, true)
        }
        1 => (
            format!(
                "{who} network control {}",
                ru.first().map_or("--".into(), |c| format!("{c:02X}"))
            ),
            true,
        ),
        _ => {
            if rh0 & 0x08 != 0 && ru.len() >= 2 {
                match ru[1] & 0x7F {
                    5 => {
                        let n = usize::from(*ru.get(9).unwrap_or(&0));
                        let tp: String = ru
                            .get(10..10 + n)
                            .unwrap_or(&[])
                            .iter()
                            .map(|b| format!("{b:02X}"))
                            .collect();
                        let name = match tp.as_str() {
                            "06F1" => "CNOS ",
                            "21F0F0F2" => "SNADS ",
                            _ => "",
                        };
                        return (format!("{who} Attach {name}({tp}){flags}"), true);
                    }
                    7 => {
                        let sense: String = ru
                            .get(2..6)
                            .unwrap_or(&[])
                            .iter()
                            .map(|b| format!("{b:02X}"))
                            .collect();
                        return (format!("{who} FMH-7 error, sense {sense}{flags}"), true);
                    }
                    t => return (format!("{who} FMH-{t}{flags}"), true),
                }
            }
            let at = match (rh0 & 0x02 != 0, rh0 & 0x01 != 0) {
                (true, true) => "only in its chain",
                (true, false) => "first of a chain",
                (false, true) => "last of a chain",
                (false, false) => "middle of a chain",
            };
            (
                format!("{who} data, {at}, {} B{flags}", ru.len()),
                rh0 & 0x03 != 0 || !flags.is_empty(),
            )
        }
    }
}

/// Whether the unit begins or ends a chain of data: (begins, ends, bytes of data).
pub fn chain(piu: &[u8]) -> Option<(bool, bool, usize)> {
    let [th0, _, _, _, _, _, rh0, ..] = piu else {
        return None;
    };
    // a FID2 unit: 6 bytes of TH and 3 of RH before the RU (a shorter one is not a request)
    (th0 >> 4 == 2 && rh0 & 0xE8 == 0 && piu.len() >= 9)
        .then(|| (rh0 & 0x02 != 0, rh0 & 0x01 != 0, piu.len() - 9))
}

/// A request's code in its name (session control, 3; data flow control, 2).
fn request(category: u8, code: u8) -> String {
    let name = match (category, code) {
        (3, 0x31) => "BIND",
        (3, 0x32) => "UNBIND",
        (3, 0xA0) => "SDT",
        (3, 0xA1) => "CLEAR",
        (3, 0xA2) => "STSN",
        (3, 0xA3) => "RQR",
        (3, 0xD0) => "CRV",
        (2, 0x04) => "LUSTAT",
        (2, 0x05) => "RTR",
        (2, 0x70) => "BIS",
        (2, 0x71) => "SBI",
        (2, 0x80) => "QEC",
        (2, 0x81) => "QC",
        (2, 0x82) => "RELQ",
        (2, 0x83) => "CANCEL",
        (2, 0x84) => "CHASE",
        (2, 0xC0) => "SHUTD",
        (2, 0xC1) => "SHUTC",
        (2, 0xC2) => "RSHUTD",
        (2, 0xC8) => "BID",
        (2, 0xC9) => "SIGNAL",
        _ => return format!("{code:02X}"),
    };
    name.into()
}

/// What the timings need of a unit: its session (in one order whichever way it goes), and
/// whether it is a request asking for pacing (PI), a pacing message (IPM), a BIND or the response
/// to one.
pub struct Header {
    pub session: (u8, u8),
    pub pi_request: bool,
    pub ipm: bool,
    pub bind: bool,
    pub bind_response: bool,
}

pub fn header(piu: &[u8]) -> Option<Header> {
    let [th0, _, daf, oaf, _, _, rh0, rh1, _, ru @ ..] = piu else {
        return None;
    };
    if th0 >> 4 != 2 {
        return None;
    }
    let session = session(*oaf, *daf);
    let response = rh0 & 0x80 != 0;
    let sc = rh0 >> 5 & 3 == 3;
    Some(Header {
        session,
        pi_request: !response && rh1 & 0x01 != 0,
        ipm: *rh0 == 0x83 && rh1 & 0x01 != 0 && ru.len() == 3,
        bind: !response && sc && ru.first() == Some(&0x31),
        bind_response: response && sc && rh1 & 0x10 == 0 && ru.first() == Some(&0x31),
    })
}

/// A session by its two local addresses, the lower first: the same whichever way a unit goes.
/// (The header's ODAI bit should tell the two ends apart; the stations here leave it 0 both
/// ways, so the order of the addresses is taken instead.)
fn session(oaf: u8, daf: u8) -> (u8, u8) {
    (oaf.min(daf), oaf.max(daf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit_shorter_than_its_headers_is_no_chain() {
        assert_eq!(chain(&[0x2C, 0, 0, 1, 0, 1, 0x03, 0x80]), None);
        assert_eq!(chain(&[0x2C, 0, 0, 1, 0, 1, 0x03, 0x80, 0x00, 7]), Some((true, true, 1)));
    }
}
