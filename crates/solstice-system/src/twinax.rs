//! The twinax devices on the workstation controller, as a chassis declares them.
//!
//! A twinax device is addressed as the system addresses it: its PORT on the workstation
//! controller (0..7) and its SWITCH SETTING, the address on that port's cable (0..6) -- "P.S",
//! the port number and switch setting a display device description shows.  0.0 is the system
//! console.
//!
//! The system is told each device by one Resource Scan Table entry under the workstation
//! controller.  It decodes the entry's key by the entry's unit-address width (entry+0x1c bit
//! 0x20) and format (entry+0x1d), in one of two consistent forms ([`Form::Bits16`],
//! [`Form::Bits32`]); which one follows from the controller's own key, whose child the device
//! must be.  Both supported releases decode a consistent entry to the same port and switch, and
//! activate the device on LU `7 x port + switch setting` (`solstice_iop::workstation`).  An
//! entry whose width and format disagree is decoded differently by each release: one by the
//! format, the other by the width.

use std::fmt;
use std::net::IpAddr;

use solstice_formats::toml::{Table, Value};

use crate::topology::{UnitKey, Width};

/// The workstation controller's twinax ports, and the switch settings (addresses) on one port.
pub const PORTS: u8 = 8;
pub const SWITCHES: u8 = 7;

/// The twinax printers a station may be, by device type: the models the system is told (as the
/// Resource Scan Table carries them).  The 3812 model 1, a page printer; the 5225 model 1, a
/// continuous-form line printer, which OS/400 V1R1's automatic configuration creates a device
/// for where it creates none for the 3812.
pub const PRINTERS: [(&str, &[&str]); 2] = [("3812", &["001"]), ("5225", &["001"])];

/// A twinax declaration the machine cannot carry.  Always names the station.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TwinaxError(pub String);

impl fmt::Display for TwinaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TwinaxError {}

fn err<T>(message: String) -> Result<T, TwinaxError> {
    Err(TwinaxError(message))
}

/// A value the way a refusal quotes what it was given.
fn shown(value: &Value) -> String {
    match value {
        Value::String(s) => format!("'{s}'"),
        Value::Integer(n) => n.to_string(),
        Value::Float(f) => format!("{f:?}"),
        Value::Boolean(true) => "True".to_string(),
        Value::Boolean(false) => "False".to_string(),
        Value::Datetime(d) => d.clone(),
        Value::Array(a) => format!("[{}]", a.iter().map(shown).collect::<Vec<_>>().join(", ")),
        Value::Table(t) => format!(
            "{{{}}}",
            t.iter().map(|(k, v)| format!("'{k}': {}", shown(v))).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// A run of digits as the number it is: no leading zeros.
fn decimal(digits: &str) -> &str {
    match digits.trim_start_matches('0') {
        "" => "0",
        number => number,
    }
}

/// A twinax device's address, "P.S": its port on the workstation controller (0..7) and its
/// switch setting on that port's cable (0..6).  Addresses order by port, then switch setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address {
    port: u8,
    switch: u8,
}

impl Address {
    /// The system console's.
    pub const CONSOLE: Address = Address { port: 0, switch: 0 };

    /// The address at `port`.`switch`; `None` past port 0..7 or switch setting 0..6.
    pub fn new(port: u64, switch: u64) -> Option<Address> {
        (port < u64::from(PORTS) && switch < u64::from(SWITCHES)).then_some(Address { port: port as u8, switch: switch as u8 })
    }

    /// The address the system reads from a device key in `form` ([`decode`]); `None` for a key
    /// whose port or switch setting is past a device's, or whose session is not 0.
    pub fn of_key(key: UnitKey, form: Form) -> Option<Address> {
        match decode(key, form) {
            (port, switch, 0) => Address::new(port.into(), switch.into()),
            _ => None,
        }
    }

    pub fn port(self) -> u8 {
        self.port
    }

    pub fn switch(self) -> u8 {
        self.switch
    }

    /// The LU number the system activates the device at this address on: `7 x port + switch
    /// setting`, at most 55.
    pub fn lu(self) -> Lu {
        Lu(7 * self.port + self.switch)
    }

    /// The device's key under the workstation controller keyed `controller`, in that
    /// controller's form.
    pub fn key(self, controller: UnitKey) -> UnitKey {
        let (port, switch) = (u32::from(self.port), u32::from(self.switch));
        UnitKey(if device_form(controller) == Some(Form::Bits32) {
            (controller.0 & 0xFF00_0000) | port << 16 | switch << 8
        } else {
            port << 24 | switch << 16
        })
    }
}

/// "P.S".
impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.port, self.switch)
    }
}

