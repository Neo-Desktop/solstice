//! The declared machine: the system unit and the units on its SPD bus, as one table.
//!
//! The system owns the declaration table (what the machine is); the bus crates own the wire
//! format (how a unit's [`Unit::resource`] becomes the 32 bytes of a Resource Scan Table entry,
//! and the cp037 encoder that refuses a character it cannot encode).  The fields cross that
//! seam typed, through the bus's attach call.
//!
//! A [`Unit`] is one resource the IOP reports in its Resource Scan Table: its key, CCIN, model,
//! serial and unit-address format are the wire fields.  The `iop` unit also carries the rest of
//! its entry in the system's I/O VPD (bus priority, DMA line length, capability bits), which are
//! not wire fields.  A [`Topology`] is the system unit (model, processor feature), the units,
//! which unit is the load source, and what the system hands the partition beyond the units:
//! whether it has set the partition's I/O up, and the console mode byte.

use crate::twinax::{self, Form};
use solstice_devices::UnitKind;
use solstice_machine::busbridge::DeclaredResource;

/// What a unit is on the bus.  A role names one unit, but for the disk units and the twinax
/// devices, which repeat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Iop,
    WorkstationController,
    Display,
    Printer,
    LanAdapter,
    LanPort,
    DasdController,
    Dasd,
    OpticalController,
    Optical,
    TapeController,
    Tape,
}

impl Role {
    /// The role's name, as the banner and the refusals spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Iop => "iop",
            Role::WorkstationController => "workstation-controller",
            Role::Display => "display",
            Role::Printer => "printer",
            Role::LanAdapter => "lan-adapter",
            Role::LanPort => "lan-port",
            Role::DasdController => "dasd-controller",
            Role::Dasd => "dasd",
            Role::OpticalController => "optical-controller",
            Role::Optical => "optical",
            Role::TapeController => "tape-controller",
            Role::Tape => "tape",
        }
    }

    /// The unit-address format a Resource Scan Table entry of this role carries when the unit
    /// declares none: 2 for the IOP, the workstation controller and its devices, else 0.
    pub fn uafmt(self) -> u8 {
        match self {
            Role::Iop | Role::WorkstationController | Role::Display | Role::Printer => 2,
            _ => 0,
        }
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.as_str())
    }
}

/// A unit's key: the 32-bit number the IOP reports the unit by in its Resource Scan Table, and
/// the system keeps the unit's resource by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnitKey(pub u32);

impl UnitKey {
    /// The key's high halfword: the address an open names a storage unit by (0x01NN for disk
    /// unit NN).
    pub fn address(self) -> u16 {
        (self.0 >> 16) as u16
    }
}

impl std::fmt::LowerHex for UnitKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::LowerHex::fmt(&self.0, f)
    }
}

/// The width of a unit's address as its Resource Scan Table entry carries it (entry+0x1c bit
/// 0x20).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    Bits16,
    Bits32,
}

/// "16-bit", "32-bit".
impl std::fmt::Display for Width {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Width::Bits16 => "16-bit",
            Width::Bits32 => "32-bit",
        })
    }
}

/// Where a unit's key comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyOrigin {
    /// The unit's own: a disk unit's from its number, a twinax device's from its address.
    Declared,
    /// The key [`derive_keys`] gives the unit's role and place; it follows them when the units
    /// change.
    Derived,
}

/// A part's CCIN: its type, at most four characters of the cp037 subset the IOP encodes, as
/// the declaration spells it ([`check_field`] says whether the wire can carry it).  The tape
/// unit's may be blank.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ccin(String);

impl Ccin {
    pub fn new(text: &str) -> Ccin {
        Ccin(text.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Display for Ccin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(&self.0)
    }
}

/// The roles of a LAN adapter and its port.  Their entries go on the wire in the IOP's form
/// ([`Topology::lan_form`]): under an IOP keyed FFFF0000 the 16-bit form, format 0, the adapter
/// keyed K0 FF 00 00 (K0 its adapter number on the IOP's I/O bus) and its port K0 PP 00 00;
/// under FFFFFFFF the 32-bit form, format 2, the adapter K0 FF FF FF and its port K0 00 xx xx.
/// Measured on V4R5: under FFFF0000 a LAN unit keyed in the 32-bit form is never read (no Read
/// VPD), and in the 16-bit form it is, and the line varies on.
pub const LAN_ROLES: [Role; 2] = [Role::LanAdapter, Role::LanPort];
/// The LAN units' (format, width) under an IOP keyed FFFF0000 and under one keyed FFFFFFFF.
pub const LAN_FORM_16: (u8, Width) = (0, Width::Bits16);
pub const LAN_FORM_32: (u8, Width) = (2, Width::Bits32);
pub const TWINAX_ROLES: [Role; 2] = [Role::Display, Role::Printer];
/// The roles that may repeat: each `dasd` unit is one disk unit on the disk controller, keyed
/// 0x01UU0000 (UU the unit number, 01 to 7E).
pub const REPEATING_ROLES: [Role; 1] = [Role::Dasd];
/// The units the storage controller serves, each addressed by its key's high halfword.
pub const STORAGE_UNIT_ROLES: [Role; 3] = [Role::Dasd, Role::Optical, Role::Tape];
/// The highest device number a storage unit's address in format 0 or 1 carries as it is.  The
/// system reads such an address (the key's high halfword, K0 K1) as I/O bus K0 >> 4, controller
/// K0 & 0F and device K1: 00 to 7E is that device; 7F is no device, which orders before every
/// device and so can be taken as the load source on its controller; 80 to FE are read as
/// K1 XOR F0, the device number of another unit (0x0181 is device 0x71, 0x0171's); FF is no
/// device, a controller's.
pub const DEVICE_MAX: u32 = 0x7E;
/// The most entries a Resource Scan Table carries: the system offers the table a buffer of
/// 4 + 32 x 258 bytes, and an IPL whose table is longer stops at C6004100.
pub const RST_ENTRIES_MAX: usize = 258;

/// The role of the unit of `kind`, as the topology names its units.
pub fn unit_role(kind: UnitKind) -> Role {
    match kind {
        UnitKind::Disk => Role::Dasd,
        UnitKind::Optical => Role::Optical,
        UnitKind::Tape => Role::Tape,
    }
}
/// The controllers of the storage units, one row each.
pub const STORAGE_CONTROLLER_ROLES: [Role; 3] = [Role::DasdController, Role::OpticalController, Role::TapeController];
/// The optical and tape units' entry under an IOP keyed FFFFFFFF: format 2, a 32-bit address.
/// The system finds a unit's parent by arithmetic on its key and looks the result up by exact
/// match: in this form 0x02010000 is the child of 0x02FFFFFF, its controller's key under that
/// IOP.  In the 16-bit form (format 0) the same key's parent is 0x02FF0000, which that IOP's
/// chassis does not carry, and the system never reads the unit (measured on V4R5: no Read VPD
/// of the optical or tape controller or unit, and the first IPL after an install waits at
/// C6004101 for the optical drive).  Under FFFF0000 they stay 16-bit, format 0.
pub const STORAGE_FORM_32: (u8, Width) = (2, Width::Bits32);
/// The units that take [`STORAGE_FORM_32`].  A disk unit keeps the 16-bit form, format 0,
/// under either IOP: its key 0x01UU0000 is then controller 1, device UU, where the licensed
/// internal code's install selects its load source; in format 2 the same key is port 1, device
/// 0, and a fresh install finds no load source (measured on V4R5).
pub const STORAGE_FORM_32_ROLES: [Role; 2] = [Role::Optical, Role::Tape];

/// A declaration the machine cannot make.  Always names the unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopologyError(pub String);

impl std::fmt::Display for TopologyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TopologyError {}

fn refuse<T>(message: String) -> Result<T, TopologyError> {
    Err(TopologyError(message))
}

/// `text` quoted: in single quotes unless it holds one and no
/// double quote, the backslash, the quote and the control characters escaped.
pub fn py_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::new();
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// One resource the IOP reports in its Resource Scan Table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub role: Role,
    pub ccin: Ccin,
    pub key: UnitKey,
    pub model: String,
    pub serial: String,
    pub unit_address_format: Option<u8>,
    pub load_source: bool,
    pub width: Option<Width>,
    pub bus_priority: u8,
    pub line_length: u8,
    pub capability: u8,
    pub key_origin: KeyOrigin,
}

