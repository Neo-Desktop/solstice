//! The machine's state, saved whole: snapshots, the problem package, and the resume.
//!
//! One writer serves both.  At a crossing between laps the machine's every owner writes its
//! sections of `machine.state` ([`solstice_formats::state`]); the system adds its own.  A
//! **snapshot** is that state with the declaration and a manifest, in a ustar archive under
//! `DIR/storage/snapshots/`; the run either goes on or stops.  A **problem package** (`solstice
//! panic`) stops the machine and carries the same state with a report, the screens and the run's
//! logs, under `panic/` in the run's session (`DIR/sessions/<stamp>/panic/`), compressed by the host's `gzip` when there is one.  Both begin with
//! `README.txt`, the warning that the package can hold secrets.
//!
//! The DASD images are never carried: the manifest names each one with its size, inode,
//! modification time and generation (`solstice_devices::dasd::generation`), and a resume refuses
//! an image that has been written since.  Under the debugger's copy-on-write overlays
//! (`[debug] checkpoints`) the images are only read and the disks the machine sees are each
//! image with its overlay's chain of layers: a package taken then (format 3) also names each
//! chain -- the image, the overlay's directory and name, its layers, the image's generation when
//! the overlay was attached -- and a resume stands each disk on its chain again.  A debugger
//! checkpoint is such a package, kind `checkpoint`, which also carries what the state leaves
//! out of the service processor (the panel's selections, a power request) and what the front
//! panel had seen of its panel.  A resume builds the machine from the snapshot's own
//! declaration and boot choices, attaches what the build lacks, and reads every section over
//! what it built; the state it then holds is saved again and must be the bytes it read (every
//! section but `WALL`, which carries the run's wall time), or the resume is refused, naming the
//! sections that differ.

use solstice_machine_ppcas::PowerPcMachine;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use solstice_host::tool::Tool;
use std::process::Stdio;

use solstice_formats::json::{self, Object, Value};
use solstice_formats::state::{self, Parsed, StateError};
use solstice_formats::tar;
use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_media::medium::Named;

use crate::run::{Ea, Step};
use crate::service_processor;
use crate::stops::Class;
use crate::sys;
use crate::system::{Ipl, System};
use crate::twinax::Lu;

/// Snapshots, in the machine's storage.
pub const SNAPSHOTS: &str = "snapshots";
/// Problem packages, in the session of the instance they were taken of.
pub const PANICS: &str = "panic";
/// What `init --from` leaves for `boot --resume`, in the machine's storage.
pub const RESUME_STATE: &str = "resume.state";
pub const RESUME_MANIFEST: &str = "resume.json";
/// The state taken at an abnormal stop when `[log] keep_state_at_stop` is on, in the session.
pub const STOP_STATE: &str = "stop.state";
pub const STOP_MANIFEST: &str = "stop.json";
/// The package format this engine writes for a checkpoint that names no overlay chain (format 1
/// for any other package, which an earlier engine reads too).
pub const PACKAGE_FORMAT: i64 = 2;
/// The package format this engine writes for a package that names overlay chains: each chain's
/// `layers` names one snapshot of the overlay's qcow2 file.
pub const CHAINS_FORMAT: i64 = 3;
/// The package formats this engine reads.
pub const PACKAGE_FORMATS: [i64; 3] = [1, 2, CHAINS_FORMAT];

/// Which package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Snapshot,
    Panic,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Snapshot => "snapshot",
            Kind::Panic => "panic",
        }
    }
}

/// A save the machine is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub kind: Kind,
    pub reason: String,
    /// Stop the machine once the state is taken (always, for a problem package).
    pub stop: bool,
    /// Where the package, or why there is none, is told: the control port's client that asked
    /// (`None`: the run's own `--snapshot-at`, or a stop's).
    pub answer: Option<crate::control::Answer>,
}

impl Request {
    /// The run's own `--snapshot-at AT`: a snapshot, the run stopping once it is taken.
    pub fn snapshot_at(at: Step) -> Request {
        Request { kind: Kind::Snapshot, reason: format!("--snapshot-at {at}"), stop: true, answer: None }
    }

    /// The request's reason as a stop's text adds it: " (reason)", or nothing.
    fn parenthesised(&self) -> String {
        if self.reason.is_empty() { String::new() } else { format!(" ({})", self.reason) }
    }

    /// The request's reason as an event adds it: " -- reason", or nothing.
    fn dashed(&self) -> String {
        if self.reason.is_empty() { String::new() } else { format!(" -- {}", self.reason) }
    }
}

// -- the system's sections ----------------------------------------------------------------------

impl System<'_> {
    /// The system's own state: the chassis's ledgers, the run loop, the bus's facts, the
    /// narrators' memories, the printers' jobs, the drives' media, the traps.
    fn save_own(&self, w: &mut state::Writer) {
        // the store's ledger, main store's, and whether the system powered the machine off: one
        // run of fields, as the state has always carried them
        self.chassis.nv.save_state(w);
        self.main_store.save_state(w);
        w.put(&self.powered_off);
        self.laps.save_state(w);
        self.bus.save_state(w);
        w.put(&self.bus_events);
        w.put(&service_processor::hold(&self.battery).sp);
        w.put(&self.front_panel.front);
        self.panels.save_state(w);
        w.count(self.chassis.consoles.len());
        for (lu, c) in &self.chassis.consoles {
            w.put(lu);
            w.bool(c.panels.is_some());
            if let Some(p) = &c.panels {
                p.save_state(w);
            }
        }
        w.count(self.printers.len());
        for (lu, p) in &self.printers {
            w.put(lu);
            p.save_state(w);
        }
        // (a flag the state has always carried: the drives are tracked)
        w.bool(true);
        self.chassis.drive.save_state(w);
        w.u64(self.delivered_external);
        w.put(&self.traps);
        w.put(&self.last_trap);
        w.put(&self.chassis.session.last_panel);
    }

    fn load_own(&mut self, r: &mut state::Reader) -> Result<(), StateError> {
        self.chassis.nv.load_state(r)?;
        self.main_store.load_state(r)?;
        self.powered_off = r.get()?;
        self.laps.load_state(r)?;
        self.bus.load_state(r)?;
        self.bus_events = r.get()?;
        service_processor::hold(&self.battery).sp = r.get()?;
        self.front_panel.front = r.get()?;
        self.panels.load_state(r)?;
        let n = r.count()?;
        if n != self.chassis.consoles.len() {
            return Err(r.error(&format!("{n} console(s) in the state, {} here", self.chassis.consoles.len())));
        }
        for (lu, c) in self.chassis.consoles.iter_mut() {
            let (got, has): (Lu, bool) = (r.get()?, r.bool()?);
            if got != *lu || has != c.panels.is_some() {
                return Err(r.error(&format!("console LU {got} in the state does not match LU {lu} here")));
            }
            if let Some(p) = c.panels.as_mut() {
                p.load_state(r)?;
            }
        }
        let n = r.count()?;
        if n != self.printers.len() {
            return Err(r.error(&format!("{n} printer(s) in the state, {} here", self.printers.len())));
        }
        for (lu, p) in self.printers.iter_mut() {
            let got: Lu = r.get()?;
            if got != *lu {
                return Err(r.error(&format!("printer LU {got} in the state, LU {lu} here")));
            }
            p.load_state(r)?;
        }
        if !r.bool()? {
            return Err(r.error("the state tracks no media drives; this engine always does"));
        }
        self.chassis.drive.load_state(r)?;
        self.delivered_external = r.u64()?;
        self.traps = r.get()?;
        self.last_trap = r.get()?;
        self.chassis.session.last_panel = r.get()?;
        Ok(())
    }

    /// The run's wall time so far: this session's, and what a resumed run carried in.
    fn run_seconds(&self) -> f64 {
        sys::now() - self.chassis.session.t0 + self.wall_carry
    }

    /// Every narrator's panels: the system console's, then each station's.
    fn all_panels(&self) -> Vec<&crate::panel::ConsolePanels> {
        std::iter::once(&self.panels).chain(self.chassis.consoles.values().filter_map(|c| c.panels.as_ref())).collect()
    }

    /// The `WALL` section: host time, which no two runs share -- the run's seconds so far and,
    /// per narrator, when its first panel came.
    fn save_wall(&self, w: &mut state::Writer) {
        w.put(&self.run_seconds());
        let firsts: Vec<Option<f64>> = self.all_panels().iter().map(|p| p.first_panel_t.map(|t| t - p.t0)).collect();
        w.put(&firsts);
    }

    /// The wall time a resumed run carries, re-anchored now -- as the run is about to go on, so
    /// neither the save's own pause nor the resume's build counts: the narration's "run time"
    /// is the time the machine ran.
    fn load_wall(&mut self, r: &mut state::Reader) -> Result<(), StateError> {
        let secs: f64 = r.get()?;
        let firsts: Vec<Option<f64>> = r.get()?;
        let now = sys::now();
        self.wall_carry = secs - (now - self.chassis.session.t0);
        let mut i = 0;
        let mut shift = |p: &mut crate::panel::ConsolePanels| {
            p.t0 = now - secs;
            p.first_panel_t = firsts.get(i).copied().flatten().map(|d| p.t0 + d);
            i += 1;
        };
        shift(&mut self.panels);
        for c in self.chassis.consoles.values_mut() {
            if let Some(p) = c.panels.as_mut() {
                shift(p);
            }
        }
        Ok(())
    }
}

impl System<'_> {
    /// Look for a save to take: the boot's `--snapshot-at` step reached.  When one is due and
    /// `halt`, the machine is asked to stop at the next instruction so the lap ends and the save
    /// is taken between laps.  (A client's request is queued by [`System::save_asked`].)
    pub(crate) fn poll_snapshot(&mut self, m: &mut Machine, halt: bool) {
        if self.snapshot_due.is_some() {
            return;
        }
        if let Some(at) = self.snapshot_at {
            if self.steps() >= at {
                self.snapshot_at = None;
                self.snapshot_due = Some(Request::snapshot_at(at));
                if halt {
                    m.request_stop();
                }
            }
        }
    }

    /// A client's request for a save: due, taken between laps (when `halt`, the lap is ended at
    /// the next instruction); refused while another is due.
    pub(crate) fn save_asked(&mut self, m: &mut Machine, req: Request, answer: crate::control::Answer, halt: bool) {
        if let Some(due) = &self.snapshot_due {
            return answer.refused(&format!("a {} is being taken; one at a time", due.kind.name()));
        }
        self.snapshot_due = Some(Request { answer: Some(answer), ..req });
        if halt {
            m.request_stop();
        }
    }
}

/// The `ENVR` section's version: 2 since the gate carries its derived operands and the heap
/// check's answer took the gate role's place.
const ENVR_VERSION: u16 = 2;

impl Ipl<'_> {
    /// The whole machine's state: the machine's sections, then `ENVR` (the environment), `SYS_`
    /// (the system) and `WALL` (the run's wall time, not compared on a resume).
    pub fn state_file(&self) -> Result<state::File, StateError> {
        self.state_file_as(solstice_bus::bus::STATE_VERSION)
    }

    /// [`Instance::state_file`] with the bus's section at `bus_version`.
    fn state_file_as(&self, bus_version: u16) -> Result<state::File, StateError> {
        self.system.machine_state_file(&self.machine, solstice_machine_ppcas::cpu::cpu::STATE_VERSION, bus_version)
    }

    /// Read a saved state over this instance, built as the saved one was; then save it again
    /// and refuse, naming each section, when what it now holds is not what it read.
    pub fn load_state_file(&mut self, p: &Parsed) -> Result<(), StateError> {
        self.system.load_machine_state(&mut self.machine, p)
    }
}

impl System<'_> {
    /// The state of machine `m` with this system: [`Ipl::state_file`], the processor's section at
    /// `cpu_version` and the bus's at `bus_version`.
    pub(crate) fn machine_state_file(&self, m: &Machine, cpu_version: u16, bus_version: u16) -> Result<state::File, StateError> {
        let mut f = state::File::new();
        m.save_state_versions(&mut f, cpu_version, bus_version)?;
        f.section("ENVR", ENVR_VERSION, |w| self.environment.save_state(w))?;
        f.section("SYS_", 1, |w| self.save_own(w))?;
        f.section("WALL", 1, |w| self.save_wall(w))?;
        Ok(f)
    }

    /// [`Ipl::load_state_file`] over machine `m` and this system.
    pub(crate) fn load_machine_state(&mut self, m: &mut Machine, p: &Parsed) -> Result<(), StateError> {
        let (_, extents) = Machine::saved_storage(p)?;
        let regions: Vec<(u64, u64)> = extents.into_iter().collect();
        self.main_store.attach_saved(m, &regions);
        m.load_state(p)?;
        let mut r = p.require("ENVR")?.reader(&[ENVR_VERSION])?;
        self.environment.load_state(&mut r)?;
        r.finish()?;
        let mut r = p.require("SYS_")?.reader(&[1])?;
        self.load_own(&mut r)?;
        r.finish()?;
        let mut r = p.require("WALL")?.reader(&[1])?;
        self.load_wall(&mut r)?;
        r.finish()?;
        // saved again as it was read: a processor or bus section read at an earlier version, at that one
        let bus_version = p.get("BUS_").map_or(solstice_bus::bus::STATE_VERSION, |s| s.version);
        let cpu_version = p.get("CPU_").map_or(solstice_machine_ppcas::cpu::cpu::STATE_VERSION, |s| s.version);
        let again = self.machine_state_file(m, cpu_version, bus_version)?;
        let mut differ = Vec::new();
        for s in &p.sections {
            if s.tag == "WALL" {
                continue;
            }
            match again.sections.iter().find(|x| x.tag == s.tag) {
                Some(x) if x.payload == s.payload => {}
                Some(x) => differ.push(format!("{} ({} bytes read, {} held)", s.tag, s.payload.len(), x.payload.len())),
                None => differ.push(format!("{} (not held)", s.tag)),
            }
        }
        for x in &again.sections {
            if p.get(&x.tag).is_none() {
                differ.push(format!("{} (held, not in the state)", x.tag));
            }
        }
        if !differ.is_empty() {
            return Err(StateError::new(format!(
                "the machine read back does not save as the state it read: {}",
                differ.join(", ")
            )));
        }
        Ok(())
    }
}

// -- what a package says -----------------------------------------------------------------------

/// One DASD image as a snapshot names it.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskRef {
    pub unit: String,
    pub image: String,
    pub size: u64,
    pub inode: u64,
    pub device: u64,
    pub mtime_ns: i64,
    pub generation: u64,
    /// The snapshot the image keeps of the disk the state saw, in its qcow2 snapshot table
    /// (`None`: a raw image, or one under an overlay -- the image as it stands is that disk
    /// while its generation has not moved).
    pub snapshot: Option<String>,
    /// The image the snapshot named, when `init --from` wrote this one from it for a resume
    /// (the disk it kept, under the new machine's name; the disk it carried, copied): the path
    /// the state names this unit's image by, which a unit on this image must find in the state.
    pub made_from: Option<String>,
    /// The path the state names the unit's image by, when it is not `image` (a carried copy's
    /// original; a resumed unit's first image) -- what `init --from` records as `made_from`.
    pub state_image: Option<String>,
}

impl DiskRef {
    /// The image at `path` as it stands now.
    pub fn of(unit: &str, path: &str) -> Result<DiskRef, String> {
        let m = std::fs::metadata(path).map_err(|e| format!("DASD image {path}: {e}"))?;
        let id = std::fs::File::open(path).ok().and_then(|f| solstice_host::fs::identity(&f));
        Ok(DiskRef {
            unit: unit.to_string(),
            image: path.to_string(),
            size: m.len(),
            inode: id.map_or(0, |id| id.inode),
            device: id.map_or(0, |id| id.device),
            mtime_ns: solstice_host::fs::modified_ns(&m),
            generation: solstice_devices::dasd::generation(Path::new(path)),
            snapshot: None,
            made_from: None,
            state_image: None,
        })
    }

    /// The image at `path` as it stands now, its disk kept in its snapshot table as `snapshot`.
    pub fn kept(unit: &str, path: &str, snapshot: Option<String>) -> Result<DiskRef, String> {
        Ok(DiskRef { snapshot, ..DiskRef::of(unit, path)? })
    }

    pub(crate) fn to_json(&self) -> Value {
        let mut o = Object::new()
            .with("unit", self.unit.as_str())
            .with("image", self.image.as_str())
            .with("size", self.size as i64)
            .with("inode", self.inode as i64)
            .with("device", self.device as i64)
            .with("mtime_ns", self.mtime_ns)
            .with("generation", self.generation as i64)
            .with("snapshot", self.snapshot.clone());
        if let Some(from) = &self.made_from {
            o.set("made_from", from.as_str());
        }
        if let Some(named) = &self.state_image {
            o.set("state_image", named.as_str());
        }
        o.into()
    }