/// The address of a "P.S" text.
pub fn parse_address(text: &str) -> Result<Address, TwinaxError> {
    let t = text.trim();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    let (p, s) = match t.split_once('.') {
        Some((p, s)) if digits(p) && digits(s) => (p, s),
        _ => {
            return err(format!("twinax station '{text}': an address is \"port.switch\" (\"0.0\" is the console)"))
        }
    };
    // A number too long to hold is past every port and switch there is.
    let (port, switch) = (p.parse::<u64>().unwrap_or(u64::MAX), s.parse::<u64>().unwrap_or(u64::MAX));
    if port >= u64::from(PORTS) {
        return err(format!("twinax station {text}: port {} is not 0..{}", decimal(p), PORTS - 1));
    }
    if switch >= u64::from(SWITCHES) {
        return err(format!("twinax station {text}: switch setting {} is not 0..{}", decimal(s), SWITCHES - 1));
    }
    Ok(Address { port: port as u8, switch: switch as u8 })
}

/// A twinax device's LU number: the number the workstation controller activates its sessions
/// on, `7 x port + switch setting`.  0 is the system console's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lu(u8);

impl Lu {
    /// The system console's, 0.0's.
    pub const CONSOLE: Lu = Lu(0);
}

impl fmt::Display for Lu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// An LU number as the machine's workstation controller names a device.
impl From<u8> for Lu {
    fn from(n: u8) -> Lu {
        Lu(n)
    }
}

/// The LU number the machine's workstation controller takes.
impl From<Lu> for u8 {
    fn from(lu: Lu) -> u8 {
        lu.0
    }
}

impl solstice_formats::state::State for Lu {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.u8(self.0);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(Lu(r.u8()?))
    }
}

/// The port of the workstation controller's one station, the port the system names when it
/// sets the station up: every twinax device rides that station, whatever its [`Address`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StationPort(u16);

/// The station's port: 1, the one the controller populates.
pub const STATION_PORT: StationPort = StationPort(1);

impl fmt::Display for StationPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// A station port as the machine's workstation controller reports one.
impl From<u16> for StationPort {
    fn from(n: u16) -> StationPort {
        StationPort(n)
    }
}

/// The station port the machine's workstation controller takes.
impl From<StationPort> for u16 {
    fn from(port: StationPort) -> u16 {
        port.0
    }
}

/// The two consistent forms of a workstation device's unit address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// The address is the key's first 16 bits -- port = key byte 0, switch = byte 1; the
    /// controller is K0 FF 00 00.
    Bits16,
    /// The whole key -- port = byte 1, switch = byte 2, session = byte 3, byte 0 the
    /// controller's; the controller is K0 FF FF FF and the IOP FF FF FF FF.  A real IOP sends
    /// this form (entry+0x1c/+0x1d = a0 40).
    Bits32,
}

impl Form {
    /// (unit-address format, address width), as the entry carries them.
    pub fn entry(self) -> (u8, Width) {
        match self {
            Form::Bits16 => (1, Width::Bits16),
            Form::Bits32 => (2, Width::Bits32),
        }
    }
}

/// The form the devices under the workstation controller keyed `controller` take:
/// [`Form::Bits32`] under K0 FF FF FF, [`Form::Bits16`] under K0 FF 00 00 (the system finds a
/// device's parent by that arithmetic).  `None` for a controller key of neither shape.
pub fn device_form(controller: UnitKey) -> Option<Form> {
    match controller.0 & 0x00FF_FFFF {
        0x00FF_FFFF => Some(Form::Bits32),
        0x00FF_0000 => Some(Form::Bits16),
        _ => None,
    }
}