impl Unit {
    /// A unit of `role` with the fields a declaration always gives, its key declared.
    pub fn new(role: Role, ccin: &Ccin, key: UnitKey, model: &str, serial: &str) -> Unit {
        Unit {
            role,
            ccin: ccin.clone(),
            key,
            model: model.to_string(),
            serial: serial.to_string(),
            unit_address_format: None,
            load_source: false,
            width: None,
            bus_priority: 3,
            line_length: 0x40,
            capability: 0xD5,
            key_origin: KeyOrigin::Declared,
        }
    }

    /// A unit of `role` whose key is the one its role and place give ([`derive_keys`]); 0
    /// until they are derived.
    pub fn keyless(role: Role, ccin: &Ccin, model: &str, serial: &str) -> Unit {
        Unit { key_origin: KeyOrigin::Derived, ..Unit::new(role, ccin, UnitKey(0), model, serial) }
    }

    /// The unit-address format of its entry: the declared one, else the role's.
    pub fn uafmt(&self) -> u8 {
        self.unit_address_format.unwrap_or(self.role.uafmt())
    }

    /// The unit's entry, as the bus's attach takes it.
    pub fn resource(&self) -> DeclaredResource {
        DeclaredResource {
            key: self.key.0,
            ccin: self.ccin.to_string(),
            model: self.model.clone(),
            serial: self.serial.clone(),
            operational: true,
            load_source: self.load_source,
            unit_address_format: self.uafmt() & 7,
            wide: self.width == Some(Width::Bits32),
        }
    }

    pub fn describe(&self) -> String {
        let vpd = if self.role == Role::Iop {
            format!(
                "  io_vpd bus_priority={} line_length={:#x} capability={:#04x}",
                self.bus_priority, self.line_length, self.capability
            )
        } else {
            String::new()
        };
        format!(
            "{:<22} ccin={:<4} model={:<3} serial={:<7} key={:#010x} uafmt={}{}{}{vpd}",
            self.role,
            self.ccin,
            if self.model.is_empty() { "-" } else { &self.model },
            if self.serial.is_empty() { "-" } else { &self.serial },
            self.key,
            self.uafmt(),
            if self.width == Some(Width::Bits32) { " 32-bit" } else { "" },
            if self.load_source { " LOAD-SOURCE" } else { "" }
        )
    }
}

/// The whole declared machine: the system unit, and the units on its SPD bus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Topology {
    pub model: String,
    pub feature: String,
    pub units: Vec<Unit>,
    pub io_present: bool,
    pub console_mode: Option<u8>,
}

impl Default for Topology {
    fn default() -> Self {
        Topology { model: String::new(), feature: String::new(), units: Vec::new(), io_present: true, console_mode: Some(1) }
    }
}

impl Topology {
    pub fn by_role(&self, role: Role) -> Option<&Unit> {
        self.units.iter().find(|u| u.role == role)
    }

    pub fn iop(&self) -> Option<&Unit> {
        self.by_role(Role::Iop)
    }

    /// Every disk unit, in declaration order.
    pub fn dasds(&self) -> Vec<&Unit> {
        self.units.iter().filter(|u| u.role == Role::Dasd).collect()
    }

    pub fn optical(&self) -> Option<&Unit> {
        self.by_role(Role::Optical)
    }

    pub fn tape(&self) -> Option<&Unit> {
        self.by_role(Role::Tape)
    }

    pub fn displays(&self) -> Vec<&Unit> {
        self.units.iter().filter(|u| u.role == Role::Display).collect()
    }

    pub fn controller(&self) -> Option<&Unit> {
        self.by_role(Role::WorkstationController)
    }

    /// The form of the workstation devices' unit addresses: the one the controller's key
    /// implies, the 16-bit form when no controller is declared.
    pub fn device_form(&self) -> Form {
        self.controller().and_then(|c| twinax::device_form(c.key)).unwrap_or(Form::Bits16)
    }

    /// The twinax address the system reads from a twinax unit's key; `None` for a key that is
    /// no device's, which [`Topology::validate`] refuses.
    pub fn device_address(&self, unit: &Unit) -> Option<twinax::Address> {
        twinax::Address::of_key(unit.key, self.device_form())
    }

    /// A unit as the chassis file declares it, for a refusal: its table (`[disk_unit.1]`,
    /// `[station."1.0"]`), and for the LAN card, which is two units, which of them.
    pub fn declared_as(&self, unit: &Unit) -> String {
        match unit.role {
            Role::Iop => "[iop]".to_string(),
            Role::WorkstationController => "[workstation_controller]".to_string(),
            Role::Display | Role::Printer => {
                let kind = if unit.role == Role::Display { "station" } else { "printer" };
                match self.device_address(unit) {
                    Some(at) => format!("[{kind}.\"{at}\"]"),
                    None => format!("the {} keyed {:#010x}", unit.role, unit.key.0),
                }
            }
            Role::LanAdapter => "[lan] adapter".to_string(),
            Role::LanPort => "[lan] port".to_string(),
            Role::DasdController => "[disk_controller]".to_string(),
            Role::Dasd => format!("[disk_unit.{}]", (unit.key.0 >> 16) & 0xFF),
            Role::OpticalController => "[optical_controller]".to_string(),
            Role::Optical => "[optical]".to_string(),
            Role::TapeController => "[tape_controller]".to_string(),
            Role::Tape => "[tape]".to_string(),
        }
    }

    /// The display unit that is the console: the one at twinax port 0, switch setting 0, else
    /// the first display unit declared.
    pub fn console_display(&self) -> Option<&Unit> {
        let ds = self.displays();
        ds.iter().copied().find(|d| self.device_address(d) == Some(twinax::Address::CONSOLE)).or_else(|| ds.first().copied())
    }

    /// The console display unit's (device type, model) as the workstation controller takes it.
    /// `None` when no display unit is declared: the controller then attaches the default
    /// station.
    pub fn display_station(&self) -> Option<(String, String)> {
        self.console_display().map(|d| (d.ccin.to_string(), d.model.clone()))
    }

    /// The printer units, as the workstation controller attaches them on its one station:
    /// (LU number, ccin, model).  Every device of a validated topology has its address.
    pub fn twinax_printers(&self) -> Vec<(twinax::Lu, String, String)> {
        self.units
            .iter()
            .filter(|u| u.role == Role::Printer)
            .filter_map(|u| Some((self.device_address(u)?.lu(), u.ccin.to_string(), u.model.clone())))
            .collect()
    }

    /// The other display units, as the workstation controller attaches them beside the
    /// console: (LU number, ccin, model).  Every device of a validated topology has its
    /// address.
    pub fn twinax_devices(&self) -> Vec<(twinax::Lu, String, String)> {
        let con = self.console_display();
        self.displays()
            .into_iter()
            .filter(|d| con.map_or(true, |c| !std::ptr::eq(*d, c)))
            .filter_map(|d| Some((self.device_address(d)?.lu(), d.ccin.to_string(), d.model.clone())))
            .collect()
    }

    /// The optical and tape units' (format, width) when the IOP's key sets it --
    /// [`STORAGE_FORM_32`] under FFFFFFFF -- else `None`: each unit's own, the role's format 0
    /// and 16 bits.
    pub fn storage_form(&self) -> Option<(u8, Width)> {
        self.iop().filter(|i| i.key == UnitKey(0xFFFF_FFFF)).map(|_| STORAGE_FORM_32)
    }

    /// The LAN units' (format, width): [`LAN_FORM_32`] under an IOP keyed FFFFFFFF, else
    /// [`LAN_FORM_16`].
    pub fn lan_form(&self) -> (u8, Width) {
        if self.iop().is_some_and(|i| i.key == UnitKey(0xFFFF_FFFF)) {
            LAN_FORM_32
        } else {
            LAN_FORM_16
        }
    }

    /// The units as their entries go on the wire: a twinax device carries the unit-address
    /// format and width of its controller's form, so both releases decode it alike; a LAN
    /// unit the IOP's ([`Topology::lan_form`]); an optical or tape unit the IOP's storage form
    /// ([`Topology::storage_form`]); every other unit's width is 16 bits.
    pub fn wire_units(&self) -> Vec<Unit> {
        let (fmt, wide) = self.device_form().entry();
        let storage = self.storage_form();
        let (lfmt, lwide) = self.lan_form();
        self.units
            .iter()
            .map(|u| {
                let mut w = u.clone();
                if TWINAX_ROLES.contains(&u.role) {
                    w.unit_address_format = Some(u.unit_address_format.unwrap_or(fmt));
                    w.width = Some(u.width.unwrap_or(wide));
                } else if LAN_ROLES.contains(&u.role) {
                    w.unit_address_format = Some(u.unit_address_format.unwrap_or(lfmt));
                    w.width = Some(u.width.unwrap_or(lwide));
                } else if let (true, Some((sfmt, swide))) = (STORAGE_FORM_32_ROLES.contains(&u.role), storage) {
                    w.unit_address_format = Some(u.unit_address_format.unwrap_or(sfmt));
                    w.width = Some(u.width.unwrap_or(swide));
                }
                w
            })
            .collect()
    }

