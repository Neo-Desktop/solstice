//! A snapshot of a machine whose disks are qcow2 images: each disk kept in its image's
//! snapshot table, and `init --from` making the kept disk the new machine's.

use super::*;
use crate::debug::tests::harness;
use solstice_devices::{DasdImage, DasdUnit, DiskGeometry, DiskUnit, Sectors, StorageUnit};

fn sector(byte: u8) -> Sectors {
    Sectors { headers: vec![byte; 8], data: vec![byte; 512] }
}

/// The harness's snapshot package, its manifest naming `disk` (the harness's bare machine has
/// no disk unit on its bus: the manifest is given the disk a booted machine's names).
fn package_naming(ipl: &mut Ipl<'static>, dir: &Path, disk: &DiskRef) -> PathBuf {
    package_with(ipl, dir, disk, false)
}

/// [`package_naming`], the package saying it carries its disk when `carried`.
fn package_with(ipl: &mut Ipl<'static>, dir: &Path, disk: &DiskRef, carried: bool) -> PathBuf {
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    let snaps = crate::assets::storage(dir).join(SNAPSHOTS);
    let package = std::fs::read_dir(snaps).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|x| x == "tar")).expect("a snapshot package");
    let want = |n: &str| matches!(n, "manifest.json" | "machine.state") || n.starts_with("config/");
    let mut members = read_package(&package, &want).unwrap();
    for (_, data) in members.iter_mut().filter(|(n, _)| n == "manifest.json") {
        let mut m = json::parse(&String::from_utf8(data.take().unwrap()).unwrap()).unwrap();
        let Value::Object(o) = &mut m else { panic!("manifest.json") };
        o.set("disks", Value::Array(vec![disk.to_json()]));
        if carried {
            o.set("disks_carried", true);
        }
        *data = Some(m.dump().into_bytes());
    }
    let members: Vec<(String, Member)> = members.into_iter().filter_map(|(n, d)| Some((n, Member::Bytes(d?)))).collect();
    write_package(&dir.join("with-disk"), &members, false).unwrap().0
}

fn read_sector(image: &Path, s: u64) -> Vec<u8> {
    let mut b = vec![0u8; 520];
    solstice_devices::dasd::Store::open(image, false).unwrap().read_at(s * 520, &mut b).unwrap();
    b
}

#[test]
fn a_snapshot_keeps_each_qcow2_disk_and_init_from_makes_the_kept_disk_the_machines() {
    kept_and_made("qcow2-snapshot", false);
}

/// A qcow2 image an earlier `init` named `.img`: the disk written from its snapshot is named for
/// its format, and the snapshot applied in place keeps the image's own name.
#[test]
fn a_snapshot_of_an_image_named_img_makes_a_qcow2_one() {
    kept_and_made("qcow2-snapshot-img", true);
}

