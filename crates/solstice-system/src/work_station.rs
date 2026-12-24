//! The System/38's work station controllers and their locally attached display stations, as an
//! `s38` machine declares them, after the AS/400's workstation controller and twinax stations
//! (`twinax`): `[work_station_controller."OU"]`, a WSCE or WSC at transmit OU `OU` (hex, as CPF
//! names the controller's OU: 30, 32, 70, 72, B0, B2, F0, F2), and `[work_station."OU-UU"]`, a
//! display on that controller at unit address `UU`, served to a TN5250 client on its own TCP
//! port, or a twinax printer there, its jobs written to a folder.  A station is addressed as the system addresses it: the IOM names a station by its
//! unit address (decimal, 00..31: the xx of the device description's WSCADR(xxyyzz)), as
//! OS/400 names a twinax device by its port and switch setting
//! (`solstice_machine_impi::s38_wsc`).

use std::fmt;
use std::net::IpAddr;

use solstice_formats::toml::Value;
use solstice_machine_impi::s38_wsc::{StationKey, TRANSMIT_OUS, UNITS};

use crate::twinax::Endpoint;

/// The display a work station is when its table names none: the 5251 model 11.
pub const DEFAULT_DEVICE: (&str, &str) = ("5251", "11");

/// The work station controller `init --model S38` declares: a WSCE at transmit OU X'30', the
/// first controller's (GC21-7775-7: CPF's QWSCE1 at CTLADR(0030)).
pub const DEFAULT_CONTROLLER: Controller = Controller { ou: 0x30, kind: Kind::Wsce };
/// The display stations `init --model S38` declares on it: [`DEFAULT_STATIONS`] 3179 model 2s
/// (which CPF Release 8 configures, GC21-7775-7) at unit addresses 00 up -- WSCADR(000000),
/// WSCADR(010000), ... -- their TN5250 listeners on [`DEFAULT_STATION_PORT`] up.
pub const DEFAULT_DISPLAY: (&str, &str) = ("3179", "2");
/// How many of them.
pub const DEFAULT_STATIONS: u8 = 4;
/// The TCP port of the first default display station's listener (unit address 00): the one after
/// the console's 2323; unit address UU listens on this + UU.
pub const DEFAULT_STATION_PORT: u16 = 2324;
/// The twinax printers a work station may be, by device type (the SCS printers CPF drives over a
/// work station controller; GA21-9293, GC21-7775-7).  A printer station takes SCS, not a 5250 data
/// stream, and has no TN5250 listener: its jobs go to a folder.  The model is not checked -- the
/// data stream is the same for every model, and CPF's device description sets the real type.
pub const PRINTERS: [&str; 8] = ["5256", "5224", "5225", "5219", "4214", "4224", "4234", "3812"];

/// The basic WSC's 960-character displays (12 x 80): the 5251 model 1 and the 5252 Dual Display
/// Station, which attach to a WSC only (GC21-7775-7 1-4: "the 5251 Model 1 and the 5252 cannot be
/// attached to the work station controller-extended"; CPF refuses them on a WSCE, reason 1304).
/// They are no rows of the display catalog: the display a client sees is
/// [`PRESENTED_960`], the 1920-character station whose rows 1-12 CPF's 12-line data stream fills
/// (RFC 1205 names no 960-character terminal type).  A 5252 is two of them: its primary at an
/// even switch setting, its secondary at the next, each a unit address and a client of its own.
pub const DISPLAYS_960: [(&str, &str); 2] = [("5251", "1"), ("5252", "1")];
/// The catalog display a 960-character station is shown as.
pub const PRESENTED_960: (&str, &str) = ("5251", "11");
/// The transmit OUs a basic WSC can be at (CPF's WSC1..4); a WSCE also takes the four between
/// (WSCE5..8 at X'32', X'72', X'B2', X'F2'; CPF2630).
pub const WSC_OUS: [u8; 4] = [0x30, 0x70, 0xB0, 0xF0];

/// The most work station controllers a System/38 takes (GA21-9293: up to four WSCs and WSCEs).
pub const MAX_CONTROLLERS: usize = 4;

/// The two controllers: how many display stations each one serves (GA21-9293).  The machine
/// configuration record says which one the VMC drives: MCR Update's "IOC RAM Installed" -- N for
/// the basic WSC, whose microcode is in ROS, Y for the WSCE, whose IOC the vary-on loads -- and
/// its device type, which CPF's autoconfiguration names the control unit by (*WSC or *WSCE).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The basic work station controller: 20 stations, unit addresses 00..19; the only one that
    /// takes the 960-character displays ([`DISPLAYS_960`]).
    Wsc,
    /// The work station controller-extended: 32 stations, 00..31.
    Wsce,
}

