//! The DASD image: the host file a disk unit is, made and read without a boot.
//!
//! A DASD image is a file of exactly `sectors x 520` bytes: the unit's sectors in order, each as
//! the system reads and writes it through the disk controller -- an 8-byte header (it carries
//! the tags) and 512 bytes of data.  Every disk unit model has this sector; the models differ
//! in their sector count (a 6607-050 is 0x7D0000 sectors, 4062 MiB).  Eight sectors' data make
//! one 4096-byte logical page.
//!
//! [`create`] makes a blank DASD image the way the disk unit makes a new one: a sparse file of
//! the unit's size (holes read as zero and cost nothing until written) with one page
//! pre-written -- the idle Reallocation Control Page at sector 0x50, the first page the
//! disk-unit driver reads (its check for a reallocation in progress).  A zero page there would
//! read as unformatted.
//!
//! [`describe`] reads what the machine can tell about a DASD image without booting it: its
//! size, and which modelled units have that geometry; whether the Reallocation Control Page is
//! in place (the unit is formatted); whether the initialization record the licensed internal
//! code install writes at sector 0 is present (EBCDIC "IMD1", the same header an install disc's
//! load source opens with); the machine initialization status record the licensed internal
//! code writes to the load source (logical page 0xf10 on the DASD images measured; found by its
//! eyecatcher and confirmed by the network-attributes eyecatcher at +0xa4): the time of day it
//! was written, which copy of the licensed internal code the IPL that wrote it used, the
//! keylock, the system name and the language feature.

use std::path::{Path, PathBuf};

use solstice_devices::dasd::{Format, Store, DEFAULT_FORMAT};
use solstice_formats::ebcdic;
use solstice_media::medium::absolute;

use crate::clock;
use crate::config::ChassisConfig;

pub const HEADER_BYTES: u64 = 8;
pub const DATA_BYTES: u64 = 512;
pub const SECTOR_SIZE: u64 = HEADER_BYTES + DATA_BYTES;
pub const SECTORS_PER_PAGE: u64 = 8;

/// A disk unit's declared geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub sectors: u64,
    pub sector_size: u64,
}

impl Geometry {
    pub const fn of(sectors: u64) -> Geometry {
        Geometry { sectors, sector_size: SECTOR_SIZE }
    }

    pub fn size(&self) -> u64 {
        self.sectors * self.sector_size
    }

    pub fn megabytes(&self) -> u64 {
        self.size() >> 20
    }
}

/// The disk units the machine models, by "CCIN-model" (in name order), and their geometry.  The
/// licensed internal code keeps its own table of disk unit capacities by type and model (the
/// same one in V4R4 and V4R5) and uses that capacity whatever count the controller reports:
/// each count here is the table's, so the two agree.  A release knows only some of the types
/// (the 6719 none before V5R1); which release a unit suits is the user's to choose
/// (docs/configuration.md, the disk unit).
pub const UNITS: [(&str, Geometry); 8] = [
    ("6602-050", Geometry::of(0x1EC000)),
    ("6606-050", Geometry::of(0x3AA000)),
    ("6607-050", Geometry::of(0x7D0000)),
    ("6713-050", Geometry::of(0x1000000)),
    ("6714-050", Geometry::of(0x20B0000)),
    ("6717-050", Geometry::of(0x1000000)),
    ("6718-050", Geometry::of(0x20B0000)),
    ("6719-050", Geometry::of(0x4180000)),
];
pub const DEFAULT_UNIT: &str = "6607-050";
/// The model a disk unit is when its declaration names only its type.
pub const DEFAULT_MODEL: &str = "050";
/// The disk controller a unit type is declared behind when it is not its own.  The licensed
/// internal code has no disk controller of type 6718, and an A IPL from a 6718 behind a 6718
/// controller stops before its first reference code; behind a 6717 it installs and IPLs.  Nor
/// has it a disk controller of type 6719, which is declared behind a 6717 the same way.
pub const CONTROLLER_TYPE: [(&str, &str); 2] = [("6718", "6717"), ("6719", "6717")];

/// The CISC machine's disk units (the 9402 F02's load-source disk, `[machine] image =
/// "cisc-v3r2-tape"`), 0x1EC000 sectors of 520 bytes.  The run-time VLIC appears to size the
/// unit by its own table of disk unit capacities, whatever count Read DASD Parameters reports:
/// each count here is the one that table gives the type and model.
///
/// **6602-030**: 0x1EC000 sectors (the 1031-MB class; RISC's 6602-050).  The licensed internal
/// code looks the RST entry's type and model up in its table; a pair it does not hold is
/// reported as a missing unit (DST's Display Missing Disk Units then lists it for its vital
/// product data).
///
/// **6606-030, 6607-030**: 0x3AA000 and 0x7D0000 sectors.  The 6607-030 is the unit `init
/// --model A02` and `--model F02` declare (`config::CISC_DISK`).  The disk table of the V3R2
/// licensed internal code also names the 6713-030 (0x1000000 sectors), but its install halts on
/// that unit as the load source, the only position measured, and the cause is not settled, so the
/// unit is withheld in every position.
///
/// **6103-030, 6104-030**: 0xBF108 and 0x1D7801 sectors, the units of OS/400 V2's tables.  The
/// 6103-030 is the unit `init --model D02` declares, the 6104-030 `--model F04`'s.
///
/// **6100-015**: 0x967C8 sectors, the 315 MB unit of the 9404 B models, on the MFIOP; the unit
/// `init --model B10` declares.  OS/400 V1R1's, V2R1's and V3R2's tables give it that count
/// (class 3; V1R1's also names it 0671-015), the count of the physical drives in #347.
///
/// **6105-020**: 0x98ACC sectors, one 320 MB drive of the 9404 B-series dual-drive
/// feature 6106. The physical 0661371 drive (FRU 93X0911) and the V2R3 LIC disk table
/// (class 6) agree on the sector count. In device location 1 the drives use MFIOP
/// positions 1 and 5 (IBM 9404 Service Guide, SY31-9051-2, p. 1-116).
///
/// **9335-B01**: 0xCC0E4 sectors (class 2 in the same tables), one unit of the System/38's 9335
/// subsystem as the system configures it.  A real B10 has no 9335; it is offered for OS/400 V1,
/// which knows it, as it was the unit V1 was first shown.
pub const CISC_UNITS: [(&str, Geometry); 8] = [
    ("6602-030", Geometry::of(0x1E_C000)),
    ("6103-030", Geometry::of(0xB_F108)),
    ("6104-030", Geometry::of(0x1D_7801)),
    ("6606-030", Geometry::of(0x3A_A000)),
    ("6607-030", Geometry::of(0x7D_0000)),
    ("6100-015", Geometry::of(0x9_67C8)),
    ("6105-020", Geometry::of(0x9_8ACC)),
    ("9335-B01", Geometry::of(0xC_C0E4)),
];

