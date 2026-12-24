//! The System/38's communications lines, as an `s38` machine declares them:
//! `[communications_line."OU"]`, a line of the communications IOC at transmit OU `OU` (hex, as
//! CPF's CRTLIND names the line's port in LINNBR: 20 to 27; the line's receive OU is eight
//! above).  A declared line is one the VMC can vary on (`solstice_machine_impi::s38_comm`).
//! Without `line` nothing is at its far end and every poll goes unanswered; with
//! `line = "udp ADDRESS:PORT [PEER:PORT]"` the line is carried on the serial pseudowire to its
//! far end (another machine's line, Meridian, an SDLC station), as `[mfiop] line` carries the
//! 6152's; with `line = "meridian"` it goes to Meridian in the machine's own run (`[meridian]`).

use std::fmt;

use solstice_formats::toml::Value;
use solstice_machine_impi::s38_comm::TRANSMIT_OUS;

/// The protocol a line's adapter frames for: SDLC, the only one modelled.
pub const SDLC: &str = "sdlc";

/// A declared line: its transmit OU, and its far end if it has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub ou: u8,
    pub far: Option<crate::config::LineEnd>,
}

impl Line {
    /// The table's key, the transmit OU in hex.
    pub fn name(&self) -> String {
        format!("{:02X}", self.ou)
    }
}

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SDLC line at OU {:02X}", self.ou)
    }
}

/// A line from its table: the key its transmit OU, `protocol` `"sdlc"` when absent, `line` its
/// far end (`""` or absent: none).
pub fn from_table(name: &str, row: &Value) -> Result<Line, String> {
    let at = format!("[communications_line.\"{name}\"]");
    let ou = u8::from_str_radix(name.trim(), 16)
        .ok()
        .filter(|o| TRANSMIT_OUS.contains(o))
        .ok_or_else(|| format!("{at}: {name} is not a communications line's transmit OU ({:02X} to {:02X})", TRANSMIT_OUS.start(), TRANSMIT_OUS.end()))?;
    let Value::Table(row) = row else { return Err(format!("{at} must be a table (protocol, line)")) };
    if let Some(k) = row.keys().find(|k| *k != "protocol" && *k != "line") {
        return Err(format!("{at}: unknown key {k} (keys: protocol, line)"));
    }
    let far = match row.get("line") {
        None => None,
        Some(Value::String(t)) => far_end(t).map_err(|e| format!("{at}: {e}"))?,
        Some(other) => return Err(format!("{at}: line = {other:?}: want \"\", \"udp ADDRESS:PORT [PEER:PORT]\" or \"meridian\"")),
    };
    match row.get("protocol") {
        None => {}
        Some(Value::String(p)) if p.eq_ignore_ascii_case(SDLC) => {}
        Some(other) => return Err(format!("{at}: protocol = {other:?}: want \"{SDLC}\"")),
    }
    Ok(Line { ou, far })
}

/// `line` read: "" is no far end, "udp ADDRESS:PORT [PEER:PORT]" an end of the serial
/// pseudowire over UDP.
pub fn far_end(text: &str) -> Result<Option<crate::config::LineEnd>, String> {
    use crate::config::{LineEnd, MfiopLine, MERIDIAN_LINE};
    let wrong = || format!("line = {text:?}: \"\" (nothing at the far end), \"udp ADDRESS:PORT [PEER:PORT]\", e.g. \"udp 127.0.0.1:24101 127.0.0.1:24102\", or \"meridian\" (Meridian in this run, [meridian])");
    let mut words = text.split_whitespace();
    let addr = |a: &str| a.parse::<std::net::SocketAddr>().map_err(|_| wrong());
    match (words.next(), words.next(), words.next()) {
        (None, ..) => Ok(None),
        (Some(MERIDIAN_LINE), None, _) => Ok(Some(LineEnd::Meridian)),
        (Some("udp"), Some(a), peer) if words.next().is_none() => Ok(Some(LineEnd::Udp(MfiopLine { local: addr(a)?, peer: peer.map(addr).transpose()? }))),
        _ => Err(wrong()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> Value {
        Value::Table(solstice_formats::toml::parse(text).unwrap())
    }

    #[test]
    fn a_line_is_named_by_its_transmit_ou() {
        let t = table("protocol = \"sdlc\"\n");
        assert_eq!(from_table("22", &t), Ok(Line { ou: 0x22, far: None }));
        assert_eq!(from_table("22", &table("")), Ok(Line { ou: 0x22, far: None }), "sdlc when absent");
        assert_eq!(Line { ou: 0x22, far: None }.name(), "22");
        assert!(from_table("28", &t).unwrap_err().contains("not a communications line's transmit OU (20 to 27)"), "a receive OU");
        assert!(from_table("30", &t).unwrap_err().contains("not a communications line's transmit OU"));
        assert!(from_table("22", &table("protocol = \"bsc\"\n")).unwrap_err().contains("want \"sdlc\""));
        assert!(from_table("22", &table("peer = \"x\"\n")).unwrap_err().contains("unknown key peer"));
    }

    #[test]
    fn a_line_with_a_far_end_names_it() {
        let far = |text: &str| from_table("22", &table(text));
        let both = far("line = \"udp 127.0.0.1:24101 127.0.0.1:24102\"\n").unwrap().far.and_then(crate::config::LineEnd::udp).unwrap();
        assert_eq!((both.local, both.peer), ("127.0.0.1:24101".parse().unwrap(), Some("127.0.0.1:24102".parse().unwrap())));
        assert_eq!(far("line = \"udp 0.0.0.0:24101\"\n").unwrap().far.and_then(crate::config::LineEnd::udp).unwrap().peer, None, "answers whoever sends");
        assert_eq!(far("line = \"meridian\"\n").unwrap().far, Some(crate::config::LineEnd::Meridian), "Meridian in this run");
        assert_eq!(far("line = \"\"\n").unwrap().far, None, "empty: nothing at the far end");
        assert!(far("line = \"tcp 127.0.0.1:1\"\n").unwrap_err().contains("udp ADDRESS:PORT"));
        assert!(far("line = 5\n").unwrap_err().contains("want"));
    }
}
