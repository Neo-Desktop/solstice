//! The checkpoint layers no package names, and the warning that counts them.

use std::path::{Path, PathBuf};

use solstice_devices::cow::{noted_machines, overlay_path};
use solstice_devices::dasd::{DasdImage, DasdUnit};
use solstice_devices::{DiskGeometry, DiskUnit, Sectors};
use solstice_formats::json::Value;

use super::*;
use crate::debug::families::checkpoint::{execute, first_overlays, Command as Cp};
use crate::debug::tests::harness;
use crate::debug::*;
use crate::snapshot::{ChainRef, Manifest};
use crate::stops::Class;
use crate::system::{Ipl, StopInfo};

fn temp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("solstice-unnamed-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn sectors(byte: u8) -> Sectors {
    Sectors { headers: vec![byte; 8], data: vec![byte; 512] }
}

fn image_of(mdir: &Path) -> (PathBuf, DiskGeometry) {
    let config = crate::assets::load_chassis(mdir.to_str().unwrap()).unwrap();
    let image = PathBuf::from(&crate::assets::dasd_image_paths(&config, mdir).units[0].image);
    let len = std::fs::metadata(&image).unwrap().len();
    (image, DiskGeometry { sectors: len / 520, sector_size: 520, header_bytes: 8 })
}

fn options(cow: &Path) -> DebugOptions {
    DebugOptions { checkpoint_dir: Some(cow.to_path_buf()), api_listen: None, disk_writes: DiskWrites::Discard, ..DebugOptions::loopback() }
}

/// The machine in `mdir` declares `cow` its checkpoint directory.
fn declare(mdir: &Path, cow: &Path) {
    let p = mdir.join(crate::assets::CHASSIS_FILE);
    let text = std::fs::read_to_string(&p).unwrap();
    let line = format!("checkpoints = {:?}\n", cow.display().to_string());
    let text = match text.find("\n[debug]\n") {
        Some(at) => format!("{}{line}{}", &text[..at + 9], &text[at + 9..]),
        None => format!("{text}\n[debug]\n{line}"),
    };
    std::fs::write(&p, text).unwrap();
    assert_eq!(checkpoint_dir(mdir).unwrap(), cow);
}

fn end(ipl: &mut Ipl<'static>) -> StopInfo {
    let mut stop = StopInfo::of(Class::Operator, "test");
    ipl.system.chassis.end_debug(&mut stop);
    stop
}

fn chain_of(p: &Path) -> ChainRef {
    let members = crate::snapshot::read_package(p, &|n| n == "manifest.json").unwrap();
    let text = members.into_iter().find(|(n, _)| n == "manifest.json").and_then(|(_, d)| d).unwrap();
    Manifest::parse(&String::from_utf8(text).unwrap()).unwrap().chains[0].clone()
}

fn save(name: &str, dbg: &mut DebugController, ipl: &mut Ipl<'static>) -> PathBuf {
    let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg, paused: true };
    match execute(Cp::Save { name: name.into() }, &mut cx) {
        Ok(Reply::Value(v)) => PathBuf::from(v.get("saved").and_then(|s| s.get("package")).and_then(Value::as_str).unwrap()),
        other => panic!("{other:?}"),
    }
}

/// The ids of the layers in the overlay file `f`.
fn layers(f: &Path) -> Vec<String> {
    solstice_devices::qcow2::Qcow2::open(f, false).unwrap().snapshots().into_iter().map(|s| s.id).collect()
}

/// What [`two_runs`] leaves.
struct Two {
    a: ChainRef,
    a_package: PathBuf,
    b: PathBuf,
    lines: Vec<String>,
    mdir1: PathBuf,
    mdir2: PathBuf,
}