    fn from_json(v: &Value) -> Option<DiskRef> {
        let n = |k: &str| v.get(k).and_then(Value::as_i64);
        Some(DiskRef {
            unit: v.get("unit")?.as_str()?.to_string(),
            image: unredact(v.get("image")?.as_str()?),
            size: n("size")? as u64,
            inode: n("inode")? as u64,
            device: n("device")? as u64,
            mtime_ns: n("mtime_ns")?,
            generation: n("generation")? as u64,
            snapshot: v.get("snapshot").and_then(Value::as_str).map(str::to_string),
            made_from: v.get("made_from").and_then(Value::as_str).map(unredact),
            state_image: v.get("state_image").and_then(Value::as_str).map(unredact),
        })
    }

    /// The path the state names this unit's image by.
    pub fn named_in_state(&self) -> &str {
        self.state_image.as_deref().unwrap_or(&self.image)
    }

    /// Why the image now is not the one this names, or `None` when it is.  An image that keeps
    /// the snapshot is the one named however it was written since: the snapshot is the disk.
    pub fn changed(&self) -> Option<String> {
        if let Some(name) = &self.snapshot {
            return match solstice_devices::qcow2::Qcow2::open(Path::new(&self.image), false) {
                Ok(q) if q.find(name).is_some() => None,
                Ok(_) => Some(format!("{} no longer keeps the snapshot {name} (it was deleted from its snapshot table): resume refused", self.image)),
                Err(e) => Some(format!("DASD image {}: {e}: resume refused", self.image)),
            };
        }
        let now = match DiskRef::of(&self.unit, &self.image) {
            Ok(now) => now,
            Err(e) => return Some(format!("{e}: resume refused")),
        };
        if now.generation != self.generation {
            return Some(format!(
                "{} has been written since this snapshot (generation {}, snapshot {}): resume refused",
                self.image, now.generation, self.generation
            ));
        }
        if (now.inode, now.device, now.size) != (self.inode, self.device, self.size) {
            return Some(format!("{} is not the file this snapshot names (another file in its place): resume refused", self.image));
        }
        if now.mtime_ns != self.mtime_ns {
            return Some(format!("{} has been changed since this snapshot (its modification time moved): resume refused", self.image));
        }
        None
    }
}

/// What a package's manifest says.
#[derive(Clone, Debug)]
pub struct Manifest {
    pub kind: String,
    pub reason: String,
    pub step: Step,
    pub pc: Ea,
    pub ipl_type: String,
    pub keylock: String,
    /// What was named for the media the IPL began with (`None`: the drive was empty).
    pub cdrom: Option<Named>,
    pub tape: Option<Named>,
    pub disks: Vec<DiskRef>,
    pub commit: String,
    pub with_state: bool,
    /// The saved run's taint (`DEBUG-TAINTED: ...`), when a debugger changed it.
    pub debug_tainted: Option<String>,
    /// Each overlaid disk's chain (format 3): the disks the state saw.
    pub chains: Vec<ChainRef>,
    /// What the state leaves out of the service processor's panel (a checkpoint's).
    pub panel: Option<PanelCarry>,
    /// The package carries its disks (the CISC machine's, `<package>.dasd/`).
    pub disks_carried: bool,
    /// Whose state it is.
    pub machine_kind: MachineKind,
}

/// The machine a package's state is of (`machine_kind`; a package without it is RISC's).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MachineKind {
    #[default]
    Risc,
    Cisc,
    /// The System/38 (`crate::s38`).
    S38,
}

impl MachineKind {
    /// The name the manifest gives it.
    pub const fn name(self) -> &'static str {
        match self {
            MachineKind::Risc => "risc",
            MachineKind::Cisc => "cisc",
            MachineKind::S38 => "s38",
        }
    }
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest, String> {
        Manifest::of(&json::parse(text).map_err(|e| format!("manifest.json: {e}"))?)
    }

    /// The manifest a parsed `manifest.json` holds.
    pub fn of(v: &Value) -> Result<Manifest, String> {
        let format = v.get("format").and_then(Value::as_i64);
        if !format.is_some_and(|f| PACKAGE_FORMATS.contains(&f)) {
            return Err(format!("manifest.json: package format {:?}; this engine reads {PACKAGE_FORMATS:?}", v.get("format")));
        }
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        // a chain of no layer (saved before any disk write) stands on the image alone: any
        // engine resumes it
        let names_layers = |c: &Value| c.get("layers").and_then(Value::as_array).map_or(true, |l| !l.is_empty());
        let saved_overlays = |o: &Value| o.get("overlays").and_then(Value::as_array).is_some_and(|a| a.iter().any(names_layers));
        if format == Some(2) && [Some(v), v.get("stop_state")].into_iter().flatten().any(saved_overlays) {
            return Err(
                "manifest.json: package format 2 names an earlier engine's overlay chains (a layer and map file per layer), which this engine \
                 does not read: resume it with the build that saved it"
                    .to_string(),
            );
        }
        // A cold panic package nests the stopped machine's resumable manifest.  Read the
        // boot, disk and position facts from there while keeping the package's own kind and
        // reason.  Older packages written before this reader learned that shape remain useful.
        let saved = v.get("stop_state").filter(|s| s.get("machine_state").and_then(Value::as_bool) == Some(true)).unwrap_or(v);
        let boot = saved.get("boot").cloned().unwrap_or(Value::Null);
        let b = |k: &str| unredact(boot.get(k).and_then(Value::as_str).unwrap_or(""));
        // the manifest's text says an empty drive with ""
        let named = |text: String| Some(text).filter(|t| !t.is_empty()).map(|t| Named::given(&t));
        let disks = saved
            .get("disks")
            .and_then(Value::as_array)
            .unwrap_or(&[])
            .iter()
            .map(|d| DiskRef::from_json(d).ok_or_else(|| "manifest.json: a disk reference is incomplete".to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        let chains = saved
            .get("overlays")
            .and_then(Value::as_array)
            .unwrap_or(&[])
            .iter()
            .map(|c| ChainRef::from_json(c).ok_or_else(|| "manifest.json: an overlay chain is incomplete".to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        let panel = match saved.get("panel") {
            None | Some(Value::Null) => None,
            Some(p) => Some(PanelCarry::from_json(p).ok_or_else(|| "manifest.json: the panel's record is incomplete".to_string())?),
        };
        Ok(Manifest {
            kind: s("kind"),
            reason: s("reason"),
            step: Step(saved.get("step").and_then(Value::as_i64).unwrap_or(0) as u64),
            pc: Ea(u64::from_str_radix(saved.get("pc").and_then(Value::as_str).unwrap_or("").trim_start_matches("0x"), 16).unwrap_or(0)),
            ipl_type: b("ipl_type"),
            keylock: b("keylock"),
            cdrom: named(b("cdrom")),
            tape: named(b("tape")),
            disks,
            commit: saved.get("engine_commit").and_then(Value::as_str).unwrap_or("").to_string(),
            with_state: v.get("machine_state").and_then(Value::as_bool).unwrap_or(false),
            debug_tainted: [v, saved].iter().find_map(|o| o.get("debug_tainted").and_then(Value::as_str)).map(str::to_string),
            chains,
            panel,
            disks_carried: v.get("disks_carried").and_then(Value::as_bool).unwrap_or(false),
            machine_kind: match v.get("machine_kind").and_then(Value::as_str) {
                None => MachineKind::Risc,
                Some(k) => [MachineKind::Risc, MachineKind::Cisc, MachineKind::S38]
                    .into_iter()
                    .find(|m| m.name() == k)
                    .ok_or_else(|| format!("manifest.json: machine_kind {k:?}: not risc, cisc or s38"))?,
            },
        })
    }
}

/// One disk's copy-on-write overlay chain as a package names it: the image it lies over, where
/// its layers are, the layers (oldest first), the image's generation when the overlay was
/// attached, and the unit's shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainRef {
    pub image: PathBuf,
    pub dir: PathBuf,
    pub name: String,
    pub layers: Vec<u64>,
    pub generation: u64,
    pub sectors: u64,
    pub sector_size: usize,
}

impl ChainRef {
    pub fn to_json(&self) -> Value {
        Object::new()
            .with("image", self.image.display().to_string())
            .with("overlay_dir", self.dir.display().to_string())
            .with("overlay", self.name.as_str())
            .with("layers", Value::Array(self.layers.iter().map(|l| Value::from(*l)).collect()))
            .with("generation", self.generation)
            .with("sectors", self.sectors)
            .with("sector_size", self.sector_size as u64)
            .into()
    }

    fn from_json(v: &Value) -> Option<ChainRef> {
        let n = |k: &str| v.get(k).and_then(Value::as_i64).filter(|n| *n >= 0).map(|n| n as u64);
        let layers = v.get("layers")?.as_array()?.iter().map(|l| l.as_i64().filter(|n| *n > 0).map(|n| n as u64)).collect::<Option<Vec<_>>>()?;
        Some(ChainRef {
            image: PathBuf::from(unredact(v.get("image")?.as_str()?)),
            dir: PathBuf::from(unredact(v.get("overlay_dir")?.as_str()?)),
            name: v.get("overlay")?.as_str()?.to_string(),
            layers,
            generation: n("generation")?,
            sectors: n("sectors")?,
            sector_size: n("sector_size")? as usize,
        })
    }

    /// Why the disk cannot stand on this chain now, or `None`: the image has been written since
    /// the overlay was attached (its generation moved: the run's writes were folded into it, or
    /// it was booted without the overlay), or a layer of the chain is gone.
    pub fn refusal(&self) -> Option<String> {
        let now = solstice_devices::dasd::generation(&self.image);
        if now != self.generation {
            return Some(format!(
                "{} is at generation {now}; the overlay chain this state stands on was laid over generation {} -- the image has been \
                 written since (a run's disk writes folded into it with disk_writes = \"keep\" or \"new\", or a boot without the \
                 overlays): resume refused",
                self.image.display(),
                self.generation
            ));
        }
        solstice_devices::cow::missing_layers(&self.dir, &self.name, &self.layers).map(|why| format!("{why}, over {}: resume refused", self.image.display()))
    }
}

/// What a machine's state leaves out of its service processor -- the control panel's
/// selections and a power request -- and what the front panel had seen of the service
/// processor's panel: a checkpoint keeps them beside the state, and a restore of it, in place or
/// in a later process, puts them back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelCarry {
    pub selections: solstice_sp::PanelSelections,
    pub seen: crate::bus::PanelSeen,
}

impl PanelCarry {
    /// The machine's, as it stands.
    pub fn of(u: &System, m: &Machine) -> PanelCarry {
        PanelCarry { selections: m.service_processor_selections().unwrap_or_default(), seen: u.bus_events.panel_seen }
    }

    pub fn to_json(&self) -> Value {
        let s = &self.selections;
        let opt = |v: Option<u8>| v.map_or(Value::Null, |v| Value::from(u64::from(v)));
        let power = s.power.map_or(Value::Null, |p| Object::new().with("ipl", p.ipl).with("message", p.message.map(u64::from)).into());
        Object::new()
            .with("keylock", opt(s.keylock))
            .with("ipl_type", opt(s.ipl_type))
            .with("ipl_type_writes", s.ipl_type_writes)
            .with("power", power)
            .with("seen_displays", self.seen.displays())
            .with("seen_cleared", self.seen.cleared())
            .into()
    }

    fn from_json(v: &Value) -> Option<PanelCarry> {
        let byte = |k: &str| -> Option<Option<u8>> {
            match v.get(k)? {
                Value::Null => Some(None),
                n => u8::try_from(n.as_i64()?).ok().map(Some),
            }
        };
        let power = match v.get("power")? {
            Value::Null => None,
            p => Some(solstice_sp::PowerRequest {
                ipl: p.get("ipl")?.as_bool()?,
                message: match p.get("message") {
                    None | Some(Value::Null) => None,
                    Some(n) => Some(u32::try_from(n.as_i64()?).ok()?),
                },
            }),
        };
        let selections = solstice_sp::PanelSelections {
            keylock: byte("keylock")?,
            ipl_type: byte("ipl_type")?,
            ipl_type_writes: v.get("ipl_type_writes")?.as_i64().filter(|n| *n >= 0)? as u64,
            power,
        };
        let seen = crate::bus::PanelSeen::new(v.get("seen_displays")?.as_i64().filter(|n| *n >= 0)? as u64, v.get("seen_cleared")?.as_bool()?);
        Some(PanelCarry { selections, seen })
    }
}

/// The engine's own facts, for a manifest.
pub fn engine_facts(o: &mut Object) {
    let build = crate::version::build();
    o.set("engine_version", env!("CARGO_PKG_VERSION"));
    o.set("engine_commit", build.commit.as_str());
    o.set("rustc", build.rustc.as_str());
}

/// The host's facts, for a manifest: the kernel, the load, memory, the processor.
pub fn host_facts() -> Object {
    let h = solstice_host::sysinfo::facts();
    Object::new()
        .with("platform", solstice_host::platform::current().to_string())
        .with("kernel", h.kernel)
        .with("loadavg", h.loadavg)
        .with("mem_total", h.mem_total)
        .with("mem_available", h.mem_available)
        .with("cpu", h.cpu)
        .with("cpus", std::thread::available_parallelism().map_or(0, |n| n.get() as i64))
}

/// `$HOME` as `~` and the user's name as `<user>`, in text that leaves the host; and a credential
/// given inline (`[meridian.snusnu] token = "..."`, as chassis.toml or a CONFIG line has it)
/// blanked.
pub fn redact_home(text: &str) -> String {
    let mut t = redact_tokens(text);
    if let Some(home) = solstice_host::user::home() {
        let home = home.display().to_string();
        if home.len() > 1 {
            t = t.replace(&home, "~");
        }
    }
    if let Some(user) = solstice_host::user::login() {
        if user.len() > 2 {
            t = t.replace(&user, "<user>");
        }
    }
    t
}

/// What redacts a token: its value, the quoted string after `token = `.
pub const REDACTED: &str = "\"<redacted>\"";

/// Where a TOML string at the start of `v` ends: the index in `v` of its closing quote. A basic string (`"..."`) skips what a backslash escapes; a literal string
/// (`'...'`) has no escapes.
fn string_end(v: &str) -> Option<usize> {
    let quote = v.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let body = &v[1..];
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        if escaped {
            escaped = false;
        } else if quote == '"' && c == '\\' {
            escaped = true;
        } else if c == quote {
            return Some(1 + i);
        }
    }
    None
}

