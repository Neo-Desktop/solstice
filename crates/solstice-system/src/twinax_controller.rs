//! A 2661 twinax workstation controller that runs its own code, as an A02 or F02 machine
//! (`image = "cisc-v3r2-tape"`) declares it: `[twinax_controller."C"]`, the card in bus card
//! position `C`, and `[twinax_station."C.P.A"]`, a display on its cable at port `P`, address `A`,
//! served to a terminal on its own TCP port.
//!
//! The card is not the built-in workstation function, which answers the system's 5250 data
//! stream itself: the system loads the controller's own code (load A0300000) into it at the IPL,
//! and that code drives the displays frame by frame over the cable
//! (`solstice_machine_impi::twinax_card`).  Its displays are therefore not TN5250 stations: each
//! one is drawn on a plain terminal (telnet, or any terminal that speaks xterm), and the
//! terminal's keys reach the display as its keyboard's scan codes (`crate::rawterm`).
//!
//! Card position 2 is the built-in workstation function's: a controller declared there takes its
//! place, and its display at port 0 address 0 is the system console.  Any other position (3..15)
//! is a card of its own beside the built-in function, which keeps the console.

use std::fmt;
use std::net::IpAddr;

use solstice_devices::twinax_printer;
use solstice_devices::twinax_station::{self, TwinaxModel};
use solstice_formats::toml::Value;

use crate::twinax::Endpoint;

/// The display a station is when its table names none: the 3179 model 2, a color display.
pub const DEFAULT_DEVICE: (&str, &str) = ("3179", "2");
/// The card position of the built-in workstation function: a controller declared there takes
/// its place.
pub const BUILT_IN_POSITION: u8 = 2;
/// The card positions a controller may be declared in (1 is the MFIOP's).
pub const POSITIONS: std::ops::RangeInclusive<u8> = 2..=15;
/// The cable's ports and the addresses on each.
pub const PORTS: u8 = 8;
pub const ADDRESSES: u8 = 7;

/// How the terminal's keys are read: the keymaps that ship with the program, or a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keymap {
    /// `keymaps/mac.toml`: the 5250 keys a laptop lacks on Option.
    Mac,
    /// `keymaps/pc.toml`: a full PC keyboard, the 5250 keys on Alt.
    Pc,
    /// A keymap file, relative to the chassis file.
    File(String),
}

impl Keymap {
    pub fn name(&self) -> &str {
        match self {
            Keymap::Mac => "mac",
            Keymap::Pc => "pc",
            Keymap::File(f) => f,
        }
    }

    /// "mac", "pc", or a file.
    pub fn of(text: &str) -> Keymap {
        match text {
            "mac" => Keymap::Mac,
            "pc" => Keymap::Pc,
            f => Keymap::File(f.to_string()),
        }
    }
}

/// One declared controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Controller {
    /// The bus card position, 2..15.
    pub position: u8,
    /// How its displays' terminals' keys are read.
    pub keymap: Keymap,
}

impl Controller {
    /// "3".
    pub fn name(&self) -> String {
        self.position.to_string()
    }

    /// In the built-in workstation function's place (its display 0.0 the console).
    pub fn replaces_built_in(&self) -> bool {
        self.position == BUILT_IN_POSITION
    }
}

impl fmt::Display for Controller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the 2661 at card position {}", self.position)
    }
}

/// A controller from its table, `[twinax_controller."C"]`: `keymap` ("mac" when absent, "pc",
/// or a file).
pub fn controller_from_table(name: &str, row: &Value) -> Result<Controller, String> {
    let at = format!("[twinax_controller.\"{name}\"]");
    let position = name.trim().parse::<u8>().ok().filter(|c| POSITIONS.contains(c)).ok_or_else(|| {
        format!("{at}: {name} is not a card position for it ({}..{}; 1 is the MFIOP's)", POSITIONS.start(), POSITIONS.end())
    })?;
    let Value::Table(row) = row else { return Err(format!("{at} must be a table (keymap)")) };
    if let Some(k) = row.keys().find(|k| *k != "keymap") {
        return Err(format!("{at}: unknown key {k} (keys: keymap)"));
    }
    let keymap = match row.get("keymap") {
        None => Keymap::Mac,
        Some(Value::String(k)) if !k.is_empty() => Keymap::of(k),
        Some(other) => return Err(format!("{at}: keymap = {other:?}: want \"mac\", \"pc\" or a keymap file")),
    };
    Ok(Controller { position, keymap })
}

/// What a station on the cable is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Display(&'static TwinaxModel),
    Printer(&'static twinax_printer::TwinaxPrinterModel),
}

/// One declared station on a controller's cable: a display, or a printer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Station {
    /// Its controller's card position.
    pub position: u8,
    /// The cable port, 0..7, and the station address on it, 0..6.
    pub port: u8,
    pub address: u8,
    pub model: Device,
    /// The TCP port a display's terminal listener binds, on each [listen] address; a printer has
    /// none (0): its jobs go to `printers/C.P.A` in the machine's directory.
    pub listen_port: u16,
    /// `link = "twinax"`: the display is another program's (an emulated terminal with its own
    /// firmware), which connects to the port and takes the cable's frames (TWX1,
    /// `solstice_wsc::remote`).  No terminal listener is opened, and `model` is not used.
    pub link: bool,
}

