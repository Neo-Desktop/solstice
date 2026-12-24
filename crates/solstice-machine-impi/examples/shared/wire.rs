//! The Ethernet wire of a station program: a TAP interface of the host that exists already,
//! and a station's address as it is written.

use solstice_host::net::{tap, EthernetPort};
use std::sync::Arc;

/// `02:00:00:00:00:01` (or without the colons) as an address.
pub fn mac(text: &str) -> Option<[u8; 6]> {
    let digits: String = text.chars().filter(|c| !matches!(c, ':' | '-')).collect();
    let n = u64::from_str_radix(&digits, 16).ok().filter(|_| digits.len() == 12)?;
    n.to_be_bytes()[2..].try_into().ok()
}

pub fn written(mac: &[u8; 6]) -> String {
    mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// The port of the host's TAP interface `name`.
pub fn open(name: &str) -> Result<Box<dyn EthernetPort>, String> {
    let mut tap = tap::open(name, false, None).map_err(|e| e.to_string())?;
    match tap.port(Arc::new(|| {})) {
        Some(Ok(port)) => Ok(port),
        Some(Err(e)) => Err(format!("tap {name}: {e}")),
        None => Err(format!("tap {name}: no descriptor")),
    }
}