/// Every `token = "..."` or `token = '...'` (the key whole: not `token_file`) with its value
/// blanked.
fn redact_tokens(text: &str) -> String {
    const KEY: &str = "token";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(KEY) {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        let whole = !before.ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.');
        let after = &from[KEY.len()..];
        let value = after.trim_start_matches([' ', '\t']).strip_prefix('=').map(|v| v.trim_start_matches([' ', '\t']));
        match value.filter(|_| whole).and_then(|v| string_end(v).map(|end| (v, end))) {
            Some((v, end)) => {
                let eq = after.len() - v.len();
                out.push_str(KEY);
                out.push_str(&after[..eq]);
                out.push_str(REDACTED);
                rest = &v[end + 1..];
            }
            None => {
                out.push_str(KEY);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

// -- the package --------------------------------------------------------------------------------

/// One member of a package.
pub enum Member<'a> {
    Bytes(Vec<u8>),
    State(&'a state::File),
    File(PathBuf),
}

impl Member<'_> {
    fn size(&self) -> u64 {
        match self {
            Member::Bytes(b) => b.len() as u64,
            Member::State(f) => f.len(),
            Member::File(p) => std::fs::metadata(p).map_or(0, |m| m.len()),
        }
    }
}

/// What each member a package may carry holds, for the warning.
fn member_note(name: &str) -> Option<&'static str> {
    Some(match name {
        "machine.state" => {
            "ALL of main storage and every device's state: anything the system had in memory --\n\
             passwords typed since the last IPL (possibly in clear), your data, and IBM licensed\n\
             code (the operating system itself)."
        }
        "report/screens.txt" => {
            "what was on every display: your data on those screens, user IDs.  Fields the\n\
             system marked nondisplay (passwords) are blanked."
        }
        "report/state.txt" => {
            "processor registers (they can hold fragments of anything in memory), the call stack,\n\
             device and network state, and the instructions around the stop, disassembled."
        }
        "logs/" => {
            "what was typed (user IDs; passwords appear as **MASKED** unless the chassis sets\n\
             show_hidden_input), job and printer narration, the system serial number and unique ID,\n\
             the LAN adapter's address, file paths on this computer."
        }
        "config/" => "the machine's declaration, serial numbers, the system unique ID, the media's file names.",
        "manifest.json" => "the reason given, the boot's choices, the DASD images' names and sizes, facts about this computer.",
        _ => return None,
    })
}

/// The warning, naming exactly the members `names` holds.
pub fn readme(kind: Kind, reason: &str, step: Option<Step>, names: &[String]) -> String {
    let mut groups: Vec<&str> = Vec::new();
    for n in names {
        let g = if n.starts_with("logs/") {
            "logs/"
        } else if n.starts_with("config/") {
            "config/"
        } else {
            n.as_str()
        };
        if !groups.contains(&g) && member_note(g).is_some() {
            groups.push(g);
        }
    }
    let mut t = String::from(
        "WARNING: this package can contain secrets.  Send it only to someone you trust with them.\n\nIt contains:\n",
    );
    for g in &groups {
        let note = member_note(g).unwrap_or("");
        for (i, line) in note.lines().enumerate() {
            t.push_str(&format!("  {:<20} {line}\n", if i == 0 { *g } else { "" }));
        }
    }
    let mut left = vec!["your DASD images", "printer output", "media files"];
    if !groups.contains(&"machine.state") {
        left.insert(0, "main storage (no machine.state: the machine did not answer, or was stopped)");
    }
    t.push_str(&format!("It does not contain: {}.\n\n", left.join(", ")));
    t.push_str(&format!(
        "What it is: a solstice {} package{}.\nReason given: {}\n\
         To look inside: tar -xf FILE (every member but machine.state is plain text).\n",
        kind.name(),
        step.map_or(String::new(), |s| format!(" taken at instruction {s}")),
        if reason.is_empty() { "(none)" } else { reason }
    ));
    t
}

/// The host's `gzip`, when there is one.
fn gzip() -> Option<std::process::Child> {
    Tool::Gzip.command().arg("-6").arg("-c").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()
}

/// Write `members` (README.txt first, as given) as a ustar archive at `base` + `.tar`, or
/// `.tar.gz` through the host's gzip when `compress` and there is one.  Written beside as
/// `.partial`, synced, renamed whole and the directory synced, so a host crash leaves the
/// package whole or not there.  Returns the path and its size.
pub fn write_package(base: &Path, members: &[(String, Member)], compress: bool) -> io::Result<(PathBuf, u64)> {
    if let Some(dir) = base.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mtime = sys::now() as u64;
    let write_all = |out: &mut dyn Write| -> io::Result<()> {
        let mut t = tar::Writer::new(out);
        let mut dirs: Vec<String> = Vec::new();
        for (name, m) in members {
            if let Some((dir, _)) = name.rsplit_once('/') {
                if !dirs.iter().any(|d| d == dir) {
                    t.dir(dir, 0o755, mtime)?;
                    dirs.push(dir.to_string());
                }
            }
            match m {
                Member::Bytes(b) => t.file(name, 0o644, mtime, b)?,
                Member::State(f) => {
                    let mut buf = Vec::with_capacity(f.len() as usize);
                    f.write_to(&mut buf)?;
                    t.file(name, 0o644, mtime, &buf)?;
                }
                Member::File(p) => {
                    let mut src = std::fs::File::open(p)?;
                    let size = src.metadata()?.len();
                    let mut limited = (&mut src).take(size);
                    t.file_from(name, 0o644, mtime, size, &mut limited)?;
                }
            }
        }
        t.finish()?;
        Ok(())
    };
    let child = if compress { gzip() } else { None };
    let (path, partial) = match child {
        Some(mut child) => {
            let path = PathBuf::from(format!("{}.tar.gz", base.display()));
            let partial = PathBuf::from(format!("{}.partial", path.display()));
            let mut out = std::fs::File::create(&partial)?;
            let mut stdout = child.stdout.take().expect("piped");
            let copier = std::thread::spawn(move || io::copy(&mut stdout, &mut out).and_then(|_| out.sync_all()));
            let mut stdin = child.stdin.take().expect("piped");
            let wrote = write_all(&mut stdin);
            drop(stdin);
            let copied = copier.join().unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::Other, "the copy thread failed")));
            let status = child.wait()?;
            wrote?;
            copied?;
            if !status.success() {
                return Err(io::Error::new(io::ErrorKind::Other, format!("gzip exited {status}")));
            }
            (path, partial)
        }
        None => {
            let path = PathBuf::from(format!("{}.tar", base.display()));
            let partial = PathBuf::from(format!("{}.partial", path.display()));
            let mut out = io::BufWriter::new(std::fs::File::create(&partial)?);
            write_all(&mut out)?;
            out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
            (path, partial)
        }
    };
    std::fs::rename(&partial, &path)?;
    solstice_devices::cow::sync_parent(&path)?;
    let size = std::fs::metadata(&path)?.len();
    Ok((path, size))
}

/// Read a package (a plain or gzip'd ustar archive): each member's name and bytes, in order.
/// `want` filters which members' bytes are kept (every name is listed).
pub fn read_package(path: &Path, want: &dyn Fn(&str) -> bool) -> io::Result<Vec<(String, Option<Vec<u8>>)>> {
    let mut head = [0u8; 2];
    let gz = std::fs::File::open(path)?.read(&mut head)? == 2 && head == [0x1f, 0x8b];
    let mut child = None;
    let src: Box<dyn Read> = if gz {
        let mut c = Tool::Gzip
            .command()
            .arg("-dc")
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("{} is gzip'd and {}", path.display(), Tool::Gzip.cannot_run(&e))))?;
        let out = c.stdout.take().expect("piped");
        child = Some(c);
        Box::new(out)
    } else {
        Box::new(io::BufReader::new(std::fs::File::open(path)?))
    };
    let mut r = tar::Reader::new(src);
    let mut got = Vec::new();
    while let Some(h) = r.next_header()? {
        if h.kind != tar::Kind::File {
            continue;
        }
        let keep = want(&h.name);
        let data = if keep { Some(r.read_data()?) } else { None };
        got.push((h.name, data));
    }
    if let Some(mut c) = child {
        let _ = c.wait();
    }
    Ok(got)
}

/// The `manifest.json` of the package at `path`, read up to it and no further (the members after
/// it are never read): `None` when the archive holds none.  A gzip'd package whose `gzip` fails
/// before the manifest is read is an error.
pub fn read_manifest(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut head = [0u8; 2];
    let gz = std::fs::File::open(path)?.read(&mut head)? == 2 && head == [0x1f, 0x8b];
    let mut child = None;
    let src: Box<dyn Read> = if gz {
        let mut c = Tool::Gzip
            .command()
            .arg("-dc")
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("{} is gzip'd and {}", path.display(), Tool::Gzip.cannot_run(&e))))?;
        let out = c.stdout.take().expect("piped");
        child = Some(c);
        Box::new(out)
    } else {
        Box::new(io::BufReader::new(std::fs::File::open(path)?))
    };
    let mut r = tar::Reader::new(src);
    let mut found = None;
    let read = (|| {
        while let Some(h) = r.next_header()? {
            if h.kind == tar::Kind::File && h.name == "manifest.json" {
                found = Some(r.read_data()?);
                break;
            }
        }
        Ok::<(), io::Error>(())
    })();
    // the rest unread: gzip stops on the closed pipe
    drop(r);
    if let Some(mut c) = child {
        let status = c.wait()?;
        if found.is_none() && read.is_ok() && !status.success() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{}: gzip exited {status}", path.display())));
        }
    }
    read?;
    Ok(found)
}

// -- taking it ----------------------------------------------------------------------------------

/// A state taken at a crossing, waiting for the run's logs before it is packaged.
pub struct Captured {
    pub request: Request,
    pub step: Step,
    pub file: state::File,
    pub manifest: Object,
    pub report: String,
    pub screens: String,
}

/// The package's name in `folder`: its kind, the local time, the step.
pub(crate) fn package_base(folder: &Path, kind: Kind, step: Step) -> PathBuf {
    let stamp = sys::Civil::local(sys::now() as i64).stamp();
    folder.join(format!("{}-{stamp}-{step}", kind.name()))
}

/// A screen's rows with every nondisplay field blanked over its length (from the field's first
/// data position), and how many were.
pub fn screen_rows(scr: &solstice_devices::Rendered) -> (Vec<String>, usize) {
    let mut rows: Vec<Vec<char>> = scr.rows.iter().map(|r| r.chars().collect()).collect();
    let mut blanked = 0;
    for f in scr.fields.iter().filter(|f| f.hidden) {
        let n = f.data.len().max(f.text.chars().count());
        let (r, c0) = (f.row as usize, f.col as usize);
        if r == 0 || r > rows.len() {
            continue;
        }
        for ch in rows[r - 1].iter_mut().skip(c0.saturating_sub(1)).take(n + 1) {
            *ch = ' ';
        }
        blanked += 1;
    }
    (rows.into_iter().map(|r| r.into_iter().collect()).collect(), blanked)
}

/// Every station's screen as text, with the nondisplay fields blanked.
pub fn screens_text(u: &System, m: &Machine) -> String {
    let mut t = String::new();
    for (lu, c) in &u.chassis.consoles {
        let Some(scr) = m.console_screen(crate::twinax::STATION_PORT.into(), (*lu).into()) else {
            t.push_str(&format!("== station {} (LU {lu}): no screen\n\n", c.name));
            continue;
        };
        let (rows, blanked) = screen_rows(&scr);
        t.push_str(&format!(
            "== station {} (LU {lu}): cursor row {} column {}, system available {}, {} nondisplay field(s) blanked\n",
            c.name, scr.cursor.0, scr.cursor.1, scr.system_available, blanked
        ));
        let width = rows.first().map_or(80, |r| r.chars().count());
        t.push_str(&format!("+{}+\n", "-".repeat(width)));
        for row in rows {
            t.push_str(&format!("|{row}|\n"));
        }
        t.push_str(&format!("+{}+\n\n", "-".repeat(width)));
    }
    if u.chassis.consoles.is_empty() {
        t.push_str("(no display stations)\n");
    }
    t
}

/// The report: the processor, the sections, the bus and the service processor as the run's
/// own end-of-run report reads them.
pub fn report_text(u: &System, m: &mut Machine, file: &state::File, req: &Request) -> String {
    let mut t = String::new();
    t.push_str(&format!("solstice {} at instruction {}\nreason: {}\n\n", req.kind.name(), m.instructions_retired(), req.reason));
    t.push_str("== processor\n");
    let r = |m: &Machine, n: &str| n.parse::<Register>().map_or(0, |reg| m.read(reg));
    t.push_str(&format!(
        "pc {:#018x}  msr {:#018x}  lr {:#018x}  ctr {:#018x}\ncr {:#010x}  xer {:#018x}\n",
        r(m, "pc"),
        r(m, "msr"),
        r(m, "lr"),
        r(m, "ctr"),
        r(m, "cr"),
        r(m, "xer")
    ));
    // the code by its effective addresses' own forms, never by the frame it is fetched from
    t.push_str(&format!("pc in {}\nlr in {}\n", u.environment.name_code(r(m, "pc")), u.environment.name_code(r(m, "lr"))));
    for i in 0..32 {
        t.push_str(&format!("r{i:<2} {:#018x}{}", r(m, &format!("r{i}")), if i % 4 == 3 { "\n" } else { "  " }));
    }
    for (name, n) in [("srr0", 26), ("srr1", 27), ("dar", 19), ("dsisr", 18), ("sdr1", 25), ("sprg0", 272), ("sprg1", 273), ("sprg2", 274), ("sprg3", 275)] {
        t.push_str(&format!("{name} {:#018x}  ", m.read(Register::Spr(n))));
    }
    t.push_str(&format!("\nposition {:x?}\n\n== machine.state sections\n", m.position()));
    for s in &file.sections {
        t.push_str(&format!("{:<16} v{}  {:>12} bytes\n", s.tag, s.version, s.payload.len()));
    }
    t.push_str("\n== the run's counters\n");
    for (k, v) in &u.laps.ledger {
        t.push_str(&format!("{k}: {v}\n"));
    }
    t.push_str(&format!(
        "external deliveries {}, traps {}, console read pending {}\n",
        u.delivered_external,
        u.traps.len(),
        u.laps.console_read_pending
    ));
    t.push_str("\n== the bus\n");
    for line in u.bus_report(m) {
        t.push_str(&line);
        t.push('\n');
    }
    t.push_str("\n== the service processor\n");
    for line in u.sp_interface_report(m) {
        t.push_str(&line);
        t.push('\n');
    }
    redact_home(&t)
}

/// What a package's manifest says of the machine `m` with system `u` taken now: the package's
/// `kind` and `reason`, the step, the state `file`'s sections, the DASD images `disks` as they
/// stand, the overlay `chains` the disks stood on, and (a checkpoint) the panel's record.
#[allow(clippy::too_many_arguments)]
pub(crate) fn package_manifest(u: &System, m: &Machine, kind: &str, reason: &str, step: Step, file: &state::File, disks: &[DiskRef], chains: &[ChainRef], panel: Option<&PanelCarry>) -> Object {
    let format = if !chains.is_empty() {
        CHAINS_FORMAT
    } else if panel.is_none() {
        1
    } else {
        PACKAGE_FORMAT
    };
    let mut o = manifest_head(u.chassis, format, kind, reason, step, m.read(Register::Pc));
    o.set(
        "boot",
        Object::new()
            .with("ipl_type", u.ipl.ipl_type.letter())
            .with("keylock", u.ipl.keylock.name())
            .with("device", crate::topology::unit_role(u.load_source).as_str())
            // what was named for the media the IPL began with; "" for an empty drive
            .with("cdrom", u.media.disc.as_ref().map_or(String::new(), |d| d.named.to_string()))
            .with("tape", u.media.cartridge.as_ref().map_or(String::new(), |c| c.named.to_string())),
    );
    o.set("disks", Value::Array(disks.iter().map(DiskRef::to_json).collect()));
    if !chains.is_empty() {
        o.set("overlays", Value::Array(chains.iter().map(ChainRef::to_json).collect()));
    }
    if let Some(p) = panel {
        o.set("panel", p.to_json());
    }
    manifest_tail(&mut o, u.chassis, file);
    o
}

/// A manifest's first fields, any machine's: the package's format, kind and reason, where the
/// machine stood (`step`, `pc`), when (`taken`, local, and `taken_offset`, its seconds east of
/// UTC), the machine and session it was taken of, the engine.
pub(crate) fn manifest_head(chassis: &crate::vm::Chassis, format: i64, kind: &str, reason: &str, step: Step, pc: u64) -> Object {
    // the local time, and its offset east of UTC: the instant, across a change of the clocks
    let now = sys::now() as i64;
    let offset = sys::local_offset(now);
    let mut o = Object::new()
        .with("format", format)
        .with("kind", kind)
        .with("reason", reason)
        .with("step", step.0 as i64)
        .with("pc", format!("{pc:#x}"))
        .with("taken", sys::Civil::at(now, offset).iso())
        .with("taken_offset", offset)
        .with("machine_state", true)
        .with("machine", redact_home(&chassis.session.machine.display().to_string()))
        .with("session", chassis.session.dir.file_name().map_or_else(String::new, |n| n.to_string_lossy().to_string()));
    engine_facts(&mut o);
    o
}

/// A manifest's last fields, any machine's: each section of the state file with its digest,
/// the host, the debugger's taint and audit (when it changed the run), the command line.
pub(crate) fn manifest_tail(o: &mut Object, chassis: &crate::vm::Chassis, file: &state::File) {
    o.set(
        "sections",
        Value::Array(
            file.sections
                .iter()
                .map(|s| {
                    Object::new()
                        .with("tag", s.tag.as_str())
                        .with("version", s.version as i64)
                        .with("length", s.payload.len() as i64)
                        .with("sha256", solstice_formats::sha256::hex_digest(&s.payload))
                        .into()
                })
                .collect(),
        ),
    );
    o.set("host", host_facts());
    if let Some(line) = chassis.taint_line() {
        o.set("debug_tainted", line);
        let audit = chassis.debug.as_ref().map_or(&[][..], |d| &d.audit[..]);
        o.set("debug_audit", audit.iter().map(|l| Value::from(l.as_str())).collect::<Vec<_>>());
    }
    o.set("command_line", redact_home(&chassis.origin));
}

