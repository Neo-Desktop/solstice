//! Copy-on-write overlays for a disk unit's image: the debugger's checkpoints.
//!
//! Once an [`Overlay`] is attached to an image-backed unit, the image is never written again:
//! every write lands in the overlay, a qcow2 file of the unit's size ([`crate::qcow2`]) whose
//! backing file is the image.  A read takes what the overlay holds and, where it holds nothing,
//! the image under it; a write of part of a cluster the overlay does not hold copies the rest of
//! that cluster up from the image first.
//!
//! The overlay's **active state** is its file's active table.  [`Overlay::freeze`] saves it in
//! the file's snapshot table: a **layer**, numbered by its snapshot id, which a checkpoint keeps
//! as its **chain** (the one layer it stands on).  [`Overlay::restore`] discards the active
//! state and stands on a layer a checkpoint kept, so a checkpoint can be gone back to any number
//! of times, and the layers share every cluster they have in common (their counts say so).
//! [`Overlay::retain`] deletes the layers no checkpoint keeps any more.  The overlay's file is
//! removed when the last handle to it goes, unless it was told to keep it
//! ([`Overlay::set_persist`]): then it stays for a later process ([`Chain::open`],
//! [`Overlay::open`], [`crate::fold`]), which may add layers of its own to it.
//!
//! The file is `NAME.qcow2` in the overlay's directory, held while an overlay is open on it by
//! a lock file beside it (`NAME.qcow2.lock`, naming the process, as a DASD image's is: one a
//! process that ended left is taken over), and `qemu-img` reads it: `qemu-img snapshot -l` lists its
//! layers, `qemu-img convert` writes the disk it shows over its image.
//!
//! A run that resumed a checkpoint over the file names its machine in a note beside it
//! (`NAME.qcow2.machines`, [`note_machine`]): its packages may name the file's layers too.  No
//! run removes a layer it borrowed; [`unnamed_layers`] counts the layers no package names any
//! more, for the debugger's warning (removing them is the user's).  A file the debugger made is
//! marked as an overlay (`NAME.qcow2.overlay`, [`read_mark`]): only a marked file is repaired as
//! it opens, and the mark keeps the highest layer id the file gave, staying when the file goes,
//! so no id is given twice at one path.
//!
//! A handle is cheap to clone: the unit holds one, the debugger the other, so the overlay
//! outlives one IPL's units and is attached to the next IPL's.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use crate::dasd::LockGuard;
use crate::qcow2::{zeros, Qcow2};

/// A layer's number: its snapshot id in the overlay's file, unique within it.
pub type LayerId = u64;

/// The overlay file of overlay `name` in `dir`.
pub fn overlay_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.qcow2"))
}

/// Whether `dir` holds overlay `name` as an earlier engine wrote it: a layer file and its
/// sector map per layer (`NAME.ID.cow`, `NAME.ID.map`), which this engine does not read.
pub fn earlier_layers(dir: &Path, name: &str) -> bool {
    let prefix = format!("{name}.");
    fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let f = e.file_name().to_string_lossy().into_owned();
        f.strip_prefix(&prefix).is_some_and(|rest| rest.ends_with(".cow") || rest.ends_with(".map"))
    })
}

/// Why the layers `ids` of overlay `name` in `dir` cannot be stood on, or `None` when they all
/// are there.  No layer (a chain over the image itself) needs no file.
pub fn missing_layers(dir: &Path, name: &str, ids: &[LayerId]) -> Option<String> {
    let path = overlay_path(dir, name);
    if !path.is_file() {
        if earlier_layers(dir, name) {
            return Some(format!(
                "the overlay {name} in {} is an earlier engine's (layer and map files), which this engine does not read",
                dir.display()
            ));
        }
        if ids.is_empty() {
            return None;
        }
        return Some(format!("the overlay {} is gone (a checkpoint's layers go with its run's directory, or with a fold)", path.display()));
    }
    let q = match Qcow2::open(&path, false) {
        Ok(q) => q,
        Err(e) => return Some(format!("the overlay {}: {e}", path.display())),
    };
    ids.iter()
        .find(|id| q.find(&id.to_string()).is_none())
        .map(|id| format!("the overlay {}: its layer {id} is gone (its checkpoint was deleted; no other layer takes its id)", path.display()))
}

/// The note beside the overlay's file `path` (`NAME.qcow2.machines`) naming, one per line, the
/// machine directories that resumed a checkpoint over it: their packages may name its layers
/// too, wherever their checkpoints are.  It goes with the file.
pub fn machines_path(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_os_string();
    p.push(".machines");
    PathBuf::from(p)
}