/// The model a CISC machine's disk unit is when its declaration names only its type.
pub const CISC_MODEL: &str = "030";

/// A CISC disk unit's geometry by its "CCIN-model".
pub fn cisc_geometry(unit: &str) -> Result<Geometry, DasdError> {
    CISC_UNITS.iter().find(|(u, _)| *u == unit).map(|(_, g)| *g).ok_or_else(|| {
        DasdError(format!("unit {unit}: the CISC machine models {}", CISC_UNITS.map(|(u, _)| u).join(", ")))
    })
}

/// A blank CISC DASD image at `path` for `unit`, in [`DEFAULT_FORMAT`]: the unit's size, all
/// holes.
pub fn create_cisc(path: &str, unit: &str, force: bool) -> Result<Geometry, DasdError> {
    let g = cisc_geometry(unit)?;
    let path = absolute(path);
    let shown = path.display().to_string();
    let lock = lock_path(&shown);
    if Path::new(&lock).exists() {
        return refuse(format!("{shown}: a running machine holds it ({lock} exists)"));
    }
    if path.exists() {
        if !force {
            return refuse(format!("{shown}: exists -- refused; --force replaces it with a blank DASD image"));
        }
        std::fs::remove_file(&path).map_err(|e| DasdError(format!("{shown}: {e}")))?;
    }
    Store::create(&path, g.size(), DEFAULT_FORMAT).map_err(|e| DasdError(of_file(&shown, e)))?;
    Ok(g)
}

/// The idle Reallocation Control Page: its sector, the EBCDIC signature "Reallocation Control
/// Page" blank-padded to 32 bytes at +0, zero to +0x2f, the idle state (1) at +0x30 -- exactly
/// what the driver writes when it formats the page.
pub const RCP_SECTOR: u64 = 0x50;
pub const RCP_IDLE_STATE: u16 = 1;

pub fn rcp_signature() -> Vec<u8> {
    ebcdic::cp037_encode(&format!("{:<32}", "Reallocation Control Page")).expect("ASCII")
}

pub fn rcp_page() -> Vec<u8> {
    let mut page = rcp_signature();
    page.extend_from_slice(&[0u8; 0x10]);
    page.extend_from_slice(&RCP_IDLE_STATE.to_be_bytes());
    page
}

/// The initialization record's header at sector 0's data (EBCDIC "IMD1").
pub fn init_record() -> Vec<u8> {
    ebcdic::cp037_encode("IMD1").expect("ASCII")
}

/// The machine initialization status record: its eyecatcher at +0, the network attributes'
/// eyecatcher at +0xa4 that confirms it, the page it was found at on every DASD image measured,
/// and its length.
pub const STATUS_EYECATCHER: [u8; 4] = [0xd4, 0xc9, 0xe2, 0xd9];
pub const STATUS_CONFIRM_AT: usize = 0xa4;
pub const STATUS_PAGE: u64 = 0xf10;
pub const STATUS_LENGTH: usize = 0x5f8;
/// the fields read from it
pub const STATUS_COPY_AT: usize = 0x18;
pub const STATUS_KEYLOCK_AT: usize = 0x19;
pub const STATUS_NAME_AT: usize = 0x90;
pub const STATUS_TOD_AT: usize = 0x150;
pub const STATUS_LANGUAGE_AT: usize = 0x180;
/// +0x18: three independent bits (bit 0 the most significant) -- the IPL that wrote the record
/// used the A copy, the B copy, or the alternate medium (a type D IPL from the install disc)
pub const COPY_BITS: [(u8, &str); 3] = [(0x80, "A copy"), (0x40, "B copy"), (0x20, "alternate medium (type D)")];
pub const KEYLOCK: [(u8, &str); 4] = [(0x08, "auto"), (0x04, "normal"), (0x02, "manual"), (0x01, "secure")];

fn status_confirm() -> Vec<u8> {
    ebcdic::cp037_encode("APPN").expect("ASCII")
}

/// A DASD image that cannot be made or read; the message names the path and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DasdError(pub String);

impl std::fmt::Display for DasdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DasdError {}

/// `e` said of the file shown as `shown`: the file named once -- an error of the image's own (a
/// qcow2 image's, its lock's) names it already.
pub fn of_file(shown: &str, e: impl std::fmt::Display) -> String {
    let e = e.to_string();
    if e.contains(shown) {
        e
    } else {
        format!("{shown}: {e}")
    }
}

fn refuse<T>(message: String) -> Result<T, DasdError> {
    Err(DasdError(message))
}