impl System<'_> {
    /// The disk images as they stand, by unit (under the debugger's overlays, the images the
    /// overlays lie over: they are not written then).
    pub(crate) fn disk_refs(&self) -> Result<Vec<DiskRef>, String> {
        self.kept_refs(&[])
    }

    /// The disk images as they stand, by unit, each naming the snapshot `kept` says its image
    /// keeps ([`keep_disks`]).
    pub(crate) fn kept_refs(&self, kept: &[(PathBuf, String)]) -> Result<Vec<DiskRef>, String> {
        refs_kept(self.bus.disk_images.units.iter().map(|d| (d.unit.as_str(), d.image.as_str())), kept)
    }

    /// The overlay chains the disks stand on now, for a package: under the debugger's overlays
    /// each one's writes so far frozen into a layer, and the chain kept past the run as long as
    /// the run's checkpoints are ([`crate::debug::families::checkpoint::Checkpoints::pin`]).
    /// None without overlays.
    pub(crate) fn package_chains(&mut self) -> Result<Vec<ChainRef>, String> {
        match self.chassis.debug.as_mut() {
            Some(d) if d.checkpoints.overlaid() => {
                let chains = d.checkpoints.freeze_all()?;
                d.checkpoints.pin(&chains);
                Ok(d.checkpoints.chain_refs(&chains))
            }
            _ => Ok(Vec::new()),
        }
    }
}

impl Ipl<'_> {
    /// The manifest of a package taken now.
    fn manifest(&self, req: &Request, step: Step, file: &state::File, disks: &[DiskRef], chains: &[ChainRef]) -> Object {
        package_manifest(&self.system, &self.machine, req.kind.name(), &req.reason, step, file, disks, chains, None)
    }

    /// The disk images as they stand, by unit.
    fn disk_refs(&self) -> Result<Vec<DiskRef>, String> {
        self.system.disk_refs()
    }

    /// The machine's configuration files and the session's, as package members under `config/`.
    fn config_members(&self, redact: bool) -> Vec<(String, Member<'static>)> {
        let session = &self.system.chassis.session;
        config_members(&session.machine, Some(&session.dir), redact)
    }

    /// Take the state the request asks for, at this crossing between laps.  A snapshot is
    /// written now; a problem package waits for the stop (its logs end with it).
    pub fn take(&mut self, req: Request) {
        let began = sys::now();
        self.take_state(req);
        // the save's pause is not the machine's run time: the narration's clock skips it (under
        // the host clock the guest's time base sees it, as it sees any pause of the host)
        let pause = sys::now() - began;
        self.system.wall_carry -= pause;
        for p in std::iter::once(&mut self.system.panels).chain(self.system.chassis.consoles.values_mut().filter_map(|c| c.panels.as_mut())) {
            p.t0 += pause;
            if let Some(t) = p.first_panel_t.as_mut() {
                *t += pause;
            }
        }
    }

    fn take_state(&mut self, req: Request) {
        let step = self.system.steps();
        let file = match self.saved_state_file() {
            Ok(f) => f,
            Err(e) => return self.not_saved(&req, &e),
        };
        // under the debugger's overlays: the chains the disks stand on, frozen and kept
        let chains = match self.system.package_chains() {
            Ok(c) => c,
            Err(e) => return self.not_saved(&req, &StateError::new(e)),
        };
        // a snapshot's disks kept in their qcow2 images' snapshot tables, under the package's name
        let base = package_base(&crate::assets::storage(&self.system.chassis.session.machine).join(SNAPSHOTS), req.kind, step);
        let kept = match req.kind {
            Kind::Snapshot => match keep_disks(&mut |f| self.machine.for_each_disk(f), &base) {
                Ok(k) => k,
                Err(e) => return self.not_saved(&req, &StateError::new(e)),
            },
            Kind::Panic => Vec::new(),
        };
        let mut disks = self.system.kept_refs(&kept).unwrap_or_else(|e| {
            self.system.say(&format!("-- {}: {e}", req.kind.name().to_uppercase()));
            Vec::new()
        });
        let images: Vec<String> = self.system.bus.disk_images.units.iter().map(|d| d.image.clone()).collect();
        name_states(&mut |f| self.machine.for_each_disk(f), &images, &mut disks);
        // the next write to any image starts a new generation: this state names the current one
        self.machine.disk_snapshot_epoch();
        let manifest = self.manifest(&req, step, &file, &disks, &chains);
        match req.kind {
            Kind::Snapshot => self.write_snapshot(req, step, &file, manifest, base, &kept),
            Kind::Panic => {
                let report = report_text(&self.system, &mut self.machine, &file, &req);
                let screens = screens_text(&self.system, &self.machine);
                let text = format!("PANIC requested at step {step}{}: the machine stops and writes its problem package", req.dashed());
                self.system.event("OPERATOR", &text);
                let stop = format!("OPERATOR: panic{} -- stopped cleanly", req.parenthesised());
                self.system.request_stop(&mut self.machine, Some(Class::Operator), &stop, false);
                self.system.chassis.captured = Some(Captured { request: req, step, file, manifest, report, screens });
            }
        }
    }

    /// A state `req` asked for that could not be saved, `e`: said, answered, and the machine
    /// stopped when the request stops it.
    fn not_saved(&mut self, req: &Request, e: &StateError) {
        let text = format!("-- {}: the state cannot be saved: {e}", req.kind.name().to_uppercase());
        self.system.say(&text);
        self.system.event("RUN", &text[3..]);
        told(req, None, Some(&e.0));
        if req.stop {
            self.system.request_stop(&mut self.machine, Some(Class::Operator), &format!("OPERATOR: {} requested; {e}", req.kind.name()), false);
        }
    }

    /// A snapshot package written now -- the manifest, the state `file` taken at `step`, the
    /// configuration -- and the request answered; the machine stops when the request stops it.
    fn write_snapshot(&mut self, req: Request, step: Step, file: &state::File, manifest: Object, base: PathBuf, kept: &[(PathBuf, String)]) {
        let mut members: Vec<(String, Member)> = Vec::new();
        members.push(("manifest.json".to_string(), Member::Bytes(Value::from(manifest).dump_pretty(1).into_bytes())));
        members.push(("machine.state".to_string(), Member::State(file)));
        members.extend(self.config_members(false));
        let names: Vec<String> = members.iter().map(|(n, _)| n.clone()).collect();
        members.insert(0, ("README.txt".to_string(), Member::Bytes(readme(req.kind, &req.reason, Some(step), &names).into_bytes())));
        let raw: u64 = members.iter().map(|(_, m)| m.size()).sum();
        match write_package(&base, &members, false) {
            Ok((path, size)) => {
                let folder = base.parent().map(Path::to_path_buf).unwrap_or_default();
                let tidied = tidy_snapshots(&mut |f| self.machine.for_each_disk(f), &folder, self.system.chassis.config.snapshots.keep, &path);
                let pins = pinned_words(pinned(&mut |f| self.machine.for_each_disk(f)));
                let (names, bytes) = unpackaged(&mut |f| self.machine.for_each_disk(f), &folder);
                let warn = unpackaged_words(&self.system.chassis.session.machine, names.len(), bytes);
                let stops = if req.stop { "; the machine stops" } else { "" };
                let text = format!("SNAPSHOT at step {step}: {} ({size} bytes; machine.state {} bytes, {raw} bytes of members){pins}{warn}{stops}", path.display(), file.len());
                self.system.event("RUN", &text);
                for line in tidied {
                    self.system.event("RUN", &format!("SNAPSHOT: {line}"));
                }
                told(&req, Some(&path), None);
            }
            Err(e) => {
                // all or none: the disks the images kept for it are dropped again
                let undone = drop_kept(&mut |f| self.machine.for_each_disk(f), kept);
                let undone = if undone.is_empty() { String::new() } else { format!("; undoing the disks kept for it: {}", undone.join("; ")) };
                let text = format!("SNAPSHOT at step {step} could not be written: {e}{undone}");
                self.system.event("RUN", &text);
                told(&req, None, Some(&text));
            }
        }
        if req.stop {
            let text = format!("OPERATOR: snapshot at step {step}{} -- stopped cleanly", req.parenthesised());
            self.system.request_stop(&mut self.machine, Some(Class::Operator), &text, false);
        }
    }

    /// `[log] keep_state_at_stop`: the machine's state at this stop, kept in the session as
    /// `stop.state` with its manifest `stop.json`, for a `panic` against the stopped machine.
    pub fn keep_stop_state(&mut self) {
        let dir = self.system.chassis.session.dir.clone();
        let text = self.system.stopped_by().unwrap_or("").to_string();
        let req = Request { kind: Kind::Panic, reason: format!("kept at the stop: {text}"), stop: true, answer: None };
        let step = self.system.steps();
        let outcome = self.saved_state_file().map_err(|e| e.0).and_then(|file| {
            let chains = self.system.package_chains()?;
            let disks = self.disk_refs().unwrap_or_default();
            let mut manifest = self.manifest(&req, step, &file, &disks, &chains);
            manifest.set("kind", "stop");
            let mut out = std::fs::File::create(dir.join(STOP_STATE)).map_err(|e| e.to_string())?;
            file.write_to(&mut out).map_err(|e| e.to_string())?;
            std::fs::write(dir.join(STOP_MANIFEST), Value::from(manifest).dump_pretty(1)).map_err(|e| e.to_string())?;
            Ok(file.len())
        });
        match outcome {
            Ok(n) => self.system.say(&format!("-- STOP STATE: the machine's state at step {step} kept in {} ({n} bytes)", dir.join(STOP_STATE).display())),
            Err(e) => self.system.say(&format!("-- STOP STATE: not kept: {e}")),
        }
    }
}

impl crate::vm::Chassis {
    /// After the stop: the problem package the run's panic took, with the run's logs whole, in
    /// the session.  Prints the warning, then where it is.  Returns the package's path.
    pub fn write_captured(&mut self) -> Option<PathBuf> {
        let cap = self.captured.take()?;
        let dir = self.session.dir.clone();
        let stopdump = stop_dump_text(&dir);
        let mut members: Vec<(String, Member)> = Vec::new();
        members.push(("manifest.json".to_string(), Member::Bytes(redact_home(&Value::from(cap.manifest).dump_pretty(1)).into_bytes())));
        members.push(("report/state.txt".to_string(), Member::Bytes(cap.report.into_bytes())));
        if let Some(d) = stopdump {
            members.push(("report/stopdump.txt".to_string(), Member::Bytes(redact_home(&d).into_bytes())));
        }
        members.push(("report/screens.txt".to_string(), Member::Bytes(cap.screens.into_bytes())));
        let audit = match (self.taint_line(), self.debug.as_ref()) {
            (Some(line), Some(d)) => Some(format!("{line}\n\n{}\n", d.audit.join("\n"))),
            (Some(line), None) => Some(format!("{line}\n")),
            _ => None,
        };
        if let Some(audit) = audit {
            members.push(("report/debug-audit.txt".to_string(), Member::Bytes(audit.into_bytes())));
        }
        members.extend(log_members(&dir));
        members.extend(config_members(&self.session.machine, Some(&dir), true));
        members.push(("machine.state".to_string(), Member::State(&cap.file)));
        Some(finish_package(&dir, &cap.request, Some(cap.step), members))
    }
}

/// The configuration files of the machine in `machine` and of its `session` as package members
/// under `config/`: as they are, or (a problem package) with the home directory and the user's
/// name replaced.
pub fn config_members(machine: &Path, session: Option<&Path>, redact: bool) -> Vec<(String, Member<'static>)> {
    let mut v = Vec::new();
    let storage = crate::assets::storage(machine);
    let machines = [(machine, crate::assets::CHASSIS_FILE), (storage.as_path(), crate::chassis::NV_FILE)];
    let sessions = session.map(|s| [crate::media::CURRENT, crate::session::CONFIG].map(|n| (s, n)));
    for (dir, name) in machines.into_iter().chain(sessions.into_iter().flatten()) {
        let p = dir.join(name);
        if !p.is_file() {
            continue;
        }
        let member = match (redact, std::fs::read(&p)) {
            (true, Ok(b)) => Member::Bytes(redact_home(&String::from_utf8_lossy(&b)).into_bytes()),
            _ => Member::File(p),
        };
        v.push((format!("config/{name}"), member));
    }
    // a 2617 on its own code: its ROM goes with a snapshot, so that the machine made from the
    // package has the card the state was taken on (a problem package leaves it out: the card's
    // code is not the reader's to have)
    let rom = crate::assets::lan_rom(machine);
    if !redact && rom.is_file() {
        v.push((format!("config/{}", crate::assets::LAN_ROM_FILE), Member::File(rom)));
    }
    v
}

/// A path a problem package wrote with the home directory as `~` and the user as `<user>`,
/// back as this host spells it.
pub fn unredact(path: &str) -> String {
    let mut p = path.to_string();
    if let Some(user) = solstice_host::user::login() {
        p = p.replace("<user>", &user);
    }
    match (p.strip_prefix("~/"), solstice_host::user::home()) {
        (Some(rest), Some(home)) => format!("{}/{rest}", home.display()),
        _ => p,
    }
}

/// The stop dump the trace of the session in `dir` holds: from the line its STOP block names to
/// the block.
pub fn stop_dump_text(dir: &Path) -> Option<String> {
    let trace = std::fs::read_to_string(dir.join("trace.log")).ok()?;
    let events = std::fs::read_to_string(dir.join("events.jsonl")).ok()?;
    let stop = events.lines().rev().filter_map(|l| json::parse(l).ok()).find(|e| e.get("kind").and_then(Value::as_str) == Some("STOP"))?;
    let line = stop.get("dump_line").and_then(Value::as_i64)? as usize;
    let lines: Vec<&str> = trace.lines().collect();
    let from = line.saturating_sub(1).min(lines.len());
    let end = lines[from..].iter().position(|l| l.starts_with("== STOP")).map_or(lines.len(), |i| from + i);
    Some(lines[from..end].join("\n") + "\n")
}

/// The logs of the session in `dir` as package members: whole under 8 MB, else the last 2 MB of
/// each.
pub fn log_members(dir: &Path) -> Vec<(String, Member<'static>)> {
    let mut v = Vec::new();
    for name in ["operator.log", "events.jsonl", "trace.log"] {
        let p = dir.join(name);
        let Ok(text) = std::fs::read(&p) else { continue };
        let keep = if text.len() > 8 << 20 { &text[text.len() - (2 << 20)..] } else { &text[..] };
        let text = redact_home(&String::from_utf8_lossy(keep));
        v.push((format!("logs/{name}"), Member::Bytes(text.into_bytes())));
    }
    v
}

/// Write a problem package into the session in `dir`: README.txt (the warning) first; print the
/// warning, then where the package is, its size and the reason; answer the request.
pub fn finish_package(dir: &Path, req: &Request, step: Option<Step>, mut members: Vec<(String, Member)>) -> PathBuf {
    let names: Vec<String> = members.iter().map(|(n, _)| n.clone()).collect();
    let warning = readme(req.kind, &req.reason, step, &names);
    members.insert(0, ("README.txt".to_string(), Member::Bytes(warning.clone().into_bytes())));
    let base = package_base(&dir.join(PANICS), req.kind, step.unwrap_or(Step(0)));
    match write_package(&base, &members, true) {
        Ok((path, size)) => {
            println!("{warning}");
            println!("{}: {} ({size} bytes)", req.kind.name(), path.display());
            told(req, Some(&path), None);
            path
        }
        Err(e) => {
            let text = format!("the package could not be written: {e}");
            eprintln!("{}: {text}", req.kind.name());
            told(req, None, Some(&text));
            base
        }
    }
}

/// The machine's answer to the client that asked for `req`: the package, or why there is none.
pub(crate) fn told(req: &Request, package: Option<&Path>, error: Option<&str>) {
    let Some(answer) = &req.answer else { return };
    match package {
        Some(p) => answer.done(&[format!("{}: {}", req.kind.name(), p.display())], Object::new().with("package", p.display().to_string())),
        None => answer.refused(error.unwrap_or("no package was written")),
    }
}

// -- the commands -------------------------------------------------------------------------------

/// The pid holding the lock of the machine in `dir`, when a machine runs there.
pub fn running_pid(dir: &Path) -> Option<String> {
    // this process's own run: its lock is not to be opened again (see `session::held_here`)
    if let Some(holder) = crate::session::held_here(dir) {
        return Some(holder);
    }
    let lock = std::fs::OpenOptions::new().read(true).append(true).open(dir.join(crate::session::LOCK)).ok()?;
    if sys::lock_exclusive(&lock) {
        sys::unlock(&lock);
        return None;
    }
    let who = std::fs::read_to_string(dir.join(crate::session::LOCK)).unwrap_or_default();
    Some(who.trim().to_string())
}

/// How long the command waits for the package once the machine has taken the request.
pub const PACKAGE_SECONDS: u64 = 600;

/// The package's first member, the warning, printed; then where it is.
fn show(kind: &str, path: &Path) {
    let warning = read_package(path, &|n| n == "README.txt")
        .ok()
        .and_then(|m| m.into_iter().find(|(n, _)| n == "README.txt").and_then(|(_, d)| d))
        .map(|d| String::from_utf8_lossy(&d).into_owned());
    if let Some(w) = warning {
        println!("{w}");
    }
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    println!("{kind}: {} ({size} bytes)", path.display());
}

