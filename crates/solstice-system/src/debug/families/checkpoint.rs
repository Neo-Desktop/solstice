//! The debugger's repeatable checkpoints (`[debug] checkpoints`): named saves of the whole
//! machine that can be restored any number of times and forked, over copy-on-write overlays of
//! the DASD images.
//!
//! A checkpoint is a new kind of save, beside the archival snapshot: it holds the machine's
//! state as a snapshot does (the processor, main storage, the bus with its controllers and
//! units, the service processor, the environment, the system's ledgers and narration) and, for
//! each disk unit, the overlay layer its contents stood on: a snapshot in the overlay's qcow2
//! file ([`solstice_devices::cow`]).
//! The first save attaches an overlay to every image-backed disk unit: from then on the images
//! are only read, every write lands in the run's overlay, and the overlay follows the disks
//! into later IPLs.  A restore discards the writes made since, stands the overlays on the
//! checkpoint's layers and reads its state over the machine; the debugger's own state -- its
//! breakpoints (armed again), stop registers, client, symbols, access and taint -- is kept.
//!
//! A checkpoint is a snapshot package ([`crate::snapshot`], kind `checkpoint`, format 3),
//! `DIR/<session>/checkpoints/NAME.tar`: the warning, the manifest, `machine.state` and the
//! machine's configuration, the manifest naming each disk's overlay chain (the image, the
//! overlay's directory `DIR/<session>/disks` and name, the layers, the image's generation when
//! the overlay was attached) and carrying what the state leaves out of the service processor
//! (the panel's selections, a power request) and what the front panel had seen of its panel.
//! `init --from` makes a machine of it that `boot --resume` resumes in a later process, its
//! disks standing on the chains again.
//!
//! What becomes of the disk writes the overlays hold when the run ends is the debugger's
//! `disk_writes` ([`super::disk_writes`]).  Discarded (the default): the writes since the last
//! checkpoint go, and the checkpoints stay with the layers they stand on, resumable while the
//! DASD images are not written (their generation is checked); removing them is the user's (the
//! packages, then the layers no package names any more, which [`super::unnamed`] counts).
//! Folded into the images, or written as a new machine directory: the images' generation moves
//! on, so the checkpoints could not be resumed against them any more, and they
//! go with the layers.  A snapshot or a problem package taken while the overlays are attached
//! names the chains too: each disk's writes so far are frozen into a layer that is kept as the
//! checkpoints' are.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use solstice_devices::cow::{LayerId, Overlay};
use solstice_devices::DiskUnit;
use solstice_formats::json::{Object, Value};
use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_machine_ppcas::PowerPcMachine;

use crate::debug::controller::{pause_line, Sites};
use crate::debug::options::DiskWrites;
use crate::debug::service::{retired, stop_record};
use crate::debug::{hex, Cx, DebugAccess, DebugController, DebugError, PauseReason, Reply};
use crate::snapshot::{ChainRef, Member, PanelCarry};
use crate::system::System;

/// The checkpoint record's format, as a listing names it: 2 since each checkpoint is a package,
/// 3 since a chain names one snapshot of the overlay's qcow2 file.
pub const FORMAT: i64 = 3;

/// The checkpoints a run keeps at once (each is a snapshot in every overlay's qcow2 file, its
/// L1 table and the clusters no other layer shares, besides its state file).
pub const CHECKPOINTS_MAX: usize = 64;

/// What a restore puts back: the machine's state as the checkpoint saved it.
pub const RESTORED: [&str; 7] = [
    "processor: registers, instruction clock, translation, callout sites",
    "main storage",
    "the bus: its controllers and their units",
    "the service processor, its panel's selections and what the front panel had seen of its panel",
    "the placed image's environment",
    "the system: ledgers, console narration, printers, drives, traps",
    "DASD contents: the checkpoint's overlay layers (writes since then discarded)",
];

/// What a restore keeps: the debugger's host state and the run around the machine.
pub const KEPT: [&str; 9] = [
    "breakpoints (resolved and armed again), stop registers",
    "symbols and debugger configuration (access, client, taint, audit)",
    "patches: the table kept; one not in the restored storage is no longer applied, one made with reapply is written again",
    "the checkpoints",
    "the DASD base images (never written while overlaid)",
    "observers and their counters",
    "host connections: display stations' clients, the LAN port, the control port",
    "the run's logs: trace and events go on (they are not rewound)",
    "the run's step cap and stop requests",
];

/// One checkpoint.
#[derive(Clone, Debug)]
pub struct Checkpoint {
    pub name: String,
    /// The instructions retired before the PC's (the stop record's step).
    pub step: u64,
    pub pc: u64,
    /// The IPL it was saved in.
    pub ipl: u32,
    /// The checkpoint the run stood on when this one was saved (or forked).
    pub parent: Option<String>,
    /// The checkpoint this one was forked from.
    pub fork_of: Option<String>,
    /// The package, `DIR/<session>/checkpoints/NAME.tar`.
    pub package: PathBuf,
    pub state_bytes: u64,
    /// Each overlay's chain, in the overlays' order.
    pub chains: Vec<Vec<LayerId>>,
    pub restores: u64,
    /// What the state leaves out of the service processor and what the front panel had seen
    /// of its panel.
    panel: PanelCarry,
    /// The run's taint when it was saved (`DEBUG-TAINTED: ...`), and its audit's length.
    pub taint: Option<String>,
    pub audited: usize,
}

impl Checkpoint {
    fn to_json(&self, overlays: &[(PathBuf, Overlay)]) -> Object {
        let disks: Vec<Value> = overlays
            .iter()
            .zip(&self.chains)
            .map(|((image, _), chain)| Object::new().with("image", image.display().to_string()).with("layers", layers(chain)).into())
            .collect();
        Object::new()
            .with("name", self.name.as_str())
            .with("step", self.step)
            .with("pc", hex(self.pc))
            .with("ipl", u64::from(self.ipl))
            .with("parent", self.parent.clone())
            .with("fork_of", self.fork_of.clone())
            .with("package", self.package.display().to_string())
            .with("state_bytes", self.state_bytes)
            .with("restores", self.restores)
            .with("tainted", self.taint.is_some())
            .with("taint", self.taint.clone())
            .with("audited", self.audited as u64)
            .with("disks", Value::Array(disks))
    }
}