impl Station {
    /// "3.0.1".
    pub fn name(&self) -> String {
        format!("{}.{}.{}", self.position, self.port, self.address)
    }

    /// `3179-2`.
    pub fn device(&self) -> String {
        match self.model {
            Device::Display(m) => m.station.name(),
            Device::Printer(m) => m.name(),
        }
    }

    /// The display's model; `None` for a printer.
    pub fn display(&self) -> Option<&'static TwinaxModel> {
        match self.model {
            Device::Display(m) => Some(m),
            Device::Printer(_) => None,
        }
    }

    /// The printer's model; `None` for a display.
    pub fn printer(&self) -> Option<&'static twinax_printer::TwinaxPrinterModel> {
        match self.model {
            Device::Printer(m) => Some(m),
            Device::Display(_) => None,
        }
    }

    /// The console: port 0 address 0 of the controller in the built-in function's place.
    pub fn console(&self) -> bool {
        self.position == BUILT_IN_POSITION && self.port == 0 && self.address == 0
    }

    pub fn endpoint(&self, addresses: &[IpAddr]) -> Endpoint {
        Endpoint { addresses: addresses.to_vec(), port: self.listen_port }
    }
}

impl fmt::Display for Station {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name(), self.device())
    }
}

/// The card position, port and address of a key "C.P.A"; why not, naming it.
pub fn parse_key(name: &str) -> Result<(u8, u8, u8), String> {
    let at = format!("[twinax_station.\"{name}\"]");
    let parts: Vec<&str> = name.trim().split('.').collect();
    let [c, p, a] = parts.as_slice() else {
        return Err(format!("{at}: a station is \"C.P.A\": its controller's card position, the cable port and the station address (\"3.0.0\")"));
    };
    let c = c.parse::<u8>().ok().filter(|c| POSITIONS.contains(c)).ok_or_else(|| format!("{at}: card position {c} is not {}..{}", POSITIONS.start(), POSITIONS.end()))?;
    let p = p.parse::<u8>().ok().filter(|p| *p < PORTS).ok_or_else(|| format!("{at}: port {p} is not 0..{}", PORTS - 1))?;
    let a = a.parse::<u8>().ok().filter(|a| *a < ADDRESSES).ok_or_else(|| format!("{at}: address {a} is not 0..{}", ADDRESSES - 1))?;
    Ok((c, p, a))
}

/// A station from its table: `device` (a twinax display the machine models, `3179-2` when
/// absent) and `port`, required.
pub fn station_from_table(name: &str, row: &Value) -> Result<Station, String> {
    let at = format!("[twinax_station.\"{name}\"]");
    let (position, port, address) = parse_key(name)?;
    let Value::Table(row) = row else { return Err(format!("{at} must be a table (device, port)")) };
    if let Some(k) = row.keys().find(|k| !["device", "port", "link"].contains(k)) {
        return Err(format!("{at}: unknown key {k} (keys: device, port, link)"));
    }
    let link = match row.get("link") {
        None => false,
        Some(Value::String(l)) if l == "twinax" => true,
        Some(other) => return Err(format!("{at}: link = {other:?}: want \"twinax\" (the display is another program's, at the cable)")),
    };
    let model = match row.get("device") {
        None => Device::Display(twinax_station::lookup(DEFAULT_DEVICE.0, DEFAULT_DEVICE.1).expect("the default display is modelled")),
        Some(Value::String(d)) => {
            let (c, m) = d.split_once('-').unwrap_or((d.as_str(), ""));
            match (twinax_station::lookup(c, m), twinax_printer::lookup(c, m)) {
                (Some(display), _) => Device::Display(display),
                (None, Some(printer)) => Device::Printer(printer),
                (None, None) => return Err(format!("{at}: device {d:?} is not a twinax display the machine models ({}), nor a printer ({})", known_displays(), known_printers())),
            }
        }
        Some(other) => return Err(format!("{at}: device = {other:?}: want \"TYPE-MODEL\" (\"3196-A1\")")),
    };
    let listen_port = match row.get("port") {
        Some(_) if matches!(model, Device::Printer(_)) => return Err(format!("{at}: a printer has no port (its jobs go to printers/{name} in the machine's directory)")),
        None if matches!(model, Device::Printer(_)) => 0,
        Some(Value::Integer(n)) => u16::try_from(*n).ok().filter(|p| *p >= 1).ok_or_else(|| format!("{at}: port {n} is not a TCP port (1..65535)"))?,
        Some(other) => return Err(format!("{at}: port = {other:?}: want a TCP port (1..65535)")),
        None => return Err(format!("{at}: port is required (its terminal listener's TCP port)")),
    };
    if link && !matches!(model, Device::Display(_)) {
        return Err(format!("{at}: link = \"twinax\" is for a display; this station is a printer"));
    }
    Ok(Station { position, port, address, model, listen_port, link })
}