impl Kind {
    pub fn stations(self) -> u8 {
        match self {
            Kind::Wsc => 20,
            Kind::Wsce => UNITS,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Wsc => "WSC",
            Kind::Wsce => "WSCE",
        }
    }
}

/// One declared work station controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Controller {
    /// The transmit OU (the receive OU is the next).
    pub ou: u8,
    pub kind: Kind,
}

impl Controller {
    /// "30".
    pub fn name(&self) -> String {
        format!("{:02X}", self.ou)
    }
}

impl fmt::Display for Controller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at OU {:02X}", self.kind.name(), self.ou)
    }
}

/// The transmit OU of a controller's key "OU"; why not, naming it.
pub fn parse_controller_key(name: &str) -> Result<u8, String> {
    u8::from_str_radix(name.trim(), 16).ok().filter(|o| TRANSMIT_OUS.contains(o)).ok_or_else(|| {
        format!(
            "[work_station_controller.\"{name}\"]: {name} is not a work station controller's transmit OU ({})",
            TRANSMIT_OUS.iter().map(|o| format!("{o:02X}")).collect::<Vec<_>>().join(", ")
        )
    })
}

/// A controller from its table: `type`, `WSCE` when absent, or `WSC`.
pub fn controller_from_table(name: &str, row: &Value) -> Result<Controller, String> {
    let at = format!("[work_station_controller.\"{name}\"]");
    let ou = parse_controller_key(name)?;
    let Value::Table(row) = row else { return Err(format!("{at} must be a table (type)")) };
    if let Some(k) = row.keys().find(|k| *k != "type") {
        return Err(format!("{at}: unknown key {k} (keys: type)"));
    }
    let kind = match row.get("type") {
        None => Kind::Wsce,
        Some(Value::String(t)) if t.eq_ignore_ascii_case("WSCE") => Kind::Wsce,
        Some(Value::String(t)) if t.eq_ignore_ascii_case("WSC") => Kind::Wsc,
        Some(other) => return Err(format!("{at}: type = {other:?}: want \"WSCE\" (32 stations) or \"WSC\" (20)")),
    };
    Ok(Controller { ou, kind })
}

/// The stations' rules against the controllers: each station on a declared controller, at a
/// unit address that controller has; at most [`MAX_CONTROLLERS`].  Why not, naming the table.
pub fn check(controllers: &[Controller], stations: &[WorkStation]) -> Result<(), String> {
    if controllers.len() > MAX_CONTROLLERS {
        return Err(format!("[work_station_controller]: {} controllers declared; a System/38 takes at most {MAX_CONTROLLERS}", controllers.len()));
    }
    if let Some(c) = controllers.iter().find(|c| c.kind == Kind::Wsc && !WSC_OUS.contains(&c.ou)) {
        return Err(format!(
            "[work_station_controller.\"{}\"]: a basic WSC is at OU 30, 70, B0 or F0 (WSC1..4); OU {:02X} takes a WSCE only",
            c.name(),
            c.ou
        ));
    }
    for w in stations {
        let at = format!("[work_station.\"{}\"]", w.name());
        let Some(c) = controllers.iter().find(|c| c.ou == w.ou) else {
            return Err(format!("{at}: no work station controller at OU {:02X} -- declare [work_station_controller.\"{:02X}\"]", w.ou, w.ou));
        };
        if w.unit >= c.kind.stations() {
            return Err(format!("{at}: unit address {} is past the {c}'s stations (00..{:02})", w.unit, c.kind.stations() - 1));
        }
        if w.is_960() && c.kind != Kind::Wsc {
            return Err(format!("{at}: a {} attaches to a basic WSC only, and the controller at OU {:02X} is a {} -- declare it type = \"WSC\" (--work-station-controller {:02X}=WSC)", w.device(), c.ou, c.kind.name(), c.ou));
        }
    }
    Ok(())
}

/// One declared work station.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkStation {
    /// The controller's transmit OU.
    pub ou: u8,
    /// The unit address, 0..31.
    pub unit: u8,
    pub ccin: String,
    pub model: String,
    /// The TCP port of its TN5250 listener, on each [listen] address.  A printer has none (0): it
    /// takes SCS, not a client.
    pub port: u16,
    /// A printer's output folder (relative to the chassis file), where its jobs go; `None` for a
    /// display.
    pub output: Option<String>,
}