fn layers(chain: &[LayerId]) -> Value {
    Value::Array(chain.iter().map(|l| Value::from(*l)).collect())
}

fn texts(t: &[&str]) -> Value {
    Value::Array(t.iter().map(|s| Value::from(*s)).collect())
}

/// The run's checkpoints and the overlays of its disk units.
#[derive(Default)]
pub struct Checkpoints {
    /// `DIR/<session>` (or `<session>-2`, ... when another run took the name), once the first
    /// checkpoint is saved.
    run_dir: Option<PathBuf>,
    /// Each overlaid unit's image and its overlay, in the units' order.
    pub(super) overlays: Vec<(PathBuf, Overlay)>,
    /// Each overlay's run marker, when the disk writes are kept (`disk_writes` keep or new).
    pub(super) markers: Vec<solstice_devices::fold::Marker>,
    /// Each overlay's image's generation when it was attached, in the overlays' order.
    generations: Vec<u64>,
    /// The layers of each overlay a snapshot or a problem package names, kept as the
    /// checkpoints' are.
    pinned: Vec<BTreeSet<LayerId>>,
    /// The package this run resumed from, when its disks stood on a package's chains from
    /// the start.
    resumed: Option<String>,
    /// The run ended and its checkpoints stay for a later process: nothing is removed when
    /// they go.
    kept: bool,
    table: BTreeMap<String, Checkpoint>,
    /// The checkpoint last saved, restored or forked.
    current: Option<String>,
    /// The lines of what the resume's clearing of the overlays' active states did before they
    /// opened: a STALE lock taken over, a dirty overlay repaired.
    lock_notes: Vec<String>,
    /// Why the machine's state is undefined: a restore failed after it began changing the
    /// machine.  Nothing runs until a restore succeeds.
    broken: Option<String>,
}

impl Checkpoints {
    /// Whether the disks are overlaid (the images no longer what the machine sees).
    pub fn overlaid(&self) -> bool {
        !self.overlays.is_empty()
    }

    /// Why the machine may not run: a restore failed partway.
    pub fn broken(&self) -> Option<&str> {
        self.broken.as_deref()
    }

    pub fn names(&self) -> Vec<String> {
        self.table.keys().cloned().collect()
    }

    /// The lines of what the overlays' opens did, for the trace: a STALE lock taken over (a lock
    /// silently reused looks exactly like a lock that was never there), a dirty overlay repaired
    /// (what the repair changed).
    pub fn lock_notes(&self) -> Vec<String> {
        self.lock_notes.iter().cloned().chain(self.overlays.iter().flat_map(|(_, o)| o.open_notes())).collect()
    }

    /// A new IPL's disk units: each image overlaid attached to its overlay again.  Returns
    /// the trace's line, when there are overlays.
    pub fn on_ipl(&self, m: &mut Machine) -> Option<String> {
        if self.overlays.is_empty() {
            return None;
        }
        let mut lines = Vec::new();
        m.for_each_disk(&mut |d| {
            let Some(path) = d.image_path() else { return };
            if let Some((_, o)) = self.overlays.iter().find(|(p, _)| *p == path) {
                match d.attach_overlay(o.clone()) {
                    Ok(()) => lines.push(format!("{} overlaid", path.display())),
                    Err(e) => lines.push(format!("{} NOT overlaid: {e}", path.display())),
                }
            }
        });
        Some(format!("checkpoints: {} DASD overlay(s) attached again: {}", self.overlays.len(), lines.join("; ")))
    }

    /// Each overlaid image read as its unit reads it, the overlay over the image: what an IPL
    /// places from and checks the load source by ([`solstice_media::loadsource::read_through`]).
    pub fn views(&self) -> Vec<(PathBuf, solstice_media::loadsource::View)> {
        self.overlays
            .iter()
            .map(|(image, o)| {
                let o = o.clone();
                let view: solstice_media::loadsource::View = std::rc::Rc::new(move |file, offset, buf| read_overlaid(&o, file, offset, buf));
                (image.clone(), view)
            })
            .collect()
    }

    /// The layers of overlay `i` some checkpoint or package holds.
    fn held(&self, i: usize) -> BTreeSet<LayerId> {
        let mut keep: BTreeSet<LayerId> = self.table.values().filter_map(|c| c.chains.get(i)).flatten().copied().collect();
        if let Some(p) = self.pinned.get(i) {
            keep.extend(p);
        }
        keep
    }

    /// Every overlay's writes so far frozen into a layer: each one's chain, in the overlays'
    /// order.
    pub(crate) fn freeze_all(&self) -> Result<Vec<Vec<LayerId>>, String> {
        self.overlays.iter().map(|(image, o)| o.freeze().map_err(|e| format!("the overlay of {}: {e}", image.display()))).collect()
    }

    /// `chains` held as long as the checkpoints are: a package outside the run names them.
    pub(crate) fn pin(&mut self, chains: &[Vec<LayerId>]) {
        self.pinned.resize(self.overlays.len(), BTreeSet::new());
        for (p, chain) in self.pinned.iter_mut().zip(chains) {
            p.extend(chain);
        }
    }

    /// `chains` (one per overlay, in their order) as a package names them.
    pub(crate) fn chain_refs(&self, chains: &[Vec<LayerId>]) -> Vec<ChainRef> {
        self.overlays
            .iter()
            .zip(chains)
            .enumerate()
            .map(|(i, ((image, o), chain))| {
                let (dir, name) = o.location();
                let (sectors, sector_size) = o.shape();
                ChainRef {
                    image: solstice_devices::fold::absolute(image),
                    dir: solstice_devices::fold::absolute(&dir),
                    name,
                    layers: chain.clone(),
                    generation: self.generations.get(i).copied().unwrap_or_else(|| solstice_devices::dasd::generation(image)),
                    sectors,
                    sector_size,
                }
            })
            .collect()
    }

