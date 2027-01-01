//! A disk's copy-on-write overlay made the disk: folded into its image, or written as a new
//! image beside it, crash safe.
//!
//! The overlay of a disk unit ([`crate::cow`]) holds the writes made since it was attached; its
//! image holds what the disk held then.  To keep those writes, the overlay's chain of layers is
//! **folded**: each sector some layer holds is written, as the topmost layer holding it has it,
//! into the image itself (`target` none), or into a new image that starts as a copy of the image
//! (`target` a path; the image is not changed).
//!
//! A **marker** beside the image (`IMAGE.fold`, [`marker_path`]) says the overlay is not folded
//! yet.  It is written when the overlay is attached ([`Phase::Run`], naming the process that
//! writes the overlay) and rewritten as [`Phase::Fold`], naming the chain, once the run is over
//! and every layer of the chain is frozen with its map on disk.  A new image's own path carries
//! the same marker while it is written.  The marker goes when the fold is complete, and the
//! overlay's files after it.
//!
//! [`crate::dasd::DasdImage::open`] reads the marker of the image it opens: a fold marker is
//! finished there (the fold is idempotent: it rewrites only the chain's sectors, from layers that
//! never change, and a new image is written again from the start); a run marker of this process
//! is its own overlay, attached again; a run marker of another process is a run that ended
//! without folding its overlay, and the image is refused until the marker is removed.
//!
//! A folded or written image's generation ([`crate::dasd::generation`]) is the one the image had
//! when the overlay was attached, plus one, written before any sector: a snapshot taken before
//! the overlay was attached is refused against it.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use solstice_formats::json::{self, Object, Value};

use crate::cow::{self, Chain, LayerId};
use crate::dasd::{generation, generation_path, DasdImage};
use crate::traits::DiskGeometry;

/// The marker's format, its `format` key: 2 since an overlay is a qcow2 file whose layers are
/// its snapshots.  A format 1 marker names an earlier engine's layer files, which this engine
/// does not read.
pub const FORMAT: i64 = 2;

/// Bytes a fold reads and writes at once.
const RUN: u64 = 1 << 20;

/// Where an overlay is in its life.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The overlay is attached and process `pid` writes it.
    Run { pid: u32 },
    /// The run is over and `chain` (oldest first, every layer frozen with its map) is to be
    /// folded.
    Fold { chain: Vec<LayerId> },
}

/// What `IMAGE.fold` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub phase: Phase,
    /// The image the overlay was attached over.
    pub image: PathBuf,
    /// Where the result goes: `None` into the image itself, else a new image there.
    pub target: Option<PathBuf>,
    /// The image's generation when the overlay was attached.
    pub generation: u64,
    /// The overlay's directory and the name its files begin with ([`cow::Overlay::location`]).
    pub overlay_dir: PathBuf,
    pub overlay: String,
    pub geometry: DiskGeometry,
    /// The layers of the chain another run's checkpoints hold (a resumed package's): the fold
    /// reads them and leaves their files.
    pub borrowed: Vec<LayerId>,
}

/// The marker files of the run markers this process wrote: a run marker naming this process's
/// pid is its own only when it is listed here (a pid can be a dead process's, used again).
static OWN_RUNS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn own_runs() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    OWN_RUNS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The marker file of `image`.
pub fn marker_path(image: &Path) -> PathBuf {
    let mut s = image.as_os_str().to_os_string();
    s.push(".fold");
    PathBuf::from(s)
}

/// `p` made absolute against the working directory (not resolved: it need not exist yet).
pub fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| p.to_path_buf(), |d| d.join(p))
    }
}

impl Marker {
    fn to_json(&self) -> Value {
        let path = |p: &Path| Value::from(p.display().to_string());
        let mut o = Object::new().with("format", FORMAT);
        match &self.phase {
            Phase::Run { pid } => {
                o.set("phase", "run");
                o.set("pid", u64::from(*pid));
            }
            Phase::Fold { chain } => {
                o.set("phase", "fold");
                o.set("chain", Value::Array(chain.iter().map(|id| Value::from(*id)).collect()));
            }
        }
        o.with("image", path(&self.image))
            .with("target", self.target.as_deref().map(path))
            .with("generation", self.generation)
            .with("overlay_dir", path(&self.overlay_dir))
            .with("overlay", self.overlay.as_str())
            .with("sectors", self.geometry.sectors)
            .with("sector_size", self.geometry.sector_size as u64)
            .with("header_bytes", self.geometry.header_bytes as u64)
            .with("borrowed", Value::Array(self.borrowed.iter().map(|id| Value::from(*id)).collect()))
            .into()
    }

