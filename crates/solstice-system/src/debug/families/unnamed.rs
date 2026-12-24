//! The checkpoint layers no package names any more, and the warning that says how many.
//!
//! A checkpoint's layers live in the overlay file of the run that first wrote the disk: a run
//! that resumed a checkpoint writes its own layers into that same file, and every later open of
//! the file borrows every layer in it ([`solstice_devices::cow::Overlay::open`]), so no run ever
//! removes a layer it did not make.  Deleting a package (or the run directory that held it)
//! leaves the layers it stood on in the file, and nothing removes them: that is the user's
//! ([`warning`] names how many there are and the space they alone take, and
//! `docs/debugger.md` how to remove one).  The packages read are those the program can see:
//! each under the machine's checkpoint directory (`[debug] checkpoints`) and the machine's own
//! (its snapshots, `storage/snapshots`, its sessions' problem packages, `sessions/`, the state
//! `init --from` left; never its `cache/`), and each a machine that resumed a checkpoint over
//! one of the overlay files has (named in the note beside the file, [`cow::noted_machines`]: a
//! resumed run writes its layers into the first run's file, its packages into its own
//! checkpoint directory).  A package kept anywhere else may name a layer counted here.
//!
//! An overlay file is one the debugger marked as its own when it made it
//! ([`cow::read_mark`]); no other qcow2 file under the checkpoint directory is counted.  The
//! layers a fold not yet finished reads (the fold marker `IMAGE.fold` beside the image the
//! overlay lies over, or beside an image of a machine that resumed it: its chain and its
//! borrowed layers) are named as a package's are; a file a run's marker names (its writes not
//! folded yet) is not counted at all.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use solstice_devices::cow::{self, LayerId, Unnamed};
use solstice_devices::fold::Phase;
use solstice_formats::json::{self, Value};

/// The overlay files under the checkpoint directory `cow`, and the layers no package names.
#[derive(Debug, Default)]
pub struct Scan {
    /// The packages read (and the machine's resume state, when there is one).
    pub packages: usize,
    /// Each overlay file's unnamed layers (an overlay with none is left out).
    pub overlays: Vec<Unnamed>,
}

impl Scan {
    pub fn layers(&self) -> usize {
        self.overlays.iter().map(|u| u.layers.len()).sum()
    }

    pub fn bytes(&self) -> u64 {
        self.overlays.iter().map(|u| u.bytes).sum()
    }
}

/// The checkpoint directory the machine in `machine` declares (`[debug] checkpoints`), or the
/// refusal.
pub fn checkpoint_dir(machine: &Path) -> Result<PathBuf, String> {
    let c = crate::assets::load_chassis(&machine.display().to_string()).map_err(|e| e.to_string())?;
    if c.debug.checkpoints.is_empty() {
        return Err(format!("{}: the machine declares no checkpoint directory ([debug] checkpoints = \"DIR\")", machine.display()));
    }
    Ok(crate::config::resolve(&c.debug.checkpoints, &c.base(machine)))
}

/// `p` as compared: resolved when it exists, else made absolute.
fn key(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| solstice_devices::fold::absolute(p))
}

/// The files under `dir` (never following a link, never into a directory `skip` names), each
/// `pick`ed.
fn walk(dir: &Path, skip: &BTreeSet<PathBuf>, pick: &mut dyn FnMut(&Path)) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            if !skip.contains(&key(&e.path())) {
                walk(&e.path(), skip, pick);
            }
        } else if t.is_file() {
            pick(&e.path());
        }
    }
}

/// The directories of the machines `machines` a walk never enters: their caches, which hold no
/// package of theirs.
fn caches(machines: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
    machines.iter().map(|m| key(&m.join(crate::session::CACHE))).collect()
}

/// The package `p`'s manifest, read up to it and no further (a checkpoint's machine state
/// follows it), or `None` when the archive holds none.  A gzip'd package is read through the
/// host's gzip, stopped once the manifest is read; a gzip that fails before is an error.
fn manifest_of(p: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let mut head = [0u8; 2];
    let gz = std::fs::File::open(p)?.read(&mut head)? == 2 && head == [0x1f, 0x8b];
    if !gz {
        return manifest_in(std::io::BufReader::new(std::fs::File::open(p)?));
    }
    let gzip = solstice_host::tool::Tool::Gzip;
    let mut child = gzip
        .command()
        .arg("-dc")
        .arg(p)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| std::io::Error::new(e.kind(), format!("it is gzip'd and {}", gzip.cannot_run(&e))))?;
    let found = manifest_in(child.stdout.take().expect("piped"));
    if let Ok(Some(m)) = found {
        // the rest is not read
        let _ = child.kill();
        let _ = child.wait();
        return Ok(Some(m));
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(std::io::Error::new(std::io::ErrorKind::Other, format!("gzip -dc exited {status}")));
    }
    found
}

