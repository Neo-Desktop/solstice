//! The chassis: what the machine is before its first instruction, and what it keeps between
//! runs.
//!
//! * **Main store** -- its declared size, and its host mapping: one host buffer for all of main
//!   store, attached to the processor, so the processor and the system read and write the same
//!   bytes; further ranges are attached on demand, coalesced.  The environment places into it
//!   through [`MainStore`].
//! * **The service processor's non-volatile store** -- the records the system writes to it (the
//!   system record with its serial, type, unique ID and load-source disk, the panel's copy of
//!   it, the system unit's VPD), kept in the chassis directory across runs; the environment
//!   writes them back into the buffers the system reads them from at the next power-on,
//!   whichever disks it is given.
//!
//! Main store is an IPL's ([`MainStore`]); the store is the run's ([`NvStore`]).
//!
//! Every write into guest storage goes through the machine's host write, every read through the
//! processor ([`Guest`]).  The chassis prints nothing: each act returns a record and the caller
//! reports it.  Where things are in the placed image is the environment's
//! (`solstice_environment::placement`): the chassis names no address of the image.

use solstice_machine_ppcas::PowerPcMachine;
use std::fmt;
use std::path::{Path, PathBuf};

use solstice_environment::models;
use solstice_environment::placement::{nv_name, unit_field, PlacementError, Storage, NV_PANEL, NV_SYSTEM, NV_UNIT, UNIT_FIELDS, UNIT_RECORD_LENGTH};
use solstice_formats::ebcdic;
use solstice_formats::json;
use solstice_machine_ppcas::machine::Machine;
use solstice_media::medium::MediumError;

use crate::run::Step;

pub use solstice_environment::placement::Records;

pub const MB: u64 = 1 << 20;
pub const PAGE: u64 = 0x1000;

/// Why the chassis refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChassisError {
    /// A serial number, unique identifier, model or feature the store cannot carry.
    Asset(String),
    /// Anything else the chassis will not do, or cannot.
    Refused(String),
}

impl ChassisError {
    pub fn message(&self) -> &str {
        match self {
            ChassisError::Asset(m) | ChassisError::Refused(m) => m,
        }
    }
}

impl fmt::Display for ChassisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ChassisError {}

impl From<MediumError> for ChassisError {
    fn from(e: MediumError) -> Self {
        ChassisError::Refused(e.message)
    }
}

impl From<PlacementError> for ChassisError {
    fn from(e: PlacementError) -> Self {
        match e {
            PlacementError::Asset(m) => ChassisError::Asset(m),
            PlacementError::NotOneImage(m) | PlacementError::NotPlaceable(m) | PlacementError::Refused(m) => ChassisError::Refused(m),
        }
    }
}

fn refused<T>(message: String) -> Result<T, ChassisError> {
    Err(ChassisError::Refused(message))
}

/// Guest storage, as the chassis reaches it.
pub trait Guest {
    /// `n` bytes at real `real`.
    fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String>;
    /// The machine's host write; `source` labels it for the tag-provenance ledger.
    fn host_write(&mut self, real: u64, data: &[u8], source: Option<u8>) -> Result<(), String>;
    /// Attach caller-owned memory at real `[lo, lo + len)`.
    ///
    /// # Safety
    /// `ptr` must be valid for reads and writes of `len` bytes for as long as the guest runs,
    /// and nothing else may touch those bytes meanwhile.
    unsafe fn attach(&mut self, lo: u64, ptr: *mut u8, len: u64);
}

impl Guest for Machine {
    fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String> {
        Machine::read_real(self, real, n).map_err(|e| e.message)
    }

    fn host_write(&mut self, real: u64, data: &[u8], source: Option<u8>) -> Result<(), String> {
        self.write_real(real, data, source).map(|_| ()).map_err(|e| e.message)
    }

    unsafe fn attach(&mut self, lo: u64, ptr: *mut u8, len: u64) {
        if lo == 0 {
            self.attach_main_store(ptr, len)
        } else {
            self.attach_storage(lo, ptr, len)
        }
    }
}

fn write(g: &mut dyn Guest, real: u64, data: &[u8], source: Option<u8>) -> Result<(), ChassisError> {
    g.host_write(real, data, source).or_else(refused)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// EBCDIC bytes as text, without the white space at its ends.
fn text(bytes: &[u8]) -> String {
    let s = ebcdic::cp037_decode(bytes);
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)).to_string()
}

/// The chassis as configured: the facts about the modelled machine that nothing inside the
/// guest can derive and the system keeps for itself; what it declares into the image is the
/// environment's `Declaration`.
#[derive(Clone, Debug, PartialEq)]
pub struct ChassisDeclaration {
    pub main_store_mb: u64,
    /// Simulated instructions per second.
    pub instruction_rate: u64,
    /// PVR.
    pub processor_version: u64,
    /// PIR.
    pub processor_id: u64,
    pub model: String,
    pub feature: String,
    /// One host buffer for all of main store.
    pub map_main_store_whole: bool,
    /// A real access beyond main store stops the run.
    pub stop_out_of_bounds: bool,
    /// The directory the store is kept in, the machine's `storage/` (`None` = no persistence).
    pub nv_dir: Option<PathBuf>,
    pub persist_nv: bool,
    pub nv_file: String,
}

// ---- the service processor's non-volatile store ------------------------------------------

/// The service processor's store, in the machine's `storage/`.
pub const NV_FILE: &str = "sp-nvram.json";
/// The machine type of the reference 9401-150, whose system unit every machine has underneath:
/// the type a new machine of a model [`models::MODELS`] does not name is given.
pub const REFERENCE_MACHINE_TYPE: &str = models::REFERENCE.machine_type;

/// The machine type of a new machine whose VPD names `model` ([`models::MODELS`]): the type
/// `init` writes into its system record and the panel's copy of it; the reference machine's
/// ([`REFERENCE_MACHINE_TYPE`]) for a model the table does not name.  A store already written
/// keeps the type it holds.
pub fn machine_type(model: &str) -> &'static str {
    models::model(model).map_or(REFERENCE_MACHINE_TYPE, |m| m.machine_type)
}

fn nv_type(name: &str) -> Option<u32> {
    [NV_UNIT, NV_SYSTEM, NV_PANEL].into_iter().find(|t| nv_name(*t) == Some(name))
}

fn all_zero(bytes: &[u8]) -> bool {
    bytes.iter().all(|b| *b == 0)
}

fn slice(bytes: &[u8], lo: usize, hi: usize) -> &[u8] {
    &bytes[lo.min(bytes.len())..hi.min(bytes.len())]
}

/// The human half of a system record: (serial 'PP-SSSSSSS', type, system id as hex).  A field
/// the record does not carry (all zero) is "".
pub fn decode_asset(rec: &[u8]) -> (String, String, String) {
    let serial = slice(rec, 0x01, 0x0c);
    let id = slice(rec, 0x28, 0x2e);
    (
        if all_zero(serial) { String::new() } else { format!("{}-{}", text(slice(rec, 0x0a, 0x0c)), text(slice(rec, 0x01, 0x08))) },
        if all_zero(slice(rec, 0x24, 0x28)) { String::new() } else { text(slice(rec, 0x24, 0x28)) },
        if all_zero(id) { String::new() } else { hex(id) },
    )
}

/// The record that carries the identity: the system record, or the panel's copy of it.
fn identity_record(records: &Records) -> &[u8] {
    [NV_SYSTEM, NV_PANEL].iter().filter_map(|t| records.get(t)).find(|r| !r.is_empty()).map_or(&[], Vec::as_slice)
}

/// The human half of a store, as named values in a fixed order: the model and feature its
/// system unit VPD carries, the identity its system record (or the panel's copy) carries, and
/// the load-source disk the system record names, when it names one.
pub fn describe_nv(records: &Records) -> Vec<(&'static str, String)> {
    let rec = identity_record(records);
    let unit = records.get(&NV_UNIT).map_or(&[][..], Vec::as_slice);
    let mut info = Vec::new();
    for (name, off) in UNIT_FIELDS {
        if unit.len() >= off + 4 {
            let value = text(&unit[off..off + 4]);
            if !value.trim_matches('\0').is_empty() {
                info.push((name, value));
            }
        }
    }
    if all_zero(rec) {
        return info;
    }
    let (serial, machine_type, system_id) = decode_asset(rec);
    info.extend([("serial", serial), ("type", machine_type), ("system_id", system_id)]);
    let system = records.get(&NV_SYSTEM).map_or(&[][..], Vec::as_slice);
    let ls = slice(system, 0x40, 0x58);
    if !all_zero(ls) {
        info.push((
            "load_source",
            format!("{}-{} {}", text(slice(ls, 0, 4)), text(slice(ls, 8, 11)), text(slice(ls, 14, 24))),
        ));
    }
    info
}