    fn from_json(v: &Value) -> Result<Marker, String> {
        let n = |k: &str| v.get(k).and_then(Value::as_i64).filter(|n| *n >= 0).map(|n| n as u64).ok_or_else(|| format!("no {k}"));
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("no {k}"));
        match v.get("format").and_then(Value::as_i64) {
            Some(FORMAT) => {}
            _ => return Err(format!("not a format {FORMAT} marker")),
        }
        let phase = match text("phase")?.as_str() {
            "run" => Phase::Run { pid: u32::try_from(n("pid")?).map_err(|_| "pid out of range")? },
            "fold" => {
                let ids = v.get("chain").and_then(Value::as_array).ok_or("no chain")?;
                let chain = ids.iter().map(|id| id.as_i64().filter(|n| *n > 0).map(|n| n as LayerId).ok_or("a chain layer is not a number")).collect::<Result<_, _>>()?;
                Phase::Fold { chain }
            }
            other => return Err(format!("phase {other:?}")),
        };
        let target = match v.get("target") {
            None | Some(Value::Null) => None,
            Some(t) => Some(PathBuf::from(t.as_str().ok_or("target is not a path")?)),
        };
        let borrowed = match v.get("borrowed") {
            None => Vec::new(),
            Some(ids) => ids.as_array().ok_or("borrowed is not a list")?.iter().map(|id| id.as_i64().filter(|n| *n > 0).map(|n| n as LayerId).ok_or("a borrowed layer is not a number")).collect::<Result<_, _>>()?,
        };
        Ok(Marker {
            phase,
            image: PathBuf::from(text("image")?),
            target,
            generation: n("generation")?,
            overlay_dir: PathBuf::from(text("overlay_dir")?),
            overlay: text("overlay")?,
            geometry: DiskGeometry { sectors: n("sectors")?, sector_size: n("sector_size")? as usize, header_bytes: n("header_bytes")? as usize },
            borrowed,
        })
    }

    /// The paths that carry this marker: the image's, and a new image's while it is written.
    pub fn carriers(&self) -> Vec<PathBuf> {
        let mut v = vec![marker_path(&self.image)];
        if let (Phase::Fold { .. }, Some(t)) = (&self.phase, &self.target) {
            v.insert(0, marker_path(t));
        }
        v
    }

    /// Written beside every path that carries it, each whole or not at all; a new image's
    /// first, so the image's own marker never says `fold` before the new image's does.
    pub fn write(&self) -> io::Result<()> {
        let text = self.to_json().dump_pretty(2) + "\n";
        for p in self.carriers() {
            if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                fs::create_dir_all(dir)?;
            }
            cow::write_whole(&p, text.as_bytes())?;
        }
        let mut own = own_runs();
        let at = marker_path(&self.image);
        own.retain(|p| *p != at);
        if matches!(self.phase, Phase::Run { .. }) {
            own.push(at);
        }
        Ok(())
    }

    /// No longer this process's own run marker: the run is over, and an open refuses the image
    /// while the marker stays.
    pub fn disown(&self) {
        let at = marker_path(&self.image);
        own_runs().retain(|p| *p != at);
    }

    /// Whether this is a run marker this process wrote: its own overlay, attached again.
    pub fn is_own_run(&self) -> bool {
        let at = marker_path(&self.image);
        matches!(self.phase, Phase::Run { pid } if pid == std::process::id()) && own_runs().contains(&at)
    }

    /// The marker removed from the image and from a new image (the image's first: a new image
    /// whose source carries no marker any more is complete).
    pub fn remove(&self) -> io::Result<()> {
        let at = marker_path(&self.image);
        remove_if_there(&at)?;
        own_runs().retain(|p| *p != at);
        cow::sync_parent(&at)?;
        if let Some(t) = &self.target {
            let t = marker_path(t);
            remove_if_there(&t)?;
            cow::sync_parent(&t)?;
        }
        Ok(())
    }

    /// What the overlay's result is called in a message.
    fn result(&self) -> String {
        match &self.target {
            None => format!("folded into {}", self.image.display()),
            Some(t) => format!("written as {} (from {})", t.display(), self.image.display()),
        }
    }
}