fn known_printers() -> String {
    twinax_printer::TWINAX_PRINTERS.iter().map(|m| m.name()).collect::<Vec<_>>().join(", ")
}

fn known_displays() -> String {
    twinax_station::TWINAX_STATIONS.iter().map(|m| m.station.name()).collect::<Vec<_>>().join(", ")
}

/// The stations' rules against the controllers: one controller per card position, each station on
/// a declared controller, one station per port and address, and a controller with at least one
/// station.  Why not, naming the table.
pub fn check(controllers: &[Controller], stations: &[Station]) -> Result<(), String> {
    for c in controllers {
        if !stations.iter().any(|s| s.position == c.position && s.display().is_some()) {
            return Err(format!("[twinax_controller.\"{}\"]: no display on its cable -- declare [twinax_station.\"{}.0.0\"]", c.name(), c.name()));
        }
    }
    for (i, s) in stations.iter().enumerate() {
        let at = format!("[twinax_station.\"{}\"]", s.name());
        if !controllers.iter().any(|c| c.position == s.position) {
            return Err(format!("{at}: no twinax controller at card position {} -- declare [twinax_controller.\"{}\"]", s.position, s.position));
        }
        if stations[..i].iter().any(|o| (o.position, o.port, o.address) == (s.position, s.port, s.address)) {
            return Err(format!("{at}: declared twice"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_formats::toml;

    fn one(text: &str) -> Result<Station, String> {
        let doc = toml::parse(text).unwrap();
        let t = doc.table("twinax_station").unwrap();
        let (name, row) = t.iter().next().unwrap();
        station_from_table(name, row)
    }

    fn controller(text: &str) -> Result<Controller, String> {
        let doc = toml::parse(text).unwrap();
        let t = doc.table("twinax_controller").unwrap();
        let (name, row) = t.iter().next().unwrap();
        controller_from_table(name, row)
    }

    #[test]
    fn a_controller_sits_in_a_card_position_with_a_keymap() {
        assert_eq!(controller("[twinax_controller.\"3\"]\n").unwrap(), Controller { position: 3, keymap: Keymap::Mac });
        assert_eq!(controller("[twinax_controller.\"2\"]\nkeymap = \"pc\"\n").unwrap().keymap, Keymap::Pc);
        assert!(controller("[twinax_controller.\"2\"]\n").unwrap().replaces_built_in());
        assert_eq!(controller("[twinax_controller.\"4\"]\nkeymap = \"keys.toml\"\n").unwrap().keymap, Keymap::File("keys.toml".into()));
        assert!(controller("[twinax_controller.\"1\"]\n").unwrap_err().contains("1 is the MFIOP's"));
        assert!(controller("[twinax_controller.\"16\"]\n").unwrap_err().contains("not a card position"));
        assert!(controller("[twinax_controller.\"3\"]\nports = 2\n").unwrap_err().contains("unknown key ports"));
    }

    #[test]
    fn a_station_is_a_display_at_a_port_and_address_with_a_listener() {
        let s = one("[twinax_station.\"3.0.1\"]\nport = 5271\n").unwrap();
        assert_eq!((s.name(), s.device(), s.listen_port, s.console()), ("3.0.1".into(), "3179-2".into(), 5271, false));
        assert!(one("[twinax_station.\"2.0.0\"]\nport = 5270\n").unwrap().console());
        assert!(one("[twinax_station.\"3.0.0\"]\ndevice = \"9999-1\"\nport = 5270\n").unwrap_err().contains("not a twinax display"));
        assert!(one("[twinax_station.\"3.0.0\"]\n").unwrap_err().contains("port is required"));
        assert!(one("[twinax_station.\"3.8.0\"]\nport = 5270\n").unwrap_err().contains("port 8 is not 0..7"));
        assert!(one("[twinax_station.\"3.0.7\"]\nport = 5270\n").unwrap_err().contains("address 7 is not 0..6"));
        assert!(one("[twinax_station.\"3.0\"]\nport = 5270\n").unwrap_err().contains("\"C.P.A\""));
    }

    #[test]
    fn stations_need_their_controller_and_a_controller_needs_a_station() {
        let c = Controller { position: 3, keymap: Keymap::Mac };
        let s = |position, address| Station { position, port: 0, address, model: Device::Display(twinax_station::lookup("3196", "A1").unwrap()), link: false, listen_port: 5270 + u16::from(address) };
        assert_eq!(check(std::slice::from_ref(&c), &[s(3, 0), s(3, 1)]), Ok(()));
        assert!(check(std::slice::from_ref(&c), &[]).unwrap_err().contains("no display on its cable"));
        assert!(check(std::slice::from_ref(&c), &[s(3, 0), s(4, 0)]).unwrap_err().contains("no twinax controller at card position 4"));
        assert!(check(&[c], &[s(3, 0), s(3, 0)]).unwrap_err().contains("declared twice"));
    }
}