fn described<'a>(info: &'a [(&'static str, String)], key: &str) -> Option<&'a str> {
    info.iter().find(|(k, _)| *k == key).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
}

/// The system unique ID the store's system record (or the panel's copy) carries: its six bytes,
/// or `None` when the record carries none.
pub fn unique_id_of(records: &Records) -> Option<[u8; 6]> {
    let uid = slice(identity_record(records), 0x28, 0x2e);
    (uid.len() == 6 && !all_zero(uid)).then(|| [uid[0], uid[1], uid[2], uid[3], uid[4], uid[5]])
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    (text.len() % 2 == 0 && text.is_ascii())
        .then(|| (0..text.len() / 2).map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()).collect())?
}

/// The records a store file holds.
pub fn read_nv(path: &Path) -> Result<Records, ChassisError> {
    let bad = |why: String| ChassisError::Refused(format!("the store {}: {why}", path.display()));
    let saved = json::parse(&std::fs::read_to_string(path).map_err(|e| bad(e.to_string()))?).map_err(|e| bad(e.to_string()))?;
    let mut out = Records::new();
    if let Some(records) = saved.get("records").and_then(json::Value::as_object) {
        for (name, value) in records.iter() {
            if let (Some(record), Some(h)) = (nv_type(name), value.as_str().filter(|h| !h.is_empty())) {
                out.insert(record, unhex(h).ok_or_else(|| bad(format!("the {name} record is not hexadecimal")))?);
            }
        }
    }
    Ok(out)
}

/// The control panel's selections as the service processor's store keeps them across
/// power-offs and runs: the keylock's position and the IPL type the next IPL takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelSelection {
    pub keylock: crate::config::Keylock,
    pub ipl_type: crate::config::IplType,
}

impl PanelSelection {
    /// The control panel as a new machine's stands, and as `init` keeps it: an IPL type D, in
    /// manual -- an install from the disc.
    pub const FACTORY: PanelSelection = PanelSelection { keylock: crate::config::Keylock::Manual, ipl_type: crate::config::IplType::D };
}

/// The store file's document as it stands, `None` when there is no file.
fn store_doc(path: &Path) -> Result<Option<json::Value>, ChassisError> {
    let bad = |why: String| ChassisError::Refused(format!("the store {}: {why}", path.display()));
    match std::fs::read_to_string(path) {
        Ok(text) => json::parse(&text).map(Some).map_err(|e| bad(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(bad(e.to_string())),
    }
}

/// The panel's selections the store file at `path` keeps, `None` when it keeps none (no store
/// yet, or one from before they were kept).
pub fn read_panel(path: &Path) -> Result<Option<PanelSelection>, ChassisError> {
    let Some(panel) = store_doc(path)?.and_then(|doc| doc.get("panel").cloned()) else { return Ok(None) };
    let word = |key: &str| panel.get(key).and_then(json::Value::as_str).unwrap_or("").to_string();
    match (word("keylock").parse(), word("ipl_type").parse()) {
        (Ok(keylock), Ok(ipl_type)) => Ok(Some(PanelSelection { keylock, ipl_type })),
        _ => Err(ChassisError::Refused(format!(
            "the store {}: its panel (keylock {:?}, IPL type {:?}) is not one this machine's control panel offers",
            path.display(),
            word("keylock"),
            word("ipl_type")
        ))),
    }
}

/// Keep the panel's selections in the store file at `path`, atomically, beside what it holds.
pub fn write_panel(path: &Path, panel: PanelSelection) -> Result<(), ChassisError> {
    let mut doc = match store_doc(path)? {
        Some(json::Value::Object(doc)) => doc,
        _ => json::Object::new(),
    };
    let mut selections = json::Object::new();
    selections.set("keylock", panel.keylock.name());
    selections.set("ipl_type", panel.ipl_type.letter());
    doc.set("panel", selections);
    write_doc(path, doc)
}

/// The battery clock's offset from the host's wall clock, in time-of-day units, as the store
/// file at `path` keeps it (`"battery": {"offset_units": "<decimal>", ...}`): what the system's
/// last time-of-day write established.  `None` when the store keeps none (no store yet, one from
/// before it was kept, or the clock never set).
pub fn read_battery(path: &Path) -> Result<Option<i128>, ChassisError> {
    let Some(battery) = store_doc(path)?.and_then(|doc| doc.get("battery").cloned()) else { return Ok(None) };
    let units = battery.get("offset_units").and_then(json::Value::as_str).unwrap_or("");
    match units.trim().parse::<i128>() {
        Ok(n) => Ok(Some(n)),
        Err(_) => Err(ChassisError::Refused(format!(
            "the store {}: its battery clock offset {units:?} is not a count of time-of-day units",
            path.display()
        ))),
    }
}

/// Keep the battery clock's offset in the store file at `path`, atomically, beside what it
/// holds: the units (exact, as text), the same in seconds for the reader, and when.  Zero is
/// kept as zero: the clock on the host's, which is what the offset reads unless the operator
/// set the time; anything else there without an operator's setting is a bug.
pub fn write_battery(path: &Path, offset_units: i128, set_at: &str) -> Result<(), ChassisError> {
    let mut doc = match store_doc(path)? {
        Some(json::Value::Object(doc)) => doc,
        _ => json::Object::new(),
    };
    let mut battery = json::Object::new();
    battery.set("offset_units", offset_units.to_string());
    battery.set("offset_seconds", offset_units as f64 / crate::clock::TOD_HZ as f64);
    battery.set("set_at", set_at);
    doc.set("battery", battery);
    write_doc(path, doc)
}

/// The key under which the store keeps the CISC service processor's system VPD: SP
/// 0x0A18..0x0A46 as the system last wrote it (function 0x51), in hex.  The SP serves it back
/// at every IPL, as its non-volatile storage probably does (as the licensed internal code's VPD
/// write implies).
const CISC_SYSTEM_VPD_KEY: &str = "cisc_system_vpd";

/// The serial number the store at `path` keeps (as `init` wrote it), `None` when it keeps none.
pub fn read_serial(path: &Path) -> Result<Option<String>, ChassisError> {
    Ok(store_doc(path)?.and_then(|d| d.get("serial").and_then(json::Value::as_str).map(str::to_string)))
}

/// The CISC system VPD the store at `path` keeps, `None` when it keeps none; one that is not
/// `len` bytes of hex is refused.
pub fn read_system_vpd(path: &Path, len: usize) -> Result<Option<Vec<u8>>, ChassisError> {
    let Some(doc) = store_doc(path)? else { return Ok(None) };
    let Some(kept) = doc.get(CISC_SYSTEM_VPD_KEY) else { return Ok(None) };
    let text = kept.get("area").and_then(json::Value::as_str).unwrap_or("");
    let area: Option<Vec<u8>> = (text.len() % 2 == 0).then(|| (0..text.len() / 2).map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()).collect()).flatten();
    match area {
        Some(a) if a.len() == len => Ok(Some(a)),
        _ => Err(ChassisError::Refused(format!("the store {}: {CISC_SYSTEM_VPD_KEY}.area is not {len} bytes of hex", path.display()))),
    }
}

/// Keep the CISC system VPD `area` the system wrote with `function` at `step` in the store at
/// `path`, beside everything else it holds.
pub fn write_system_vpd(path: &Path, area: &[u8], step: u64, function: u32) -> Result<(), ChassisError> {
    let mut doc = match store_doc(path)? {
        Some(json::Value::Object(doc)) => doc,
        _ => json::Object::new(),
    };
    let mut kept = json::Object::new();
    kept.set("at", "SP 0x0A18");
    kept.set("area", area.iter().map(|b| format!("{b:02x}")).collect::<String>().as_str());
    kept.set("written_by", format!("function {function:#06x}").as_str());
    kept.set("step", step);
    doc.set(CISC_SYSTEM_VPD_KEY, kept);
    write_doc(path, doc)
}

fn write_doc(path: &Path, doc: json::Object) -> Result<(), ChassisError> {
    let fail = |e: std::io::Error| ChassisError::Refused(format!("the store {}: {e}", path.display()));
    solstice_host::fs::write_whole(path, json::Value::Object(doc).dump_pretty(1).as_bytes()).map_err(fail)
}

/// Write a store file atomically: the records by name, and their human half before them.
/// `meta` is added after the records (when it was saved, or by what), and the panel's
/// selections and the battery clock's offset the file kept stay.  Returns the human half.
pub fn write_nv(
    path: &Path, records: &Records, meta: &[(&str, json::Value)],
) -> Result<Vec<(&'static str, String)>, ChassisError> {
    let kept = store_doc(path).ok().flatten();
    let panel = kept.as_ref().and_then(|doc| doc.get("panel").cloned());
    let battery = kept.as_ref().and_then(|doc| doc.get("battery").cloned());
    let info = describe_nv(records);
    let mut doc = json::Object::new();
    for (key, value) in &info {
        doc.set(key, value.as_str());
    }
    let mut by_name = json::Object::new();
    for (record, bytes) in records {
        if let Some(name) = nv_name(*record) {
            by_name.set(name, hex(bytes));
        }
    }
    doc.set("records", by_name);
    for (key, value) in meta {
        doc.set(key, value.clone());
    }
    if let Some(panel) = panel {
        doc.set("panel", panel);
    }
    if let Some(battery) = battery {
        doc.set("battery", battery);
    }
    write_doc(path, doc)?;
    Ok(info)
}

/// A system record (0x80 bytes) from a serial number ("PP-SSSSS": the plant, then the sequence;
/// or the same without the dash) and a system unique identifier (12 hexadecimal digits, two to a
/// byte, as the service tools show it).  A field not given is left zero.
pub fn encode_asset(serial: &str, unique_id: &str, machine_type: &str) -> Result<Vec<u8>, ChassisError> {
    let mut rec = vec![0u8; solstice_environment::placement::ASSET_RECORD_LENGTH];
    let encode = |s: &str| ebcdic::cp037_encode(s).map_err(|c| ChassisError::Asset(format!("{c:?} is not a character a record holds")));
    if !serial.is_empty() {
        let Serial { plant, sequence: seq } = Serial::parse(serial)?;
        rec[0x01..0x08].copy_from_slice(&encode(&format!("{seq:<7}"))?);
        rec[0x0a..0x0c].copy_from_slice(&encode(&plant)?);
        rec[0x24..0x28].copy_from_slice(&encode(machine_type)?);
    }
    if !unique_id.is_empty() {
        rec[0x28..0x2e].copy_from_slice(&parse_unique_id(unique_id)?);
        if serial.is_empty() {
            rec[0x24..0x28].copy_from_slice(&encode(machine_type)?);
        }
    }
    Ok(rec)
}

/// A serial number: the plant (2 characters) and the sequence (1 to 7), letters and digits,
/// upper case.  It prints as PP-SSSSS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Serial {
    pub plant: String,
    pub sequence: String,
}