/// The machine directories the note beside the overlay's file `path` names.
pub fn noted_machines(path: &Path) -> Vec<PathBuf> {
    fs::read_to_string(machines_path(path)).unwrap_or_default().lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect()
}

/// `machine` named in the note beside the overlay's file `path` (once).
pub fn note_machine(path: &Path, machine: &Path) -> io::Result<()> {
    let machine = crate::fold::absolute(machine);
    let mut all = noted_machines(path);
    if all.contains(&machine) {
        return Ok(());
    }
    all.push(machine);
    let text: String = all.iter().map(|m| format!("{}\n", m.display())).collect();
    write_whole(&machines_path(path), text.as_bytes())
}

/// The mark beside the overlay's file `path` (`NAME.qcow2.overlay`): the file is one the
/// debugger made for an overlay ([`Overlay::create`]), so one a run left mid-update is repaired
/// as it opens.  A qcow2 file without one -- a DASD image, an image imported from elsewhere, an
/// overlay made before overlays were marked -- never is.  A sidecar, not a header extension: no
/// `qemu-img` command reads or rewrites it, and it is read without opening the file.
pub fn mark_path(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_os_string();
    p.push(".overlay");
    PathBuf::from(p)
}

/// The mark's format, its `solstice_overlay` key.
pub const MARK_FORMAT: i64 = 1;

/// What the mark beside an overlay's file says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The highest layer id the file ever gave.  A new layer takes the next one above it and
    /// above every layer the file holds, so an id a removed layer had is never given again: a
    /// package that names it is refused, never stood on another layer.  The mark outlives the
    /// file ([`remove_files`], the last handle of an overlay not kept), so a file made again at
    /// its path goes on above it.
    pub high_water: LayerId,
}

impl Mark {
    fn text(&self) -> String {
        let o = solstice_formats::json::Object::new()
            .with("solstice_overlay", MARK_FORMAT)
            .with("high_water", self.high_water);
        solstice_formats::json::Value::from(o).dump_pretty(1) + "\n"
    }

    fn parse(text: &str) -> Result<Mark, String> {
        let v = solstice_formats::json::parse(text).map_err(|e| e.to_string())?;
        if v.get("solstice_overlay").and_then(|f| f.as_i64()) != Some(MARK_FORMAT) {
            return Err(format!("not a format {MARK_FORMAT} overlay mark"));
        }
        let high_water = match v.get("high_water") {
            None => 0,
            Some(n) => n.as_i64().filter(|n| *n >= 0).ok_or("high_water is not a layer id")? as LayerId,
        };
        Ok(Mark { high_water })
    }
}

/// The mark beside the overlay's file `path`, or `None` when there is none.  One that cannot be
/// read is an error: what it says cannot be known.
pub fn read_mark(path: &Path) -> io::Result<Option<Mark>> {
    let p = mark_path(path);
    match fs::read_to_string(&p) {
        Ok(text) => Mark::parse(&text).map(Some).map_err(|why| io::Error::new(ErrorKind::InvalidData, format!("{}: {why}", p.display()))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io::Error::new(e.kind(), format!("{}: {e}", p.display()))),
    }
}

/// The mark `m` written beside the overlay's file `path`: a temporary file renamed over it.
fn write_mark(path: &Path, m: &Mark) -> io::Result<()> {
    let p = mark_path(path);
    let mut tmp = p.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let r = fs::write(&tmp, m.text()).and_then(|_| fs::rename(&tmp, &p));
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

/// The overlay's file `path` removed, and its note of machines with it.  Its mark stays when the
/// file gave a layer id (`high`, the highest it gave, or its mark's): a tombstone keeping the
/// highest, so a file made again at the path gives ids above it ([`Overlay::create_over`]) and
/// a package naming a layer the file had is refused, never stood on a new one.  A file that gave
/// none takes its mark with it.
fn remove_with_sidecars(path: &Path, high: LayerId) -> io::Result<()> {
    let marked = read_mark(path).ok().flatten().map_or(0, |m| m.high_water);
    if high > marked {
        write_mark(path, &Mark { high_water: high })?;
    }
    fs::remove_file(path)?;
    let _ = fs::remove_file(machines_path(path));
    if high.max(marked) == 0 {
        let _ = fs::remove_file(mark_path(path));
    }
    Ok(())
}

/// Write `bytes` to `path` whole or not at all, across a host crash too
/// ([`solstice_host::fs::write_whole`]).
pub fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    solstice_host::fs::write_whole(path, bytes)
}

