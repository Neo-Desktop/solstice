//! Removable media in a running machine: the disc in the optical drive and the cartridge in
//! the tape unit, changed by the operator.
//!
//! ```text
//!     solstice media DIR load /path/to/disc.iso      (or .iso.bz2 / .iso.gz, or a URL)
//!     solstice media DIR eject
//!     solstice media DIR status
//!     solstice media DIR --tape load /path/to/save.tap   (or a URL)
//!     solstice media DIR --tape eject
//!     solstice media DIR --diskette load M1|M2 /path/to/magazine/   (a System/38's magazine)
//!     solstice media DIR --diskette load M1.3|S1 /path/to/diskette.imd   (one slot's diskette)
//!     solstice media DIR --diskette eject M1|M2|M1.3|S1|S2|S3
//!     solstice media mk-s38-aipl-floppy TAPE.tap|TAPE.aws OUT.imd    (no machine: the AIPL floppy made from a tape)
//!     solstice media mk-blank-diskette FORMAT OUT.imd       (no machine: a blank diskette, format 1, 2d-256, 2d-512 or 2d-1k)
//!     solstice media mk-text-tape OUT.tap|OUT.aws            (no machine: a labeled reel of text records, for tests)
//! ```
//!
//! The command writes media.request (atomically) in the running machine's session, which it
//! finds through DIR/sessions/current; the machine picks it up between laps and at its service
//! tick (within about half a second of wall clock, however long the guest idles), mounts or
//! removes the disc under the optical unit, records one OPERATOR event, and writes what the
//! drive holds to media.current in the session.  With no machine running, a load or an eject
//! is refused; `status` reads the last session's.  A System/38's diskettes are the exception:
//! with no machine running, `--diskette load` and `eject` change `storage/diskettes.json`, what
//! the next boot finds in the drive (each place and the ImageDisk file its diskette is, written
//! by the system where it is; `solstice_media::s38_diskette`), and `status` reads it there.  A
//! compressed disc is
//! decompressed by the command, once, into the machine's cache, before the request is
//! written; the request names both files.
//!
//! There is one request file, so one request at a time: a request is written only where none
//! is pending, and the command waits [`PENDING_WAIT`] for the machine to take one that is (an
//! eject and a load in a row arrive in order); a request still pending then is not replaced
//! -- the second is refused, naming the first.

use std::path::{Path, PathBuf};

use solstice_formats::json;
use solstice_media::medium::{self, Medium, Named, Origin};

use crate::config::{IplType, Keylock};
pub use solstice_machine_impi::s38::Location;
use crate::control::Ask;
use crate::panel_feed::PanelFeed;
use crate::run::Step;
use crate::system::Refused;

/// What the drives hold, in the session: written whenever a medium changes.
pub const CURRENT: &str = "media.current";

pub fn media_cache(machine: &Path) -> PathBuf {
    machine.join("cache").join("media")
}

/// The VOL1 label's volume identifier, read by the tape unit's own reader: `None` when the
/// image is empty, unlabeled or unreadable.
pub fn tape_volume_id(path: &str) -> Option<String> {
    solstice_devices::tape_volume_id_of(Path::new(path)).ok().flatten().filter(|v| !v.is_empty())
}

/// The names a tape unit's cartridge goes by: a SIMH `.tap` or an AWSTAPE `.aws`.  Every tape
/// unit takes both, and the name decides which container a file is
/// ([`solstice_formats::tape::is_aws`]).
pub const TAPE_FORMS: [&str; 2] = [".tap", ".aws"];

/// A file dialog's filter for a tape image: its label and its patterns, each name in both cases.
pub fn tape_filter() -> (String, Vec<String>) {
    let patterns = TAPE_FORMS.iter().flat_map(|f| [format!("*{f}"), format!("*{}", f.to_uppercase())]).collect();
    (format!("Tape images ({})", TAPE_FORMS.join(", ")), patterns)
}

/// A drive whose medium the operator changes: the optical drive or the tape unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Optical,
    Tape,
}

impl Unit {
    /// Its name in a control request and in the drives' facts.
    pub fn name(self) -> &'static str {
        match self {
            Unit::Optical => "optical",
            Unit::Tape => "tape",
        }
    }
}

/// A change of a drive's medium the operator asks of the running machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaRequest {
    /// A disc into the optical drive.
    LoadDisc(Disc),
    /// A cartridge into the tape unit.
    LoadCartridge(Cartridge),
    /// The drive's disc or cartridge out.
    Eject(Unit),
    /// A System/38's diskette magazine drive: `location`'s diskettes out, and `files` in, each
    /// at its magazine position (none: the location left empty, an eject).
    Diskettes { location: Location, files: Vec<(u8, PathBuf)> },
}