/// The member `manifest.json` of the ustar archive `r`, read up to it.
fn manifest_in(r: impl std::io::Read) -> std::io::Result<Option<Vec<u8>>> {
    let mut t = solstice_formats::tar::Reader::new(r);
    while let Some(h) = t.next_header()? {
        if h.kind == solstice_formats::tar::Kind::File && h.name == "manifest.json" {
            return t.read_data().map(Some);
        }
    }
    Ok(None)
}

/// Whether the file is a package by its name (`.tar`, `.tar.gz`; never a `.partial`).
fn package_named(p: &Path) -> bool {
    let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    n.ends_with(".tar") || n.ends_with(".tar.gz")
}

/// The chains a manifest names, as (overlay file, layers): its own and a nested stopped
/// machine's, in any format (a chain this engine would refuse keeps its layers all the same).
fn chains_of(v: &Value, into: &mut BTreeMap<PathBuf, BTreeSet<LayerId>>) {
    for at in [Some(v), v.get("stop_state")].into_iter().flatten() {
        for c in at.get("overlays").and_then(Value::as_array).into_iter().flatten() {
            let (Some(dir), Some(name)) = (c.get("overlay_dir").and_then(Value::as_str), c.get("overlay").and_then(Value::as_str)) else { continue };
            let path = key(&cow::overlay_path(Path::new(&crate::snapshot::unredact(dir)), name));
            let layers = c.get("layers").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_i64).filter(|n| *n > 0).map(|n| n as LayerId);
            into.entry(path).or_default().extend(layers);
        }
    }
}

/// The layers every package under `roots` names, by overlay file, with the resume state each
/// machine of `machines` holds; and how many packages were read.  A package whose manifest
/// cannot be read is refused: what it names cannot be known.
fn named(roots: &BTreeSet<PathBuf>, machines: &BTreeSet<PathBuf>) -> Result<(BTreeMap<PathBuf, BTreeSet<LayerId>>, usize), String> {
    let mut files = BTreeSet::new();
    let skip = caches(machines);
    for root in roots {
        walk(root, &skip, &mut |p| {
            if package_named(p) {
                files.insert(key(p));
            }
        });
    }
    let mut names = BTreeMap::new();
    let mut read = 0;
    for p in &files {
        let text = manifest_of(p).map_err(|e| format!("{}: {e} (what it names cannot be known: move it, or remove it)", p.display()))?;
        let Some(text) = text else { continue };
        let v = json::parse(&String::from_utf8_lossy(&text)).map_err(|e| format!("{}: manifest.json: {e} (what it names cannot be known: move it, or remove it)", p.display()))?;
        chains_of(&v, &mut names);
        read += 1;
    }
    for m in machines {
        let resume = crate::assets::storage(m).join(crate::snapshot::RESUME_MANIFEST);
        if let Ok(text) = std::fs::read_to_string(&resume) {
            let v = json::parse(&text).map_err(|e| format!("{}: {e}", resume.display()))?;
            chains_of(&v, &mut names);
            read += 1;
        }
    }
    Ok((names, read))
}

/// The overlay files under `cow` (never in a cache of `machines`): the qcow2 files marked as
/// the debugger's overlays ([`cow::read_mark`]).  A mark that cannot be read is an error: whose
/// the file is cannot be known.
fn overlay_files(cow: &Path, machines: &BTreeSet<PathBuf>) -> Result<Vec<PathBuf>, String> {
    let (mut out, mut bad) = (Vec::new(), None);
    walk(cow, &caches(machines), &mut |p| {
        if !p.extension().is_some_and(|e| e == "qcow2") {
            return;
        }
        match cow::read_mark(p) {
            Ok(Some(_)) => out.push(p.to_path_buf()),
            Ok(None) => {}
            Err(e) => bad = bad.take().or(Some(e.to_string())),
        }
    });
    if let Some(e) = bad {
        return Err(e);
    }
    out.sort();
    Ok(out)
}

/// The DASD images of the machines `machines` declare.
fn machine_images(machines: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    for m in machines {
        let Ok(c) = crate::assets::load_chassis(&m.display().to_string()) else { continue };
        out.extend(crate::assets::dasd_image_paths(&c, m).units.into_iter().map(|u| key(Path::new(&u.image))));
    }
    out
}