/// The directory holding `path` synced ([`solstice_host::fs::sync_parent`]).
pub fn sync_parent(path: &Path) -> io::Result<()> {
    solstice_host::fs::sync_parent(path)
}

/// The overlay file opened to write, its lock taken: refused at once while another run (or
/// another overlay of this process) holds it.  Returns the file, its lock, and a line for each
/// thing the open did that the trace must say: a STALE lock taken over, a dirty file repaired.
///
/// An overlay a run left mid-update (dirty: killed while it wrote its tables), or one a host
/// crash left counting clusters short under a clean header, is repaired here,
/// its refcounts rebuilt from its tables ([`Qcow2::repair_to_write`]): its active state is discarded on
/// every open anyway, and its layers are what its tables say.  Only a file marked as the
/// debugger's is ([`read_mark`]); an unmarked one is refused with the choices it leaves, as a
/// DASD image is (a DASD image is never repaired without being asked).
fn open_locked(path: &Path) -> io::Result<(Qcow2, LockGuard, Vec<String>)> {
    let (mut lock, note) = take_lock(path)?;
    let held = lock.hold_file(path)?;
    let mut notes: Vec<String> = note.into_iter().chain(held).collect();
    // opened once, writing nothing until the refusals have passed: a file refused to write is
    // never written, and the file written is the one read
    let mut q = Qcow2::open_file(path, fs::OpenOptions::new().read(true).write(true).open(path)?, true)?;
    // a clean header is not taken at its word: a host crash leaves counts short under one
    let short = if q.is_dirty() { None } else { q.counted_short()? };
    if !q.is_dirty() && short.is_none() {
        q.open_to_write()?;
        return Ok((q, lock, notes));
    }
    let p = path.display();
    let left = match short {
        Some(s) => format!("is not marked dirty, but its refcounts do not cover its tables ({}), as a host crash or a power loss leaves it", s.line()),
        None => "was left mid-update (marked dirty: a run stopped while it wrote the overlay's tables, or a change to them failed part way)".to_string(),
    };
    if read_mark(path)?.is_none() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "the overlay {p} {left}, so its refcounts may count clusters nothing uses, or count some short; it is not marked as an overlay the debugger made ({} is not there), so it is not repaired on open, nor opened to write until it is whole. Choose one: `solstice dasd repair {p}` rebuilds its refcounts from its tables (`--dry-run` says what it would change); `qemu-img check -r all {p}` does the same; or resume a checkpoint of another run",
                mark_path(path).display()
            ),
        ));
    }
    let r = q
        .repair_to_write()
        .and_then(|r| q.sync().map(|_| r))
        .map_err(|e| io::Error::new(e.kind(), format!("the overlay {p} {left}, and its repair failed: {e}")))?;
    notes.push(format!("the overlay {p} {left}: repaired on open, {}", r.line(false)));
    Ok((q, lock, notes))
}

/// The lock file of the overlay's file `path`, as a DASD image's ([`crate::dasd`]): refused while
/// a running process holds it, one a process that ended left taken over (the note says so).
fn take_lock(path: &Path) -> io::Result<(LockGuard, Option<String>)> {
    crate::dasd::take_lock_file(
        path,
        "the overlay",
        "another run holds this checkpoint's overlay: wait for that run to end, or resume another checkpoint",
    )
}

/// The highest layer id the overlay's file `q` holds (0: none).
fn highest(q: &Qcow2) -> LayerId {
    q.snapshots().iter().filter_map(|s| s.id.parse::<LayerId>().ok()).max().unwrap_or(0)
}

/// The overlays open in this process, by their file: what is done to one of their files here
/// goes through the open overlay, never a second handle on its file.
static LIVE: Mutex<Vec<(PathBuf, Weak<Mutex<Inner>>)>> = Mutex::new(Vec::new());

/// The directories this process made for overlays' files ([`Overlay::create_over`]): one an
/// overlay's file leaves empty as it goes is removed, so a run leaves no empty directory behind.
static MADE: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// `dir` and the directories above it that do not exist, made; the ones made are noted.
fn make_dirs(dir: &Path) -> io::Result<()> {
    let missing: Vec<PathBuf> = dir.ancestors().filter(|d| !d.as_os_str().is_empty() && !d.exists()).map(Path::to_path_buf).collect();
    fs::create_dir_all(dir)?;
    MADE.lock().unwrap_or_else(|e| e.into_inner()).extend(missing);
    Ok(())
}