/// A request of the control panel's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelRequest {
    /// Deliver one physical control-panel function notification.
    CpFunction(PanelFunction),
    /// The keylock turned.
    Keylock(Keylock),
    /// Function 02: the IPL type the next IPL takes selected.
    IplType(IplType),
    /// Function 03, start an IPL; a type and a position named with it are selected first.
    StartIpl { ipl_type: Option<IplType>, keylock: Option<Keylock> },
    /// The power button (the System/38's Power On; its power off is the operator's own).
    PowerOn,
    PowerOff,
    /// An AS/400's Unit Emergency switch thrown to Off: the processor's power removed whatever
    /// the keylock's position.
    EmergencyOff,
    /// The System/38's utility power interrupted and back: the system's power goes where it
    /// stands, and with the Auto-IMPL switch on and the function enabled the system IMPLs.
    PowerFail,
    /// The System/38's Auto-IMPL switch, on or off.
    AutoImpl(bool),
    /// The System/38's rotary switches and maintenance mode switch, each named one set.
    Switches { left: Option<u8>, right: Option<u8>, maintenance: Option<bool> },
    /// The System/38's Load switch: the function the rotary switches select.
    Load,
    /// One key of a control panel that has keys of its own, pressed once.
    Key(PanelKey),
}

/// A key of the 9404 B10's control panel, as the operator presses it: the two halves of the
/// Select switch, Enter, and the power switch pressed down.  (The power switch pressed up is
/// `power on`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKey {
    SelectUp,
    SelectDown,
    Enter,
    DelayedOff,
}

impl PanelKey {
    pub const ALL: [PanelKey; 4] = [PanelKey::SelectUp, PanelKey::SelectDown, PanelKey::Enter, PanelKey::DelayedOff];
    /// The names, as the forms list them.
    pub const NAMES: &'static str = "select-up, select-down, enter or delayed-off";

    pub fn name(self) -> &'static str {
        match self {
            PanelKey::SelectUp => "select-up",
            PanelKey::SelectDown => "select-down",
            PanelKey::Enter => "enter",
            PanelKey::DelayedOff => "delayed-off",
        }
    }
}

impl std::str::FromStr for PanelKey {
    type Err = ();

    fn from_str(s: &str) -> Result<PanelKey, ()> {
        let s = s.trim().to_ascii_lowercase();
        PanelKey::ALL.into_iter().find(|k| k.name() == s).ok_or(())
    }
}

/// A control-panel function the operator sends the guest as a service notification: one byte
/// on the wire.  Functions 02 and 03 are the panel's own (`ipl-type` and `ipl`), carried out by
/// the service processor, so they are refused here rather than sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelFunction(u8);

impl PanelFunction {
    /// The function's number, as the notification carries it.
    pub fn number(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for PanelFunction {
    type Error = &'static str;

    fn try_from(number: u8) -> Result<PanelFunction, &'static str> {
        match number {
            2 => Err("control panel function 02 selects the IPL type: ask for it with ipl-type"),
            3 => Err("control panel function 03 starts an IPL: ask for it with ipl"),
            n => Ok(PanelFunction(n)),
        }
    }
}

impl std::str::FromStr for PanelFunction {
    type Err = &'static str;

    /// Decimal digits only, without signs or truncation.
    fn from_str(text: &str) -> Result<PanelFunction, &'static str> {
        const RANGE: &str = "a control panel function is a decimal number from 0 to 255";
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(RANGE);
        }
        text.parse::<u8>().map_err(|_| RANGE)?.try_into()
    }
}

impl std::fmt::Display for PanelFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:02}", self.0)
    }
}

impl MediaRequest {
    /// The operator's line for a change of media that failed, `why`.
    pub fn failed(&self, why: &str) -> String {
        let (unit, action, path) = match self {
            MediaRequest::LoadDisc(d) => (Unit::Optical, "load", d.path()),
            MediaRequest::LoadCartridge(c) => (Unit::Tape, "load", c.path()),
            MediaRequest::Eject(unit) => (*unit, "eject", "None".to_string()),
            MediaRequest::Diskettes { location, files } => {
                let action = if files.is_empty() { "eject" } else { "load" };
                return format!("diskette magazine drive change FAILED ({action} {location}): {why}");
            }
        };
        format!("{} media change FAILED ({action} {path}): {why}", unit.name())
    }
}

fn now_text() -> String {
    crate::sys::Civil::local(crate::sys::now() as i64).iso().replace('T', " ")
}

/// A load of the image `named` into `unit`, as the command resolves it: a disc decompressed or
/// fetched into the machine's cache, a cartridge fetched.  Refused when the image cannot be had.
pub fn load(machine: &Path, unit: Unit, named: &str) -> Result<MediaRequest, String> {
    let cache = media_cache(machine);
    let named = Named::given(named);
    match unit {
        Unit::Tape => {
            let (file, _note) = medium::cartridge(&named, Some(&cache)).map_err(|e| format!("media --tape load: {}", e.message))?;
            if !file.is_file() {
                return Err(format!("media --tape load: {}: no such file", file.display()));
            }
            Ok(MediaRequest::LoadCartridge(Cartridge { file, named }))
        }
        Unit::Optical => {
            let disc = medium::resolve(Some(&named), Origin::MediaLoad, Some(&cache));
            let Some(file) = disc.path else { return Err(format!("media load: {named}: {}", disc.why)) };
            Ok(MediaRequest::LoadDisc(Disc { file, named }))
        }
    }
}