fn remove_if_there(p: &Path) -> io::Result<()> {
    match fs::remove_file(p) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The marker beside `image`, when there is one.
pub fn read_marker(image: &Path) -> io::Result<Option<Marker>> {
    let p = marker_path(image);
    let text = match fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let bad = |why: String| io::Error::new(ErrorKind::InvalidData, format!("{}: {why}; remove it to discard the overlay it names", p.display()));
    let v = json::parse(&text).map_err(|e| bad(e.to_string()))?;
    if v.get("format").and_then(Value::as_i64) == Some(1) {
        return Err(earlier_refusal(&p, &v));
    }
    Marker::from_json(&v).map(Some).map_err(bad)
}

/// The refusal of a format 1 marker at `p`, by its phase: in a run the image is untouched and
/// removing the marker discards the debugger's writes; in a fold (or a phase not known) the
/// image may be half written, which only the build that made the marker can finish.
fn earlier_refusal(p: &Path, v: &Value) -> io::Error {
    let what = "a format 1 marker, an earlier engine's: its overlay is layer and map files, which this engine does not read";
    let then = match v.get("phase").and_then(Value::as_str) {
        Some("run") => "the image holds what it held when the overlay was attached; remove it to discard the debugger's writes",
        _ => "the image was being folded; finish it with the build that made it; removing it leaves the image half folded",
    };
    io::Error::new(ErrorKind::InvalidData, format!("{}: {what}; {then}", p.display()))
}

/// The refusal of an image whose overlay a run of another process left unfolded.
pub fn run_refusal(m: &Marker, pid: u32) -> io::Error {
    io::Error::new(
        ErrorKind::Other,
        format!(
            "DASD image {} has an overlay that was to be {} when its run ended, but the run (pid {pid}) ended without \
             folding it, so the overlay cannot be folded (a run cut short never recorded its writes since its last \
             checkpoint; one that could not fold said why in its STOP block). The image holds what it held when the overlay was attached; remove {} (and the overlay's files, {}/{}.*) to \
             discard the run's writes and use the image as it is",
            m.image.display(),
            m.result(),
            marker_path(&m.image).display(),
            m.overlay_dir.display(),
            m.overlay
        ),
    )
}

#[cfg(test)]
thread_local! {
    /// Runs a fold writes on this thread before it fails (the tests' interruption).
    pub(crate) static FAIL_AFTER: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

fn interrupted() -> io::Result<()> {
    #[cfg(test)]
    if let Some(n) = FAIL_AFTER.with(|f| f.get()) {
        if n == 0 {
            FAIL_AFTER.with(|f| f.set(None));
            return Err(io::Error::new(ErrorKind::Interrupted, "fold interrupted (test)"));
        }
        FAIL_AFTER.with(|f| f.set(Some(n - 1)));
    }
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Why an image whose fold marker is there but which is itself gone is refused: a fold or a
/// new image's copy would start from an empty image.  `None` when `path` is the new image or
/// is there.
pub(crate) fn gone_refusal(m: &Marker, path: &Path) -> Option<io::Error> {
    let is_target = m.target.as_deref().is_some_and(|t| absolute(path) == t || same_file(path, t));
    (!is_target && !path.exists()).then(|| {
        io::Error::new(
            ErrorKind::NotFound,
            format!(
                "DASD image {} is gone, but its overlay's marker {} is there: the overlay cannot be {} without it; remove the \
                 marker to discard the overlay",
                path.display(),
                marker_path(path).display(),
                if m.target.is_some() { "written as a new image" } else { "folded" }
            ),
        )
    })
}

/// Finish the fold `m` says, `here` being the image it was found beside, opened and locked by
/// the caller.  Returns the line saying what was done.
pub(crate) fn finish(m: &Marker, here: &mut DasdImage) -> io::Result<String> {
    let Phase::Fold { chain } = &m.phase else {
        return Err(io::Error::new(ErrorKind::InvalidInput, "not a fold marker"));
    };
    let g = m.generation;
    let ss = m.geometry.sector_size;
    let open_chain = || {
        Chain::open(&m.overlay_dir, &m.overlay, chain, m.geometry.sectors, ss).map_err(|e| {
            io::Error::new(e.kind(), format!("the overlay of {} in {}: {e}; the image cannot be completed without it", m.image.display(), m.overlay_dir.display()))
        })
    };
    let bytes = match &m.target {
        None => {
            let now = generation(&m.image);
            if now != g && now != g + 1 {
                return Err(io::Error::new(
                    ErrorKind::Other,
                    format!(
                        "DASD image {} is at generation {now}, its overlay was attached at generation {g}: the image was written \
                         since, and the overlay cannot be folded into it; remove {} to discard the overlay",
                        m.image.display(),
                        marker_path(&m.image).display()
                    ),
                ));
            }
            let mut layers = open_chain()?;
            cow::write_whole(&generation_path(&m.image), format!("{}\n", g + 1).as_bytes())?;
            here.fold_writes(true);
            let r = layers.merged(RUN, &mut |off, raw| {
                interrupted()?;
                here.write_at(off, raw)
            });
            here.fold_writes(false);
            let n = r?;
            here.sync()?;
            n
        }
        Some(t) => {
            let at_target = same_file(here.path(), t);
            if at_target && !marker_path(&m.image).exists() {
                // the image's marker goes only once the new image is whole
                remove_if_there(&marker_path(t))?;
                return Ok(format!("{}: completed earlier", m.result()));
            }
            if !m.image.exists() {
                return Err(io::Error::new(ErrorKind::NotFound, format!("DASD image {} is gone: the new image {} cannot be written from it", m.image.display(), t.display())));
            }
            let mut other = DasdImage::open_unsettled(if at_target { &m.image } else { t }, m.geometry)?;
            let (src, dst) = if at_target { (&mut other, here) } else { (here, &mut other) };
            if generation(&m.image) != g {
                return Err(io::Error::new(
                    ErrorKind::Other,
                    format!(
                        "DASD image {} is at generation {}, its overlay was attached at generation {g}: the image was written since, \
                         and the new image {} cannot be made from it; remove {} and {} to discard the overlay",
                        m.image.display(),
                        generation(&m.image),
                        t.display(),
                        marker_path(&m.image).display(),
                        marker_path(t).display()
                    ),
                ));
            }
            let mut layers = open_chain()?;
            dst.empty(m.geometry.sectors * ss as u64)?;
            cow::write_whole(&generation_path(t), format!("{}\n", g + 1).as_bytes())?;
            dst.fold_writes(true);
            let r = copy_and_fold(src, dst, &mut layers, m.geometry.sectors * ss as u64);
            dst.fold_writes(false);
            let n = r?;
            dst.sync()?;
            n
        }
    };
    m.remove()?;
    let files = cow::remove_files(&m.overlay_dir, &m.overlay, &m.borrowed);
    Ok(format!(
        "overlay {}/{} {}: {bytes} byte(s) written, generation {}; {files} overlay layer(s) and file(s) removed",
        m.overlay_dir.display(),
        m.overlay,
        m.result(),
        g + 1
    ))
}

/// `dst` (empty) made `src` with the chain's layer over it.
fn copy_and_fold(src: &mut DasdImage, dst: &mut DasdImage, layers: &mut Chain, bytes: u64) -> io::Result<u64> {
    const BLOCK: usize = 4096;
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0u64;
    while at < bytes {
        let n = ((bytes - at) as usize).min(buf.len());
        src.read_at(at, &mut buf[..n])?;
        for (i, block) in buf[..n].chunks(BLOCK).enumerate() {
            if !solstice_host::simd::is_zero(block) {
                dst.write_at(at + (i * BLOCK) as u64, block)?;
            }
        }
        at += n as u64;
    }
    layers.merged(RUN, &mut |off, raw| {
        interrupted()?;
        dst.write_at(off, raw)
    })
}

#[cfg(test)]
#[path = "fold_tests.rs"]
mod tests;