    /// A resumed package's disks stood on its `chains` again: each chain checked against its
    /// image (generation, layers), the overlay opened over its layers (borrowed: this run never
    /// removes them) and attached to the unit `each` visits with that image; under `disk_writes`
    /// keep or new each image's run marker.  Every image-backed unit needs its chain.  All or
    /// none.  Returns how many units were overlaid.
    pub(crate) fn resume_overlays(
        &mut self,
        chains: &[ChainRef],
        from: &str,
        each: &mut EachDisk,
        policy: &DiskWrites,
        config: &crate::config::ChassisConfig,
        machine: &Path,
    ) -> Result<usize, String> {
        let same = |a: &Path, b: &Path| a == b || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y);
        let mut images = Vec::new();
        each(&mut |d| images.extend(d.image_path()));
        if let Some(bare) = images.iter().find(|i| !chains.iter().any(|c| same(&c.image, i))) {
            return Err(format!("{} names no overlay chain for the disk image {}", from, bare.display()));
        }
        let mut overlays = Vec::new();
        let mut notes = Vec::new();
        for c in chains {
            if let Some(why) = c.refusal() {
                return Err(why);
            }
            let Some(image) = images.iter().find(|i| same(&c.image, i)) else {
                return Err(format!("{}: no disk unit of this machine has the image {}", from, c.image.display()));
            };
            // the image is locked by this run's unit: a layer left active is a run's that ended
            // (a chain of no layer may have no file or directory left: the overlay makes them
            // again, its ids going on above the ones a file there gave)
            let (_, note) = solstice_devices::cow::clear_active(&c.dir, &c.name).map_err(|e| format!("{}: {e}", c.dir.display()))?;
            notes.extend(note);
            let keep: BTreeSet<LayerId> = c.layers.iter().copied().collect();
            let o = Overlay::open_over(&c.dir, &c.name, &keep, &c.layers, c.sectors, c.sector_size, Some(image.as_path()))
                .map_err(|e| format!("the overlay chain {:?} of {} in {}: {e}", c.layers, c.image.display(), c.dir.display()))?;
            // this machine's packages may name layers in that file from now on: the count of the
            // first run's layers no package names reads them too
            if !c.layers.is_empty() || o.active_path().exists() {
                let note = solstice_devices::cow::machines_path(&o.active_path());
                solstice_devices::cow::note_machine(&o.active_path(), machine).map_err(|e| format!("{}: {e}", note.display()))?;
            }
            overlays.push((image.clone(), o, c.generation));
        }
        let mut err = None;
        each(&mut |d| {
            let Some(path) = d.image_path() else { return };
            if err.is_some() {
                return;
            }
            if let Some((_, o, _)) = overlays.iter().find(|(p, _, _)| *p == path) {
                if let Err(e) = d.attach_overlay(o.clone()) {
                    err = Some(format!("{}: {e}", path.display()));
                }
            }
        });
        let attached: Vec<(PathBuf, Overlay)> = overlays.iter().map(|(p, o, _)| (p.clone(), o.clone())).collect();
        let undo = |each: &mut EachDisk| {
            each(&mut |d| {
                if d.image_path().is_some_and(|p| attached.iter().any(|(a, _)| *a == p)) {
                    d.detach_overlay();
                }
            })
        };
        if let Some(e) = err {
            undo(each);
            return Err(e);
        }
        let markers = match super::disk_writes::mark(policy, config, machine, &attached) {
            Ok(m) => m,
            Err(e) => {
                undo(each);
                return Err(e);
            }
        };
        let n = attached.len();
        self.generations = overlays.iter().map(|(_, _, g)| *g).collect();
        self.overlays = attached;
        self.markers = markers;
        self.resumed = Some(from.to_string());
        self.lock_notes = notes;
        Ok(n)
    }

    /// The run ends, its units gone: the overlays' writes discarded, folded into the images or
    /// written as a new machine directory, as `policy` says.  Discarded: the checkpoints stay,
    /// with the layers they and the packages taken stand on.  Folded or written: the images'
    /// generation moved on, so the checkpoints go with their layers once every fold is done.
    /// One line each; `Err` for what is left for the next open of an image to finish.
    pub(crate) fn end_run(&mut self, policy: &DiskWrites, config: &crate::config::ChassisConfig, directory: &Path) -> Vec<Result<String, String>> {
        if self.overlays.is_empty() {
            return Vec::new();
        }
        if *policy == DiskWrites::Discard || self.markers.len() != self.overlays.len() {
            let mut gone = 0;
            for (i, (_, o)) in self.overlays.iter().enumerate() {
                gone += o.release(&self.held(i));
            }
            self.kept = true;
            let mut out = vec![Ok(format!(
                "disk_writes = \"discard\": the writes since the last checkpoint in {} overlay(s) are removed ({gone} layer(s) no checkpoint holds); the DASD images keep what they held at the first checkpoint save",
                self.overlays.len()
            ))];
            if let Some(dir) = self.run_dir.as_ref().filter(|_| !self.table.is_empty()) {
                // the layers are in the overlay files the run wrote: a resumed run's are the
                // first run's, not in this run's directory
                let files: Vec<PathBuf> = self.overlays.iter().map(|(_, o)| o.active_path()).collect();
                let bytes: u64 = files.iter().map(|f| solstice_host::fs::allocated_at(f).unwrap_or(0)).sum();
                let shown: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
                out.push(Ok(format!(
                    "{} checkpoint(s) stay in {}, the overlay layers they stand on in {} ({} MiB on the host): `solstice init DIR --from PACKAGE` resumes one while the DASD images are not written; \
                     to drop them, remove their packages; the layers stay in the overlay files until removed by hand ({})",
                    self.table.len(),
                    dir.join("checkpoints").display(),
                    shown.join(", "),
                    super::unnamed::mib(bytes),
                    super::unnamed::DOC
                )));
            }
            // the checkpoint directories the layers are in: this run's, and (resumed) the
            // first run's, whose overlay files are `CHECKPOINTS/<session>/disks/NAME.qcow2`
            let mut cows: Vec<PathBuf> = self.run_dir.iter().filter_map(|d| d.parent()).map(Path::to_path_buf).collect();
            for (_, o) in &self.overlays {
                let (dir, _) = o.location();
                if let Some(c) = dir.parent().and_then(Path::parent).filter(|c| !cows.iter().any(|x| x == c)) {
                    cows.push(c.to_path_buf());
                }
            }
            for cow in cows {
                out.extend(super::unnamed::warning(&cow, directory).map(Ok));
            }
            return out;
        }
        let out = super::disk_writes::resolve(policy, &self.overlays, &self.markers, config, directory);
        if out.iter().all(Result::is_ok) {
            // the images moved on: no checkpoint of this run can be resumed against them
            let n = self.table.len();
            for c in self.table.values() {
                let _ = std::fs::remove_file(&c.package);
            }
            self.table.clear();
            if n > 0 {
                let mut out = out;
                out.push(Ok(format!("the run's {n} checkpoint(s) are removed: the DASD images they were saved over have been written")));
                return out;
            }
        } else {
            // nothing folded is certain: the packages stay with the overlays and markers
            self.kept = true;
        }
        out
    }
}