impl Serial {
    /// A serial number as given: "PP-SSSSS", or the same without the dash, in either case.
    pub fn parse(serial: &str) -> Result<Serial, ChassisError> {
        let s = serial.trim().to_uppercase();
        let chars: Vec<char> = s.chars().collect();
        let (plant, sequence): (String, String) = match s.split_once('-') {
            Some((plant, seq)) => (plant.to_string(), seq.to_string()),
            None => (chars.iter().take(2).collect(), chars.iter().skip(2).collect()),
        };
        let alnum = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric());
        if plant.len() != 2 || !alnum(&plant) || !(1..=7).contains(&sequence.len()) || !alnum(&sequence) {
            return Err(ChassisError::Asset(format!(
                "serial '{serial}': want the plant (2 characters) and the sequence (1 to 7), as PP-SSSSS"
            )));
        }
        Ok(Serial { plant, sequence })
    }
}

impl std::fmt::Display for Serial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}", self.plant, self.sequence)
    }
}

/// A system unique ID as given: 12 hexadecimal digits, two to a byte, spaces and dashes ignored.
pub fn parse_unique_id(unique_id: &str) -> Result<[u8; 6], ChassisError> {
    let u: String = unique_id.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
    match unhex(&u).filter(|b| b.len() == 6) {
        Some(b) => Ok([b[0], b[1], b[2], b[3], b[4], b[5]]),
        None => Err(ChassisError::Asset(format!("unique id '{unique_id}': want 12 hexadecimal digits"))),
    }
}

/// The system unique IDs the licensed internal code keeps, as the operator reads them.
pub const UNIQUE_ID_RANGE: &str = "0004ABFExxxx, or 0004AC00xxxx to 0004AC1Fxxxx";

/// Whether the licensed internal code keeps the system unique ID `id`: its first four bytes are
/// 0004ABFE, or 0004AC00 to 0004AC1F; the last two are free.  It clears any other at every IPL
/// and asks for one again at every attended IPL.  One that begins 0004ABFE it keeps, but writes
/// back at a later IPL as 0004AC04 with the same last two bytes.
pub fn unique_id_accepted(id: &[u8; 6]) -> bool {
    let head = u32::from_be_bytes([id[0], id[1], id[2], id[3]]);
    head == 0x0004_abfe || (0x0004_ac00..=0x0004_ac1f).contains(&head)
}

/// The plant a serial number chosen by `init` names.
pub const FACTORY_PLANT: &str = "10";

/// The characters of the sequence of a serial number chosen by `init` (five of them).
pub const SERIAL_CHARACTERS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// A number below `n`, uniformly, from the bytes `random` gives (a byte that would bias the
/// choice is drawn again).
fn uniform(n: u8, random: &mut dyn FnMut() -> u8) -> u8 {
    let limit = 256 - 256 % u16::from(n);
    loop {
        let b = random();
        if u16::from(b) < limit {
            return b % n;
        }
    }
}

/// A system unique ID as a machine leaves the factory with: the first four bytes drawn
/// uniformly from 0004AC00 to 0004AC1F, which the licensed internal code keeps as they are
/// ([`unique_id_accepted`]; not 0004ABFE, which it rewrites), the last two at random.
pub fn factory_unique_id(random: &mut dyn FnMut() -> u8) -> [u8; 6] {
    [0x00, 0x04, 0xac, uniform(32, random), random(), random()]
}

/// A serial number as a machine leaves the factory with: plant 10, and a sequence of five
/// characters drawn uniformly from [`SERIAL_CHARACTERS`].
pub fn factory_serial(random: &mut dyn FnMut() -> u8) -> String {
    let mut seq = String::new();
    for _ in 0..5 {
        seq.push(char::from(SERIAL_CHARACTERS[usize::from(uniform(SERIAL_CHARACTERS.len() as u8, random))]));
    }
    format!("{FACTORY_PLANT}-{seq}")
}

/// A CISC machine's serial number as it leaves the factory: plant 10 and a sequence of seven
/// hex digits, the form the CISC service processor keeps packed in its system VPD.
pub fn factory_serial_cisc(random: &mut dyn FnMut() -> u8) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let seq: String = (0..7).map(|_| char::from(HEX[usize::from(uniform(16, random))])).collect();
    format!("{FACTORY_PLANT}-{seq}")
}

/// Random bytes from the operating system, one at a time, for `init` to choose a serial number
/// and system unique ID with.  The standard library keys each hasher state it makes with
/// randomness it takes from the operating system (on every platform it supports), so a word
/// hashed with a fresh state is a random word: no file to read, no crate beyond the standard
/// library, and nothing that can fail.  These are identifiers: not meant to be secure.
pub fn random_bytes() -> impl FnMut() -> u8 {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    let mut count = 0u64;
    let mut word = [0u8; 8];
    let mut left = 0;
    move || {
        if left == 0 {
            word = RandomState::new().hash_one(count).to_le_bytes();
            count = count.wrapping_add(1);
            left = word.len();
        }
        left -= 1;
        word[left]
    }
}

/// The store as a new chassis leaves the factory: the system record and the panel's copy of it,
/// carrying the serial number, the model's machine type ([`machine_type`]) and the unique ID (or
/// none: the service tools then ask for them), and the system unit's VPD carrying its model and
/// processor feature.
pub fn factory_nv(serial: &str, unique_id: &str, model: &str, feature: &str) -> Result<Records, ChassisError> {
    factory_nv_typed(serial, unique_id, machine_type(model), model, feature)
}

/// [`factory_nv`] for a machine of type `machine_type` (each CISC model declares its own:
/// [`crate::config::CiscModel::machine_type`]).
pub fn factory_nv_typed(serial: &str, unique_id: &str, machine_type: &str, model: &str, feature: &str) -> Result<Records, ChassisError> {
    let mut out = Records::new();
    if !serial.is_empty() || !unique_id.is_empty() {
        let rec = encode_asset(serial, unique_id, machine_type)?;
        out.insert(NV_SYSTEM, rec.clone());
        out.insert(NV_PANEL, rec);
    }
    if !model.trim().is_empty() || !feature.trim().is_empty() {
        let mut unit = vec![0u8; UNIT_RECORD_LENGTH];
        for ((name, off), value) in UNIT_FIELDS.iter().zip([model, feature]) {
            if !value.trim().is_empty() {
                unit[*off..off + 4].copy_from_slice(&unit_field(value, name)?);
            }
        }
        out.insert(NV_UNIT, unit);
    }
    Ok(out)
}