/// A load of `named` into the System/38's diskette magazine drive at `location`: for a
/// magazine, a directory of its diskettes' ImageDisk files (`.imd`), which go into its slots in
/// name order, slot 1 first, or by the slot each name begins with (`03-SLV1C.imd`; in magazine 2
/// the drive's position 11-20 too), or one file, which the magazine holds alone in its slot 1;
/// for one slot (`M1.3`, `S1`), one file.  Refused when there is nothing to load, or more than
/// the magazine holds.
pub fn diskette_load(location: Location, named: &str) -> Result<MediaRequest, String> {
    let at = Path::new(named);
    let refused = |why: String| Err(format!("media --diskette load {location} {named}: {why}"));
    let first = *location.positions().start();
    if !location.magazine() {
        if !at.is_file() {
            return refused("no such file (a slot takes one diskette's .imd file)".to_string());
        }
        return Ok(MediaRequest::Diskettes { location, files: vec![(first, at.to_path_buf())] });
    }
    if at.is_file() {
        return Ok(MediaRequest::Diskettes { location, files: vec![(first, at.to_path_buf())] });
    }
    if !at.is_dir() {
        return refused("no such directory or file (a magazine takes a directory of .imd files, or one .imd file for its slot 1)".to_string());
    }
    let images = crate::s38::diskette_files(at);
    if images.is_empty() {
        return refused("no diskette in it (.imd files)".to_string());
    }
    let numbered = images.iter().filter(|(n, _)| n.is_some()).count();
    if numbered != 0 && numbered != images.len() {
        return refused("some of its files begin with a slot number and some do not: number all or none".to_string());
    }
    if images.len() > 10 {
        return refused(format!("{} diskettes, and a magazine holds 10", images.len()));
    }
    let mut files = Vec::new();
    for (k, (named_slot, p)) in images.into_iter().enumerate() {
        let position = match named_slot {
            None => first + k as u8,
            Some(n @ 1..=10) => first + n - 1,
            Some(n) if location.holds(n) => n,
            Some(_) => return refused(format!("{}: its name does not begin with its slot, 1-10", p.display())),
        };
        if files.iter().any(|(q, _)| *q == position) {
            return refused(format!("{}: a second diskette for {}", p.display(), solstice_media::s38_diskette::place(position)));
        }
        files.push((position, p));
    }
    Ok(MediaRequest::Diskettes { location, files })
}

/// A diskette as the System/38's drive holds it, for media.current: its magazine position, its
/// volume, the file it is (`None`: a diskette made in memory, its writes kept there).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldDiskette {
    pub position: u8,
    pub volume: String,
    pub path: Option<String>,
}

/// What media.current in `session` says the drive holds.
pub fn status(session: &Path) -> Option<json::Value> {
    let text = std::fs::read_to_string(session.join(CURRENT)).ok()?;
    json::parse(&text).ok()
}

/// A disc in the optical drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disc {
    /// The plain (uncompressed) disc image the machine reads, ISO 9660 or UDF.
    pub file: PathBuf,
    /// What the operator named for it: the image itself, a compressed image decompressed into
    /// the machine's cache, or a URL fetched into it.
    pub named: Named,
}

impl Disc {
    /// The disc at `file`, named as itself.
    pub fn file(file: &Path) -> Disc {
        Disc { file: file.to_path_buf(), named: Named::File(file.to_path_buf()) }
    }

    /// The disc a resolved medium is, when the drive holds one.
    pub fn of(medium: &Medium) -> Option<Disc> {
        let file = medium.path.clone()?;
        let named = medium.source.clone().unwrap_or_else(|| Named::File(file.clone()));
        Some(Disc { file, named })
    }

    /// The plain image's path, as the drives' facts and the bus take it.
    pub fn path(&self) -> String {
        self.file.display().to_string()
    }

    /// The image's size in bytes, or the refusal of a change that cannot read it.
    pub fn size(&self) -> Result<u64, Refused> {
        std::fs::metadata(&self.file).map(|m| m.len()).map_err(|e| Refused(format!("{}: {}", self.path(), crate::link::strerror(&e))))
    }

    /// The volume identifier of its primary volume descriptor.
    pub fn volume(&self) -> String {
        medium::volume_id(&self.file)
    }

    /// Its blocks at `block_size` (0 when the image cannot be read).
    pub fn blocks(&self, block_size: u64) -> u64 {
        std::fs::metadata(&self.file).map_or(0, |m| m.len() / block_size.max(1))
    }

    /// The disc as the run's configuration banner says it, read from `origin`: the image, its
    /// volume, and how it came from what was named.
    pub fn describe(&self, origin: &str) -> String {
        format!("{}  volume {}  ({origin}){}", self.path(), self.volume(), self.named.via(&self.path()))
    }
}

/// A cartridge in the tape unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cartridge {
    /// The SIMH-format .tap image the unit reads and writes.
    pub file: PathBuf,
    /// What the operator named for it: the image itself, or a URL fetched into the machine's
    /// cache.
    pub named: Named,
}

impl Cartridge {
    /// The image's path, as the drives' facts and the bus take it.
    pub fn path(&self) -> String {
        self.file.display().to_string()
    }
}

/// What the drives hold: the disc in the optical drive and the cartridge in the tape unit,
/// `None` where one is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Media {
    pub disc: Option<Disc>,
    pub cartridge: Option<Cartridge>,
}