/// Run 1 saves `a` and ends under discard; run 2 (another machine, its checkpoints in `cow2`)
/// resumes `a`, writes, saves `b` -- whose layer goes into run 1's overlay file -- and ends
/// under discard.
fn two_runs(tag: &str, cow1: &Path, cow2: &Path) -> Two {
    let (mut ipl, mdir1) = harness(&format!("{tag}-one"), Some(options(cow1)));
    declare(&mdir1, cow1);
    let (image, g) = image_of(&mdir1);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let config = ipl.system.chassis.config.clone();
    ipl.system.bus.disk_images = crate::assets::dasd_image_paths(&config, &mdir1);
    first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow1.join("run1"), &DiskWrites::Discard, &config, &mdir1).unwrap();
    unit.write(0x101, &sectors(0x22)).unwrap();
    let a = save("a", &mut dbg, &mut ipl);
    drop(unit);
    ipl.system.chassis.debug = Some(dbg);
    let _ = end(&mut ipl);
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    let a_package = a.clone();
    let a = chain_of(&a);
    // run 2: another machine resumes a
    let (mut ipl, mdir2) = harness(&format!("{tag}-two"), Some(options(cow2)));
    declare(&mdir2, cow2);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let config = ipl.system.chassis.config.clone();
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    assert_eq!(dbg.checkpoints.resume_overlays(std::slice::from_ref(&a), "the checkpoint a", &mut |f| f(&mut unit), &DiskWrites::Discard, &config, &mdir2), Ok(1));
    for s in 0..0x100u64 {
        unit.write(0x180 + s, &sectors(0x55)).unwrap();
    }
    let b = save("b", &mut dbg, &mut ipl);
    drop(unit);
    let lines = dbg.checkpoints.end_run(&DiskWrites::Discard, &config, &mdir2).into_iter().map(|l| l.unwrap()).collect();
    drop(dbg);
    drop(ipl);
    Two { a, a_package, b, lines, mdir1, mdir2 }
}