impl Drop for Checkpoints {
    fn drop(&mut self) {
        if !self.kept {
            for c in self.table.values() {
                let _ = std::fs::remove_file(&c.package);
            }
        }
        self.overlays.clear();
        if let Some(dir) = &self.run_dir {
            let _ = std::fs::remove_dir(dir.join("checkpoints"));
            let _ = std::fs::remove_dir(dir.join("disks"));
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// The family's commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Save the machine as checkpoint `name`.
    Save { name: String },
    /// Put the machine back as checkpoint `name` saved it.
    Restore { name: String },
    /// A new checkpoint `name` branching from `from` (the current one when `None`), restored.
    Fork { name: String, from: Option<String> },
    List,
    Delete { name: String },
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::Save { .. } => "checkpoint.save",
            Command::Restore { .. } => "checkpoint.restore",
            Command::Fork { .. } => "checkpoint.fork",
            Command::List => "checkpoint.list",
            Command::Delete { .. } => "checkpoint.delete",
        }
    }

    /// Whether the command is answered while the machine runs.
    pub fn answered_running(&self) -> bool {
        matches!(self, Command::List | Command::Delete { .. })
    }
}

/// The refusal of `what` while a failed restore left the machine undefined.
pub(crate) fn broken_refusal(dbg: &DebugController, what: &str) -> DebugError {
    DebugError::new("refused", format!("{what}: {}; restore a checkpoint first", dbg.checkpoints.broken().unwrap_or("the machine's state is undefined")))
}

/// A client lets go of a machine a failed restore left undefined: the run stops rather than
/// run on from it.  Returns whether it did.
pub(crate) fn stop_if_broken(cx: &mut Cx<'_, '_>) -> bool {
    let Some(why) = cx.dbg.checkpoints.broken.clone() else { return false };
    if let (Some(m), Some(sys)) = (cx.m.as_deref_mut(), cx.sys.as_deref_mut()) {
        let text = format!("OPERATOR: the debugger let go of a machine whose state is undefined ({why}) -- stopped");
        sys.request_stop(m, Some(crate::stops::Class::Operator), &text, false);
    }
    true
}

fn bad(what: &str, why: impl Into<String>) -> DebugError {
    DebugError::new("bad-request", format!("{what}: {}", why.into()))
}

fn fault(what: &str, why: impl std::fmt::Display) -> DebugError {
    DebugError::new("fault", format!("{what}: {why}"))
}

/// A checkpoint's name: 1 to 64 of letters, digits, `.`, `_`, `-`, not beginning with `.`.
fn check_name(what: &str, name: &str) -> Result<(), DebugError> {
    let ok = !name.is_empty() && name.len() <= 64 && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(bad(what, format!("{name:?} is not a checkpoint name (1 to 64 of letters, digits, '.', '_', '-')")))
    }
}

/// What `[debug] checkpoints` does to the run's disks under `policy`, said at the boot and at the
/// first save.
pub fn cow_notice(dir: &Path, policy: &DiskWrites) -> String {
    let end = match policy {
        DiskWrites::Discard => "are DISCARDED when the run ends; the DASD images keep what they held at that save".to_string(),
        DiskWrites::Keep => "are FOLDED into the DASD images when the run ends (disk_writes = keep); until then the images keep what they held at that save".to_string(),
        DiskWrites::New(to) => format!(
            "are written as a NEW machine directory {} when the run ends (disk_writes = new); the DASD images keep what they held at that save",
            to.display()
        ),
    };
    format!("[debug] checkpoints {}: from the first checkpoint saved, the guest's disk writes go only to the run's copy-on-write overlays there and {end}", dir.display())
}

/// The checkpoints' directory, or the refusal: there is none without `[debug] checkpoints`.
fn cow_dir(dbg: &DebugController, what: &str) -> Result<PathBuf, DebugError> {
    dbg.options.checkpoint_dir.clone().ok_or_else(|| DebugError::new("refused", format!("{what}: checkpoints need [debug] checkpoints = \"DIR\" in the machine file")))
}

