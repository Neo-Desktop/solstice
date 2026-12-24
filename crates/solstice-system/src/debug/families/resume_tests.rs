//! Checkpoints resumed in a later run: the package's chains stood on again over a machine
//! directory `init` made, the disk writes policy applying at that run's end, and each refusal.

use std::path::{Path, PathBuf};

use solstice_devices::dasd::{generation, DasdImage, DasdUnit};
use solstice_devices::{DiskGeometry, DiskUnit, Sectors, StorageUnit};
use solstice_formats::json::Value;

use super::first_overlays;
use super::Command as Cp;
use crate::debug::tests::harness;
use crate::debug::*;
use crate::snapshot::{ChainRef, Manifest, Resume};
use crate::stops::Class;
use crate::system::{Ipl, StopInfo};

fn temp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("solstice-resume-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn sectors(byte: u8) -> Sectors {
    Sectors { headers: vec![byte; 8], data: vec![byte; 512] }
}

/// The machine's disk unit 1 image and its geometry.
fn image_of(mdir: &Path) -> (PathBuf, DiskGeometry) {
    let config = crate::assets::load_chassis(mdir.to_str().unwrap()).unwrap();
    let image = PathBuf::from(&crate::assets::dasd_image_paths(&config, mdir).units[0].image);
    let len = std::fs::metadata(&image).unwrap().len();
    (image, DiskGeometry { sectors: len / 520, sector_size: 520, header_bytes: 8 })
}

fn options(cow: &Path, policy: DiskWrites) -> DebugOptions {
    DebugOptions { checkpoint_dir: Some(cow.to_path_buf()), api_listen: None, disk_writes: policy, ..DebugOptions::loopback() }
}

fn end(ipl: &mut Ipl<'static>) -> StopInfo {
    let mut stop = StopInfo::of(Class::Operator, "test");
    ipl.system.chassis.end_debug(&mut stop);
    stop
}

/// The manifest of the package at `p`.
fn manifest(p: &Path) -> Manifest {
    let members = crate::snapshot::read_package(p, &|n| n == "manifest.json").unwrap();
    let text = members.into_iter().find(|(n, _)| n == "manifest.json").and_then(|(_, d)| d).unwrap();
    Manifest::parse(&String::from_utf8(text).unwrap()).unwrap()
}

/// A run that wrote sector 0x100 to the image, overlaid the disk, wrote 0x101, saved checkpoint
/// `a`, wrote 0x102 and ended under discard: the package and the layer it stands on stay.
struct Discarded {
    package: PathBuf,
    chain: ChainRef,
    step: crate::run::Step,
    image: PathBuf,
    g: DiskGeometry,
    /// Sector 0x102 as the image held it before the run.
    blank: Sectors,
    mdir: PathBuf,
}

fn discarded_run(tag: &str, cow: &Path) -> Discarded {
    let (mut ipl, mdir) = harness(tag, Some(options(cow, DiskWrites::Discard)));
    let (image, g) = image_of(&mdir);
    let blank = {
        let mut u = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
        u.read(0x102, 1).unwrap()
    };
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    unit.write(0x100, &sectors(0x11)).unwrap();
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let config = ipl.system.chassis.config.clone();
    // the images the IPL's bus names (the harness builds no bus)
    ipl.system.bus.disk_images = crate::assets::dasd_image_paths(&config, &mdir);
    first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow.join("disks-of-run1"), &DiskWrites::Discard, &config, &mdir).unwrap();
    unit.write(0x101, &sectors(0x22)).unwrap();
    let saved = {
        let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg: &mut dbg, paused: true };
        match super::execute(Cp::Save { name: "a".into() }, &mut cx) {
            Ok(Reply::Value(v)) => v,
            other => panic!("{other:?}"),
        }
    };
    let package = PathBuf::from(saved.get("saved").and_then(|s| s.get("package")).and_then(Value::as_str).unwrap());
    unit.write(0x102, &sectors(0x33)).unwrap(); // after the save: not the checkpoint's
    drop(unit);
    ipl.system.chassis.debug = Some(dbg);
    let stop = end(&mut ipl);
    assert!(stop.lines.iter().all(|l| l.label != "disks"));
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    assert!(package.is_file(), "the package outlives its run under discard");
    // format 3: a build that reads chains of layer files (formats 1 and 2) refuses it by format
    let members = crate::snapshot::read_package(&package, &|n| n == "manifest.json").unwrap();
    let text = String::from_utf8(members.into_iter().find_map(|(_, d)| d).unwrap()).unwrap();
    assert_eq!(solstice_formats::json::parse(&text).unwrap().get("format").and_then(Value::as_i64), Some(3));
    let m = manifest(&package);
    assert_eq!(m.chains.len(), 1);
    let chain: ChainRef = m.chains[0].clone();
    assert_eq!((chain.layers.clone(), chain.generation), (vec![1], generation(&image)));
    assert_eq!(chain.refusal(), None);
    Discarded { package, chain, step: m.step, image, g, blank, mdir }
}