/// A resumed run's layer is in the first run's overlay file, and its end says so (not "remove
/// the directory", which would free nothing).  Its package removed, the layer is named by no
/// package: the warning counts it and its space, and nothing is removed.
#[test]
fn a_layer_no_package_names_is_warned_of_and_kept() {
    let cow = temp("one-cow");
    let Two { a, b, lines, mdir1, mdir2, .. } = two_runs("one", &cow, &cow);
    let file = overlay_path(&a.dir, &a.name);
    let bc = chain_of(&b);
    assert_eq!(overlay_path(&bc.dir, &bc.name), file, "b's layer is in run 1's file");
    let kept = lines.iter().find(|l| l.contains("checkpoint(s) stay in")).expect("the end line");
    assert!(kept.contains(&file.display().to_string()), "it names the file the layers are in: {kept}");
    assert!(!kept.contains("remove the directory") && kept.contains(DOC), "{kept}");
    assert!(!lines.iter().any(|l| l.contains("named by none")), "every layer is named yet: {lines:?}");
    assert_eq!(noted_machines(&file), [solstice_devices::fold::absolute(&mdir2)], "the resuming machine is noted beside the file");
    assert_eq!(layers(&file), ["1", "2"]);

    // b's package removed: its layer is named by none
    std::fs::remove_file(&b).unwrap();
    let s = scan(&cow, Some(&mdir1)).unwrap();
    assert_eq!((s.layers(), s.overlays[0].layers.clone()), (1, vec![2]));
    assert!(s.bytes() >= 0x100 * 520, "its writes are what it alone holds: {}", s.bytes());
    let before = std::fs::read(&file).unwrap();
    let w = warning(&cow, &mdir1).expect("a warning");
    assert!(w.contains("1 overlay layer(s)") && w.contains(&format!("{} layer(s) 2", file.display())), "{w}");
    assert_eq!(warning(&cow, &mdir2), Some(w), "the second machine declares the same directory");
    assert!(std::fs::read(&file).unwrap() == before, "nothing is removed");
    assert_eq!(a.refusal(), None, "a still resumes");
    for d in [cow, mdir1, mdir2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// The resumed run's checkpoints are in another directory than the first run's: its packages
/// still name their layers in the first run's file (the note beside the file names the machine,
/// whose checkpoint directory is read too); once every package is gone both layers are counted.
#[test]
fn a_resumed_machines_packages_elsewhere_name_their_layers() {
    let (cow1, cow2) = (temp("two-cow1"), temp("two-cow2"));
    let Two { a, a_package, b, lines, mdir1, mdir2 } = two_runs("two", &cow1, &cow2);
    let file = overlay_path(&a.dir, &a.name);
    assert!(b.starts_with(&cow2), "b's package is in the second machine's checkpoints");
    let kept = lines.iter().find(|l| l.contains("checkpoint(s) stay in")).unwrap();
    assert!(kept.contains(&file.display().to_string()), "{kept}");
    assert_eq!(scan(&cow1, Some(&mdir1)).unwrap().layers(), 0, "b names layer 2 from cow2");
    assert!(warning(&cow1, &mdir1).is_none());
    std::fs::remove_file(&b).unwrap();
    std::fs::remove_file(&a_package).unwrap();
    let s = scan(&cow1, Some(&mdir1)).unwrap();
    assert_eq!(s.overlays.iter().map(|u| u.layers.clone()).collect::<Vec<_>>(), [vec![1, 2]]);
    assert_eq!(layers(&file), ["1", "2"], "nothing is removed");
    for d in [cow1, cow2, mdir1, mdir2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A machine with no checkpoint directory is refused by name; a package whose manifest cannot
/// be read (gzip'd and gzip fails, too) leaves the warning saying which layers are named cannot
/// be told.
#[test]
fn the_refusals() {
    let (_, mdir) = harness("unnamed-none", None);
    let e = checkpoint_dir(&mdir).unwrap_err();
    assert!(e.contains("declares no checkpoint directory"), "{e}");
    let cow = temp("bad-cow");
    std::fs::create_dir_all(cow.join("r")).unwrap();
    std::fs::write(cow.join("r").join("x.tar"), b"not an archive").unwrap();
    let e = scan(&cow, None).unwrap_err();
    assert!(e.contains("x.tar") && e.contains("cannot be known"), "{e}");
    let w = warning(&cow, &mdir).expect("the warning says it cannot tell");
    assert!(w.contains("cannot be told") && w.contains("x.tar"), "{w}");
    std::fs::remove_file(cow.join("r").join("x.tar")).unwrap();
    assert!(warning(&cow, &mdir).is_none());
    if solstice_host::tool::Tool::Gzip.found() {
        // a gzip'd package gzip cannot read: which layers it names cannot be told either
        std::fs::write(cow.join("r").join("y.tar.gz"), [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 1, 2, 3]).unwrap();
        let w = warning(&cow, &mdir).expect("the warning says it cannot tell");
        assert!(w.contains("cannot be told") && w.contains("y.tar.gz") && w.contains("-dc exited"), "{w}");
    }
    for d in [cow, mdir] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A qcow2 DASD image under the checkpoint directory (here the machine directory itself) is no
/// overlay, nor is an unmarked qcow2 file over a backing file (an overlay made before overlays
/// were marked, or an image imported there): neither is counted, and no byte of them changes.
#[test]
fn a_file_the_debugger_did_not_mark_is_not_counted() {
    let (ipl, mdir) = harness("unnamed-unmarked", None);
    drop(ipl);
    declare(&mdir, &mdir);
    let cow = checkpoint_dir(&mdir).unwrap();
    let (image, _) = image_of(&mdir);
    let qcow = mdir.join("disk.qcow2");
    drop(solstice_devices::qcow2::Qcow2::create(&qcow, 1 << 20, solstice_formats::qcow2::CLUSTER_BITS, None).unwrap());
    let over = mdir.join("old").join("disks").join("unit0.qcow2");
    std::fs::create_dir_all(over.parent().unwrap()).unwrap();
    let mut q = solstice_devices::qcow2::Qcow2::create(&over, 1 << 20, solstice_formats::qcow2::CLUSTER_BITS, Some(&qcow.display().to_string())).unwrap();
    q.snapshot_create_as("layer 1", Some("1")).unwrap();
    drop(q);
    let before: Vec<Vec<u8>> = [&image, &qcow, &over].iter().map(|p| std::fs::read(p).unwrap()).collect();
    let s = scan(&cow, Some(&mdir)).unwrap();
    assert!(s.overlays.is_empty(), "no overlay: {:?}", s.overlays);
    assert!(warning(&cow, &mdir).is_none());
    let after: Vec<Vec<u8>> = [&image, &qcow, &over].iter().map(|p| std::fs::read(p).unwrap()).collect();
    assert!(before == after, "no byte of them changed");
    let _ = std::fs::remove_dir_all(mdir);
}

/// A first run on a new machine (its checkpoints in `cow`): writes `byte` at 0x101, saves `a`,
/// ends under discard.  Returns (package, machine dir, image, geometry).
fn first_run(tag: &str, cow: &Path, byte: u8) -> (PathBuf, PathBuf, PathBuf, DiskGeometry) {
    let (mut ipl, mdir) = harness(tag, Some(options(cow)));
    declare(&mdir, cow);
    let (image, g) = image_of(&mdir);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let config = ipl.system.chassis.config.clone();
    ipl.system.bus.disk_images = crate::assets::dasd_image_paths(&config, &mdir);
    first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow.join("run1"), &DiskWrites::Discard, &config, &mdir).unwrap();
    unit.write(0x101, &sectors(byte)).unwrap();
    let a = save("a", &mut dbg, &mut ipl);
    drop(unit);
    ipl.system.chassis.debug = Some(dbg);
    let _ = end(&mut ipl);
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    (a, mdir, image, g)
}

/// A run of a new machine (its checkpoints in `cow`) resuming `chain`, writing `byte` over
/// 0x180.., saving `name`, ending under discard.  Returns the package and the machine dir.
fn resumed_run(tag: &str, cow: &Path, image: &Path, g: DiskGeometry, chain: &ChainRef, byte: u8, name: &str) -> (PathBuf, PathBuf) {
    let (mut ipl, mdir) = harness(tag, Some(options(cow)));
    declare(&mdir, cow);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(image, g, false).unwrap());
    let config = ipl.system.chassis.config.clone();
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    assert_eq!(dbg.checkpoints.resume_overlays(std::slice::from_ref(chain), "the checkpoint", &mut |f| f(&mut unit), &DiskWrites::Discard, &config, &mdir), Ok(1));
    for s in 0..0x10u64 {
        unit.write(0x180 + s, &sectors(byte)).unwrap();
    }
    let p = save(name, &mut dbg, &mut ipl);
    drop(unit);
    for l in dbg.checkpoints.end_run(&DiskWrites::Discard, &config, &mdir) {
        l.unwrap();
    }
    drop(dbg);
    drop(ipl);
    (p, mdir)
}

/// What the chain's layer holds at `sector` (its last data byte), over the image.
fn chain_byte(c: &ChainRef, image: &Path, g: DiskGeometry, sector: u64) -> u8 {
    let mut base = DasdImage::open(image, g, false).unwrap();
    let mut raw = vec![0u8; c.sector_size];
    solstice_devices::cow::Chain::open(&c.dir, &c.name, &c.layers, c.sectors, c.sector_size)
        .unwrap()
        .read(sector, &mut raw, &mut |at, b| base.read_at(at, b))
        .unwrap();
    raw[c.sector_size - 1]
}

/// The warning, word for word where it counts: how many layers, the MiB only they hold, the
/// packages read, each file's layers; that a package kept elsewhere may name one, so they stay;
/// and how the user removes one.  It is said at a run's end too, and removes nothing.
#[test]
fn the_warning_says_what_it_counts_and_removes_nothing() {
    let cow = temp("words-cow");
    let (a_pkg, mdir1, image, g) = first_run("words-one", &cow, 0x22);
    let a = chain_of(&a_pkg);
    let file = overlay_path(&a.dir, &a.name);
    // a resumed run whose start package is removed before its end: its end says so
    let (mut ipl, mdir2) = harness("words-two", Some(options(&cow)));
    declare(&mdir2, &cow);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let config = ipl.system.chassis.config.clone();
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    assert_eq!(dbg.checkpoints.resume_overlays(std::slice::from_ref(&a), "the checkpoint", &mut |f| f(&mut unit), &DiskWrites::Discard, &config, &mdir2), Ok(1));
    for s in 0..0x100u64 {
        unit.write(0x180 + s, &sectors(0x55)).unwrap();
    }
    let b_pkg = save("b", &mut dbg, &mut ipl);
    drop(unit);
    std::fs::remove_file(&a_pkg).unwrap();
    let lines: Vec<String> = dbg.checkpoints.end_run(&DiskWrites::Discard, &config, &mdir2).into_iter().map(|l| l.unwrap()).collect();
    drop(dbg);
    drop(ipl);
    let s = scan(&cow, Some(&mdir1)).unwrap();
    assert_eq!((s.layers(), s.packages), (1, 1), "layer 1 named by none of the one package read (b)");
    let words = format!(
        "1 overlay layer(s) in {} ({} MiB they alone hold) are named by none of the 1 checkpoint package(s) read ({} layer(s) 1); a package kept elsewhere may name one, so they stay: \
         removing one is yours, with `qemu-img snapshot -d OVERLAY LAYER` while no run holds the overlay ({DOC})",
        cow.display(),
        mib(s.bytes()),
        file.display()
    );
    assert_eq!(s.bytes(), 0, "b's layer shares every cluster of layer 1: removing it alone frees nothing");
    assert_eq!(warning(&cow, &mdir1).as_deref(), Some(words.as_str()));
    assert!(lines.contains(&words), "the run's end says it: {lines:#?}");
    assert!(!words.contains("unused"), "it claims nothing of the layers but that no package read names them");
    // every package gone: both layers, and their space together
    std::fs::remove_file(&b_pkg).unwrap();
    let s = scan(&cow, Some(&mdir1)).unwrap();
    let w = warning(&cow, &mdir1).unwrap();
    assert!(w.starts_with(&format!("2 overlay layer(s) in {} ({} MiB they alone hold) are named by none of the 0 checkpoint package(s) read ({} layer(s) 1, 2)", cow.display(), mib(s.bytes()), file.display())), "{w}");
    assert!(s.bytes() >= 0x100 * 520 + 520, "{}", s.bytes());
    // a run's start says it, and removes nothing
    let before = std::fs::read(&file).unwrap();
    let (ipl, mdir3) = harness("words-three", Some(options(&cow)));
    drop(ipl);
    assert!(std::fs::read(&file).unwrap() == before, "no byte of the file changed");
    assert_eq!(layers(&file), ["1", "2"]);
    for d in [cow, mdir1, mdir2, mdir3] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A layer id is never given again once its layer is removed by hand.  Checkpoint b (layer 2)
/// is kept outside the directories the program reads and its package removed; layer 2 removed
/// from the file, as `qemu-img snapshot -d` does; a later run's checkpoint c takes layer 3, not
/// 2.  b's package, brought back, is refused ("its layer 2 is gone"), never stood on c's disk.
#[test]
fn a_removed_layers_id_is_never_given_again() {
    let (cow, archive) = (temp("reuse-cow"), temp("reuse-archive"));
    std::fs::create_dir_all(&archive).unwrap();
    let (a_pkg, mdir1, image, g) = first_run("reuse-one", &cow, 0x22);
    let a = chain_of(&a_pkg);
    let (b_pkg, mdir2) = resumed_run("reuse-two", &cow, &image, g, &a, 0x55, "b");
    let b = chain_of(&b_pkg);
    assert_eq!((a.layers.clone(), b.layers.clone()), (vec![1], vec![2]));
    let kept = archive.join("b.tar");
    std::fs::copy(&b_pkg, &kept).unwrap();
    std::fs::remove_file(&b_pkg).unwrap();
    let file = overlay_path(&a.dir, &a.name);
    assert!(warning(&cow, &mdir1).is_some_and(|w| w.contains(&format!("{} layer(s) 2", file.display()))));
    solstice_devices::qcow2::Qcow2::open(&file, true).unwrap().snapshot_delete("2").unwrap();
    assert!(warning(&cow, &mdir1).is_none());
    let (c_pkg, mdir3) = resumed_run("reuse-three", &cow, &image, g, &a, 0x77, "c");
    let c = chain_of(&c_pkg);
    assert_eq!(c.layers, vec![3], "a new id, above the one removed");
    assert_eq!(layers(&file), ["1", "3"]);
    assert_eq!(chain_byte(&c, &image, g, 0x180), 0x77);
    let b_again = chain_of(&kept);
    let why = b_again.refusal().expect("the archived package is refused");
    assert!(why.contains("its layer 2 is gone"), "{why}");
    for d in [cow, archive, mdir1, mdir2, mdir3] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A layer id is never given again when the overlay's file goes whole: its mark stays as a
/// tombstone keeping the highest id.  A run saves `zero` (no layer yet) and `a` (layer 1); a's
/// package is archived and its checkpoint deleted, so the run's end under discard keeps no
/// layer and removes the file.  zero resumed makes the file again: its first layer is 2, and
/// the archived a is refused ("its layer 1 is gone"), never stood on the new run's disk.
#[test]
fn an_id_is_never_given_again_once_the_file_went_whole() {
    let (cow, archive) = (temp("tomb-cow"), temp("tomb-archive"));
    std::fs::create_dir_all(&archive).unwrap();
    let (mut ipl, mdir1) = harness("tomb-one", Some(options(&cow)));
    declare(&mdir1, &cow);
    let (image, g) = image_of(&mdir1);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let config = ipl.system.chassis.config.clone();
    ipl.system.bus.disk_images = crate::assets::dasd_image_paths(&config, &mdir1);
    first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow.join("run1"), &DiskWrites::Discard, &config, &mdir1).unwrap();
    let zero = chain_of(&save("zero", &mut dbg, &mut ipl));
    unit.write(0x101, &sectors(0x11)).unwrap();
    let a_pkg = save("a", &mut dbg, &mut ipl);
    let a = chain_of(&a_pkg);
    assert_eq!((zero.layers.clone(), a.layers.clone()), (vec![], vec![1]));
    let archived = archive.join("a.tar");
    std::fs::copy(&a_pkg, &archived).unwrap();
    let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg: &mut dbg, paused: true };
    execute(Cp::Delete { name: "a".into() }, &mut cx).unwrap();
    drop(unit);
    ipl.system.chassis.debug = Some(dbg);
    let _ = end(&mut ipl);
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    let file = overlay_path(&a.dir, &a.name);
    assert!(!file.exists(), "no layer kept: the file went");
    assert_eq!(solstice_devices::cow::read_mark(&file).unwrap(), Some(solstice_devices::cow::Mark { high_water: 1 }), "its mark stays");
    let why = chain_of(&archived).refusal().expect("refused while the file is gone");
    assert!(why.contains("is gone"), "{why}");
    // zero resumed: the file made again where it was
    let (c_pkg, mdir2) = resumed_run("tomb-two", &cow, &image, g, &zero, 0x77, "c");
    let c = chain_of(&c_pkg);
    assert_eq!(overlay_path(&c.dir, &c.name), file);
    assert_eq!(c.layers, vec![2], "above the id the removed file gave");
    assert_eq!(layers(&file), ["2"]);
    assert_eq!(chain_byte(&c, &image, g, 0x180), 0x77);
    let why = chain_of(&archived).refusal().expect("the archived package is refused");
    assert!(why.contains("its layer 1 is gone"), "{why}");
    for d in [cow, archive, mdir1, mdir2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A fold cut short (its marker beside the image says fold, naming the run's last layer, which
/// no package names): that layer is not counted, and the image's next open completes the fold.
/// While the marker still says run (a run that has not folded its writes), the file is not
/// counted at all.
#[test]
fn the_layers_a_half_done_fold_needs_are_not_counted() {
    use solstice_devices::cow::Overlay;
    use solstice_devices::fold::{absolute, Marker, Phase};
    let cow = temp("fold-cow");
    let (ipl, mdir) = harness("unnamed-fold", Some(options(&cow)));
    declare(&mdir, &cow);
    drop(ipl);
    let (image, g) = image_of(&mdir);
    let dir = cow.join("run1").join("disks");
    let o = Overlay::create_over(&dir, "unit0", g.sectors, g.sector_size, Some(&image)).unwrap();
    o.set_persist(true);
    let mut base = DasdImage::open(&image, g, false).unwrap();
    o.write(0x101, &vec![0x66u8; g.sector_size], &mut |at, b| base.read_at(at, b)).unwrap();
    let chain = o.freeze().unwrap();
    drop(o);
    drop(base);
    let file = overlay_path(&dir, "unit0");
    let mut m = Marker {
        phase: Phase::Run { pid: 999_999 },
        image: absolute(&image),
        target: None,
        generation: solstice_devices::dasd::generation(&image),
        overlay_dir: absolute(&dir),
        overlay: "unit0".into(),
        geometry: g,
        borrowed: Vec::new(),
    };
    m.write().unwrap();
    m.disown();
    assert_eq!(scan(&cow, Some(&mdir)).unwrap().layers(), 0, "a run's file is not counted");
    m.phase = Phase::Fold { chain: chain.clone() };
    m.write().unwrap();
    let s = scan(&cow, Some(&mdir)).unwrap();
    assert_eq!(s.layers(), 0, "the fold's layer is named: {s:?}");
    assert_eq!(layers(&file), ["1"]);
    let img = DasdImage::open(&image, g, false).unwrap();
    assert!(img.fold_note().is_some_and(|n| n.contains("folded into")), "{:?}", img.fold_note());
    drop(img);
    let mut d = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    assert_eq!(d.read(0x101, 1).unwrap().data[0], 0x66, "the fold completed");
    drop(d);
    for d in [cow, mdir] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// `init NEW --from PACKAGE` notes NEW beside the overlay's file at once (not only at its boot
/// --resume): the package removed, the layer NEW's resume state names is not counted as named by
/// none.  A note that cannot be written refuses the init.
#[test]
fn init_from_notes_the_new_machine_and_its_layer_is_kept() {
    let cow = temp("init-cow");
    let (a_pkg, mdir1, _image, _g) = first_run("init-one", &cow, 0x22);
    let a = chain_of(&a_pkg);
    let file = overlay_path(&a.dir, &a.name);
    // the note cannot be written (a directory in its place): refused, saying where
    let blocked = temp("init-blocked");
    std::fs::create_dir_all(solstice_devices::cow::machines_path(&file).join("x")).unwrap();
    let e = crate::snapshot::init_from(blocked.to_str().unwrap(), a_pkg.to_str().unwrap(), false).unwrap_err();
    assert!(e.contains(&solstice_devices::cow::machines_path(&file).display().to_string()), "{e}");
    assert!(!crate::assets::storage(&blocked).join(crate::snapshot::RESUME_MANIFEST).exists(), "no resume state naming an unnoted layer");
    std::fs::remove_dir_all(solstice_devices::cow::machines_path(&file)).unwrap();
    let new = temp("init-new");
    crate::snapshot::init_from(new.to_str().unwrap(), a_pkg.to_str().unwrap(), false).unwrap();
    assert_eq!(noted_machines(&file), [solstice_devices::fold::absolute(&new)]);
    std::fs::remove_file(&a_pkg).unwrap();
    assert_eq!(scan(&cow, Some(&mdir1)).unwrap().layers(), 0);
    let resume = crate::assets::storage(&new).join(crate::snapshot::RESUME_MANIFEST);
    let m = Manifest::parse(&std::fs::read_to_string(&resume).unwrap()).unwrap();
    assert_eq!(m.chains[0].refusal(), None, "NEW still resumes");
    for d in [cow, new, blocked, mdir1] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A manifest naming `layers` of the overlay `unit0` in `dir`: its own chain, or (`nested`) a
/// stopped machine's, as a cold panic package nests it.
fn manifest_naming(dir: &Path, layers: &[u64], nested: bool) -> Vec<u8> {
    let c = ChainRef { image: dir.join("image"), dir: dir.to_path_buf(), name: "unit0".into(), layers: layers.to_vec(), generation: 0, sectors: 8, sector_size: 520 };
    let overlays = format!("\"overlays\": [{}]", c.to_json().dump());
    let text = if nested { format!("{{\"format\": 3, \"kind\": \"panic\", \"stop_state\": {{\"machine_state\": true, {overlays}}}}}") } else { format!("{{\"format\": 3, \"kind\": \"checkpoint\", {overlays}}}") };
    text.into_bytes()
}

/// The package scans read each package's manifest and no further, plain or gzip'd (a gzip that
/// fails is an error, not a package naming nothing), and read only the checkpoint directory and
/// each machine's snapshots and sessions: a package elsewhere in the machine directory, or a
/// stray archive in its cache, is not read.  A nested stopped machine's chain is read too.
#[test]
fn the_package_scans_read_manifests_only_where_packages_are_kept() {
    use crate::snapshot::{write_package, Member};
    let root = temp("scans");
    let (ipl, mdir) = harness("unnamed-scans", None);
    drop(ipl);
    let cow = root.join("cow");
    let overlays = root.join("ov");
    let machines = BTreeSet::from([key(&mdir)]);
    let man = |layers: &[u64], nested: bool| ("manifest.json".to_string(), Member::Bytes(manifest_naming(&overlays, layers, nested)));
    // a checkpoint: its manifest, then a state the scan never reads (cut short: the archive ends
    // inside it)
    let big = cow.join("run1").join("checkpoints").join("a");
    let (p, _) = write_package(&big, &[man(&[1], false), ("machine.state".to_string(), Member::Bytes(vec![7u8; 1 << 16]))], false).unwrap();
    let len = std::fs::metadata(&p).unwrap().len();
    std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_len(len - 40_000).unwrap();
    assert!(crate::snapshot::read_package(&p, &|_| true).is_err(), "the archive is cut short");
    // a snapshot of the machine, a nested stopped machine in a session's problem package, and
    // what is not read: a package at the machine directory's top, a stray archive in its cache
    write_package(&crate::assets::storage(&mdir).join(crate::snapshot::SNAPSHOTS).join("snapshot-x"), &[man(&[2], false)], false).unwrap();
    write_package(&mdir.join(crate::session::SESSIONS).join("s1").join("panic").join("panic-y"), &[man(&[3], true)], false).unwrap();
    write_package(&mdir.join("elsewhere"), &[man(&[4], false)], false).unwrap();
    std::fs::create_dir_all(mdir.join(crate::session::CACHE)).unwrap();
    std::fs::write(mdir.join(crate::session::CACHE).join("stray.tar"), b"not an archive").unwrap();
    let roots = BTreeSet::from([key(&cow), key(&crate::assets::storage(&mdir).join(crate::snapshot::SNAPSHOTS)), key(&mdir.join(crate::session::SESSIONS))]);
    let (names, read) = named(&roots, &machines).unwrap();
    let file = key(&overlay_path(&overlays, "unit0"));
    assert_eq!((names.get(&file).cloned(), read), (Some(BTreeSet::from([1, 2, 3])), 3), "{names:?}");
    // the same through scan: the checkpoint directory inside the machine directory, its cache not read
    declare(&mdir, &mdir);
    assert!(scan(&mdir, Some(&mdir)).is_ok(), "the stray archive in cache/ is not read");
    if solstice_host::tool::Tool::Gzip.found() {
        // gzip'd: read through gzip, stopped at the manifest
        let gz = root.join("gz");
        let (p, _) = write_package(&gz.join("b"), &[man(&[5], true), ("machine.state".to_string(), Member::Bytes(vec![9u8; 1 << 20]))], true).unwrap();
        assert!(p.display().to_string().ends_with(".tar.gz"));
        let (names, read) = named(&BTreeSet::from([key(&gz)]), &BTreeSet::new()).unwrap();
        assert_eq!((names.get(&file).cloned(), read), (Some(BTreeSet::from([5])), 1));
        // a gzip'd file gzip cannot read is an error
        std::fs::write(gz.join("bad.tar.gz"), [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 1, 2, 3]).unwrap();
        let e = named(&BTreeSet::from([key(&gz)]), &BTreeSet::new()).unwrap_err();
        assert!(e.contains("bad.tar.gz") && e.contains("-dc exited") && e.contains("cannot be known"), "{e}");
    }
    for d in [root, mdir] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A run that starts with a checkpoint directory whose overlays hold layers no package names
/// says so in its operator log; with every layer named it says nothing of the kind.
#[test]
fn a_run_starts_with_the_warning_of_unnamed_layers() {
    let cow = temp("start-cow");
    let (a_pkg, mdir1, _image, _g) = first_run("start-one", &cow, 0x22);
    let log = |mdir: &Path| std::fs::read_to_string(crate::session::current(mdir).unwrap().join("operator.log")).unwrap();
    let (ipl, mdir2) = harness("start-named", Some(options(&cow)));
    drop(ipl);
    assert!(!log(&mdir2).contains("named by none"), "{}", log(&mdir2));
    std::fs::remove_file(&a_pkg).unwrap();
    let (ipl, mdir3) = harness("start-unnamed", Some(options(&cow)));
    drop(ipl);
    let text = log(&mdir3);
    let line = text.lines().find(|l| l.contains("named by none")).unwrap_or_else(|| panic!("{text}"));
    assert!(line.contains("1 overlay layer(s)") && line.contains(&cow.display().to_string()) && line.contains(DOC), "{line}");
    for d in [cow, mdir1, mdir2, mdir3] {
        let _ = std::fs::remove_dir_all(d);
    }
}
