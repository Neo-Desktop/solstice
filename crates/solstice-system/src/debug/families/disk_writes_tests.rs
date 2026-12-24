//! `disk_writes` against a machine directory `init` made: its disk unit's image overlaid as the
//! first checkpoint save overlays it, written, a checkpoint's freeze, more writes, the unit
//! gone, and the run's end (`Chassis::end_debug`).

use std::path::{Path, PathBuf};

use solstice_devices::dasd::{generation, DasdImage, DasdUnit};
use solstice_devices::fold::{marker_path, read_marker, Phase};
use solstice_devices::{DiskGeometry, DiskUnit, Sectors};

use super::super::checkpoint::first_overlays;
use crate::debug::tests::harness;
use crate::debug::*;
use crate::snapshot::DiskRef;
use crate::stops::Class;
use crate::system::{Ipl, StopInfo};

fn temp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("solstice-disk-writes-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn sectors(byte: u8, n: usize) -> Sectors {
    Sectors { headers: vec![byte; 8 * n], data: vec![byte; 512 * n] }
}

/// The machine's disk unit 1 image and its geometry.
fn image_of(mdir: &Path) -> (PathBuf, DiskGeometry) {
    let config = crate::assets::load_chassis(mdir.to_str().unwrap()).unwrap();
    let image = PathBuf::from(&crate::assets::dasd_image_paths(&config, mdir).units[0].image);
    let len = crate::dasd::describe(&image.display().to_string()).unwrap().size;
    (image, DiskGeometry { sectors: len / 520, sector_size: 520, header_bytes: 8 })
}

/// A run with `policy`: the image overlaid by the first save's code, sectors written, frozen
/// (a checkpoint), written again.  Returns the run, its machine directory, the checkpoints'
/// directory, the image, its geometry and the unit (still attached: drop it to end the IPL).
fn overlaid_run(tag: &str, policy: DiskWrites) -> (Ipl<'static>, PathBuf, PathBuf, PathBuf, DiskGeometry, DasdUnit) {
    let cow = temp(&format!("{tag}-cow"));
    let options = DebugOptions { checkpoint_dir: Some(cow.clone()), api_listen: None, disk_writes: policy, ..DebugOptions::loopback() };
    let (ipl, mdir) = harness(&format!("dw-{tag}"), Some(options));
    let (image, g) = image_of(&mdir);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    unit.write(0x100, &sectors(0x11, 4)).unwrap(); // written before the overlay: in the image
    let config = ipl.system.chassis.config.clone();
    let dbg = ipl.system.chassis.debug.as_mut().unwrap();
    let policy = dbg.options.disk_writes.clone();
    let n = first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow.join("run"), &policy, &config, &mdir).unwrap();
    assert_eq!(n, 1);
    unit.write(0x101, &sectors(0x22, 2)).unwrap();
    unit.write(0x5000, &sectors(0x33, 1)).unwrap();
    dbg.checkpoints.overlays[0].1.freeze().unwrap();
    unit.write(0x102, &sectors(0, 1)).unwrap();
    unit.write_pattern(0x6000, 3, 0x44).unwrap();
    (ipl, mdir, cow, image, g, unit)
}

/// The disk the run left: what the test wrote, sector by sector.
fn check_disk(image: &Path, g: DiskGeometry) {
    let mut d = DasdUnit::on_image("6607-050", DasdImage::open(image, g, false).unwrap());
    let want = [(0x100, 0x11), (0x101, 0x22), (0x102, 0), (0x103, 0x11), (0x104, 0), (0x5000, 0x33), (0x6000, 0x44), (0x6002, 0x44), (0x6003, 0)];
    for (s, byte) in want {
        assert_eq!(d.read(s, 1).unwrap(), sectors(byte, 1), "{} sector {s:#x}", image.display());
    }
}

fn end(ipl: &mut Ipl<'static>) -> StopInfo {
    let mut stop = StopInfo::of(Class::Operator, "test");
    ipl.system.chassis.end_debug(&mut stop);
    stop
}

fn files(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |d| d.count())
}

/// Whether `dir` holds nothing but the marks of overlay files gone (each keeping the ids its
/// file gave), and at least one.
fn marks_alone(dir: &Path) -> bool {
    let names: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    !names.is_empty() && names.iter().all(|n| n.ends_with(".qcow2.overlay"))
}