    /// The Resource Scan Table, in declaration order, as the entries the bus takes.
    pub fn resources(&self) -> Vec<DeclaredResource> {
        self.wire_units().iter().map(Unit::resource).collect()
    }

    /// A copy with every key not declared derived ([`derive_keys`]), validated.  Which unit is
    /// the load source is the IPL's to say: [`Topology::load_source`].
    pub fn resolved(&self) -> Result<Topology, TopologyError> {
        let mut t = self.clone();
        derive_keys(&mut t.units);
        t.validate()?;
        Ok(t)
    }

    /// The address of the unit flagged as the load source (its key's high halfword), if any.
    pub fn load_source_address(&self) -> Option<u16> {
        self.units.iter().find(|u| u.load_source).map(|u| u.key.address())
    }

    /// The topology an IPL that reads a unit of `kind` runs on: the load-source flag on that
    /// unit -- for a disk, the disk unit the declaration flags as the load source, else the
    /// first; otherwise the first unit of that role -- and on no other.  Refused when the
    /// machine declares no unit of that role.
    pub fn load_source(mut self, kind: UnitKind) -> Result<Topology, TopologyError> {
        let role = unit_role(kind);
        let flagged = (kind == UnitKind::Disk).then(|| self.units.iter().position(|u| u.role == role && u.load_source)).flatten();
        let Some(at) = flagged.or_else(|| self.units.iter().position(|u| u.role == role)) else {
            let units: Vec<&str> = self.units.iter().map(|u| u.role.as_str()).collect();
            return refuse(format!(
                "load_source {}: this machine declares no unit of that role (units: {})",
                py_repr(role.as_str()),
                if units.is_empty() { "none".to_string() } else { units.join(", ") }
            ));
        };
        for (i, u) in self.units.iter_mut().enumerate() {
            u.load_source = i == at;
        }
        Ok(self)
    }

    // ---- validation ---------------------------------------------------------------

    /// Refuse a declaration the wire cannot carry, naming the unit.
    pub fn validate(&self) -> Result<(), TopologyError> {
        let mut seen: Vec<(Role, usize)> = Vec::new();
        for (i, u) in self.units.iter().enumerate() {
            let at = self.declared_as(u);
            if TWINAX_ROLES.contains(&u.role) {
                // Displays and printers are the twinax devices: one unit each, told apart by key.
                if let Some(twin) = self.units[..i].iter().position(|d| TWINAX_ROLES.contains(&d.role) && d.key == u.key) {
                    return refuse(format!(
                        "{at}: key {:#010x} is already {}'s -- each twinax device is one twinax address",
                        u.key,
                        self.declared_as(&self.units[twin])
                    ));
                }
                self.check_device(&at, u)?;
            } else if REPEATING_ROLES.contains(&u.role) {
                self.check_dasd(&at, i, u)?;
            } else if let Some((_, j)) = seen.iter().find(|(r, _)| *r == u.role) {
                return refuse(format!(
                    "{at}: role {} is already declared by {} -- a role names ONE unit (override it, do not repeat it)",
                    py_repr(u.role.as_str()),
                    self.declared_as(&self.units[*j])
                ));
            }
            if !seen.iter().any(|(r, _)| *r == u.role) {
                seen.push((u.role, i));
            }
            // A 9401-150 reports its tape unit with a BLANK type and model 001 under a
            // 63A0-001 tape controller, so a tape unit's CCIN may be empty; every other
            // unit names its type.
            check_field(&at, "ccin", u.ccin.as_str(), 4, u.role != Role::Tape)?;
            check_field(&at, "model", &u.model, 3, false)?;
            check_serial(&at, u)?;
            if !(0..=7).contains(&u.uafmt()) {
                return refuse(format!("{at}: unit_address_format {} is not 0..7 (entry[0x1d] bits 5-7)", u.uafmt()));
            }
            if u.role == Role::Display {
                check_display(&at, u)?;
            }
        }
        self.check_one_key_each()?;
        self.check_controller_pair()?;
        self.check_storage_form()?;
        self.check_device_numbers()?;
        if self.units.len() > RST_ENTRIES_MAX {
            let others = self.units.len() - self.dasds().len();
            return refuse(format!(
                "{} units: the system takes a Resource Scan Table of at most {RST_ENTRIES_MAX} entries, one per unit -- declare \
                 fewer (beside this chassis's {others} other units, at most {} disk units)",
                self.units.len(),
                RST_ENTRIES_MAX.saturating_sub(others).min(crate::dasd::MAX_UNITS)
            ));
        }
        self.check_lan()?;
        check_field("the system unit", "model", &self.model, 4, false)?;
        check_field("the system unit", "feature", &self.feature, 4, false)?;
        Ok(())
    }

    /// A twinax device the system can be told: its key in its controller's form, a child of
    /// the controller, at a port 0..7, switch 0..6, session 0 -- exactly the key its address
    /// makes, so two keys never name one device; its width and format, when declared, those of
    /// the form (an entry whose width and format disagree is decoded differently by each
    /// release).
    fn check_device(&self, at: &str, u: &Unit) -> Result<(), TopologyError> {
        let form = self.device_form();
        let ckey = self.controller().map_or(UnitKey(0x00FF_0000), |c| c.key);
        let shape = if form == Form::Bits32 {
            format!("{:#04x} PP SS 00 (the controller's first byte, port, switch)", ckey.0 >> 24)
        } else {
            "0xPPSS0000 (port, switch)".to_string()
        };
        if twinax::Address::of_key(u.key, form).map_or(true, |at| at.key(ckey) != u.key) {
            return refuse(format!(
                "{at}: key {:#010x} is not a twinax device under the workstation controller {ckey:#010x}: its key is {shape}, \
                 port 0..{}, switch setting 0..{}",
                u.key,
                twinax::PORTS - 1,
                twinax::SWITCHES - 1
            ));
        }
        let (fmt, wide) = form.entry();
        if u.unit_address_format.is_some_and(|f| f != fmt) || u.width.is_some_and(|w| w != wide) {
            return refuse(format!(
                "{at}: unit_address_format {} and a {} address are not the form of the devices under the controller \
                 {ckey:#010x} (format {fmt}, {wide}) -- an entry whose width and format disagree is decoded differently by \
                 V4R4 and V4R5",
                u.uafmt(),
                u.width.unwrap_or(Width::Bits16),
            ));
        }
        Ok(())
    }

    /// A disk unit the system can tell from every other: its key no other `dasd` row's, and
    /// not a twinax device's.  A device's key has the shape of a disk unit's 0x01UU0000 under
    /// a 16-bit-form workstation controller (0xPPSS0000: port 1, switch 1..6) and under a
    /// 32-bit-form one whose first byte is 01 (01 PP SS 00: switch 0 at port UU) -- an
    /// actually declared equal key is refused by name, with the way out.
    fn check_dasd(&self, at: &str, i: usize, u: &Unit) -> Result<(), TopologyError> {
        let twin = self
            .units
            .iter()
            .enumerate()
            .position(|(j, d)| j != i && d.key == u.key && (TWINAX_ROLES.contains(&d.role) || REPEATING_ROLES.contains(&d.role)));
        let Some(twin) = twin else { return self.check_dasd_address(at, i, u) };
        let d = &self.units[twin];
        if TWINAX_ROLES.contains(&d.role) {
            let (port, switch, _) = twinax::decode(d.key, self.device_form());
            let form = if self.device_form() == Form::Bits32 {
                "the controller's first byte 01 keys its devices 01 PP SS 00, and at switch setting 0 that is a disk unit's \
                 0x01UU0000 -- give the disk unit another unit number, move the device, or key the controller with a first \
                 byte other than 01"
            } else {
                "a workstation controller keyed K0 FF 00 00 keys its devices 0xPPSS0000, and at port 1 that is a disk unit's \
                 0x01UU0000 -- give the disk unit another unit number, move the device off port 1, or key the controller \
                 K0 FF FF FF (the 32-bit form, whose devices are keyed K0 PP SS 00) with K0 other than 01"
            };
            return refuse(format!(
                "{at}: key {:#010x} is also {}'s, the {} at port {port} switch setting {switch}: {form}",
                u.key,
                self.declared_as(d),
                d.role
            ));
        }
        refuse(format!(
            "{at}: key {:#010x} is already {}'s -- each disk unit is one key, 0x01UU0000 with UU its unit number",
            u.key,
            self.declared_as(d)
        ))
    }