/// (port, switch setting, session) the system reads from a device key in `form`, whatever the
/// key: a refusal quotes them as they are ([`Address::of_key`] is the address they make).
pub fn decode(key: UnitKey, form: Form) -> (u8, u8, u8) {
    let key = key.0;
    let (port, switch, session) = match form {
        Form::Bits32 => ((key >> 16) & 0x3F, (key >> 8) & 0xF, key & 0xF),
        Form::Bits16 => ((key >> 24) & 0x3F, (key >> 16) & 0xF, (key >> 24) >> 6),
    };
    (port as u8, switch as u8, session as u8)
}

/// (type, model) of a device as the file spells it: "3477-FC", "3179-2" -- the terminal type
/// without its "IBM-" prefix, the model as the station reports it (no leading zero).
pub fn parse_device(text: &str) -> Result<(String, String), TwinaxError> {
    let t = text.trim();
    let alnum = |s: &str| s.bytes().all(|c| c.is_ascii_digit() || c.is_ascii_uppercase());
    match t.split_once('-') {
        Some((ty, model)) if ty.len() == 4 && alnum(ty) && (1..=3).contains(&model.len()) && alnum(model) && !model.starts_with('0') => {
            Ok((ty.to_string(), model.to_string()))
        }
        _ => err(format!(
            "device '{text}': a device is \"<type>-<model>\" as its terminal type spells it without the IBM- prefix, in \
             capitals and with no leading zero, e.g. \"3477-FC\" or \"3179-2\""
        )),
    }
}

/// A station's model as the Resource Scan Table carries it: right-aligned, zero-filled to three
/// characters (FC -> 0FC, 2 -> 002).
pub fn resource_model(model: &str) -> String {
    format!("{:0>3}", model.to_uppercase())
}

/// Where a display's TN5250 listener binds: the machine's listen addresses, and a TCP port
/// (0: any free one) on each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub addresses: Vec<IpAddr>,
    pub port: u16,
}

impl fmt::Display for Endpoint {
    /// `127.0.0.1:2323`, `[::1]:2323`; each address, comma-separated.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let each: Vec<String> = self.addresses.iter().map(|a| std::net::SocketAddr::new(*a, self.port).to_string()).collect();
        f.write_str(&each.join(", "))
    }
}

/// One twinax device: where it is, what it is, and where its TN5250 client connects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Station {
    pub address: Address,
    pub ccin: String,
    pub model: String,
    /// A display's TN5250 listener: the TCP port, on each of the machine's listen addresses
    /// (`[listen] addresses`); `None` for a printer.
    pub listen_port: Option<u16>,
    /// A printer's output folder (relative to the chassis file); `None` = a display.
    pub output: Option<String>,
    /// A display whose TN5250 client does TEXT ASSIST, the 5250 text (word-processing) data
    /// stream OfficeVision/400's editor uses: the station takes the text structured fields and
    /// arms the editor's Read Text Screen for the client to answer.  Off, the station rejects
    /// Read Text Screen and the editor ends with "Internal error occurred."
    pub text_assist: bool,
}

impl Station {
    /// A display at `address`, served on the TCP port `listen`.
    pub fn display(address: Address, ccin: &str, model: &str, listen: u16) -> Station {
        Station { address, ccin: ccin.to_string(), model: model.to_string(), listen_port: Some(listen), output: None, text_assist: false }
    }

    /// A printer at `address`, its jobs into `output`.
    pub fn printer_at(address: Address, ccin: &str, model: &str, output: &str) -> Station {
        Station { address, ccin: ccin.to_string(), model: model.to_string(), listen_port: None, output: Some(output.to_string()), text_assist: false }
    }

    pub fn printer(&self) -> bool {
        self.output.is_some()
    }

    /// "P.S".
    pub fn name(&self) -> String {
        self.address.to_string()
    }

    pub fn lu(&self) -> Lu {
        self.address.lu()
    }

    pub fn console(&self) -> bool {
        self.address == Address::CONSOLE
    }

    /// The device as the file spells it: `3477-FC`.
    pub fn device(&self) -> String {
        let model = self.model.trim_start_matches('0');
        format!("{}-{}", self.ccin, if model.is_empty() { "0" } else { model })
    }

    pub fn key(&self, controller: UnitKey) -> UnitKey {
        self.address.key(controller)
    }

    /// Where the listener binds, on each of the machine's listen `addresses`, when there is one.
    pub fn endpoint(&self, addresses: &[IpAddr]) -> Option<Endpoint> {
        Some(Endpoint { addresses: addresses.to_vec(), port: self.listen_port? })
    }