/// The service processor's store as the chassis kept it, and what power-on did with it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NvLoad {
    pub path: PathBuf,
    pub records: Records,
    /// (record, real, bytes) written in.
    pub supplied: Vec<(&'static str, u64, usize)>,
    /// Why nothing was written in.
    pub refused: Option<String>,
    /// (field, the store's value, the declaration's) where the chassis declares otherwise.
    pub followed: Vec<(&'static str, String, String)>,
}

impl NvLoad {
    /// One line for the operator: what the store held and what power-on did with it.
    pub fn summary(&self) -> String {
        if let Some(refused) = &self.refused {
            return format!("The service processor's store {} was not written in: {refused}.", self.path.display());
        }
        let follows: String = self
            .followed
            .iter()
            .map(|(name, was, now)| {
                format!(
                    "; the chassis declares {name} {now} where the store held {was}, and the store now follows the \
                     declaration"
                )
            })
            .collect();
        let info = describe_nv(&self.records);
        let (serial, system_id) = (described(&info, "serial"), described(&info, "system_id"));
        if serial.is_none() && system_id.is_none() {
            return format!(
                "The service processor knows no identity (factory blank): the service tools ask for the serial \
                 number and unique identifier{follows}."
            );
        }
        let asked = |what: &str| format!("none (the service tools ask for the {what} at an attended IPL)");
        let mut out = format!(
            "The service processor's store came from {}: serial {}, type {}, system ID {}",
            self.path.display(),
            serial.map_or_else(|| asked("serial number"), str::to_string),
            described(&info, "type").unwrap_or(""),
            system_id.map_or_else(|| asked("unique identifier"), str::to_string)
        );
        for (key, what) in [("model", "model"), ("feature", "processor feature"), ("load_source", "load-source disk")] {
            if let Some(value) = described(&info, key) {
                out.push_str(&format!(", {what} {value}"));
            }
        }
        format!("{out}{follows}.")
    }
}

/// The pages attached to the processor, as disjoint sorted ranges.
#[derive(Clone, Debug, Default)]
struct Mapped(Vec<(u64, u64)>);

impl Mapped {
    fn contains(&self, page: u64) -> bool {
        let i = self.0.partition_point(|(lo, _)| *lo <= page);
        i > 0 && page < self.0[i - 1].1
    }

    fn add(&mut self, lo: u64, hi: u64) {
        let i = self.0.partition_point(|(l, _)| *l < lo);
        self.0.insert(i, (lo, hi));
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.0.len());
        for (lo, hi) in self.0.drain(..) {
            match merged.last_mut() {
                Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
                _ => merged.push((lo, hi)),
            }
        }
        self.0 = merged;
    }
}

/// Main store, one per IPL.  The guest is handed to each act; this keeps what it mapped.
pub struct MainStore {
    pub decl: ChassisDeclaration,
    /// The storage page the system maps by.
    pub page: u64,
    mapped: Mapped,
    /// The host buffers behind the ranges attached, each (real base, its bytes).  The processor
    /// holds a pointer into every one: none is touched here after it is attached, and none is
    /// dropped before the machine.
    regions: Vec<(u64, solstice_host::memory::ZeroedBuffer)>,
    /// (pc, real, size, access) outside main store.
    pub faults: Vec<(u64, u64, u64, String)>,
    /// Main-store pages touched but not attached.
    pub ram_pages: std::collections::BTreeSet<u64>,
}

impl MainStore {
    pub fn new(decl: ChassisDeclaration) -> MainStore {
        MainStore {
            decl,
            page: PAGE,
            mapped: Mapped::default(),
            regions: Vec::new(),
            faults: Vec::new(),
            ram_pages: std::collections::BTreeSet::new(),
        }
    }

    // -- main store -----------------------------------------------------------------------

    pub fn main_store_bytes(&self) -> u64 {
        self.decl.main_store_mb * MB
    }

    /// Attach `[lo, hi)` as one new host buffer of zeros.  The buffer costs host memory only as
    /// its pages are touched; a large one is on huge pages where the host has them
    /// ([`solstice_host::memory::ZeroedBuffer`]).
    fn attach(&mut self, g: &mut dyn Guest, lo: u64, hi: u64) {
        let mut buf = solstice_host::memory::ZeroedBuffer::new((hi - lo) as usize);
        // SAFETY: the buffer is kept in `regions` for the life of the chassis, which the machine
        // does not outlive, and is never read, written or resized here once attached.
        unsafe { g.attach(lo, buf.as_mut_ptr(), hi - lo) };
        self.regions.push((lo, buf));
        self.mapped.add(lo, hi);
    }

    /// Attach all of main store as ONE host buffer.  Returns its size, or `None` when the
    /// declaration maps on demand instead.
    pub fn map_main_store(&mut self, g: &mut dyn Guest) -> Option<u64> {
        if !self.decl.map_main_store_whole {
            return None;
        }
        let size = self.main_store_bytes();
        self.attach(g, 0, size);
        Some(size)
    }

    /// Attach `[addr, addr + size)` where it is not attached yet -- contiguous pages in one
    /// host buffer each -- and write `data` there as the placer.  True when anything new was
    /// attached.
    pub fn map_range(&mut self, g: &mut dyn Guest, addr: u64, size: u64, data: Option<&[u8]>) -> Result<bool, ChassisError> {
        let pg = self.page;
        let (lo, hi) = (addr & !(pg - 1), (addr + size + pg - 1) & !(pg - 1));
        let mut run: Option<u64> = None;
        let mut mapped_any = false;
        let mut p = lo;
        while p <= hi {
            let needed = p < hi && !self.mapped.contains(p);
            match run {
                None if needed => run = Some(p),
                Some(start) if !needed => {
                    self.attach(g, start, p);
                    run = None;
                    mapped_any = true;
                }
                _ => {}
            }
            p += pg;
        }
        if let Some(data) = data.filter(|d| !d.is_empty()) {
            // source 4: the placer, for the tag-loss ledger
            write(g, addr, data, Some(4))?;
        }
        Ok(mapped_any)
    }

    /// A real access beyond main store: ledgered.  True when the declaration stops the run.
    pub fn out_of_bounds(&mut self, pc: u64, addr: u64, size: u64, access: &str) -> bool {
        self.faults.push((pc, addr, size, access.to_string()));
        self.decl.stop_out_of_bounds
    }

}

/// The service processor's non-volatile store, as the machine directory keeps it: the run's,
/// whichever IPL is writing to it.  The counts are of the IPL in progress.
pub struct NvStore {
    pub decl: ChassisDeclaration,
    /// The store's records written in at power-on.
    pub supplied: Records,
    /// Records the store took this IPL.
    pub writes: u64,
    /// Where the store is kept.
    pub kept_at: Option<PathBuf>,
    /// Saves that failed (the run goes on).
    pub failed: u64,
    /// Keeps that reached the disk this IPL.
    pub keeps: u64,
    /// The service processor's write generation the store on disk holds: the host keeps the
    /// store when the processor's generation is past it (whichever path -- the interface or the
    /// bus -- the write came in on).  The run's own, not kept in the state.
    pub persisted_generation: u64,
    /// The records the store on disk holds, at `persisted_generation`: what a keep compares
    /// against to name the records that changed.  The run's own, not kept in the state.
    pub on_disk: Records,
    /// The generation the last keep failed at: a lap does not try it again until the
    /// processor's generation moves past it.  The run's own, not kept in the state.
    pub failed_generation: Option<u64>,
}

impl NvStore {
    pub fn new(decl: ChassisDeclaration) -> NvStore {
        NvStore {
            decl,
            supplied: Records::new(),
            writes: 0,
            kept_at: None,
            failed: 0,
            keeps: 0,
            persisted_generation: 0,
            on_disk: Records::new(),
            failed_generation: None,
        }
    }

    pub fn nv_path(&self) -> Option<PathBuf> {
        self.decl.nv_dir.as_ref().map(|d| d.join(&self.decl.nv_file))
    }

    /// How many records the service processor has written that the store on disk does not yet
    /// reflect, at the processor's write generation `generation` (`service_processor_nv_generation`).
    /// Nonzero is the host's signal to keep the store; a record written on any path -- the
    /// interface object or the CE bus -- counts here exactly once.
    pub fn unkept(&self, generation: u64) -> u64 {
        generation.saturating_sub(self.persisted_generation)
    }