    /// A disk unit the storage controller can address: an open names its unit by the high
    /// halfword of the unit's key, so that halfword is this disk unit's alone among the units
    /// the controller serves (the disk, optical and tape units), and with more than one disk
    /// unit it is not 0, which names no unit.
    fn check_dasd_address(&self, at: &str, i: usize, u: &Unit) -> Result<(), TopologyError> {
        let addr = u.key.address();
        if addr == 0 && self.dasds().len() > 1 {
            return refuse(format!(
                "{at}: key {:#010x}: an open names a disk unit by its key's high halfword, and 0000 names none -- key it \
                 0x01UU0000 with UU its unit number",
                u.key
            ));
        }
        let same = self
            .units
            .iter()
            .enumerate()
            .find(|(j, d)| *j != i && STORAGE_UNIT_ROLES.contains(&d.role) && d.key.address() == addr);
        if let Some((_, d)) = same {
            return refuse(format!(
                "{at}: key {:#010x} and {}'s {:#010x} have one high halfword, {addr:#06x}, the address an open \
                 names a storage unit by -- key the disk unit 0x01UU0000 with a unit number of its own",
                u.key,
                self.declared_as(d),
                d.key
            ));
        }
        Ok(())
    }

    /// Every storage unit's address in format 0 or 1, as its entry goes on the wire
    /// ([`Topology::wire_units`]), names a device the system reads as it is: the key's second
    /// byte 00 to [`DEVICE_MAX`].  7F names no device, which the system orders before every
    /// device and can take as the load source; 80 to FE are read as the device number of another
    /// unit.  An entry in another format is read another way.
    fn check_device_numbers(&self) -> Result<(), TopologyError> {
        for u in &self.wire_units() {
            if !STORAGE_UNIT_ROLES.contains(&u.role) || u.uafmt() > 1 {
                continue;
            }
            let dev = (u.key.0 >> 16) & 0xFF;
            if dev > DEVICE_MAX {
                return refuse(format!(
                    "{}: key {:#010x}: its second byte, {dev:#04x}, is the unit's device number, and the system reads \
                     only 00 to {DEVICE_MAX:02X} as one (7F as no device, 80 to FE as another unit's number) -- key the unit \
                     K0 UU 00 00 with UU 01 to {DEVICE_MAX:02X}",
                    self.declared_as(u),
                    u.key
                ));
            }
        }
        Ok(())
    }

    /// Every unit one key: the system keeps its resources by key, by exact match, so a second
    /// unit with a key already declared is one resource too few.  A twinax device's 16-bit key
    /// 0xPPSS0000 is a storage unit's at port 1, 2 or 3 and switch setting 1 (0x01010000 the
    /// first disk unit, 0x02010000 the optical unit, 0x03010000 the tape unit; measured: a
    /// display at 2.1 beside the optical unit is never activated).  The disk-unit pairs are
    /// named by `check_dasd` first.
    fn check_one_key_each(&self) -> Result<(), TopologyError> {
        for (i, u) in self.units.iter().enumerate() {
            let Some(twin) = self.units[..i].iter().position(|d| d.key == u.key) else { continue };
            let d = &self.units[twin];
            let twinax = [u, d].into_iter().find(|x| TWINAX_ROLES.contains(&x.role));
            let fix = match twinax {
                Some(t) if self.device_form() == Form::Bits16 => {
                    let (port, switch, _) = twinax::decode(t.key, Form::Bits16);
                    format!(
                        " -- the {} at port {port} switch setting {switch} is keyed 0xPPSS0000 under a workstation controller \
                         keyed K0 FF 00 00: move it, or key the controller K0 FF FF FF (the 32-bit form, whose devices are \
                         keyed K0 PP SS 00)",
                        t.role
                    )
                }
                _ => String::new(),
            };
            return refuse(format!(
                "{}: key {:#010x} is already {}'s: the system keeps one resource per key{fix}",
                self.declared_as(u),
                u.key,
                self.declared_as(d)
            ));
        }
        Ok(())
    }

    /// The IOP's key and the workstation controller's pair: FFFF0000 with K0 FF 00 00, or
    /// FFFFFFFF with K0 FF FF FF (a real IOP's).  Either other pairing loses the controller
    /// (measured: A6005001 on V4R4, A9002000 on V4R5).
    fn check_controller_pair(&self) -> Result<(), TopologyError> {
        let Some(c) = self.controller() else { return Ok(()) };
        let Some(form) = twinax::device_form(c.key) else {
            return refuse(format!(
                "the workstation controller's key {:#010x} is neither K0 FF 00 00 nor K0 FF FF FF: the system finds its \
                 devices under one of the two",
                c.key
            ));
        };
        let want = UnitKey(if form == Form::Bits32 { 0xFFFF_FFFF } else { 0xFFFF_0000 });
        if let Some(iop) = self.iop() {
            if iop.key != want {
                return refuse(format!(
                    "the IOP's key {:#010x} does not pair with the workstation controller's {:#010x}: under a controller keyed \
                     {} the IOP is {want:#010x}, or the system loses the controller",
                    iop.key,
                    c.key,
                    if form == Form::Bits32 { "K0 FF FF FF" } else { "K0 FF 00 00" }
                ));
            }
        }
        Ok(())
    }

    /// Under an IOP keyed FFFFFFFF, the storage side in the 32-bit form: each storage
    /// controller keyed K0 FF FF FF -- the parent the system computes for it is FFFF0000 when
    /// it is keyed K0 FF 00 00, which that IOP's chassis does not carry -- and an optical or
    /// tape unit's format and width, when declared, [`STORAGE_FORM_32`], which
    /// [`Topology::wire_units`] gives it otherwise.  Under FFFF0000 nothing is required.
    fn check_storage_form(&self) -> Result<(), TopologyError> {
        let Some((fmt, wide)) = self.storage_form() else { return Ok(()) };
        for u in &self.units {
            let at = self.declared_as(u);
            if STORAGE_CONTROLLER_ROLES.contains(&u.role) && u.key.0 & 0x00FF_FFFF != 0x00FF_FFFF {
                return refuse(format!(
                    "{at}: key {:#010x}: under an IOP keyed 0xFFFFFFFF a storage controller is keyed K0 FF FF FF, or the \
                     system never reads it or its units -- key it {:#010x}, or remove the key: it is derived",
                    u.key,
                    (u.key.0 & 0xFF00_0000) | 0x00FF_FFFF
                ));
            }
            if STORAGE_FORM_32_ROLES.contains(&u.role)
                && (u.unit_address_format.is_some_and(|f| f != fmt) || u.width.is_some_and(|w| w != wide))
            {
                return refuse(format!(
                    "{at}: unit_address_format {} and a {} address: under an IOP keyed 0xFFFFFFFF an optical or tape \
                     unit's entry is format {fmt}, a 32-bit address, or the system never reads it -- remove \
                     unit_address_format from the unit (the IOP's key sets it)",
                    u.uafmt(),
                    u.width.unwrap_or(Width::Bits16)
                ));
            }
        }
        Ok(())
    }