/// `solstice panic DIR [reason...]`: the running machine stops and writes its problem
/// package into its session; a machine that does not answer, or none running, gets a package
/// of what its last session holds, there.
pub fn cmd_panic(machine: &str, reason: &str) -> i32 {
    use crate::control::{self, Ask, Unanswered};
    let dir = solstice_media::medium::absolute(machine);
    if !dir.join(crate::assets::CHASSIS_FILE).is_file() {
        eprintln!("panic: {}: no machine here", dir.display());
        return 2;
    }
    let req = Request { kind: Kind::Panic, reason: reason.to_string(), stop: true, answer: None };
    let asked = control::ask_once(&dir, &Ask::Panic { reason: reason.to_string() }, std::time::Duration::from_secs(PACKAGE_SECONDS));
    let how = match asked {
        Ok(r) => {
            if let Some(p) = r.body.get("package").and_then(Value::as_str) {
                show("panic", Path::new(p));
                return 0;
            }
            let why = r.error.unwrap_or_else(|| "no package".to_string());
            println!("panic: the machine answered without a package ({why}): packaging what its session holds");
            format!("the machine answered without a package: {why}")
        }
        Err(Unanswered::Unattached(why)) if why.none_running() => {
            println!("panic: no machine is running in {}: packaging what its last session holds", dir.display());
            "no machine was running".to_string()
        }
        Err(e) => {
            println!("panic: {e}: packaging what its session holds");
            e.to_string()
        }
    };
    let Some(session) = crate::session::current(&dir) else {
        eprintln!("panic: {} has no session yet: nothing to package", dir.display());
        return 2;
    };
    let path = cold_package(&dir, &session, &req, &how);
    show("panic", &path);
    0
}

/// A problem package of what the machine's last `session` holds: its logs, the declaration, the
/// last stop's state when `[log] keep_state_at_stop` kept one.
fn cold_package(machine: &Path, session: &Path, req: &Request, how: &str) -> PathBuf {
    let dir = session;
    let kept = dir.join(STOP_STATE);
    let stop = std::fs::read_to_string(dir.join(STOP_MANIFEST)).ok().and_then(|t| json::parse(&t).ok());
    // the kept state's format: 3 when it names overlay chains
    let format = stop.as_ref().and_then(|v| v.get("format")).and_then(Value::as_i64).unwrap_or(1);
    let mut o = Object::new()
        .with("format", format)
        .with("kind", "panic")
        .with("reason", req.reason.as_str())
        .with("answered", false)
        .with("why", how)
        .with("taken", sys::Civil::local(sys::now() as i64).iso())
        .with("machine_state", kept.is_file())
        .with("machine", redact_home(&machine.display().to_string()))
        .with("session", dir.file_name().map_or_else(String::new, |n| n.to_string_lossy().to_string()));
    engine_facts(&mut o);
    if let Some(v) = stop {
        o.set("stop_state", v);
    }
    o.set("host", host_facts());
    let mut report = format!("solstice panic, packaged from the machine's last session: {how}
reason: {}

", req.reason);
    if let Some(stop) = std::fs::read_to_string(dir.join("events.jsonl"))
        .ok()
        .and_then(|e| e.lines().rev().filter_map(|l| json::parse(l).ok()).find(|e| e.get("kind").and_then(Value::as_str) == Some("STOP")))
    {
        report.push_str("== the last run's STOP block
");
        for l in stop.get("block").and_then(Value::as_array).unwrap_or(&[]) {
            report.push_str(l.as_str().unwrap_or(""));
            report.push('\n');
        }
    } else {
        report.push_str("(the last run wrote no STOP block: it is still running, or it was killed)\n");
    }
    let mut members: Vec<(String, Member)> = Vec::new();
    members.push(("manifest.json".to_string(), Member::Bytes(redact_home(&Value::from(o).dump_pretty(1)).into_bytes())));
    members.push(("report/state.txt".to_string(), Member::Bytes(redact_home(&report).into_bytes())));
    if let Some(d) = stop_dump_text(dir) {
        members.push(("report/stopdump.txt".to_string(), Member::Bytes(redact_home(&d).into_bytes())));
    }
    members.extend(log_members(dir));
    members.extend(config_members(machine, Some(dir), true));
    if kept.is_file() {
        members.push(("machine.state".to_string(), Member::File(kept)));
    }
    finish_package_quiet(dir, req, members)
}

/// As [`finish_package`], printing nothing (the command shows it).
fn finish_package_quiet(dir: &Path, req: &Request, mut members: Vec<(String, Member)>) -> PathBuf {
    let names: Vec<String> = members.iter().map(|(n, _)| n.clone()).collect();
    members.insert(0, ("README.txt".to_string(), Member::Bytes(readme(req.kind, &req.reason, None, &names).into_bytes())));
    let base = package_base(&dir.join(PANICS), req.kind, Step(0));
    match write_package(&base, &members, true) {
        Ok((path, _)) => path,
        Err(e) => {
            eprintln!("panic: the package could not be written: {e}");
            base
        }
    }
}

/// `solstice snapshot DIR [--stop] [reason...]`: the running machine writes a
/// snapshot between two instructions and goes on (or, with `--stop`, stops).
pub fn cmd_snapshot(machine: &str, stop: bool, reason: &str) -> i32 {
    use crate::control::{self, Ask, Unanswered};
    let dir = solstice_media::medium::absolute(machine);
    match control::ask_once(&dir, &Ask::Snapshot { reason: reason.to_string(), stop }, std::time::Duration::from_secs(PACKAGE_SECONDS)) {
        Ok(r) => match r.body.get("package").and_then(Value::as_str) {
            Some(p) if r.ok => {
                show("snapshot", Path::new(p));
                0
            }
            _ => {
                eprintln!("snapshot: {}", r.error.as_deref().unwrap_or("no snapshot written"));
                1
            }
        },
        Err(Unanswered::Unattached(why)) if why.none_running() => {
            eprintln!("snapshot: no machine is running in {}", dir.display());
            2
        }
        Err(e) => {
            eprintln!("snapshot: {e}");
            1
        }
    }
}

/// `solstice snapshot DIR --delete NAME`, the machine stopped: what NAME names removed.  A NAME
/// with a `/` is a package's path: that snapshot package -- a file named `snapshot-*.tar` or
/// `snapshot-*.tar.gz` whose `manifest.json` is a snapshot's; any other file is refused -- with
/// the disks copied beside it when its manifest names them there, and the disks the machine's
/// DASD images' tables keep for it (unless a package of its name stays in
/// `storage/snapshots/`); a link given as the package is followed: the package it leads to is
/// removed so, then the link.  Any other NAME is a package's name or file name in
/// `storage/snapshots/` (removed so, with its disks; a file of the name whose manifest is not a
/// snapshot's refuses it), or else the name of entries the tables keep
/// with no package there (a `-before-resume` disk, a package's kept elsewhere): those dropped.  A
/// NAME that is none of these is refused.  Everything is checked before anything is removed:
/// a running machine, an image that cannot be opened (or is held), and a resume prepared in
/// `storage/` -- or in another machine the debugger's overlay notes name ([`resumes_noted`]) --
/// that stands on an image the deletion would change refuse it, and nothing is removed.  What was done, said.
pub fn delete_snapshot(machine: &Path, which: &str) -> Result<Vec<String>, String> {
    let folder = crate::assets::storage(machine).join(SNAPSHOTS);
    let packages = snapshot_packages(&folder);
    let strip = |file: &str| file.strip_suffix(".tar.gz").or_else(|| file.strip_suffix(".tar")).unwrap_or(file).to_string();
    // what NAME names: the package files to remove, and the name their disks are kept under
    // (by a path: whether the disks copied beside it are the package's own, its manifest naming them)
    let mut copies_named = true;
    // (a link given as the package: the package it leads to is the one removed, then the link)
    let mut link = None;
    let (files, name): (Vec<PathBuf>, String) = if which.contains('/') || which.contains(std::path::MAIN_SEPARATOR) {
        let given = solstice_media::medium::absolute(which);
        if !given.is_file() {
            return Err(format!("{}: no such snapshot package -- nothing removed", given.display()));
        }
        let path = std::fs::canonicalize(&given).map_err(|e| format!("{}: {e} -- nothing removed", given.display()))?;
        if std::fs::symlink_metadata(&given).is_ok_and(|m| m.file_type().is_symlink()) {
            link = Some(given);
        }
        let file = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let Some(base) = package_name(&file) else {
            return Err(format!("{}: not a snapshot package (named snapshot-*.tar or snapshot-*.tar.gz) -- nothing removed", path.display()));
        };
        let manifest = snapshot_manifest(&path).map_err(|why| format!("{}: not a snapshot package: {why} -- nothing removed", path.display()))?;
        let copies = path.with_file_name(format!("{base}.dasd"));
        copies_named = carries_into(&manifest, &copies);
        (vec![path], base.to_string())
    } else {
        let name = strip(which);
        let files: Vec<PathBuf> = packages.iter().filter(|(b, _)| *b == name).map(|(_, p)| p.clone()).collect();
        // each file of the name a snapshot package, by its manifest
        for f in &files {
            snapshot_manifest(f).map_err(|why| format!("{}: not a snapshot package: {why} -- nothing removed", f.display()))?;
        }
        (files, name)
    };
    // a package of the name staying in the folder keeps its disks
    let stays = packages.iter().any(|(b, p)| *b == name && !files.iter().any(|f| same_path(f, p)));
    if let Some(pid) = running_pid(machine) {
        return Err(if files.is_empty() {
            format!("{}: no snapshot package {which}, and the machine runs (pid {pid}): its images' snapshot tables cannot be read -- stop it first; nothing removed", folder.display())
        } else {
            format!("the machine runs (pid {pid}) and its DASD images keep the package's disks: stop it, then delete {which}; nothing removed")
        });
    }
    // every image opened first, to read only: one that cannot be (or is held) refuses the deletion
    let c = crate::assets::load_chassis(&machine.display().to_string()).map_err(|e| e.0)?;
    let mut units = Vec::new();
    for d in crate::assets::dasd_image_paths(&c, machine).units {
        let image = Path::new(&d.image);
        if !image.is_file() {
            continue;
        }
        let fail = |e: std::io::Error| format!("{} -- nothing removed", image_error(image, &e));
        let size = solstice_devices::dasd::Store::open_read_only(image).and_then(|s| s.size()).map_err(fail)?;
        use solstice_devices::dasd::{HEADER_BYTES, SECTOR_SIZE};
        let g = solstice_devices::DiskGeometry { sectors: size / SECTOR_SIZE as u64, sector_size: SECTOR_SIZE, header_bytes: HEADER_BYTES };
        let unit = solstice_devices::DasdUnit::on_image(d.unit.as_str(), solstice_devices::DasdImage::open_read_only(image, g).map_err(fail)?);
        units.push((d.unit, g, unit));
    }
    use solstice_devices::DiskUnit;
    // the entries to drop, by image
    let mut drops: Vec<(usize, Vec<String>)> = Vec::new();
    if !stays {
        for (i, (_, _, u)) in units.iter_mut().enumerate() {
            let entries: Vec<String> = u.snapshot_names().into_iter().filter(|e| of_package(e, &name)).collect();
            if !entries.is_empty() {
                drops.push((i, entries));
            }
        }
    }
    if files.is_empty() && drops.is_empty() {
        return Err(format!("{}: no snapshot package or snapshot-table entry named {which} -- nothing removed", folder.display()));
    }
    // a resume prepared here, or in another machine on these images (one made from a package
    // of this machine's taken under the debugger's overlays), stands on them as they are now
    let own = std::fs::read_to_string(crate::assets::storage(machine).join(RESUME_MANIFEST)).ok().and_then(|t| Manifest::parse(&t).ok()).filter(standing);
    for (owner, m) in own.map(|m| (machine.to_path_buf(), m)).into_iter().chain(resumes_noted(machine)) {
        let names = |p: &Path| m.disks.iter().map(|r| PathBuf::from(&r.image)).chain(m.chains.iter().map(|c| c.image.clone())).any(|i| same_path(&i, p));
        if let Some((i, _)) = drops.iter().find(|(i, _)| units[*i].2.image_path().is_some_and(|p| names(&p))) {
            return Err(format!(
                "{} prepares a resume that stands on {} as it is now, and dropping the disks kept for {name} changes that image (the resume would be refused): {}; nothing removed",
                crate::assets::storage(&owner).join(RESUME_MANIFEST).display(),
                units[*i].2.image_path().unwrap_or_default().display(),
                resume_release(&owner)
            ));
        }
    }
    // only the images whose tables change opened to write, every one before the first drop: one
    // left mid-update refuses the deletion, and refuses none that does not change it
    for (i, _) in &drops {
        let (model, g, u) = &mut units[*i];
        let image = u.image_path().unwrap_or_default();
        // the read-only open let go first: the writable one takes the image's lock again
        *u = solstice_devices::DasdUnit::in_memory();
        let img = solstice_devices::DasdImage::open(&image, *g, false).map_err(|e| format!("{} -- nothing removed", image_error(&image, &e)))?;
        *u = solstice_devices::DasdUnit::on_image(model.as_str(), img);
    }
    let mut said = Vec::new();
    for (i, entries) in &drops {
        let image = units[*i].2.image_path().unwrap_or_default();
        for e in entries {
            units[*i].2.snapshot_drop(e).map_err(|why| format!("{why} (done so far: {})", if said.is_empty() { "nothing".to_string() } else { said.join("; ") }))?;
            said.push(format!("dropped the snapshot {e} from {}", image.display()));
        }
    }
    for f in &files {
        match f.parent() {
            Some(dir) if !stays || !same_path(dir, &folder) => said.extend(remove_package(dir, &name, f, copies_named || same_path(dir, &folder))),
            // the disks copied beside the package that stays are its own
            _ => said.push(match std::fs::remove_file(f) {
                Ok(()) => format!("removed the package {}", f.display()),
                Err(e) => format!("{}: not removed: {e}", f.display()),
            }),
        }
    }
    if let Some(l) = link {
        said.push(match std::fs::remove_file(&l) {
            Ok(()) => format!("removed the link {} to it", l.display()),
            Err(e) => format!("the link {}: not removed: {e}", l.display()),
        });
    }
    if stays {
        said.push(format!("the disks kept for {name} stay: a package of that name stays in {}", folder.display()));
    }
    Ok(said)
}

/// What releases the resume prepared in `owner`, which stands on an image as it is: removing
/// its files; or the machine's resume run, which releases it by writing the image -- not when
/// the run's disk writes go to the debugger's checkpoint overlays and `disk_writes` is
/// `discard` or `new`, which leave the image as it was (`keep` folds them into it), nor when
/// the machine's declaration cannot be booted.
fn resume_release(owner: &Path) -> String {
    let remove = format!("remove {RESUME_MANIFEST} and {RESUME_STATE} from {}", crate::assets::storage(owner).display());
    let boot = format!("`{} boot {} --resume`", crate::config::PROGRAM, owner.display());
    let debug = crate::assets::load_chassis(&owner.display().to_string()).map_err(|e| e.0).and_then(|c| crate::debug::options::options(&c.debug, &c.base(owner)));
    match debug {
        Err(why) => format!("{remove} (the machine cannot be booted: {why})"),
        Ok(Some(o)) if o.checkpoint_dir.is_some() && o.disk_writes != crate::debug::options::DiskWrites::Keep => format!(
            "{remove} -- {boot} need not release it: from its first checkpoint save the run's disk writes go to the debugger's overlays, \
             and disk_writes = \"{}\" leaves the image as it was (a run under disk_writes = \"keep\" folds them into it)",
            o.disk_writes.name()
        ),
        Ok(_) => format!("{boot} first (its run writes the image), or {remove}"),
    }
}

/// Whether the resume `m` prepares still stands on its images: none changed, no chain refused.
fn standing(m: &Manifest) -> bool {
    m.disks.iter().all(|r| r.changed().is_none()) && m.chains.iter().all(|c| c.refusal().is_none())
}

/// The resumes prepared in other machines than `machine` that still stand on their images,
/// each with its manifest: the machines the notes beside the overlays in `machine`'s checkpoint
/// directory name (`<overlay>.machines`, which a machine made from a package naming those
/// overlays is noted in).  A machine no note names -- one made from a package whose chains have
/// no layer yet, or whose overlays lie in another directory -- is not found.
fn resumes_noted(machine: &Path) -> Vec<(PathBuf, Manifest)> {
    let Ok(dir) = crate::debug::families::unnamed::checkpoint_dir(machine) else { return Vec::new() };
    let mut notes = Vec::new();
    let mut pending = vec![dir];
    while let Some(d) = pending.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                pending.push(e.path());
            } else if t.is_file() && e.file_name().to_string_lossy().ends_with(".machines") {
                notes.push(e.path());
            }
        }
    }
    let mut out: Vec<(PathBuf, Manifest)> = Vec::new();
    for note in notes {
        let overlay = PathBuf::from(note.to_string_lossy().trim_end_matches(".machines"));
        for other in solstice_devices::cow::noted_machines(&overlay) {
            if same_path(&other, machine) || out.iter().any(|(o, _)| same_path(o, &other)) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(crate::assets::storage(&other).join(RESUME_MANIFEST)) else { continue };
            if let Some(m) = Manifest::parse(&text).ok().filter(standing) {
                out.push((other, m));
            }
        }
    }
    out
}