/// The directories this process made at and above `dir` removed, deepest first, while each is
/// empty.
fn remove_made_dirs(dir: &Path) {
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    for d in dir.ancestors() {
        if !made.contains(d) || fs::remove_dir(d).is_err() {
            break;
        }
        made.remove(d);
    }
}

/// The overlay open in this process on the file `path`, if one is.
fn live(path: &Path) -> Option<Arc<Mutex<Inner>>> {
    let mut l = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    l.retain(|(_, w)| w.strong_count() > 0);
    l.iter().find(|(p, _)| p == path).and_then(|(_, w)| w.upgrade())
}

/// The active state a process that ended left in overlay `name` in `dir`, discarded: its writes
/// are not any checkpoint's.  Only the holder of the image's lock may call it (no other process
/// writes that overlay then).  Returns whether there was any, and the lines of what its open
/// did: a STALE lock taken over, a dirty file repaired.
pub fn clear_active(dir: &Path, name: &str) -> io::Result<(bool, Vec<String>)> {
    let path = overlay_path(dir, name);
    if !path.exists() {
        return Ok((false, Vec::new()));
    }
    let (mut q, _lock, note) = open_locked(&path)?;
    let held = q.own_bytes()? > 0;
    if held {
        let size = q.size();
        q.reset(size)?;
    }
    Ok((held, note))
}

/// Overlay `name` in `dir` removed but the layers `keep` names (another run's, borrowed): the
/// file, when it keeps none, and the directory too when that leaves it empty; else the other
/// layers and the active state.  Returns how many layers (and files) went.  An overlay this
/// process has open on the file has them removed through it.
pub fn remove_files(dir: &Path, name: &str, keep: &[LayerId]) -> usize {
    let path = overlay_path(dir, name);
    if !path.exists() {
        return 0;
    }
    if let Some(o) = live(&path) {
        let mut i = o.lock().unwrap_or_else(|e| e.into_inner());
        if keep.is_empty() {
            // the file goes as the overlay does
            i.persist = false;
            i.borrowed.clear();
            return 1;
        }
        let other: Vec<LayerId> = i.q().snapshots().iter().filter_map(|s| s.id.parse::<LayerId>().ok()).filter(|id| !keep.contains(id)).collect();
        let gone = other.into_iter().filter(|id| i.delete(*id)).count();
        let bytes = i.bytes();
        let _ = i.q().reset(bytes);
        return gone;
    }
    if keep.is_empty() {
        let high = Qcow2::open(&path, false).map_or(0, |q| highest(&q));
        let gone = usize::from(remove_with_sidecars(&path, high).is_ok());
        let _ = fs::remove_dir(dir);
        return gone;
    }
    let Ok((mut q, _lock, _)) = open_locked(&path) else { return 0 };
    let mut gone = 0;
    for s in q.snapshots() {
        if s.id.parse::<LayerId>().is_ok_and(|id| !keep.contains(&id)) && q.snapshot_delete(&s.id).is_ok() {
            gone += 1;
        }
    }
    let size = q.size();
    let _ = q.reset(size);
    gone
}

/// The layers of an overlay's file that no checkpoint (no package) names any more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unnamed {
    /// The overlay's file.
    pub path: PathBuf,
    /// Its layers no package names.
    pub layers: Vec<LayerId>,
    /// The bytes of the clusters only the unnamed layers hold: what removing them releases.
    pub bytes: u64,
}

/// The layers of the overlay's file `path` that `named` does not name, read without its lock
/// (a run may hold it: the answer is then as of now).
pub fn unnamed_layers(path: &Path, named: &BTreeSet<LayerId>) -> io::Result<Unnamed> {
    let mut q = Qcow2::open(path, false)?;
    let (mut layers, mut ids) = (Vec::new(), Vec::new());
    for s in q.snapshots() {
        // a snapshot whose id is no number is not a layer this engine made: never counted
        if let Some(id) = s.id.parse::<LayerId>().ok().filter(|id| !named.contains(id)) {
            layers.push(id);
            ids.push(s.id);
        }
    }
    let bytes = if ids.is_empty() { 0 } else { q.pinned_by(&ids)? };
    Ok(Unnamed { path: path.to_path_buf(), layers, bytes })
}