    /// The LAN adapter and its port: both or neither; in the IOP's form ([`Topology::lan_form`])
    /// -- under FFFF0000 the adapter keyed K0 FF 00 00 and its port K0 PP 00 00, under FFFFFFFF
    /// the adapter K0 FF FF FF and its port K0 xx xx xx -- with a width and format, when
    /// declared, the form's.  One pair at most, which the role rule already makes so (a role
    /// names one unit): one LAN adapter is modelled, because the port's task layers are
    /// activated for a protocol and a layer, not for a resource, and a second adapter's line
    /// could not be told from the first's.
    fn check_lan(&self) -> Result<(), TopologyError> {
        let is_lan = |u: &Unit| LAN_ROLES.contains(&u.role);
        if !self.units.iter().any(is_lan) {
            return Ok(());
        }
        // a LAN key another unit carries is `check_one_key_each`'s
        let (adapter, port) = (self.by_role(Role::LanAdapter), self.by_role(Role::LanPort));
        let (Some(adapter), Some(port)) = (adapter, port) else {
            let (have, lack) = if adapter.is_none() { ("lan-port", "lan-adapter") } else { ("lan-adapter", "lan-port") };
            return refuse(format!(
                "a {have} unit with no {lack} unit: the adapter and its port come as a pair -- declare both or neither"
            ));
        };
        let (fmt, wide) = self.lan_form();
        let k0 = adapter.key.0 & 0xFF00_0000;
        let same_card = port.key.0 >> 24 == adapter.key.0 >> 24;
        let (under, adapter_tail, adapter_shape, port_ok, port_shape, port_eg) = if wide == Width::Bits32 {
            (
                "under an IOP keyed 0xFFFFFFFF (the 32-bit form)",
                0x00FF_FFFF,
                "K0 FF FF FF",
                same_card && port.key != adapter.key,
                "its first byte the adapter's and the rest not FF FF FF",
                k0,
            )
        } else {
            (
                "under an IOP keyed 0xFFFF0000 (the 16-bit form)",
                0x00FF_0000,
                "K0 FF 00 00",
                same_card && port.key.0 & 0xFFFF == 0 && (port.key.0 >> 16) & 0xFF != 0xFF,
                "K0 PP 00 00, its first byte the adapter's and PP not FF",
                k0 | 0x0001_0000,
            )
        };
        if adapter.key.0 & 0x00FF_FFFF != adapter_tail {
            return refuse(format!(
                "the lan-adapter's key {:#010x}: {under} the adapter is keyed {adapter_shape} (K0 its adapter number on the \
                 IOP's I/O bus) -- key it {:#010x}, or remove the key: it is derived",
                adapter.key,
                k0 | adapter_tail
            ));
        }
        if !port_ok {
            return refuse(format!(
                "the lan-port's key {:#010x} is not a port of the lan-adapter {:#010x}: {under} its key is {port_shape} \
                 (e.g. {port_eg:#010x})",
                port.key, adapter.key
            ));
        }
        for u in [adapter, port] {
            if u.unit_address_format.is_some_and(|f| f != fmt) || u.width.is_some_and(|w| w != wide) {
                return refuse(format!(
                    "the {}'s unit_address_format {} and a {} address: {under} a LAN unit's entry is format {fmt}, a {wide} \
                     address -- remove unit_address_format and wide from the unit (the IOP's key sets them)",
                    u.role,
                    u.unit_address_format.unwrap_or(fmt),
                    u.width.unwrap_or(wide),
                ));
            }
        }
        Ok(())
    }

    /// One line per unit, for the run's configuration banner.
    pub fn banner(&self) -> Vec<String> {
        let mut out = vec![format!(
            "TOPOLOGY cec model={} feature={} load_source={} units={} io_present={} console_mode={}",
            if self.model.is_empty() { "-" } else { &self.model },
            if self.feature.is_empty() { "-" } else { &self.feature },
            self.units.iter().find(|u| u.load_source).map_or("none", |u| u.role.as_str()),
            self.units.len(),
            if self.io_present { "True" } else { "False" },
            self.console_mode.map_or("none".to_string(), |m| m.to_string())
        )];
        out.extend(self.wire_units().iter().map(|u| format!("TOPOLOGY   {}", u.describe())));
        out
    }
}

/// A display unit names a station of the display catalog (the display crate's `stations`), by
/// CCIN and model: the station the controller attaches reports that type and model, so a unit
/// the catalog does not describe would give the Resource Scan Table one station and the display
/// another.
pub fn check_display(at: &str, unit: &Unit) -> Result<(), TopologyError> {
    if solstice_devices::stations::lookup(unit.ccin.as_str(), &unit.model).is_some() {
        return Ok(());
    }
    let why = solstice_devices::stations::UnknownStation { devtype: unit.ccin.to_string(), model: unit.model.clone() };
    refuse(format!("{at}: ccin {} model {}: {why}", py_repr(unit.ccin.as_str()), py_repr(&unit.model)))
}

/// A unit's serial: the seven characters of its sequence; a LAN unit's optionally after a
/// plant of two characters and a dash, as the system shows it ("10-4000000").  The plant rides
/// in the unit's vital product data, which the IOP answers for the LAN units.
pub fn check_serial(at: &str, unit: &Unit) -> Result<(), TopologyError> {
    let text = &unit.serial;
    if let Some((plant, sequence)) = text.split_once('-') {
        if !LAN_ROLES.contains(&unit.role) {
            return refuse(format!(
                "{at}: serial {} names a plant: the IOP reports a plant in the vital product data of the LAN adapter and its \
                 port only -- declare the seven characters alone",
                py_repr(text)
            ));
        }
        if plant.chars().count() != 2 {
            return refuse(format!("{at}: serial {}: the plant before the dash is two characters (\"10-4000000\")", py_repr(text)));
        }
        check_field(at, "serial's plant", plant, 2, false)?;
        check_field(at, "serial", sequence, 7, true)?;
        return Ok(());
    }
    check_field(at, "serial", text, 7, false)
}

/// A wire text field: at most `width` characters of the cp037 subset the IOP encodes.
pub fn check_field(at: &str, name: &str, text: &str, width: usize, required: bool) -> Result<(), TopologyError> {
    if text.is_empty() {
        if required {
            return refuse(format!("{at}: {name} is required"));
        }
        return Ok(());
    }
    let n = text.chars().count();
    if n > width {
        return refuse(format!("{at}: {name} {} is {n} characters, the wire field holds {width}", py_repr(text)));
    }
    for c in text.chars() {
        if !(c.is_ascii_digit() || c.is_ascii_uppercase() || c == ' ') {
            return refuse(format!(
                "{at}: {name} {} contains {}, which is not in the cp037 subset this IOP encodes (digits, A-Z, blank)",
                py_repr(text),
                py_repr(&c.to_string())
            ));
        }
    }
    Ok(())
}

// ---- derived keys -----------------------------------------------------------------------

/// The key of the N-th disk unit (from 1, in row order) on the disk controller: 0x01NN0000.
pub fn dasd_key(n: usize) -> UnitKey {
    UnitKey(0x0100_0000 | (n as u32) << 16)
}

/// Whether the IOP reports its resources in the 32-bit form, from what is declared: in the
/// form of a declared workstation controller's key, else of a declared IOP key, which the two
/// pair in; else in the 16-bit form, the reference machine's, LAN units or not.  The 32-bit
/// form cannot install: a fresh install under it finds no disk unit it can take for its load
/// source in the 32-bit form, and with the disk units 16-bit lists the disk controller with no
/// disk unit under it (measured on V4R5).
pub fn wide_form(units: &[Unit]) -> bool {
    let declared = |role: Role| units.iter().find(|u| u.role == role).filter(|u| u.key_origin == KeyOrigin::Declared).map(|u| u.key);
    match declared(Role::WorkstationController).and_then(twinax::device_form) {
        Some(form) => form == Form::Bits32,
        None => declared(Role::Iop) == Some(UnitKey(0xFFFF_FFFF)),
    }
}