    pub fn describe(&self, addresses: &[IpAddr]) -> String {
        if let Some(output) = &self.output {
            return format!("{} printer {} (LU {})  jobs into {output}", self.name(), self.device(), self.lu());
        }
        let at = match self.endpoint(addresses) {
            Some(end) => format!("  tn5250 {end}"),
            None => "  no listener".to_string(),
        };
        format!("{} {} (LU {}){at}", self.name(), self.device(), self.lu())
    }
}

/// The keys a table may carry, refused by name otherwise; the required ones, refused when
/// absent.
fn keys(where_: &str, row: &Table, allowed: &[&str], required: &[&str]) -> Result<(), TwinaxError> {
    let mut bad: Vec<&str> = row.keys().filter(|k| !allowed.contains(k)).collect();
    bad.sort_unstable();
    if !bad.is_empty() {
        return err(format!("{where_}: unknown key {} (keys: {})", bad.join(", "), allowed.join(", ")));
    }
    let missing: Vec<&str> = required.iter().copied().filter(|k| !row.contains_key(k)).collect();
    if !missing.is_empty() {
        return err(format!("{where_}: {} required", missing.join(" and ")));
    }
    Ok(())
}

fn device_of(where_: &str, row: &Table) -> Result<(String, String), TwinaxError> {
    match row.get("device") {
        Some(Value::String(s)) => parse_device(s).map(|(ty, model)| (ty, resource_model(&model))).map_err(|e| TwinaxError(format!("{where_}: {e}"))),
        Some(other) => err(format!("{where_}: device = {}: want text (\"3477-FC\")", shown(other))),
        None => err(format!("{where_}: device required")),
    }
}

/// The printers a device type is, as "TYPE-MODEL" texts.
fn printer_names() -> Vec<String> {
    PRINTERS.iter().flat_map(|(ty, models)| models.iter().map(move |m| format!("{ty}-{}", m.trim_start_matches('0')))).collect()
}

/// A display from its `[station."P.S"]` table: `device` and `port`, both required, and
/// `text_assist` (true or false, default false).
pub fn station_from_table(name: &str, row: &Value) -> Result<Station, TwinaxError> {
    let where_ = format!("[station.\"{name}\"]");
    let address = parse_address(name)?;
    let Value::Table(row) = row else { return err(format!("{where_} must be a table (device, port)")) };
    keys(&where_, row, &["device", "port", "text_assist"], &["device", "port"])?;
    let (ccin, model) = device_of(&where_, row)?;
    if PRINTERS.iter().any(|(ty, _)| *ty == ccin) {
        return err(format!("{where_}: {ccin} is a printer -- declare it as [printer.\"{name}\"]"));
    }
    let listen = match row.get("port") {
        Some(Value::Integer(n)) => match u16::try_from(*n) {
            Ok(p) if p >= 1 => p,
            _ => return err(format!("{where_}: port {n} is not a TCP port (1..65535)")),
        },
        Some(other) => return err(format!("{where_}: port = {}: want a TCP port (1..65535)", shown(other))),
        None => unreachable!("required"),
    };
    let text_assist = match row.get("text_assist") {
        None => false,
        Some(Value::Boolean(b)) => *b,
        Some(other) => return err(format!("{where_}: text_assist = {}: want true or false", shown(other))),
    };
    Ok(Station { address, ccin, model, listen_port: Some(listen), output: None, text_assist })
}

/// A printer from its `[printer."P.S"]` table: `device` and `output`, both required.
pub fn printer_from_table(name: &str, row: &Value) -> Result<Station, TwinaxError> {
    let where_ = format!("[printer.\"{name}\"]");
    let address = parse_address(name)?;
    let Value::Table(row) = row else { return err(format!("{where_} must be a table (device, output)")) };
    keys(&where_, row, &["device", "output"], &["device", "output"])?;
    let (ccin, model) = device_of(&where_, row)?;
    let Some((_, models)) = PRINTERS.iter().find(|(ty, _)| *ty == ccin) else {
        return err(format!(
            "{where_}: {ccin}-{} is a display (printers: {}) -- declare it as [station.\"{name}\"]",
            model.trim_start_matches('0'),
            printer_names().join(", ")
        ));
    };
    if !models.contains(&model.as_str()) {
        return err(format!("{where_}: printer {ccin} model {model}: the {ccin} is declared as model {}", models.join(" or ")));
    }
    if address == Address::CONSOLE {
        return err(format!("{where_}: 0.0 is the system console, a display"));
    }
    let output = match row.get("output") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(other) => return err(format!("{where_}: output = {}: a folder (relative to the chassis file)", shown(other))),
        None => unreachable!("required"),
    };
    Ok(Station { address, ccin, model, listen_port: None, output: Some(output), text_assist: false })
}