/// The geometry of a unit named "CCIN-model"; refused by name when the machine does not model
/// it.
pub fn unit_geometry(unit: &str) -> Result<Geometry, DasdError> {
    let name = unit.trim().to_uppercase();
    match UNITS.iter().find(|(n, _)| *n == name) {
        Some((_, g)) => Ok(*g),
        None => refuse(format!("unit {unit}: the machine models {}", UNITS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "))),
    }
}

/// The modelled unit a name gives, "CCIN-model": its type and model ("6718-050"), or its type
/// alone ("6718"), which is the machine's model of it: [`CISC_MODEL`] on a CISC machine (`cisc`),
/// else [`DEFAULT_MODEL`].  Refused by name when the machine does not model it.  A CISC unit
/// ([`CISC_UNITS`]) is taken when named with its model ("6607-030"); the chassis's own check then
/// refuses it on a RISC machine.  A unit of a CISC unit's model that the table does not hold is
/// refused with the CISC units.
pub fn unit_named(name: &str, cisc: bool) -> Result<String, DasdError> {
    let mut n = name.trim().to_uppercase();
    if !n.contains('-') {
        // a CISC type the catalog has in one model alone (6100-015, 9335-B01) is that model
        let only = CISC_UNITS.iter().map(|(u, _)| split_unit(u)).filter(|(c, _)| *c == n).map(|(_, m)| m).collect::<Vec<_>>();
        let model = match only.as_slice() {
            [m] if cisc => m.clone(),
            _ => (if cisc { CISC_MODEL } else { DEFAULT_MODEL }).to_string(),
        };
        n = format!("{n}-{model}");
    }
    let (_, model) = split_unit(&n);
    if CISC_UNITS.iter().any(|(u, _)| split_unit(u).1 == model) {
        cisc_geometry(&n)?;
        return Ok(n);
    }
    unit_geometry(&n)?;
    Ok(n)
}

/// (CCIN, model) of a "CCIN-model".
fn split_unit(unit: &str) -> (String, String) {
    match unit.split_once('-') {
        Some((c, m)) => (c.to_string(), m.to_string()),
        None => (unit.to_string(), String::new()),
    }
}

/// The (CCIN, model) of the disk controller `unit` ("CCIN-model") is declared behind: its own
/// type and model, or the [`CONTROLLER_TYPE`] its type is declared behind.
pub fn controller_of(unit: &str) -> (String, String) {
    let (ccin, model) = split_unit(unit);
    let ccin = CONTROLLER_TYPE.iter().find(|(t, _)| *t == ccin).map_or(ccin, |(_, c)| c.to_string());
    (ccin, model)
}

/// The (CCIN, model) of the disk controller a set of disk units ("CCIN-model" each, the load
/// source first) is declared behind: the first unit's, unless any unit's type is declared
/// behind another ([`CONTROLLER_TYPE`]), which then controls the set.
pub fn controller_of_set(units: &[String]) -> (String, String) {
    let (mut ccin, model) = split_unit(&units[0]);
    for u in units {
        let (t, _) = split_unit(u);
        if let Some((_, c)) = CONTROLLER_TYPE.iter().find(|(ty, _)| *ty == t) {
            ccin = c.to_string();
        }
    }
    (ccin, model)
}

/// The most disk units the controller takes: a unit's key is 0x01UU0000 with UU its unit
/// number, 01 to 7E -- the device numbers the system reads from a 16-bit address as they are
/// ([`crate::topology::DEVICE_MAX`]).
pub const MAX_UNITS: usize = crate::topology::DEVICE_MAX as usize;

/// A disk unit's serial, seven characters as the wire field holds.
pub fn unit_serial(index: usize) -> String {
    format!("1{:06}", index + 1)
}

/// The "CCIN-model" of every disk unit the chassis declares, by unit number.
pub fn chassis_units(chassis: &ChassisConfig) -> Vec<String> {
    chassis.disk_units.iter().map(|u| u.unit()).collect()
}

/// The lock file a running machine holds beside the DASD image it has attached: beside the
/// image's canonical path ([`solstice_devices::dasd::lock_path_for`]).
pub fn lock_path(path: &str) -> String {
    solstice_devices::dasd::lock_path_for(Path::new(path)).display().to_string()
}

/// Make a blank DASD image of `unit`'s geometry at `path`, in [`DEFAULT_FORMAT`]: all holes but
/// the Reallocation Control Page.  A path that exists is refused unless `force`; a DASD image a running machine
/// holds (its lock file exists) is refused always.  Returns the geometry.
pub fn create(path: &str, unit: &str, force: bool) -> Result<Geometry, DasdError> {
    let g = unit_geometry(unit)?;
    let path = absolute(path);
    let shown = path.display().to_string();
    let lock = lock_path(&shown);
    if Path::new(&lock).exists() {
        return refuse(format!("{shown}: a running machine holds it ({lock} exists)"));
    }
    if path.is_dir() {
        return refuse(format!("{shown}: is a directory"));
    }
    if path.exists() {
        if !force {
            return refuse(format!("{shown}: exists -- refused; --force replaces it with a blank DASD image"));
        }
        std::fs::remove_file(&path).map_err(|e| DasdError(format!("{shown}: {e}")))?;
    }
    let parent = path.parent().map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
    if !parent.is_dir() {
        return refuse(format!("{shown}: no such directory {}", parent.display()));
    }
    let io = |e: std::io::Error| DasdError(of_file(&shown, e));
    let mut f = Store::create(&path, g.size(), DEFAULT_FORMAT).map_err(io)?;
    f.write_at(RCP_SECTOR * g.sector_size + HEADER_BYTES, &rcp_page()).map_err(io)?;
    Ok(g)
}

fn read_sectors(f: &mut Store, first: u64, count: u64) -> Vec<u8> {
    let mut out = vec![0u8; (count * SECTOR_SIZE) as usize];
    if f.read_at(first * SECTOR_SIZE, &mut out).is_err() {
        out.fill(0);
    }
    out
}

/// The 4096-byte logical page eight sectors' data make (the headers dropped).
pub fn logical_page(blk: &[u8]) -> Vec<u8> {
    let (ss, hb, db) = (SECTOR_SIZE as usize, HEADER_BYTES as usize, DATA_BYTES as usize);
    let mut out = Vec::with_capacity(SECTORS_PER_PAGE as usize * db);
    for i in 0..SECTORS_PER_PAGE as usize {
        let lo = (i * ss + hb).min(blk.len());
        let hi = (i * ss + hb + db).min(blk.len());
        out.extend_from_slice(&blk[lo..hi]);
    }
    out
}

/// Offsets in a logical page where a status record starts (eyecatcher + confirmation).
fn status_at(page: &[u8]) -> Vec<usize> {
    let confirm = status_confirm();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= page.len() {
        if page[i..i + 4] == STATUS_EYECATCHER {
            let at = i + STATUS_CONFIRM_AT;
            if at + 4 <= page.len() && page[at..at + 4] == confirm[..] {
                out.push(i);
            }
        }
        i += 1;
    }
    out
}

/// [(logical page, offset, record bytes)] for every status record on the DASD image: the usual
/// page first, then a scan of the pages that hold data.
pub fn find_status_records(path: &Path) -> Result<Vec<(u64, usize, Vec<u8>)>, DasdError> {
    let stride = SECTORS_PER_PAGE * SECTOR_SIZE;
    let shown = path.display().to_string();
    let io = |e: std::io::Error| DasdError(of_file(&shown, e));
    let mut f = Store::open_read_only(path).map_err(io)?;
    let size = f.size().map_err(io)?;
    let record = |page: &[u8], o: usize| page[o..(o + STATUS_LENGTH).min(page.len())].to_vec();
    if (STATUS_PAGE + 1) * stride <= size {
        let page = logical_page(&read_sectors(&mut f, STATUS_PAGE * SECTORS_PER_PAGE, SECTORS_PER_PAGE));
        let hits: Vec<(u64, usize, Vec<u8>)> = status_at(&page).into_iter().map(|o| (STATUS_PAGE, o, record(&page, o))).collect();
        if !hits.is_empty() {
            return Ok(hits);
        }
    }
    let mut hits = Vec::new();
    for (start, end) in f.data_extents().map_err(io)? {
        let mut pg = start / stride;
        while pg * stride < end {
            let page = logical_page(&read_sectors(&mut f, pg * SECTORS_PER_PAGE, SECTORS_PER_PAGE));
            hits.extend(status_at(&page).into_iter().map(|o| (pg, o, record(&page, o))));
            pg += 1;
        }
    }
    Ok(hits)
}

fn text(b: &[u8]) -> String {
    ebcdic::cp037_decode(b).trim().to_string()
}

/// The status record's fields, by what they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// When it was written, "YYYY-MM-DD HH:MM:SS"; `None` for a time of day of zero or one
    /// no calendar holds.
    pub written: Option<String>,
    pub time_of_day: u64,
    pub copy: Vec<&'static str>,
    pub copy_byte: u8,
    pub keylock: String,
    pub system_name: String,
    pub language_feature: u16,
}

fn byte(rec: &[u8], at: usize) -> u8 {
    rec.get(at).copied().unwrap_or(0)
}

fn field(rec: &[u8], at: usize, len: usize) -> &[u8] {
    &rec[at.min(rec.len())..(at + len).min(rec.len())]
}

pub fn decode_status(rec: &[u8]) -> Status {
    let mut tod = [0u8; 8];
    for (i, b) in field(rec, STATUS_TOD_AT, 8).iter().enumerate() {
        tod[i] = *b;
    }
    let tod = u64::from_be_bytes(tod);
    let written = (tod != 0)
        .then(|| {
            let m = clock::tod_moment(tod as i128);
            // a datetime holds years 1 to 9999
            ((1..=9999).contains(&m.civil.year)).then(|| m.civil.iso().replace('T', " "))
        })
        .flatten();
    let copy = byte(rec, STATUS_COPY_AT);
    let keylock = byte(rec, STATUS_KEYLOCK_AT);
    let mut lang = [0u8; 2];
    for (i, b) in field(rec, STATUS_LANGUAGE_AT, 2).iter().enumerate() {
        lang[i] = *b;
    }
    Status {
        written,
        time_of_day: tod,
        copy: COPY_BITS.iter().filter(|(mask, _)| copy & mask != 0).map(|(_, what)| *what).collect(),
        copy_byte: copy,
        keylock: KEYLOCK
            .iter()
            .find(|(k, _)| *k == keylock)
            .map_or_else(|| format!("unknown ({keylock:#04x})"), |(_, name)| name.to_string()),
        system_name: text(field(rec, STATUS_NAME_AT, 8)),
        language_feature: u16::from_be_bytes(lang),
    }
}

/// What the machine can tell about a DASD image without booting it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DasdImageInfo {
    pub path: String,
    /// The unit's bytes the image holds (a qcow2 image's guest size).
    pub size: u64,
    pub allocated: u64,
    pub format: Format,
    /// A qcow2 image's snapshots: id, name, when taken (seconds since the epoch).
    pub snapshots: Vec<(String, String, u32)>,
    /// A qcow2 image's: the bytes its snapshots hold that the disk as it stands does not.
    pub pinned: Option<u64>,
    /// The modelled units whose geometry the size is, the RISC machine's and the CISC machine's.
    pub units: Vec<&'static str>,
    /// A CISC unit's: what its DASD unit descriptor and the records after it say
    /// ([`solstice_media::cisc_factory::describe`]); the RISC records are not read then.
    pub cisc: Option<Vec<String>>,
    /// A qcow2 image marked dirty: left mid-update, not opened to write until it is repaired.
    pub dirty: bool,
    /// The Reallocation Control Page is in place.
    pub formatted: bool,
    /// The initialization record at sector 0.
    pub initialized: bool,
    /// (logical page, offset, decoded record) found.
    pub status: Vec<(u64, usize, Status)>,
}