/// The key the IOP numbers `units[index]` by, from its role and its place among the units --
/// the keys the validator asks for:
///
/// ```text
///     iop                      FFFF0000, FFFFFFFF in the 32-bit form (`wide_form`)
///     workstation-controller   00FF0000, 00FFFFFF in the 32-bit form
///     dasd-controller          01FF0000, 01FFFFFF in the 32-bit form
///     dasd                     01NN0000, the N-th dasd row (from 1)
///     optical-controller       02FF0000, 02FFFFFF    optical   02010000
///     tape-controller          03FF0000, 03FFFFFF    tape      03010000
///     lan-adapter              E0FF0000, E0FFFFFF    lan-port  E0010000, E0000000
/// ```
///
/// A LAN unit beside one whose key is declared takes that key's first byte (its adapter
/// number).  `None` for a twinax device, whose key is its address (port, switch) and is
/// declared, and for a disk unit past the last unit number.
pub fn derived_key(units: &[Unit], index: usize) -> Option<UnitKey> {
    let wide = wide_form(units);
    let declared = |role: Role| {
        units.iter().find(|u| u.role == role).filter(|u| u.key_origin == KeyOrigin::Declared).map(|u| u.key.0 & 0xFF00_0000)
    };
    Some(UnitKey(match units[index].role {
        Role::Iop if wide => 0xFFFF_FFFF,
        Role::Iop => 0xFFFF_0000,
        Role::WorkstationController if wide => 0x00FF_FFFF,
        Role::WorkstationController => 0x00FF_0000,
        Role::DasdController if wide => 0x01FF_FFFF,
        Role::DasdController => 0x01FF_0000,
        Role::Dasd => {
            let n = units[..=index].iter().filter(|u| u.role == Role::Dasd).count();
            return (n <= crate::dasd::MAX_UNITS).then(|| dasd_key(n));
        }
        Role::OpticalController if wide => 0x02FF_FFFF,
        Role::OpticalController => 0x02FF_0000,
        Role::Optical => 0x0201_0000,
        Role::TapeController if wide => 0x03FF_FFFF,
        Role::TapeController => 0x03FF_0000,
        Role::Tape => 0x0301_0000,
        Role::LanAdapter if wide => declared(Role::LanPort).unwrap_or(0xE000_0000) | 0x00FF_FFFF,
        Role::LanAdapter => declared(Role::LanPort).unwrap_or(0xE000_0000) | 0x00FF_0000,
        Role::LanPort if wide => declared(Role::LanAdapter).unwrap_or(0xE000_0000),
        Role::LanPort => declared(Role::LanAdapter).unwrap_or(0xE000_0000) | 0x0001_0000,
        Role::Display | Role::Printer => return None,
    }))
}

/// Give every unit whose key is not declared the key its role and place give
/// ([`derived_key`]), from the units as they are now: run it whenever the units change.
pub fn derive_keys(units: &mut [Unit]) {
    let keys: Vec<Option<UnitKey>> =
        (0..units.len()).map(|i| if units[i].key_origin == KeyOrigin::Declared { None } else { derived_key(units, i) }).collect();
    for (u, key) in units.iter_mut().zip(keys) {
        if let Some(key) = key {
            u.key = key;
        }
    }
}