fn kept_and_made(tag: &str, img_named: bool) {
    let (mut ipl, dir) = harness(tag, None);
    if img_named {
        let chassis = dir.join(crate::assets::CHASSIS_FILE);
        let text = std::fs::read_to_string(&chassis).unwrap().replace("storage/dasd0.qcow2", "storage/dasd0.img");
        std::fs::write(&chassis, text).unwrap();
        std::fs::rename(dir.join("storage/dasd0.qcow2"), dir.join("storage/dasd0.img")).unwrap();
    }
    let c = crate::assets::load_chassis(&dir.display().to_string()).unwrap();
    let d = crate::assets::dasd_image_paths(&c, &dir).units[0].clone();
    assert_eq!(d.image.ends_with(".img"), img_named);
    let image = PathBuf::from(&d.image);
    let size = crate::dasd::describe(&d.image).unwrap().size;
    let g = DiskGeometry { sectors: size / 520, sector_size: 520, header_bytes: 8 };
    let mut unit = DasdUnit::on_image(d.unit.as_str(), DasdImage::open(&image, g, false).unwrap());
    unit.write(0x100, &sector(0x11)).unwrap();

    // the disk kept in the image's table, under the package's name
    let base = dir.join("storage/snapshots/snapshot-test-1");
    let kept = keep_disks(&mut |f| f(&mut unit), &base).unwrap();
    assert_eq!(kept, vec![(image.clone(), "snapshot-test-1".to_string())]);
    let refs = refs_kept(std::iter::once((d.unit.as_str(), d.image.as_str())), &kept).unwrap();
    assert_eq!(refs[0].snapshot.as_deref(), Some("snapshot-test-1"));
    assert_eq!(DiskRef::from_json(&refs[0].to_json()).as_ref(), Some(&refs[0]), "the manifest names it");
    // written since: the image still holds the kept disk
    unit.snapshot_epoch();
    unit.write(0x100, &sector(0x22)).unwrap();
    assert_eq!(refs[0].changed(), None);
    drop(unit);
    let package = package_naming(&mut ipl, &dir, &refs[0]);
    stopped(ipl);

    // a new machine: the kept disk written as its own image; the original goes on as it is
    let made = std::env::temp_dir().join(format!("solstice-{tag}-made-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&made);
    let lines = init_from(made.to_str().unwrap(), package.to_str().unwrap(), false).unwrap();
    assert!(lines.iter().any(|l| l.contains("snapshot-test-1") && l.contains("written as a new image")), "{lines:?}");
    let new = crate::assets::storage(&made).join("dasd0.qcow2");
    assert_eq!(read_sector(&new, 0x100), vec![0x11; 520], "the disk the snapshot kept");
    assert_eq!(read_sector(&image, 0x100), vec![0x22; 520], "the original untouched");
    resume_from(&made).expect("the new machine resumes");

    // made again over it, stopped part way (the service processor's store cannot be written):
    // the earlier resume's manifest is gone, so the directory is no resume until it is made
    // again; made again, it resumes (#396)
    let nv = crate::assets::storage(&made).join(crate::chassis::NV_FILE);
    std::fs::remove_file(&nv).unwrap();
    std::fs::create_dir_all(nv.join("in-the-way")).unwrap();
    let e = init_from(made.to_str().unwrap(), package.to_str().unwrap(), true).unwrap_err();
    assert!(e.contains(&nv.display().to_string()), "{e}");
    assert!(!crate::assets::storage(&made).join(RESUME_MANIFEST).exists(), "no manifest beside a part-made resume");
    assert!(resume_from(&made).is_err(), "a part-made resume is refused");
    std::fs::remove_dir_all(&nv).unwrap();
    init_from(made.to_str().unwrap(), package.to_str().unwrap(), true).unwrap();
    assert_eq!(read_sector(&new, 0x100), vec![0x11; 520]);
    resume_from(&made).expect("made again, the machine resumes");
    let leftovers: Vec<_> = std::fs::read_dir(crate::assets::storage(&made)).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".tmp")).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // another machine whose new image's name is another name of that file (a hard link, as a
    // bind mount of the machine's directory or a name differing in case only is): refused,
    // nothing removed or written
    let named = made.with_extension("named");
    let _ = std::fs::remove_dir_all(&named);
    std::fs::create_dir_all(crate::assets::storage(&named)).unwrap();
    let at = crate::assets::storage(&named).join("dasd0.qcow2");
    std::fs::hard_link(&image, &at).unwrap();
    let before = std::fs::read(&image).unwrap();
    let e = init_from(named.to_str().unwrap(), package.to_str().unwrap(), true).unwrap_err();
    assert!(e.contains("is the image its disk is read from") && e.contains("under another name -- refused"), "{e}");
    assert!(at.exists() && std::fs::read(&image).unwrap() == before, "nothing removed or written");
    assert!(!named.join(crate::assets::CHASSIS_FILE).exists() && !crate::assets::storage(&named).join(RESUME_MANIFEST).exists());
    let _ = std::fs::remove_dir_all(&named);

    // another machine whose image is a link to that file: a new image of its own, the link
    // replaced and the image linked to untouched
    let linked = made.with_extension("linked");
    let _ = std::fs::remove_dir_all(&linked);
    std::fs::create_dir_all(crate::assets::storage(&linked)).unwrap();
    let at = crate::assets::storage(&linked).join(image.file_name().unwrap());
    solstice_host::fs::symlink(&image, &at).unwrap();
    let lines = init_from(linked.to_str().unwrap(), package.to_str().unwrap(), true).unwrap();
    assert!(lines.iter().any(|l| l.contains("written as a new image")), "{lines:?}");
    let new = crate::assets::storage(&linked).join("dasd0.qcow2");
    assert!(!std::fs::symlink_metadata(&new).unwrap().file_type().is_symlink());
    assert_eq!(read_sector(&new, 0x100), vec![0x11; 520]);
    assert_eq!(read_sector(&image, 0x100), vec![0x22; 520], "the image linked to untouched");
    let names: Vec<String> = crate::dasd::describe(&d.image).unwrap().snapshots.into_iter().map(|s| s.1).collect();
    assert_eq!(names, ["snapshot-test-1"]);
    resume_from(&linked).expect("the linked machine resumes on its own image");
    let _ = std::fs::remove_dir_all(&linked);

    // in place: the machine itself, the snapshot applied to its image, the disk as it stood
    // kept first
    let lines = init_from(dir.to_str().unwrap(), package.to_str().unwrap(), true).unwrap();
    assert!(lines.iter().any(|l| l.contains("applied in place") && l.contains("snapshot-test-1-before-resume")), "{lines:?}");
    assert_eq!(read_sector(&image, 0x100), vec![0x11; 520]);
    let names: Vec<String> = crate::dasd::describe(&d.image).unwrap().snapshots.into_iter().map(|s| s.1).collect();
    assert_eq!(names, ["snapshot-test-1", "snapshot-test-1-before-resume"]);
    resume_from(&dir).expect("resumed in place");
    // again, the disk unchanged since: nothing more kept; written since, kept again
    let lines = init_from(dir.to_str().unwrap(), package.to_str().unwrap(), true).unwrap();
    assert!(lines.iter().any(|l| l.contains("applied in place")) && !lines.iter().any(|l| l.contains("kept as snapshot")), "{lines:?}");
    let names: Vec<String> = crate::dasd::describe(&d.image).unwrap().snapshots.into_iter().map(|s| s.1).collect();
    assert_eq!(names, ["snapshot-test-1", "snapshot-test-1-before-resume"]);
    let mut unit = unit_of(&dir).0;
    unit.write(0x100, &sector(0x33)).unwrap();
    drop(unit);
    let lines = init_from(dir.to_str().unwrap(), package.to_str().unwrap(), true).unwrap();
    assert!(lines.iter().any(|l| l.contains("kept as snapshot snapshot-test-1-before-resume-2")), "{lines:?}");
    resume_from(&dir).expect("resumed in place");

    // the snapshot deleted from the table: a machine of it is refused, naming it
    let mut q = solstice_devices::qcow2::Qcow2::open(&image, true).unwrap();
    q.snapshot_delete("snapshot-test-1").unwrap();
    drop(q);
    let again = made.with_extension("again");
    let e = init_from(again.to_str().unwrap(), package.to_str().unwrap(), false).unwrap_err();
    assert!(e.contains("no longer keeps the snapshot snapshot-test-1"), "{e}");
    let _ = std::fs::remove_dir_all(&made);
    let _ = std::fs::remove_dir_all(&again);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The disk unit 1 of the harness's machine over its qcow2 image, and the image.
fn unit_of(dir: &Path) -> (DasdUnit, PathBuf, crate::assets::DiskImage) {
    let c = crate::assets::load_chassis(&dir.display().to_string()).unwrap();
    let d = crate::assets::dasd_image_paths(&c, dir).units[0].clone();
    let image = PathBuf::from(&d.image);
    let size = crate::dasd::describe(&d.image).unwrap().size;
    let g = DiskGeometry { sectors: size / 520, sector_size: 520, header_bytes: 8 };
    (DasdUnit::on_image(d.unit.as_str(), DasdImage::open(&image, g, false).unwrap()), image, d)
}

/// A CISC machine's snapshot keeps its qcow2 disk and starts a new generation: the disk written
/// after it is kept as `-before-resume` when the snapshot is applied in place.
#[test]
fn a_cisc_snapshot_applied_in_place_keeps_the_disk_written_since() {
    let (mut ipl, dir) = harness("cisc-in-place", None);
    let (mut unit, image, _) = unit_of(&dir);
    unit.write(0x100, &sector(0x11)).unwrap();
    let base = dir.join("storage/snapshots/snapshot-cisc-1");
    let disks = crate::cisc::snapshot_disks(ipl.system.chassis, &base, &mut |f| f(&mut unit)).unwrap();
    assert_eq!(disks.len(), 1);
    assert_eq!(disks[0].snapshot.as_deref(), Some("snapshot-cisc-1"), "a qcow2 image is not copied");
    let at = solstice_devices::dasd::generation(&image);
    assert_eq!(disks[0].generation, at);
    unit.write(0x100, &sector(0x22)).unwrap();
    assert_eq!(solstice_devices::dasd::generation(&image), at + 1, "the write after the snapshot starts a new generation");
    drop(unit);
    let package = package_naming(&mut ipl, &dir, &disks[0]);
    stopped(ipl);

    let lines = init_from(dir.to_str().unwrap(), package.to_str().unwrap(), true).unwrap();
    assert!(lines.iter().any(|l| l.contains("applied in place") && l.contains("snapshot-cisc-1-before-resume")), "{lines:?}");
    assert_eq!(read_sector(&image, 0x100), vec![0x11; 520], "the snapshot's disk");
    let mut q = solstice_devices::qcow2::Qcow2::open(&image, true).unwrap();
    q.apply("snapshot-cisc-1-before-resume").unwrap();
    drop(q);
    assert_eq!(read_sector(&image, 0x100), vec![0x22; 520], "the disk written since, kept");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A new machine directory, as [`harness`] makes one.
fn machine(tag: &str) -> PathBuf {
    machine_with(tag, &[])
}

/// A new machine directory with the further disk units `disks` (`2=6607`).
fn machine_with(tag: &str, disks: &[&str]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("solstice-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    static PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(24_600);
    let port = PORT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let req = crate::assets::InitRequest {
        edits: crate::assets::Edits {
            stations: vec![crate::assets::Given::station(&format!("0.0=3477-FC:{port}"))],
            disk_units: disks.iter().map(|d| crate::assets::Given::disk_unit(d)).collect(),
            ..Default::default()
        },
        ..Default::default()
    };
    crate::assets::init(&dir.display().to_string(), &req).unwrap();
    dir
}

/// A system assembled over the machine directory `dir` as [`harness`] assembles one, its disk
/// units on the bus over the images the chassis declares.
fn on_bus(dir: &Path) -> Ipl<'static> {
    use crate::config::{IplSelection, IplType, Keylock};
    let config = crate::assets::load_chassis(&dir.display().to_string()).unwrap();
    let session = crate::session::open_session(dir, crate::session::TerminalMode::Trace, true, false, Box::new(std::io::sink())).unwrap();
    let selection = IplSelection { ipl_type: IplType::A, keylock: Keylock::Manual, machine: dir.to_path_buf(), ..IplSelection::default() };
    let mut ipl = Ipl::assemble(config.clone(), selection, session, crate::media::Media::default(), None, "test").unwrap();
    ipl.machine = solstice_machine_ppcas::machine::Machine::sharing(1 << 20, &ipl.system.chassis.shared);
    ipl.system.bus.live = false;
    ipl.system.install_callouts(&mut ipl.machine).unwrap();
    attach_disks(&mut ipl, &config, dir);
    ipl
}

/// The IPL's machine stopped: its disks released and its session's lock given up, so the
/// machine directory can be changed (`init --from` in place) or booted again.
fn stopped(mut ipl: Ipl<'static>) {
    ipl.machine.release_devices();
    ipl.system.chassis.session.release();
}

/// The disk units the chassis `config` of `dir` declares, on the IPL's bus.
fn attach_disks(ipl: &mut Ipl<'static>, config: &crate::config::ChassisConfig, dir: &Path) {
    let bus = &mut ipl.system.bus;
    bus.disk_images = crate::assets::dasd_image_paths(config, dir);
    bus.disks = bus.disk_images.try_map(|x| crate::bus::DiskUnit::of(&x.image, &x.unit, false, x.key.address())).unwrap();
    bus.attach_iop(&mut ipl.machine).unwrap();
    bus.attach_storage(&mut ipl.machine, None, None, solstice_devices::UnitKind::Disk).unwrap();
}

/// A machine whose qcow2 image is named `.img`, its unit on the bus: the snapshot's disk is
/// written as `dasd0.qcow2` by `init --from`, and the new machine resumes on it, its unit taking
/// the state that names the `.img`.  A unit on another image is refused, naming both.
#[test]
fn a_machine_made_from_a_snapshot_of_an_img_named_qcow2_disk_resumes_on_the_new_image() {
    let dir = machine("bus-img");
    let chassis = dir.join(crate::assets::CHASSIS_FILE);
    let text = std::fs::read_to_string(&chassis).unwrap().replace("storage/dasd0.qcow2", "storage/dasd0.img");
    std::fs::write(&chassis, text).unwrap();
    std::fs::rename(dir.join("storage/dasd0.qcow2"), dir.join("storage/dasd0.img")).unwrap();
    let mut ipl = on_bus(&dir);
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x11)).unwrap());
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x22)).unwrap());
    ipl.machine.release_devices();
    drop(ipl);
    let snaps = crate::assets::storage(&dir).join(SNAPSHOTS);
    let package = std::fs::read_dir(snaps).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|x| x == "tar")).expect("a snapshot package");

    let made = std::env::temp_dir().join(format!("solstice-bus-img-made-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&made);
    init_from(made.to_str().unwrap(), package.to_str().unwrap(), false).unwrap();
    let new = crate::assets::storage(&made).join("dasd0.qcow2");
    assert_eq!(read_sector(&new, 0x100), vec![0x11; 520], "the disk the snapshot kept");
    let resume = resume_from(&made).unwrap();
    assert_eq!(resume.made, [(new.clone(), crate::assets::storage(&dir).join("dasd0.img").display().to_string())]);
    let mut ipl = on_bus(&made);
    ipl.restore(&resume).expect("the new machine resumes on the image made for it");
    let mut read = Vec::new();
    ipl.machine.for_each_disk(&mut |u| read = u.read(0x100, 1).unwrap().data);
    assert_eq!(read, vec![0x11; 512]);
    ipl.machine.release_devices();

    // the unit on another image: not the disk the state saw
    let other = crate::assets::storage(&made).join("other.qcow2");
    std::fs::copy(&new, &other).unwrap();
    let mut config = crate::assets::load_chassis(&made.display().to_string()).unwrap();
    config.disk_units[0].image = other.display().to_string();
    attach_disks(&mut ipl, &config, &made);
    let e = ipl.restore(&resume).unwrap_err().0;
    assert!(e.contains("dasd0.img in the state is 6607-050 on") && e.contains("other.qcow2 here"), "{e}");
    assert!(!e.contains("Some("), "{e}");
    ipl.machine.release_devices();
    drop(ipl);
    let _ = std::fs::remove_dir_all(&made);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit over a qcow2 image whose snapshot fails: the seam a failure partway through a
/// snapshot's disks is tested on.
struct Failing(DasdUnit);

impl solstice_devices::StorageUnit for Failing {
    fn kind(&self) -> solstice_devices::UnitKind {
        self.0.kind()
    }
    fn status(&self) -> [u8; solstice_devices::traits::STATUS_LEN] {
        self.0.status()
    }
    fn describe(&self) -> String {
        self.0.describe()
    }
}

impl DiskUnit for Failing {
    fn snapshot_image(&mut self, _name: &str) -> Result<Option<String>, String> {
        Err("the test's unit cannot keep its disk".to_string())
    }
    fn image_path(&self) -> Option<PathBuf> {
        self.0.image_path()
    }
    fn geometry(&self) -> DiskGeometry {
        self.0.geometry()
    }
    fn read(&mut self, start: u64, count: usize) -> std::io::Result<Sectors> {
        self.0.read(start, count)
    }
    fn write(&mut self, start: u64, sectors: &Sectors) -> std::io::Result<()> {
        self.0.write(start, sectors)
    }
    fn write_pattern(&mut self, start: u64, count: usize, byte: u8) -> std::io::Result<()> {
        self.0.write_pattern(start, count, byte)
    }
}

/// A qcow2 image of 0x800 sectors at `path`, its unit.
fn small_unit(path: &Path) -> DasdUnit {
    let g = DiskGeometry { sectors: 0x800, sector_size: 520, header_bytes: 8 };
    DasdUnit::on_image("6607-050", DasdImage::open(path, g, true).unwrap())
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("solstice-snaptables-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(SNAPSHOTS)).unwrap();
    d
}

/// A snapshot's disks are kept all or none: a unit that fails after another kept its disk
/// leaves that one's table as it was, and the refusal names the failure.
#[test]
fn a_unit_failing_to_keep_its_disk_drops_the_disks_kept_before_it() {
    let d = scratch("atomic");
    let (mut a, mut b) = (small_unit(&d.join("a.qcow2")), Failing(small_unit(&d.join("b.qcow2"))));
    let base = d.join(SNAPSHOTS).join("snapshot-x-1");
    let e = keep_disks(&mut |f| {
        f(&mut a);
        f(&mut b);
    }, &base)
    .unwrap_err();
    assert_eq!(e, "the test's unit cannot keep its disk");
    assert_eq!(a.snapshot_names(), Vec::<String>::new(), "the first unit's snapshot dropped again");
    // the CISC machine's undo: the kept disk dropped, the disks copied beside the package removed
    let kept = keep_disks(&mut |f| f(&mut a), &base).unwrap();
    std::fs::create_dir_all(d.join(SNAPSHOTS).join("snapshot-x-1.dasd")).unwrap();
    std::fs::write(d.join(SNAPSHOTS).join("snapshot-x-1.dasd/dasd1.img"), b"raw").unwrap();
    assert_eq!(crate::cisc::undo(&mut |f| f(&mut a), &base, &kept, "the package: full".into()), "the package: full");
    assert_eq!(a.snapshot_names(), Vec::<String>::new());
    assert!(!d.join(SNAPSHOTS).join("snapshot-x-1.dasd").exists());
    drop((a, b));
    let _ = std::fs::remove_dir_all(&d);
}

/// After a snapshot: the packages beyond `keep` removed oldest first (with their copied disks
/// and their own table entries); no other entry is dropped.  An entry with no package in
/// `storage/snapshots/` is warned of, with the bytes only it pins.
#[test]
fn the_snapshots_beyond_keep_go_with_their_entries_and_the_entries_of_no_package_are_warned_of() {
    let d = scratch("tidy");
    let folder = d.join(SNAPSHOTS);
    let mut u = small_unit(&d.join("a.qcow2"));
    assert_eq!(pinned(&mut |f| f(&mut u)), Some(0));
    u.write(0x10, &sector(0x11)).unwrap();
    for name in ["snapshot-2026-10-01T00-00-00-1", "snapshot-2026-10-02T00-00-00-2", "snapshot-2026-10-02T00-00-00-2", "snapshot-2026-10-03T00-00-00-3", "snapshot-2026-10-04T00-00-00-4", "snapshot-2026-10-02T00-00-00-2-before-resume", "mine"] {
        u.snapshot_image(name).unwrap().unwrap();
    }
    assert!(u.snapshot_names().contains(&"snapshot-2026-10-02T00-00-00-2-2".to_string()));
    for base in ["snapshot-2026-10-01T00-00-00-1", "snapshot-2026-10-02T00-00-00-2", "snapshot-2026-10-03T00-00-00-3"] {
        bare_package(&folder.join(base), &Object::new());
    }
    std::fs::create_dir_all(folder.join("snapshot-2026-10-01T00-00-00-1.dasd")).unwrap();
    std::fs::write(folder.join("unrelated.txt"), b"").unwrap();
    assert_eq!(snapshot_packages(&folder).iter().map(|(b, _)| b.as_str()).collect::<Vec<_>>(), ["snapshot-2026-10-01T00-00-00-1", "snapshot-2026-10-02T00-00-00-2", "snapshot-2026-10-03T00-00-00-3"]);

    // the disk overwritten: what the snapshots hold of the old one is pinned
    u.write(0x10, &sector(0x22)).unwrap();
    assert_eq!(pinned(&mut |f| f(&mut u)), Some(64 << 10), "one cluster only the snapshots hold");
    assert!(pinned_words(Some(64 << 10)).contains("pin 1 MiB"));
    // the entries no package in the folder keeps: the old cluster is shared with the packages'
    let (names, bytes) = unpackaged(&mut |f| f(&mut u), &folder);
    assert_eq!(names, ["snapshot-2026-10-04T00-00-00-4", "snapshot-2026-10-02T00-00-00-2-before-resume", "mine"]);
    assert_eq!(bytes, 0, "every packaged snapshot holds the cluster too");

    let said = tidy_snapshots(&mut |f| f(&mut u), &folder, 2, &folder.join("snapshot-2026-10-03T00-00-00-3.tar"));
    assert!(said.iter().any(|l| l.contains("removed the package") && l.contains("snapshot-2026-10-01T00-00-00-1.tar")), "{said:?}");
    assert!(said.iter().any(|l| l.contains("snapshot-2026-10-01T00-00-00-1.dasd")), "{said:?}");
    assert!(said.iter().any(|l| l.starts_with("dropped the snapshot snapshot-2026-10-01T00-00-00-1 from")), "{said:?}");
    assert!(!folder.join("snapshot-2026-10-01T00-00-00-1.tar").exists() && !folder.join("snapshot-2026-10-01T00-00-00-1.dasd").exists());
    assert!(folder.join("unrelated.txt").exists());
    let mut names = u.snapshot_names();
    names.sort();
    assert_eq!(names, ["mine", "snapshot-2026-10-02T00-00-00-2", "snapshot-2026-10-02T00-00-00-2-2", "snapshot-2026-10-02T00-00-00-2-before-resume", "snapshot-2026-10-03T00-00-00-3", "snapshot-2026-10-04T00-00-00-4"]);
    // keep = 0: nothing removed, nothing dropped; a package removed by hand leaves its entries,
    // warned of with what only they pin
    std::fs::remove_file(folder.join("snapshot-2026-10-03T00-00-00-3.tar")).unwrap();
    std::fs::remove_file(folder.join("snapshot-2026-10-02T00-00-00-2.tar")).unwrap();
    assert_eq!(tidy_snapshots(&mut |f| f(&mut u), &folder, 0, &folder.join("snapshot-2026-10-03T00-00-00-3.tar")), Vec::<String>::new());
    assert_eq!(u.snapshot_names().len(), 6);
    let (names, bytes) = unpackaged(&mut |f| f(&mut u), &folder);
    assert_eq!(names.len(), 6, "{names:?}");
    assert_eq!(bytes, 64 << 10, "together they alone hold the old cluster");
    let (on, b) = unpackaged_on(&d.join("a.qcow2"), &folder).unwrap();
    assert_eq!((on.len(), b), (6, 64 << 10));
    let words = unpackaged_words(&d, names.len(), bytes);
    assert!(words.starts_with("; WARNING: the DASD images' snapshot tables keep 6 snapshot(s)"), "{words}");
    assert!(words.contains("with no package in storage/snapshots/, pinning 1 MiB only they hold"), "{words}");
    assert!(words.contains(&format!("snapshot {} --delete NAME", d.display())), "{words}");
    assert!(!words.contains("unused"), "{words}");
    assert_eq!(unpackaged_words(&d, 0, 0), "");
    drop(u);
    assert_eq!(solstice_devices::qcow2::Qcow2::open(&d.join("a.qcow2"), false).unwrap().check().unwrap(), vec![]);
    let _ = std::fs::remove_dir_all(&d);
}

/// The snapshot applied in place is refused on a raw image (it keeps no snapshot table) and on
/// an image a running machine holds, naming the lock.
#[test]
fn a_snapshot_applied_in_place_is_refused_on_a_raw_or_a_locked_image() {
    let d = scratch("in-place");
    let raw = d.join("raw.img");
    drop(solstice_devices::dasd::Store::create(&raw, 0x800 * 520, solstice_devices::dasd::Format::Raw).unwrap());
    let e = open_source(&raw, true).map(|_| ()).unwrap_err();
    assert_eq!(e, format!("DASD image {}: not a qcow2 image", raw.display()));
    let q = d.join("q.qcow2");
    let mut held = small_unit(&q);
    held.snapshot_image("snapshot-x-1").unwrap().unwrap();
    let e = open_source(&q, true).map(|_| ()).unwrap_err();
    assert!(e.contains("is locked by another run") && e.contains("THIS process"), "{e}");
    drop(held);
    let source = open_source(&q, true).unwrap();
    assert!(disk_of_snapshot(source, &q, "snapshot-x-1", &q, solstice_devices::dasd::generation(&q), false, &[]).unwrap().contains("applied in place"));
    let _ = std::fs::remove_dir_all(&d);
}

/// Two disk units whose images share a file name: `init --from` writes each kept disk as the
/// unit's own image, `storage/dasd<N-1>.qcow2`.  A new image that would be another unit's image,
/// or the image another unit's disk is read from, is refused before anything is written.
#[test]
fn init_from_names_each_units_new_image_for_the_unit_and_refuses_a_collision() {
    let dir = machine_with("per-unit", &["2=6607"]);
    let storage = crate::assets::storage(&dir);
    let chassis = dir.join(crate::assets::CHASSIS_FILE);
    for (n, sub) in [(0, "x"), (1, "y")] {
        std::fs::create_dir_all(storage.join(sub)).unwrap();
        std::fs::rename(storage.join(format!("dasd{n}.qcow2")), storage.join(sub).join("disk.qcow2")).unwrap();
        let text = std::fs::read_to_string(&chassis).unwrap().replace(&format!("storage/dasd{n}.qcow2"), &format!("storage/{sub}/disk.qcow2"));
        std::fs::write(&chassis, text).unwrap();
    }
    let mut ipl = on_bus(&dir);
    let mut byte = 0x30;
    ipl.machine.for_each_disk(&mut |u| {
        byte += 1;
        u.write(0x100, &sector(byte)).unwrap();
    });
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    ipl.machine.release_devices();
    drop(ipl);
    let package = snapshot_packages(&storage.join(SNAPSHOTS)).pop().expect("a snapshot package").1;

    let made = std::env::temp_dir().join(format!("solstice-per-unit-made-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&made);
    let lines = init_from(made.to_str().unwrap(), package.to_str().unwrap(), false).unwrap();
    for (n, b) in [(0, 0x31), (1, 0x32)] {
        let image = crate::assets::storage(&made).join(format!("dasd{n}.qcow2"));
        assert_eq!(read_sector(&image, 0x100), vec![b; 520], "unit {}'s disk: {lines:?}", n + 1);
    }
    resume_from(&made).expect("the new machine resumes");

    // a machine whose storage/dasd1.qcow2 is unit 1's source image: unit 2's new image over it
    let over = made.with_extension("over");
    let _ = std::fs::remove_dir_all(&over);
    std::fs::create_dir_all(crate::assets::storage(&over)).unwrap();
    std::fs::hard_link(storage.join("x/disk.qcow2"), crate::assets::storage(&over).join("dasd1.qcow2")).unwrap();
    let e = init_from(over.to_str().unwrap(), package.to_str().unwrap(), true).unwrap_err();
    assert!(e.contains("disk unit 2 (6607-050)'s new image") && e.contains("dasd1.qcow2 is the image disk unit 1 (6607-050)'s disk is read from"), "{e}");
    assert_eq!(read_sector(&storage.join("x/disk.qcow2"), 0x100), vec![0x31; 520], "nothing written");
    let _ = std::fs::remove_dir_all(&made);
    let _ = std::fs::remove_dir_all(&over);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file at a new image's name that is a unit's source image under another name (or its
/// generation file) is never removed; a link to it is, the file it leads to kept.
#[test]
fn a_stale_file_that_is_a_source_image_is_never_removed() {
    let d = scratch("stale-source");
    let src = d.join("a.qcow2");
    drop(small_unit(&src));
    std::fs::write(solstice_devices::dasd::generation_path(&src), "3\n").unwrap();
    let alias = d.join("alias.qcow2");
    std::fs::hard_link(&src, &alias).unwrap();
    let e = remove_stale(&alias, std::slice::from_ref(&src)).unwrap_err();
    assert!(e.contains("under another name -- not removed"), "{e}");
    assert!(alias.exists() && src.exists());
    std::fs::remove_file(&alias).unwrap();
    let gen_alias = solstice_devices::dasd::generation_path(&alias);
    std::fs::hard_link(solstice_devices::dasd::generation_path(&src), &gen_alias).unwrap();
    remove_stale(&alias, std::slice::from_ref(&src)).unwrap_err();
    assert!(gen_alias.exists());
    std::fs::remove_file(&gen_alias).unwrap();
    solstice_host::fs::symlink(&src, &alias).unwrap();
    remove_stale(&alias, std::slice::from_ref(&src)).expect("a link is only replaced");
    assert!(std::fs::symlink_metadata(&alias).is_err() && src.exists());
    let _ = std::fs::remove_dir_all(&d);
}

/// A machine whose image keeps `entries` and whose `storage/snapshots/` holds (empty) packages
/// named `packages`: the machine, its snapshots folder and its image.
fn with_entries(tag: &str, entries: &[&str], packages: &[&str]) -> (PathBuf, PathBuf, PathBuf) {
    let dir = machine(tag);
    let folder = crate::assets::storage(&dir).join(SNAPSHOTS);
    std::fs::create_dir_all(&folder).unwrap();
    let image = crate::assets::storage(&dir).join("dasd0.qcow2");
    let mut u = unit_of(&dir).0;
    for n in entries {
        u.snapshot_image(n).unwrap().unwrap();
    }
    drop(u);
    for b in packages {
        bare_package(&folder.join(b), &Object::new());
    }
    (dir, folder, image)
}

/// A package at `base` + `.tar` holding only a snapshot's manifest, its fields `more` added.
fn bare_package(base: &Path, more: &Object) -> PathBuf {
    let mut o = Object::new().with("format", PACKAGE_FORMAT).with("kind", "snapshot");
    for (k, v) in more.iter() {
        o.set(k, v.clone());
    }
    write_package(base, &[("manifest.json".to_string(), Member::Bytes(Value::from(o).dump().into_bytes()))], false).unwrap().0
}

fn names_on(image: &Path) -> Vec<String> {
    let mut n: Vec<String> = solstice_devices::qcow2::Qcow2::open(image, false).unwrap().snapshots().into_iter().map(|s| s.name).collect();
    n.sort();
    n
}

/// `snapshot --delete NAME`: a package in `storage/snapshots/` by its name or file name, removed
/// with the disks its image keeps for it (numbered ones too); the entries of a name no package
/// there holds dropped by that name; a name that is neither refused, an entry of another name
/// left alone.
#[test]
fn snapshot_delete_by_name_removes_a_package_and_its_disks_or_drops_named_entries() {
    let (a, b) = (pk(1, 0, 1), pk(2, 0, 2));
    let before = format!("{a}-before-resume");
    let (dir, folder, image) = with_entries("delete", &[&a, &a, &b, &before, "snapshot-orphan-1"], &[&a, &b]);
    std::fs::create_dir_all(folder.join(format!("{a}.dasd"))).unwrap();
    let said = delete_snapshot(&dir, &format!("{a}.tar")).unwrap();
    assert!(said.iter().any(|l| l.starts_with(&format!("dropped the snapshot {a}-2 "))), "{said:?}");
    assert!(said.iter().any(|l| l.starts_with("removed the package")) && said.iter().any(|l| l.contains(".dasd")), "{said:?}");
    assert!(!folder.join(format!("{a}.tar")).exists() && !folder.join(format!("{a}.dasd")).exists());
    assert_eq!(names_on(&image), [before.clone(), b.clone(), "snapshot-orphan-1".to_string()]);
    // no package: the entries of the name
    let said = delete_snapshot(&dir, &before).unwrap();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(names_on(&image), [b.clone(), "snapshot-orphan-1".to_string()]);
    // a typo: refused, whatever else the table keeps
    let e = delete_snapshot(&dir, "snapshot-tpyo").unwrap_err();
    assert!(e.ends_with("no snapshot package or snapshot-table entry named snapshot-tpyo -- nothing removed"), "{e}");
    assert_eq!(names_on(&image), [b.clone(), "snapshot-orphan-1".to_string()]);
    assert!(folder.join(format!("{b}.tar")).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `snapshot --delete PATH`: that file removed, not the package of its name in
/// `storage/snapshots/`, whose disks then stay; a path into the folder removes that package
/// with its disks; a path to nothing refused.
#[test]
fn snapshot_delete_by_path_removes_that_file() {
    let a = pk(1, 0, 1);
    let (dir, folder, image) = with_entries("delete-path", &[&a], &[&a]);
    let elsewhere = dir.join("archive");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let copy = elsewhere.join(format!("{a}.tar"));
    std::fs::copy(folder.join(format!("{a}.tar")), &copy).unwrap();
    let said = delete_snapshot(&dir, copy.to_str().unwrap()).unwrap();
    assert!(said.iter().any(|l| l.contains("stay: a package of that name stays")), "{said:?}");
    assert!(!copy.exists() && folder.join(format!("{a}.tar")).exists());
    assert_eq!(names_on(&image), std::slice::from_ref(&a));
    let e = delete_snapshot(&dir, copy.to_str().unwrap()).unwrap_err();
    assert!(e.ends_with("no such snapshot package -- nothing removed"), "{e}");
    delete_snapshot(&dir, folder.join(format!("{a}.tar")).to_str().unwrap()).unwrap();
    assert!(!folder.join(format!("{a}.tar")).exists());
    assert_eq!(names_on(&image), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `snapshot --delete PATH` removes only a snapshot package: the machine's DASD image, its
/// declaration, a file of another name (with a `.dasd` directory beside it), a file named as a
/// package that holds no manifest, and another kind's package are each refused, nothing
/// removed.  A package moved away with a `.dasd` directory beside it its manifest does not name
/// goes, the directory stays.
#[test]
fn snapshot_delete_by_path_refuses_what_is_no_snapshot_package() {
    let a = pk(1, 0, 1);
    let (dir, folder, image) = with_entries("delete-not-package", &[&a], &[&a]);
    let other = dir.join("other");
    std::fs::create_dir_all(other.join("notes.dasd")).unwrap();
    std::fs::write(other.join("notes"), b"precious").unwrap();
    std::fs::write(other.join("notes.dasd").join("inside"), b"precious too").unwrap();
    let named = other.join(format!("{a}.tar"));
    std::fs::copy(&image, &named).unwrap();
    let panic = bare_package(&other.join("snapshot-panic-1"), &Object::new().with("kind", "panic"));
    let empty = write_package(&other.join("snapshot-empty-1"), &[("README.txt".to_string(), Member::Bytes(b"no manifest".to_vec()))], false).unwrap().0;
    let chassis = dir.join(crate::assets::CHASSIS_FILE);
    for (path, why) in [
        (&image, "not a snapshot package (named snapshot-*.tar or snapshot-*.tar.gz)"),
        (&chassis, "not a snapshot package (named"),
        (&other.join("notes"), "not a snapshot package (named"),
        (&named, "not a snapshot package: tar header"),
        (&empty, "not a snapshot package: it holds no manifest.json"),
        (&panic, "not a snapshot package: its manifest.json is a panic package's"),
    ] {
        let e = delete_snapshot(&dir, path.to_str().unwrap()).unwrap_err();
        assert!(e.contains(why) && e.ends_with("nothing removed"), "{e}");
        assert!(path.exists(), "{}", path.display());
    }
    assert!(other.join("notes.dasd").join("inside").exists());
    assert_eq!(names_on(&image), std::slice::from_ref(&a));
    assert!(folder.join(format!("{a}.tar")).exists());

    // a package moved away beside a `.dasd` its manifest does not name: that directory stays
    let b = pk(2, 0, 2);
    let moved = bare_package(&other.join(&b), &Object::new());
    std::fs::create_dir_all(other.join(format!("{b}.dasd"))).unwrap();
    let said = delete_snapshot(&dir, moved.to_str().unwrap()).unwrap();
    assert!(!moved.exists() && other.join(format!("{b}.dasd")).is_dir(), "{said:?}");
    assert!(said.iter().any(|l| l.ends_with("left: the package's manifest names no disk copied there")), "{said:?}");
    // one whose manifest names its copies there: they go with it
    let copies = other.join(format!("{b}.dasd"));
    let disk = Object::new().with("image", copies.join("dasd0.img").display().to_string());
    let carrying = bare_package(&other.join(&b), &Object::new().with("disks_carried", true).with("disks", Value::Array(vec![disk.into()])));
    delete_snapshot(&dir, carrying.to_str().unwrap()).unwrap();
    assert!(!carrying.exists() && !copies.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `snapshot --delete LINK`, the link elsewhere named as the package and leading to it in
/// `storage/snapshots/`: the package itself removed with its disks, then the link -- no package
/// left whose disks are gone.  A link to what is no package is refused, the file kept.
#[test]
fn snapshot_delete_through_a_link_removes_the_package_it_leads_to() {
    let a = pk(1, 0, 1);
    let (dir, folder, image) = with_entries("delete-link", &[&a], &[&a]);
    let package = folder.join(format!("{a}.tar"));
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let link = elsewhere.join(format!("{a}.tar"));
    solstice_host::fs::symlink(&package, &link).unwrap();
    let said = delete_snapshot(&dir, link.to_str().unwrap()).unwrap();
    assert!(!package.exists() && std::fs::symlink_metadata(&link).is_err(), "{said:?}");
    assert!(said.iter().any(|l| l.starts_with("removed the link")), "{said:?}");
    assert_eq!(names_on(&image), Vec::<String>::new(), "its disks dropped with it");
    // a link named as a package to the machine's image
    let bad = elsewhere.join(format!("{}.tar", pk(2, 0, 2)));
    solstice_host::fs::symlink(&image, &bad).unwrap();
    let e = delete_snapshot(&dir, bad.to_str().unwrap()).unwrap_err();
    assert!(e.contains("not a snapshot package") && e.ends_with("nothing removed"), "{e}");
    assert!(image.exists() && std::fs::symlink_metadata(&bad).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `snapshot --delete` checks everything before it removes anything: a held image (its lock
/// named once), an image that cannot be opened, and a running machine refuse it -- by package or
/// by an unknown name -- and the package and the entries stay.
#[test]
fn snapshot_delete_refuses_before_removing_anything() {
    let a = pk(1, 0, 1);
    let (dir, folder, image) = with_entries("delete-refused", &[&a], &[&a]);
    let package = folder.join(format!("{a}.tar"));
    let lock = PathBuf::from(format!("{}.lock", image.display()));
    std::fs::write(&lock, format!("solstice pid {} holds it\n", std::process::id())).unwrap();
    let e = delete_snapshot(&dir, &a).unwrap_err();
    assert!(e.contains("is locked by another run") && e.ends_with("nothing removed"), "{e}");
    assert!(!e.starts_with(&format!("DASD image {}: ", image.display())), "the image named once: {e}");
    std::fs::remove_file(&lock).unwrap();
    assert!(package.exists());
    assert_eq!(names_on(&image), std::slice::from_ref(&a));

    // an image that is not one
    let good = std::fs::read(&image).unwrap();
    std::fs::write(&image, b"QFI\xfbnot a whole header").unwrap();
    let e = delete_snapshot(&dir, &a).unwrap_err();
    assert!(e.starts_with(&format!("DASD image {}: ", image.display())) && e.ends_with("nothing removed"), "{e}");
    assert!(package.exists());
    std::fs::write(&image, good).unwrap();

    // the machine running: by its package, and by a name it may not have
    let mut s = crate::session::open_session(&dir, crate::session::TerminalMode::Trace, false, false, Box::new(std::io::sink())).unwrap();
    let e = delete_snapshot(&dir, &a).unwrap_err();
    assert!(e.starts_with("the machine runs (pid ") && e.contains("stop it, then delete") && e.ends_with("nothing removed"), "{e}");
    let e = delete_snapshot(&dir, "snapshot-tpyo").unwrap_err();
    assert!(e.contains("no snapshot package snapshot-tpyo, and the machine runs (pid ") && e.ends_with("nothing removed"), "{e}");
    s.finish(None);
    drop(s);
    assert!(package.exists());
    assert_eq!(names_on(&image), std::slice::from_ref(&a));
    delete_snapshot(&dir, &a).expect("the machine stopped");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `snapshot --delete` opens to write only the images whose tables it changes: an image left
/// mid-update (marked dirty) that keeps none of the package's disks does not refuse it; one that
/// does refuses it, naming the image once, and nothing is removed.
#[test]
fn snapshot_delete_opens_to_write_only_the_images_it_changes() {
    let dir = machine_with("delete-dirty", &["2=6607"]);
    let folder = crate::assets::storage(&dir).join(SNAPSHOTS);
    let (first, second) = (crate::assets::storage(&dir).join("dasd0.qcow2"), crate::assets::storage(&dir).join("dasd1.qcow2"));
    let (a, b) = (pk(1, 0, 1), pk(2, 0, 2));
    let open = |p: &Path| {
        let size = crate::dasd::describe(&p.display().to_string()).unwrap().size;
        DasdUnit::on_image("6607-050", DasdImage::open(p, DiskGeometry { sectors: size / 520, sector_size: 520, header_bytes: 8 }, false).unwrap())
    };
    let mut u = open(&first);
    u.snapshot_image(&a).unwrap().unwrap();
    u.snapshot_image(&b).unwrap().unwrap();
    drop(u);
    let mut u = open(&second);
    u.snapshot_image(&b).unwrap().unwrap();
    drop(u);
    for n in [&a, &b] {
        bare_package(&folder.join(n), &Object::new());
    }
    let mut bytes = std::fs::read(&second).unwrap();
    bytes[72 + 7] |= 1;
    std::fs::write(&second, &bytes).unwrap();
    // b's disks are on both images: refused, nothing removed
    let e = delete_snapshot(&dir, &b).unwrap_err();
    assert!(e.contains("left mid-update") && e.ends_with("nothing removed"), "{e}");
    let at = second.display().to_string();
    assert!(e.starts_with(&format!("DASD image {at}: this qcow2 image")) && !e.contains(&format!("{at}: {at}")), "the image named once: {e}");
    assert!(folder.join(format!("{b}.tar")).exists());
    assert_eq!(names_on(&first), [a.clone(), b.clone()]);
    // a's only on the first: removed, the dirty image not opened to write
    delete_snapshot(&dir, &a).expect("the dirty image keeps none of a's disks");
    assert!(!folder.join(format!("{a}.tar")).exists());
    assert_eq!(names_on(&first), std::slice::from_ref(&b));
    assert_eq!(std::fs::read(&second).unwrap(), bytes, "the dirty image untouched");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A resume `init --from` prepared in place stands on the image as it is: `snapshot --delete`
/// of a package whose disks that image keeps is refused, saying what to do, and the resume
/// still resumes; the prepared resume removed, the deletion goes ahead.
#[test]
fn snapshot_delete_refuses_under_a_resume_prepared_in_place() {
    let dir = machine("delete-resume");
    let mut ipl = on_bus(&dir);
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x11)).unwrap());
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    stopped(ipl);
    let folder = crate::assets::storage(&dir).join(SNAPSHOTS);
    let a = snapshot_packages(&folder).pop().unwrap().1;
    let b = folder.join(format!("{}.tar", pk(30, 23, 99)));
    std::fs::copy(&a, &b).unwrap();
    let mut u = unit_of(&dir).0;
    u.snapshot_image(&pk(30, 23, 99)).unwrap().unwrap();
    drop(u);
    init_from(dir.to_str().unwrap(), a.to_str().unwrap(), true).unwrap();
    resume_from(&dir).expect("prepared");
    let e = delete_snapshot(&dir, b.to_str().unwrap()).unwrap_err();
    let remove = format!("remove resume.json and resume.state from {}", crate::assets::storage(&dir).display());
    assert!(e.contains("resume.json prepares a resume that stands on") && e.contains(&format!("--resume` first (its run writes the image), or {remove}; nothing removed")), "{e}");
    assert!(b.exists());
    // a resume run under the debugger's checkpoint overlays need not write the image: only
    // removing the files is advised, unless its disk writes are kept
    let chassis = dir.join(crate::assets::CHASSIS_FILE);
    let plain = std::fs::read_to_string(&chassis).unwrap();
    for (policy, boot_first) in [("discard", false), ("keep", true)] {
        std::fs::write(&chassis, format!("{plain}\n[debug]\napi_listen = \"127.0.0.1:0\"\naccess = \"checkpoint\"\ncheckpoints = \"cp\"\ndisk_writes = \"{policy}\"\n")).unwrap();
        let e = delete_snapshot(&dir, b.to_str().unwrap()).unwrap_err();
        if boot_first {
            assert!(e.contains(&format!("--resume` first (its run writes the image), or {remove}; nothing removed")), "{policy}: {e}");
        } else {
            assert!(
                e.contains(&format!("(the resume would be refused): {remove} -- `solstice boot {} --resume` need not release it", dir.display()))
                    && e.contains("disk_writes = \"discard\" leaves the image as it was")
                    && !e.contains("--resume` first"),
                "{policy}: {e}"
            );
        }
    }
    std::fs::write(&chassis, &plain).unwrap();
    assert!(b.exists());
    resume_from(&dir).expect("still prepared");
    for f in [RESUME_MANIFEST, RESUME_STATE] {
        std::fs::remove_file(crate::assets::storage(&dir).join(f)).unwrap();
    }
    delete_snapshot(&dir, b.to_str().unwrap()).unwrap();
    assert!(!b.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A resume prepared in another machine on this machine's image (made from a package taken
/// under the debugger's overlays, so it stands on the image itself), which the note beside an
/// overlay in this machine's checkpoint directory names: `snapshot --delete` of a package whose
/// disks that image keeps is refused, naming that machine's resume.  A machine no note names
/// is not found (the limit the docs state).
#[test]
fn snapshot_delete_refuses_under_a_resume_prepared_in_another_machine() {
    let (a, b) = (pk(1, 0, 1), pk(2, 0, 2));
    let (dir, folder, image) = with_entries("delete-elsewhere", &[&a, &b], &[&a, &b]);
    let chassis = dir.join(crate::assets::CHASSIS_FILE);
    let mut text = std::fs::read_to_string(&chassis).unwrap();
    text.push_str("\n[debug]\ncheckpoints = \"cp\"\n");
    std::fs::write(&chassis, text).unwrap();
    // the other machine's prepared resume, standing on the image as it is now
    let other = dir.with_extension("other");
    let _ = std::fs::remove_dir_all(&other);
    std::fs::create_dir_all(crate::assets::storage(&other)).unwrap();
    let r = DiskRef::of("6607-050", &image.display().to_string()).unwrap();
    let manifest = Object::new().with("format", PACKAGE_FORMAT).with("kind", "snapshot").with("disks", Value::Array(vec![r.to_json()]));
    std::fs::write(crate::assets::storage(&other).join(RESUME_MANIFEST), Value::from(manifest).dump()).unwrap();
    // not noted: not found
    delete_snapshot(&dir, &a).expect("no note names the other machine");
    let r = DiskRef::of("6607-050", &image.display().to_string()).unwrap();
    let manifest = Object::new().with("format", PACKAGE_FORMAT).with("kind", "snapshot").with("disks", Value::Array(vec![r.to_json()]));
    std::fs::write(crate::assets::storage(&other).join(RESUME_MANIFEST), Value::from(manifest).dump()).unwrap();
    let cp = dir.join("cp/unit1");
    std::fs::create_dir_all(&cp).unwrap();
    solstice_devices::cow::note_machine(&cp.join("unit1.qcow2"), &other).unwrap();
    let e = delete_snapshot(&dir, &b).unwrap_err();
    let named = crate::assets::storage(&other).join(RESUME_MANIFEST).display().to_string();
    assert!(e.starts_with(&format!("{named} prepares a resume that stands on {}", image.display())) && e.ends_with("nothing removed"), "{e}");
    // that machine has no declaration to boot: only removing its files is advised
    assert!(e.contains(&format!("remove resume.json and resume.state from {} (the machine cannot be booted:", crate::assets::storage(&other).display())) && !e.contains("--resume`"), "{e}");
    assert!(folder.join(format!("{b}.tar")).exists());
    assert_eq!(names_on(&image), std::slice::from_ref(&b));
    std::fs::remove_file(crate::assets::storage(&other).join(RESUME_MANIFEST)).unwrap();
    delete_snapshot(&dir, &b).expect("that resume gone");
    let _ = std::fs::remove_dir_all(&other);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A problem package or a checkpoint named `snapshot-*.tar` in `storage/snapshots/` is no
/// snapshot package: `--delete` by its name refuses it (by its path too), and `keep` neither
/// counts nor removes it, and says so.
#[test]
fn a_package_of_another_kind_named_as_a_snapshot_is_never_deleted_or_kept_out() {
    let (a, b, c) = (pk(1, 0, 1), pk(2, 0, 2), pk(3, 0, 3));
    let (dir, folder, image) = with_entries("other-kind", &[&a, &b, &c], &[&c]);
    let panic = bare_package(&folder.join(&a), &Object::new().with("kind", "panic"));
    let checkpoint = bare_package(&folder.join(&b), &Object::new().with("kind", "checkpoint"));
    for (p, kind) in [(&panic, "panic"), (&checkpoint, "checkpoint")] {
        let name = p.file_name().unwrap().to_str().unwrap().trim_end_matches(".tar").to_string();
        let want = |p: &Path| format!("{}: not a snapshot package: its manifest.json is a {kind} package's -- nothing removed", p.display());
        assert_eq!(delete_snapshot(&dir, &name), Err(want(p)));
        assert_eq!(delete_snapshot(&dir, &format!("{name}.tar")), Err(want(p)));
        // by its path, the file is named as resolved (the temp directory may be behind a link)
        assert_eq!(delete_snapshot(&dir, p.to_str().unwrap()), Err(want(&std::fs::canonicalize(p).unwrap())));
        assert!(p.exists());
    }
    assert_eq!(names_on(&image), [a.clone(), b.clone(), c.clone()]);
    // keep = 1 after a snapshot d: c is the one removed beyond it, the others are not counted
    let d = pk(4, 0, 4);
    let mut u = unit_of(&dir).0;
    u.snapshot_image(&d).unwrap().unwrap();
    let written = bare_package(&folder.join(&d), &Object::new());
    let said = tidy_snapshots(&mut |f| f(&mut u), &folder, 1, &written);
    drop(u);
    for (p, kind) in [(&panic, "panic"), (&checkpoint, "checkpoint")] {
        let line = format!("keep = 1: {} is neither counted nor removed: not a snapshot package: its manifest.json is a {kind} package's", p.display());
        assert!(said.contains(&line), "{said:?}");
        assert!(p.exists());
    }
    assert!(said.iter().any(|l| l == &format!("removed the package {}", folder.join(format!("{c}.tar")).display())), "{said:?}");
    assert_eq!(names_on(&image), [a, b, d]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A package whose manifest names no kind is no snapshot package: `--delete` refuses it by its
/// path and by its name, and removes nothing.
#[test]
fn snapshot_delete_refuses_a_package_whose_manifest_names_no_kind() {
    let a = pk(1, 0, 1);
    let (dir, folder, image) = with_entries("delete-no-kind", &[&a], &[]);
    let p = write_package(&folder.join(&a), &[("manifest.json".to_string(), Member::Bytes(br#"{"format":2}"#.to_vec()))], false).unwrap().0;
    let want = |p: &Path| format!("{}: not a snapshot package: its manifest.json names no kind -- nothing removed", p.display());
    // by its path, the file is named as resolved (the temp directory may be behind a link)
    assert_eq!(delete_snapshot(&dir, p.to_str().unwrap()), Err(want(&std::fs::canonicalize(&p).unwrap())));
    assert_eq!(delete_snapshot(&dir, &a), Err(want(&p)));
    assert!(p.exists());
    assert_eq!(names_on(&image), [a]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The command line: `--delete` takes no `--stop` and no reason, and removes nothing then.
#[test]
fn snapshot_delete_on_the_command_line_takes_no_stop_and_no_reason() {
    let a = pk(1, 0, 1);
    let (dir, folder, image) = with_entries("delete-cli", &[&a], &[&a]);
    let run = |args: &[&str]| crate::cli::main(["solstice", "snapshot"].iter().chain(args).map(|a| a.to_string()).collect(), &mut crate::cli::NoExtension);
    let d = dir.display().to_string();
    assert_eq!(run(&[&d, "--delete", &a, "--stop"]), 2);
    assert_eq!(run(&[&d, "--delete", &a, "why"]), 2);
    assert!(folder.join(format!("{a}.tar")).exists());
    assert_eq!(names_on(&image), std::slice::from_ref(&a));
    assert_eq!(run(&[&d, "--delete", "snapshot-tpyo"]), 1);
    assert_eq!(run(&[&d, "--delete", &a]), 0);
    assert!(!folder.join(format!("{a}.tar")).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A package's name, `snapshot-<time>-<step>`, as [`package_base`] writes one.
fn pk(day: u32, hour: u32, step: u64) -> String {
    format!("snapshot-2026-10-{day:02}T{hour:02}-00-00-{step}")
}

/// `keep` orders packages whose manifests record no offset by the time and step in their
/// names, never by the files' times:
/// an older package whose file time is the later (copied with its times from a host ahead, or
/// written after a clock step) is still the one removed, and the package just written never is, wherever its
/// name orders it.  One time's packages order by step, then by file name; a name of another
/// shape is never removed.
#[test]
fn keep_orders_the_packages_by_their_names_and_never_removes_the_one_just_written() {
    let d = scratch("keep-order");
    let folder = d.join(SNAPSHOTS);
    let mut u = small_unit(&d.join("a.qcow2"));
    u.write(0x10, &sector(0x11)).unwrap();
    let (old, new) = (pk(1, 0, 1), pk(29, 12, 2));
    for n in [&old, &new] {
        u.snapshot_image(n).unwrap().unwrap();
    }
    // the older package's file written after the newer one's: its file time is the later
    bare_package(&folder.join(&new), &Object::new());
    std::thread::sleep(std::time::Duration::from_millis(50));
    bare_package(&folder.join(&old), &Object::new());
    let time = |n: &str| std::fs::metadata(folder.join(format!("{n}.tar"))).unwrap().modified().unwrap();
    assert!(time(&old) > time(&new));
    let said = tidy_snapshots(&mut |f| f(&mut u), &folder, 1, &folder.join(format!("{new}.tar")));
    assert!(said.iter().any(|l| l.contains(&format!("{old}.tar"))), "{said:?}");
    assert!(folder.join(format!("{new}.tar")).exists() && !folder.join(format!("{old}.tar")).exists());
    assert_eq!(u.snapshot_names(), std::slice::from_ref(&new));

    // the package just written named older than the rest (the clock stepped back): kept, the
    // oldest other one removed
    let back = pk(2, 0, 9);
    u.snapshot_image(&back).unwrap().unwrap();
    bare_package(&folder.join(&back), &Object::new());
    let said = tidy_snapshots(&mut |f| f(&mut u), &folder, 1, &folder.join(format!("{back}.tar")));
    assert!(said.iter().any(|l| l.contains(&format!("{new}.tar"))), "{said:?}");
    assert!(folder.join(format!("{back}.tar")).exists() && !folder.join(format!("{new}.tar")).exists());
    assert_eq!(u.snapshot_names(), std::slice::from_ref(&back));

    // one time: by step (10 after 9, as numbers), then by file name; other names stay
    let same = [pk(3, 0, 10), pk(3, 0, 9)];
    for n in &same {
        bare_package(&folder.join(n), &Object::new());
    }
    std::fs::File::create(folder.join(format!("{}.tar.gz", same[0]))).unwrap();
    std::fs::File::create(folder.join("snapshot-mine.tar")).unwrap();
    let order: Vec<String> = snapshot_packages(&folder).into_iter().map(|(_, p)| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(order, ["snapshot-mine.tar".to_string(), format!("{back}.tar"), format!("{}.tar", same[1]), format!("{}.tar", same[0]), format!("{}.tar.gz", same[0])]);
    let written = folder.join(format!("{}.tar", same[0]));
    let said = tidy_snapshots(&mut |f| f(&mut u), &folder, 1, &written);
    assert!(said.iter().all(|l| !l.contains(&same[0])), "the written package's other file stays: {said:?}");
    let left: Vec<String> = snapshot_packages(&folder).into_iter().map(|(_, p)| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(left, ["snapshot-mine.tar".to_string(), format!("{}.tar", same[0]), format!("{}.tar.gz", same[0])]);
    assert_eq!(taken_at(&pk(3, 0, 10)), Some(("2026-10-03T00-00-00".to_string(), 10)));
    for odd in ["snapshot-mine", "snapshot-2026-10-03T00-00-00-x", "snapshot-2026-10-03-00-00-00-1", "snapshot-2026-10-03T00-00-00-+1"] {
        assert_eq!(taken_at(odd), None, "{odd}");
    }
    drop(u);
    let _ = std::fs::remove_dir_all(&d);
}

/// `keep` orders by the instant each package was taken, which a change of the clocks does not
/// move: across a fall-back, the package taken in the repeated hour (its name's local time the
/// earlier) is the newer, and the one taken before the change is the one removed.
#[test]
fn keep_orders_by_the_instant_taken_across_a_change_of_the_clocks() {
    let d = scratch("keep-dst");
    let folder = d.join(SNAPSHOTS);
    let mut u = small_unit(&d.join("a.qcow2"));
    // 02:40 summer time (+2 h), then 02:10 and 02:50 winter time (+1 h), the clocks gone back
    let taken = [("02:40:00", 7200, 100), ("02:10:00", 3600, 200), ("02:50:00", 3600, 300)];
    let mut names = Vec::new();
    for (time, offset, step) in taken {
        let name = format!("snapshot-2026-10-25T{}-{step}", time.replace(':', "-"));
        u.snapshot_image(&name).unwrap().unwrap();
        let more = Object::new().with("taken", format!("2026-10-25T{time}")).with("taken_offset", offset as i64);
        bare_package(&folder.join(&name), &more);
        names.push(name);
    }
    let said = tidy_snapshots(&mut |f| f(&mut u), &folder, 2, &folder.join(format!("{}.tar", names[2])));
    assert!(said.iter().any(|l| l.contains(&format!("{}.tar", names[0]))), "{said:?}");
    let mut left = u.snapshot_names();
    left.sort();
    assert_eq!(left, [names[1].clone(), names[2].clone()]);
    assert_eq!(civil_of("2026-10-25T02:40:00").map(|c| c.secs() - 7200), civil_of("2026-10-25T00-40-00").map(|c| c.secs()));
    assert_eq!(civil_of("2026-13-25T02:40:00"), None);
    drop(u);
    let _ = std::fs::remove_dir_all(&d);
}

/// Each made image takes the state of the unit it was made for: two units' made images swapped
/// in the declaration are refused, naming the image the state names; as made, the machine
/// resumes, and a snapshot of the resumed machine makes a machine that resumes in turn (its
/// state still names the first machine's images).
#[test]
fn a_made_image_takes_only_its_own_units_state() {
    let dir = machine_with("made-swap", &["2=6607"]);
    let mut ipl = on_bus(&dir);
    let mut byte = 0x40;
    ipl.machine.for_each_disk(&mut |u| {
        byte += 1;
        u.write(0x100, &sector(byte)).unwrap();
    });
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    ipl.machine.release_devices();
    drop(ipl);
    let package = snapshot_packages(&crate::assets::storage(&dir).join(SNAPSHOTS)).pop().unwrap().1;
    let made = std::env::temp_dir().join(format!("solstice-made-swap-made-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&made);
    init_from(made.to_str().unwrap(), package.to_str().unwrap(), false).unwrap();
    let chassis = made.join(crate::assets::CHASSIS_FILE);
    let text = std::fs::read_to_string(&chassis).unwrap();

    // swapped: unit 1 on unit 2's made image, and the other way round
    let swapped = text.replace("dasd0.qcow2", "TMP").replace("dasd1.qcow2", "dasd0.qcow2").replace("TMP", "dasd1.qcow2");
    assert_ne!(swapped, text);
    std::fs::write(&chassis, &swapped).unwrap();
    let resume = resume_from(&made).unwrap();
    let mut ipl = on_bus(&made);
    let e = ipl.restore(&resume).map(|_| ()).unwrap_err().0;
    assert!(e.contains("dasd0.qcow2 in the state is 6607-050 on") && e.contains("dasd1.qcow2 here"), "{e}");
    ipl.machine.release_devices();

    // as made: each unit on its own disk
    std::fs::write(&chassis, &text).unwrap();
    let resume = resume_from(&made).unwrap();
    attach_disks(&mut ipl, &crate::assets::load_chassis(&made.display().to_string()).unwrap(), &made);
    ipl.restore(&resume).expect("the made machine resumes");
    let mut read = Vec::new();
    ipl.machine.for_each_disk(&mut |u| read.push(u.read(0x100, 1).unwrap().data[0]));
    assert_eq!(read, [0x41, 0x42]);
    // a snapshot of the resumed machine names the images its state names
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    ipl.machine.release_devices();
    drop(ipl);
    let second = snapshot_packages(&crate::assets::storage(&made).join(SNAPSHOTS)).pop().unwrap().1;
    let again = made.with_extension("again");
    let _ = std::fs::remove_dir_all(&again);
    init_from(again.to_str().unwrap(), second.to_str().unwrap(), false).unwrap();
    let manifest = Manifest::parse(&std::fs::read_to_string(crate::assets::storage(&again).join(RESUME_MANIFEST)).unwrap()).unwrap();
    let first = crate::assets::storage(&dir).join("dasd0.qcow2").display().to_string();
    assert_eq!(manifest.disks[0].made_from.as_deref(), Some(first.as_str()), "the path the state names");
    let resume = resume_from(&again).unwrap();
    let mut ipl = on_bus(&again);
    ipl.restore(&resume).expect("a machine made from the made machine's snapshot resumes");
    ipl.machine.release_devices();
    drop(ipl);
    for p in [&again, &made, &dir] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// A second generation applied in place: machine N made from M's snapshot (M's image named
/// otherwise than N's new one), N's own snapshot applied in place on N resumes -- its state
/// names M's image, which N's unit must find in it -- as a machine made new from it does.
#[test]
fn a_second_generation_applied_in_place_resumes() {
    for name in ["dasd0.img", "system.qcow2"] {
        let tag = format!("second-gen-{}", name.replace('.', "-"));
        let dir = machine(&tag);
        let chassis = dir.join(crate::assets::CHASSIS_FILE);
        let text = std::fs::read_to_string(&chassis).unwrap().replace("storage/dasd0.qcow2", &format!("storage/{name}"));
        std::fs::write(&chassis, text).unwrap();
        std::fs::rename(dir.join("storage/dasd0.qcow2"), dir.join("storage").join(name)).unwrap();
        let mut ipl = on_bus(&dir);
        ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x11)).unwrap());
        ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
        stopped(ipl);
        let s1 = snapshot_packages(&crate::assets::storage(&dir).join(SNAPSHOTS)).pop().unwrap().1;
        let n = std::env::temp_dir().join(format!("solstice-{tag}-n-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&n);
        init_from(n.to_str().unwrap(), s1.to_str().unwrap(), false).unwrap();
        let mut ipl = on_bus(&n);
        ipl.restore(&resume_from(&n).unwrap()).expect("N resumes");
        ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x33)).unwrap());
        ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
        ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x44)).unwrap());
        stopped(ipl);
        let s2 = snapshot_packages(&crate::assets::storage(&n).join(SNAPSHOTS)).pop().unwrap().1;
        let lines = init_from(n.to_str().unwrap(), s2.to_str().unwrap(), true).unwrap();
        assert!(lines.iter().any(|l| l.contains("applied in place")), "{name}: {lines:?}");
        let resume = resume_from(&n).unwrap();
        let first = crate::assets::storage(&dir).join(name).display().to_string();
        assert_eq!(resume.made, [(crate::assets::storage(&n).join("dasd0.qcow2"), first)], "{name}");
        let mut ipl = on_bus(&n);
        ipl.restore(&resume).unwrap_or_else(|e| panic!("{name}: N resumes in place: {}", e.0));
        let mut read = Vec::new();
        ipl.machine.for_each_disk(&mut |u| read = u.read(0x100, 1).unwrap().data);
        assert_eq!(read, vec![0x33; 512], "{name}: the disk S2 kept");
        stopped(ipl);
        for x in [&n, &dir] {
            let _ = std::fs::remove_dir_all(x);
        }
    }
}

/// A reference names the path the state gives the unit's image when it is not the image it
/// names (a copy carried beside the package): `init --from` makes that the made image's
/// `made_from`, and a unit on another made image is refused it.
#[test]
fn a_carried_copys_reference_names_the_image_the_state_names() {
    let d = scratch("state-image");
    let raw = d.join("disk.img");
    drop(solstice_devices::dasd::Store::create(&raw, 0x800 * 520, solstice_devices::dasd::Format::Raw).unwrap());
    let g = DiskGeometry { sectors: 0x800, sector_size: 520, header_bytes: 8 };
    let mut u = DasdUnit::on_image("6607-050", DasdImage::open(&raw, g, false).unwrap());
    let copy = d.join("copy.img");
    std::fs::copy(&raw, &copy).unwrap();
    let image = raw.display().to_string();
    let mut disks = vec![DiskRef::of("6607-050", &copy.display().to_string()).unwrap(), DiskRef::of("6607-050", &image).unwrap()];
    name_states(&mut |f| f(&mut u), &[image.clone(), "elsewhere.img".to_string()], &mut disks);
    assert_eq!(disks[0].state_image.as_deref(), Some(image.as_str()));
    assert_eq!(disks[0].named_in_state(), image);
    assert_eq!(DiskRef::from_json(&disks[0].to_json()).as_ref(), Some(&disks[0]), "the manifest names it");
    assert_eq!(disks[1].state_image, None, "no unit over it");
    // the unit is told its image was made for another unit's disk: the state's is refused
    let mut w = state::Writer::new();
    u.save_state(&mut w).unwrap();
    let bytes = w.into_bytes();
    let mut v = DasdUnit::on_image("6607-050", DasdImage::open(&copy, g, false).unwrap());
    v.resume_on(&[(copy.clone(), "another.img".to_string())]);
    assert!(v.load_state(&mut state::Reader::new(&bytes, "DASD")).is_err());
    v.resume_on(&[(copy.clone(), image.clone())]);
    v.load_state(&mut state::Reader::new(&bytes, "DASD")).expect("made for this unit's disk");
    drop((u, v));
    let _ = std::fs::remove_dir_all(&d);
}

/// A package that carries its disk and does not say which image its state names (no
/// `state_image`: an earlier engine's, which copied each image under its own file name) resumes
/// as that engine resumed it: the copy made under its file name, the unit matching the state's
/// image by that name.  One that says (this engine's) has its unit take the state naming that
/// image.
#[test]
fn a_carried_copy_without_state_image_resumes_by_its_file_name() {
    for says in [false, true] {
        let tag = format!("carried-{says}");
        let (mut ipl, dir) = harness(&tag, None);
        let (u, image, d) = unit_of(&dir);
        let g = u.geometry();
        let mut w = state::Writer::new();
        u.save_state(&mut w).unwrap();
        let saved = w.into_bytes();
        drop(u);
        let copies = dir.join("storage/snapshots/old.dasd");
        std::fs::create_dir_all(&copies).unwrap();
        let copy = copies.join(image.file_name().unwrap());
        std::fs::copy(&image, &copy).unwrap();
        let mut r = DiskRef::of(&d.unit, &copy.display().to_string()).unwrap();
        r.state_image = says.then(|| image.display().to_string());
        let package = package_with(&mut ipl, &dir, &r, true);
        stopped(ipl);
        let made = std::env::temp_dir().join(format!("solstice-{tag}-made-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&made);
        init_from(made.to_str().unwrap(), package.to_str().unwrap(), false).unwrap();
        let resume = resume_from(&made).unwrap();
        let new = crate::assets::storage(&made).join("dasd0.qcow2");
        assert_eq!(resume.made, if says { vec![(new.clone(), image.display().to_string())] } else { vec![] }, "{says}");
        let mut v = DasdUnit::on_image(d.unit.as_str(), DasdImage::open(&new, g, false).unwrap());
        v.resume_on(&resume.made);
        v.load_state(&mut state::Reader::new(&saved, "DASD")).unwrap_or_else(|e| panic!("{says}: {e:?}"));
        drop(v);
        let _ = std::fs::remove_dir_all(&made);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `init --from --force` over a machine refuses before it writes anything when any unit's disk
/// cannot be made -- here unit 2's snapshot deleted from its image's table, unit 1's whole: the
/// machine's declaration and images are as they were.
#[test]
fn init_from_force_refuses_before_writing_anything() {
    let dir = machine_with("force-refused", &["2=6607"]);
    let mut ipl = on_bus(&dir);
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x51)).unwrap());
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    stopped(ipl);
    let package = snapshot_packages(&crate::assets::storage(&dir).join(SNAPSHOTS)).pop().unwrap().1;
    let name = package.file_name().unwrap().to_string_lossy().trim_end_matches(".tar").to_string();
    let mut q = solstice_devices::qcow2::Qcow2::open(&crate::assets::storage(&dir).join("dasd1.qcow2"), true).unwrap();
    q.snapshot_delete(&name).unwrap();
    drop(q);
    // another machine, of its own declaration
    let other = machine_with("force-refused-other", &["2=6607"]);
    let chassis = other.join(crate::assets::CHASSIS_FILE);
    let declared = std::fs::read(&chassis).unwrap();
    let images: Vec<Vec<u8>> = (0..2).map(|n| std::fs::read(crate::assets::storage(&other).join(format!("dasd{n}.qcow2"))).unwrap()).collect();
    let e = init_from(other.to_str().unwrap(), package.to_str().unwrap(), true).unwrap_err();
    assert!(e.contains("no longer keeps the snapshot"), "{e}");
    assert_eq!(std::fs::read(&chassis).unwrap(), declared, "the declaration as it was");
    for (n, before) in images.iter().enumerate() {
        assert_eq!(&std::fs::read(crate::assets::storage(&other).join(format!("dasd{n}.qcow2"))).unwrap(), before, "unit {}'s image as it was", n + 1);
    }
    assert!(!crate::assets::storage(&other).join(RESUME_MANIFEST).exists());
    // a new directory: not made at all
    let new = other.with_extension("new");
    let _ = std::fs::remove_dir_all(&new);
    init_from(new.to_str().unwrap(), package.to_str().unwrap(), false).unwrap_err();
    assert!(!new.exists());
    for p in [&dir, &other] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// `init --from` into a new directory refuses, before it writes anything, a new image whose
/// generation file is a source image's generation file under another name (a hard link), or a
/// new image that is one: no unit's image written, no declaration, and the source's
/// generation as it was.
#[test]
fn init_from_refuses_a_generation_file_of_a_source_before_writing_anything() {
    use solstice_devices::dasd::generation_path;
    let dir = machine_with("gen-link", &["2=6607"]);
    let mut ipl = on_bus(&dir);
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x41)).unwrap());
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    stopped(ipl);
    let package = snapshot_packages(&crate::assets::storage(&dir).join(SNAPSHOTS)).pop().unwrap().1;
    let ms = crate::assets::storage(&dir);
    let (gen0, gen1) = (generation_path(&ms.join("dasd0.qcow2")), generation_path(&ms.join("dasd1.qcow2")));
    let before = (std::fs::read(&gen0).unwrap(), std::fs::read(&gen1).unwrap());
    // unit 2's new generation file a hard link to the source's; unit 2's new image a hard
    // link to unit 1's source generation file
    for (tag, link, to, named) in [("n", "dasd1.qcow2.gen", &gen1, "'s generation file"), ("n2", "dasd1.qcow2", &gen0, "")] {
        let n = dir.with_extension(tag);
        let _ = std::fs::remove_dir_all(&n);
        let ns = crate::assets::storage(&n);
        std::fs::create_dir_all(&ns).unwrap();
        std::fs::hard_link(to, ns.join(link)).unwrap();
        std::fs::write(n.join("x"), b"x").unwrap();
        let e = init_from(n.to_str().unwrap(), package.to_str().unwrap(), true).unwrap_err();
        assert!(
            e.ends_with(&format!("{} (disk unit 2 (6607-050)'s new image{named}) is {} under another name -- refused; make the machine in another directory", ns.join(link).display(), to.display())),
            "{e}"
        );
        let mut left: Vec<String> = std::fs::read_dir(&ns).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, [link.to_string()], "nothing written");
        assert!(!n.join(crate::assets::CHASSIS_FILE).exists());
        let _ = std::fs::remove_dir_all(&n);
    }
    assert_eq!((std::fs::read(&gen0).unwrap(), std::fs::read(&gen1).unwrap()), before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two units' disks into one file: unit 2's image at `storage/dasd0.qcow2` (applied in place)
/// and unit 1's at `storage/sub/dasd0.qcow2` (not in place: its new image is
/// `storage/dasd0.qcow2`) -- refused before anything is written.
#[test]
fn init_from_refuses_two_units_into_one_file() {
    let dir = machine_with("two-into-one", &["2=6607"]);
    let storage = crate::assets::storage(&dir);
    let chassis = dir.join(crate::assets::CHASSIS_FILE);
    std::fs::create_dir_all(storage.join("sub")).unwrap();
    std::fs::rename(storage.join("dasd0.qcow2"), storage.join("sub/dasd0.qcow2")).unwrap();
    std::fs::rename(storage.join("dasd1.qcow2"), storage.join("dasd0.qcow2")).unwrap();
    let text = std::fs::read_to_string(&chassis).unwrap().replace("storage/dasd0.qcow2", "storage/sub/dasd0.qcow2").replace("storage/dasd1.qcow2", "storage/dasd0.qcow2");
    std::fs::write(&chassis, text).unwrap();
    let mut ipl = on_bus(&dir);
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x11)).unwrap());
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    stopped(ipl);
    let package = snapshot_packages(&storage.join(SNAPSHOTS)).pop().unwrap().1;
    let images = [storage.join("dasd0.qcow2"), storage.join("sub/dasd0.qcow2")];
    let before: Vec<Vec<u8>> = images.iter().map(|i| std::fs::read(i).unwrap()).collect();
    let declared = std::fs::read(&chassis).unwrap();
    let e = init_from(dir.to_str().unwrap(), package.to_str().unwrap(), true).unwrap_err();
    assert_eq!(
        e,
        format!(
            "{}: disk units 1 (6607-050) and 2 (6607-050) would both be {} -- refused; make the machine in another directory",
            package.display(),
            dir.join("storage/dasd0.qcow2").display()
        )
    );
    assert_eq!(images.iter().map(|i| std::fs::read(i).unwrap()).collect::<Vec<_>>(), before, "the images as they were");
    assert_eq!(std::fs::read(&chassis).unwrap(), declared);
    assert!(!storage.join(RESUME_MANIFEST).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `init NEW --from` a package whose disk is kept in an image a live run holds is refused before
/// anything is written, naming the run's pid: the disk is read from the image under its lock,
/// which is let go once the disk is made.
#[test]
fn init_from_refuses_a_source_image_a_run_holds() {
    let dir = machine_with("source-held", &["2=6607"]);
    let mut ipl = on_bus(&dir);
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x61)).unwrap());
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    stopped(ipl);
    let package = snapshot_packages(&crate::assets::storage(&dir).join(SNAPSHOTS)).pop().unwrap().1;
    let second = crate::assets::storage(&dir).join("dasd1.qcow2");
    let lock = PathBuf::from(format!("{}.lock", second.display()));
    let pid = std::process::id();
    std::fs::write(&lock, format!("solstice pid {pid} holds {}\n", second.display())).unwrap();
    let n = dir.with_extension("n");
    let _ = std::fs::remove_dir_all(&n);
    let e = init_from(n.to_str().unwrap(), package.to_str().unwrap(), false).unwrap_err();
    assert!(
        e.contains(&format!("DASD image {} is locked by another run", second.display()))
            && e.contains(&format!("held by pid {pid}, which is running"))
            && e.ends_with("-- `init --from` reads the snapshot's disk from the image under its lock; nothing written"),
        "{e}"
    );
    assert!(!n.exists(), "nothing written");
    assert!(!PathBuf::from(format!("{}.lock", crate::assets::storage(&dir).join("dasd0.qcow2").display())).exists(), "unit 1's image let go");
    std::fs::remove_file(&lock).unwrap();
    init_from(n.to_str().unwrap(), package.to_str().unwrap(), false).unwrap();
    assert_eq!(read_sector(&crate::assets::storage(&n).join("dasd1.qcow2"), 0x100)[0], 0x61);
    for image in ["dasd0.qcow2", "dasd1.qcow2"] {
        assert!(!PathBuf::from(format!("{}.lock", crate::assets::storage(&dir).join(image).display())).exists(), "{image} let go");
    }
    for p in [&n, &dir] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// `init --from` in place on a two-unit machine whose second image cannot be opened to write --
/// left mid-update (marked dirty), or held by a run -- refuses before it writes anything: unit
/// 1's image, its generation and its table are as they were, and no resume is prepared.
#[test]
fn init_from_in_place_refuses_an_unwritable_image_before_writing_anything() {
    let dir = machine_with("in-place-unwritable", &["2=6607"]);
    let mut ipl = on_bus(&dir);
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x11)).unwrap());
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x22)).unwrap());
    stopped(ipl);
    let package = snapshot_packages(&crate::assets::storage(&dir).join(SNAPSHOTS)).pop().unwrap().1;
    let (first, second) = (crate::assets::storage(&dir).join("dasd0.qcow2"), crate::assets::storage(&dir).join("dasd1.qcow2"));
    let good = std::fs::read(&second).unwrap();
    let mut dirty = good.clone();
    dirty[72 + 7] |= 1;
    let lock = PathBuf::from(format!("{}.lock", second.display()));
    for (how, why) in [("dirty", "left mid-update"), ("locked", "is locked by another run")] {
        if how == "dirty" {
            std::fs::write(&second, &dirty).unwrap();
        } else {
            std::fs::write(&second, &good).unwrap();
            std::fs::write(&lock, format!("solstice pid {} holds it\n", std::process::id())).unwrap();
        }
        let (bytes, gen, names) = (std::fs::read(&first).unwrap(), solstice_devices::dasd::generation(&first), names_on(&first));
        let e = init_from(dir.to_str().unwrap(), package.to_str().unwrap(), true).unwrap_err();
        assert!(e.contains(why) && e.contains("dasd1.qcow2"), "{how}: {e}");
        assert_eq!(std::fs::read(&first).unwrap(), bytes, "{how}: unit 1's image as it was");
        assert_eq!((solstice_devices::dasd::generation(&first), names_on(&first)), (gen, names), "{how}");
        assert!(!crate::assets::storage(&dir).join(RESUME_MANIFEST).exists(), "{how}");
    }
    std::fs::remove_file(&lock).unwrap();
    init_from(dir.to_str().unwrap(), package.to_str().unwrap(), true).expect("both images whole and free");
    assert_eq!(read_sector(&first, 0x100), vec![0x11; 520]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under the debugger's overlay the image's snapshot table is not written: `keep` removes no
/// package and says why, and a drop is refused, saying the entry stays -- never said done.
#[test]
fn under_an_overlay_keep_removes_nothing_and_says_why() {
    let d = scratch("overlay-keep");
    let folder = d.join(SNAPSHOTS);
    let mut u = small_unit(&d.join("a.qcow2"));
    let (old, new) = (pk(1, 0, 1), pk(2, 0, 2));
    for n in [&old, &new] {
        u.snapshot_image(n).unwrap().unwrap();
        bare_package(&folder.join(n), &Object::new());
    }
    assert_eq!(u.snapshot_table_fixed(), None);
    let o = solstice_devices::cow::Overlay::create(&d.join("cow"), "unit0", 0x800, 520).unwrap();
    u.attach_overlay(o).unwrap();
    assert!(u.snapshot_table_fixed().is_some_and(|w| w.contains("only read, under the debugger's copy-on-write overlay")));
    let said = tidy_snapshots(&mut |f| f(&mut u), &folder, 1, &folder.join(format!("{new}.tar")));
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("keep = 1: no package removed -- DASD image ") && said[0].contains("overlay"), "{said:?}");
    assert!(folder.join(format!("{old}.tar")).exists());
    let e = u.snapshot_drop(&old).unwrap_err();
    assert!(e.ends_with(&format!("the snapshot {old} stays in its table")), "{e}");
    assert_eq!(u.snapshot_drop("not-there"), Ok(()));
    let mut names = u.snapshot_names();
    names.sort();
    assert_eq!(names, [old.clone(), new.clone()]);
    drop(u);
    let _ = std::fs::remove_dir_all(&d);
}

/// The CISC snapshot's event says where its disks are: copied, kept, both, or none.
#[test]
fn the_cisc_snapshot_event_says_where_its_disks_are() {
    let base = Path::new("/m/storage/snapshots/snapshot-x-1");
    assert_eq!(crate::cisc::disks_where(true, false, base), "the DASD images copied to /m/storage/snapshots/snapshot-x-1.dasd/");
    assert_eq!(crate::cisc::disks_where(false, true, base), "the DASD images kept in their snapshot tables");
    assert_eq!(
        crate::cisc::disks_where(true, true, base),
        "the qcow2 DASD images kept in their snapshot tables, the raw ones copied to /m/storage/snapshots/snapshot-x-1.dasd/"
    );
    assert_eq!(crate::cisc::disks_where(false, false, base), "no DASD image");
}

/// The SNAPSHOT event says what the images' tables pin, rounded up to MiB, and warns of entries
/// no package in `storage/snapshots/` keeps, naming the command that drops one.
#[test]
fn the_snapshot_event_says_what_the_tables_pin_and_warns_of_entries_with_no_package() {
    assert_eq!(pinned_words(None), "");
    assert_eq!(pinned_words(Some(0)), "; the snapshot tables pin 0 MiB the disks as they stand no longer hold");
    assert_eq!(pinned_words(Some(1)), "; the snapshot tables pin 1 MiB the disks as they stand no longer hold");
    assert_eq!(pinned_words(Some((1 << 20) + 1)), "; the snapshot tables pin 2 MiB the disks as they stand no longer hold");
    let dir = machine("snapshot-event");
    let mut ipl = on_bus(&dir);
    let events = ipl.system.chassis.session.dir.join("events.jsonl");
    let folder = crate::assets::storage(&dir).join(SNAPSHOTS);
    let last = || {
        let text = std::fs::read_to_string(&events).unwrap();
        text.lines().filter_map(|l| json::parse(l).ok()).filter_map(|e| e.get("text").and_then(Value::as_str).map(str::to_string)).rfind(|t| t.starts_with("SNAPSHOT at step")).unwrap()
    };
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x11)).unwrap());
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    let t = last();
    assert!(t.contains("; the snapshot tables pin 0 MiB the disks as they stand no longer hold") && !t.contains("WARNING"), "{t}");
    // the disk overwritten, the first package moved away: its entry pins the old cluster
    ipl.machine.for_each_disk(&mut |u| u.write(0x100, &sector(0x22)).unwrap());
    let first = snapshot_packages(&folder).pop().unwrap().1;
    std::fs::rename(&first, dir.join("moved.tar")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    ipl.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    let t = last();
    assert!(t.contains("; the snapshot tables pin 1 MiB"), "{t}");
    assert!(t.contains("; WARNING: the DASD images' snapshot tables keep 1 snapshot(s)") && t.contains("pinning 1 MiB only they hold"), "{t}");
    assert!(t.contains(&format!("snapshot {} --delete NAME", dir.display())), "{t}");
    stopped(ipl);
    let image = crate::assets::storage(&dir).join("dasd0.qcow2");
    assert_eq!(names_on(&image).len(), 2, "nothing dropped");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `info --json` on a raw image: no snapshot table, so `snapshots` is empty and `pinned` and
/// `without_package` are null.
#[test]
fn info_json_on_a_raw_image_has_no_table() {
    let dir = machine("info-raw");
    let image = crate::assets::storage(&dir).join("dasd0.qcow2");
    let size = crate::dasd::describe(&image.display().to_string()).unwrap().size;
    std::fs::remove_file(&image).unwrap();
    drop(solstice_devices::dasd::Store::create(&image, size, solstice_devices::dasd::Format::Raw).unwrap());
    let v = Value::from(crate::assets::describe_json(&dir.display().to_string()).unwrap());
    let u = v.get("declaration").and_then(|d| d.get("disk_units")).and_then(Value::as_array).unwrap()[0].clone();
    assert_eq!(u.get("format").and_then(Value::as_str), Some("raw"));
    assert_eq!(u.get("snapshots").and_then(Value::as_array).map(<[Value]>::len), Some(0));
    assert_eq!(u.get("pinned"), Some(&Value::Null));
    assert_eq!(u.get("without_package"), Some(&Value::Null));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `info --json` on a qcow2 image left mid-update (its dirty bit set): `"dirty": true`, and the
/// image is read as it is (its table listed).
#[test]
fn info_json_says_an_image_left_mid_update_is_dirty() {
    let a = pk(1, 0, 1);
    let (dir, _, image) = with_entries("info-dirty", &[&a], &[&a]);
    let disk = |dir: &Path| {
        let v = Value::from(crate::assets::describe_json(&dir.display().to_string()).unwrap());
        v.get("declaration").and_then(|d| d.get("disk_units")).and_then(Value::as_array).unwrap()[0].clone()
    };
    assert_eq!(disk(&dir).get("dirty").and_then(Value::as_bool), Some(false));
    let mut b = std::fs::read(&image).unwrap();
    b[72 + 7] |= 1;
    std::fs::write(&image, &b).unwrap();
    let u = disk(&dir);
    assert_eq!(u.get("dirty").and_then(Value::as_bool), Some(true));
    assert_eq!(u.get("format").and_then(Value::as_str), Some("qcow2"));
    assert_eq!(u.get("snapshots").and_then(Value::as_array).map(<[Value]>::len), Some(1));
    assert_eq!(std::fs::read(&image).unwrap(), b, "info writes nothing");
    let _ = std::fs::remove_dir_all(&dir);
}