impl DasdImageInfo {
    pub fn is_dasd_image(&self) -> bool {
        !self.units.is_empty()
    }

    /// The size is a CISC unit's alone (6103-030, 6104-030): no RISC unit has it.
    fn cisc_only(&self) -> bool {
        self.is_dasd_image() && self.units.iter().all(|n| CISC_UNITS.iter().any(|(u, _)| u == n))
    }
}

/// What the machine can tell about the DASD image at `path` without booting it.
pub fn describe(path: &str) -> Result<DasdImageInfo, DasdError> {
    let path = absolute(path);
    let shown = path.display().to_string();
    if !path.is_file() {
        return refuse(format!("{shown}: no such file"));
    }
    let io = |e: std::io::Error| DasdError(of_file(&shown, e));
    let mut f = Store::open_read_only(&path).map_err(io)?;
    let size = f.size().map_err(io)?;
    let host = std::fs::metadata(&path).map_err(io)?.len();
    let (snapshots, pinned) = match &mut f {
        Store::Qcow2(q) => (q.snapshots().into_iter().map(|s| (s.id, s.name, s.date_sec)).collect(), Some(q.pinned_bytes().map_err(io)?)),
        Store::Raw(_) => (Vec::new(), None),
    };
    let mut info = DasdImageInfo {
        path: shown.clone(),
        size,
        allocated: solstice_host::fs::allocated_at(&path).unwrap_or(host),
        format: f.format(),
        snapshots,
        pinned,
        units: UNITS.iter().chain(CISC_UNITS.iter()).filter(|(_, g)| g.size() == size).map(|(n, _)| *n).collect(),
        cisc: None,
        dirty: f.is_dirty(),
        formatted: false,
        initialized: false,
        status: Vec::new(),
    };
    if !info.is_dasd_image() {
        return Ok(info);
    }
    let s0 = read_sectors(&mut f, 0, 1);
    let hb = HEADER_BYTES as usize;
    info.initialized = s0[hb..hb + 4] == init_record()[..];
    // a CISC unit has neither the Reallocation Control Page nor the status record
    info.cisc = solstice_media::cisc_factory::describe(&path).map_err(io)?;
    if info.cisc.is_some() || info.cisc_only() {
        return Ok(info);
    }
    let rcp = read_sectors(&mut f, RCP_SECTOR, 1);
    let signature = rcp_signature();
    info.formatted = rcp[hb..hb + signature.len()] == signature[..];
    if info.initialized {
        info.status = find_status_records(&path)?.into_iter().map(|(pg, off, rec)| (pg, off, decode_status(&rec))).collect();
    }
    Ok(info)
}

