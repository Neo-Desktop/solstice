//! What becomes of the guest's disk writes under the checkpoints' copy-on-write overlays when
//! the run ends ([`DiskWrites`]): discarded with the overlays (the default), folded into the
//! same DASD images, or written as a new machine directory beside the machine.
//!
//! Under `keep` and `new` the first checkpoint save keeps the overlays' files past the process
//! and writes each image's run marker ([`solstice_devices::fold`]): a run that dies leaves an
//! image a later boot refuses until its marker is removed.  The fold runs where the run ends,
//! in [`crate::vm::Chassis::end_debug`]: the last IPL's units are gone by then, so nothing holds
//! or writes the images and the fold takes their locks itself.  Each overlay's active layer is
//! frozen (its map on disk), its marker rewritten to name the chain, and the image opened:
//! opening an image with a fold marker finishes the fold, as the next boot does when the run is
//! cut short.
//!
//! `new` writes `DIR/chassis.toml` (the machine's declaration, each disk unit's image named
//! `storage/dasd<N-1>.qcow2`), `DIR/storage/sp-nvram.json` (the service processor's store as the
//! run left it) and `DIR/storage/dasd<N-1>.qcow2` for every disk unit overlaid: `solstice boot
//! DIR` boots the disks as the run left them.

use std::path::{Path, PathBuf};

use solstice_devices::cow::Overlay;
use solstice_devices::fold::{absolute, Marker, Phase};

use crate::config::{dasd_image_file, emit, ChassisConfig};
use crate::debug::options::DiskWrites;

/// The new machine directory's image of each overlaid image (in the overlays' order), or why
/// an image is not one of the declaration's disk units.
fn new_images(dir: &Path, config: &ChassisConfig, directory: &Path, images: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let declared = crate::assets::dasd_image_paths(config, directory);
    let same = |a: &Path, b: &Path| a == b || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y);
    images
        .iter()
        .map(|image| {
            let d = declared.units.iter().find(|d| same(Path::new(&d.image), image)).ok_or_else(|| format!("{} is not a declared disk unit's image", image.display()))?;
            Ok(absolute(dir).join(dasd_image_file(config.disk_units[d.index].number)))
        })
        .collect()
}

/// The first checkpoint save's part, the overlays just attached: under `keep` and `new` each
/// overlay's files kept past the process and its image's run marker written.  All or none: a
/// marker that cannot be written takes the ones before it away.  Returns the markers.
pub(crate) fn mark(policy: &DiskWrites, config: &ChassisConfig, directory: &Path, overlays: &[(PathBuf, Overlay)]) -> Result<Vec<Marker>, String> {
    let targets: Vec<Option<PathBuf>> = match policy {
        DiskWrites::Discard => return Ok(Vec::new()),
        DiskWrites::Keep => vec![None; overlays.len()],
        DiskWrites::New(dir) => {
            if !overlays.is_empty() && overlays.len() != config.disk_units.len() {
                return Err(format!(
                    "disk_writes = \"new\": {} of the machine's {} disk units are overlaid; the new machine directory needs every one",
                    overlays.len(),
                    config.disk_units.len()
                ));
            }
            let images: Vec<PathBuf> = overlays.iter().map(|(p, _)| p.clone()).collect();
            new_images(dir, config, directory, &images)?.into_iter().map(Some).collect()
        }
    };
    let mut made: Vec<Marker> = Vec::new();
    for ((image, o), target) in overlays.iter().zip(targets) {
        let (dir, name) = o.location();
        let (sectors, sector_size) = o.shape();
        let m = Marker {
            phase: Phase::Run { pid: std::process::id() },
            image: absolute(image),
            target,
            generation: solstice_devices::dasd::generation(image),
            overlay_dir: absolute(&dir),
            overlay: name,
            geometry: solstice_devices::DiskGeometry { sectors, sector_size, header_bytes: solstice_devices::dasd::HEADER_BYTES },
            borrowed: o.borrowed(),
        };
        if let Err(e) = m.write() {
            for done in made.iter().chain([&m]) {
                let _ = done.remove();
            }
            for (_, o) in overlays {
                o.set_persist(false);
            }
            return Err(format!("{}: {e}", solstice_devices::fold::marker_path(image).display()));
        }
        o.set_persist(true);
        made.push(m);
    }
    Ok(made)
}