impl Media {
    /// The disc as the run's configuration banner says it, read from `origin` -- or that the
    /// drive is empty.
    pub fn describe_disc(&self, origin: &str) -> String {
        self.disc.as_ref().map_or_else(|| format!("NO DISC -- no disc was named -- ({origin}): the optical drive is empty"), |d| d.describe(origin))
    }
    /// The blocks of the disc, at `block_size` (0 when the drive holds none).
    pub fn blocks(&self, block_size: u64) -> u64 {
        self.disc.as_ref().map_or(0, |d| d.blocks(block_size))
    }
}

/// The machine's side: what is in the drives.
#[derive(Clone)]
pub struct Drive {
    /// The session the drive's file is in.
    pub dir: PathBuf,
    pub media: Media,
    /// A System/38's diskette magazine drive, as its last IPL or change left it.
    pub diskettes: Option<Vec<HeldDiskette>>,
    /// The disc on the optical unit's open tray: the one the system ejected, which its load
    /// takes back in.  An operator's change empties it.
    pub tray: Option<Disc>,
}

impl Drive {
    pub fn new(session: &Path, media: Media) -> Drive {
        Drive { dir: session.to_path_buf(), media, diskettes: None, tray: None }
    }

    /// media.current in the session: the drive's state, and the front panel's chassis facts --
    /// the optical drive's only on a machine that has one (`optical_declared`).
    pub fn write_current(&self, wire: &PanelFeed, blocks: u64, steps: Step, tape_declared: bool, optical_declared: bool) {
        let disc = self.media.disc.as_ref();
        let (path, volume) = (disc.map(Disc::path), disc.map(Disc::volume));
        let text = |s: Option<&str>| s.map_or(json::Value::Null, |s| json::Value::String(s.to_string()));
        let mut cur = json::Object::new();
        cur.set("path", text(path.as_deref()));
        cur.set("source", text(disc.map(|d| d.named.to_string()).as_deref()));
        cur.set("volume", text(volume.as_deref()));
        cur.set("blocks", if disc.is_some() { blocks as i64 } else { 0 });
        cur.set("step", steps.0 as i64);
        cur.set("since", now_text());
        if optical_declared {
            wire.optical(path.as_deref(), volume.as_deref()); // the front panel's chassis fact
        }
        if tape_declared {
            let tape = self.media.cartridge.as_ref().map(Cartridge::path);
            let tv = tape.as_deref().and_then(tape_volume_id);
            let mut t = json::Object::new();
            t.set("path", text(tape.as_deref()));
            t.set("volume", text(tv.as_deref()));
            cur.set("tape", t);
            wire.tape(tape.as_deref(), tv.as_deref());
        }
        if let Some(held) = &self.diskettes {
            let list: Vec<json::Value> = held
                .iter()
                .map(|d| {
                    let mut o = json::Object::new();
                    o.set("position", d.position as i64);
                    o.set("location", Location::of(d.position).map_or_else(String::new, |l| l.to_string()));
                    o.set("place", solstice_media::s38_diskette::place(d.position));
                    o.set("volume", d.volume.as_str());
                    o.set("path", text(d.path.as_deref()));
                    json::Value::Object(o)
                })
                .collect();
            cur.set("diskettes", json::Value::Array(list));
            // the front panel's: a fact for each magazine and I/O slot
            for place in Location::ALL {
                let file = |d: &HeldDiskette| d.path.as_deref().and_then(|p| Path::new(p).file_name()).map(|n| n.to_string_lossy().to_string());
                let here: Vec<(u8, &str, Option<String>)> = held.iter().filter(|d| place.holds(d.position)).map(|d| (d.position, d.volume.as_str(), file(d))).collect();
                let here: Vec<(u8, &str, Option<&str>)> = here.iter().map(|(p, v, f)| (*p, *v, f.as_deref())).collect();
                wire.diskette(&place.to_string(), &here);
            }
        }
        let tmp = self.dir.join(format!("{CURRENT}.tmp"));
        if std::fs::write(&tmp, json::Value::Object(cur).dump()).is_ok() {
            let _ = std::fs::rename(&tmp, self.dir.join(CURRENT));
        }
    }

    /// A disc or a cartridge changed while the processor has no power: the drive holds it for
    /// the next IPL.  `tape_declared`: the machine has a tape unit; `block_size`: the optical
    /// unit's.  Returns the operator's line, or why the change could not be made.
    pub fn change(&mut self, req: &MediaRequest, tape_declared: bool, block_size: u64) -> Result<String, Refused> {
        let held = &mut self.media;
        match req {
            MediaRequest::LoadCartridge(_) | MediaRequest::Eject(Unit::Tape) if !tape_declared => {
                Err(Refused("this machine declares no tape unit".to_string()))
            }
            MediaRequest::LoadCartridge(c) => Ok(tape_line(held.cartridge.replace(c.clone()).as_ref(), Some(c))),
            MediaRequest::Eject(Unit::Tape) => Ok(tape_line(held.cartridge.take().as_ref(), None)),
            MediaRequest::LoadDisc(d) => {
                d.size()?;
                Ok(optical_line(held.disc.replace(d.clone()).as_ref(), Some(d), block_size))
            }
            MediaRequest::Eject(Unit::Optical) => Ok(optical_line(held.disc.take().as_ref(), None, block_size)),
            MediaRequest::Diskettes { .. } => Err(Refused("this machine has no diskette magazine drive".to_string())),
        }
    }
}