/// `solstice snapshot DIR --delete NAME` ([`delete_snapshot`]).
pub fn cmd_snapshot_delete(machine: &str, which: &str) -> i32 {
    match delete_snapshot(&solstice_media::medium::absolute(machine), which) {
        Ok(lines) => {
            for l in lines {
                println!("snapshot: {l}");
            }
            0
        }
        Err(e) => {
            eprintln!("snapshot: {e}");
            1
        }
    }
}

/// Runs its argument on each of the machine's disk units.
pub(crate) type EachDisk<'a> = dyn FnMut(&mut dyn FnMut(&mut dyn solstice_devices::DiskUnit)) + 'a;

/// Each disk unit over a qcow2 image it writes keeps the disk as it stands in the image's
/// snapshot table, named after the package `base` will be: the image of each unit that kept one,
/// and the name it took.  `for_each` runs its argument on each of the machine's disk units.
pub(crate) fn keep_disks(for_each: &mut EachDisk, base: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    let name = base.file_name().map_or_else(|| "snapshot".to_string(), |n| n.to_string_lossy().into_owned());
    let (mut kept, mut failed) = (Vec::new(), None);
    for_each(&mut |u| {
        if failed.is_some() {
            return;
        }
        match u.snapshot_image(&name) {
            Ok(Some(taken)) => kept.extend(u.image_path().map(|p| (p, taken))),
            Ok(None) => {}
            Err(e) => failed = Some(e),
        }
    });
    let Some(e) = failed else { return Ok(kept) };
    // all or none: the disks kept before the one that failed are dropped again
    let undone = drop_kept(for_each, &kept);
    Err(if undone.is_empty() { e } else { format!("{e}; undoing the disks kept before it: {}", undone.join("; ")) })
}

/// Whether `a` and `b` name one file (by path, or as their canonical paths).
fn same_path(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).ok().is_some_and(|a| std::fs::canonicalize(b).is_ok_and(|b| a == b))
}

/// Each snapshot `kept` names dropped from its image's table again (a snapshot that could not
/// be finished): what could not be dropped, said.
pub(crate) fn drop_kept(for_each: &mut EachDisk, kept: &[(PathBuf, String)]) -> Vec<String> {
    let mut failed = Vec::new();
    for_each(&mut |u| {
        let Some(image) = u.image_path() else { return };
        for (_, name) in kept.iter().filter(|(p, _)| same_path(p, &image)) {
            if let Err(e) = u.snapshot_drop(name) {
                failed.push(e);
            }
        }
    });
    failed
}

/// The snapshot packages in `folder`, oldest first by the time and step their names carry
/// ([`taken_at`]; the files' times are not read), one name's files by their file names, and a
/// name that carries neither before every one that does: each one's name (what its disks'
/// snapshots are named after) and its file.
pub fn snapshot_packages(folder: &Path) -> Vec<(String, PathBuf)> {
    let prefix = format!("{}-", Kind::Snapshot.name());
    // (when its name says it was taken, its file name, its path)
    type Found = (Option<(String, u64)>, String, PathBuf);
    let mut out: Vec<Found> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().into_owned();
            let base = file.strip_suffix(".tar.gz").or_else(|| file.strip_suffix(".tar"))?.to_string();
            base.starts_with(&prefix).then(|| (taken_at(&base), file, e.path()))
        })
        .collect();
    out.sort();
    out.into_iter()
        .map(|(_, file, p)| (file.strip_suffix(".tar.gz").or_else(|| file.strip_suffix(".tar")).unwrap_or(&file).to_string(), p))
        .collect()
}

/// When the snapshot package named `base` was taken, as its name says (`snapshot-<local
/// time>-<step>`, [`package_base`]): the time's stamp and the step, which order as the
/// packages were taken; `None` for a name of another shape.
pub fn taken_at(base: &str) -> Option<(String, u64)> {
    let rest = base.strip_prefix(&format!("{}-", Kind::Snapshot.name()))?;
    let (stamp, step) = rest.rsplit_once('-')?;
    let b = stamp.as_bytes();
    let shape = b.len() == 19 && b.iter().enumerate().all(|(i, c)| match i {
        4 | 7 | 13 | 16 => *c == b'-',
        10 => *c == b'T',
        _ => c.is_ascii_digit(),
    });
    let step = step.parse::<u64>().ok().filter(|_| step.bytes().all(|c| c.is_ascii_digit()))?;
    shape.then(|| (stamp.to_string(), step))
}

/// The instant, in seconds since the epoch, the snapshot package named `base` whose manifest is
/// `manifest` was taken: the manifest's local time `taken` less its `taken_offset`; for a
/// manifest that does not record the offset, the local time its name carries taken in the
/// host's zone (which cannot tell apart the hour a change of the clocks repeats).
fn taken_instant(manifest: &Value, base: &str) -> Option<i64> {
    let recorded = (|| {
        let offset = manifest.get("taken_offset")?.as_i64()?;
        Some(civil_of(manifest.get("taken")?.as_str()?)?.secs() - offset)
    })();
    recorded.or_else(|| {
        let local = civil_of(&taken_at(base)?.0)?.secs();
        Some(local - sys::local_offset(local - sys::local_offset(local)))
    })
}

/// The date and time `2026-10-25T02:40:00` (or a stamp, `2026-10-25T02-40-00`) says.
fn civil_of(text: &str) -> Option<sys::Civil> {
    let b = text.as_bytes();
    let shape = b.len() == 19
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':' || *c == b'-',
            _ => c.is_ascii_digit(),
        });
    if !shape {
        return None;
    }
    let n = |r: std::ops::Range<usize>| text[r].parse::<u32>().ok();
    let c = sys::Civil { year: i64::from(n(0..4)?), month: n(5..7)?, day: n(8..10)?, hour: n(11..13)?, minute: n(14..16)?, second: n(17..19)? };
    c.valid().then_some(c)
}

/// Whether the snapshot-table entry `entry` keeps a disk of the package named `base`: its name,
/// or its name with a number (`-2`) the table gave it.
fn of_package(entry: &str, base: &str) -> bool {
    entry == base || entry.strip_prefix(base).and_then(|r| r.strip_prefix('-')).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The snapshots after the one whose package is `written`: the oldest packages in `folder`
/// beyond `keep` (0: every one is kept) removed with the disks copied beside them and the disks
/// the images' tables keep for them.  The packages are ordered by the instant each was taken
/// ([`taken_instant`]), then the step and file name; only those named `snapshot-<time>-<step>`
/// whose manifest is a snapshot's count (a file of the name that is no snapshot package, a
/// problem package or a checkpoint, is never removed, and said), and `written` -- with any
/// other file of its name -- is never removed, wherever it orders.  What was removed, said.
pub(crate) fn tidy_snapshots(for_each: &mut EachDisk, folder: &Path, keep: u32, written: &Path) -> Vec<String> {
    let mut said = Vec::new();
    if keep == 0 {
        return said;
    }
    let found = snapshot_packages(folder);
    let mine = found.iter().find(|(_, p)| same_path(p, written)).map(|(b, _)| b.clone());
    // oldest first by the instant each was taken, which a change of the clocks does not move
    let mut keyed: Vec<(Option<i64>, u64, PathBuf, String)> = Vec::new();
    for (b, p) in found {
        let Some((_, step)) = taken_at(&b) else { continue };
        match snapshot_manifest(&p) {
            Ok(v) => keyed.push((taken_instant(&v, &b), step, p, b)),
            // the written package's name is never removed: its other files count as they are
            Err(_) if mine.as_ref() == Some(&b) => keyed.push((taken_instant(&Value::Null, &b), step, p, b)),
            Err(why) => said.push(format!("keep = {keep}: {} is neither counted nor removed: not a snapshot package: {why}", p.display())),
        }
    }
    keyed.sort();
    let packages: Vec<(String, PathBuf)> = keyed.into_iter().map(|(_, _, p, b)| (b, p)).collect();
    let mut beyond = packages.len().saturating_sub(keep as usize);
    // a table that cannot drop a package's disks keeps the package: none is removed
    let mut fixed = None;
    for_each(&mut |u| {
        if fixed.is_none() {
            fixed = u.snapshot_table_fixed();
        }
    });
    if let (Some(why), true) = (fixed, beyond > 0) {
        said.push(format!("keep = {keep}: no package removed -- {why}, and its snapshot table cannot drop their disks"));
        return said;
    }
    for (base, file) in packages.iter().filter(|(b, _)| Some(b) != mine.as_ref()) {
        if beyond == 0 {
            break;
        }
        said.extend(remove_package(folder, base, file, true));
        said.extend(drop_entries(for_each, base));
        beyond -= 1;
    }
    said
}

/// Every disk an image's snapshot table keeps for the package named `base` dropped.
fn drop_entries(for_each: &mut EachDisk, base: &str) -> Vec<String> {
    let mut said = Vec::new();
    for_each(&mut |u| {
        let image = u.image_path().map_or_else(|| "the unit".to_string(), |p| p.display().to_string());
        for entry in u.snapshot_names().into_iter().filter(|e| of_package(e, base)) {
            match u.snapshot_drop(&entry) {
                Ok(()) => said.push(format!("dropped the snapshot {entry} from {image}")),
                Err(e) => said.push(e),
            }
        }
    });
    said
}

/// The package `file` (named `base`) removed from `folder`, and the disks copied beside it when
/// they are `its` (else left, said).
fn remove_package(folder: &Path, base: &str, file: &Path, its: bool) -> Vec<String> {
    let mut said = Vec::new();
    match std::fs::remove_file(file) {
        Ok(()) => said.push(format!("removed the package {}", file.display())),
        Err(e) => said.push(format!("{}: not removed: {e}", file.display())),
    }
    let copies = folder.join(format!("{base}.dasd"));
    if copies.is_dir() && !its {
        said.push(format!("{} left: the package's manifest names no disk copied there", copies.display()));
    } else if copies.is_dir() {
        match solstice_host::fs::remove_tree(&copies) {
            Ok(()) => said.push(format!("removed the disks copied beside it, {}", copies.display())),
            Err(e) => said.push(format!("{}: not removed: {e}", copies.display())),
        }
    }
    said
}

/// The name of the snapshot package whose file is named `file` (`snapshot-*.tar` or
/// `snapshot-*.tar.gz`), or `None` for a file of another name.
fn package_name(file: &str) -> Option<&str> {
    let base = file.strip_suffix(".tar.gz").or_else(|| file.strip_suffix(".tar"))?;
    base.strip_prefix(&format!("{}-", Kind::Snapshot.name())).filter(|rest| !rest.is_empty()).map(|_| base)
}

/// The manifest of the snapshot package at `path`, or why it is none: it holds no readable
/// `manifest.json`, or the manifest is another kind of package's.
fn snapshot_manifest(path: &Path) -> Result<Value, String> {
    let bytes = read_manifest(path).map_err(|e| e.to_string())?.ok_or_else(|| "it holds no manifest.json".to_string())?;
    let v = json::parse(&String::from_utf8_lossy(&bytes)).map_err(|e| format!("manifest.json: {e}"))?;
    match v.get("kind").and_then(Value::as_str) {
        Some(k) if k == Kind::Snapshot.name() => Ok(v),
        Some(k) => Err(format!("its manifest.json is a {k} package's")),
        None => Err("its manifest.json names no kind".to_string()),
    }
}

/// Whether the snapshot package's `manifest` names disks it carries in the directory `copies`.
fn carries_into(manifest: &Value, copies: &Path) -> bool {
    let carried = manifest.get("disks_carried").and_then(Value::as_bool) == Some(true);
    let disks = manifest.get("disks").and_then(Value::as_array).map_or(&[][..], |d| d);
    carried
        && disks.iter().filter_map(|d| d.get("image").and_then(Value::as_str)).any(|i| Path::new(&unredact(i)).parent().is_some_and(|p| same_path(p, copies)))
}

/// The entries of a snapshot table `entries` that no package named in `packages` keeps.
fn without_package(entries: Vec<String>, packages: &[String]) -> Vec<String> {
    entries.into_iter().filter(|e| !packages.iter().any(|b| of_package(e, b))).collect()
}

/// What the machine's images' snapshot tables keep with no package in `folder` (a package
/// kept elsewhere, a `-before-resume` disk, an entry made with another tool): the entries'
/// names, each once, and the bytes only they pin, summed over the units.
pub(crate) fn unpackaged(for_each: &mut EachDisk, folder: &Path) -> (Vec<String>, u64) {
    let live: Vec<String> = snapshot_packages(folder).into_iter().map(|(b, _)| b).collect();
    let (mut names, mut bytes) = (Vec::new(), 0);
    for_each(&mut |u| {
        let mine = without_package(u.snapshot_names(), &live);
        if mine.is_empty() {
            return;
        }
        bytes += u.snapshot_pinned_by(&mine).unwrap_or(0);
        for n in mine {
            if !names.contains(&n) {
                names.push(n);
            }
        }
    });
    (names, bytes)
}

/// What the snapshot table of the qcow2 image at `image` keeps with no package in `folder`:
/// the entries' names and the bytes only they pin (`None`: not a qcow2 image, or unreadable).
pub fn unpackaged_on(image: &Path, folder: &Path) -> Option<(Vec<String>, u64)> {
    let mut q = solstice_devices::qcow2::Qcow2::open(image, false).ok()?;
    let live: Vec<String> = snapshot_packages(folder).into_iter().map(|(b, _)| b).collect();
    let names = without_package(q.snapshots().into_iter().map(|s| s.name).collect(), &live);
    let bytes = if names.is_empty() { 0 } else { q.pinned_by(&names).ok()? };
    Some((names, bytes))
}

/// A MiB count of `bytes`, rounded up: what holds any byte is never 0 MiB.
pub fn mib_up(bytes: u64) -> u64 {
    (bytes + (1 << 20) - 1) >> 20
}

/// The warning a snapshot's event and `info` give for snapshot-table entries with no package in
/// the machine `machine`'s `storage/snapshots/` -- `keep` says whose and how many -- pinning
/// `bytes`: nothing removes them but the user.
pub fn unpackaged_warning(machine: &Path, keep: &str, bytes: u64) -> String {
    format!(
        "{keep} with no package in storage/snapshots/, pinning {} MiB only they hold; if no package kept elsewhere needs one, \
         `{} snapshot {} --delete NAME` drops it",
        mib_up(bytes),
        crate::config::PROGRAM,
        machine.display()
    )
}

/// [`unpackaged_warning`] as a snapshot's event adds it for `count` entries: "; WARNING: ...",
/// or nothing.
pub(crate) fn unpackaged_words(machine: &Path, count: usize, bytes: u64) -> String {
    if count == 0 {
        return String::new();
    }
    let keep = format!("the DASD images' snapshot tables keep {count} snapshot(s) (`{} info {}` names them)", crate::config::PROGRAM, machine.display());
    format!("; WARNING: {}", unpackaged_warning(machine, &keep, bytes))
}

/// The bytes the images' snapshot tables pin beyond the disks as they stand, summed over the
/// units that keep snapshots (`None`: none does).
pub(crate) fn pinned(for_each: &mut EachDisk) -> Option<u64> {
    let mut total = None;
    for_each(&mut |u| {
        if let Some(n) = u.snapshot_pinned() {
            *total.get_or_insert(0) += n;
        }
    });
    total
}

/// The words a snapshot's event adds for what its images' tables pin.
pub(crate) fn pinned_words(bytes: Option<u64>) -> String {
    match bytes {
        Some(n) => format!("; the snapshot tables pin {} MiB the disks as they stand no longer hold", mib_up(n)),
        None => String::new(),
    }
}

/// Each of `disks` -- the references of the declared images `images`, in their order -- told
/// the path the state names its image by, when that is not the image it names
/// ([`DiskRef::state_image`]): a copy carried beside the package, or a resumed unit's image
/// `init --from` wrote.
pub(crate) fn name_states(for_each: &mut EachDisk, images: &[String], disks: &mut [DiskRef]) {
    let mut named: Vec<(PathBuf, String)> = Vec::new();
    for_each(&mut |u| {
        if let (Some(p), Some(n)) = (u.image_path(), u.state_image()) {
            named.push((p, n));
        }
    });
    for (image, d) in images.iter().zip(disks.iter_mut()) {
        let n = named.iter().find(|(p, _)| same_path(p, Path::new(image))).map(|(_, n)| n.clone());
        d.state_image = n.filter(|n| *n != d.image);
    }
}

/// A reference to each (unit, image) as it stands, naming the snapshot `kept` says it keeps.
pub(crate) fn refs_kept<'a>(images: impl Iterator<Item = (&'a str, &'a str)>, kept: &[(PathBuf, String)]) -> Result<Vec<DiskRef>, String> {
    images
        .map(|(unit, image)| {
            let snapshot = kept.iter().find(|(p, _)| same_path(p, Path::new(image))).map(|(_, n)| n.clone());
            DiskRef::kept(unit, image, snapshot)
        })
        .collect()
}