/// Refuse a station list the machine cannot carry: two stations at one address, two listeners
/// on one port (every listener binds every listen address) or one on the control socket's
/// `control_port`, two printers writing into one folder.  A list without 0.0 is a machine with
/// no console on the cable, which is a declaration like any other.
pub fn check_stations(stations: &[Station], control_port: u16) -> Result<(), TwinaxError> {
    let what = |s: &Station| format!("[{}.\"{}\"]", if s.printer() { "printer" } else { "station" }, s.name());
    let mut outs: Vec<(&str, String)> = Vec::new();
    for s in stations {
        if let Some(output) = &s.output {
            if let Some((_, other)) = outs.iter().find(|(o, _)| o == output) {
                return err(format!("{} output \"{output}\": station {other} writes its jobs there", what(s)));
            }
            outs.push((output, s.name()));
        }
    }
    let mut seen: Vec<String> = Vec::new();
    let mut ports: Vec<(u16, String)> = Vec::new();
    for s in stations {
        let name = s.name();
        if seen.contains(&name) {
            return err(format!("station {name} is declared twice -- one device at each address"));
        }
        seen.push(name.clone());
        let Some(port) = s.listen_port else { continue };
        if port == control_port {
            return err(format!("{} port {port}: the control socket's port ([listen] control_port)", what(s)));
        }
        if let Some((_, other)) = ports.iter().find(|(p, _)| *p == port) {
            return err(format!("{} port {port}: station {other} already listens on it", what(s)));
        }
        ports.push((port, name));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_formats::toml;

    /// The stations and printers of a file's text, in the file's order.
    fn stations(text: &str) -> Result<Vec<Station>, TwinaxError> {
        let doc = toml::parse(text).unwrap();
        let mut out = Vec::new();
        for (name, row) in doc.table("station").map(|t| t.iter().collect::<Vec<_>>()).unwrap_or_default() {
            out.push(station_from_table(name, row)?);
        }
        for (name, row) in doc.table("printer").map(|t| t.iter().collect::<Vec<_>>()).unwrap_or_default() {
            out.push(printer_from_table(name, row)?);
        }
        Ok(out)
    }

    #[test]
    fn an_address_is_a_port_and_a_switch_setting() {
        assert_eq!(parse_address(" 0.0 "), Ok(Address::CONSOLE));
        assert_eq!(parse_address("7.6"), Ok(Address { port: 7, switch: 6 }));
        assert_eq!(parse_address("1.2").map(Address::lu), Ok(Lu(9)));
        assert_eq!((Address::new(7, 6), Address::new(8, 0), Address::new(0, 7)), (Some(Address { port: 7, switch: 6 }), None, None));
        assert_eq!(Address::new(1, 2).unwrap().to_string(), "1.2");
        assert!(Address::new(0, 6) < Address::new(1, 0) && Address::new(1, 0) < Address::new(1, 1));
        for (text, part) in [
            ("8.0", "twinax station 8.0: port 8 is not 0..7"),
            ("0.7", "twinax station 0.7: switch setting 7 is not 0..6"),
            ("console", "twinax station 'console': an address is \"port.switch\""),
            ("1", "an address is"),
            ("1.2.3", "an address is"),
            ("-1.0", "an address is"),
            ("99999999999999999999999.0", "port 99999999999999999999999 is not 0..7"),
        ] {
            assert!(parse_address(text).unwrap_err().0.contains(part), "{text}: {:?}", parse_address(text));
        }
    }

    #[test]
    fn a_device_key_follows_the_controllers_form() {
        assert_eq!(device_form(UnitKey(0x01FF_FFFF)), Some(Form::Bits32));
        assert_eq!(device_form(UnitKey(0x01FF_0000)), Some(Form::Bits16));
        assert_eq!(device_form(UnitKey(0x0100_0000)), None);
        assert_eq!((Form::Bits16.entry(), Form::Bits32.entry()), ((1, Width::Bits16), (2, Width::Bits32)));
        for (port, switch) in [(0, 0), (1, 0), (3, 5), (7, 6)] {
            let at = Address::new(port, switch).unwrap();
            let wide = at.key(UnitKey(0x01FF_FFFF));
            assert_eq!(wide, UnitKey(0x0100_0000 | (port as u32) << 16 | (switch as u32) << 8));
            assert_eq!(decode(wide, Form::Bits32), (port as u8, switch as u8, 0));
            assert_eq!(Address::of_key(wide, Form::Bits32), Some(at));
            let narrow = at.key(UnitKey(0x01FF_0000));
            assert_eq!(decode(narrow, Form::Bits16), (port as u8, switch as u8, 0));
            assert_eq!(Address::of_key(narrow, Form::Bits16), Some(at));
        }
        // a key past a device's port, switch setting or session is no address
        assert_eq!(Address::of_key(UnitKey(0x0800_0000), Form::Bits16), None);
        assert_eq!(Address::of_key(UnitKey(0x0007_0000), Form::Bits16), None);
        assert_eq!(Address::of_key(UnitKey(0x4000_0000), Form::Bits16), None);
        assert_eq!(Address::of_key(UnitKey(0x0100_0001), Form::Bits32), None);
        let s = Station::display(Address::new(1, 2).unwrap(), "3477", "0FC", 2324);
        assert_eq!((s.key(UnitKey(0x02FF_FFFF)), s.lu(), s.name().as_str(), s.console()), (UnitKey(0x0201_0200), Lu(9), "1.2", false));
    }

    #[test]
    fn a_device_is_spelled_one_way() {
        assert_eq!(parse_device("3477-FC").unwrap(), ("3477".to_string(), "FC".to_string()));
        assert_eq!(parse_device(" 3179-2 ").unwrap(), ("3179".to_string(), "2".to_string()));
        for bad in ["3477", "347-FC", "3477-", "3477-FCXX", "IBM-3477-FC", "IBM-3477", "34 77-FC", "3477-0FC", "3477-fc", "3196-a1"] {
            assert!(parse_device(bad).unwrap_err().0.starts_with(&format!("device '{bad}': a device is")), "{bad}");
        }
        assert_eq!((resource_model("FC"), resource_model("2"), resource_model("a1b")), ("0FC".into(), "002".into(), "A1B".into()));
        assert_eq!(Station::display(Address::CONSOLE, "3179", "002", 2323).device(), "3179-2");
        assert_eq!(Station::display(Address::CONSOLE, "5251", "000", 2323).device(), "5251-0");
    }

    #[test]
    fn stations_and_printers_are_read_from_their_tables() {
        let got = stations(
            "[station.\"0.0\"]\ndevice = \"3477-FC\"\nport = 2323\n\
             [station.\"1.1\"]\ndevice = \"3196-A1\"\nport = 2325\n\
             [printer.\"3.1\"]\ndevice = \"3812-1\"\noutput = \"printers/3.1\"\n",
        )
        .unwrap();
        let here = [IpAddr::from([127, 0, 0, 1])];
        let described: Vec<String> = got.iter().map(|s| s.describe(&here)).collect();
        assert_eq!(
            described,
            [
                "0.0 3477-FC (LU 0)  tn5250 127.0.0.1:2323",
                "1.1 3196-A1 (LU 8)  tn5250 127.0.0.1:2325",
                "3.1 printer 3812-1 (LU 22)  jobs into printers/3.1",
            ]
        );
        assert_eq!(got[0].model, "0FC");
        assert!(got[2].printer() && !got[0].printer());
        assert!(!got[0].text_assist, "Text Assist is off unless the table says so");
        let ta = stations("[station.\"0.0\"]\ndevice = \"3179-2\"\nport = 2323\ntext_assist = true\n").unwrap();
        assert!(ta[0].text_assist);
        assert_eq!(check_stations(&got, 0), Ok(()));
        let both = [IpAddr::from([127, 0, 0, 1]), "::1".parse().unwrap()];
        assert_eq!(got[0].describe(&both), "0.0 3477-FC (LU 0)  tn5250 127.0.0.1:2323, [::1]:2323");
    }

    #[test]
    fn a_table_the_machine_cannot_carry_names_its_station() {
        for (text, want) in [
            ("[station]\n\"0.0\" = 5\n", "[station.\"0.0\"] must be a table (device, port)"),
            ("[station.\"0.0\"]\ndevice = \"3477-FC\"\nport = 1\nlisten = 2\n", "[station.\"0.0\"]: unknown key listen (keys: device, port, text_assist)"),
            ("[station.\"0.0\"]\ndevice = \"3477-FC\"\nport = 1\ntext_assist = 1\n", "[station.\"0.0\"]: text_assist = 1: want true or false"),
            ("[station.\"0.0\"]\nport = 2323\n", "[station.\"0.0\"]: device required"),
            ("[station.\"0.0\"]\ndevice = \"3477-FC\"\n", "[station.\"0.0\"]: port required"),
            ("[station.\"1.0\"]\ndevice = \"3812-1\"\nport = 9100\n", "[station.\"1.0\"]: 3812 is a printer -- declare it as [printer.\"1.0\"]"),
            ("[printer.\"1.0\"]\ndevice = \"3812-2\"\noutput = \"p\"\n", "[printer.\"1.0\"]: printer 3812 model 002: the 3812 is declared as model 001"),
            ("[printer.\"1.0\"]\ndevice = \"3812-1\"\n", "[printer.\"1.0\"]: output required"),
            ("[printer.\"0.0\"]\ndevice = \"3812-1\"\noutput = \"p\"\n", "[printer.\"0.0\"]: 0.0 is the system console, a display"),
            ("[printer.\"1.0\"]\ndevice = \"3812-1\"\noutput = \" \"\n", "[printer.\"1.0\"]: output = ' ': a folder (relative to the chassis file)"),
            ("[printer.\"1.0\"]\ndevice = \"3477-FC\"\noutput = \"x\"\n", "[printer.\"1.0\"]: 3477-FC is a display (printers: 3812-1, 5225-1) -- declare it as [station.\"1.0\"]"),
            ("[station.\"1.0\"]\ndevice = \"3477-FC\"\nport = true\n", "[station.\"1.0\"]: port = True: want a TCP port (1..65535)"),
            ("[station.\"1.0\"]\ndevice = \"3477-FC\"\nport = 0\n", "[station.\"1.0\"]: port 0 is not a TCP port (1..65535)"),
            ("[station.\"1.0\"]\ndevice = \"3477-FC\"\nport = 70000\n", "[station.\"1.0\"]: port 70000 is not a TCP port (1..65535)"),
            ("[station.\"9.0\"]\ndevice = \"3477-FC\"\nport = 1\n", "twinax station 9.0: port 9 is not 0..7"),
        ] {
            assert_eq!(stations(text).unwrap_err().0, want, "{text}");
        }
    }

    #[test]
    fn a_station_list_has_one_owner_of_each_address_port_and_folder() {
        let at = |port, switch, listen| Station::display(Address::new(port, switch).unwrap(), "3477", "0FC", listen);
        let refused = |list: &[Station], control: u16| check_stations(list, control).unwrap_err().0;
        assert_eq!(check_stations(&[at(1, 0, 2324)], 0), Ok(()), "no console on the cable is a machine too");
        assert_eq!(refused(&[at(0, 0, 2323), at(1, 0, 2324), at(1, 0, 2325)], 0), "station 1.0 is declared twice -- one device at each address");
        assert_eq!(refused(&[at(0, 0, 2323), at(1, 0, 2323)], 0), "[station.\"1.0\"] port 2323: station 0.0 already listens on it");
        assert_eq!(refused(&[at(0, 0, 2323)], 2323), "[station.\"0.0\"] port 2323: the control socket's port ([listen] control_port)");
        let printer = |switch| Station::printer_at(Address::new(2, switch).unwrap(), "3812", "001", "printers/x");
        assert_eq!(
            refused(&[at(0, 0, 2323), printer(0), printer(1)], 0),
            "[printer.\"2.1\"] output \"printers/x\": station 2.0 writes its jobs there"
        );
    }
}