    /// Whether a lap keeps the store at `generation`: records are unkept, and the last keep did
    /// not fail at this same generation (a failed keep is tried again once another record is
    /// written, or when the run ends).
    pub fn due(&self, generation: u64) -> bool {
        self.unkept(generation) != 0 && self.failed_generation != Some(generation)
    }

    /// The store the chassis supplied at power-on is what the disk holds, `records` at write
    /// generation `generation`: the baseline the run writes from (loading the store is not a
    /// write).
    pub fn disk_reflects(&mut self, generation: u64, records: &Records) {
        self.persisted_generation = generation;
        self.on_disk = records.clone();
        self.failed_generation = None;
    }

    /// The record types whose bytes in `records` differ from the store on disk, or that the
    /// disk holds and `records` does not.
    pub fn changed(&self, records: &Records) -> Vec<u32> {
        let mut types: Vec<u32> = records.iter().filter(|(t, r)| self.on_disk.get(t) != Some(r)).map(|(t, _)| *t).collect();
        types.extend(self.on_disk.keys().filter(|t| !records.contains_key(t)));
        types.sort_unstable();
        types
    }

    /// The store now holds `records`, written up to `generation`, kept at `path` (`None`: the
    /// keep had nowhere to go, persistence off): the generation it reflects moves there, the
    /// records it gained are added to the run's tally, and a keep that reached the disk is
    /// counted.  Returns the record types that changed.
    pub fn kept(&mut self, generation: u64, records: &Records, path: Option<PathBuf>) -> Vec<u32> {
        let changed = self.changed(records);
        self.writes += self.unkept(generation);
        self.persisted_generation = generation;
        self.on_disk = records.clone();
        self.failed_generation = None;
        if path.is_some() {
            self.keeps += 1;
            self.kept_at = path;
        }
        changed
    }

    /// The keep at `generation` did not reach the disk: the generation the disk holds stays
    /// where it is, and a lap tries again only once the processor's generation moves past it.
    pub fn keep_failed(&mut self, generation: u64) {
        self.failed += 1;
        self.failed_generation = Some(generation);
    }

    /// The service processor's store as the chassis keeps it, or `None` when persistence is
    /// off.
    pub fn load_nv(&self) -> Result<Option<NvLoad>, ChassisError> {
        let (true, Some(path)) = (self.decl.persist_nv, self.nv_path()) else {
            return Ok(None);
        };
        if path.exists() {
            return Ok(Some(NvLoad { records: read_nv(&path)?, path, ..NvLoad::default() }));
        }
        Ok(Some(NvLoad { path, ..NvLoad::default() }))
    }

    /// The chassis's declared model and processor feature are the hardware: where the store's
    /// copy of the system unit's VPD says otherwise, the store follows the declaration (as a
    /// service processor re-reads the VPD of a replaced part).  A field the chassis does not
    /// declare keeps the store's value.  True when anything changed (`got.followed` says what).
    pub fn follow_declaration(&self, got: &mut NvLoad) -> Result<bool, ChassisError> {
        let Some(mut unit) = got.records.get(&NV_UNIT).filter(|u| !u.is_empty()).cloned() else { return Ok(false) };
        if unit.len() < UNIT_RECORD_LENGTH {
            unit.resize(UNIT_RECORD_LENGTH, 0);
        }
        for ((name, off), value) in UNIT_FIELDS.iter().zip([&self.decl.model, &self.decl.feature]) {
            if value.trim().is_empty() {
                continue;
            }
            let want = unit_field(value, name)?;
            if unit[*off..off + 4] != want {
                let was = text(&unit[*off..off + 4]);
                got.followed.push((name, if was.is_empty() { "(none)".to_string() } else { was }, value.trim().to_string()));
                unit[*off..off + 4].copy_from_slice(&want);
            }
        }
        got.records.insert(NV_UNIT, unit);
        Ok(!got.followed.is_empty())
    }

    /// The panel's selections the store keeps, `None` when it keeps none or persistence is off.
    pub fn load_panel(&self) -> Result<Option<PanelSelection>, ChassisError> {
        match (self.decl.persist_nv, self.nv_path()) {
            (true, Some(path)) => read_panel(&path),
            _ => Ok(None),
        }
    }

    /// Keep the panel's selections in the store, beside its records.  Returns the path, or
    /// `None` when persistence is off.
    pub fn save_panel(&self, panel: PanelSelection) -> Result<Option<PathBuf>, ChassisError> {
        let (true, Some(dir), Some(path)) = (self.decl.persist_nv, self.decl.nv_dir.as_ref(), self.nv_path()) else {
            return Ok(None);
        };
        std::fs::create_dir_all(dir).map_err(|e| ChassisError::Refused(format!("{}: {e}", dir.display())))?;
        write_panel(&path, panel)?;
        Ok(Some(path))
    }

    /// The battery clock's offset the store keeps, `None` when it keeps none or persistence is off.
    pub fn load_battery(&self) -> Result<Option<i128>, ChassisError> {
        match (self.decl.persist_nv, self.nv_path()) {
            (true, Some(path)) => read_battery(&path),
            _ => Ok(None),
        }
    }

    /// Keep the battery clock's offset in the store, beside its records.  Returns the path, or
    /// `None` when persistence is off.
    pub fn save_battery(&self, offset_units: i128, set_at: &str) -> Result<Option<PathBuf>, ChassisError> {
        let (true, Some(dir), Some(path)) = (self.decl.persist_nv, self.decl.nv_dir.as_ref(), self.nv_path()) else {
            return Ok(None);
        };
        std::fs::create_dir_all(dir).map_err(|e| ChassisError::Refused(format!("{}: {e}", dir.display())))?;
        write_battery(&path, offset_units, set_at)?;
        Ok(Some(path))
    }

    /// Keep the store in the machine's storage/, atomically -- each time the service processor
    /// takes a record.  `now` is when, as the store's file says it.  Returns the path, or `None`
    /// when persistence is off.
    pub fn save_nv(&self, records: &Records, step: Step, now: json::Value) -> Result<Option<PathBuf>, ChassisError> {
        let (true, Some(dir), Some(path)) = (self.decl.persist_nv, self.decl.nv_dir.as_ref(), self.nv_path()) else {
            return Ok(None);
        };
        std::fs::create_dir_all(dir).map_err(|e| ChassisError::Refused(format!("{}: {e}", dir.display())))?;
        write_nv(&path, records, &[("saved_step", json::Value::from(step)), ("saved_at", now)])?;
        Ok(Some(path))
    }
}

/// Guest storage as the environment places into it: the machine's write, with main store
/// attached on demand where nothing is attached yet.
pub struct Placing<'a> {
    pub store: &'a mut MainStore,
    pub m: &'a mut Machine,
}

impl Storage for Placing<'_> {
    fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String> {
        Guest::read_real(self.m, real, n)
    }

    fn place(&mut self, real: u64, data: &[u8]) -> Result<(), String> {
        self.store.map_range(&mut *self.m, real, data.len() as u64, Some(data)).map(|_| ()).map_err(|e| e.message().to_string())
    }

    fn write(&mut self, real: u64, data: &[u8], source: Option<u8>) -> Result<(), String> {
        self.m.host_write(real, data, source)
    }
}


// -- the state file (`solstice_formats::state`)
impl NvStore {
    /// The store's records as supplied and its ledger: the first part of the state's section
    /// (main store's ledgers follow it, [`MainStore::save_state`]).
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.supplied);
        w.u64(self.writes);
        w.put(&self.kept_at);
        w.u64(self.failed);
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.supplied = r.get()?;
        self.writes = r.u64()?;
        self.kept_at = r.get()?;
        self.failed = r.u64()?;
        Ok(())
    }
}