/// What the overlay markers beside `images` ([`solstice_devices::fold`]) hold of the overlay
/// file `f`: the layers a fold not yet finished reads (its chain and the borrowed ones), or a
/// run's marker that names `f` (a run under `disk_writes` keep or new that has not folded it:
/// the file is not counted at all).  A marker that cannot be read is an error: what it names
/// cannot be known.
fn marker_holds(f: &Path, images: &BTreeSet<PathBuf>) -> Result<Result<BTreeSet<LayerId>, PathBuf>, String> {
    let mut keep = BTreeSet::new();
    for image in images {
        let m = solstice_devices::fold::read_marker(image).map_err(|e| format!("{e} (what it names cannot be known)"))?;
        let Some(m) = m.filter(|m| key(&cow::overlay_path(&m.overlay_dir, &m.overlay)) == key(f)) else { continue };
        match &m.phase {
            Phase::Fold { chain } => keep.extend(chain.iter().chain(&m.borrowed)),
            Phase::Run { .. } => return Ok(Err(solstice_devices::fold::marker_path(image))),
        }
    }
    Ok(Ok(keep))
}

/// The layers in the overlays under the checkpoint directory `cow` that no package names (the
/// packages under `cow` and, given, the machine directory's) and no fold marker needs.
pub fn scan(cow: &Path, machine: Option<&Path>) -> Result<Scan, String> {
    let given: BTreeSet<PathBuf> = machine.map(key).into_iter().collect();
    let files = overlay_files(cow, &given)?;
    // the machines that resumed a checkpoint over one of the files, and their checkpoints
    let mut machines = given;
    machines.extend(files.iter().flat_map(|f| cow::noted_machines(f)).map(|m| key(&m)));
    // where a machine keeps the packages that may name a layer: its checkpoints, its snapshots,
    // its sessions' problem packages (its resume state is read on its own)
    let mut roots: BTreeSet<PathBuf> = BTreeSet::from([key(cow)]);
    for m in &machines {
        roots.insert(key(&crate::assets::storage(m).join(crate::snapshot::SNAPSHOTS)));
        roots.insert(key(&m.join(crate::session::SESSIONS)));
        if let Ok(c) = checkpoint_dir(m) {
            roots.insert(key(&c));
        }
    }
    let (names, packages) = named(&roots, &machines)?;
    let images = machine_images(&machines);
    let mut overlays = Vec::new();
    for f in files {
        let mut keep = names.get(&key(&f)).cloned().unwrap_or_default();
        // the image the overlay lies over, and the images of the machines that resumed it
        let mut over = images.clone();
        over.extend(solstice_devices::qcow2::Qcow2::open(&f, false).ok().and_then(|q| q.backing().map(|b| key(Path::new(b)))));
        match marker_holds(&f, &over)? {
            Ok(held) => keep.extend(held),
            // a run that has not folded its writes yet
            Err(_) => continue,
        }
        let u = cow::unnamed_layers(&f, &keep).map_err(|e| format!("{}: {e}", f.display()))?;
        if !u.layers.is_empty() {
            overlays.push(u);
        }
    }
    Ok(Scan { packages, overlays })
}

/// MiB, rounded up (a few clusters are not "0 MiB").
#[allow(clippy::manual_div_ceil)] // div_ceil (Rust 1.73) is past the 1.71 floor
pub(crate) fn mib(bytes: u64) -> u64 {
    (bytes + (1 << 20) - 1) >> 20
}

/// The warning that the overlays under `cow` hold layers no package the program can see names,
/// or that which they are cannot be told (a package, mark or marker that cannot be read), or
/// `None`.  Information only: a package kept elsewhere may name one, and nothing is removed.
pub fn warning(cow: &Path, machine: &Path) -> Option<String> {
    let s = match scan(cow, Some(machine)) {
        Ok(s) => s,
        Err(why) => return Some(format!("whether the overlay layers in {} are named by a checkpoint package cannot be told: {why}", cow.display())),
    };
    let n = s.layers();
    (n > 0).then(|| {
        let each: Vec<String> = s
            .overlays
            .iter()
            .map(|u| format!("{} layer(s) {}", u.path.display(), u.layers.iter().map(|l| l.to_string()).collect::<Vec<_>>().join(", ")))
            .collect();
        format!(
            "{n} overlay layer(s) in {} ({} MiB they alone hold) are named by none of the {} checkpoint package(s) read ({}); a package kept elsewhere may name one, so they stay: \
             removing one is yours, with `qemu-img snapshot -d OVERLAY LAYER` while no run holds the overlay ({DOC})",
            cow.display(),
            mib(s.bytes()),
            s.packages,
            each.join("; "),
        )
    })
}

/// Where the debugger's documentation says what the warning means and how a layer is removed.
pub const DOC: &str = "docs/debugger.md, Layers no package names";

#[cfg(test)]
#[path = "unnamed_tests.rs"]
mod tests;