impl WorkStation {
    /// The display stations `init --model S38` declares: [`DEFAULT_STATIONS`] of
    /// [`DEFAULT_DISPLAY`] on [`DEFAULT_CONTROLLER`] at unit addresses 00 up, each listening on
    /// [`DEFAULT_STATION_PORT`] + its unit address.
    pub fn s38_defaults() -> Vec<WorkStation> {
        let (ccin, model) = DEFAULT_DISPLAY;
        (0..DEFAULT_STATIONS)
            .map(|unit| WorkStation { ou: DEFAULT_CONTROLLER.ou, unit, ccin: ccin.to_string(), model: model.to_string(), port: DEFAULT_STATION_PORT + u16::from(unit), output: None })
            .collect()
    }

    /// "30-05".
    pub fn name(&self) -> String {
        format!("{:02X}-{:02}", self.ou, self.unit)
    }

    pub fn key(&self) -> StationKey {
        (self.ou, self.unit)
    }

    /// `5251-11`.
    pub fn device(&self) -> String {
        format!("{}-{}", self.ccin, self.model)
    }

    /// Whether the station is one of the basic WSC's 960-character displays ([`DISPLAYS_960`]).
    pub fn is_960(&self) -> bool {
        !self.printer() && DISPLAYS_960.iter().any(|(c, m)| *c == self.ccin && *m == self.model)
    }

    /// The catalog display the station is shown to its client as: its own row, or for a
    /// 960-character display [`PRESENTED_960`].  `None` for a printer, or a display no row has.
    pub fn presented(&self) -> Option<&'static solstice_devices::stations::StationModel> {
        if self.printer() {
            return None;
        }
        let (c, m) = if self.is_960() { PRESENTED_960 } else { (self.ccin.as_str(), self.model.as_str()) };
        solstice_devices::stations::lookup(c, m)
    }

    /// Whether the station is a twinax printer (it takes SCS and writes its jobs to a folder)
    /// rather than a display.
    pub fn printer(&self) -> bool {
        self.output.is_some()
    }

    pub fn endpoint(&self, addresses: &[IpAddr]) -> Endpoint {
        Endpoint { addresses: addresses.to_vec(), port: self.port }
    }
}

impl fmt::Display for WorkStation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name(), self.device())
    }
}

/// The controller's transmit OU and the unit address of a key "OU-UU"; why not, naming it.
pub fn parse_key(name: &str) -> Result<StationKey, String> {
    let at = format!("[work_station.\"{name}\"]");
    let Some((ou, unit)) = name.trim().split_once('-') else {
        return Err(format!("{at}: a work station is \"OU-UU\": its controller's transmit OU in hex and its unit address in decimal (\"30-05\")"));
    };
    let ou = u8::from_str_radix(ou, 16).ok().filter(|o| TRANSMIT_OUS.contains(o)).ok_or_else(|| {
        format!("{at}: {ou} is not a work station controller's transmit OU ({})", TRANSMIT_OUS.iter().map(|o| format!("{o:02X}")).collect::<Vec<_>>().join(", "))
    })?;
    let unit = unit.parse::<u8>().ok().filter(|u| *u < UNITS).ok_or_else(|| format!("{at}: unit address {unit} is not 0..{}", UNITS - 1))?;
    Ok((ou, unit))
}