/// The files in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = dir.read_dir().unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// A checkpoint saved over an overlaid disk, its run ended under discard: the package and the
/// layers it stands on stay.  `init --from` makes a machine of it, and a later run stands the
/// disk on its chain again -- the writes before the save seen, those after it not -- and under
/// keep folds its own writes into the image at its end.  The image's generation then moved, so
/// the first package is refused, saying why.
#[test]
fn a_checkpoint_resumes_in_a_later_run_and_a_fold_after_it_refuses_the_package() {
    let (cow1, cow2, made) = (temp("cow1"), temp("cow2"), temp("made"));
    // run 1: discard
    let Discarded { package, chain, step, image, g, blank, mdir } = discarded_run("rs-one", &cow1);
    assert_eq!(names(&chain.dir), ["unit0.qcow2", "unit0.qcow2.overlay"], "the overlay's file, for the chain's layer");
    assert_eq!(solstice_devices::cow::missing_layers(&chain.dir, "unit0", &chain.layers), None, "the chain's layer kept");

    // init --from: a machine whose resume names the chain
    let lines = crate::snapshot::init_from(made.to_str().unwrap(), package.to_str().unwrap(), false).unwrap();
    assert!(lines.iter().any(|l| l.contains("copy-on-write overlay chain(s) the debugger keeps")), "{lines:?}");
    let resume = crate::snapshot::resume_from(&made).unwrap();
    assert_eq!((resume.chains.clone(), resume.from.as_str()), (vec![chain.clone()], format!("the checkpoint a taken at step {step}").as_str()));
    assert!(resume.panel.is_some(), "a checkpoint's panel record travels");

    // run 2: keep; the disk stood on the chain again
    let (mut ipl, mdir2) = harness("rs-two", Some(options(&cow2, DiskWrites::Keep)));
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let config = ipl.system.chassis.config.clone();
    let dbg = ipl.system.chassis.debug.as_mut().unwrap();
    let n = dbg.checkpoints.resume_overlays(&resume.chains, &resume.from, &mut |f| f(&mut unit), &DiskWrites::Keep, &config, &mdir2).unwrap();
    assert_eq!(n, 1);
    assert_eq!(unit.read(0x100, 1).unwrap(), sectors(0x11), "written before the overlay");
    assert_eq!(unit.read(0x101, 1).unwrap(), sectors(0x22), "the checkpoint's layer");
    assert_eq!(unit.read(0x102, 1).unwrap(), blank, "written after the save: not the checkpoint's");
    unit.write(0x103, &sectors(0x44)).unwrap();
    drop(unit);
    let stop = end(&mut ipl);
    assert!(stop.lines.iter().all(|l| l.label != "disks"), "{:?}", stop.lines.iter().map(|l| &l.text).collect::<Vec<_>>());
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    assert_eq!(generation(&image), chain.generation + 1, "the fold moved the image on");
    let mut d = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    assert_eq!((d.read(0x101, 1).unwrap(), d.read(0x102, 1).unwrap(), d.read(0x103, 1).unwrap()), (sectors(0x22), blank, sectors(0x44)));
    drop(d);
    // the first package is refused now: its image was written
    let why = chain.refusal().expect("refused");
    assert!(why.contains(&format!("is at generation {}; the overlay chain this state stands on was laid over generation {}", chain.generation + 1, chain.generation)) && why.contains("disk_writes = \"keep\""), "{why}");
    assert_eq!(crate::snapshot::resume_from(&made).unwrap_err(), why);
    for d in [cow1, cow2, made, mdir, mdir2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Under keep the run's checkpoints go with the fold: the images they were saved over moved on.
#[test]
fn a_fold_at_the_run_end_removes_the_runs_checkpoints() {
    let cow = temp("keep-cow");
    let (mut ipl, mdir) = harness("rs-keep", Some(options(&cow, DiskWrites::Keep)));
    let (image, g) = image_of(&mdir);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let config = ipl.system.chassis.config.clone();
    first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow.join("disks-of-run"), &DiskWrites::Keep, &config, &mdir).unwrap();
    unit.write(0x101, &sectors(0x22)).unwrap();
    {
        let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg: &mut dbg, paused: true };
        super::execute(Cp::Save { name: "a".into() }, &mut cx).unwrap();
    }
    let package = dbg.checkpoints.table["a"].package.clone();
    assert!(package.is_file());
    drop(unit);
    ipl.system.chassis.debug = Some(dbg);
    let stop = end(&mut ipl);
    assert!(stop.lines.iter().all(|l| l.label != "disks"));
    let trace = std::fs::read_to_string(crate::session::current(&mdir).unwrap().join("trace.log")).unwrap();
    assert!(trace.contains("the run's 1 checkpoint(s) are removed: the DASD images they were saved over have been written"), "{trace}");
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    assert!(!package.exists());
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// A state that cannot be read is refused before any disk stands on a chain: under keep no
/// marker is written beside the image, so the run's end folds nothing into it.
#[test]
fn a_state_that_cannot_be_read_stands_no_disk_on_a_chain() {
    let cow = temp("unread-cow");
    let (mut ipl, mdir) = harness("rs-unread", Some(options(&cow, DiskWrites::Keep)));
    let (image, g) = image_of(&mdir);
    let bytes = ipl.state_file().unwrap().to_bytes();
    let p = solstice_formats::state::Parsed::parse(&bytes).unwrap();
    let mut f = solstice_formats::state::File::new();
    for s in &p.sections {
        let payload = if s.tag == "SYS_" { s.payload[..s.payload.len() - 1].to_vec() } else { s.payload.to_vec() };
        f.add(&s.tag, s.version, payload).unwrap();
    }
    let chain = ChainRef { image: image.clone(), dir: cow.join("disks"), name: "unit0".into(), layers: Vec::new(), generation: generation(&image), sectors: g.sectors, sector_size: 520 };
    let resume = Resume { chains: vec![chain], ..Resume::state("the checkpoint x taken at step 0", f.to_bytes()) };
    let why = ipl.restore(&resume).unwrap_err().0;
    assert!(why.starts_with("the snapshot cannot be resumed"), "{why}");
    assert!(!ipl.system.chassis.debug.as_ref().unwrap().checkpoints.overlaid(), "no overlay");
    assert!(!solstice_devices::fold::marker_path(&image).exists(), "no marker");
    drop(ipl);
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// Each refusal of standing a resumed machine's disks on a package's chains: no debugger, a
/// debugger without checkpoints, a chain whose image is not this machine's, a disk image no
/// chain names, a layer gone, the image written since.
#[test]
fn a_resume_over_chains_is_refused_unless_every_disk_can_stand_on_its_chain() {
    let cow = temp("refusals-cow");
    // no debugger, then one without checkpoints
    for (tag, debug, says) in [
        ("rs-nodbg", None, "which the debugger keeps -- the machine file needs [debug] with an endpoint"),
        ("rs-nocp", Some(DebugOptions { api_listen: None, ..DebugOptions::loopback() }), "the machine file's [debug] needs checkpoints = \"DIR\""),
    ] {
        let (mut ipl, mdir) = harness(tag, debug);
        let (image, _) = image_of(&mdir);
        let state = ipl.state_file().unwrap().to_bytes();
        let chain = ChainRef { image, dir: cow.clone(), name: "unit0".into(), layers: vec![1], generation: 0, sectors: 8, sector_size: 520 };
        let resume = Resume { chains: vec![chain], ..Resume::state("the checkpoint x taken at step 0", state) };
        let why = ipl.restore(&resume).unwrap_err().0;
        assert!(why.starts_with("the checkpoint x taken at step 0 cannot be resumed: its disks stand on copy-on-write overlay chains") && why.contains(says), "{why}");
        drop(ipl);
        let _ = std::fs::remove_dir_all(mdir);
    }
    // the chains checked against the units and the images
    let (ipl, mdir) = harness("rs-chains", Some(options(&cow, DiskWrites::Discard)));
    let (image, g) = image_of(&mdir);
    let config = ipl.system.chassis.config.clone();
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let disks = cow.join("disks");
    let o = solstice_devices::cow::Overlay::create(&disks, "unit0", g.sectors, 520).unwrap();
    let mut store = solstice_devices::dasd::Store::open(&image, false).unwrap();
    o.write(1, &vec![5u8; 520], &mut |off, buf| store.read_at(off, buf)).unwrap();
    drop(store);
    let layers = o.freeze().unwrap();
    o.release(&layers.iter().copied().collect());
    drop(o);
    let good = ChainRef { image: image.clone(), dir: disks.clone(), name: "unit0".into(), layers, generation: generation(&image), sectors: g.sectors, sector_size: 520 };
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let mut try_with = |chains: &[ChainRef], unit: Option<&mut DasdUnit>| {
        let mut unit = unit;
        let r = dbg.checkpoints.resume_overlays(chains, "the package", &mut |f| {
            if let Some(u) = unit.as_deref_mut() {
                f(u)
            }
        }, &DiskWrites::Discard, &config, &mdir);
        r.unwrap_err()
    };
    let why = try_with(std::slice::from_ref(&good), None);
    assert!(why.contains(&format!("the package: no disk unit of this machine has the image {}", image.display())), "{why}");
    let other = ChainRef { image: cow.join("other.img"), ..good.clone() };
    let why = try_with(&[other], Some(&mut unit));
    assert!(why.contains(&format!("the package names no overlay chain for the disk image {}", image.display())), "{why}");
    let gone = ChainRef { layers: vec![1, 2], ..good.clone() };
    let why = try_with(&[gone], Some(&mut unit));
    assert!(why.contains(&format!("the overlay {}: its layer 2 is gone", disks.join("unit0.qcow2").display())) && why.contains(&image.display().to_string()), "{why}");
    let moved = ChainRef { generation: good.generation + 7, ..good.clone() };
    let why = try_with(&[moved], Some(&mut unit));
    assert!(why.contains("the image has been written since"), "{why}");
    assert!(!unit.describe().contains("overlay"), "nothing attached by a refusal: {}", unit.describe());
    // and the good chain stands, over a lock its run left when it ended: taken over, and said
    let ended = 999_999;
    assert!(!solstice_host::process::process_alive(ended), "pid {ended} names no process");
    std::fs::write(disks.join("unit0.qcow2.lock"), format!("solstice pid {ended} holds it\n")).unwrap();
    assert_eq!(dbg.checkpoints.resume_overlays(&[good], "the package", &mut |f| f(&mut unit), &DiskWrites::Discard, &config, &mdir), Ok(1));
    let notes = dbg.checkpoints.lock_notes();
    assert!(notes.len() == 1 && notes[0].contains("STALE LOCK"), "{notes:?}");
    assert_eq!(unit.read(1, 1).unwrap().data, vec![5u8; 512]);
    drop(unit);
    drop(dbg);
    drop(ipl);
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// Under new, a run resumed from a checkpoint writes the new machine directory from the whole
/// chain and leaves the checkpoint's layers, which another run's package holds: the original
/// image is not written, so that package still resumes.
#[test]
fn a_resumed_run_writing_a_new_machine_leaves_the_checkpoints_layers() {
    let (cow1, cow2, after) = (temp("new-cow1"), temp("new-cow2"), temp("new-after"));
    let Discarded { chain, image, g, blank, mdir, .. } = discarded_run("rs-new-one", &cow1);
    let (mut ipl, mdir2) = harness("rs-new-two", Some(options(&cow2, DiskWrites::New(after.clone()))));
    // as `init --from` declares it: the disk unit's image is the package's
    ipl.system.chassis.config.disk_units[0].image = image.display().to_string();
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let config = ipl.system.chassis.config.clone();
    let dbg = ipl.system.chassis.debug.as_mut().unwrap();
    let n = dbg.checkpoints.resume_overlays(std::slice::from_ref(&chain), "the checkpoint a", &mut |f| f(&mut unit), &DiskWrites::New(after.clone()), &config, &mdir2).unwrap();
    assert_eq!(n, 1);
    unit.write(0x103, &sectors(0x44)).unwrap();
    drop(unit);
    let stop = end(&mut ipl);
    assert!(stop.lines.iter().all(|l| l.label != "disks"), "{:?}", stop.lines.iter().map(|l| &l.text).collect::<Vec<_>>());
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    let written = after.join("storage/dasd0.qcow2");
    let mut d = DasdUnit::on_image("6607-050", DasdImage::open(&written, g, false).unwrap());
    assert_eq!((d.read(0x100, 1).unwrap(), d.read(0x101, 1).unwrap(), d.read(0x102, 1).unwrap(), d.read(0x103, 1).unwrap()), (sectors(0x11), sectors(0x22), blank, sectors(0x44)));
    drop(d);
    assert_eq!(generation(&image), chain.generation, "the original image is not written");
    assert_eq!(names(&chain.dir), ["unit0.qcow2", "unit0.qcow2.machines", "unit0.qcow2.overlay"], "the checkpoint's layer stays, and the note naming the machine that resumed it");
    assert_eq!(solstice_devices::cow::missing_layers(&chain.dir, "unit0", &chain.layers), None);
    assert!(solstice_devices::cow::missing_layers(&chain.dir, "unit0", &[chain.layers[0] + 1]).is_some(), "the resumed run's own went with the fold");
    assert_eq!(chain.refusal(), None, "the first package still resumes");
    for d in [cow1, cow2, after, mdir, mdir2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Under keep a fold that cannot be made leaves the run's checkpoints: nothing was written.
#[test]
fn a_fold_that_fails_keeps_the_runs_checkpoints() {
    let cow = temp("keep-fail-cow");
    let (mut ipl, mdir) = harness("rs-keep-fail", Some(options(&cow, DiskWrites::Keep)));
    let (image, g) = image_of(&mdir);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let config = ipl.system.chassis.config.clone();
    first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow.join("disks-of-run"), &DiskWrites::Keep, &config, &mdir).unwrap();
    unit.write(0x101, &sectors(0x22)).unwrap();
    {
        let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg: &mut dbg, paused: true };
        super::execute(Cp::Save { name: "a".into() }, &mut cx).unwrap();
    }
    let package = dbg.checkpoints.table["a"].package.clone();
    drop(unit);
    // the image written outside the overlay during the run: the fold is refused
    let at = generation(&image);
    std::fs::write(solstice_devices::dasd::generation_path(&image), format!("{}\n", at + 3)).unwrap();
    ipl.system.chassis.debug = Some(dbg);
    let stop = end(&mut ipl);
    assert!(stop.lines.iter().any(|l| l.label == "disks"), "the fold's refusal is in the STOP block");
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    assert!(package.is_file(), "the package stays with the overlay and its marker");
    let _ = std::fs::remove_file(solstice_devices::fold::marker_path(&image));
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(mdir);
}

/// A run's first checkpoint, saved before any disk write, stands on no layer; under discard the
/// run's end leaves no layer and the overlay's file goes, and the package still resumes: the disk
/// stands on the image as it was at the save, and a directory made again for it goes at the end.
#[test]
fn a_first_checkpoint_saved_before_any_disk_write_resumes_after_its_run() {
    let (cow, cow2) = (temp("empty-cow"), temp("empty-cow2"));
    let (mut ipl, mdir) = harness("rs-empty", Some(options(&cow, DiskWrites::Discard)));
    let (image, g) = image_of(&mdir);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let blank = unit.read(0x102, 1).unwrap();
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let config = ipl.system.chassis.config.clone();
    ipl.system.bus.disk_images = crate::assets::dasd_image_paths(&config, &mdir);
    first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow.join("disks-of-run1"), &DiskWrites::Discard, &config, &mdir).unwrap();
    let saved = {
        let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg: &mut dbg, paused: true };
        match super::execute(Cp::Save { name: "a".into() }, &mut cx) {
            Ok(Reply::Value(v)) => v,
            other => panic!("{other:?}"),
        }
    };
    let package = PathBuf::from(saved.get("saved").and_then(|s| s.get("package")).and_then(Value::as_str).unwrap());
    unit.write(0x102, &sectors(0x33)).unwrap(); // after the save: not the checkpoint's
    drop(unit);
    ipl.system.chassis.debug = Some(dbg);
    let _stop = end(&mut ipl);
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    assert!(package.is_file(), "the package outlives its run under discard");
    let chain: ChainRef = manifest(&package).chains[0].clone();
    assert_eq!(chain.layers, Vec::<u64>::new(), "saved before any write: no layer");
    assert!(!solstice_devices::cow::overlay_path(&chain.dir, &chain.name).exists(), "no layer kept: the overlay's file went");
    assert_eq!(chain.refusal(), None, "a checkpoint over the untouched image is resumable");
    // its run's directory is gone (the chain needs nothing in it)
    let _ = std::fs::remove_dir_all(&chain.dir);
    // a later run stands the disk on it: the image as it was at the save
    let (mut ipl, mdir2) = harness("rs-empty-two", Some(options(&cow2, DiskWrites::Discard)));
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let config = ipl.system.chassis.config.clone();
    let dbg = ipl.system.chassis.debug.as_mut().unwrap();
    assert_eq!(dbg.checkpoints.resume_overlays(std::slice::from_ref(&chain), "the checkpoint a", &mut |f| f(&mut unit), &DiskWrites::Discard, &config, &mdir2), Ok(1));
    assert_eq!(unit.read(0x102, 1).unwrap(), blank, "written after the save: not the checkpoint's");
    unit.write(0x103, &sectors(0x44)).unwrap();
    drop(unit);
    let _stop = end(&mut ipl);
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    assert_eq!(generation(&image), chain.generation, "the image is not written");
    assert_eq!(chain.refusal(), None, "and the package resumes again");
    assert!(!chain.dir.exists(), "the directory the resumed run made for the chain goes with it, empty");
    for d in [cow, cow2, mdir, mdir2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Two checkpoints of one run, `a` and then `b` over more writes, its end under discard; a later
/// run resumes `b` and ends under new: `a` still resumes, its layer kept, and reads as it was saved.
#[test]
fn a_resumed_run_writing_a_new_machine_leaves_the_earlier_checkpoints_too() {
    let (cow1, cow2, after) = (temp("anc-cow1"), temp("anc-cow2"), temp("anc-after"));
    let (mut ipl, mdir) = harness("rs-anc-one", Some(options(&cow1, DiskWrites::Discard)));
    let (image, g) = image_of(&mdir);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let blank = unit.read(0x102, 1).unwrap();
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let config = ipl.system.chassis.config.clone();
    ipl.system.bus.disk_images = crate::assets::dasd_image_paths(&config, &mdir);
    first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow1.join("disks-of-run1"), &DiskWrites::Discard, &config, &mdir).unwrap();
    let save = |name: &str, dbg: &mut DebugController, ipl: &mut Ipl<'static>| {
        let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg, paused: true };
        match super::execute(Cp::Save { name: name.into() }, &mut cx) {
            Ok(Reply::Value(v)) => PathBuf::from(v.get("saved").and_then(|s| s.get("package")).and_then(Value::as_str).unwrap()),
            other => panic!("{other:?}"),
        }
    };
    unit.write(0x101, &sectors(0x22)).unwrap();
    let a = save("a", &mut dbg, &mut ipl);
    unit.write(0x102, &sectors(0x33)).unwrap();
    let b = save("b", &mut dbg, &mut ipl);
    drop(unit);
    ipl.system.chassis.debug = Some(dbg);
    let _stop = end(&mut ipl);
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    let (ca, cb) = (manifest(&a).chains[0].clone(), manifest(&b).chains[0].clone());
    assert_ne!(ca.layers, cb.layers);
    // run 2 resumes b and writes a new machine
    let (mut ipl, mdir2) = harness("rs-anc-two", Some(options(&cow2, DiskWrites::New(after.clone()))));
    ipl.system.chassis.config.disk_units[0].image = image.display().to_string();
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let config = ipl.system.chassis.config.clone();
    let dbg = ipl.system.chassis.debug.as_mut().unwrap();
    assert_eq!(dbg.checkpoints.resume_overlays(std::slice::from_ref(&cb), "the checkpoint b", &mut |f| f(&mut unit), &DiskWrites::New(after.clone()), &config, &mdir2), Ok(1));
    unit.write(0x103, &sectors(0x44)).unwrap();
    drop(unit);
    let stop = end(&mut ipl);
    assert!(stop.lines.iter().all(|l| l.label != "disks"), "{:?}", stop.lines.iter().map(|l| &l.text).collect::<Vec<_>>());
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    assert_eq!(generation(&image), ca.generation, "the original image is not written");
    assert_eq!((ca.refusal(), cb.refusal()), (None, None), "both packages of the first run still resume");
    // a still reads as it was saved
    let mut c = solstice_devices::cow::Chain::open(&ca.dir, &ca.name, &ca.layers, ca.sectors, ca.sector_size).unwrap();
    let mut store = solstice_devices::dasd::Store::open(&image, false).unwrap();
    let mut raw = vec![0u8; 2 * 520];
    c.read(0x101, &mut raw, &mut |off, buf| store.read_at(off, buf)).unwrap();
    let interleaved = |s: &Sectors| [s.headers.clone(), s.data.clone()].concat();
    assert_eq!((&raw[..520], &raw[520..]), (&interleaved(&sectors(0x22))[..], &interleaved(&blank)[..]));
    for d in [cow1, cow2, after, mdir, mdir2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A checkpoint whose overlay a run left mid-update (killed while it wrote the file's tables:
/// its dirty bit set) resumes with no manual step: the overlay is repaired as it opens, the
/// trace's line says what the repair changed, and the disk reads as the checkpoint saved it.
#[test]
fn a_checkpoint_over_a_dirty_overlay_resumes_and_says_the_repair() {
    let (cow, cow2) = (temp("dirty-cow"), temp("dirty-cow2"));
    let Discarded { chain, image, g, blank, mdir, .. } = discarded_run("rs-dirty", &cow);
    let file = solstice_devices::cow::overlay_path(&chain.dir, &chain.name);
    let mut h = std::fs::read(&file).unwrap();
    h[79] |= 1; // the incompatible features (header offset 72), bit 0: dirty
    std::fs::write(&file, &h).unwrap();
    let (mut ipl, mdir2) = harness("rs-dirty-two", Some(options(&cow2, DiskWrites::Discard)));
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let config = ipl.system.chassis.config.clone();
    let dbg = ipl.system.chassis.debug.as_mut().unwrap();
    assert_eq!(dbg.checkpoints.resume_overlays(std::slice::from_ref(&chain), "the checkpoint a", &mut |f| f(&mut unit), &DiskWrites::Discard, &config, &mdir2), Ok(1));
    let notes = dbg.checkpoints.lock_notes();
    assert!(notes.iter().any(|n| n.contains(&file.display().to_string()) && n.contains("repaired on open")), "{notes:?}");
    assert_eq!((unit.read(0x101, 1).unwrap(), unit.read(0x102, 1).unwrap()), (sectors(0x22), blank), "the checkpoint's disk");
    drop(unit);
    let _stop = end(&mut ipl);
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    assert!(!solstice_devices::qcow2::Qcow2::open(&file, false).unwrap().is_dirty());
    for d in [cow, cow2, mdir, mdir2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A format 2 package whose chain names no layer (saved before any disk write: any engine
/// resumes it) is made a machine by `init --from` and stood on by a later run, end to end: the
/// disk reads as the image did at the save.
#[test]
fn a_format_2_package_of_no_layer_resumes_end_to_end() {
    use crate::snapshot::{read_package, write_package, Member};
    let (cow, cow2, made) = (temp("f2-cow"), temp("f2-cow2"), temp("f2-made"));
    let (mut ipl, mdir) = harness("rs-f2", Some(options(&cow, DiskWrites::Discard)));
    let (image, g) = image_of(&mdir);
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let blank = unit.read(0x102, 1).unwrap();
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let config = ipl.system.chassis.config.clone();
    ipl.system.bus.disk_images = crate::assets::dasd_image_paths(&config, &mdir);
    first_overlays(&mut dbg.checkpoints, &mut |f| f(&mut unit), &cow.join("disks-of-run1"), &DiskWrites::Discard, &config, &mdir).unwrap();
    let saved = {
        let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg: &mut dbg, paused: true };
        match super::execute(Cp::Save { name: "a".into() }, &mut cx) {
            Ok(Reply::Value(v)) => v,
            other => panic!("{other:?}"),
        }
    };
    let package = PathBuf::from(saved.get("saved").and_then(|s| s.get("package")).and_then(Value::as_str).unwrap());
    unit.write(0x102, &sectors(0x33)).unwrap();
    drop(unit);
    ipl.system.chassis.debug = Some(dbg);
    let _stop = end(&mut ipl);
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    // the package as format 2 writes it
    let members = read_package(&package, &|_| true).unwrap();
    let members: Vec<(String, Member)> = members
        .into_iter()
        .map(|(n, d)| {
            let d = d.unwrap_or_default();
            let d = if n == "manifest.json" { String::from_utf8(d).unwrap().replacen("\"format\": 3", "\"format\": 2", 1).into_bytes() } else { d };
            (n, Member::Bytes(d))
        })
        .collect();
    std::fs::remove_file(&package).unwrap();
    let (package, _) = write_package(&package.with_extension(""), &members, false).unwrap();
    let text = String::from_utf8(read_package(&package, &|n| n == "manifest.json").unwrap().into_iter().find_map(|(_, d)| d).unwrap()).unwrap();
    assert_eq!(solstice_formats::json::parse(&text).unwrap().get("format").and_then(Value::as_i64), Some(2));
    assert_eq!(manifest(&package).chains[0].layers, Vec::<u64>::new());
    crate::snapshot::init_from(made.to_str().unwrap(), package.to_str().unwrap(), false).unwrap();
    let resume = crate::snapshot::resume_from(&made).unwrap();
    let (mut ipl, mdir2) = harness("rs-f2-two", Some(options(&cow2, DiskWrites::Discard)));
    let mut unit = DasdUnit::on_image("6607-050", DasdImage::open(&image, g, false).unwrap());
    let config = ipl.system.chassis.config.clone();
    let dbg = ipl.system.chassis.debug.as_mut().unwrap();
    assert_eq!(dbg.checkpoints.resume_overlays(&resume.chains, &resume.from, &mut |f| f(&mut unit), &DiskWrites::Discard, &config, &mdir2), Ok(1));
    assert_eq!(unit.read(0x102, 1).unwrap(), blank, "the disk as it was at the save");
    drop(unit);
    let _stop = end(&mut ipl);
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    for d in [cow, cow2, made, mdir, mdir2] {
        let _ = std::fs::remove_dir_all(d);
    }
}