/// Perform `cmd` on the emulation thread.
pub(crate) fn execute(cmd: Command, cx: &mut Cx<'_, '_>) -> Result<Reply, DebugError> {
    let what = cmd.name();
    cow_dir(cx.dbg, what)?;
    if !matches!(cmd, Command::List) {
        cx.dbg.require(DebugAccess::Checkpoint, what)?;
    }
    match cmd {
        Command::List => Ok(Reply::Value(list(&cx.dbg.checkpoints).into())),
        Command::Save { name } => {
            if cx.dbg.checkpoints.broken.is_some() {
                return Err(broken_refusal(cx.dbg, what));
            }
            check_name(what, &name)?;
            if cx.dbg.checkpoints.table.contains_key(&name) {
                return Err(bad(what, format!("checkpoint {name} exists; delete it first, or choose another name")));
            }
            room(cx.dbg, what)?;
            let first = cx.dbg.checkpoints.run_dir.is_none();
            let c = save(cx, &name)?;
            let mut o = Object::new().with("saved", c.to_json(&cx.dbg.checkpoints.overlays)).with("holds", texts(&RESTORED));
            if first {
                // the save that attached the overlays: the disks' writes are the run's from here
                o.set("disk_writes", cow_notice(&cow_dir(cx.dbg, what)?, &cx.dbg.options.disk_writes));
            }
            Ok(Reply::Value(o.into()))
        }
        Command::Restore { name } => {
            let c = lookup(cx.dbg, what, &name)?;
            restore(cx, &c, None)
        }
        Command::Fork { name, from } => {
            check_name(what, &name)?;
            if cx.dbg.checkpoints.table.contains_key(&name) {
                return Err(bad(what, format!("checkpoint {name} exists; choose another name")));
            }
            let Some(from) = from.or_else(|| cx.dbg.checkpoints.current.clone()) else {
                return Err(bad(what, "no checkpoint to fork from: name one"));
            };
            let src = lookup(cx.dbg, what, &from)?;
            room(cx.dbg, what)?;
            parts(cx, what)?;
            if src.ipl != cx.dbg.ipl {
                return Err(other_ipl(what, &src, cx.dbg.ipl));
            }
            let package = fork_package(&src, &name, &from).map_err(|e| fault(what, e))?;
            let fork = Checkpoint { name: name.clone(), parent: Some(from.clone()), fork_of: Some(from.clone()), package, restores: 0, ..src };
            cx.dbg.checkpoints.table.insert(name.clone(), fork.clone());
            cx.say(&format!("checkpoint.fork {name} from {from}"));
            let r = restore(cx, &fork, Some(&from));
            if r.is_err() {
                // a fork that did not restore is not one
                cx.dbg.checkpoints.table.remove(&name);
                let _ = std::fs::remove_file(&fork.package);
            }
            r
        }
        Command::Delete { name } => {
            let c = lookup(cx.dbg, what, &name)?;
            let cps = &mut cx.dbg.checkpoints;
            cps.table.remove(&name);
            let _ = std::fs::remove_file(&c.package);
            if cps.current.as_deref() == Some(name.as_str()) {
                cps.current = None;
            }
            let mut gone = 0;
            for (i, (_, o)) in cps.overlays.iter().enumerate() {
                gone += o.retain(&cps.held(i));
            }
            cx.say(&format!("checkpoint.delete {name}: {gone} overlay layer(s) no checkpoint keeps removed"));
            Ok(Reply::Value(Object::new().with("deleted", name.as_str()).with("layers_removed", gone as u64).into()))
        }
    }
}

/// The refusal of one checkpoint more than [`CHECKPOINTS_MAX`].
fn room(dbg: &DebugController, what: &str) -> Result<(), DebugError> {
    if dbg.checkpoints.table.len() >= CHECKPOINTS_MAX {
        return Err(bad(what, format!("{CHECKPOINTS_MAX} checkpoints are kept at most; delete one first")));
    }
    Ok(())
}

fn lookup(dbg: &DebugController, what: &str, name: &str) -> Result<Checkpoint, DebugError> {
    dbg.checkpoints.table.get(name).cloned().ok_or_else(|| {
        let known = dbg.checkpoints.names();
        bad(what, format!("no checkpoint {name} ({})", if known.is_empty() { "there are none".to_string() } else { format!("there are: {}", known.join(", ")) }))
    })
}

fn other_ipl(what: &str, c: &Checkpoint, ipl: u32) -> DebugError {
    DebugError::new("refused", format!("{what}: checkpoint {} was saved in IPL {}; the machine is in IPL {ipl}", c.name, c.ipl))
}

fn list(cps: &Checkpoints) -> Object {
    let overlays: Vec<Value> = cps
        .overlays
        .iter()
        .map(|(image, o)| {
            let s = o.stats();
            Object::new()
                .with("image", image.display().to_string())
                .with("layers", layers(&s.chain))
                .with("written_since", s.active_sectors)
                .with("kept", Value::Array(s.frozen.iter().map(|(id, n)| Object::new().with("layer", *id).with("sectors", *n).into()).collect()))
                .into()
        })
        .collect();
    Object::new()
        .with("format", FORMAT)
        .with("dir", cps.run_dir.as_ref().map(|d| d.display().to_string()))
        .with("current", cps.current.clone())
        .with("checkpoints", Value::Array(cps.table.values().map(|c| c.to_json(&cps.overlays).into()).collect()))
        .with("overlays", Value::Array(overlays))
}

/// The machine, the system and the controller of `cx`, apart; refused without a machine.
fn parts<'c, 'r>(cx: &'c mut Cx<'_, 'r>, what: &str) -> Result<(&'c mut Machine, &'c mut System<'r>, &'c mut DebugController), DebugError> {
    let none = || DebugError::new("no-processor", format!("{what}: the processor has no power"));
    let m = cx.m.as_deref_mut().ok_or_else(none)?;
    let sys = cx.sys.as_deref_mut().ok_or_else(none)?;
    Ok((m, sys, &mut *cx.dbg))
}

/// The debugger's sites out of the machine while `f` runs (they are the run's host state, not
/// the machine's), armed again after.
fn without_sites<R>(m: &mut Machine, sys: &mut System, dbg: &mut DebugController, f: impl FnOnce(&mut Machine, &mut System) -> R) -> R {
    {
        let mut sites = Sites { m: Some(&mut *m), observers: sys.observers.as_deref_mut(), env: Some(&sys.environment) };
        dbg.breakpoints.disarm_all(&mut sites);
    }
    let r = f(m, sys);
    let mut sites = Sites { m: Some(&mut *m), observers: sys.observers.as_deref_mut(), env: Some(&sys.environment) };
    dbg.breakpoints.rearm_all(&mut sites);
    r
}

/// A read of whole sectors through layers: `(start, raw, base)`, `base` the image under them.
type Through<'a> = dyn FnMut(u64, &mut [u8], &mut dyn FnMut(u64, &mut [u8]) -> std::io::Result<()>) -> std::io::Result<()> + 'a;

/// `buf` filled from the byte `offset` of the image `file` read through layers of sectors of
/// `ss` bytes: `through(start, raw, base)` fills whole sectors from `start`, from its layers and
/// from `base` (the image, zeros past its end) where they hold none.
fn read_layered(ss: u64, file: &mut solstice_devices::dasd::Store, offset: u64, buf: &mut [u8], through: &mut Through) -> std::io::Result<()> {
    let (first, end) = (offset / ss, (offset + buf.len() as u64 + ss - 1) / ss);
    let mut raw = vec![0u8; ((end - first) * ss) as usize];
    through(first, &mut raw, &mut |at, b| file.read_at(at, b))?;
    let skip = (offset - first * ss) as usize;
    buf.copy_from_slice(&raw[skip..skip + buf.len()]);
    Ok(())
}