/// `solstice init DIR --from PACKAGE`: a machine directory a resume boots -- the snapshot's
/// declaration with each DASD image named where the snapshot found it, and in its storage the
/// service processor's store, the state and the manifest (`boot DIR --resume`).
pub fn init_from(directory: &str, package: &str, force: bool) -> Result<Vec<String>, String> {
    let dir = solstice_media::medium::absolute(directory);
    if let Some(refused) = crate::assets::in_use(&dir) {
        return Err(refused.0);
    }
    if dir.is_dir() && std::fs::read_dir(&dir).ok().and_then(|mut rd| rd.next()).is_some() && !force {
        return Err(format!("{}: not empty -- refused; --force replaces it", dir.display()));
    }
    let members = read_package(Path::new(package), &|n| {
        matches!(n, "manifest.json" | "machine.state") || n.starts_with("config/")
    })
    .map_err(|e| format!("{package}: {e}"))?;
    let get = |name: &str| members.iter().find(|(n, _)| n == name).and_then(|(_, d)| d.clone());
    let manifest_bytes = get("manifest.json").ok_or_else(|| format!("{package}: no manifest.json -- not a solstice package"))?;
    let value = json::parse(&String::from_utf8_lossy(&manifest_bytes)).map_err(|e| format!("manifest.json: {e}"))?;
    let manifest = Manifest::of(&value)?;
    let state = get("machine.state").ok_or_else(|| format!("{package}: no machine.state -- this package cannot be resumed"))?;
    Parsed::parse(&state).map_err(|e| format!("{package}: machine.state: {e}"))?;
    let chassis = get(&format!("config/{}", crate::assets::CHASSIS_FILE)).ok_or_else(|| format!("{package}: no config/chassis.toml"))?;
    // a System/38's drives are its storage's files, not declared disk units
    if manifest.machine_kind == MachineKind::S38 {
        return crate::s38::init_from(&dir, package, value, manifest, &state, &chassis);
    }
    // nothing is written until every unit's disk is known to be there to make
    let chassis_path = dir.join(crate::assets::CHASSIS_FILE);
    // each disk unit's image is the one the snapshot names, where it is
    let mut c = crate::config::load_bytes(&chassis, &chassis_path.display().to_string()).map_err(|e| e.0)?;
    let mut made = Vec::new();
    // a package that carries its disks (the CISC machine's, `<package>.dasd/`): each copied
    // again into the new machine's storage, so the snapshot resumes as often as it is made one
    let carried = manifest.disks_carried;
    let mut disks = manifest.disks.clone();
    let units = crate::assets::dasd_image_paths(&c, &dir).units;
    let storage = crate::assets::storage(&dir);
    // where each unit's disk goes: a disk kept in its image's table into the image itself when
    // this is its machine (the snapshot applied in place), else into the unit's own new image
    // (`storage/dasd<N-1>.qcow2`); a carried one copied to the unit's own name; else the image
    // the snapshot found, as it is
    let (mut plan, mut places): (Vec<Option<PathBuf>>, Vec<bool>) = (Vec::new(), Vec::new());
    // each unit as the messages name it: its number and its type
    let named: Vec<String> = units.iter().map(|d| format!("{} ({})", c.disk_units[d.index].number, d.unit)).collect();
    for (i, d) in units.iter().enumerate() {
        let Some(r) = disks.get(i).filter(|r| r.unit == d.unit) else {
            return Err(format!("{package}: the manifest names no DASD image for disk unit {}", named[i]));
        };
        let number = c.disk_units[d.index].number;
        let image = Path::new(&r.image);
        // in place: the image is at the new machine's own path for it -- not another name of
        // the file there (a link to the image is replaced by the unit's new image; the file
        // itself under another name is refused below)
        let own = storage.join(image.file_name().unwrap_or_default());
        let in_place = r.snapshot.is_some() && same_place(&own, image);
        places.push(in_place);
        plan.push(if r.snapshot.is_some() {
            Some(if in_place { own } else { dir.join(crate::config::dasd_image_file(number)) })
        } else if carried && r.state_image.is_none() {
            // a package that does not say which image its state names (one an earlier engine
            // wrote): the copy under its own file name, which the state's image has
            Some(storage.join(image.file_name().unwrap_or_default()))
        } else if carried {
            let ext = image.extension().map_or_else(|| "img".to_string(), |e| e.to_string_lossy().into_owned());
            Some(storage.join(format!("dasd{}.{ext}", number - 1)))
        } else {
            None
        });
    }
    // no two units' disks into one file, and no new image over an image a unit's disk is read
    // from -- its own included: the file at the new image's name may be that image under another
    // name (a bind mount of the machine's directory, a hard link, a name differing in case only)
    let sources: Vec<PathBuf> = disks.iter().map(|r| PathBuf::from(&r.image)).collect();
    for (i, dst) in plan.iter().enumerate() {
        let Some(dst) = dst else { continue };
        let in_place = places[i];
        for (j, other) in plan.iter().enumerate().filter(|(j, _)| *j != i) {
            let theirs = other.clone().unwrap_or_else(|| PathBuf::from(&disks[j].image));
            if dst == &theirs || same_file(dst, &theirs) {
                return Err(format!("{package}: disk units {} and {} would both be {} -- refused; make the machine in another directory", named[i], named[j], dst.display()));
            }
        }
        if in_place {
            continue;
        }
        if let Some(j) = sources.iter().position(|s| is_the_file(dst, s)) {
            return Err(if j == i {
                format!(
                    "{package}: disk unit {}'s new image {} is the image its disk is read from, {}, under another name -- refused; \
                     name the machine by the path the snapshot names it by, or make it in another directory",
                    named[i],
                    dst.display(),
                    sources[j].display()
                )
            } else {
                format!("{package}: disk unit {}'s new image {} is the image disk unit {}'s disk is read from -- refused; make the machine in another directory", named[i], dst.display(), named[j])
            });
        }
        // nor a generation file: the new image's, or the new image itself, one of a source's
        // files under another name (which writing the new image would remove or overwrite)
        let gen = solstice_devices::dasd::generation_path(dst);
        for s in &sources {
            let theirs = solstice_devices::dasd::generation_path(s);
            let pairs = [(gen.clone(), s.clone()), (gen.clone(), theirs.clone()), (dst.clone(), theirs)];
            if let Some((mine, of)) = pairs.into_iter().find(|(mine, of)| is_the_file(mine, of)) {
                return Err(format!(
                    "{package}: {} (disk unit {}'s new image{}) is {} under another name -- refused; make the machine in another directory",
                    mine.display(),
                    named[i],
                    if mine == gen { "'s generation file" } else { "" },
                    of.display()
                ));
            }
        }
    }
    // each disk to make still there: the snapshot in its image's table, the carried copy as it was
    for (r, dst) in disks.iter().zip(&plan) {
        match (dst, r.changed()) {
            (Some(_), Some(why)) if r.snapshot.is_some() => return Err(format!("{package}: {why}")),
            (Some(_), Some(why)) => return Err(format!("{package}: the image it carries: {why}")),
            _ => {}
        }
    }
    // a disk applied in place by an earlier `init --from` whose resume still stands on it, unchanged
    // since: the disk that one applied, which its snapshot keeps -- not kept again
    let prepared = std::fs::read_to_string(storage.join(RESUME_MANIFEST)).ok().and_then(|t| Manifest::parse(&t).ok());
    let as_prepared: Vec<bool> = plan
        .iter()
        .zip(&places)
        .map(|(dst, in_place)| {
            let Some(dst) = dst.as_ref().filter(|_| *in_place) else { return false };
            prepared.iter().flat_map(|m| &m.disks).any(|p| same_path(Path::new(&p.image), dst) && p.changed().is_none())
        })
        .collect();
    // and each image a kept disk is made from opened as it will be used -- one to apply the
    // snapshot to opened to write -- so that one held by a run, left mid-update or unreadable
    // refuses before anything is written
    let mut opened = Vec::new();
    for ((r, dst), in_place) in disks.iter().zip(&plan).zip(&places) {
        opened.push(match (&r.snapshot, dst) {
            (Some(_), Some(_)) => Some(open_source(Path::new(&r.image), *in_place).map_err(|e| format!("{package}: {e}"))?),
            _ => None,
        });
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    begin_resume(&storage)?;
    for ((((((d, n), r), dst), in_place), source), prepared) in units.iter().zip(&named).zip(disks.iter_mut()).zip(plan).zip(places).zip(opened).zip(as_prepared) {
        if let (Some(name), Some(dst), Some(source)) = (r.snapshot.clone(), dst.as_ref(), source) {
            // the disk the snapshot kept in its image's snapshot table: the new machine's own
            std::fs::create_dir_all(&storage).map_err(|e| format!("{}: {e}", storage.display()))?;
            let image = Path::new(&r.image);
            let how = disk_of_snapshot(source, image, &name, dst, r.generation, prepared, &sources)?;
            // in place the state may still name another image (the first machine's, for a
            // machine made from a snapshot): the unit must find that one in it
            let rehomed = !in_place;
            let from = r.named_in_state().to_string();
            *r = DiskRef::of(&r.unit, &dst.display().to_string())?;
            r.made_from = Some(from).filter(|f| rehomed || *f != r.image);
            made.push(format!("disk unit {} -> {} ({how})", n, r.image));
        } else if let Some(dst) = dst.as_ref() {
            std::fs::create_dir_all(&storage).map_err(|e| format!("{}: {e}", storage.display()))?;
            // a file or a link at the unit's name is replaced, never written through
            remove_stale(dst, &sources)?;
            crate::cisc::copy_sparse(Path::new(&r.image), dst)?;
            let (copy, from) = (r.image.clone(), r.state_image.clone());
            *r = DiskRef::of(&r.unit, &dst.display().to_string())?;
            made.push(format!("disk unit {} -> {} (copied from {copy})", n, r.image));
            // the state names that image for the unit; with no `state_image` its unit matches
            // the image by file name
            r.made_from = from;
        } else {
            made.push(format!("disk unit {} -> {} (generation {})", n, r.image, r.generation));
        }
        c.disk_units[d.index].image = r.image.clone();
    }
    // the resume's manifest names the images the new machine runs on
    let manifest_bytes = if carried || manifest.disks.iter().any(|r| r.snapshot.is_some()) {
        let mut v = value;
        if let Value::Object(o) = &mut v {
            o.set("disks", Value::Array(disks.iter().map(DiskRef::to_json).collect()));
        }
        v.dump_pretty(1).into_bytes()
    } else {
        manifest_bytes
    };
    let manifest = Manifest { disks, ..manifest };
    whole(&chassis_path, crate::config::emit(&c, Some("The declaration of the machine a snapshot was taken of, its DASD images where the snapshot names them; `solstice boot --resume` boots it.")).as_bytes())?;
    let storage = crate::assets::storage(&dir);
    std::fs::create_dir_all(&storage).map_err(|e| format!("{}: {e}", storage.display()))?;
    if let Some(nv) = get(&format!("config/{}", crate::chassis::NV_FILE)) {
        whole(&storage.join(crate::chassis::NV_FILE), &nv)?;
    }
    if let Some(rom) = get(&format!("config/{}", crate::assets::LAN_ROM_FILE)) {
        whole(&crate::assets::lan_rom(&dir), &rom)?;
    }
    // the machine's resume state names the chains' layers: the count of the layers no package
    // names in their checkpoint directory reads it from now on
    for c in &manifest.chains {
        let file = solstice_devices::cow::overlay_path(&c.dir, &c.name);
        if file.is_file() {
            solstice_devices::cow::note_machine(&file, &dir).map_err(|e| format!("{}: {e}", solstice_devices::cow::machines_path(&file).display()))?;
        }
    }
    commit_resume(&storage, &state, &manifest_bytes)?;
    for why in manifest.chains.iter().filter_map(ChainRef::refusal).chain(manifest.disks.iter().filter_map(DiskRef::changed)) {
        made.push(format!("NOTE: {why} (boot --resume will refuse it)"));
    }
    if !manifest.chains.is_empty() {
        made.push(format!(
            "its disks stand on {} copy-on-write overlay chain(s) the debugger keeps: boot --resume needs [debug] with an endpoint and checkpoints in {}",
            manifest.chains.len(),
            chassis_path.display()
        ));
    }
    made.insert(0, format!("{}: a machine resumed from {} ({} at step {})", dir.display(), package, manifest.kind, manifest.step));
    Ok(made)
}

/// `bytes` written to `path` whole or not at all ([`solstice_host::fs::write_whole`]).
pub(crate) fn whole(path: &Path, bytes: &[u8]) -> Result<(), String> {
    solstice_host::fs::write_whole(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Before `init --from` writes anything into a machine directory: the resume manifest an earlier
/// `init --from` left there removed, so that until [`commit_resume`] writes the new one the
/// directory is no resume at all -- a run stopped part way (a crash, a full disk) leaves a
/// directory `boot --resume` refuses, never an earlier resume's manifest beside this one's disks
/// and state.  Making it again is safe: a disk applied in place is kept again as it stands.
pub(crate) fn begin_resume(storage: &Path) -> Result<(), String> {
    let manifest = storage.join(RESUME_MANIFEST);
    match std::fs::remove_file(&manifest) {
        Ok(()) => solstice_host::fs::sync_parent(&manifest).map_err(|e| format!("{}: {e}", storage.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", manifest.display())),
    }
}

/// The resume's state, then its manifest: each whole or not at all, the manifest last, after
/// everything it names is on the disk.  The manifest is what makes the directory a resume.
pub(crate) fn commit_resume(storage: &Path, state: &[u8], manifest: &[u8]) -> Result<(), String> {
    whole(&storage.join(RESUME_STATE), state)?;
    whole(&storage.join(RESUME_MANIFEST), manifest)
}

/// What the DASD image `image` could not be opened for, `e`, naming the image once.
fn image_error(image: &Path, e: &io::Error) -> String {
    let (text, path) = (e.to_string(), image.display().to_string());
    if text.starts_with(&path) {
        format!("DASD image {text}")
    } else if text.contains(&path) {
        text
    } else {
        format!("DASD image {path}: {text}")
    }
}

/// The image a unit's disk is made from by `init --from`, opened before anything is written: the
/// image itself, to apply the snapshot to in place, or the image the snapshot is written out of.
enum Source {
    InPlace(solstice_devices::dasd::DasdImage),
    Export(solstice_devices::dasd::DasdImage),
}

/// The qcow2 image `image` opened for the disk its snapshot makes, its lock taken either way --
/// so refused while a run holds it, naming the run's pid, and no run takes it (nor drops the
/// snapshot from its table) until the disk is made: `in_place`, to write, refused too when it
/// was left mid-update; else to read; and refused when it cannot be read or is raw.
fn open_source(image: &Path, in_place: bool) -> Result<Source, String> {
    let fail = |e: std::io::Error| image_error(image, &e);
    let size = solstice_devices::dasd::Store::open_read_only(image).and_then(|s| s.size()).map_err(fail)?;
    use solstice_devices::dasd::{HEADER_BYTES, SECTOR_SIZE};
    let g = solstice_devices::DiskGeometry { sectors: size / SECTOR_SIZE as u64, sector_size: SECTOR_SIZE, header_bytes: HEADER_BYTES };
    if solstice_devices::dasd::Format::of(image).map_err(fail)? != solstice_devices::dasd::Format::Qcow2 {
        return Err(format!("DASD image {}: not a qcow2 image", image.display()));
    }
    if in_place {
        return solstice_devices::dasd::DasdImage::open(image, g, false).map(Source::InPlace).map_err(fail);
    }
    solstice_devices::dasd::DasdImage::open_read_only(image, g).map(Source::Export).map_err(|e| {
        let held = e.kind() == io::ErrorKind::WouldBlock;
        let why = fail(e);
        if held {
            format!("{why} -- `init --from` reads the snapshot's disk from the image under its lock; nothing written")
        } else {
            why
        }
    })
}

/// The disk the snapshot `name` of the qcow2 image `image` kept, made the image `dst` from
/// `source` ([`open_source`]): written as a new image there (whatever was at `dst` replaced,
/// never one of the images `sources`), or -- in place, `dst` the image itself -- the snapshot
/// applied to it, the disk as it stands kept first as a snapshot of its own when it was written
/// since (its generation is no longer `generation`) -- unless it is `as_prepared`, the disk an
/// earlier `init --from` applied and left unchanged (no cluster its own), which that snapshot
/// keeps.  Says what was done.
fn disk_of_snapshot(source: Source, image: &Path, name: &str, dst: &Path, generation: u64, as_prepared: bool, sources: &[PathBuf]) -> Result<String, String> {
    use solstice_devices::dasd::{generation as now_at, generation_path};
    let fail = |e: std::io::Error| image_error(image, &e);
    let mut img = match source {
        Source::Export(img) => img,
        Source::InPlace(mut img) => {
            let q = img.qcow2().ok_or_else(|| format!("DASD image {}: not a qcow2 image", image.display()))?;
            let mut kept = String::new();
            let was = now_at(image);
            let kept_already = as_prepared && q.own_bytes().is_ok_and(|n| n == 0);
            if was != generation && !kept_already {
                let current = (1..).map(|n| format!("{name}-before-resume{}", if n == 1 { String::new() } else { format!("-{n}") })).find(|n| q.find(n).is_none()).expect("a free name");
                q.snapshot_create(&current).map_err(fail)?;
                kept = format!("; the disk as it stood kept as snapshot {current}");
            }
            q.apply(name).map_err(fail)?;
            q.sync().map_err(fail)?;
            drop(img);
            // the image holds another disk now: a reference to the one it held is refused
            solstice_devices::cow::write_whole(&generation_path(image), format!("{}\n", was + 1).as_bytes()).map_err(fail)?;
            return Ok(format!("the snapshot {name} applied in place{kept}"));
        }
    };
    let q = img.qcow2().ok_or_else(|| format!("DASD image {}: not a qcow2 image", image.display()))?;
    remove_stale(dst, sources)?;
    let bytes = q.export(name, dst).map_err(|e| format!("writing the snapshot {name} of {} as {}: {e}", image.display(), dst.display()))?;
    Ok(format!("the snapshot {name} of {} written as a new image, {} MiB of data", image.display(), bytes >> 20))
}

/// Whatever is at `path` -- a file, or a link, which is removed and not followed -- and its
/// generation file removed, for a new image there.  A file that is one of the images `sources`
/// (or its generation file) under another name is never removed: refused.
fn remove_stale(path: &Path, sources: &[PathBuf]) -> Result<(), String> {
    for stale in [path.to_path_buf(), solstice_devices::dasd::generation_path(path)] {
        let theirs = |s: &PathBuf| is_the_file(&stale, s) || is_the_file(&stale, &solstice_devices::dasd::generation_path(s));
        if let Some(s) = sources.iter().find(|s| theirs(s)) {
            return Err(format!("{}: is {} (or its generation) under another name -- not removed; refused", stale.display(), s.display()));
        }
        if std::fs::symlink_metadata(&stale).is_ok() {
            std::fs::remove_file(&stale).map_err(|e| format!("{}: {e}", stale.display()))?;
        }
    }
    Ok(())
}

/// Whether the paths `a` and `b` name one place: their directories' canonical paths and their
/// file names the same.  A link at `a` to `b` is not `b`'s place.
fn same_place(a: &Path, b: &Path) -> bool {
    let place = |p: &Path| Some(std::fs::canonicalize(p.parent()?).ok()?.join(p.file_name()?));
    place(a).is_some() && place(a) == place(b)
}

/// Whether the file at `path` itself -- not a link there, which is only replaced -- is the file
/// `of` (by its identity: another name of it counts).
fn is_the_file(path: &Path, of: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink()) && same_file(path, of)
}

/// Whether `a` and `b` are one file (two names of it count).
fn same_file(a: &Path, b: &Path) -> bool {
    let id = |p: &Path| std::fs::File::open(p).ok().and_then(|f| solstice_host::fs::identity(&f));
    id(a).is_some() && id(a) == id(b)
}

/// A saved state to resume in place of a power-on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resume {
    /// What the state came from, as the resume's event names it.
    pub from: String,
    /// The machine's state, as the snapshot wrote it.
    pub state: Vec<u8>,
    /// The saved run's taint: a debugger changed it.  The resumed run carries it on.
    pub tainted: Option<String>,
    /// The overlay chain each overlaid disk stood on: the resume stands it there again.
    pub chains: Vec<ChainRef>,
    /// A checkpoint's record of the service processor's panel (`None`: the boot's selections).
    pub panel: Option<PanelCarry>,
    /// The images `init --from` wrote for this resume, each with the path the state names its
    /// disk's image by ([`DiskRef::made_from`]): a unit over one takes the state's disk when the
    /// state names that image for it ([`solstice_devices::DiskUnit::resume_on`]).
    pub made: Vec<(PathBuf, String)>,
}

impl Resume {
    /// The state `state` a package's `manifest` describes.
    pub fn of(manifest: &Manifest, state: Vec<u8>) -> Resume {
        let from = match manifest.kind.as_str() {
            "checkpoint" => format!("the checkpoint {} taken at step {}", manifest.reason, manifest.step),
            kind => format!("the {kind} taken at step {}", manifest.step),
        };
        let made = manifest.disks.iter().filter_map(|d| Some((PathBuf::from(&d.image), d.made_from.clone()?))).collect();
        Resume { from, state, tainted: manifest.debug_tainted.clone(), chains: manifest.chains.clone(), panel: manifest.panel, made }
    }

    /// A bare state, with no chain and no panel's record.
    pub fn state(from: &str, state: Vec<u8>) -> Resume {
        Resume { from: from.to_string(), state, tainted: None, chains: Vec::new(), panel: None, made: Vec::new() }
    }
}

/// What `boot --resume` reads from the machine `init --from` made, in its storage: the state,
/// named by its manifest, the images checked unchanged.
pub fn resume_from(machine: &Path) -> Result<Resume, String> {
    let dir = crate::assets::storage(machine);
    let text = std::fs::read_to_string(dir.join(RESUME_MANIFEST))
        .map_err(|_| format!("{}: no {RESUME_MANIFEST} -- make the machine with `init DIR --from PACKAGE`", dir.display()))?;
    let manifest = Manifest::parse(&text)?;
    // the chains first: their refusal says what moved the image under the overlay
    for c in &manifest.chains {
        if let Some(why) = c.refusal() {
            return Err(why);
        }
    }
    for r in &manifest.disks {
        if let Some(why) = r.changed() {
            return Err(why);
        }
    }
    let state = std::fs::read(dir.join(RESUME_STATE)).map_err(|e| format!("{}: {e}", dir.join(RESUME_STATE).display()))?;
    Ok(Resume::of(&manifest, state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inline_token_leaves_the_host_blanked_and_a_token_file_as_it_is() {
        let text = "[meridian.snusnu]\nurl = \"wss://c.example/router/v1/ws\"\ntoken = \"s3cret\"\ntoken_file = \"t.token\"\nCONFIG| token  =  \"two\" # x\nmytoken = \"kept\"\n";
        let r = super::redact_tokens(text);
        assert!(!r.contains("s3cret") && !r.contains("\"two\""), "{r}");
        assert!(r.contains("token = \"<redacted>\"\n") && r.contains("CONFIG| token  =  \"<redacted>\" # x"), "{r}");
        assert!(r.contains("token_file = \"t.token\"") && r.contains("mytoken = \"kept\""), "{r}");
    }

    #[test]
    fn a_literal_token_and_one_with_an_escaped_quote_are_blanked_whole() {
        let r = super::redact_tokens("token = 'lit3ral'\ntoken = \"a\\\"b2c\" # after\n");
        assert!(!r.contains("lit3ral") && !r.contains("b2c"), "{r}");
        assert_eq!(r, "token = \"<redacted>\"\ntoken = \"<redacted>\" # after\n");
    }

    #[test]
    fn a_cold_panic_uses_its_nested_stop_manifest_for_resume() {
        let text = r#"{
          "format": 1, "kind": "panic", "reason": "after the stop", "machine_state": true,
          "stop_state": {
            "machine_state": true, "step": 42, "pc": "0x1234", "engine_commit": "saved",
            "boot": {"ipl_type":"B", "keylock":"normal", "device":"dasd", "cdrom":"", "tape":""},
            "disks": [{"unit":"6607-050", "image":"disk.img", "size":1, "inode":2, "device":3, "mtime_ns":4, "generation":5}]
          }
        }"#;
        let m = Manifest::parse(text).unwrap();
        assert_eq!((m.kind.as_str(), m.reason.as_str()), ("panic", "after the stop"));
        assert_eq!((m.step, m.pc, m.commit.as_str()), (Step(42), Ea(0x1234), "saved"));
        assert_eq!((m.ipl_type.as_str(), m.keylock.as_str()), ("B", "normal"));
        assert_eq!((m.cdrom, m.tape), (None, None));
        assert_eq!(m.disks.len(), 1);
        assert_eq!((m.disks[0].unit.as_str(), m.disks[0].image.as_str(), m.disks[0].generation), ("6607-050", "disk.img", 5));
    }

    /// A format 3 manifest's chains and panel's record read back as written; format 1 is read
    /// too (no chains), and format 2 without chains or with chains of no layer; format 2 naming
    /// layers (an earlier engine's layer files) is refused by name, any other format naming the ones read; an incomplete chain
    /// or panel's record refused.
    #[test]
    fn a_package_names_its_chains_and_the_panels_record_and_reads_back() {
        let chain = ChainRef { image: "/m/d.img".into(), dir: "/c/run/disks".into(), name: "unit0".into(), layers: vec![1, 3], generation: 4, sectors: 8, sector_size: 520 };
        let panel = PanelCarry {
            selections: solstice_sp::PanelSelections { keylock: Some(2), ipl_type: None, ipl_type_writes: 3, power: Some(solstice_sp::PowerRequest { ipl: true, message: Some(7) }) },
            seen: crate::bus::PanelSeen::new(12, false),
        };
        let text = |format: i64, overlays: &str, panel: &str| {
            format!(r#"{{"format": {format}, "kind": "checkpoint", "reason": "a", "machine_state": true, "step": 9, "pc": "0x10", "disks": [], "overlays": [{overlays}], "panel": {panel}}}"#)
        };
        let m = Manifest::parse(&text(3, &chain.to_json().dump(), &panel.to_json().dump())).unwrap();
        assert_eq!((m.chains, m.panel), (vec![chain.clone()], Some(panel)));
        assert_eq!(Manifest::parse(&text(2, "", &panel.to_json().dump())).unwrap().panel, Some(panel), "format 2, no chain");
        let why = Manifest::parse(&text(2, &chain.to_json().dump(), "null")).unwrap_err();
        assert!(why.contains("package format 2 names an earlier engine's overlay chains") && why.contains("resume it with the build that saved it"), "{why}");
        let nested = format!(r#"{{"format": 2, "kind": "panic", "machine_state": true, "stop_state": {{"machine_state": true, "overlays": [{}]}}}}"#, chain.to_json().dump());
        assert!(Manifest::parse(&nested).unwrap_err().contains("an earlier engine's overlay chains"), "a cold panic's nested state too");
        // format 2 chains that name no layer (saved before any disk write) are the image itself
        let bare = ChainRef { layers: vec![], ..chain.clone() };
        let two = format!("{},{}", bare.to_json().dump(), bare.to_json().dump());
        assert_eq!(Manifest::parse(&text(2, &two, "null")).unwrap().chains, vec![bare.clone(), bare.clone()], "format 2, chains of no layer");
        let mixed = format!("{},{}", bare.to_json().dump(), chain.to_json().dump());
        assert!(Manifest::parse(&text(2, &mixed, "null")).unwrap_err().contains("an earlier engine's overlay chains"), "one chain naming layers");
        let m = Manifest::parse(r#"{"format": 1, "kind": "snapshot", "machine_state": true}"#).unwrap();
        assert_eq!((m.chains.len(), m.panel), (0, None));
        assert_eq!(Manifest::parse(&text(4, "", "null")).unwrap_err(), "manifest.json: package format Some(Int(4)); this engine reads [1, 2, 3]");
        assert_eq!(Manifest::parse(&text(3, r#"{"image": "/m/d.img"}"#, "null")).unwrap_err(), "manifest.json: an overlay chain is incomplete");
        assert_eq!(Manifest::parse(&text(2, "", r#"{"keylock": 2}"#)).unwrap_err(), "manifest.json: the panel's record is incomplete");
        let r = Resume::of(&Manifest::parse(&text(3, &chain.to_json().dump(), "null")).unwrap(), Vec::new());
        assert_eq!((r.from.as_str(), r.chains.len(), r.panel), ("the checkpoint a taken at step 9", 1, None));
    }

    /// The warning names exactly the members present: main storage when machine.state is
    /// there, its absence when it is not.
    #[test]
    fn the_warning_names_what_the_package_holds() {
        let all: Vec<String> = ["manifest.json", "report/state.txt", "report/screens.txt", "logs/trace.log", "config/chassis.toml", "machine.state"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let t = readme(Kind::Panic, "keyboard locked", Some(Step(42)), &all);
        assert!(t.starts_with("WARNING: this package can contain secrets."));
        assert!(t.contains("machine.state        ALL of main storage"));
        assert!(t.contains("report/screens.txt"));
        assert!(t.contains("Reason given: keyboard locked"));
        assert!(!t.contains("no machine.state"));
        let cold: Vec<String> = all.iter().filter(|n| *n != "machine.state").cloned().collect();
        let t = readme(Kind::Panic, "", None, &cold);
        assert!(!t.contains("ALL of main storage"));
        assert!(t.contains("main storage (no machine.state"));
    }

    /// An environment section of the earlier shape is refused by its version, naming both.
    #[test]
    fn an_environment_section_of_the_earlier_shape_is_refused() {
        let mut f = state::File::new();
        f.section("ENVR", 1, |w| w.u64(0)).unwrap();
        let bytes = f.to_bytes();
        let p = Parsed::parse(&bytes).unwrap();
        let why = match p.require("ENVR").unwrap().reader(&[ENVR_VERSION]) {
            Ok(_) => panic!("version 1 read"),
            Err(e) => e.0,
        };
        assert_eq!(why, "section ENVR is version 1; this engine reads [2]");
    }

    /// A package written, then read back: README.txt first, every member's bytes.
    #[test]
    fn a_package_reads_back_with_the_warning_first() {
        let dir = std::env::temp_dir().join(format!("solstice-pkg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut f = state::File::new();
        f.section("TEST", 1, |w| w.u64(7)).unwrap();
        let members = vec![
            ("README.txt".to_string(), Member::Bytes(b"warning".to_vec())),
            ("logs/operator.log".to_string(), Member::Bytes(b"log".to_vec())),
            ("machine.state".to_string(), Member::State(&f)),
        ];
        for compress in [false, true] {
            let (path, _) = write_package(&dir.join(format!("p{compress}")), &members, compress).unwrap();
            let got = read_package(&path, &|_| true).unwrap();
            let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
            assert_eq!(names, ["README.txt", "logs/operator.log", "machine.state"]);
            assert_eq!(got[2].1.as_deref(), Some(&f.to_bytes()[..]));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A nondisplay field's text is blanked over its length; a displayed field is left alone.
    #[test]
    fn a_nondisplay_field_is_blanked_in_the_screens() {
        let mut row = vec![' '; 80];
        for (i, c) in "User  QSECOFR".chars().enumerate() {
            row[40 + i] = c;
        }
        for (i, c) in "SECRET99".chars().enumerate() {
            row[52 + i - 6] = c;
        }
        let rows = vec![String::new(), row.iter().collect::<String>()];
        let field = |col: u8, text: &str, hidden: bool| solstice_devices::RenderedField {
            row: 2,
            col,
            text: text.to_string(),
            data: text.as_bytes().to_vec(),
            hidden,
        };
        let scr = solstice_devices::Rendered {
            rows,
            fields: vec![field(47, "QSECOFR", false), field(47, "", false), field(47, "SECRET99", true)],
            ..Default::default()
        };
        let (got, n) = screen_rows(&scr);
        assert_eq!(n, 1);
        assert!(!got[1].contains("SECRET99") && !got[1].contains("SECRET"), "{}", got[1]);
        let scr = solstice_devices::Rendered { fields: vec![field(47, "QSECOFR", false)], ..scr };
        let (got, n) = screen_rows(&scr);
        assert_eq!(n, 0);
        assert!(got[1].contains("SECRET99"));
    }
}

#[cfg(test)]
#[path = "snapshot_disk_tests.rs"]
mod disk_tests;