impl MainStore {
    /// Main store's ledgers; its bytes are the processor's section (`MEM_`), its extents
    /// attached by the build.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.faults);
        w.put(&self.ram_pages);
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.faults = r.get()?;
        self.ram_pages = r.get()?;
        Ok(())
    }

    /// The storage the build has not attached of `extents` (beyond main store), attached as
    /// zeros: the state's bytes are written over them.
    pub fn attach_saved(&mut self, g: &mut dyn Guest, extents: &[(u64, u64)]) {
        for &(lo, hi) in extents {
            if !self.mapped.contains(lo) {
                self.attach(g, lo, hi);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_environment::placement::{Declaration, Image, Layout, Placement};
    use solstice_media::profile;

    /// The store keeps the panel's selections beside its records: a records save leaves them,
    /// and a selection the panel does not offer is refused.
    #[test]
    fn the_store_keeps_the_panel_beside_its_records() {
        use crate::config::{IplType, Keylock};
        let dir = std::env::temp_dir().join(format!("solstice-store-panel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(NV_FILE);
        assert_eq!(read_panel(&path).unwrap(), None, "no store yet");
        write_nv(&path, &Records::new(), &[]).unwrap();
        assert_eq!(read_panel(&path).unwrap(), None, "a store from before the panel was kept");
        let panel = PanelSelection { keylock: Keylock::Manual, ipl_type: IplType::D };
        write_panel(&path, panel).unwrap();
        assert_eq!(read_panel(&path).unwrap(), Some(panel));
        let mut records = Records::new();
        records.insert(NV_UNIT, vec![0x5a; UNIT_RECORD_LENGTH]);
        write_nv(&path, &records, &[("saved_step", json::Value::from(5u64))]).unwrap();
        assert_eq!((read_panel(&path).unwrap(), read_nv(&path).unwrap()), (Some(panel), records), "the records saved, the panel kept");
        // the battery clock's offset rides beside both, exact, and a records save leaves it too
        assert_eq!(read_battery(&path).unwrap(), None, "the clock never set");
        write_battery(&path, -14_336_000_000, "2026-10-11 18:50:00").unwrap();
        assert_eq!(read_battery(&path).unwrap(), Some(-14_336_000_000));
        write_nv(&path, &Records::new(), &[("saved_step", json::Value::from(6u64))]).unwrap();
        assert_eq!((read_battery(&path).unwrap(), read_panel(&path).unwrap()), (Some(-14_336_000_000), Some(panel)), "the records saved, both kept");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"offset_seconds\": -3.5"), "{text}");
        std::fs::write(&path, r#"{"panel": {"keylock": "secure", "ipl_type": "B"}}"#).unwrap();
        assert!(read_panel(&path).unwrap_err().message().contains("is not one this machine's control panel offers"));
        std::fs::write(&path, r#"{"battery": {"offset_units": "soon"}}"#).unwrap();
        assert!(read_battery(&path).unwrap_err().message().contains("is not a count of time-of-day units"));
        // back on the host's clock: the store keeps the zero, the invariant of a clock in sync
        write_battery(&path, 7, "x").unwrap();
        write_battery(&path, 0, "2026-10-11 19:40:00").unwrap();
        assert_eq!(read_battery(&path).unwrap(), Some(0), "a zero offset is kept as zero");
        crate::remove_test_dir(&dir);
    }
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// Guest storage a test fills by hand: bytes by real address, zero where nothing was put.
    #[derive(Default)]
    struct Storage {
        bytes: RefCell<HashMap<u64, u8>>,
        writes: RefCell<Vec<(u64, usize, Option<u8>)>>,
        attached: RefCell<Vec<(u64, u64)>>,
    }

    impl Storage {
        fn put(&self, real: u64, data: &[u8]) {
            for (i, b) in data.iter().enumerate() {
                self.bytes.borrow_mut().insert(real + i as u64, *b);
            }
        }

        /// A pointer as the image holds one: the real address with the high bit set.
        fn point(&self, at: u64, to: u64) {
            self.put(at, &(if to == 0 { 0 } else { to | 1 << 63 }).to_be_bytes());
        }

        fn get(&self, real: u64, n: usize) -> Vec<u8> {
            Guest::read_real(self, real, n).unwrap()
        }
    }

    impl Guest for Storage {
        fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String> {
            Ok((0..n as u64).map(|i| *self.bytes.borrow().get(&(real + i)).unwrap_or(&0)).collect())
        }

        fn host_write(&mut self, real: u64, data: &[u8], source: Option<u8>) -> Result<(), String> {
            self.writes.borrow_mut().push((real, data.len(), source));
            self.put(real, data);
            Ok(())
        }

        unsafe fn attach(&mut self, lo: u64, _ptr: *mut u8, len: u64) {
            self.attached.borrow_mut().push((lo, lo + len));
        }
    }

    /// The chassis's main store over that storage, as the environment places into it.
    struct Placing<'a>(&'a mut MainStore, &'a mut Storage);

    impl solstice_environment::placement::Storage for Placing<'_> {
        fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String> {
            Guest::read_real(self.1, real, n)
        }

        fn place(&mut self, real: u64, data: &[u8]) -> Result<(), String> {
            self.0.map_range(&mut *self.1, real, data.len() as u64, Some(data)).map(|_| ()).map_err(|e| e.message().to_string())
        }

        fn write(&mut self, real: u64, data: &[u8], source: Option<u8>) -> Result<(), String> {
            self.1.host_write(real, data, source)
        }
    }

    fn declaration() -> ChassisDeclaration {
        ChassisDeclaration {
            main_store_mb: 128,
            instruction_rate: 51_200_000,
            processor_version: 0x0033_0000,
            processor_id: 0,
            model: String::new(),
            feature: String::new(),
            map_main_store_whole: false,
            stop_out_of_bounds: true,
            nv_dir: None,
            persist_nv: false,
            nv_file: NV_FILE.to_string(),
        }
    }

    #[test]
    fn ranges_are_attached_once_in_runs_of_pages() {
        let mut s = Storage::default();
        let mut ch = MainStore::new(declaration());
        assert_eq!(ch.map_main_store(&mut s), None, "this declaration maps on demand");
        assert!(ch.map_range(&mut s, 0x1800, 0x1000, Some(b"xy")).unwrap());
        assert_eq!(*s.attached.borrow(), [(0x1000, 0x3000)]);
        assert_eq!(s.get(0x1800, 2), b"xy");
        assert!(!ch.map_range(&mut s, 0x2ff0, 0x10, None).unwrap(), "already attached");
        // a range that straddles what is attached attaches the gaps on either side
        assert!(ch.map_range(&mut s, 0x0800, 0x4000, None).unwrap());
        assert_eq!(*s.attached.borrow(), [(0x1000, 0x3000), (0x0, 0x1000), (0x3000, 0x5000)]);
        let mut whole = declaration();
        whole.map_main_store_whole = true;
        let (mut s, mut ch) = (Storage::default(), MainStore::new(whole));
        assert_eq!(ch.map_main_store(&mut s), Some(128 << 20));
        assert!(!ch.map_range(&mut s, 0x7ff_f000, 0x1000, None).unwrap());
        assert!(ch.out_of_bounds(0x100, 0x900_0000, 4, "load"));
        assert_eq!(ch.faults, [(0x100, 0x900_0000, 4, "load".to_string())]);
        // the environment's placement attaches the pages it writes, as the placer
        let mut p = Placement::new(Image { layout: Layout::from_profile(profile::default()).unwrap(), ..Image::default() }, Declaration { processor_counter: Some(-1), ..Declaration::default() });
        let (mut s, mut ch) = (Storage::default(), MainStore::new(declaration()));
        p.declare_ipl(&mut Placing(&mut ch, &mut s), false).unwrap();
        let counter = p.layout().processor_counter;
        assert_eq!(s.get(counter, 8), [0xff; 8]);
        assert!(s.writes.borrow().iter().all(|(_, _, source)| *source == Some(4)));
        assert!(s.attached.borrow().contains(&(counter & !(PAGE - 1), (counter & !(PAGE - 1)) + PAGE)));
    }

    #[test]
    fn a_system_record_carries_the_serial_the_type_and_the_unique_id() {
        let rec = encode_asset("10-12345", "0123 4567-89ab", REFERENCE_MACHINE_TYPE).unwrap();
        assert_eq!(rec.len(), 0x80);
        assert_eq!(decode_asset(&rec), ("10-12345".to_string(), "9401".to_string(), "0123456789ab".to_string()));
        assert_eq!(decode_asset(&encode_asset("ab1234567", "", REFERENCE_MACHINE_TYPE).unwrap()).0, "AB-1234567");
        let only_id = encode_asset("", "AABBCCDDEEFF", REFERENCE_MACHINE_TYPE).unwrap();
        assert_eq!(text(&only_id[0x24..0x28]), "9401");
        for (serial, id, part) in [
            ("1-2345", "", "serial '1-2345': want the plant (2 characters) and the sequence (1 to 7), as PP-SSSSS"),
            ("10-12345678", "", "want the plant"),
            ("10-12 45", "", "want the plant"),
            ("", "12345", "unique id '12345': want 12 hexadecimal digits"),
            ("", "0123456789xy", "want 12 hexadecimal digits"),
        ] {
            match encode_asset(serial, id, REFERENCE_MACHINE_TYPE) {
                Err(ChassisError::Asset(message)) => assert!(message.contains(part), "{message}"),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(ChassisError::from(unit_field("12345", "model").unwrap_err()).message(), "model '12345': the field is 4 characters");
    }

    /// A random source that gives `bytes` (and no more).
    fn bytes(bytes: &[u8]) -> impl FnMut() -> u8 + '_ {
        let mut it = bytes.iter();
        move || *it.next().expect("no more bytes")
    }

    #[test]
    fn the_licensed_internal_code_keeps_a_unique_id_from_0004abfe_or_0004ac00_to_0004ac1f() {
        let id = |s: &str| parse_unique_id(s).unwrap();
        for kept in ["0004ABFE0000", "0004abfeffff", "0004AC000000", "0004AC1FFFFF", "0004AC10 1234"] {
            assert!(unique_id_accepted(&id(kept)), "{kept}");
        }
        for cleared in ["0004ABFD0000", "0004ABFF0000", "0004AC200000", "0005AC000000", "0123456789AB", "000000000000", "0A1B2C3D4E5F"] {
            assert!(!unique_id_accepted(&id(cleared)), "{cleared}");
        }
        assert_eq!(parse_unique_id("0004AC00123").unwrap_err().message(), "unique id '0004AC00123': want 12 hexadecimal digits");
    }

    #[test]
    fn a_factory_unique_id_is_one_the_licensed_internal_code_keeps_as_it_is_drawn_uniformly() {
        assert_eq!(factory_unique_id(&mut bytes(&[0, 0x12, 0x34])), [0x00, 0x04, 0xac, 0x00, 0x12, 0x34]);
        assert_eq!(factory_unique_id(&mut bytes(&[31, 0xff, 0xff])), [0x00, 0x04, 0xac, 0x1f, 0xff, 0xff]);
        assert_eq!(factory_unique_id(&mut bytes(&[32 + 5, 1, 2])), [0x00, 0x04, 0xac, 0x05, 1, 2]);
        // every byte gives a head the code keeps as it is, each head from the same number of bytes
        let mut heads = std::collections::BTreeMap::new();
        for b in 0..=255u8 {
            let id = factory_unique_id(&mut bytes(&[b, 0, 0]));
            assert!(unique_id_accepted(&id) && id[..4] != [0x00, 0x04, 0xab, 0xfe], "{b}");
            *heads.entry(id[..4].to_vec()).or_insert(0) += 1;
        }
        assert_eq!(heads.len(), 32);
        assert!(heads.values().all(|n| *n == 8), "{heads:?}");
    }

    #[test]
    fn a_factory_serial_is_plant_10_and_five_characters_drawn_uniformly() {
        assert_eq!(factory_serial(&mut bytes(&[0, 9, 10, 35, 36 + 1])), "10-09AZ1");
        // 252 and up would favour some characters: drawn again
        assert_eq!(factory_serial(&mut bytes(&[252, 255, 14, 37, 12, 7, 0])), "10-E1C70");
        let mut counts = [0; 36];
        for b in 0..252u8 {
            let serial = factory_serial(&mut bytes(&[b, 0, 0, 0, 0]));
            counts[SERIAL_CHARACTERS.iter().position(|c| *c == serial.as_bytes()[3]).unwrap()] += 1;
        }
        assert!(counts.iter().all(|n| *n == 7), "{counts:?}");
        let serial = factory_serial(&mut bytes(&[5, 6, 7, 8, 9]));
        assert_eq!(decode_asset(&encode_asset(&serial, "", REFERENCE_MACHINE_TYPE).unwrap()).0, serial, "the store carries it");
    }

    #[test]
    fn the_operating_systems_random_bytes_vary_and_give_ids_and_serials_in_range() {
        let mut host = random_bytes();
        let drawn: Vec<u8> = (0..64).map(|_| host()).collect();
        let distinct: std::collections::BTreeSet<u8> = drawn.iter().copied().collect();
        // 64 random bytes with fewer than 16 distinct values: about 1 in 10^38
        assert!(distinct.len() >= 16, "{drawn:?}");
        let mut other = random_bytes();
        assert_ne!(drawn, (0..64).map(|_| other()).collect::<Vec<u8>>(), "a fresh source draws other bytes");
        for _ in 0..100 {
            assert!(unique_id_accepted(&factory_unique_id(&mut host)));
            let serial = factory_serial(&mut host);
            assert!(serial.starts_with("10-") && serial[3..].bytes().all(|c| SERIAL_CHARACTERS.contains(&c)), "{serial}");
        }
    }

    #[test]
    fn a_store_with_the_unique_id_and_no_serial_says_the_service_tools_ask_for_the_serial() {
        let records = factory_nv("", "0004AC001234", "150", "2270").unwrap();
        assert_eq!(decode_asset(&records[&NV_SYSTEM]), (String::new(), "9401".to_string(), "0004ac001234".to_string()));
        let load = NvLoad { path: PathBuf::from("/m/sp-nvram.json"), records, ..NvLoad::default() };
        assert_eq!(
            load.summary(),
            "The service processor's store came from /m/sp-nvram.json: serial none (the service tools ask for the serial \
             number at an attended IPL), type 9401, system ID 0004ac001234, model 150, processor feature 2270."
        );
        let load = NvLoad { records: factory_nv("10-12345", "", "", "").unwrap(), ..load };
        assert!(load.summary().contains("serial 10-12345, type 9401, system ID none (the service tools ask for the unique identifier at an attended IPL)."), "{}", load.summary());
        assert_eq!(decode_asset(&[0u8; 0x80]), (String::new(), String::new(), String::new()));
    }

    #[test]
    fn the_store_is_described_written_and_read_back() {
        let mut records = factory_nv("10-12345", "0123456789ab", "150", "2270").unwrap();
        assert_eq!(records.keys().copied().collect::<Vec<_>>(), [NV_UNIT, NV_SYSTEM, NV_PANEL]);
        assert_eq!(unique_id_of(&records), Some([0x01, 0x23, 0x45, 0x67, 0x89, 0xab]));
        let want = |ls: bool| {
            let mut v = vec![("model", "150".to_string()), ("feature", "2270".to_string()), ("serial", "10-12345".to_string()),
                             ("type", "9401".to_string()), ("system_id", "0123456789ab".to_string())];
            if ls {
                v.push(("load_source", "6607-050 68-12345".to_string()));
            }
            v
        };
        assert_eq!(describe_nv(&records), want(false));
        // the system record names the load-source disk once the system has written it
        let system = records.get_mut(&NV_SYSTEM).unwrap();
        system.resize(0x100, 0);
        system[0x40..0x44].copy_from_slice(&ebcdic::cp037_encode("6607").unwrap());
        system[0x48..0x4b].copy_from_slice(&ebcdic::cp037_encode("050").unwrap());
        system[0x4e..0x58].copy_from_slice(&ebcdic::cp037_encode("68-12345  ").unwrap());
        assert_eq!(describe_nv(&records), want(true));

        let dir = std::env::temp_dir().join(format!("solstice-chassis-nv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(NV_FILE);
        write_nv(&path, &records, &[("source", json::Value::from("a test"))]).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.starts_with("{\n \"model\": \"150\",\n \"feature\": \"2270\",\n \"serial\": \"10-12345\",\n \"type\": \"9401\",\n \"system_id\": \"0123456789ab\",\n \"load_source\": \"6607-050 68-12345\",\n \"records\": {\n  \"unit\": \""));
        assert!(written.ends_with("\"\n },\n \"source\": \"a test\"\n}"));
        assert_eq!(read_nv(&path).unwrap(), records);

        // a blank factory store knows no identity
        assert!(factory_nv("", "", "", "").unwrap().is_empty());
        assert_eq!(unique_id_of(&Records::new()), None);
        assert!(describe_nv(&factory_nv("", "", "150", "").unwrap()) == vec![("model", "150".to_string())]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    const AREA: u64 = 0x10_0000;
    const PARMS: u64 = 0x10_0580;
    const VPD: u64 = 0x10_0500;

    /// Storage whose boot control block names a hypervisor area with its two slots filled.
    fn image(area: u64, parms: u64, vpd: u64) -> Storage {
        let (s, lay) = (Storage::default(), Layout::from_profile(profile::default()).unwrap());
        s.point(lay.hypervisor_area_pointer, area);
        if area != 0 {
            s.point(area + lay.ipl_parameters_slot, parms);
            s.point(area + lay.system_vpd_slot, vpd);
        }
        s
    }

    #[test]
    fn power_on_writes_the_store_into_the_buffers_the_system_reads_it_from() {
        let dir = std::env::temp_dir().join(format!("solstice-chassis-supply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lay = Layout::from_profile(profile::default()).unwrap();
        let mut s = image(AREA, PARMS, VPD);
        let (hw, op) = (0x10_1000, 0x10_2000);
        s.point(AREA + lay.asset_record_slots.0, hw);
        s.point(AREA + lay.asset_record_slots.1, op);
        let mut d = declaration();
        d.nv_dir = Some(dir.clone());
        d.persist_nv = true;
        d.model = "170".into();
        let (mut ch, mut nv) = (MainStore::new(d.clone()), NvStore::new(d));
        let placement = Placement::new(Image { layout: lay, ..Image::default() }, Declaration::default());

        // no store yet: a blank one, and the operator is told the service tools will ask
        let mut got = nv.load_nv().unwrap().unwrap();
        assert!(got.records.is_empty());
        assert!(got.summary().starts_with("The service processor knows no identity (factory blank)"));

        // a store whose unit record says model 150: the chassis declares 170, and the store follows
        write_nv(&dir.join(NV_FILE), &factory_nv("10-12345", "0123456789ab", "150", "2270").unwrap(), &[]).unwrap();
        got = nv.load_nv().unwrap().unwrap();
        assert!(nv.follow_declaration(&mut got).unwrap());
        assert_eq!(got.followed, [("model", "150".to_string(), "170".to_string())]);
        let supply = placement.supply_nv(&mut Placing(&mut ch, &mut s), &got.records).unwrap();
        got.supplied = supply.supplied;
        got.refused = supply.refused;
        assert_eq!(got.supplied, [("system", hw, 0x80), ("panel", op, 0x80), ("unit", VPD + 0x1c, 0x64)]);
        assert_eq!(text(&s.get(VPD + 0x31, 4)), "170");
        assert_eq!(decode_asset(&s.get(hw, 0x80)).0, "10-12345");
        assert_eq!(
            got.summary(),
            format!(
                "The service processor's store came from {}: serial 10-12345, type 9401, system ID 0123456789ab, \
                 model 170, processor feature 2270; the chassis declares model 170 where the store held 150, and the \
                 store now follows the declaration.",
                dir.join(NV_FILE).display()
            )
        );
        let saved = nv.save_nv(&got.records, Step(7), json::Value::from("2026-10-02 12:00:00")).unwrap().unwrap();
        assert!(std::fs::read_to_string(saved).unwrap().ends_with(" \"saved_step\": 7,\n \"saved_at\": \"2026-10-02 12:00:00\"\n}"));

        // record pointers that are null: nothing is written in, and the operator is told
        let mut unplaced = nv.load_nv().unwrap().unwrap();
        let supply = placement.supply_nv(&mut Placing(&mut ch, &mut image(AREA, PARMS, VPD)), &unplaced.records).unwrap();
        unplaced.refused = supply.refused;
        assert!(unplaced.summary().ends_with("was not written in: the record pointers are null."));

        // persistence off: no store
        nv.decl.persist_nv = false;
        assert_eq!(nv.load_nv(), Ok(None));
        assert_eq!(nv.save_nv(&Records::new(), Step(0), json::Value::Null), Ok(None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A new machine's store carries its model's machine type, in the system record and the
    /// panel's copy; a model the table does not name gets the reference machine's.
    #[test]
    fn a_new_store_carries_the_models_machine_type() {
        for (model, feature, want) in [("150", "2270", "9401"), ("820", "2395", "9406"), ("810", "2466", "9406"), (" 810 ", "2466", "9406"), ("170", "2289", "9401"), ("", "", "9401")] {
            assert_eq!(machine_type(model), want, "{model:?}");
            let records = factory_nv("10-12345", "0004AC001234", model, feature).unwrap();
            for record in [NV_SYSTEM, NV_PANEL] {
                assert_eq!(decode_asset(&records[&record]).1, want, "{model:?}");
            }
        }
        assert_eq!(machine_type("170"), REFERENCE_MACHINE_TYPE);
    }

    /// A store already written keeps the type it holds: power-on follows the declared model into
    /// the system unit's VPD, and writes the system record in as the store holds it.
    #[test]
    fn power_on_keeps_the_type_an_existing_store_holds() {
        let dir = std::env::temp_dir().join(format!("solstice-chassis-type-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lay = Layout::from_profile(profile::default()).unwrap();
        let mut s = image(AREA, PARMS, VPD);
        let (hw, op) = (0x10_1000, 0x10_2000);
        s.point(AREA + lay.asset_record_slots.0, hw);
        s.point(AREA + lay.asset_record_slots.1, op);
        let mut d = declaration();
        d.nv_dir = Some(dir.clone());
        d.persist_nv = true;
        d.model = "820".into();
        d.feature = "2395".into();
        let (mut ch, nv) = (MainStore::new(d.clone()), NvStore::new(d));
        let placement = Placement::new(Image { layout: lay, ..Image::default() }, Declaration::default());
        // a store made for a 150, the chassis since declared an 820
        write_nv(&dir.join(NV_FILE), &factory_nv("10-12345", "0123456789ab", "150", "2270").unwrap(), &[]).unwrap();
        let mut got = nv.load_nv().unwrap().unwrap();
        assert!(nv.follow_declaration(&mut got).unwrap());
        assert_eq!(got.followed, [("model", "150".to_string(), "820".to_string()), ("feature", "2270".to_string(), "2395".to_string())]);
        placement.supply_nv(&mut Placing(&mut ch, &mut s), &got.records).unwrap();
        assert_eq!(text(&s.get(VPD + 0x31, 4)), "820");
        for at in [hw, op] {
            assert_eq!(decode_asset(&s.get(at, 0x80)).1, REFERENCE_MACHINE_TYPE);
        }
        assert!(got.summary().contains("type 9401,"), "{}", got.summary());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The host keeps the store once the records the service processor has written are on disk,
    /// whichever path they came in on: `unkept` counts the records past what the disk holds, and
    /// `kept` moves the disk's generation there, tallies them and names the record types that
    /// changed; a baseline moves the generation without a tally (loading the store is not a
    /// write), and a generation that has not moved counts nothing.
    #[test]
    fn the_disk_reflects_the_records_written_past_what_it_held() {
        let mut nv = NvStore::new(declaration());
        let store = |rs: &[(u32, u8)]| rs.iter().map(|(t, b)| (*t, vec![*b; 4])).collect::<Records>();
        // the store supplied at power-on, up to generation 2: the baseline, no tally
        nv.disk_reflects(2, &store(&[(NV_UNIT, 1), (NV_SYSTEM, 1)]));
        assert_eq!((nv.unkept(2), nv.due(2), nv.writes), (0, false, 0));
        // three more records written over the bus (the system unit's VPD unchanged, the system
        // record, its panel copy): three past the disk, kept and tallied, two of them changed
        assert_eq!((nv.unkept(5), nv.due(5)), (3, true));
        let now = store(&[(NV_UNIT, 1), (NV_SYSTEM, 2), (NV_PANEL, 2)]);
        assert_eq!(nv.kept(5, &now, None), [NV_SYSTEM, NV_PANEL]);
        assert_eq!((nv.unkept(5), nv.writes, nv.persisted_generation, nv.keeps), (0, 3, 5, 0), "nowhere to keep it: not a keep");
        // the same generation again (a lap with no write): nothing to keep, nothing tallied
        assert_eq!((nv.unkept(5), nv.due(5)), (0, false));
        assert_eq!(nv.kept(5, &now, None), Vec::<u32>::new());
        assert_eq!(nv.writes, 3);
        // one more record: one past the disk, kept to a file, tallied and counted
        assert_eq!(nv.unkept(6), 1);
        assert_eq!(nv.kept(6, &store(&[(NV_UNIT, 3), (NV_SYSTEM, 2), (NV_PANEL, 2)]), Some(PathBuf::from("nv.json"))), [NV_UNIT]);
        assert_eq!((nv.writes, nv.persisted_generation, nv.keeps), (4, 6, 1));
        assert_eq!(nv.kept_at, Some(PathBuf::from("nv.json")));
        // a record the disk holds and the processor's store does not is a change too
        assert_eq!(nv.changed(&store(&[(NV_UNIT, 3), (NV_SYSTEM, 2)])), [NV_PANEL]);
    }

    /// A keep that failed is not tried again at the same generation: the disk's generation stays
    /// where it was, and the keep is due again once another record moves the generation on.
    #[test]
    fn a_failed_keep_is_due_again_only_once_the_generation_moves() {
        let mut nv = NvStore::new(declaration());
        nv.disk_reflects(0, &Records::new());
        assert!(nv.due(1));
        nv.keep_failed(1);
        assert_eq!((nv.failed, nv.unkept(1), nv.due(1)), (1, 1, false), "the same generation: not due");
        assert!(nv.due(2), "another record: due again");
        nv.keep_failed(2);
        assert_eq!((nv.failed, nv.due(2)), (2, false));
        // a keep that then reaches the disk clears the failure
        nv.kept(2, &Records::new(), Some(PathBuf::from("nv.json")));
        assert_eq!((nv.failed_generation, nv.unkept(2), nv.keeps), (None, 0, 1));
    }
}