/// A work station from its table.  A display takes `device` (a display the stations table knows,
/// `5251-11` when absent) and `port`; a printer takes `device` (a twinax printer, [`PRINTERS`])
/// and `output` (its jobs folder) and no `port`.  The `output` key is what makes it a printer.
pub fn from_table(name: &str, row: &Value) -> Result<WorkStation, String> {
    let at = format!("[work_station.\"{name}\"]");
    let (ou, unit) = parse_key(name)?;
    let Value::Table(row) = row else { return Err(format!("{at} must be a table (device, port; or device, output for a printer)")) };
    if let Some(k) = row.keys().find(|k| !["device", "port", "output"].contains(k)) {
        return Err(format!("{at}: unknown key {k} (keys: device, port; or device, output for a printer)"));
    }
    let device = match row.get("device") {
        None => None,
        Some(Value::String(d)) => Some(d.split_once('-').map_or((d.clone(), String::new()), |(c, m)| (c.to_string(), m.to_string()))),
        Some(other) => return Err(format!("{at}: device = {other:?}: want \"TYPE-MODEL\" (\"5251-11\", or a printer \"5256-1\")")),
    };
    // a printer is marked by its output folder; a display has none
    let output = match row.get("output") {
        None => None,
        Some(Value::String(o)) if !o.trim().is_empty() => Some(o.clone()),
        Some(other) => return Err(format!("{at}: output = {other:?}: want a folder for the printer's jobs")),
    };
    if output.is_some() {
        let (ccin, model) = device.ok_or_else(|| format!("{at}: a printer needs a device ({})", PRINTERS.join(", ")))?;
        if !PRINTERS.contains(&ccin.as_str()) {
            return Err(format!("{at}: device {ccin:?} is not a twinax printer (printers: {})", PRINTERS.join(", ")));
        }
        if row.contains_key("port") {
            return Err(format!("{at}: a printer takes no port (it has no TN5250 listener); it takes output"));
        }
        return Ok(WorkStation { ou, unit, ccin, model, port: 0, output });
    }
    let (ccin, model) = match device {
        None => (DEFAULT_DEVICE.0.to_string(), DEFAULT_DEVICE.1.to_string()),
        Some((c, m)) => {
            if PRINTERS.contains(&c.as_str()) {
                return Err(format!("{at}: device {c:?} is a twinax printer -- give it an output folder (output = \"...\") to declare it a printer"));
            }
            if solstice_devices::stations::lookup(&c, &m).is_none() && !DISPLAYS_960.iter().any(|(dc, dm)| *dc == c && *dm == m) {
                let mut known: Vec<String> = solstice_devices::stations::STATIONS.iter().map(|s| s.name()).collect();
                known.extend(DISPLAYS_960.iter().map(|(c, m)| format!("{c}-{m} (on a WSC)")));
                return Err(format!("{at}: device \"{c}-{m}\" is not a display the machine presents ({})", known.join(", ")));
            }
            (c, m)
        }
    };
    let port = match row.get("port") {
        Some(Value::Integer(n)) => u16::try_from(*n).ok().filter(|p| *p >= 1).ok_or_else(|| format!("{at}: port {n} is not a TCP port (1..65535)"))?,
        Some(other) => return Err(format!("{at}: port = {other:?}: want a TCP port (1..65535)")),
        None => return Err(format!("{at}: port is required (its TN5250 listener's TCP port)")),
    };
    Ok(WorkStation { ou, unit, ccin, model, port, output: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_formats::toml;

    fn one(text: &str) -> Result<WorkStation, String> {
        let doc = toml::parse(text).unwrap();
        let t = doc.table("work_station").unwrap();
        let (name, row) = t.iter().next().unwrap();
        from_table(name, row)
    }

    fn controller(text: &str) -> Result<Controller, String> {
        let doc = toml::parse(text).unwrap();
        let t = doc.table("work_station_controller").unwrap();
        let (name, row) = t.iter().next().unwrap();
        controller_from_table(name, row)
    }

    #[test]
    fn a_controller_is_a_wsce_or_a_wsc() {
        assert_eq!(controller("[work_station_controller.\"30\"]\n").unwrap(), Controller { ou: 0x30, kind: Kind::Wsce });
        assert_eq!(controller("[work_station_controller.\"70\"]\ntype = \"WSC\"\n").unwrap().kind.stations(), 20);
        assert!(controller("[work_station_controller.\"31\"]\n").unwrap_err().contains("not a work station controller's transmit OU"), "a receive OU");
        assert!(controller("[work_station_controller.\"30\"]\ntype = \"5251\"\n").unwrap_err().contains("want \"WSCE\""));
        assert!(controller("[work_station_controller.\"30\"]\nport = 2401\n").unwrap_err().contains("unknown key port"));
    }

    #[test]
    fn a_station_needs_its_controller_and_a_unit_it_has() {
        let wsce = Controller { ou: 0x30, kind: Kind::Wsce };
        let wsc = Controller { ou: 0x70, kind: Kind::Wsc };
        let at = |ou, unit| WorkStation { ou, unit, ccin: "5251".into(), model: "11".into(), port: 2401, output: None };
        assert_eq!(check(&[wsce.clone(), wsc.clone()], &[at(0x30, 31), at(0x70, 19)]), Ok(()));
        assert!(check(&[wsce], &[at(0x32, 0)]).unwrap_err().contains("no work station controller at OU 32"));
        assert!(check(&[wsc], &[at(0x70, 20)]).unwrap_err().contains("unit address 20 is past the WSC at OU 70's stations (00..19)"));
        let five: Vec<Controller> = [0x30, 0x32, 0x70, 0x72, 0xB0].iter().map(|&ou| Controller { ou, kind: Kind::Wsce }).collect();
        assert!(check(&five, &[]).unwrap_err().contains("5 controllers declared; a System/38 takes at most 4"));
    }

    #[test]
    fn the_960_character_displays_attach_to_a_basic_wsc_only() {
        let five = one("[work_station.\"70-04\"]\ndevice = \"5252-1\"\nport = 2404\n").unwrap();
        assert!(five.is_960());
        assert_eq!(five.presented().map(|m| m.name()), Some("5251-11".to_string()), "shown as the 5251-11");
        let one_ = one("[work_station.\"70-05\"]\ndevice = \"5251-1\"\nport = 2405\n").unwrap();
        assert!(one_.is_960());
        let eleven = one("[work_station.\"70-06\"]\ndevice = \"5251-11\"\nport = 2406\n").unwrap();
        assert!(!eleven.is_960());
        assert_eq!(eleven.presented().map(|m| m.name()), Some("5251-11".to_string()));
        let wsc = Controller { ou: 0x70, kind: Kind::Wsc };
        assert_eq!(check(std::slice::from_ref(&wsc), &[five.clone(), one_.clone(), eleven.clone()]), Ok(()));
        let wsce = Controller { ou: 0x70, kind: Kind::Wsce };
        assert!(check(&[wsce], &[five]).unwrap_err().contains("a 5252-1 attaches to a basic WSC only, and the controller at OU 70 is a WSCE"));
        // a WSC is at WSC1..4's OUs only
        assert!(check(&[Controller { ou: 0x32, kind: Kind::Wsc }], &[]).unwrap_err().contains("OU 32 takes a WSCE only"));
        assert_eq!(check(&[Controller { ou: 0x32, kind: Kind::Wsce }, wsc], &[]), Ok(()));
        // still no other display outside the catalog
        assert!(one("[work_station.\"70-05\"]\ndevice = \"5251-2\"\nport = 2405\n").unwrap_err().contains("5252-1 (on a WSC)"));
    }

    #[test]
    fn a_key_is_the_controllers_ou_and_the_unit_address() {
        assert_eq!(parse_key("30-05"), Ok((0x30, 5)));
        assert_eq!(parse_key("b2-31"), Ok((0xB2, 31)));
        assert!(parse_key("31-00").unwrap_err().contains("not a work station controller's transmit OU"), "a receive OU");
        assert!(parse_key("30-32").unwrap_err().contains("unit address 32 is not 0..31"));
        assert!(parse_key("3005").unwrap_err().contains("\"OU-UU\""));
    }

    #[test]
    fn a_station_takes_a_display_and_a_port() {
        let w = one("[work_station.\"30-05\"]\nport = 2324\n").unwrap();
        assert_eq!((w.name(), w.device(), w.port), ("30-05".to_string(), "5251-11".to_string(), 2324));
        let w = one("[work_station.\"32-01\"]\ndevice = \"5292-2\"\nport = 2325\n").unwrap();
        assert_eq!((w.key(), w.device()), ((0x32, 1), "5292-2".to_string()));
        assert!(one("[work_station.\"30-05\"]\ndevice = \"9999-1\"\nport = 2324\n").unwrap_err().contains("not a display"));
        assert!(one("[work_station.\"30-05\"]\ndevice = \"5251-11\"\n").unwrap_err().contains("port is required"));
        assert!(one("[work_station.\"30-05\"]\nport = 2324\nmodel = 1\n").unwrap_err().contains("unknown key model"));
    }

    #[test]
    fn a_printer_takes_a_twinax_printer_and_an_output_folder() {
        let w = one("[work_station.\"30-05\"]\ndevice = \"5256-1\"\noutput = \"printers/prt05\"\n").unwrap();
        assert!(w.printer());
        assert_eq!((w.name(), w.device(), w.output.as_deref()), ("30-05".to_string(), "5256-1".to_string(), Some("printers/prt05")));
        // a printer needs a printer device
        assert!(one("[work_station.\"30-05\"]\ndevice = \"5251-11\"\noutput = \"p\"\n").unwrap_err().contains("not a twinax printer"));
        // a printer device given as a display (no output) is refused with a hint
        assert!(one("[work_station.\"30-05\"]\ndevice = \"5256-1\"\nport = 2324\n").unwrap_err().contains("is a twinax printer"));
        // a printer takes no port
        assert!(one("[work_station.\"30-05\"]\ndevice = \"5256-1\"\noutput = \"p\"\nport = 2324\n").unwrap_err().contains("takes no port"));
    }
}