fn read_overlaid(o: &Overlay, file: &mut solstice_devices::dasd::Store, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
    read_layered(o.shape().1 as u64, file, offset, buf, &mut |start, raw, base| o.read(start, raw, base))
}

/// The image of the chain `c` read as a resume of it stands the disk: its layers over the image,
/// read only.  Refused, as the resume is, when the chain cannot be stood on.
pub(crate) fn chain_view(c: &ChainRef) -> Result<(PathBuf, solstice_media::loadsource::View), String> {
    if let Some(why) = c.refusal() {
        return Err(why);
    }
    let chain = solstice_devices::cow::Chain::open(&c.dir, &c.name, &c.layers, c.sectors, c.sector_size)
        .map_err(|e| format!("the overlay chain {:?} of {} in {}: {e}", c.layers, c.image.display(), c.dir.display()))?;
    let (chain, ss) = (std::cell::RefCell::new(chain), c.sector_size as u64);
    let view: solstice_media::loadsource::View =
        std::rc::Rc::new(move |file, offset, buf| read_layered(ss, file, offset, buf, &mut |start, raw, base| chain.borrow_mut().read(start, raw, base)));
    Ok((c.image.clone(), view))
}

/// A visit of disk units: `each(f)` calls `f` on every unit.
type EachDisk<'a> = dyn FnMut(&mut dyn FnMut(&mut dyn DiskUnit)) + 'a;

/// The first save's overlays: one attached to each image-backed disk unit `each` visits, in
/// `run_dir/disks`, and under `disk_writes` keep or new each image's run marker
/// ([`super::disk_writes::mark`]).  All or none.  Returns how many units were overlaid.
pub(super) fn first_overlays(
    cps: &mut Checkpoints,
    each: &mut EachDisk,
    run_dir: &Path,
    policy: &DiskWrites,
    config: &crate::config::ChassisConfig,
    machine: &Path,
) -> Result<usize, String> {
    let overlays = overlay_units(each, run_dir)?;
    match super::disk_writes::mark(policy, config, machine, &overlays) {
        Ok(markers) => {
            let n = overlays.len();
            // a package names the generation the chain was laid over, not one a write outside
            // the overlay moved it to since
            cps.generations = overlays.iter().map(|(p, _)| solstice_devices::dasd::generation(p)).collect();
            cps.overlays = overlays;
            cps.markers = markers;
            Ok(n)
        }
        Err(e) => {
            // the overlays taken off again: the writes go to the images as before
            let images: Vec<PathBuf> = overlays.iter().map(|(p, _)| p.clone()).collect();
            each(&mut |d| {
                if d.image_path().is_some_and(|p| images.contains(&p)) {
                    d.detach_overlay();
                }
            });
            Err(e)
        }
    }
}

/// An overlay attached to each image-backed unit `each` visits, in `run_dir/disks`.  All or none: a unit refusing its overlay
/// takes the overlays off the units before it again (their files go with them).
fn overlay_units(each: &mut EachDisk, run_dir: &Path) -> Result<Vec<(PathBuf, Overlay)>, String> {
    let disks = run_dir.join("disks");
    let mut made = Vec::new();
    let mut err = None;
    let mut n = 0;
    each(&mut |d| {
        n += 1;
        let Some(path) = d.image_path() else { return };
        if err.is_some() {
            return;
        }
        let g = d.geometry();
        let o = match Overlay::create_over(&disks, &format!("unit{}", n - 1), g.sectors, g.sector_size, Some(&path)) {
            Ok(o) => o,
            Err(e) => {
                err = Some(format!("{}: {e}", disks.display()));
                return;
            }
        };
        match d.attach_overlay(o.clone()) {
            Ok(()) => made.push((path, o)),
            Err(e) => err = Some(format!("{}: {e}", path.display())),
        }
    });
    let Some(err) = err else { return Ok(made) };
    let attached: Vec<PathBuf> = made.iter().map(|(p, _)| p.clone()).collect();
    each(&mut |d| {
        if d.image_path().is_some_and(|p| attached.contains(&p)) {
            d.detach_overlay();
        }
    });
    Err(err)
}