fn basename(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// The operator's line for a change of the optical drive, from the disc it held, `old`, to
/// the one it holds, `new` (`None`: ejected); `block_size` the optical unit's.
pub fn optical_line(old: Option<&Disc>, new: Option<&Disc>, block_size: u64) -> String {
    let was = old.map_or("empty".to_string(), |d| basename(&d.file));
    match new {
        None => format!("optical media EJECTED (was {was}): the drive reports no media"),
        Some(d) => format!(
            "optical media LOADED: {} (volume {}, {} blocks; was {was})",
            basename(Path::new(&d.named.to_string())),
            d.volume(),
            d.blocks(block_size)
        ),
    }
}

/// The operator's line for a change of the tape unit, from the cartridge it held, `old`, to
/// the one it holds, `new` (`None`: unloaded).
pub fn tape_line(old: Option<&Cartridge>, new: Option<&Cartridge>) -> String {
    let was = old.map_or("empty".to_string(), |c| basename(&c.file));
    match new {
        None => format!("tape cartridge UNLOADED (was {was}): the unit reports no cartridge"),
        Some(c) => format!(
            "tape cartridge LOADED: {} (volume {}; was {was})",
            basename(&c.file),
            tape_volume_id(&c.path()).unwrap_or_else(|| "unlabeled".to_string())
        ),
    }
}

/// `solstice panel DIR keylock M|N | ipl-type A|B|C|D | ipl [A|B|C|D] [--keyswitch ...]
/// | power on|off | function N`: a request of the control panel's, asked of the running machine: what the
/// machine said of it, or why it refused.
pub fn cmd_panel_request(machine: &str, req: PanelRequest) -> i32 {
    let dir = Path::new(machine);
    if !dir.is_dir() {
        eprintln!("panel: no machine directory {machine}");
        return 1;
    }
    crate::control::report("panel", crate::control::ask_once(dir, &Ask::Panel(req), ANSWER_WAIT))
}

/// How long a command waits for the machine to perform a panel request or an eject it took.
const ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
/// How long `media load` waits: the machine fetches or decompresses what is named first.
const LOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(3600);

/// `solstice media status`: what media.current in the session `dir` (the running one, else the
/// last) says the drive and the tape unit hold, and a request pending.
fn status_lines(dir: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    let cur = status(dir);
    // a System/38's drives are its diskette magazine drive and its tape unit: no optical drive
    let s38 = cur.as_ref().is_some_and(|c| c.get("diskettes").is_some());
    match cur.as_ref().and_then(|c| c.get("path").and_then(json::Value::as_str)) {
        _ if s38 => {}
        Some(path) => {
            let c = cur.as_ref().expect("a current");
            let src = c.get("source").and_then(json::Value::as_str);
            lines.push(format!(
                "in the drive: {path} (volume {}, {} blocks, since step {}){}",
                c.get("volume").and_then(json::Value::as_str).unwrap_or("None"),
                c.get("blocks").and_then(json::Value::as_i64).unwrap_or(0),
                c.get("step").and_then(json::Value::as_i64).unwrap_or(0),
                src.map_or(String::new(), |s| Named::given(s).via(path))
            ));
        }
        None => lines.push(format!(
            "in the drive: {}",
            if cur.is_some() { "no media" } else { "unknown (no media.current -- is the machine running?)" }
        )),
    }
    if let Some(list) = cur.as_ref().and_then(|c| c.get("diskettes")).and_then(json::Value::as_array) {
        for location in Location::ALL {
            let here: Vec<String> = list
                .iter()
                .filter(|d| d.get("location").and_then(json::Value::as_str) == Some(location.to_string().as_str()))
                .map(|d| {
                    format!(
                        "{} {}{}",
                        d.get("place").and_then(json::Value::as_str).unwrap_or("-"),
                        d.get("volume").and_then(json::Value::as_str).unwrap_or("-"),
                        d.get("path").and_then(json::Value::as_str).map_or_else(|| " (in memory)".to_string(), |p| format!(" ({p})"))
                    )
                })
                .collect();
            lines.push(format!("diskette {location}: {}", if here.is_empty() { "empty".to_string() } else { here.join(", ") }));
        }
    }
    if let Some(t) = cur.as_ref().and_then(|c| c.get("tape")) {
        lines.push(format!(
            "in the tape unit: {}",
            match t.get("path").and_then(json::Value::as_str) {
                Some(p) => format!("{p} (volume {})", t.get("volume").and_then(json::Value::as_str).unwrap_or("-")),
                None => "no cartridge".to_string(),
            }
        ));
    }
    lines
}

/// The `storage/` of the machine directory `dir`, when it is a System/38 that IMPLs from its
/// media (a toy has no diskette drive): where its drive's state is kept.
fn s38_storage(dir: &Path) -> Option<PathBuf> {
    let c = crate::assets::load_chassis(&dir.display().to_string()).ok()?;
    (c.machine.image == solstice_environment::cisc::ImageKind::S38).then(|| crate::assets::storage(dir))
}

/// `solstice media DIR [--tape] load|eject|status [PATH]`.
pub fn cmd_media(machine: &str, tape: bool, action: &str, path: Option<&str>) -> i32 {
    let dir = Path::new(machine);
    if !dir.is_dir() {
        eprintln!("media: no machine directory {machine}");
        return 1;
    }
    // a stopped System/38: its drive is what storage/diskettes.json names, read by the next boot
    if action == "status" && crate::snapshot::running_pid(dir).is_none() {
        if let Some(storage) = s38_storage(dir) {
            println!("the machine is not running: the drive holds what the next boot reads");
            for line in crate::s38::diskette_lines(&storage) {
                println!("{line}");
            }
            return 0;
        }
    }
    if action == "status" {
        match crate::session::current(dir) {
            Some(session) => {
                for line in status_lines(&session) {
                    println!("{line}");
                }
            }
            None => println!("in the drive: unknown (no session yet -- the machine has not run)"),
        }
        return 0;
    }
    let unit = if tape { Unit::Tape } else { Unit::Optical };
    let ask = match (action, path) {
        ("load", None) => {
            eprintln!("media load: which image?");
            return 1;
        }
        // the machine resolves what is named, on its own host: a path is made absolute here
        ("load", Some(named)) => Ask::Load {
            unit,
            media: if named.contains("://") { named.to_string() } else { medium::absolute(named).display().to_string() },
        },
        ("eject", _) => Ask::Eject(unit),
        (other, _) => {
            eprintln!("media: unknown action {} (load PATH | eject | status)", crate::topology::py_repr(other));
            return 1;
        }
    };
    let wait = if matches!(ask, Ask::Load { .. }) { LOAD_WAIT } else { ANSWER_WAIT };
    crate::control::report("media", crate::control::ask_once(dir, &ask, wait))
}

/// `solstice media DIR --diskette load|eject PLACE [PATH]`: a System/38's magazine, magazine
/// slot or I/O slot changed while it runs (the machine reads the files; a path is made absolute
/// here), or, with no machine running, in `storage/diskettes.json` ([`diskettes_stopped`]).
pub fn cmd_media_diskette(machine: &str, action: &str, location: &str, path: Option<&str>) -> i32 {
    let dir = Path::new(machine);
    if !dir.is_dir() {
        eprintln!("media: no machine directory {machine}");
        return 1;
    }
    let location = match location.parse::<Location>() {
        Ok(l) => l,
        Err(why) => {
            eprintln!("media --diskette: {why}");
            return 2;
        }
    };
    let ask = match (action, path) {
        ("load", None) => {
            eprintln!("media --diskette load {location}: which {}?", if location.magazine() { "magazine (a directory of .imd files, or one .imd file)" } else { "diskette (its .imd file)" });
            return 1;
        }
        ("load", Some(named)) => Ask::Diskette { location, media: Some(medium::absolute(named).display().to_string()) },
        ("eject", None) => Ask::Diskette { location, media: None },
        ("eject", Some(extra)) => {
            eprintln!("media --diskette eject {location}: takes no image ({extra})");
            return 2;
        }
        (other, _) => {
            eprintln!("media --diskette: unknown action {} (load PLACE PATH | eject PLACE)", crate::topology::py_repr(other));
            return 1;
        }
    };
    if crate::snapshot::running_pid(dir).is_none() {
        let Some(storage) = s38_storage(dir) else {
            eprintln!("media --diskette: {machine} is not a System/38 with a diskette magazine drive (init --model S38)");
            return 1;
        };
        let Ask::Diskette { media, .. } = &ask else { unreachable!("a diskette request") };
        return match diskettes_stopped(&storage, location, media.as_deref()) {
            Ok(line) => {
                println!("{line}");
                0
            }
            Err(why) => {
                eprintln!("{why}");
                1
            }
        };
    }
    crate::control::report("media", crate::control::ask_once(dir, &ask, ANSWER_WAIT))
}

/// A place changed with no machine running: `location`'s positions emptied in `storage`'s
/// `diskettes.json`, and with `named` (a magazine's directory or one file, or a slot's file, as
/// [`diskette_load`] takes them) each diskette placed ([`place_diskettes`]).  The operator's
/// line, or why not.
pub fn diskettes_stopped(storage: &Path, location: Location, named: Option<&str>) -> Result<String, String> {
    let files = match named {
        None => Vec::new(),
        Some(named) => {
            let MediaRequest::Diskettes { files, .. } = diskette_load(location, named)? else { unreachable!("a diskette load") };
            files
        }
    };
    let line = place_diskettes(storage, location, &files)?;
    Ok(format!("{line}; the machine is not running: the next boot finds the drive so"))
}

/// `location`'s positions emptied in `storage`'s `diskettes.json` and each of `files`
/// (position, ImageDisk file) placed (`solstice_media::s38_diskette::change`): every file is
/// read first, so a change that cannot be made changes nothing.  The operator's line.
pub(crate) fn place_diskettes(storage: &Path, location: Location, files: &[(u8, PathBuf)]) -> Result<String, String> {
    use solstice_media::s38_diskette;
    let action = if files.is_empty() { "eject" } else { "load" };
    let failed = |e: String| format!("media --diskette {action} {location}: {e}");
    let out = s38_diskette::change(storage, location.positions(), files).map_err(failed)?;
    let volume = |p: &Path| s38_diskette::read(p).map_or_else(|_| "unreadable".to_string(), |d| d.volume);
    let base = storage.parent().unwrap_or(storage);
    let put: Vec<(u8, String)> = files.iter().map(|(n, p)| (*n, volume(&base.join(p)))).collect();
    let mut line = format!("diskette {location}: {}", if files.is_empty() { "empty".to_string() } else { crate::s38::volumes_text(&put) });
    // where they came from, once: the directory they share, or the one file
    match files {
        [] => {}
        [(_, one)] => line.push_str(&format!(" from {}", one.display())),
        [(_, first), ..] => line.push_str(&format!(" from {}", first.parent().unwrap_or(first).display())),
    }
    let gone: Vec<(u8, String)> = out.iter().map(|h| (h.position, volume(&h.path))).collect();
    line.push_str(&format!("; out: {}", if gone.is_empty() { "nothing".to_string() } else { crate::s38::volumes_text(&gone) }));
    Ok(line)
}

/// The date and time an ImageDisk file's header carries, `DD/MM/YYYY HH:MM:SS`, now.
pub(crate) fn imd_stamp() -> String {
    let n = crate::sys::Civil::local(crate::sys::now() as i64);
    let t = n.iso();
    let time = t.split('T').nth(1).unwrap_or("00:00:00");
    format!("{:02}/{:02}/{:04} {}", n.day, n.month, n.year, &time[..time.len().min(8)])
}

/// `solstice media mk-s38-aipl-floppy TAPE.tap|TAPE.aws OUT.imd`: the System/38's AIPL floppy (the
/// installation diskette) made from the CPF distribution tape (`solstice_media::s38_install`),
/// dated today, written whole as its ImageDisk file.
pub fn cmd_media_mk_s38_aipl_floppy(tape: &str, out: &str) -> i32 {
    let now = crate::sys::Civil::local(crate::sys::now() as i64);
    let created = format!("{:02}{:02}{:02}", now.year.rem_euclid(100), now.month, now.day);
    match solstice_media::s38_install::write_from_tape(Path::new(tape), Path::new(out), &created, &imd_stamp()) {
        Ok(built) => {
            println!(
                "{out}: the System/38's AIPL floppy (the installation diskette), an ImageDisk file of {} bytes of sectors (IBM 2D, 1K data sectors): QFILE1.Q001 the genesis object's load/dump stream, {} bytes, on cylinder 1; QFILE1.Q002 the installer's, {} bytes, from cylinder 2 (lifted from the tape's save of QSYS, {} objects); created {created}",
                built.bytes.len(),
                built.streams[0],
                built.streams[1],
                built.objects
            );
            0
        }
        Err(e) => {
            eprintln!("media mk-s38-aipl-floppy: {e}");
            1
        }
    }
}

/// `solstice media mk-blank-diskette FORMAT OUT.imd`: a blank diskette in one of IBM's formats
/// (`1`, `2d-256`, `2d-512`, `2d-1k`), never initialized, as its ImageDisk file.
pub fn cmd_media_mk_blank_diskette(format: &str, out: &str) -> i32 {
    use solstice_formats::imd::Format;
    let Some(f) = Format::named(format) else {
        eprintln!("media mk-blank-diskette: {format}: the formats are {}", Format::ALL.map(Format::name).join(", "));
        return 2;
    };
    match solstice_media::s38_diskette::blank(Path::new(out), f, &imd_stamp()) {
        Ok(()) => {
            println!("{out}: a blank diskette, format {f}, never initialized (INZDKT initializes it)");
            0
        }
        Err(e) => {
            eprintln!("media mk-blank-diskette: {e}");
            1
        }
    }
}

/// Today as a tape label's creation date carries it, `yyddd`: the year's last two digits and the
/// day of the year.
pub(crate) fn label_date_today() -> String {
    let now = crate::sys::Civil::local(crate::sys::now() as i64);
    let leap = now.year % 4 == 0 && (now.year % 100 != 0 || now.year % 400 == 0);
    let before: [u32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let ddd = before[(now.month as usize).clamp(1, 12) - 1] + now.day + u32::from(leap && now.month > 2);
    format!("{:02}{ddd:03}", now.year.rem_euclid(100))
}

/// `solstice media mk-text-tape OUT`: a composed reel of text records
/// (`solstice_media::text_tape`), dated today, in the container the name gives: AWSTAPE for
/// `.aws`, SIMH's `.tap` otherwise.
pub fn cmd_media_mk_text_tape(out: &str) -> i32 {
    let created = label_date_today();
    match solstice_media::text_tape::write(Path::new(out), &solstice_media::text_tape::default_lines(), &created) {
        Ok(w) => {
            println!(
                "{out}: a standard-labeled reel in {} form, {} bytes: volume {}, file {} of {} fixed {}-byte records in {} block(s) of {}, created {created}",
                if w.aws { "AWSTAPE" } else { "SIMH .tap" },
                w.bytes,
                solstice_media::text_tape::VOLUME,
                solstice_media::text_tape::FILE_ID,
                w.records,
                solstice_media::text_tape::RECORD,
                w.blocks,
                solstice_media::text_tape::BLOCK
            );
            0
        }
        Err(e) => {
            eprintln!("media mk-text-tape: {e}");
            1
        }
    }
}

// -- the state file (`solstice_formats::state`)

impl Drive {
    /// The media the operator's requests left in the drives: the disc's image and what was
    /// named for it, and the cartridge's image.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        let disc = self.media.disc.as_ref();
        w.put(&disc.map(Disc::path));
        w.put(&disc.map(|d| d.named.to_string()));
        w.put(&self.media.cartridge.as_ref().map(Cartridge::path));
    }

    /// The media a state's drives held; what was named for a cartridge is not in a state, and
    /// reads as its image.
    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let path: Option<String> = r.get()?;
        let named: Option<String> = r.get()?;
        let tape: Option<String> = r.get()?;
        self.media = Media {
            disc: path.map(|p| Disc { named: named.map_or_else(|| Named::File(PathBuf::from(&p)), |n| Named::given(&n)), file: PathBuf::from(p) }),
            cartridge: tape.map(|p| Cartridge { named: Named::File(PathBuf::from(&p)), file: PathBuf::from(p) }),
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diskette_load_puts_a_magazines_files_in_its_slots_and_one_file_in_one_slot() {
        let dir = std::env::temp_dir().join(format!("solstice-diskette-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["mag", "named", "mixed", "empty"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for name in ["SLV2A.imd", "SLV2B.imd", "README", "old.img"] {
            std::fs::write(dir.join("mag").join(name), b"x").unwrap();
        }
        for name in ["01-SLV2A.imd", "10-SLV2K.imd"] {
            std::fs::write(dir.join("named").join(name), b"x").unwrap();
        }
        for name in ["01-SLV2A.imd", "SLV2B.imd"] {
            std::fs::write(dir.join("mixed").join(name), b"x").unwrap();
        }
        let named = |l: Location, p: &Path| diskette_load(l, &p.display().to_string());
        let positions = |r: Result<MediaRequest, String>| match r.unwrap() {
            MediaRequest::Diskettes { files, .. } => files.into_iter().map(|(p, _)| p).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
        // in name order, slot 1 first; only .imd files
        assert_eq!(positions(named(Location::M1, &dir.join("mag"))), [1, 2]);
        assert_eq!(positions(named(Location::M2, &dir.join("mag"))), [11, 12]);
        // or by the slot each name begins with
        assert_eq!(positions(named(Location::M2, &dir.join("named"))), [11, 20]);
        assert!(named(Location::M1, &dir.join("mixed")).unwrap_err().contains("number all or none"));
        // one slot's file; a directory or nothing is refused
        assert_eq!(positions(named(Location::Slot(2), &dir.join("mag").join("SLV2A.imd"))), [22]);
        assert_eq!(positions(named(Location::InMagazine(13), &dir.join("mag").join("SLV2A.imd"))), [13]);
        assert!(named(Location::Slot(1), &dir.join("mag")).unwrap_err().contains("no such file"));
        assert!(named(Location::M1, &dir.join("empty")).unwrap_err().contains("no diskette in it"));
        assert!(named(Location::M1, &dir.join("none")).unwrap_err().contains("no such directory or file"));
        // a magazine given one file holds it alone, in its slot 1
        assert_eq!(positions(named(Location::M2, &dir.join("mag").join("SLV2B.imd"))), [11]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn media_load_decompresses_a_compressed_disc_and_names_both() {
        use std::io::Write;
        let bzip2 = solstice_host::tool::Tool::Bzip2;
        if !bzip2.expected() && !bzip2.found() {
            return; // a host that ships no bzip2 and has none to make the compressed disc with
        }
        let dir = std::env::temp_dir().join(format!("solstice-media-bz2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // a minimal ISO 9660 image: 18 blocks, the volume descriptor at block 16
        let mut raw = vec![0u8; 18 * 2048];
        raw[16 * 2048] = 1;
        raw[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"CD001");
        raw[16 * 2048 + 40..16 * 2048 + 72].copy_from_slice(format!("{:<32}", "SECOND").as_bytes());
        let src = dir.join("disc.iso.bz2");
        let mut child = solstice_host::tool::Tool::Bzip2
            .command()
            .arg("-c")
            .stdin(std::process::Stdio::piped())
            .stdout(std::fs::File::create(&src).unwrap())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&raw).unwrap();
        assert!(child.wait().unwrap().success());
        let machine = dir.join("machine");
        std::fs::create_dir_all(&machine).unwrap();
        let MediaRequest::LoadDisc(disc) = load(&machine, Unit::Optical, src.to_str().unwrap()).unwrap() else { panic!("not a disc") };
        assert_eq!(disc.named.to_string(), src.to_str().unwrap());
        assert!(disc.file.starts_with(media_cache(&machine)), "{}", disc.path());
        assert_eq!(std::fs::read(&disc.file).unwrap(), raw);
        crate::remove_test_dir(&dir);
    }
}