/// Discard (the default): the image keeps what it held at the first save, its generation too;
/// no marker is written and the overlay's file goes with the run (its mark stays, keeping the
/// ids it gave).
#[test]
fn discarded_writes_leave_the_image_as_it_was_at_the_first_save() {
    let (mut ipl, mdir, cow, image, g, unit) = overlaid_run("discard", DiskWrites::Discard);
    let before = DiskRef::of("6607-050", image.to_str().unwrap()).unwrap();
    assert!(!marker_path(&image).exists(), "no marker under discard");
    drop(unit);
    assert!(end(&mut ipl).lines.iter().all(|l| l.label != "disks"));
    drop(ipl.system.chassis.debug.take());
    assert_eq!(DiskRef::of("6607-050", image.to_str().unwrap()).unwrap(), before, "the image as it was");
    let mut d = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    assert_eq!(d.read(0x101, 1).unwrap(), sectors(0x11, 1), "the overlay's write is gone");
    drop(d);
    assert!(marks_alone(&cow.join("run/disks")));
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// Keep: the run marker is written at the first save; at the run's end the writes are folded
/// into the image, its generation bumped (a snapshot from before the first save is refused),
/// the marker and the overlay's file gone (its mark stays).
#[test]
fn kept_writes_are_folded_into_the_image_at_the_run_end() {
    let (mut ipl, mdir, cow, image, g, unit) = overlaid_run("keep", DiskWrites::Keep);
    let snap = DiskRef::of("6607-050", image.to_str().unwrap()).unwrap();
    let m = read_marker(&image).unwrap().expect("the run marker");
    assert_eq!((m.phase.clone(), m.target.clone(), m.generation), (Phase::Run { pid: std::process::id() }, None, generation(&image)));
    drop(unit);
    let stop = end(&mut ipl);
    assert!(stop.lines.iter().all(|l| l.label != "disks"), "{:?}", stop.lines.iter().map(|l| &l.text).collect::<Vec<_>>());
    drop(ipl.system.chassis.debug.take());
    assert!(!marker_path(&image).exists());
    assert_eq!(generation(&image), snap.generation + 1);
    let why = snap.changed().expect("a snapshot from before the save is refused");
    assert!(why.contains("has been written since this snapshot"), "{why}");
    check_disk(&image, g);
    assert!(marks_alone(&cow.join("run/disks")), "the overlay's file went");
    let trace = std::fs::read_to_string(crate::session::current(&mdir).unwrap().join("trace.log")).unwrap_or_default();
    assert!(trace.contains("folded into"), "the trace says it");
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// New: a machine directory the machine can be pointed at -- its declaration naming
/// storage/dasd0.qcow2, the store copied, the image the original's size with the run's writes,
/// generation bumped -- and the original image untouched.
#[test]
fn new_writes_a_machine_directory_and_leaves_the_image_alone() {
    let to = temp("new-machine");
    let (mut ipl, mdir, cow, image, g, unit) = overlaid_run("new", DiskWrites::New(to.clone()));
    let before = DiskRef::of("6607-050", image.to_str().unwrap()).unwrap();
    let target = to.join("storage").join("dasd0.qcow2");
    assert_eq!(read_marker(&image).unwrap().unwrap().target, Some(target.clone()));
    ipl.system.chassis.config.debug.api_listen = "127.0.0.1:0".into();
    drop(unit);
    let stop = end(&mut ipl);
    assert!(stop.lines.iter().all(|l| l.label != "disks"), "{:?}", stop.lines.iter().map(|l| &l.text).collect::<Vec<_>>());
    drop(ipl.system.chassis.debug.take());
    assert_eq!(DiskRef::of("6607-050", image.to_str().unwrap()).unwrap(), before, "the original is untouched");
    assert!(!marker_path(&image).exists() && !marker_path(&target).exists());
    let config = crate::assets::load_chassis(to.to_str().unwrap()).expect("the new declaration loads");
    assert_eq!(config.disk_units[0].image, "storage/dasd0.qcow2");
    assert_eq!(config.debug, crate::config::DebugSection::default(), "no debugger in the new machine");
    assert_eq!(crate::assets::dasd_image_paths(&config, &to).units[0].image, target.display().to_string());
    let unit = |p: &Path| crate::dasd::describe(&p.display().to_string()).unwrap().size;
    assert_eq!(unit(&target), unit(&image), "the original's size");
    assert_eq!(generation(&target), before.generation + 1);
    assert_eq!(std::fs::read(crate::assets::nv_store(&to)).unwrap(), std::fs::read(crate::assets::nv_store(&mdir)).unwrap(), "the store copied");
    check_disk(&target, g);
    let _ = std::fs::remove_dir_all(to);
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// A fold that cannot run at the run's end (the image still held) is said in the STOP block and
/// left with its marker; the image's next open finishes it.
#[test]
fn a_fold_left_at_the_run_end_is_finished_by_the_next_open() {
    let (mut ipl, mdir, cow, image, g, unit) = overlaid_run("left", DiskWrites::Keep);
    let gen = generation(&image);
    let stop = end(&mut ipl); // the unit still holds the image
    let line = stop.lines.iter().find(|l| l.label == "disks").expect("the STOP block says it");
    assert!(line.text.contains("the next open of the image finishes it"), "{}", line.text);
    drop(ipl.system.chassis.debug.take());
    drop(unit);
    let m = read_marker(&image).unwrap().expect("the marker stays");
    assert!(matches!(m.phase, Phase::Fold { ref chain } if chain.len() == 1), "{m:?}");
    assert_eq!(files(&cow.join("run/disks")), 2, "the overlay's file stays, and its mark");
    let img = DasdImage::open(&image, g, false).unwrap();
    assert!(img.fold_note().unwrap().contains("folded into"));
    drop(img);
    assert_eq!(generation(&image), gen + 1);
    check_disk(&image, g);
    assert!(marks_alone(&cow.join("run/disks")));
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// An IPL settles the marker before its placement reads the image: the fold left at the run's
/// end is finished first, so what is placed is the folded disk.
#[test]
fn an_ipl_finishes_a_fold_left_before_its_placement_reads_the_image() {
    let (mut ipl, mdir, cow, image, g, unit) = overlaid_run("left-ipl", DiskWrites::Keep);
    let gen = generation(&image);
    end(&mut ipl); // the unit still holds the image: the fold is left
    drop(ipl.system.chassis.debug.take());
    drop(unit);
    assert!(read_marker(&image).unwrap().is_some(), "the marker stays");
    ipl.system.bus.disk_images = crate::assets::dasd_image_paths(&ipl.system.chassis.config, &mdir);
    ipl.system.settle_disks().unwrap();
    assert!(read_marker(&image).unwrap().is_none(), "the fold is finished");
    assert_eq!(generation(&image), gen + 1);
    check_disk(&image, g);
    assert!(marks_alone(&cow.join("run/disks")));
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// The policy's refusals: its names, `new` without a directory or into a non-empty one, a kept
/// policy without checkpoints -- at the debugger's start and at the first save.
#[test]
fn disk_writes_refusals_are_said() {
    assert_eq!(DiskWrites::parse("keep", None), Ok(DiskWrites::Keep));
    assert_eq!(DiskWrites::parse("new", Some(Path::new("d"))), Ok(DiskWrites::New("d".into())));
    assert!(DiskWrites::parse("new", None).unwrap_err().contains("name it"));
    assert!(DiskWrites::parse("keep", Some(Path::new("d"))).unwrap_err().contains("for \"new\" only"));
    assert!(DiskWrites::parse("fold", None).unwrap_err().contains("discard, keep or new"));
    assert_eq!(DiskWrites::default(), DiskWrites::Discard);
    assert!(DiskWrites::Keep.refusal(None).unwrap().contains("name a checkpoints directory too"));
    assert_eq!(DiskWrites::Discard.refusal(None), None);
    let full = temp("full");
    std::fs::create_dir_all(&full).unwrap();
    assert_eq!(DiskWrites::New(full.clone()).refusal(Some(Path::new("c"))), None, "an empty directory");
    std::fs::write(full.join("x"), b"x").unwrap();
    let why = DiskWrites::New(full.clone()).refusal(Some(Path::new("c"))).unwrap();
    assert!(why.contains("is not empty"), "{why}");
    // at the start
    let cow = temp("refused-cow");
    let options = DebugOptions { checkpoint_dir: Some(cow.clone()), api_listen: None, disk_writes: DiskWrites::New(full.clone()), ..DebugOptions::loopback() };
    let (mut ipl, mdir) = harness("dw-refused", None);
    let e = ipl.system.chassis.start_debug(options.clone()).unwrap_err();
    assert!(e.to_string().contains("is not empty"), "{e}");
    // at the first save: the directory filled after the start
    std::fs::remove_file(full.join("x")).unwrap();
    ipl.system.chassis.start_debug(options).unwrap();
    std::fs::write(full.join("x"), b"x").unwrap();
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg: &mut dbg, paused: true };
    let e = super::super::checkpoint::execute(super::super::checkpoint::Command::Save { name: "a".into() }, &mut cx).unwrap_err();
    assert!(e.kind == "refused" && e.message.contains("is not empty"), "{e:?}");
    assert!(!dbg.checkpoints.overlaid());
    drop(dbg);
    drop(ipl);
    let _ = std::fs::remove_dir_all(full);
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// The run's end refuses what it cannot fold, leaving the run marker (no longer this process's,
/// so the image is refused here too): an image written outside the overlay during the run, and
/// a fold marker that cannot be written.
#[test]
fn a_run_end_that_cannot_fold_leaves_the_image_refused() {
    for case in ["written", "marker"] {
        let (mut ipl, mdir, cow, image, g, unit) = overlaid_run(&format!("cannot-{case}"), DiskWrites::Keep);
        let gen = generation(&image);
        let tmp = PathBuf::from(format!("{}.tmp", marker_path(&image).display()));
        if case == "written" {
            std::fs::write(solstice_devices::dasd::generation_path(&image), format!("{}\n", gen + 1)).unwrap();
        } else {
            std::fs::create_dir(&tmp).unwrap(); // the marker's rewrite cannot be renamed into place
        }
        drop(unit);
        let stop = end(&mut ipl);
        let line = stop.lines.iter().find(|l| l.label == "disks").expect("the STOP block says it");
        let said = if case == "written" { "written outside the overlay" } else { "the fold's marker could not be written" };
        assert!(line.text.contains(said), "{case}: {}", line.text);
        assert!(matches!(read_marker(&image).unwrap().unwrap().phase, Phase::Run { .. }), "{case}: the run marker stays");
        let e = DasdImage::open(&image, g, false).unwrap_err().to_string();
        assert!(e.contains("ended without folding"), "{case}: {e}");
        drop(ipl.system.chassis.debug.take());
        assert!(files(&cow.join("run/disks")) > 0, "{case}: the overlay's files stay");
        let _ = std::fs::remove_dir(&tmp);
        let _ = std::fs::remove_dir_all(cow);
        let _ = std::fs::remove_dir_all(mdir);
    }
}

/// New: a new machine directory that cannot be written at the run's end folds nothing (the
/// original untouched, refused until its marker goes); one that would lack a disk unit, or
/// name an image the declaration does not, is refused at the first save.
#[test]
fn a_new_machine_directory_is_whole_or_refused() {
    let to = temp("new-blocked");
    let (mut ipl, mdir, cow, image, g, unit) = overlaid_run("new-blocked", DiskWrites::New(to.clone()));
    let before = DiskRef::of("6607-050", image.to_str().unwrap()).unwrap();
    std::fs::write(&to, b"a file where the directory goes").unwrap();
    drop(unit);
    let stop = end(&mut ipl);
    let line = stop.lines.iter().find(|l| l.label == "disks").expect("the STOP block says it");
    assert!(line.text.contains("each image is refused until its marker is removed"), "{}", line.text);
    assert_eq!(DiskRef::of("6607-050", image.to_str().unwrap()).unwrap(), before, "the original is untouched");
    assert!(DasdImage::open(&image, g, false).is_err(), "refused until the marker is removed");
    drop(ipl.system.chassis.debug.take());
    let _ = std::fs::remove_file(&to);
    let _ = std::fs::remove_dir_all(&cow);
    std::fs::remove_file(marker_path(&image)).unwrap();
    // the first save's refusals
    let mut config = ipl.system.chassis.config.clone();
    let o = solstice_devices::cow::Overlay::create(&cow.join("o"), "u", g.sectors, g.sector_size).unwrap();
    let policy = DiskWrites::New(to.clone());
    let e = super::mark(&policy, &config, &mdir, &[(cow.join("elsewhere.img"), o.clone())]).unwrap_err();
    assert!(e.contains("is not a declared disk unit's image"), "{e}");
    let mut second = config.disk_units[0].clone();
    second.number = 2;
    second.image = "storage/other.img".into();
    second.load_source = false;
    config.disk_units.push(second);
    let e = super::mark(&policy, &config, &mdir, &[(image.clone(), o.clone())]).unwrap_err();
    assert!(e.contains("1 of the machine's 2 disk units are overlaid"), "{e}");
    assert!(!marker_path(&image).exists(), "no marker written");
    drop(o);
    drop(ipl);
    let _ = std::fs::remove_file(marker_path(&image));
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// A run marker that cannot be written at the first save takes the overlays off again: the
/// unit writes its image, no marker, no overlay file left.
#[test]
fn a_run_marker_that_cannot_be_written_takes_the_overlays_off() {
    let cow = temp("unmarked-cow");
    let options = DebugOptions { checkpoint_dir: Some(cow.clone()), api_listen: None, disk_writes: DiskWrites::Keep, ..DebugOptions::loopback() };
    let (ipl, mdir) = harness("dw-unmarked", Some(options));
    let (image, g) = image_of(&mdir);
    let tmp = PathBuf::from(format!("{}.tmp", marker_path(&image).display()));
    std::fs::create_dir(&tmp).unwrap();
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let config = ipl.system.chassis.config.clone();
    let dbg = ipl.system.chassis.debug.as_mut().unwrap();
    let e = first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow.join("run"), &DiskWrites::Keep, &config, &mdir).unwrap_err();
    assert!(e.contains(&marker_path(&image).display().to_string()), "{e}");
    assert!(!dbg.checkpoints.overlaid() && unit.detach_overlay().is_none(), "the overlay is off");
    assert!(!marker_path(&image).exists());
    assert_eq!(files(&cow.join("run/disks")), 0, "the overlay's files went");
    drop(unit);
    drop(ipl);
    let _ = std::fs::remove_dir(&tmp);
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}