/// The units of the reference 9401-150 on its SPD bus, in declaration order: a 6756 IOP; a
/// 266C-001 workstation controller with a 3477-0FC twinax display on port 1; a 6607-050 disk
/// controller and disk unit; a 6320-002 optical controller and optical unit; a 63A0-001 tape
/// controller and a 6380-001 tape unit.  Every key but the display's is derived.
pub fn reference_units() -> Vec<Unit> {
    // The RST key is the logical console address: zero selects the main-console slot.  The
    // physical station is on port 1, the workstation controller's one station's.
    let display = Unit::new(Role::Display, &Ccin::new("3477"), UnitKey(0), "0FC", "");
    let mut units = vec![
        Unit::keyless(Role::Iop, &Ccin::new("6756"), "", ""),
        Unit::keyless(Role::WorkstationController, &Ccin::new("266C"), "001", ""),
        display,
        Unit::keyless(Role::DasdController, &Ccin::new("6607"), "050", "1000000"),
        Unit::keyless(Role::Dasd, &Ccin::new("6607"), "050", "1000001"),
        Unit::keyless(Role::OpticalController, &Ccin::new("6320"), "002", "2000000"),
        Unit::keyless(Role::Optical, &Ccin::new("6320"), "002", "2000001"),
        Unit::keyless(Role::TapeController, &Ccin::new("63A0"), "001", "3000000"),
        Unit::keyless(Role::Tape, &Ccin::new("6380"), "001", "3000001"),
    ];
    derive_keys(&mut units);
    units
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference() -> Topology {
        Topology {
            model: "150".into(),
            feature: "2270".into(),
            units: reference_units(),
            io_present: true,
            console_mode: Some(1),
        }
        .resolved()
        .and_then(|t| t.load_source(UnitKind::Optical))
        .unwrap()
    }

    #[test]
    fn the_reference_machines_resource_table_is_nine_entries_with_the_optical_unit_the_load_source() {
        let t = reference();
        let r = t.resources();
        assert_eq!(r.len(), 9);
        assert_eq!(r[0], DeclaredResource { key: 0xFFFF_0000, ccin: "6756".into(), model: "".into(), serial: "".into(), operational: true, load_source: false, unit_address_format: 2, wide: false });
        assert_eq!(
            r[2],
            DeclaredResource { key: 0, ccin: "3477".into(), model: "0FC".into(), serial: "".into(), operational: true, load_source: false, unit_address_format: 1, wide: false },
            "the display in the controller's form"
        );
        assert_eq!(r[6], DeclaredResource { key: 0x0201_0000, ccin: "6320".into(), model: "002".into(), serial: "2000001".into(), operational: true, load_source: true, unit_address_format: 0, wide: false });
        assert_eq!(t.display_station(), Some(("3477".into(), "0FC".into())));
        assert!(t.twinax_devices().is_empty() && t.twinax_printers().is_empty());
        assert_eq!(t.device_form(), Form::Bits16);
        let b = t.banner();
        assert_eq!(b[0], "TOPOLOGY cec model=150 feature=2270 load_source=optical units=9 io_present=True console_mode=1");
        assert_eq!(b[1], "TOPOLOGY   iop                    ccin=6756 model=-   serial=-       key=0xffff0000 uafmt=2  io_vpd bus_priority=3 line_length=0x40 capability=0xd5");
        assert_eq!(b[3], "TOPOLOGY   display                ccin=3477 model=0FC serial=-       key=0x00000000 uafmt=1");
        assert_eq!(b[7], "TOPOLOGY   optical                ccin=6320 model=002 serial=2000001 key=0x02010000 uafmt=0 LOAD-SOURCE");
    }

    /// The load source is the IPL's: a disk IPL flags the disk unit the declaration flags (else
    /// the first), an optical or tape IPL the first unit of its role and no disk.  A machine
    /// that declares no unit of that role resolves -- it plugs in -- and the IPL that needs one
    /// is refused.
    #[test]
    fn the_load_source_is_the_unit_the_ipl_reads_and_an_ipl_with_none_is_refused() {
        let mut units = reference_units();
        let mut declared = Unit::keyless(Role::Dasd, &Ccin::new("6607"), "050", "1000002");
        declared.load_source = true;
        units.insert(5, declared);
        derive_keys(&mut units);
        let t = Topology { model: "150".into(), feature: "2270".into(), units, ..Topology::default() }.resolved().unwrap();
        let flagged = |t: Topology| t.units.iter().filter(|u| u.load_source).map(|u| u.serial.clone()).collect::<Vec<_>>();
        assert_eq!(flagged(t.clone().load_source(UnitKind::Disk).unwrap()), ["1000002"], "the declared disk, not the first");
        assert_eq!(flagged(t.clone().load_source(UnitKind::Optical).unwrap()), ["2000001"]);
        assert_eq!(flagged(t.clone().load_source(UnitKind::Tape).unwrap()), ["3000001"]);
        let diskless: Vec<Unit> = reference_units().into_iter().filter(|u| !matches!(u.role, Role::Dasd | Role::DasdController)).collect();
        let t = Topology { model: "150".into(), feature: "2270".into(), units: diskless, ..Topology::default() }.resolved().unwrap();
        assert!(t.clone().load_source(UnitKind::Optical).is_ok());
        let e = t.load_source(UnitKind::Disk).unwrap_err().0;
        assert!(e.starts_with("load_source 'dasd': this machine declares no unit of that role (units: iop, workstation-controller,"), "{e}");
    }

    fn keys(units: &[Unit]) -> Vec<u32> {
        units.iter().map(|u| u.key.0).collect()
    }

    /// The reference units with every key derived (the display's declared), plus `extra`.
    fn keyless_with(extra: &[(Role, &str)]) -> Vec<Unit> {
        let mut units = reference_units();
        units.extend(extra.iter().map(|(role, ccin)| Unit::keyless(*role, &Ccin::new(ccin), "001", "")));
        derive_keys(&mut units);
        units
    }

    #[test]
    fn derived_keys_are_the_reference_machines() {
        let units = reference_units();
        assert_eq!(
            keys(&units),
            [0xFFFF_0000, 0x00FF_0000, 0, 0x01FF_0000, 0x0101_0000, 0x02FF_0000, 0x0201_0000, 0x03FF_0000, 0x0301_0000]
        );
        assert!(units.iter().all(|u| (u.key_origin == KeyOrigin::Declared) == (u.role == Role::Display)));
        assert!(!wide_form(&units));
    }

    /// [`keyless_with`] with the IOP and the workstation controller declared in the 32-bit form.
    fn form_32_with(extra: &[(Role, &str)]) -> Vec<Unit> {
        let mut units = reference_units();
        units[0] = Unit::new(Role::Iop, &Ccin::new("6756"), UnitKey(0xFFFF_FFFF), "", "");
        units[1] = Unit::new(Role::WorkstationController, &Ccin::new("266C"), UnitKey(0x00FF_FFFF), "001", "");
        units.extend(extra.iter().map(|(role, ccin)| Unit::keyless(*role, &Ccin::new(ccin), "001", "")));
        derive_keys(&mut units);
        units
    }

    #[test]
    fn with_lan_units_every_key_stays_in_the_16_bit_form() {
        let units = keyless_with(&[(Role::LanAdapter, "2723"), (Role::LanPort, "2723")]);
        assert!(!wide_form(&units));
        assert_eq!(
            keys(&units),
            [0xFFFF_0000, 0x00FF_0000, 0, 0x01FF_0000, 0x0101_0000, 0x02FF_0000, 0x0201_0000, 0x03FF_0000, 0x0301_0000, 0xE0FF_0000, 0xE001_0000]
        );
        let t = Topology { model: "150".into(), feature: "2270".into(), units, ..Topology::default() }
            .resolved()
            .unwrap();
        assert_eq!(t.lan_form(), LAN_FORM_16);
        // the LAN units go on the wire format 0, 16-bit, as the storage units do
        let r = t.resources();
        assert_eq!(&r[9..].iter().map(|r| (r.key, r.unit_address_format, r.wide)).collect::<Vec<_>>(), &[(0xE0FF_0000, 0, false), (0xE001_0000, 0, false)]);
        assert!(r[3..9].iter().all(|r| (r.unit_address_format, r.wide) == (0, false)));
        assert!(t.banner().iter().any(|l| l.contains("lan-port ") && l.contains("key=0xe0010000 uafmt=0") && !l.contains("32-bit")));
        // a LAN unit keyed in the 32-bit form under FFFF0000 is refused with the key to use
        let mut old = t.clone();
        old.units[9] = Unit::new(Role::LanAdapter, &Ccin::new("2723"), UnitKey(0xE0FF_FFFF), "001", "");
        let e = old.resolved().unwrap_err().0;
        assert!(e.starts_with("the lan-adapter's key 0xe0ffffff: under an IOP keyed 0xFFFF0000 (the 16-bit form)") && e.contains("key it 0xe0ff0000"), "{e}");
        let mut old = t.clone();
        old.units[10] = Unit::new(Role::LanPort, &Ccin::new("2723"), UnitKey(0xE001_0100), "001", "");
        let e = old.resolved().unwrap_err().0;
        assert!(e.starts_with("the lan-port's key 0xe0010100 is not a port of the lan-adapter 0xe0ff0000") && e.contains("e.g. 0xe0010000"), "{e}");
        // and so is one declaring the 32-bit width
        let mut wide = t;
        wide.units[10].width = Some(Width::Bits32);
        let e = wide.resolved().unwrap_err().0;
        assert!(e.starts_with("the lan-port's unit_address_format 0 and a 32-bit address"), "{e}");
    }

    #[test]
    fn under_an_iop_keyed_ffffffff_the_lan_units_take_the_32_bit_form() {
        let units = form_32_with(&[(Role::LanAdapter, "2723"), (Role::LanPort, "2723")]);
        assert!(wide_form(&units));
        assert_eq!(
            keys(&units),
            [0xFFFF_FFFF, 0x00FF_FFFF, 0, 0x01FF_FFFF, 0x0101_0000, 0x02FF_FFFF, 0x0201_0000, 0x03FF_FFFF, 0x0301_0000, 0xE0FF_FFFF, 0xE000_0000]
        );
        let t = Topology { model: "150".into(), feature: "2270".into(), units, ..Topology::default() };
        let t = t.resolved().unwrap();
        assert_eq!(t.lan_form(), LAN_FORM_32);
        let r = t.resources();
        assert_eq!(&r[9..].iter().map(|r| (r.key, r.unit_address_format, r.wide)).collect::<Vec<_>>(), &[(0xE0FF_FFFF, 2, true), (0xE000_0000, 2, true)]);
        // the same facts the validator refuses by: a declared key is kept, and refused when it is wrong
        let mut wrong = t;
        wrong.units[0] = Unit::new(Role::Iop, &Ccin::new("6756"), UnitKey(0xFFFF_0000), "", "");
        let e = wrong.resolved().unwrap_err().0;
        assert!(e.starts_with("the IOP's key 0xffff0000 does not pair with the workstation controller's 0x00ffffff"), "{e}");
        assert_eq!(wrong.units[0].key, UnitKey(0xFFFF_0000));
    }

    #[test]
    fn under_an_iop_keyed_ffffffff_the_optical_and_tape_units_go_on_the_wire_in_the_32_bit_form() {
        let units = form_32_with(&[]);
        let t = Topology { model: "150".into(), feature: "2270".into(), units, ..Topology::default() }
            .resolved()
            .unwrap();
        assert_eq!(t.storage_form(), Some((2, Width::Bits32)));
        let wire: Vec<(&str, u32, u8, bool)> = t
            .resources()
            .iter()
            .zip(&t.units)
            .filter(|(_, u)| STORAGE_CONTROLLER_ROLES.contains(&u.role) || STORAGE_UNIT_ROLES.contains(&u.role))
            .map(|(r, u)| (u.role.as_str(), r.key, r.unit_address_format, r.wide))
            .collect();
        // the system finds the unit 0x02010000 under the controller 0x02FFFFFF only in format 2,
        // 32-bit; a disk unit stays format 0, 16-bit, where the install selects its load source
        assert_eq!(
            wire,
            [
                ("dasd-controller", 0x01FF_FFFF, 0, false),
                ("dasd", 0x0101_0000, 0, false),
                ("optical-controller", 0x02FF_FFFF, 0, false),
                ("optical", 0x0201_0000, 2, true),
                ("tape-controller", 0x03FF_FFFF, 0, false),
                ("tape", 0x0301_0000, 2, true),
            ]
        );
        assert!(t.banner().iter().any(|l| l.contains("optical ") && l.contains("key=0x02010000 uafmt=2 32-bit")));
        // under FFFF0000 nothing changes: the reference chassis's table is pinned above
        assert_eq!(reference().storage_form(), None);
        // a storage controller declared K0 FF 00 00 under that IOP is refused with the key to use
        let mut old = t.clone();
        let ix = old.units.iter().position(|u| u.role == Role::OpticalController).unwrap();
        old.units[ix] = Unit::new(Role::OpticalController, &Ccin::new("6320"), UnitKey(0x02FF_0000), "002", "2000000");
        let e = old.resolved().unwrap_err().0;
        assert!(e.contains("key 0x02ff0000: under an IOP keyed 0xFFFFFFFF a storage controller is keyed K0 FF FF FF") && e.contains("key it 0x02ffffff"), "{e}");
        // and an optical or tape unit declaring the 16-bit format there
        let mut fmt0 = t.clone();
        let ix = fmt0.units.iter().position(|u| u.role == Role::Tape).unwrap();
        fmt0.units[ix].unit_address_format = Some(0);
        let e = fmt0.resolved().unwrap_err().0;
        assert!(e.starts_with("[tape]: unit_address_format 0 and a 16-bit address"), "{e}");
    }

    #[test]
    fn a_twinax_device_keyed_as_the_optical_unit_is_refused_by_name() {
        let mut units = reference_units();
        // 2.1 in the 16-bit form is 0x02010000, the optical unit's key; 2.0 is not
        for (switch, refused) in [(0u64, false), (1, true)] {
            let mut u = units.clone();
            u.insert(3, Unit::new(Role::Display, &Ccin::new("3477"), twinax::Address::new(2, switch).unwrap().key(UnitKey(0x00FF_0000)), "0FC", ""));
            let t = Topology { model: "150".into(), feature: "2270".into(), units: u, ..Topology::default() };
            match t.resolved() {
                Ok(_) => assert!(!refused),
                Err(e) => {
                    assert!(refused, "{e:?}");
                    assert!(
                        e.0.starts_with("[optical]: key 0x02010000 is already [station.\"2.1\"]'s: the system keeps one resource per key -- the display at port 2 switch setting 1"),
                        "{}",
                        e.0
                    );
                }
            }
        }
        // in the 32-bit form the same station is 0x00020100: no clash
        units[1] = Unit::new(Role::WorkstationController, &Ccin::new("266C"), UnitKey(0x00FF_FFFF), "001", "");
        units[0] = Unit::new(Role::Iop, &Ccin::new("6756"), UnitKey(0xFFFF_FFFF), "", "");
        units.insert(3, Unit::new(Role::Display, &Ccin::new("3477"), twinax::Address::new(2, 1).unwrap().key(UnitKey(0x00FF_FFFF)), "0FC", ""));
        let t = Topology { model: "150".into(), feature: "2270".into(), units, ..Topology::default() };
        assert!(t.resolved().is_ok(), "{:?}", t.resolved());
    }

    #[test]
    fn a_declared_key_sets_the_form_and_the_adapter_number_of_the_keys_beside_it() {
        // a controller declared in the 32-bit form pairs with an IOP keyed FFFFFFFF
        let mut units = reference_units();
        units[1] = Unit::new(Role::WorkstationController, &Ccin::new("266C"), UnitKey(0x00FF_FFFF), "001", "");
        derive_keys(&mut units);
        assert_eq!(units[0].key, UnitKey(0xFFFF_FFFF));
        // an adapter declared 0xE1FF0000 has its port at 0xE1010000, and the other way round
        let mut units = keyless_with(&[(Role::LanPort, "2723")]);
        units.insert(9, Unit::new(Role::LanAdapter, &Ccin::new("2723"), UnitKey(0xE1FF_0000), "001", ""));
        derive_keys(&mut units);
        assert_eq!(units[10].key, UnitKey(0xE101_0000));
        let mut units = keyless_with(&[(Role::LanAdapter, "2723")]);
        units.push(Unit::new(Role::LanPort, &Ccin::new("2723"), UnitKey(0xE201_0000), "001", ""));
        derive_keys(&mut units);
        assert_eq!(units[9].key, UnitKey(0xE2FF_0000));
        // in the 32-bit form: 0xE1FFFFFF and 0xE1000000
        let mut units = form_32_with(&[(Role::LanPort, "2723")]);
        units.insert(9, Unit::new(Role::LanAdapter, &Ccin::new("2723"), UnitKey(0xE1FF_FFFF), "001", ""));
        derive_keys(&mut units);
        assert_eq!(units[10].key, UnitKey(0xE100_0000));
    }

    #[test]
    fn the_nth_disk_unit_is_keyed_by_its_place_among_the_dasd_rows() {
        let mut units = reference_units();
        for n in 2..=4 {
            units.insert(3 + n, Unit::keyless(Role::Dasd, &Ccin::new("6607"), "050", ""));
        }
        derive_keys(&mut units);
        let disks: Vec<u32> = units.iter().filter(|u| u.role == Role::Dasd).map(|u| u.key.0).collect();
        assert_eq!(disks, [0x0101_0000, 0x0102_0000, 0x0103_0000, 0x0104_0000]);
        assert_eq!(derived_key(&units, 2), None, "a twinax device's key is its address, declared");
    }

    /// The reference units with the first `role` row keyed `key`, as a topology whose load
    /// source is the optical unit.
    fn keyed(role: Role, key: u32) -> (Topology, usize) {
        let mut units = reference_units();
        let at = units.iter().position(|u| u.role == role).unwrap();
        units[at].key = UnitKey(key);
        (Topology { model: "150".into(), feature: "2270".into(), units, ..Topology::default() }, at)
    }

    #[test]
    fn a_storage_unit_whose_device_number_the_system_does_not_read_as_it_is_is_refused() {
        // 7F reads as no device (it can be taken as the load source), 80 to FE as another unit's number
        for (role, key) in [(Role::Dasd, 0x017F_0000), (Role::Dasd, 0x0180_0000), (Role::Dasd, 0x01FE_0000), (Role::Optical, 0x027F_0000), (Role::Tape, 0x0381_0000)] {
            let (t, _) = keyed(role, key);
            let e = t.validate().unwrap_err().0;
            let table = if role == Role::Dasd { format!("[disk_unit.{}]", (key >> 16) & 0xFF) } else { format!("[{role}]") };
            assert_eq!(
                e,
                format!(
                    "{table}: key {key:#010x}: its second byte, {:#04x}, is the unit's device number, and the system reads \
                     only 00 to 7E as one (7F as no device, 80 to FE as another unit's number) -- key the unit K0 UU 00 00 with \
                     UU 01 to 7E",
                    (key >> 16) & 0xFF
                )
            );
        }
    }

    #[test]
    fn device_numbers_up_to_7e_and_the_controllers_ff_are_taken() {
        let (mut t, _) = keyed(Role::Dasd, 0x017E_0000);
        t.units.iter_mut().find(|u| u.role == Role::Optical).unwrap().key = UnitKey(0x0200_0000);
        t.validate().unwrap();
        let controllers: Vec<u32> = t.units.iter().filter(|u| STORAGE_CONTROLLER_ROLES.contains(&u.role)).map(|u| u.key.0).collect();
        assert_eq!(controllers, [0x01FF_0000, 0x02FF_0000, 0x03FF_0000], "a controller's FF is no device, as it should be");
    }

    #[test]
    fn a_storage_unit_in_another_format_is_not_read_by_the_device_number_rule() {
        // format 0 is a storage unit's own; an entry in another format is read another way, so
        // the rule is format 0's and 1's
        let (mut t, at) = keyed(Role::Tape, 0x0381_0000);
        t.units[at].unit_address_format = Some(2);
        t.validate().unwrap();
        t.units[at].unit_address_format = Some(1);
        let e = t.validate().unwrap_err().0;
        assert!(e.contains("key 0x03810000: its second byte, 0x81"), "{e}");
        // under an IOP keyed FFFFFFFF an optical or tape unit goes on the wire in format 2
        let units = form_32_with(&[]);
        let mut t = Topology { model: "150".into(), feature: "2270".into(), units, ..Topology::default() };
        let at = t.units.iter().position(|u| u.role == Role::Optical).unwrap();
        t.units[at].key = UnitKey(0x0281_0000);
        assert!(t.validate().is_ok(), "{:?}", t.validate());
        // the same key on an IOP keyed FFFF0000 is format 0 on the wire, and refused
        let (r, _) = keyed(Role::Optical, 0x0281_0000);
        let e = r.validate().unwrap_err().0;
        assert!(e.starts_with("[optical]: key 0x02810000: its second byte, 0x81"), "{e}");
        // a disk unit stays format 0 there, and the rule is its
        let at = t.units.iter().position(|u| u.role == Role::Dasd).unwrap();
        t.units[at].key = UnitKey(0x017F_0000);
        let e = t.validate().unwrap_err().0;
        assert!(e.starts_with("[disk_unit.127]: key 0x017f0000: its second byte, 0x7f"), "{e}");
    }

    /// `n` disk units keyed 0x01UU0000 then 0x04UU0000, UU 01 to 7E: unique, readable addresses.
    fn disks(n: usize) -> Vec<Unit> {
        let keys = [0x01u32, 0x04].iter().flat_map(|k0| (1..=DEVICE_MAX).map(move |uu| (k0 << 24) | (uu << 16)));
        keys.take(n).enumerate().map(|(i, k)| Unit::new(Role::Dasd, &Ccin::new("6607"), UnitKey(k), "050", &format!("1{:06}", i + 1))).collect()
    }

    #[test]
    fn the_resource_scan_table_holds_at_most_258_entries() {
        // the system offers the table a buffer of 4 + 32 x 258 bytes; a longer one stops the IPL
        let others: Vec<Unit> = reference_units().into_iter().filter(|u| u.role != Role::Dasd).collect();
        let room = RST_ENTRIES_MAX - others.len();
        let with = |n: usize| Topology {
            model: "150".into(),
            feature: "2270".into(),
            units: others.iter().cloned().chain(disks(n)).collect(),
            ..Topology::default()
        };
        let t = with(room);
        assert_eq!(t.units.len(), 258);
        t.validate().unwrap();
        let e = with(room + 1).validate().unwrap_err().0;
        assert_eq!(
            e,
            format!(
                "259 units: the system takes a Resource Scan Table of at most 258 entries, one per unit -- declare fewer (beside \
                 this chassis's {} other units, at most 126 disk units)",
                others.len()
            )
        );
    }
}