#[cfg(test)]
thread_local! {
    /// The next freeze on this thread fails before it saves anything (the tests' failure
    /// injection).
    static FAIL_FREEZE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What an overlay holds, for a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayStats {
    /// The layer the active state stands on (none: the image).
    pub chain: Vec<LayerId>,
    /// Sectors' worth of clusters the active state holds of its own (written since the layer
    /// it stands on).
    pub active_sectors: u64,
    /// Every layer kept, and the sectors' worth of clusters each holds.
    pub frozen: Vec<(LayerId, u64)>,
}

#[derive(Debug)]
struct Inner {
    dir: PathBuf,
    name: String,
    sectors: u64,
    sector_size: usize,
    /// The file (`None` once it is closed, as the last handle goes).
    q: Option<Qcow2>,
    /// The file's lock, released (after the file is closed) as the last handle goes.
    lock: Option<LockGuard>,
    /// What opening it did that the trace must say: a STALE lock taken over (whose it was), a
    /// dirty file repaired (what changed).
    notes: Vec<String>,
    /// The file's mark ([`read_mark`]): none on a file made before overlays were marked.
    mark: Option<Mark>,
    /// The highest layer id the file gave: its mark's, or the highest layer it holds.
    high: LayerId,
    /// The layers this overlay may stand on: its own and the borrowed ones.
    kept: BTreeSet<LayerId>,
    chain: Vec<LayerId>,
    /// Written since the last freeze or restore.
    dirty: bool,
    /// The layers another process left ([`Overlay::open`]): another run's checkpoints hold
    /// them, so this overlay never deletes them.
    borrowed: BTreeSet<LayerId>,
    /// The file stays when the last handle goes.
    persist: bool,
}

impl Inner {
    fn q(&mut self) -> &mut Qcow2 {
        self.q.as_mut().expect("the overlay's file is open while a handle is")
    }

    fn path(&self) -> PathBuf {
        overlay_path(&self.dir, &self.name)
    }

    fn bytes(&self) -> u64 {
        self.sectors * self.sector_size as u64
    }

    #[allow(clippy::manual_div_ceil)] // div_ceil (Rust 1.73) is past the 1.71 floor
    fn sectors_of(&self, bytes: u64) -> u64 {
        let ss = self.sector_size as u64;
        (bytes + ss - 1) / ss
    }

    /// Layer `id` deleted from the file.
    fn delete(&mut self, id: LayerId) -> bool {
        let ok = self.q().snapshot_delete(&id.to_string()).is_ok();
        if ok {
            self.kept.remove(&id);
        }
        ok
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if !self.persist && !self.borrowed.is_empty() {
            // the file holds another run's layers: only this overlay's own go, and its writes
            let own: Vec<LayerId> = self.kept.difference(&self.borrowed).copied().collect();
            for id in own {
                self.delete(id);
            }
            let bytes = self.bytes();
            let _ = self.q().reset(bytes);
            return;
        }
        drop(self.q.take());
        if !self.persist {
            let _ = remove_with_sidecars(&self.path(), self.high);
            drop(self.lock.take());
            remove_made_dirs(&self.dir);
        }
    }
}

/// A disk unit's copy-on-write overlay (a shared handle).
#[derive(Debug, Clone)]
pub struct Overlay(Arc<Mutex<Inner>>);

impl Overlay {
    /// An overlay with no layer, its file in `dir` named after `name`, for a unit of `sectors`
    /// sectors of `sector_size` bytes.  A file already there is refused, never replaced (it may
    /// be another overlay's).
    pub fn create(dir: &Path, name: &str, sectors: u64, sector_size: usize) -> io::Result<Overlay> {
        Overlay::create_over(dir, name, sectors, sector_size, None)
    }

    /// [`Overlay::create`], the file naming `image` as its backing file, made absolute (for
    /// `qemu-img`; the overlay reads the image through its unit).  The mark a file removed from
    /// the path left keeps the highest id that file gave: the new file's ids go on above it.
    pub fn create_over(dir: &Path, name: &str, sectors: u64, sector_size: usize, image: Option<&Path>) -> io::Result<Overlay> {
        make_dirs(dir)?;
        let path = overlay_path(dir, name);
        // absolute: the file is read from wherever qemu-img runs, not where the run did
        let backing = image.map(|p| crate::fold::absolute(p).display().to_string());
        let mut lock = take_lock(&path)?;
        // the ids a file removed from the path gave are never given again
        let high_water = read_mark(&path)?.map_or(0, |m| m.high_water);
        let q = Qcow2::create(&path, sectors * sector_size as u64, solstice_formats::qcow2::CLUSTER_BITS, backing.as_deref())?;
        let held = lock.0.hold_file(&path)?;
        // the file marked the debugger's: only a marked file is repaired as it opens
        let mark = Mark { high_water };
        let marked = write_mark(&path, &mark).map(|_| mark);
        let mark = match marked {
            Ok(m) => m,
            Err(e) => {
                drop(q);
                let _ = remove_with_sidecars(&path, 0);
                return Err(io::Error::new(e.kind(), format!("{}: {e}", mark_path(&path).display())));
            }
        };
        Ok(Overlay::of(dir, name, sectors, sector_size, (q, lock.0, lock.1.into_iter().chain(held).collect()), Some(mark), BTreeSet::new(), Vec::new()))
    }

    #[allow(clippy::too_many_arguments)]
    fn of(dir: &Path, name: &str, sectors: u64, sector_size: usize, (q, lock, notes): (Qcow2, LockGuard, Vec<String>), mark: Option<Mark>, borrowed: BTreeSet<LayerId>, chain: Vec<LayerId>) -> Overlay {
        let high = mark.as_ref().map_or(0, |m| m.high_water).max(highest(&q));
        let o = Arc::new(Mutex::new(Inner {
            dir: dir.to_path_buf(),
            name: name.to_string(),
            sectors,
            sector_size,
            q: Some(q),
            lock: Some(lock),
            notes,
            mark,
            high,
            kept: borrowed.clone(),
            chain,
            dirty: false,
            borrowed,
            persist: false,
        }));
        let mut l = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        l.retain(|(_, w)| w.strong_count() > 0);
        l.push((overlay_path(dir, name), Arc::downgrade(&o)));
        Overlay(o)
    }

    /// What opening it did that the trace must say: a STALE lock taken over (whose it was), a
    /// dirty file repaired (what changed).
    pub fn open_notes(&self) -> Vec<String> {
        self.lock().notes.clone()
    }

    /// The overlay a process left in `dir` under `name` ([`Overlay::set_persist`]), opened in
    /// this one: the layers `keep` names, which must be there, standing on `chain` (whose layer
    /// must be among them).  Every layer the file holds is borrowed (another run's checkpoints
    /// stand on them): this overlay never deletes one.  The active state that process left is
    /// discarded.  Refused while another run has the file open.  With no layer to keep and no
    /// file left (a chain over the image itself, its run's overlay gone), a new overlay.
    pub fn open(dir: &Path, name: &str, keep: &BTreeSet<LayerId>, chain: &[LayerId], sectors: u64, sector_size: usize) -> io::Result<Overlay> {
        Overlay::open_over(dir, name, keep, chain, sectors, sector_size, None)
    }

    /// [`Overlay::open`], a new overlay's file naming `image` as its backing file.
    pub fn open_over(dir: &Path, name: &str, keep: &BTreeSet<LayerId>, chain: &[LayerId], sectors: u64, sector_size: usize, image: Option<&Path>) -> io::Result<Overlay> {
        if let Some(gone) = chain.iter().find(|id| !keep.contains(id)) {
            return Err(io::Error::new(ErrorKind::InvalidInput, format!("chain layer {gone} is not among the layers to open")));
        }
        let path = overlay_path(dir, name);
        if !path.exists() && earlier_layers(dir, name) {
            return Err(io::Error::new(ErrorKind::Unsupported, missing_layers(dir, name, &[]).unwrap_or_default()));
        }
        if !path.exists() && keep.is_empty() {
            return Overlay::create_over(dir, name, sectors, sector_size, image);
        }
        let (mut q, lock, note) = open_locked(&path)?;
        if q.size() != sectors * sector_size as u64 {
            return Err(io::Error::new(ErrorKind::InvalidData, format!("the overlay {} is {} bytes, the unit {}", path.display(), q.size(), sectors * sector_size as u64)));
        }
        if let Some(id) = keep.iter().find(|id| q.find(&id.to_string()).is_none()) {
            return Err(io::Error::new(ErrorKind::NotFound, format!("the overlay {}: its layer {id} is gone", path.display())));
        }
        match chain.last() {
            Some(id) => q.apply(&id.to_string())?,
            None => q.reset(sectors * sector_size as u64)?,
        }
        // every layer the file holds is another run's checkpoint's, not only the chain's
        let mut borrowed = keep.clone();
        borrowed.extend(q.snapshots().iter().filter_map(|s| s.id.parse::<LayerId>().ok()));
        let mark = read_mark(&path)?;
        Ok(Overlay::of(dir, name, sectors, sector_size, (q, lock, note), mark, borrowed, chain.to_vec()))
    }

    /// On: the overlay's file stays when the last handle goes (a later process opens it, or
    /// folds it into the image).  Off (the default): it goes with it.
    pub fn set_persist(&self, on: bool) {
        self.lock().persist = on;
    }

    /// Where the overlay's file is: its directory and the name it begins with.
    pub fn location(&self) -> (PathBuf, String) {
        let i = self.lock();
        (i.dir.clone(), i.name.clone())
    }

    /// The layers another run left that this overlay never deletes ([`Overlay::open`]).
    pub fn borrowed(&self) -> Vec<LayerId> {
        self.lock().borrowed.iter().copied().collect()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The unit's size: sectors, and bytes per sector.
    pub fn shape(&self) -> (u64, usize) {
        let i = self.lock();
        (i.sectors, i.sector_size)
    }

    /// Fill `raw` (whole interleaved sectors from `start`) from the overlay, and from `base`
    /// (`base(offset, buf)`, the image) where it holds nothing.
    pub fn read(&self, start: u64, raw: &mut [u8], base: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>) -> io::Result<()> {
        let mut i = self.lock();
        let off = start * i.sector_size as u64;
        i.q().read(off, raw, base)
    }

    fn check_range(i: &Inner, start: u64, count: u64) -> io::Result<()> {
        if start + count > i.sectors {
            return Err(io::Error::new(ErrorKind::InvalidInput, format!("overlay write at {start:#x}+{count:#x} is past the unit's {:#x} sectors", i.sectors)));
        }
        Ok(())
    }

    /// Write `raw` (whole interleaved sectors from `start`) into the overlay; `base` is the
    /// image under it, which a cluster written in part is copied up from.  Zeros over what
    /// reads as zeros cost nothing.
    pub fn write(&self, start: u64, raw: &[u8], base: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>) -> io::Result<()> {
        let mut i = self.lock();
        let count = (raw.len() / i.sector_size) as u64;
        Overlay::check_range(&i, start, count)?;
        let off = start * i.sector_size as u64;
        i.dirty = true;
        i.q().write(off, raw, base)
    }

    /// Set `count` sectors from `start` to `byte`, in the overlay (`base` as for a write).
    pub fn fill(&self, start: u64, count: u64, byte: u8, base: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>) -> io::Result<()> {
        let mut i = self.lock();
        let ss = i.sector_size as u64;
        let end = (start + count).min(i.sectors);
        i.dirty = true;
        if byte == 0 {
            return i.q().write_zeroes(start * ss, (end - start) * ss, base);
        }
        const RUN: u64 = 1 << 20;
        let run = vec![byte; RUN.min((end - start) * ss).max(1) as usize];
        let (mut off, stop) = (start * ss, end * ss);
        while off < stop {
            let n = (stop - off).min(run.len() as u64) as usize;
            i.q().write(off, &run[..n], base)?;
            off += n as u64;
        }
        Ok(())
    }

    /// The active state saved as a layer (when it was written since the last freeze or
    /// restore), and the overlay standing on it.  Returns the chain, for a checkpoint to keep.
    pub fn freeze(&self) -> io::Result<Vec<LayerId>> {
        let mut i = self.lock();
        if !i.dirty {
            return Ok(i.chain.clone());
        }
        #[cfg(test)]
        if FAIL_FREEZE.with(|f| f.replace(false)) {
            return Err(io::Error::new(ErrorKind::Other, "freeze failed (test)"));
        }
        // never an id a layer had before: the mark keeps the highest given, past the process
        let next = i.high.max(highest(i.q())) + 1;
        if i.mark.is_some() {
            let m = Mark { high_water: next };
            write_mark(&i.path(), &m)?;
            i.mark = Some(m);
        }
        i.high = next;
        let q = i.q();
        q.snapshot_create_as(&format!("layer {next}"), Some(&next.to_string()))?;
        q.sync()?;
        let id = next;
        i.kept.insert(id);
        i.chain = vec![id];
        i.dirty = false;
        Ok(i.chain.clone())
    }

    /// The active state discarded, and the overlay standing on `chain` (a chain
    /// [`Overlay::freeze`] returned, its layer still kept; none: the image itself).
    pub fn restore(&self, chain: &[LayerId]) -> io::Result<()> {
        let mut i = self.lock();
        if let Some(gone) = chain.iter().find(|id| !i.kept.contains(id)) {
            return Err(io::Error::new(ErrorKind::NotFound, format!("overlay layer {gone} is not kept")));
        }
        let bytes = i.bytes();
        match chain.last() {
            Some(id) => i.q().apply(&id.to_string())?,
            None => i.q().reset(bytes)?,
        }
        i.chain = chain.to_vec();
        i.dirty = false;
        Ok(())
    }

    /// Every layer neither in `keep`, nor the one the overlay stands on, nor borrowed, deleted.
    /// Returns how many went.
    pub fn retain(&self, keep: &BTreeSet<LayerId>) -> usize {
        let mut i = self.lock();
        let gone: Vec<LayerId> = i.kept.iter().copied().filter(|id| !keep.contains(id) && !i.chain.contains(id) && !i.borrowed.contains(id)).collect();
        gone.into_iter().filter(|id| i.delete(*id)).count()
    }

    /// The run that wrote the overlay is over and its checkpoints stay: the layers `keep` names
    /// (and the borrowed ones) are kept past the process, every other one deleted and the active
    /// state discarded; with no layer left, the file goes with the last handle.  The overlay is
    /// not written again.  Returns how many layers went.
    pub fn release(&self, keep: &BTreeSet<LayerId>) -> usize {
        let mut i = self.lock();
        let gone: Vec<LayerId> = i.kept.iter().copied().filter(|id| !keep.contains(id) && !i.borrowed.contains(id)).collect();
        let n = gone.into_iter().filter(|id| i.delete(*id)).count();
        let bytes = i.bytes();
        let _ = i.q().reset(bytes);
        i.chain.clear();
        i.dirty = false;
        i.persist = !i.kept.is_empty();
        n
    }

    pub fn stats(&self) -> OverlayStats {
        let mut i = self.lock();
        let own = i.q().own_bytes().unwrap_or(0);
        let kept: Vec<LayerId> = i.kept.iter().copied().collect();
        let frozen = kept
            .into_iter()
            .map(|id| {
                let held: u64 = i.q().held_ranges(Some(&id.to_string()), false).unwrap_or_default().iter().map(|(a, b)| b - a).sum();
                (id, i.sectors_of(held))
            })
            .collect();
        OverlayStats { chain: i.chain.clone(), active_sectors: i.sectors_of(own), frozen }
    }

    /// The overlay's file.
    pub fn active_path(&self) -> PathBuf {
        self.lock().path()
    }
}

/// A layer a process left in its overlay's file, read without an overlay: what a fold writes
/// ([`crate::fold`]).
#[derive(Debug)]
pub struct Chain {
    /// The overlay's file (none: a chain of no layer whose file is gone).
    q: Option<Qcow2>,
    sector_size: usize,
    /// The layer read (none: nothing over the image).
    layer: Option<String>,
}

impl Chain {
    /// The layer `chain` stands on (its last) of overlay `name` in `dir`, opened to read.
    pub fn open(dir: &Path, name: &str, chain: &[LayerId], sectors: u64, sector_size: usize) -> io::Result<Chain> {
        if let Some(why) = missing_layers(dir, name, chain) {
            return Err(io::Error::new(ErrorKind::NotFound, why));
        }
        let path = overlay_path(dir, name);
        if chain.is_empty() && !path.exists() {
            return Ok(Chain { q: None, sector_size, layer: None });
        }
        let q = Qcow2::open(&path, false)?;
        if q.size() != sectors * sector_size as u64 {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("the overlay {name} in {} is {} bytes, the unit {}", dir.display(), q.size(), sectors * sector_size as u64),
            ));
        }
        Ok(Chain { q: Some(q), sector_size, layer: chain.last().map(|id| id.to_string()) })
    }

    /// Fill `raw` (whole interleaved sectors from `start`) from the layer, and from `base`
    /// (`base(offset, buf)`, the image) where it holds nothing.
    pub fn read(&mut self, start: u64, raw: &mut [u8], base: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>) -> io::Result<()> {
        let off = start * self.sector_size as u64;
        match (&self.layer, &mut self.q) {
            (Some(l), Some(q)) => q.read_snapshot(l, off, raw, base),
            _ => base(off, raw),
        }
    }

    /// Every byte the layer holds, in runs of at most `run` bytes in ascending order:
    /// `each(offset, bytes)`.  Returns the bytes given.
    pub fn merged(&mut self, run: u64, each: &mut dyn FnMut(u64, &[u8]) -> io::Result<()>) -> io::Result<u64> {
        let (Some(l), Some(q)) = (self.layer.clone(), self.q.as_mut()) else { return Ok(0) };
        let mut buf = vec![0u8; run.max(1) as usize];
        let mut given = 0;
        for (start, end) in q.held_ranges(Some(&l), false)? {
            let mut at = start;
            while at < end {
                let n = ((end - at) as usize).min(buf.len());
                // a held range never reads from below
                q.read_snapshot(&l, at, &mut buf[..n], &mut zeros)?;
                each(at, &buf[..n])?;
                at += n as u64;
                given += n as u64;
            }
        }
        Ok(given)
    }
}

#[cfg(test)]
#[path = "cow_tests.rs"]
mod tests;