/// A new directory for a run's checkpoints in `dir`, with its `checkpoints`: `<session>`, or
/// `<session>-2`, `-3`, ... when another run's has the name (another machine's, whose session
/// began in the same second).  The run keeps the name it got.
fn make_run_dir(dir: &Path, session: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let mut k = 1;
    loop {
        let run_dir = dir.join(if k == 1 { session.to_string() } else { format!("{session}-{k}") });
        match std::fs::create_dir(&run_dir) {
            Ok(()) => {
                return match std::fs::create_dir(run_dir.join("checkpoints")) {
                    Ok(()) => Ok(run_dir),
                    Err(e) => {
                        let _ = solstice_host::fs::remove_tree(&run_dir);
                        Err(e)
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => k += 1,
            Err(e) => return Err(e),
        }
    }
}

/// The first save's run directory, made new in `dir` ([`make_run_dir`]), and, unless the disks
/// already stand on a resumed package's chains, the overlays of the units `each` visits
/// ([`first_overlays`]): the directory and how many units were overlaid.  A failure removes the
/// directory it made and attaches nothing, so a later save begins again; a directory that was
/// there before is never touched.
pub(super) fn first_run_dir(
    cps: &mut Checkpoints,
    each: &mut EachDisk,
    dir: &Path,
    session: &str,
    policy: &DiskWrites,
    config: &crate::config::ChassisConfig,
    machine: &Path,
) -> Result<(PathBuf, Option<usize>), String> {
    let run_dir = make_run_dir(dir, session).map_err(|e| format!("{}: {e}", dir.join(session).display()))?;
    if !cps.overlays.is_empty() {
        return Ok((run_dir, None));
    }
    match first_overlays(cps, each, &run_dir, policy, config, machine) {
        Ok(n) => Ok((run_dir, Some(n))),
        Err(e) => {
            let _ = solstice_host::fs::remove_tree(&run_dir);
            Err(e)
        }
    }
}

fn save(cx: &mut Cx<'_, '_>, name: &str) -> Result<Checkpoint, DebugError> {
    let what = "checkpoint.save";
    let dir = cow_dir(cx.dbg, what)?;
    let (m, sys, dbg) = parts(cx, what)?;
    if dbg.checkpoints.run_dir.is_none() {
        let session = sys.chassis.session.dir.file_name().map_or_else(|| "run".to_string(), |n| n.to_string_lossy().into_owned());
        if let Some(why) = dbg.options.disk_writes.refusal(Some(&dir)) {
            return Err(DebugError::new("refused", format!("{what}: {why}")));
        }
        let policy = dbg.options.disk_writes.clone();
        let (run_dir, overlaid) =
            first_run_dir(&mut dbg.checkpoints, &mut |f| m.for_each_disk(f), &dir, &session, &policy, &sys.chassis.config, &sys.chassis.session.machine).map_err(|e| fault(what, e))?;
        if let Some(n) = overlaid {
            sys.say(&format!(
                "DEBUG| checkpoints in {}: {} DASD image(s) read only from step {} on, the run's writes in copy-on-write overlays",
                run_dir.display(),
                n,
                retired(m)
            ));
            sys.chassis.session.notice(crate::run::Step(retired(m)), "DEBUG", &cow_notice(&dir, &dbg.options.disk_writes));
        } else {
            // a resumed package's: the disks stand on its chains since the resume
            sys.say(&format!("DEBUG| checkpoints in {}: the {} DASD overlay(s) the resume stood the disks on go on", run_dir.display(), dbg.checkpoints.overlays.len()));
        }
        dbg.checkpoints.run_dir = Some(run_dir);
    }
    let run_dir = dbg.checkpoints.run_dir.clone().unwrap_or_default();
    let chains = dbg.checkpoints.freeze_all().map_err(|e| fault(what, e))?;
    let file = without_sites(m, sys, dbg, |m, sys| sys.machine_state_file(m, solstice_machine_ppcas::cpu::cpu::STATE_VERSION, solstice_bus::bus::STATE_VERSION)).map_err(|e| fault(what, e))?;
    let step = retired(m);
    let panel = PanelCarry::of(sys, m);
    let disks = sys.disk_refs().map_err(|e| fault(what, e))?;
    let mut manifest = crate::snapshot::package_manifest(sys, m, "checkpoint", name, crate::run::Step(step), &file, &disks, &dbg.checkpoints.chain_refs(&chains), Some(&panel));
    let parent = dbg.checkpoints.current.clone();
    manifest.set("checkpoint", record(name, parent.as_deref(), None, dbg.ipl, dbg.checkpoints.resumed.as_deref()));
    let base = run_dir.join("checkpoints").join(name);
    let package = write_checkpoint(&base, name, step, manifest, &file, &sys.chassis.session.machine, &sys.chassis.session.dir).map_err(|e| fault(what, format!("{}: {e}", base.display())))?;
    let c = Checkpoint {
        name: name.to_string(),
        step,
        pc: m.read(Register::Pc),
        ipl: dbg.ipl,
        parent,
        fork_of: None,
        package,
        state_bytes: file.len(),
        chains,
        restores: 0,
        panel,
        taint: dbg.taint_line(),
        audited: dbg.audit.len(),
    };
    let chains: Vec<String> = c.chains.iter().map(|ch| format!("{ch:?}")).collect();
    sys.say(&format!(
        "DEBUG| checkpoint.save {name} at step {} pc {:#x}: {} (state {} bytes), overlay layers {}",
        c.step,
        c.pc,
        c.package.display(),
        c.state_bytes,
        chains.join(" ")
    ));
    dbg.checkpoints.table.insert(name.to_string(), c.clone());
    dbg.checkpoints.current = Some(name.to_string());
    Ok(c)
}

/// The manifest's `checkpoint` record: its name, the checkpoint the run stood on, the one it was
/// forked from, the IPL, the package the run resumed from.
fn record(name: &str, parent: Option<&str>, fork_of: Option<&str>, ipl: u32, resumed: Option<&str>) -> Object {
    Object::new()
        .with("name", name)
        .with("parent", parent.map(str::to_string))
        .with("fork_of", fork_of.map(str::to_string))
        .with("ipl", u64::from(ipl))
        .with("resumed_from", resumed.map(str::to_string))
}

/// A checkpoint's package at `base` + `.tar` (uncompressed: a restore reads it back at once): the
/// warning, `manifest`, the state `file`, the configuration of the machine in `machine` and of
/// its `session`.
fn write_checkpoint(base: &Path, name: &str, step: u64, manifest: Object, file: &solstice_formats::state::File, machine: &Path, session: &Path) -> std::io::Result<PathBuf> {
    let mut members: Vec<(String, Member)> = vec![
        ("manifest.json".to_string(), Member::Bytes(Value::from(manifest).dump_pretty(1).into_bytes())),
        ("machine.state".to_string(), Member::State(file)),
    ];
    members.extend(crate::snapshot::config_members(machine, Some(session), false));
    let names: Vec<String> = members.iter().map(|(n, _)| n.clone()).collect();
    let warning = crate::snapshot::readme(crate::snapshot::Kind::Snapshot, &format!("debugger checkpoint {name}"), Some(crate::run::Step(step)), &names);
    members.insert(0, ("README.txt".to_string(), Member::Bytes(warning.into_bytes())));
    crate::snapshot::write_package(base, &members, false).map(|(p, _)| p)
}

/// The package of checkpoint `src`, written again as fork `name` of `from`: its members, the
/// manifest's `checkpoint` record naming the fork.
fn fork_package(src: &Checkpoint, name: &str, from: &str) -> Result<PathBuf, String> {
    let members = crate::snapshot::read_package(&src.package, &|_| true).map_err(|e| format!("{}: {e}", src.package.display()))?;
    let mut out: Vec<(String, Member)> = Vec::new();
    for (n, data) in members {
        let data = data.unwrap_or_default();
        let data = if n == "manifest.json" {
            let mut v = solstice_formats::json::parse(&String::from_utf8_lossy(&data)).map_err(|e| format!("{}: manifest.json: {e}", src.package.display()))?;
            let resumed = v.get("checkpoint").and_then(|c| c.get("resumed_from")).and_then(Value::as_str).map(str::to_string);
            if let Value::Object(o) = &mut v {
                o.set("reason", name);
                o.set("checkpoint", record(name, Some(from), Some(from), src.ipl, resumed.as_deref()));
            }
            v.dump_pretty(1).into_bytes()
        } else {
            data
        };
        out.push((n, Member::Bytes(data)));
    }
    let base = src.package.with_file_name(name);
    crate::snapshot::write_package(&base, &out, false).map(|(p, _)| p).map_err(|e| format!("{}: {e}", base.display()))
}

/// The state a checkpoint's package holds.
fn package_state(package: &Path) -> Result<Vec<u8>, String> {
    let members = crate::snapshot::read_package(package, &|n| n == "machine.state").map_err(|e| format!("{}: {e}", package.display()))?;
    members.into_iter().find(|(n, _)| n == "machine.state").and_then(|(_, d)| d).ok_or_else(|| format!("{}: no machine.state", package.display()))
}

/// Put the machine back as `c` saved it; the reply says what was restored and what kept.
fn restore(cx: &mut Cx<'_, '_>, c: &Checkpoint, forked_from: Option<&str>) -> Result<Reply, DebugError> {
    let what = if forked_from.is_some() { "checkpoint.fork" } else { "checkpoint.restore" };
    let (m, sys, dbg) = parts(cx, what)?;
    if c.ipl != dbg.ipl {
        return Err(other_ipl(what, c, dbg.ipl));
    }
    let bytes = package_state(&c.package).map_err(|e| fault(what, e))?;
    let parsed = solstice_formats::state::Parsed::parse(&bytes).map_err(|e| fault(what, e))?;
    let from_step = retired(m);
    // from here a failure leaves the machine half restored: nothing runs until a restore succeeds
    dbg.checkpoints.broken = Some(format!("{what} {} failed partway", c.name));
    for ((image, o), chain) in dbg.checkpoints.overlays.iter().zip(&c.chains) {
        if let Err(e) = o.restore(chain) {
            let why = format!("checkpoint {}: the overlay of {}: {e} -- the machine's state is undefined; restore a checkpoint before running on", c.name, image.display());
            sys.say(&format!("DEBUG| {what} FAILED: {why}"));
            dbg.checkpoints.broken = Some(why.clone());
            return Err(fault(what, why));
        }
    }
    let loaded = without_sites(m, sys, dbg, |m, sys| {
        let r = sys.load_machine_state(m, &parsed);
        if r.is_ok() {
            // what a resume in a new process does after its load, the same sequence
            sys.after_load(m, Some(&c.panel));
            sys.after_restore(m);
        }
        r
    });
    if let Err(e) = loaded {
        let why = format!("checkpoint {}: {e} -- the machine's state is undefined; restore a checkpoint before running on", c.name);
        sys.say(&format!("DEBUG| {what} FAILED: {why}"));
        sys.event("DEBUG", &format!("{what} {} FAILED: the machine's state is undefined; nothing runs until a restore succeeds", c.name));
        dbg.checkpoints.broken = Some(why.clone());
        return Err(fault(what, why));
    }
    dbg.checkpoints.broken = None;
    if let Some(cp) = dbg.checkpoints.table.get_mut(&c.name) {
        cp.restores += 1;
    }
    dbg.checkpoints.current = Some(c.name.clone());
    // object and symbol targets resolved again in the restored machine; patches checked, those
    // made with `reapply` written again
    cx.rearm_breakpoints();
    let reapplied = super::mutation::on_restore(cx, &c.name);
    super::screen::on_restore(cx);
    let (m, sys, dbg) = parts(cx, what)?;
    let rec = stop_record(m, sys, dbg, PauseReason::Condition(format!("checkpoint {} restored", c.name)));
    sys.say(&format!(
        "DEBUG| {what} {}{}: from step {from_step} back to step {} pc {:#x}; restored: the machine's state and its DASD overlays; kept: breakpoints, symbols, debugger configuration",
        c.name,
        forked_from.map_or(String::new(), |f| format!(" (from {f})")),
        rec.step,
        rec.pc
    ));
    // the logs' marker: the steps after it repeat steps already logged
    sys.event(
        "DEBUG",
        &format!(
            "CHECKPOINT RESTORED: {}{} -- the machine stands at step {} again (it was at step {from_step}); the events after this one repeat steps",
            c.name,
            forked_from.map_or(String::new(), |f| format!(" (a fork of {f})")),
            rec.step
        ),
    );
    if let Some(t) = &c.taint {
        sys.say(&format!("DEBUG| {what} {}: the checkpoint was made from a tainted state ({t})", c.name));
    }
    if !reapplied.is_empty() {
        sys.say(&format!("DEBUG| {what} {}: patches reapplied: {}", c.name, reapplied.join(", ")));
    }
    sys.say(&format!("DEBUG| {}", pause_line(&rec)));
    dbg.paused(rec.clone());
    let current = dbg.checkpoints.table.get(&c.name).unwrap_or(c).to_json(&dbg.checkpoints.overlays);
    let mut o = Object::new()
        .with("restored", texts(&RESTORED))
        .with("kept", texts(&KEPT))
        .with("checkpoint", current)
        .with("breakpoints", dbg.breakpoints.table.len() as u64)
        .with("patches_reapplied", Value::Array(reapplied.iter().map(|n| Value::from(n.as_str())).collect()))
        .with("checkpoint_tainted", c.taint.is_some())
        .with("run_tainted", dbg.taint_line())
        .with("stop", rec.to_json());
    if let Some(f) = forked_from {
        o.set("forked_from", f);
    }
    Ok(Reply::Value(o.into()))
}

#[cfg(test)]
#[path = "checkpoint_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "checkpoint_live.rs"]
mod live;

#[cfg(test)]
#[path = "resume_tests.rs"]
mod resume;