/// What the run's end does with the overlays under `policy`: one line each, `Err` for what is
/// left for the next boot to finish.
pub(crate) fn resolve(policy: &DiskWrites, overlays: &[(PathBuf, Overlay)], markers: &[Marker], config: &ChassisConfig, directory: &Path) -> Vec<Result<String, String>> {
    if overlays.is_empty() {
        return Vec::new();
    }
    if *policy == DiskWrites::Discard || markers.len() != overlays.len() {
        return vec![Ok(format!("disk_writes = \"discard\": the writes in {} overlay(s) are removed; the DASD images keep what they held at the first checkpoint save", overlays.len()))];
    }
    let mut out = Vec::new();
    // the run is over: a run marker left from here on refuses its image, in this process too
    markers.iter().for_each(Marker::disown);
    if let DiskWrites::New(dir) = policy {
        // the declaration first: a new image the next open finishes has its directory whole
        match write_machine(dir, config, directory) {
            Ok(line) => out.push(Ok(line)),
            Err(e) => {
                out.push(Err(format!("{e}; the overlays are kept and each image is refused until its marker is removed")));
                return out;
            }
        }
    }
    // every chain frozen and named first: from here on the folds survive the process
    let mut folding = Vec::new();
    for ((image, o), m) in overlays.iter().zip(markers) {
        let now = solstice_devices::dasd::generation(image);
        if now != m.generation {
            out.push(Err(format!(
                "{} is at generation {now}, its overlay was attached at generation {}: the image was written outside the overlay \
                 during the run, and the overlay cannot be {}; the image is refused until {} is removed",
                image.display(),
                m.generation,
                if m.target.is_some() { "written as a new image" } else { "folded into it" },
                solstice_devices::fold::marker_path(image).display()
            )));
            continue;
        }
        let chain = match o.freeze() {
            Ok(c) => c,
            Err(e) => {
                out.push(Err(format!("{}: its overlay's last writes could not be frozen ({e}); the image is refused until {} is removed", image.display(), solstice_devices::fold::marker_path(image).display())));
                continue;
            }
        };
        let fold = Marker { phase: Phase::Fold { chain }, ..m.clone() };
        match fold.write() {
            Ok(()) => folding.push((image, o, fold)),
            Err(e) => out.push(Err(format!("{}: the fold's marker could not be written ({e}); the image is refused until its marker is removed", image.display()))),
        }
    }
    for (image, o, m) in folding {
        match solstice_devices::DasdImage::open(&m.image, m.geometry, false) {
            Ok(img) => {
                out.push(Ok(img.fold_note().map_or_else(|| format!("{}: nothing to fold", image.display()), str::to_string)));
                drop(img);
                // what no checkpoint chain held goes with the overlay
                o.set_persist(false);
            }
            Err(e) => out.push(Err(format!(
                "{}: the overlay was not {}: {e}; the overlay and its marker are kept, and the next open of the image finishes it",
                image.display(),
                if m.target.is_some() { "written as a new image" } else { "folded" }
            ))),
        }
    }
    out
}

/// `dir`'s declaration and service processor's store: the machine's, each disk unit's image
/// named `storage/dasd<N-1>.qcow2`, without the `[debug]` table.
fn write_machine(dir: &Path, config: &ChassisConfig, directory: &Path) -> Result<String, String> {
    let mut c = config.clone();
    for u in &mut c.disk_units {
        u.image = dasd_image_file(u.number);
    }
    c.path = None;
    // a machine of its own: the run's debugger is not part of it
    c.debug = crate::config::DebugSection::default();
    let storage = dir.join(crate::assets::STORAGE);
    let header = format!("The machine {} as a debugger run left its disks (disk_writes = \"new\").", directory.display());
    let wrote = std::fs::create_dir_all(&storage).and_then(|_| std::fs::write(dir.join(crate::assets::CHASSIS_FILE), emit(&c, Some(&header))));
    wrote.map_err(|e| format!("{}: {e}", dir.display()))?;
    let nv = crate::assets::nv_store(directory);
    let copied = if nv.exists() {
        let to = crate::assets::nv_store(dir);
        std::fs::copy(&nv, &to).map(|_| format!(" and {}", to.display())).map_err(|e| format!("{}: {e}", to.display()))?
    } else {
        String::new()
    };
    Ok(format!("disk_writes = \"new\": {}{copied} written; its disks follow", dir.join(crate::assets::CHASSIS_FILE).display()))
}

#[cfg(test)]
#[path = "disk_writes_tests.rs"]
mod tests;