/// `solstice dasd repair IMAGE [--dry-run]`: the qcow2 image made whole, or (`dry_run`) what
/// would change, as one line -- after the line saying a STALE lock was taken over, when one was.
pub fn repair(path: &str, dry_run: bool) -> Result<String, DasdError> {
    let path = absolute(path);
    let shown = path.display().to_string();
    if !path.is_file() {
        return refuse(format!("{shown}: no such file"));
    }
    let (r, note) = solstice_devices::DasdImage::repair(&path, dry_run).map_err(|e| DasdError(of_file(&shown, e)))?;
    let line = format!("{shown}: {}", r.line(dry_run));
    Ok(match note {
        Some(note) => format!("{note}\n{line}"),
        None => line,
    })
}

/// Whether the DASD image at `path` carries the initialization record an install writes at
/// sector 0 (sector 0 alone is read, through the image's view when a placement reads through
/// one; a file that is not a DASD image does not).
pub fn initialized(path: &str) -> bool {
    let Ok(s0) = solstice_media::loadsource::read_image(&absolute(path), 0, SECTOR_SIZE as usize) else { return false };
    let hb = HEADER_BYTES as usize;
    s0.len() >= hb + 4 && s0[hb..hb + 4] == init_record()[..]
}

/// `solstice info IMAGE`: the DASD image, as lines.
pub fn info_lines(info: &DasdImageInfo) -> Vec<String> {
    let mut out = vec![
        format!("DASD image {}", info.path),
        format!("size       {} bytes ({} MiB), {} MiB allocated on the host", info.size, info.size >> 20, info.allocated >> 20),
        format!("format     {}", info.format.name()),
    ];
    for (id, name, when) in &info.snapshots {
        let taken = crate::clock::Moment { civil: crate::sys::Civil::at(i64::from(*when), 0), micro: 0 }.iso(' ');
        out.push(format!("snapshot   {id} {name} (taken {taken} UTC)"));
    }
    if let (Some(n), false) = (info.pinned, info.snapshots.is_empty()) {
        out.push(format!("pinned     {n} bytes ({} MiB): what the snapshots hold that the disk as it stands does not", crate::snapshot::mib_up(n)));
    }
    if info.dirty {
        out.push(format!("dirty      yes: {}", solstice_devices::dasd::dirty_refusal(Path::new(&info.path))));
    }
    if !info.is_dasd_image() {
        let known: Vec<String> = UNITS.iter().chain(CISC_UNITS.iter()).map(|(n, g)| format!("{n} = {} bytes", g.size())).collect();
        out.push(format!(
            "unit       none: the size is no modelled unit's geometry ({}) -- not a DASD image this machine attaches",
            known.join(", ")
        ));
        return out;
    }
    let g = UNITS.iter().chain(CISC_UNITS.iter()).find(|(n, _)| *n == info.units[0]).map(|(_, g)| *g).expect("a modelled unit");
    out.push(format!("unit       {}: {:#x} sectors x {} bytes", info.units.join(", "), g.sectors, g.sector_size));
    if let Some(lines) = &info.cisc {
        out.push("contents   a CISC unit's: its DASD unit descriptor is at sector 0x20".to_string());
        // the records after the descriptor are a load source's: a unit without a segment
        // directory is another unit of the system, or blank, and they say nothing of it
        let load_source = lines.get(1).is_some_and(|l| l.contains("the segment directory SID"));
        out.extend(lines.iter().take(if load_source { lines.len() } else { 1 }).map(|l| format!("  {l}")));
        return out;
    }
    if info.cisc_only() {
        out.push("contents   no DASD unit descriptor at sector 0x20: a blank CISC unit, which VLIC's install formats".to_string());
        return out;
    }
    out.push(format!(
        "formatted  {}",
        if info.formatted {
            format!("yes: the Reallocation Control Page is at sector {RCP_SECTOR:#x}")
        } else {
            format!("no: sector {RCP_SECTOR:#x} has no Reallocation Control Page (the driver formats it at the first IPL)")
        }
    ));
    if !info.initialized {
        out.push(
            "initialized no: no initialization record at sector 0 -- a blank DASD image; a type D IPL installs the licensed \
             internal code onto it"
                .to_string(),
        );
        return out;
    }
    out.push("initialized yes: the initialization record (IMD1) is at sector 0".to_string());
    if info.status.is_empty() {
        out.push(
            "status     no machine initialization status record: the install did not complete, or this is not a load source"
                .to_string(),
        );
    }
    for (pg, off, s) in &info.status {
        out.push(format!("status     the machine initialization status record, logical page {pg:#x}+{off:#x}:"));
        out.push(format!(
            "  written          {} (time of day {:#018x})",
            s.written.as_deref().unwrap_or("never"),
            s.time_of_day
        ));
        out.push(format!(
            "  by an IPL from   {} ({:#04x})",
            if s.copy.is_empty() { "no copy named".to_string() } else { s.copy.join(", ") },
            s.copy_byte
        ));
        out.push(format!("  keylock          {}", s.keylock));
        out.push(format!("  system name      {}", s.system_name));
        out.push(format!("  language feature {}", s.language_feature));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_modelled_units_and_their_names() {
        assert_eq!(unit_geometry("6607-050").unwrap().size(), 4_259_840_000);
        assert_eq!(unit_named("6718", false).unwrap(), "6718-050");
        assert_eq!(unit_named(" 6713-050 ", false).unwrap(), "6713-050");
        let e = unit_named("6999", false).unwrap_err().0;
        assert_eq!(e, "unit 6999-050: the machine models 6602-050, 6606-050, 6607-050, 6713-050, 6714-050, 6717-050, 6718-050, 6719-050");
        assert_eq!((unit_geometry("6714-050").unwrap().sectors, unit_geometry("6719-050").unwrap().sectors), (0x20B_0000, 0x418_0000));
        assert_eq!(unit_named("6719", false).unwrap(), "6719-050");
        assert_eq!(controller_of("6714-050"), ("6714".to_string(), "050".to_string()));
        assert_eq!(controller_of("6719-050"), ("6717".to_string(), "050".to_string()));
        assert_eq!(controller_of_set(&["6714-050".to_string(), "6719-050".to_string()]), ("6717".to_string(), "050".to_string()));
        assert_eq!(unit_named("6607-030", false).unwrap(), "6607-030");
        // a type alone is the machine's model of it
        assert_eq!(unit_named("6103", true).unwrap(), "6103-030");
        assert_eq!(unit_named("6607", true).unwrap(), "6607-030");
        assert_eq!(unit_named("6607", false).unwrap(), "6607-050");
        // a CISC type the catalog has in one model alone is that model
        assert_eq!(unit_named("6100", true).unwrap(), "6100-015");
        assert_eq!(unit_named("6105", true).unwrap(), "6105-020");
        let geometry = cisc_geometry("6105-020").unwrap();
        assert_eq!((geometry.sectors, geometry.sector_size), (625_356, 520));
        assert_eq!(geometry.size(), 325_185_120);
        assert_eq!(unit_named("9335", true).unwrap(), "9335-B01");
        assert_eq!((cisc_geometry("6100-015").unwrap().sectors, cisc_geometry("9335-B01").unwrap().sectors), (0x9_67C8, 0xC_C0E4));
        assert_eq!(unit_named("6718-050", true).unwrap(), "6718-050", "a model named is kept; the chassis's check refuses it on a CISC machine");
        let e = unit_named("6103", false).unwrap_err().0;
        assert!(e.starts_with("unit 6103-050: the machine models 6602-050"), "{e}");
        let e = unit_named("6999", true).unwrap_err().0;
        assert_eq!(e, "unit 6999-030: the CISC machine models 6602-030, 6103-030, 6104-030, 6606-030, 6607-030, 6100-015, 6105-020, 9335-B01");
        let e = unit_named("6713-030", true).unwrap_err().0;
        assert_eq!(e, "unit 6713-030: the CISC machine models 6602-030, 6103-030, 6104-030, 6606-030, 6607-030, 6100-015, 6105-020, 9335-B01");
        assert!(cisc_geometry("6713-030").is_err());
        assert_eq!(controller_of("6718-050"), ("6717".to_string(), "050".to_string()));
        assert_eq!(controller_of("6607-050"), ("6607".to_string(), "050".to_string()));
        assert_eq!(controller_of_set(&["6607-050".to_string(), "6718-050".to_string()]), ("6717".to_string(), "050".to_string()));
        assert_eq!((crate::topology::dasd_key(1), crate::topology::dasd_key(10)), (crate::topology::UnitKey(0x0101_0000), crate::topology::UnitKey(0x010A_0000)));
        assert_eq!(unit_serial(9), "1000010");
    }

    #[test]
    fn the_reallocation_control_page_is_the_signature_then_the_idle_state() {
        let p = rcp_page();
        assert_eq!(p.len(), 0x32);
        assert_eq!(&p[..25], &ebcdic::cp037_encode("Reallocation Control Page").unwrap()[..]);
        assert_eq!(&p[0x30..], &[0, 1]);
    }

    /// `info` on a CISC unit's image: the unit by its size, from both tables, and its contents by
    /// its DASD unit descriptor, never the RISC records.
    #[test]
    fn info_names_a_cisc_unit_and_reads_its_descriptor() {
        use solstice_media::cisc_factory::{FactoryDisk, TapeLic};
        let dir = std::env::temp_dir().join(format!("solstice-dasd-cisc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let image = |name: &str, unit: &str| {
            let p = dir.join(name).display().to_string();
            create_cisc(&p, unit, false).unwrap();
            p
        };
        let lines = |p: &str| info_lines(&describe(p).unwrap());
        // a blank 6103-030: a size no RISC unit has
        let blank = image("blank.qcow2", "6103-030");
        let info = describe(&blank).unwrap();
        assert!(info.is_dasd_image() && info.cisc.is_none());
        let l = lines(&blank);
        assert_eq!(l[3..], ["unit       6103-030: 0xbf108 sectors x 520 bytes", "contents   no DASD unit descriptor at sector 0x20: a blank CISC unit, which VLIC's install formats"]);
        // a load source: the descriptor, the segment directory, the install table; a 6607's size
        // is the RISC 6607-050's too
        let ls = image("ls.qcow2", "6607-030");
        let mut seg = vec![0u8; 64 * 512];
        seg[6..8].copy_from_slice(&[0x07, 0xFC]);
        let lic = TapeLic { level: 0x0A69, segdir: seg, volume: "V3R2".into(), file: "QFILEMCD".into() };
        FactoryDisk::f02("A02", "25A0", 0x8180_00E1, Some(&lic)).write(Path::new(&ls)).unwrap();
        let l = lines(&ls);
        assert_eq!(l[3], "unit       6607-050, 6607-030: 0x7d0000 sectors x 520 bytes");
        assert_eq!(l[4], "contents   a CISC unit's: its DASD unit descriptor is at sector 0x20");
        assert!(l[5].contains("LIC level 0A69") && l[6].contains("the segment directory SID") && l.len() == 8, "{l:?}");
        assert!(!l.iter().any(|x| x.starts_with("formatted") || x.starts_with("initialized") || x.starts_with("status")), "no RISC records shown: {l:?}");
        // a unit with a descriptor and no segment directory: the descriptor alone
        let other = image("other.qcow2", "6103-030");
        FactoryDisk::f02("D02", "2584", 0, None).write(Path::new(&other)).unwrap();
        let l = lines(&other);
        assert!(l.len() == 6 && l[5].starts_with("  sector 0x20: DASD unit descriptor"), "{l:?}");
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn a_status_record_decodes_its_fields() {
        let mut rec = vec![0u8; STATUS_LENGTH];
        rec[STATUS_COPY_AT] = 0x40;
        rec[STATUS_KEYLOCK_AT] = 0x02;
        rec[STATUS_NAME_AT..STATUS_NAME_AT + 8].copy_from_slice(&ebcdic::cp037_encode("S1012345").unwrap());
        rec[STATUS_LANGUAGE_AT..STATUS_LANGUAGE_AT + 2].copy_from_slice(&2924u16.to_be_bytes());
        let s = decode_status(&rec);
        assert_eq!(s.written, None);
        assert_eq!(s.copy, vec!["B copy"]);
        assert_eq!(s.keylock, "manual");
        assert_eq!((s.system_name.as_str(), s.language_feature), ("S1012345", 2924));
        rec[STATUS_KEYLOCK_AT] = 0x10;
        assert_eq!(decode_status(&rec).keylock, "unknown (0x10)");
    }

    #[test]
    fn create_makes_a_sparse_formatted_image_and_describe_reads_it_back() {
        let dir = std::env::temp_dir().join(format!("solstice-dasd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("p.img").display().to_string();
        let g = create(&p, "6602-050", false).unwrap();
        assert!(std::fs::metadata(&p).unwrap().len() < 1 << 20, "a new image is qcow2: its tables and the control page");
        assert!(create(&p, "6602-050", false).unwrap_err().0.contains("exists"));
        create(&p, "6602-050", true).unwrap();
        let info = describe(&p).unwrap();
        assert_eq!((info.size, info.format), (g.size(), Format::Qcow2));
        assert_eq!(info.units, vec!["6602-050", "6602-030"], "the size is the CISC 6602-030's too");
        assert!(info.formatted && !info.initialized);
        // the qcow2 image's header, refcount table and block, L1 and L2 tables, and the one
        // cluster the control page is in: what the host holds, holes or none
        assert!(info.allocated <= 6 << 16, "{} allocated", info.allocated);
        let lines = info_lines(&info);
        assert_eq!(lines[2], "format     qcow2");
        assert_eq!(lines[3], "unit       6602-050, 6602-030: 0x1ec000 sectors x 520 bytes");
        assert!(lines[5].starts_with("initialized no:"));
        std::fs::write(lock_path(&p), "").unwrap();
        assert!(create(&p, "6602-050", true).unwrap_err().0.contains("running machine holds it"));
        crate::remove_test_dir(&dir);
    }

    /// A qcow2 DASD image left mid-update (marked dirty, a cluster counted that nothing uses):
    /// `info` says so with the choices, a boot's open refuses it naming them, `dasd repair
    /// --dry-run` changes nothing, and `dasd repair` makes it whole.
    #[test]
    fn a_dirty_image_is_shown_refused_and_repaired() {
        let dir = std::env::temp_dir().join(format!("solstice-dasd-dirty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("d.qcow2");
        let shown = p.display().to_string();
        create(&shown, "6602-050", false).unwrap();
        let mut bytes = std::fs::read(&p).unwrap();
        bytes[72 + 7] |= 1;
        let rt = u64::from_be_bytes(bytes[48..56].try_into().unwrap()) as usize;
        let block = u64::from_be_bytes(bytes[rt..rt + 8].try_into().unwrap()) as usize;
        bytes[block..block + 2].copy_from_slice(&2u16.to_be_bytes()); // the header counted twice
        std::fs::write(&p, &bytes).unwrap();

        let info = describe(&shown).unwrap();
        assert!(info.dirty);
        let line = info_lines(&info).into_iter().find(|l| l.starts_with("dirty")).expect("a dirty line");
        let g = solstice_devices::DiskGeometry { sectors: unit_geometry("6602-050").unwrap().sectors, ..solstice_devices::dasd::default_geometry() };
        let refusal = solstice_devices::DasdImage::open(&p, g, true).unwrap_err().to_string();
        for text in [&line, &refusal] {
            for choice in ["mid-update", "solstice dasd repair", "--dry-run", "qemu-img check -r all", "solstice init DIR --from PACKAGE"] {
                assert!(text.contains(choice), "{choice}: {text}");
            }
        }
        let dry = repair(&shown, true).unwrap();
        assert!(dry.contains("1 cluster(s) counted more than used would be released") && dry.contains("dirty bit would be cleared"), "{dry}");
        assert!(std::fs::read(&p).unwrap() == bytes, "a dry run changes nothing");
        let done = repair(&shown, false).unwrap();
        assert!(done.contains("1 cluster(s) counted more than used released") && done.contains("dirty bit cleared"), "{done}");
        assert!(!describe(&shown).unwrap().dirty);
        assert!(repair(&shown, false).unwrap().contains("nothing to repair"));
        drop(solstice_devices::DasdImage::open(&p, g, true).unwrap());
        let qemu = solstice_host::tool::Tool::QemuImg;
        if qemu.found() {
            let out = qemu.command().args(["check", &shown]).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        }
        assert!(repair(&dir.join("none.qcow2").display().to_string(), true).is_err());
    }

    /// `dasd repair` refuses a raw image (it keeps no refcounts) and one a run holds (its lock),
    /// writing nothing; an error of the image's own names the image once.
    #[test]
    fn a_repair_is_refused_on_a_raw_image_and_while_the_image_is_held() {
        let dir = std::env::temp_dir().join(format!("solstice-dasd-repair-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("d.img");
        let raw_shown = raw.display().to_string();
        drop(Store::create(&raw, 1 << 20, Format::Raw).unwrap());
        let e = repair(&raw_shown, false).unwrap_err().0;
        assert!(e.contains("a raw image keeps no refcounts"), "{e}");
        assert_eq!(e.matches(&raw_shown).count(), 1, "{e}");

        let p = dir.join("d.qcow2");
        let shown = p.display().to_string();
        create(&shown, "6602-050", false).unwrap();
        let before = std::fs::read(&p).unwrap();
        let g = solstice_devices::DiskGeometry { sectors: unit_geometry("6602-050").unwrap().sectors, ..solstice_devices::dasd::default_geometry() };
        let held = solstice_devices::DasdImage::open(&p, g, true).unwrap();
        for dry_run in [true, false] {
            let e = repair(&shown, dry_run).unwrap_err().0;
            assert!(e.starts_with(&format!("DASD image {shown} is locked by another run")), "{e}");
        }
        drop(held);
        assert!(std::fs::read(&p).unwrap() == before, "a refused repair writes nothing");

        // damage the engine names, the image named once
        let mut bytes = before.clone();
        bytes[48..56].copy_from_slice(&(1u64 << 40).to_be_bytes());
        std::fs::write(&p, &bytes).unwrap();
        for e in [repair(&shown, true).unwrap_err().0, describe(&shown).unwrap_err().0] {
            assert_eq!(e.matches(&shown).count(), 1, "{e}");
        }
        crate::remove_test_dir(&dir);
    }

    /// A repair that takes a STALE lock over says so, before its own line.
    #[test]
    fn a_repair_names_a_stale_lock_it_took_over() {
        let dir = std::env::temp_dir().join(format!("solstice-dasd-repair-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("d.qcow2");
        let shown = p.display().to_string();
        create(&shown, "6602-050", false).unwrap();
        let dead = 999_999u32;
        if solstice_host::process::process_alive(dead as i32) {
            crate::remove_test_dir(&dir);
            return;
        }
        std::fs::write(lock_path(&shown), format!("solstice pid {dead} holds {shown}\n")).unwrap();
        let out = repair(&shown, false).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}");
        assert!(lines[0].contains("STALE LOCK") && lines[0].contains(&dead.to_string()), "{out}");
        assert!(lines[1].contains("nothing to repair"), "{out}");
        assert!(!Path::new(&lock_path(&shown)).exists());
        crate::remove_test_dir(&dir);
    }
}
