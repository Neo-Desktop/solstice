use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("solstice-cow-{tag}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

/// 520-byte sectors, as a DASD unit has: none lines up with a 64 KiB cluster.
const SS: usize = 520;
const SECTORS: u64 = 4096;

/// A base of `SECTORS` sectors, sector `s` filled with `s as u8 | 0x80`.
fn base() -> Vec<u8> {
    (0..SECTORS).flat_map(|s| vec![(s as u8) | 0x80; SS]).collect()
}

fn below(b: &[u8]) -> impl FnMut(u64, &mut [u8]) -> io::Result<()> + '_ {
    move |off, buf| {
        buf.copy_from_slice(&b[off as usize..off as usize + buf.len()]);
        Ok(())
    }
}

fn read(o: &Overlay, b: &[u8], start: u64, count: u64) -> Vec<u8> {
    let mut raw = vec![0xEE; count as usize * SS];
    o.read(start, &mut raw, &mut below(b)).unwrap();
    raw
}

fn write(o: &Overlay, b: &[u8], start: u64, byte: u8, count: usize) {
    o.write(start, &vec![byte; count * SS], &mut below(b)).unwrap();
}

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn write_whole_replaces_the_file_and_leaves_no_temporary_file_either_way() {
    let dir = std::env::temp_dir().join(format!("solstice-whole-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join("f.map");
    fs::write(&p, b"old, and longer than the new").unwrap();
    write_whole(&p, b"new").unwrap();
    assert_eq!(fs::read(&p).unwrap(), b"new");
    // a rename over a directory fails: the file under it is left as it was
    let d = dir.join("d");
    fs::create_dir_all(d.join("x")).unwrap();
    assert!(write_whole(&d, b"no").is_err());
    assert!(d.join("x").is_dir());
    let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).filter(|n| n.to_string_lossy().ends_with(".tmp")).collect();
    assert!(left.is_empty(), "{left:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reads_take_what_the_overlay_holds_and_the_image_under_it() {
    let dir = temp_dir("read");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    assert_eq!(names(&dir), ["u.qcow2", "u.qcow2.lock", "u.qcow2.overlay"]);
    assert_eq!(read(&o, &b, 10, 4), b[10 * SS..14 * SS], "nothing written: the image");
    write(&o, &b, 11, 1, 2);
    let got = read(&o, &b, 10, 4);
    assert_eq!(&got[..SS], &b[10 * SS..11 * SS], "copied up with the cluster: the image's sector");
    assert_eq!(&got[SS..3 * SS], &[1u8; SS * 2][..]);
    assert_eq!(&got[3 * SS..], &b[13 * SS..14 * SS]);
    // frozen, then the sector written again over it: the newer one wins, the rest show through
    assert_eq!(o.freeze().unwrap(), vec![1]);
    write(&o, &b, 12, 2, 1);
    let got = read(&o, &b, 11, 2);
    assert_eq!((&got[..SS], &got[SS..]), (&[1u8; SS][..], &[2u8; SS][..]));
    // a fill is held too: zeros over the image read as zeros, a pattern as the pattern
    o.fill(200, 3, 0, &mut below(&b)).unwrap();
    o.fill(300, 2, 0x5a, &mut below(&b)).unwrap();
    assert_eq!(read(&o, &b, 200, 3), vec![0u8; 3 * SS]);
    assert_eq!(read(&o, &b, 300, 2), vec![0x5a; 2 * SS]);
    assert_eq!(read(&o, &b, 203, 1), b[203 * SS..204 * SS]);
    assert!(o.write(SECTORS - 1, &[0u8; SS * 2], &mut below(&b)).is_err(), "past the unit's end");
    drop(o);
    assert_eq!(names(&dir), ["u.qcow2.overlay"], "the file goes with the last handle, its mark keeping the ids it gave");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zeros_over_a_blank_image_cost_the_overlay_nothing() {
    let dir = temp_dir("blank");
    let (sectors, ss) = (0x10_0000u64, 520usize); // 520 MiB
    let o = Overlay::create(&dir, "u", sectors, ss).unwrap();
    let p = o.active_path();
    let empty = fs::metadata(&p).unwrap().len();
    assert!(empty < 1 << 20, "an empty overlay is its tables: {empty}");
    let mut blank = |_: u64, buf: &mut [u8]| {
        buf.fill(0);
        Ok(())
    };
    o.write(0x8000, &vec![0u8; ss * 64], &mut blank).unwrap();
    o.fill(0, sectors, 0, &mut blank).unwrap();
    assert_eq!(fs::metadata(&p).unwrap().len(), empty, "zeros over zeros hold nothing");
    o.write(0x8000, &vec![7u8; ss], &mut blank).unwrap();
    assert!(fs::metadata(&p).unwrap().len() <= empty + (2 << 16), "one sector costs a cluster or two, not the unit");
    #[allow(clippy::manual_div_ceil)] // div_ceil (Rust 1.73) is past the 1.71 floor
    let cluster = ((1u64 << 16) + ss as u64 - 1) / ss as u64;
    assert_eq!(o.stats().active_sectors, cluster, "the cluster the sector lies in");
    drop(o);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_discards_the_active_state_any_number_of_times_and_retain_keeps_what_is_kept() {
    let dir = temp_dir("restore");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    write(&o, &b, 5, 1, 1);
    let a = o.freeze().unwrap();
    for round in 0..2 {
        write(&o, &b, 5, 9, 2);
        assert_eq!(read(&o, &b, 5, 2), vec![9u8; 2 * SS]);
        o.restore(&a).unwrap();
        assert_eq!(read(&o, &b, 5, 1), vec![1u8; SS], "round {round}");
        assert_eq!(read(&o, &b, 6, 1), b[6 * SS..7 * SS], "round {round}");
    }
    // a second checkpoint on top of the first; the first restored; the second still there
    write(&o, &b, 7, 2, 1);
    let c = o.freeze().unwrap();
    assert_eq!(c, vec![2]);
    assert_eq!(o.freeze().unwrap(), c, "nothing written since: nothing frozen");
    o.restore(&a).unwrap();
    assert_eq!(read(&o, &b, 7, 1), b[7 * SS..8 * SS]);
    o.restore(&c).unwrap();
    assert_eq!(read(&o, &b, 7, 1), vec![2u8; SS]);
    // the second deleted: its layer goes once nothing stands on it
    assert_eq!(o.retain(&BTreeSet::from([1])), 0, "the overlay stands on layer 2");
    o.restore(&a).unwrap();
    assert_eq!(o.retain(&BTreeSet::from([1])), 1);
    assert!(o.restore(&c).is_err(), "a layer that went cannot be stood on");
    assert_eq!(o.stats().frozen.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![1]);
    // standing on no layer: the image itself
    o.restore(&[]).unwrap();
    assert_eq!(read(&o, &b, 5, 1), b[5 * SS..6 * SS]);
    drop(o);
    let _ = fs::remove_dir_all(&dir);
}

/// A freeze that fails leaves the overlay as it was: its writes read back, and the next
/// freeze works.  A second overlay of the same name is refused without touching the first's
/// file.
#[test]
fn a_failed_freeze_leaves_the_overlay_working_and_a_live_overlay_is_never_replaced() {
    let dir = temp_dir("freeze-fails");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    write(&o, &b, 4, 4, 1);
    FAIL_FREEZE.with(|f| f.set(true));
    assert!(o.freeze().is_err());
    assert_eq!(o.stats().chain, Vec::<LayerId>::new());
    assert_eq!(read(&o, &b, 4, 1), vec![4u8; SS], "the write is still there");
    write(&o, &b, 5, 5, 1);
    let chain = o.freeze().unwrap();
    assert_eq!(chain.len(), 1);
    write(&o, &b, 6, 6, 1);
    o.restore(&chain).unwrap();
    assert_eq!(read(&o, &b, 4, 3), [vec![4u8; SS], vec![5u8; SS], b[6 * SS..7 * SS].to_vec()].concat());
    write(&o, &b, 7, 7, 1);
    assert!(Overlay::create(&dir, "u", SECTORS, SS).is_err(), "the live overlay's file is there");
    assert!(Overlay::open(&dir, "u", &BTreeSet::new(), &[], SECTORS, SS).is_err(), "and held");
    assert_eq!(read(&o, &b, 7, 1), vec![7u8; SS], "and was not touched");
    drop(o);
    assert_eq!(names(&dir), ["u.qcow2.overlay"], "the file goes with the last handle, its mark keeping the ids it gave");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn forks_of_one_checkpoint_each_keep_their_own_writes() {
    let dir = temp_dir("forks");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    write(&o, &b, 1, 1, 1);
    let root = o.freeze().unwrap();
    write(&o, &b, 2, 0xa, 1);
    let a = o.freeze().unwrap();
    o.restore(&root).unwrap();
    write(&o, &b, 2, 0xb, 2);
    let fb = o.freeze().unwrap();
    assert_eq!((a.as_slice(), fb.as_slice()), (&[2][..], &[3][..]), "both made from the root's layer");
    o.restore(&a).unwrap();
    assert_eq!(read(&o, &b, 1, 3), [vec![1u8; SS], vec![0xa; SS], b[3 * SS..4 * SS].to_vec()].concat());
    o.restore(&fb).unwrap();
    assert_eq!(read(&o, &b, 1, 3), [vec![1u8; SS], vec![0xb; SS], vec![0xb; SS]].concat());
    o.restore(&root).unwrap();
    assert_eq!(read(&o, &b, 2, 2), b[2 * SS..4 * SS], "the root sees neither fork");
    drop(o);
    let _ = fs::remove_dir_all(&dir);
}

/// A persisted overlay's file outlives its handles; a later open stands on a layer and reads
/// what it read, the active state it was left with discarded; `remove_files` takes the file.
#[test]
fn a_persisted_overlay_is_opened_again_from_its_layers() {
    let dir = temp_dir("persist");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    o.set_persist(true);
    assert_eq!(o.location(), (dir.clone(), "u".to_string()));
    write(&o, &b, 3, 3, 1);
    o.fill(1000, 70, 0, &mut below(&b)).unwrap();
    let a = o.freeze().unwrap();
    write(&o, &b, 4, 4, 1);
    let c = o.freeze().unwrap();
    write(&o, &b, 5, 5, 1);
    let want = read(&o, &b, 0, 1200);
    drop(o);
    assert_eq!(names(&dir), ["u.qcow2", "u.qcow2.overlay"]);
    let keep = BTreeSet::from([1, 2]);
    assert!(Overlay::open(&dir, "u", &BTreeSet::from([1]), &c, SECTORS, SS).is_err(), "a chain layer not opened");
    assert!(Overlay::open(&dir, "u", &BTreeSet::from([1, 9]), &a, SECTORS, SS).is_err(), "a layer the file does not keep");
    let o = Overlay::open(&dir, "u", &keep, &c, SECTORS, SS).unwrap();
    let mut again = want.clone();
    again[5 * SS..6 * SS].copy_from_slice(&b[5 * SS..6 * SS]);
    assert_eq!(read(&o, &b, 0, 1200), again, "the layer as frozen; the active state's writes were never frozen");
    // the chain read without an overlay, over the same image: the same sectors
    let mut raw = vec![0u8; 1200 * SS];
    Chain::open(&dir, "u", &c, SECTORS, SS).unwrap().read(0, &mut raw, &mut below(&b)).unwrap();
    assert_eq!(raw, again);
    o.restore(&a).unwrap();
    assert_eq!(read(&o, &b, 4, 1), b[4 * SS..5 * SS]);
    write(&o, &b, 6, 6, 1);
    assert_eq!(o.freeze().unwrap(), vec![3], "new layers are numbered after the opened ones");
    // the layer read without an overlay: every byte it holds, the image's where it copied it up
    let mut merged = b.clone();
    let n = Chain::open(&dir, "u", &[3], SECTORS, SS)
        .unwrap()
        .merged(16 << 10, &mut |off, bytes| {
            assert!(bytes.len() <= 16 << 10);
            merged[off as usize..off as usize + bytes.len()].copy_from_slice(bytes);
            Ok(())
        })
        .unwrap();
    assert_eq!(n, 3 << 16, "the clusters of sectors 3 and 6, and of the zeros at 1000..1070");
    assert_eq!(merged, read(&o, &b, 0, SECTORS));
    drop(o);
    assert_eq!(names(&dir), ["u.qcow2", "u.qcow2.overlay"], "the borrowed layers keep the file");
    assert!(missing_layers(&dir, "u", &[1, 2]).is_none() && missing_layers(&dir, "u", &[3]).is_some(), "its own layer went with it");
    assert!(missing_layers(&dir, "u", &[3]).unwrap().contains("layer 3"));
    assert_eq!(remove_files(&dir, "u", &[2]), 1, "layer 1 goes, 2 kept");
    assert!(missing_layers(&dir, "u", &[2]).is_none());
    assert_eq!(remove_files(&dir, "u", &[]), 1, "the file");
    assert_eq!(names(&dir), ["u.qcow2.overlay"], "its mark alone stays, keeping the ids it gave");
}

/// A run's end with checkpoints kept: the layers they hold and the borrowed ones stay, the rest
/// and the active state go; a later process's stale active state is cleared.
#[test]
fn a_released_overlay_keeps_what_checkpoints_hold_and_borrowed_layers_are_never_deleted() {
    let dir = temp_dir("release");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    write(&o, &b, 1, 1, 1);
    let one = o.freeze().unwrap();
    write(&o, &b, 200, 2, 1);
    let two = o.freeze().unwrap();
    o.restore(&one).unwrap();
    write(&o, &b, 300, 3, 1);
    assert_eq!(o.freeze().unwrap(), vec![3], "a fork of layer 1");
    write(&o, &b, 900, 9, 1);
    assert_eq!(o.release(&BTreeSet::from([1, 2])), 1, "layer 3 is no checkpoint's");
    drop(o);
    assert!(missing_layers(&dir, "u", &[1, 2]).is_none() && missing_layers(&dir, "u", &[3]).is_some());
    // a later process: the chain opened, its layers borrowed, its active state cleared after
    let o = Overlay::open(&dir, "u", &BTreeSet::from([1, 2]), &two, SECTORS, SS).unwrap();
    assert_eq!(read(&o, &b, 1, 1), vec![1u8; SS]);
    assert_eq!(read(&o, &b, 200, 1), vec![2u8; SS]);
    assert_eq!(read(&o, &b, 900, 1), b[900 * SS..901 * SS], "the released run's last writes went");
    write(&o, &b, 4, 4, 1);
    assert_eq!(o.freeze().unwrap(), vec![4], "numbered past every layer the file gave, the released 3 too");
    assert_eq!(o.retain(&BTreeSet::new()), 0, "borrowed and chained layers are not deleted");
    o.restore(&[1]).unwrap();
    assert_eq!(o.retain(&BTreeSet::new()), 1, "its own layer 4 goes, the borrowed 2 stays");
    write(&o, &b, 7, 7, 1);
    o.set_persist(true);
    drop(o);
    assert!(clear_active(&dir, "u").unwrap().0 && !clear_active(&dir, "u").unwrap().0);
    let _ = fs::remove_dir_all(&dir);
}

/// A chain of no layer (a checkpoint saved before anything was written) stands on the image
/// itself: it needs no file, and once its run's overlay went with no layer kept, opening it makes
/// a new overlay over the image.
#[test]
fn a_chain_of_no_layer_outlives_its_overlays_file() {
    let dir = temp_dir("empty-chain");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    let first = o.freeze().unwrap();
    assert_eq!(first, Vec::<LayerId>::new(), "nothing written: no layer");
    write(&o, &b, 5, 5, 1);
    o.release(&first.iter().copied().collect());
    drop(o);
    assert!(!overlay_path(&dir, "u").exists(), "no layer kept: the file went with the run");
    assert_eq!(missing_layers(&dir, "u", &first), None);
    assert!(missing_layers(&dir, "u", &[1]).unwrap().contains("is gone"));
    let mut raw = vec![0u8; SECTORS as usize * SS];
    Chain::open(&dir, "u", &first, SECTORS, SS).unwrap().read(0, &mut raw, &mut below(&b)).unwrap();
    assert_eq!(raw, b, "the chain reads the image");
    let o = Overlay::open(&dir, "u", &BTreeSet::new(), &first, SECTORS, SS).unwrap();
    assert_eq!(read(&o, &b, 0, SECTORS), b, "the image as it was");
    write(&o, &b, 6, 6, 1);
    assert_eq!(o.freeze().unwrap(), vec![1]);
    drop(o);
    assert_eq!(names(&dir), ["u.qcow2.overlay"], "the new overlay's file goes with its last handle, its mark keeping the ids it gave");
    let _ = fs::remove_dir_all(&dir);
}

/// The active state a process left in the file when it ended (its writes since the last freeze,
/// never frozen) is no checkpoint's: opening the overlay discards it, as clearing it does, and
/// the layer reads as it was frozen.
#[test]
fn a_stale_active_state_left_by_a_process_that_ended_is_discarded_on_open() {
    let dir = temp_dir("stale");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    o.set_persist(true);
    write(&o, &b, 3, 3, 1);
    let one = o.freeze().unwrap();
    write(&o, &b, 40, 4, 1); // never frozen
    drop(o);
    let mut q = crate::qcow2::Qcow2::open(&overlay_path(&dir, "u"), false).unwrap();
    assert!(q.own_bytes().unwrap() > 0, "the file holds the stale active state");
    drop(q);
    let o = Overlay::open(&dir, "u", &BTreeSet::from([1]), &one, SECTORS, SS).unwrap();
    assert_eq!(o.stats().active_sectors, 0, "discarded on open");
    assert_eq!((read(&o, &b, 3, 1), read(&o, &b, 40, 1)), (vec![3u8; SS], b[40 * SS..41 * SS].to_vec()));
    write(&o, &b, 50, 5, 1);
    o.set_persist(true);
    drop(o);
    assert!(clear_active(&dir, "u").unwrap().0, "clearing it says there was some");
    assert!(!clear_active(&dir, "u").unwrap().0);
    let mut raw = vec![0u8; SS];
    Chain::open(&dir, "u", &one, SECTORS, SS).unwrap().read(50, &mut raw, &mut below(&b)).unwrap();
    assert_eq!(raw, b[50 * SS..51 * SS], "the layer as it was frozen");
    let _ = fs::remove_dir_all(&dir);
}

/// An overlay's file is held by a lock file beside it naming this process: a second open, in
/// this process or while another running process holds it, is refused at once; the lock goes
/// with the overlay, whether its file stays or not.
#[test]
fn an_overlays_lock_file_refuses_a_second_open_at_once_and_goes_with_it() {
    let dir = temp_dir("lock");
    let lock = dir.join("u.qcow2.lock");
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    o.set_persist(true);
    o.freeze().unwrap();
    assert!(fs::read_to_string(&lock).unwrap().contains(&format!("pid {}", std::process::id())));
    let t = std::time::Instant::now();
    let e = Overlay::open(&dir, "u", &BTreeSet::new(), &[], SECTORS, SS).unwrap_err();
    assert!(t.elapsed() < std::time::Duration::from_secs(1), "refused at once: {:?}", t.elapsed());
    assert_eq!(e.kind(), ErrorKind::WouldBlock);
    assert!(e.to_string().contains("is locked by another run") && e.to_string().contains("THIS process"), "{e}");
    assert!(e.to_string().contains("resume another checkpoint") && !e.to_string().contains("machine directory"), "worded for an overlay: {e}");
    assert_eq!(clear_active(&dir, "u").unwrap_err().kind(), ErrorKind::WouldBlock, "nor cleared under it");
    drop(o);
    assert_eq!(names(&dir), ["u.qcow2", "u.qcow2.overlay"], "the lock went, the file stays");
    // another process that is running holds it
    // (this test binary, running only the test below that waits: a process on every host)
    let mut child = solstice_host::process::this_program()
        .unwrap()
        .args(["--ignored", "--exact", "cow::tests::a_process_that_waits", "--test-threads=1"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    fs::write(&lock, format!("solstice pid {} holds it\n", child.id())).unwrap();
    let t = std::time::Instant::now();
    let e = Overlay::open(&dir, "u", &BTreeSet::new(), &[], SECTORS, SS).unwrap_err();
    assert!(t.elapsed() < std::time::Duration::from_secs(1), "refused at once: {:?}", t.elapsed());
    assert!(e.to_string().contains(&format!("held by pid {}, which is running", child.id())), "{e}");
    let _ = child.kill();
    let _ = child.wait();
    // now its process has ended: the lock is stale, taken over
    let o = Overlay::open(&dir, "u", &BTreeSet::new(), &[], SECTORS, SS).unwrap();
    assert!(o.open_notes().iter().any(|n| n.contains("STALE LOCK")), "{:?}", o.open_notes());
    assert!(fs::read_to_string(&lock).unwrap().contains(&format!("pid {}", std::process::id())));
    drop(o);
    assert!(!lock.exists(), "the lock went with the overlay");
    let _ = fs::remove_dir_all(&dir);
}

/// A process that waits, for the test above to name as a running holder (run only by it).
#[test]
#[ignore = "run by an_overlays_lock_file_refuses_a_second_open_at_once_and_goes_with_it as its child"]
fn a_process_that_waits() {
    std::thread::sleep(std::time::Duration::from_secs(30));
}

/// An earlier engine's overlay (layer and map files) is named, never read as this one's.
#[test]
fn an_earlier_engines_overlay_is_named_and_not_read() {
    let dir = temp_dir("earlier");
    fs::write(dir.join("u.1.cow"), b"").unwrap();
    fs::write(dir.join("u.1.map"), b"SOLCOW1\0").unwrap();
    assert!(earlier_layers(&dir, "u") && !earlier_layers(&dir, "v"));
    assert!(missing_layers(&dir, "u", &[1]).unwrap().contains("an earlier engine's"));
    assert!(missing_layers(&dir, "u", &[]).unwrap().contains("an earlier engine's"), "a chain of no layer too");
    assert_eq!(Overlay::open(&dir, "u", &BTreeSet::new(), &[], SECTORS, SS).unwrap_err().kind(), ErrorKind::Unsupported);
    let e = Overlay::open(&dir, "u", &BTreeSet::from([1]), &[1], SECTORS, SS).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert!(Chain::open(&dir, "u", &[1], SECTORS, SS).unwrap_err().to_string().contains("an earlier engine's"));
    let _ = fs::remove_dir_all(&dir);
}

/// `qemu-img` reads an overlay: its layers listed, the disk it shows written over its image.
#[test]
fn qemu_img_reads_an_overlay_over_its_image() {
    let t = solstice_host::tool::Tool::QemuImg;
    if !t.found() {
        eprintln!("no qemu-img on this host: the interchange is not checked");
        return;
    }
    let dir = temp_dir("qemu");
    let b = base();
    let image = dir.join("disk.img");
    fs::write(&image, &b).unwrap();
    let o = Overlay::create_over(&dir, "u", SECTORS, SS, Some(&image)).unwrap();
    o.set_persist(true);
    write(&o, &b, 20, 0x42, 3);
    o.freeze().unwrap();
    write(&o, &b, 30, 0x43, 1);
    let want = read(&o, &b, 0, SECTORS);
    drop(o);
    let run = |args: &[&str]| {
        let out = t.command().args(args).output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    };
    let p = overlay_path(&dir, "u");
    let (ok, out) = run(&["check", p.to_str().unwrap()]);
    assert!(ok && out.contains("No errors"), "{out}");
    let (ok, out) = run(&["snapshot", "-l", p.to_str().unwrap()]);
    assert!(ok && out.contains("layer 1"), "{out}");
    let raw = dir.join("out.raw");
    let (ok, out) = run(&["convert", "-U", "-O", "raw", p.to_str().unwrap(), raw.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert!(fs::read(&raw).unwrap() == want, "qemu-img reads the overlay over its image as the unit does");
    let _ = fs::remove_dir_all(&dir);
}

/// The backing file an overlay names is absolute, though its image was given relative to the
/// working directory: `qemu-img` run from anywhere else reads the overlay over its image.
#[test]
fn an_overlay_names_its_image_by_an_absolute_path() {
    let dir = temp_dir("relative");
    let b = base();
    let image = dir.join("disk.img");
    fs::write(&image, &b).unwrap();
    // the image relative to the working directory: up to its root, then down
    let cwd = std::env::current_dir().unwrap();
    let (Some(root), Some(image_root)) = (cwd.ancestors().last(), image.ancestors().last()) else { return };
    if root != image_root {
        eprintln!("the image is on another root than the working directory: not checked");
        return;
    }
    let mut relative = PathBuf::new();
    for _ in cwd.strip_prefix(root).unwrap().components() {
        relative.push("..");
    }
    relative.push(image.strip_prefix(image_root).unwrap());
    assert!(relative.is_relative() && relative.is_file(), "{}", relative.display());
    let o = Overlay::create_over(&dir, "u", SECTORS, SS, Some(&relative)).unwrap();
    o.set_persist(true);
    write(&o, &b, 20, 0x42, 3);
    o.freeze().unwrap();
    let want = read(&o, &b, 0, SECTORS);
    drop(o);
    let p = overlay_path(&dir, "u");
    let backing = crate::qcow2::Qcow2::open(&p, false).unwrap().backing().map(str::to_string);
    let backing = PathBuf::from(backing.expect("the overlay names its image"));
    assert!(backing.is_absolute(), "{}", backing.display());
    assert_eq!(fs::canonicalize(&backing).unwrap(), fs::canonicalize(&image).unwrap());
    let t = solstice_host::tool::Tool::QemuImg;
    if t.found() {
        // run from the overlay's directory, where the relative name would not resolve
        let raw = dir.join("out.raw");
        let out = t.command().current_dir(&dir).args(["convert", "-U", "-O", "raw"]).arg(&p).arg(&raw).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(fs::read(&raw).unwrap() == want, "qemu-img reads the overlay over its image");
    } else {
        eprintln!("no qemu-img on this host: the interchange is not checked");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// A chain of no layer whose run directory is gone: the open makes the directory again, and the
/// last handle removes the file and the directories it made, once they are empty -- never one
/// that was there before, nor one another overlay's file still holds.
#[test]
fn the_directories_an_overlay_made_go_with_its_file_when_empty() {
    let root = temp_dir("made-dirs");
    let dir = root.join("run1").join("disks");
    let b = base();
    let o = Overlay::open(&dir, "u", &BTreeSet::new(), &[], SECTORS, SS).unwrap();
    let v = Overlay::open(&dir, "v", &BTreeSet::new(), &[], SECTORS, SS).unwrap();
    write(&o, &b, 3, 3, 1);
    o.release(&BTreeSet::new());
    drop(o);
    assert_eq!(names(&dir), ["v.qcow2", "v.qcow2.lock", "v.qcow2.overlay"], "another overlay's file keeps the directory");
    drop(v);
    assert!(!root.join("run1").exists(), "the directories it made are gone: {:?}", names(&root));
    assert!(root.is_dir(), "the one that was there stays");
    // a kept file keeps them
    let o = Overlay::open(&dir, "u", &BTreeSet::new(), &[], SECTORS, SS).unwrap();
    write(&o, &b, 3, 3, 1);
    let a = o.freeze().unwrap();
    o.release(&a.iter().copied().collect());
    drop(o);
    assert_eq!(names(&dir), ["u.qcow2", "u.qcow2.overlay"]);
    let _ = fs::remove_dir_all(&root);
}

/// The dirty bit set in the qcow2 file at `path` (the incompatible features, header offset 72,
/// bit 0), as a run stopped while it wrote the file's tables leaves it.
fn set_dirty(path: &Path) {
    let mut h = fs::read(path).unwrap();
    h[79] |= 1;
    fs::write(path, &h).unwrap();
}

/// Every count past the first four clusters zeroed in the qcow2 file at `path`, its header left
/// clean: what a host crash leaves when the tables reached the disk and the counts did not.
fn lose_counts(path: &Path) {
    let mut b = fs::read(path).unwrap();
    let be = |b: &[u8], at: usize| u64::from_be_bytes(b[at..at + 8].try_into().unwrap()) as usize;
    let cs = 1usize << u32::from_be_bytes(b[20..24].try_into().unwrap());
    let block = be(&b, be(&b, 48));
    b[block + 8..block + cs].fill(0);
    assert_eq!(b[79] & 1, 0);
    fs::write(path, &b).unwrap();
}

/// An overlay a host crash left counting clusters short under a clean header is repaired when
/// it is opened, as a dirty one is, and its layer reads as frozen; unmarked, it is refused
/// with its choices and nothing is written.
#[test]
fn an_overlay_counted_short_is_repaired_on_open_and_an_unmarked_one_refused() {
    let dir = temp_dir("short");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    o.set_persist(true);
    write(&o, &b, 3, 3, 1);
    let c = o.freeze().unwrap();
    write(&o, &b, 9, 9, 1);
    drop(o);
    let path = dir.join("u.qcow2");
    let keep = BTreeSet::from([1]);
    lose_counts(&path);
    let o = Overlay::open(&dir, "u", &keep, &c, SECTORS, SS).unwrap();
    let notes = o.open_notes();
    assert!(notes.iter().any(|n| n.contains("not marked dirty") && n.contains("repaired on open") && n.contains("counted short raised")), "{notes:?}");
    assert_eq!(read(&o, &b, 3, 1), vec![3u8; SS], "the layer as frozen");
    write(&o, &b, 20, 7, 1);
    assert_eq!(read(&o, &b, 3, 1), vec![3u8; SS], "a write after it takes no cluster of the layer's");
    o.set_persist(true);
    drop(o);
    fs::remove_file(mark_path(&path)).unwrap();
    lose_counts(&path);
    let before = fs::read(&path).unwrap();
    let e = Overlay::open(&dir, "u", &keep, &c, SECTORS, SS).unwrap_err().to_string();
    assert!(e.contains("not marked dirty") && e.contains("not marked as an overlay") && e.contains(&format!("solstice dasd repair {}", path.display())), "{e}");
    assert!(fs::read(&path).unwrap() == before, "and writes nothing");
    let _ = fs::remove_dir_all(&dir);
}

/// An overlay a run left mid-update (its dirty bit set) is repaired when it is opened, saying
/// what the repair changed, and its layers read as they were frozen: through a clear of its
/// active state, and an open.  A file not marked as the debugger's is not
/// repaired: it is refused with the choices it leaves, as a DASD image is.
#[test]
fn a_dirty_overlay_is_repaired_on_open_and_an_unmarked_one_refused() {
    let dir = temp_dir("dirty");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    o.set_persist(true);
    write(&o, &b, 3, 3, 1);
    let c = o.freeze().unwrap();
    write(&o, &b, 9, 9, 1);
    drop(o);
    let path = dir.join("u.qcow2");
    let keep = BTreeSet::from([1]);
    let repaired = |notes: &[String]| notes.iter().any(|n| n.contains("left mid-update") && n.contains("repaired on open") && n.contains("dirty bit cleared"));
    set_dirty(&path);
    let (held, notes) = clear_active(&dir, "u").unwrap();
    assert!(held && repaired(&notes), "{notes:?}");
    assert!(!crate::qcow2::Qcow2::open(&path, false).unwrap().is_dirty());
    set_dirty(&path);
    let o = Overlay::open(&dir, "u", &keep, &c, SECTORS, SS).unwrap();
    assert!(repaired(&o.open_notes()), "{:?}", o.open_notes());
    assert_eq!(read(&o, &b, 3, 1), vec![3u8; SS], "the layer as frozen");
    o.set_persist(true);
    drop(o);
    // unmarked: refused with its choices, nothing written
    fs::remove_file(mark_path(&path)).unwrap();
    set_dirty(&path);
    let before = fs::read(&path).unwrap();
    let e = Overlay::open(&dir, "u", &keep, &c, SECTORS, SS).unwrap_err().to_string();
    assert!(e.contains("left mid-update") && e.contains("not marked") && e.contains(&format!("solstice dasd repair {}", path.display())) && e.contains("qemu-img check -r all"), "{e}");
    assert_eq!(names(&dir), ["u.qcow2"], "the refusal leaves no lock behind");
    assert!(fs::read(&path).unwrap() == before, "and writes nothing");
    crate::dasd::DasdImage::repair(&path, false).unwrap();
    let o = Overlay::open(&dir, "u", &keep, &c, SECTORS, SS).unwrap();
    assert_eq!(read(&o, &b, 3, 1), vec![3u8; SS]);
    drop(o);
    let _ = fs::remove_dir_all(&dir);
}

/// An overlay whose write failed part way (the host's disk, say), its run gone on to its end:
/// the next open repairs it, and the layer frozen before reads as it was.
#[test]
fn an_overlay_dropped_after_a_failed_write_opens_repaired() {
    let dir = temp_dir("failed-write");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    o.set_persist(true);
    write(&o, &b, 3, 3, 1);
    let one = o.freeze().unwrap();
    let mut failed = false;
    for n in 0..8 {
        crate::qcow2::FAULT.with(|f| f.set(Some(n)));
        let r = o.write(1000 + n * 200, &vec![9u8; SS], &mut below(&b));
        crate::qcow2::FAULT.with(|f| f.set(None));
        if r.is_err() {
            failed = true;
            break;
        }
    }
    assert!(failed, "a write failed part way");
    drop(o);
    let o = Overlay::open(&dir, "u", &BTreeSet::from([1]), &one, SECTORS, SS).unwrap();
    assert_eq!(read(&o, &b, 3, 1), vec![3u8; SS], "layer 1 as frozen");
    assert_eq!(read(&o, &b, 1000, 1), b[1000 * SS..1001 * SS], "the active state discarded");
    drop(o);
    let _ = fs::remove_dir_all(&dir);
}

/// A run killed mid-run (SIGKILL / TerminateProcess) after freezing two layers and writing on:
/// the next run needs no manual step -- the active state is cleared, the overlay opens on either
/// layer, and each reads as it was frozen.
#[test]
fn an_overlay_a_killed_run_left_is_resumed_without_a_manual_step() {
    let dir = temp_dir("killed");
    let mut child = solstice_host::process::this_program()
        .unwrap()
        .args(["--ignored", "--exact", "cow::tests::a_run_that_writes_and_is_killed", "--test-threads=1"])
        .env("SOLSTICE_COW_KILLED_DIR", &dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let t = std::time::Instant::now();
    while !dir.join("ready").exists() {
        assert!(t.elapsed() < std::time::Duration::from_secs(60), "the child never got ready");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    let b = base();
    clear_active(&dir, "u").unwrap();
    let o = Overlay::open(&dir, "u", &BTreeSet::from([1, 2]), &[2], SECTORS, SS).unwrap();
    assert_eq!((read(&o, &b, 3, 1), read(&o, &b, 4, 1)), (vec![3u8; SS], vec![4u8; SS]), "layer 2 as frozen");
    assert_eq!(read(&o, &b, 500, 1), b[500 * SS..501 * SS], "the killed run's later writes are no layer's");
    o.restore(&[1]).unwrap();
    assert_eq!((read(&o, &b, 3, 1), read(&o, &b, 4, 1)), (vec![3u8; SS], b[4 * SS..5 * SS].to_vec()), "layer 1 as frozen");
    drop(o);
    let _ = fs::remove_dir_all(&dir);
}

/// The child of the test above: an overlay written, frozen twice, written again, then it waits
/// to be killed.
#[test]
#[ignore = "run by an_overlay_a_killed_run_left_is_resumed_without_a_manual_step as its child"]
fn a_run_that_writes_and_is_killed() {
    let Ok(dir) = std::env::var("SOLSTICE_COW_KILLED_DIR") else { return };
    let dir = PathBuf::from(dir);
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    o.set_persist(true);
    write(&o, &b, 3, 3, 1);
    o.freeze().unwrap();
    write(&o, &b, 4, 4, 1);
    o.freeze().unwrap();
    for s in 0..16u64 {
        write(&o, &b, 500 + s * 130, 9, 1);
    }
    fs::write(dir.join("ready"), b"").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(60));
}

/// An overlay's file is marked as the debugger's when it is made.  A file that gave no layer id
/// takes its mark with it when the last handle goes; one that gave an id leaves its mark when it
/// is removed whole.  A key of the mark's other than its format and high-water mark is ignored.
#[test]
fn an_overlays_file_is_marked_and_the_mark_outlives_a_file_that_gave_an_id() {
    let dir = temp_dir("mark");
    let b = base();
    let path = overlay_path(&dir, "u");
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    assert_eq!(read_mark(&path).unwrap(), Some(Mark { high_water: 0 }));
    drop(o);
    assert!(!mark_path(&path).exists() && !path.exists(), "a file not kept goes with its mark");
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    o.set_persist(true);
    write(&o, &b, 3, 3, 1);
    o.freeze().unwrap();
    drop(o);
    assert_eq!(read_mark(&path).unwrap(), Some(Mark { high_water: 1 }), "a file kept keeps its mark");
    fs::write(mark_path(&path), "{\"solstice_overlay\": 1, \"made_at\": \"/elsewhere/u.qcow2\", \"high_water\": 1}\n").unwrap();
    assert_eq!(read_mark(&path).unwrap(), Some(Mark { high_water: 1 }));
    assert_eq!(remove_files(&dir, "u", &[]), 1);
    assert!(!path.exists(), "the file went");
    assert_eq!(names(&dir), ["u.qcow2.overlay"], "its mark alone stays");
    assert_eq!(read_mark(&path).unwrap(), Some(Mark { high_water: 1 }));
    // a mark that cannot be read is an error, not "unmarked"
    fs::write(mark_path(&path), b"{").unwrap();
    assert!(read_mark(&path).is_err());
    assert_eq!(read_mark(&dir.join("other.qcow2")).unwrap(), None);
    let _ = fs::remove_dir_all(&dir);
}

/// A layer's id is never given again in its file: not after a run deleted the layer, nor in a
/// later process after the highest one was removed by hand (the mark keeps the highest given).  A
/// file without a mark gives the next above the layers it holds.
#[test]
fn a_layer_id_is_never_given_twice() {
    let dir = temp_dir("high-water");
    let b = base();
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    o.set_persist(true);
    write(&o, &b, 3, 3, 1);
    assert_eq!(o.freeze().unwrap(), [1]);
    write(&o, &b, 4, 4, 1);
    assert_eq!(o.freeze().unwrap(), [2]);
    o.restore(&[1]).unwrap();
    assert_eq!(o.retain(&BTreeSet::from([1])), 1, "layer 2 deleted");
    write(&o, &b, 5, 5, 1);
    assert_eq!(o.freeze().unwrap(), [3], "not 2 again");
    drop(o);
    let path = overlay_path(&dir, "u");
    assert_eq!(read_mark(&path).unwrap().unwrap().high_water, 3);
    // layer 3 removed by hand, as `qemu-img snapshot -d` does: a later process's next layer is 4
    crate::qcow2::Qcow2::open(&path, true).unwrap().snapshot_delete("3").unwrap();
    let o = Overlay::open(&dir, "u", &BTreeSet::from([1]), &[1], SECTORS, SS).unwrap();
    o.set_persist(true);
    write(&o, &b, 6, 6, 1);
    assert_eq!(o.freeze().unwrap(), [4]);
    drop(o);
    assert_eq!(missing_layers(&dir, "u", &[3]).unwrap(), format!("the overlay {}: its layer 3 is gone (its checkpoint was deleted; no other layer takes its id)", path.display()));
    // unmarked (made before overlays were marked): the next above what it holds
    fs::remove_file(mark_path(&path)).unwrap();
    let o = Overlay::open(&dir, "u", &BTreeSet::from([1]), &[1], SECTORS, SS).unwrap();
    o.set_persist(true);
    write(&o, &b, 7, 7, 1);
    assert_eq!(o.freeze().unwrap(), [5]);
    drop(o);
    assert!(!mark_path(&path).exists(), "an unmarked file is not marked by a later run");
    let _ = fs::remove_dir_all(&dir);
}

/// The ids a file gave are never given again at its path once the file goes whole: through the
/// last handle of an overlay not kept, and through [`remove_files`] (a fold's end).  A file made
/// again there goes on above them.  A mark that cannot be read refuses the make.
#[test]
fn a_files_ids_are_never_given_again_at_its_path() {
    let dir = temp_dir("tombstone");
    let b = base();
    let path = overlay_path(&dir, "u");
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    write(&o, &b, 3, 3, 1);
    assert_eq!(o.freeze().unwrap(), [1]);
    drop(o);
    assert!(!path.exists(), "not kept: the file went");
    assert_eq!(names(&dir), ["u.qcow2.overlay"]);
    assert_eq!(read_mark(&path).unwrap(), Some(Mark { high_water: 1 }), "its mark stayed");
    let o = Overlay::open(&dir, "u", &BTreeSet::new(), &[], SECTORS, SS).unwrap();
    write(&o, &b, 4, 4, 1);
    assert_eq!(o.freeze().unwrap(), [2], "made again: above the id it gave");
    write(&o, &b, 5, 5, 1);
    assert_eq!(o.freeze().unwrap(), [3]);
    o.set_persist(true);
    drop(o);
    assert_eq!(remove_files(&dir, "u", &[]), 1);
    assert!(!path.exists());
    assert_eq!(read_mark(&path).unwrap(), Some(Mark { high_water: 3 }));
    assert!(Overlay::open(&dir, "u", &BTreeSet::from([3]), &[3], SECTORS, SS).is_err(), "its layers are gone with it");
    let o = Overlay::open(&dir, "u", &BTreeSet::new(), &[], SECTORS, SS).unwrap();
    write(&o, &b, 6, 6, 1);
    assert_eq!(o.freeze().unwrap(), [4]);
    drop(o);
    // a mark that cannot be read: the ids given cannot be known
    fs::write(mark_path(&path), b"{").unwrap();
    assert!(Overlay::create(&dir, "u", SECTORS, SS).is_err());
    assert!(!path.exists());
    let _ = fs::remove_dir_all(&dir);
}

/// A takeover lock a crashed process left (killed between making `.lock.takeover` and removing
/// it), beside the stale lock it was taking over: the next open takes both over, said in its
/// note, and leaves neither behind.
#[test]
fn a_stale_takeover_lock_does_not_block_the_overlay() {
    let dir = temp_dir("takeover");
    let o = Overlay::create(&dir, "u", SECTORS, SS).unwrap();
    o.set_persist(true);
    drop(o);
    // a pid that has ended
    let mut c = solstice_host::process::this_program().unwrap().arg("--list").stdout(std::process::Stdio::null()).spawn().unwrap();
    let dead = c.id();
    c.wait().unwrap();
    if solstice_host::process::process_alive(dead as i32) {
        let _ = fs::remove_dir_all(&dir);
        return; // the pid was given again at once: nothing to judge
    }
    fs::write(dir.join("u.qcow2.lock"), format!("solstice pid {dead} holds x\n")).unwrap();
    fs::write(dir.join("u.qcow2.lock.takeover"), format!("solstice pid {dead} holds x\n")).unwrap();
    let o = Overlay::open(&dir, "u", &BTreeSet::new(), &[], SECTORS, SS).unwrap();
    assert!(o.open_notes().iter().any(|n| n.contains("STALE LOCK") && n.contains("u.qcow2.lock.takeover")), "{:?}", o.open_notes());
    o.set_persist(true);
    drop(o);
    assert_eq!(names(&dir), ["u.qcow2", "u.qcow2.overlay"], "no lock is left behind");
    let _ = fs::remove_dir_all(&dir);
}
