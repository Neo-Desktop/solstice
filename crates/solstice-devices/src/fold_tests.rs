use super::*;
use crate::cow::Overlay;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

const G: DiskGeometry = DiskGeometry { sectors: 0x400, sector_size: 520, header_bytes: 8 };
const SS: usize = 520;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("solstice-fold-{tag}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn sectors(byte: u8, n: usize) -> Vec<u8> {
    vec![byte; n * SS]
}

/// An image with sectors 0x10..0x20 = 0xAA and 0x300 = 0xBB, written through the engine (its
/// generation 1), and an overlay over it whose file stays: two layers frozen, and the active
/// state frozen as a fold freezes it.  Returns the image, the overlay, its chain, and the disk
/// the overlay shows (every sector), which a fold must produce.
fn overlaid(dir: &Path) -> (PathBuf, Overlay, Vec<LayerId>, Vec<u8>) {
    let image = dir.join("disk.img");
    {
        let mut img = DasdImage::open(&image, G, true).unwrap();
        img.write_at(0x10 * SS as u64, &sectors(0xAA, 0x10)).unwrap();
        img.write_at(0x300 * SS as u64, &sectors(0xBB, 1)).unwrap();
    }
    assert_eq!(generation(&image), 1);
    let mut img = DasdImage::open(&image, G, false).unwrap();
    let mut base = |off: u64, buf: &mut [u8]| img.read_at(off, buf);
    let o = Overlay::create(&dir.join("cow"), "unit0", G.sectors, SS).unwrap();
    o.set_persist(true);
    o.write(0x12, &sectors(1, 2), &mut base).unwrap();
    o.write(0x200, &sectors(2, 8), &mut base).unwrap();
    o.freeze().unwrap();
    o.write(0x13, &sectors(3, 1), &mut base).unwrap();
    o.write(0x300, &sectors(0, 1), &mut base).unwrap(); // zeros over the image's sector
    o.fill(0x380, 0x10, 0x5A, &mut base).unwrap();
    o.freeze().unwrap();
    o.write(0x201, &sectors(4, 1), &mut base).unwrap();
    let chain = o.freeze().unwrap();
    assert_eq!(chain, vec![3]);
    let mut seen = vec![0u8; G.sectors as usize * SS];
    o.read(0, &mut seen, &mut base).unwrap();
    (image, o, chain, seen)
}

fn marker(image: &Path, dir: &Path, chain: Vec<LayerId>, target: Option<PathBuf>) -> Marker {
    Marker { phase: Phase::Fold { chain }, image: image.to_path_buf(), target, generation: 1, overlay_dir: dir.join("cow"), overlay: "unit0".into(), geometry: G, borrowed: Vec::new() }
}

/// The unit's bytes the image at `path` holds, in whichever format it is.
fn whole(path: &Path) -> Vec<u8> {
    let mut b = vec![0u8; G.sectors as usize * SS];
    crate::dasd::Store::open(path, false).unwrap().read_at(0, &mut b).unwrap();
    b
}

fn overlay_files(dir: &Path) -> usize {
    fs::read_dir(dir.join("cow")).map_or(0, |d| d.count())
}

#[test]
fn a_marker_reads_back_as_written() {
    let dir = temp_dir("marker");
    let image = dir.join("d.img");
    for m in [
        Marker { phase: Phase::Run { pid: 77 }, ..marker(&image, &dir, vec![], None) },
        marker(&image, &dir, vec![1, 4, 9], Some(dir.join("new/storage/dasd0.img"))),
        Marker { borrowed: vec![1, 4], ..marker(&image, &dir, vec![1, 4, 9], None) },
    ] {
        m.write().unwrap();
        assert_eq!(read_marker(&image).unwrap().as_ref(), Some(&m));
        if let Some(t) = &m.target {
            assert_eq!(read_marker(t).unwrap().as_ref(), Some(&m), "the new image carries it too");
        }
        m.remove().unwrap();
        assert_eq!(read_marker(&image).unwrap(), None);
    }
    fs::write(marker_path(&image), "{\"format\": 9}").unwrap();
    let e = read_marker(&image).unwrap_err().to_string();
    assert!(e.contains("not a format 2 marker") && e.contains("remove it to discard the overlay"), "{e}");
    let _ = fs::remove_dir_all(&dir);
}

/// A format 1 marker (an earlier engine's) is refused by its phase: in a run the image is
/// untouched and removing the marker discards the writes; in a fold the image is half folded
/// and only the build that made it can finish it.  The image is refused either way.
#[test]
fn a_format_1_marker_is_refused_by_its_phase() {
    let dir = temp_dir("format1");
    let image = dir.join("d.img");
    drop(DasdImage::open(&image, G, true).unwrap());
    let fold_text = "finish it with the build that made it; removing it leaves the image half folded";
    for (marker, says, not) in [
        (r#"{"format": 1, "phase": "run", "pid": 7}"#, "remove it to discard the debugger's writes", fold_text),
        (r#"{"format": 1, "phase": "fold", "chain": [1, 2]}"#, fold_text, "remove it to discard the debugger's writes"),
        (r#"{"format": 1}"#, fold_text, "remove it to discard the debugger's writes"),
    ] {
        fs::write(marker_path(&image), marker).unwrap();
        let e = read_marker(&image).unwrap_err().to_string();
        assert!(e.contains("an earlier engine's") && e.contains(says) && !e.contains(not), "{marker}: {e}");
        let e = DasdImage::open(&image, G, true).unwrap_err();
        assert!(e.to_string().contains(says), "the image is refused: {e}");
    }
    fs::remove_file(marker_path(&image)).unwrap();
    drop(DasdImage::open(&image, G, true).unwrap());
    let _ = fs::remove_dir_all(&dir);
}

/// A fold stopped midway leaves its marker; the next open of the image finishes it: the image
/// is the disk the overlay showed, its generation the attach's plus one (bumped before the
/// first sector, so already at the interruption), the marker and the overlay's files gone.
#[test]
fn an_interrupted_fold_into_the_image_is_finished_by_the_next_open() {
    let dir = temp_dir("keep");
    let (image, o, chain, want) = overlaid(&dir);
    drop(o);
    assert_eq!(overlay_files(&dir), 2, "persisted: the overlay's file and its mark");
    let m = marker(&image, &dir, chain, None);
    m.write().unwrap();
    FAIL_AFTER.with(|f| f.set(Some(2)));
    let e = DasdImage::open(&image, G, true).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Interrupted, "{e}");
    assert_eq!(read_marker(&image).unwrap().as_ref(), Some(&m), "the marker stays");
    assert_eq!(generation(&image), 2, "the generation moved before any sector");
    assert_ne!(whole(&image), want, "the fold did not finish");
    let img = DasdImage::open(&image, G, true).unwrap();
    let note = img.fold_note().unwrap().to_string();
    assert!(note.contains("folded into") && note.contains("generation 2"), "{note}");
    drop(img);
    assert_eq!(whole(&image), want, "the image is the disk the overlay showed");
    assert_eq!(generation(&image), 2, "bumped once");
    assert!(!marker_path(&image).exists());
    assert_eq!(overlay_files(&dir), 1, "the overlay's files went but its mark, keeping the ids it gave");
    let img = DasdImage::open(&image, G, true).unwrap();
    assert!(img.fold_note().is_none(), "nothing left to fold");
    drop(img);
    let _ = fs::remove_dir_all(&dir);
}

/// A fold run again over a finished one (an interruption after its last sector) writes the
/// same image.
#[test]
fn a_fold_is_idempotent() {
    let dir = temp_dir("again");
    let (image, o, chain, want) = overlaid(&dir);
    drop(o);
    let m = marker(&image, &dir, chain.clone(), None);
    let mut img = DasdImage::open_unsettled(&image, G).unwrap();
    // the chain written by hand once, then the marker's fold over it
    fs::write(generation_path(&image), "2\n").unwrap();
    img.fold_writes(true);
    Chain::open(&dir.join("cow"), "unit0", &chain, G.sectors, SS).unwrap().merged(7 * SS as u64, &mut |off, raw| img.write_at(off, raw)).unwrap();
    drop(img);
    assert_eq!(whole(&image), want);
    m.write().unwrap();
    drop(DasdImage::open(&image, G, true).unwrap());
    assert_eq!((whole(&image), generation(&image)), (want, 2));
    let _ = fs::remove_dir_all(&dir);
}

/// A fold of a chain over layers another run's checkpoints hold (a resumed package's) leaves
/// those layers in the overlay's file; the rest of the overlay goes.
#[test]
fn a_fold_leaves_the_borrowed_layers_files() {
    let dir = temp_dir("borrowed");
    let (image, o, chain, want) = overlaid(&dir);
    drop(o);
    let m = Marker { borrowed: vec![1, 2], ..marker(&image, &dir, chain, None) };
    m.write().unwrap();
    drop(DasdImage::open(&image, G, true).unwrap());
    assert_eq!((whole(&image), generation(&image)), (want, 2), "the whole chain folded");
    assert_eq!(overlay_files(&dir), 2, "the file (and its mark) stays for the layers kept");
    assert_eq!(crate::cow::missing_layers(&dir.join("cow"), "unit0", &[1, 2]), None);
    assert!(crate::cow::missing_layers(&dir.join("cow"), "unit0", &[3]).is_some(), "the folded layer went");
    let _ = fs::remove_dir_all(&dir);
}

/// A new disk: the image is not changed; a write stopped midway is finished by opening the new
/// image (or the image), and the new image is the disk the overlay showed, the image's size,
/// at the attach's generation plus one.
#[test]
fn an_interrupted_new_image_is_finished_from_either_side() {
    for open_target in [true, false] {
        let dir = temp_dir("new");
        let (image, o, chain, want) = overlaid(&dir);
        drop(o);
        let before = (whole(&image), generation(&image), fs::metadata(&image).unwrap().len());
        let unit = |p: &Path| crate::dasd::Store::open(p, false).unwrap().size().unwrap();
        let target = dir.join("new/storage/dasd0.img");
        let m = marker(&image, &dir, chain, Some(target.clone()));
        m.write().unwrap();
        FAIL_AFTER.with(|f| f.set(Some(1)));
        assert_eq!(DasdImage::open(&image, G, true).unwrap_err().kind(), ErrorKind::Interrupted);
        assert!(marker_path(&image).exists() && marker_path(&target).exists(), "both markers stay");
        let opened = if open_target { &target } else { &image };
        let img = DasdImage::open(opened, G, true).unwrap();
        assert!(img.fold_note().unwrap().contains("written as"), "{:?}", img.fold_note());
        drop(img);
        assert_eq!(whole(&target), want, "open_target {open_target}");
        assert_eq!(unit(&target), unit(&image), "the unit's size");
        assert_eq!(generation(&target), 2);
        assert_eq!((whole(&image), generation(&image), fs::metadata(&image).unwrap().len()), before, "the image is untouched");
        assert!(!marker_path(&image).exists() && !marker_path(&target).exists());
        assert_eq!(overlay_files(&dir), 1, "its mark alone stays");
        let _ = fs::remove_dir_all(&dir);
    }
}

/// The image's marker gone but the new image's left (an interruption between the two
/// removals): the new image is whole, and its open only removes its marker.
#[test]
fn a_new_image_whose_source_has_no_marker_is_complete() {
    let dir = temp_dir("done");
    let image = dir.join("d.img");
    drop(DasdImage::open(&image, G, true).unwrap());
    let target = dir.join("t.img");
    fs::write(&target, b"whole").unwrap();
    let m = marker(&image, &dir, vec![1], Some(target.clone()));
    m.write().unwrap();
    fs::remove_file(marker_path(&image)).unwrap();
    let img = DasdImage::open(&target, G, false).unwrap();
    assert!(img.fold_note().unwrap().contains("completed earlier"));
    drop(img);
    assert_eq!(&fs::read(&target).unwrap()[..5], b"whole", "not written again");
    assert!(!marker_path(&target).exists());
    let _ = fs::remove_dir_all(&dir);
}

/// A run marker: this process's own overlay opens; another process's (a run that ended without
/// folding) is refused, saying how to discard it.  A fold over an image written since its
/// overlay was attached is refused; so is one whose overlay is gone.
#[test]
fn unfoldable_overlays_are_refused_until_their_marker_is_removed() {
    let dir = temp_dir("refuse");
    let (image, o, chain, _) = overlaid(&dir);
    let run = |pid| Marker { phase: Phase::Run { pid }, ..marker(&image, &dir, vec![], None) };
    run(std::process::id()).write().unwrap();
    drop(DasdImage::open(&image, G, true).expect("this process's own overlay"));
    run(u32::MAX).write().unwrap();
    let e = DasdImage::open(&image, G, true).unwrap_err().to_string();
    assert!(e.contains(&format!("pid {}", u32::MAX)) && e.contains("ended without folding") && e.contains(&format!("remove {}", marker_path(&image).display())), "{e}");
    assert!(DasdImage::open_fresh(&image, G, true).is_err(), "a fresh open is refused too");
    assert!(image.exists());
    // written since: generation 3 where the overlay was attached at 1
    fs::write(generation_path(&image), "3\n").unwrap();
    let before = whole(&image);
    marker(&image, &dir, chain.clone(), None).write().unwrap();
    let e = DasdImage::open(&image, G, true).unwrap_err().to_string();
    assert!(e.contains("at generation 3, its overlay was attached at generation 1"), "{e}");
    assert_eq!(whole(&image), before);
    // the new-disk form of the same
    let target = dir.join("t.img");
    marker(&image, &dir, chain.clone(), Some(target.clone())).write().unwrap();
    let e = DasdImage::open(&target, G, true).unwrap_err().to_string();
    assert!(e.contains("the new image") && e.contains("cannot be made from it"), "{e}");
    fs::remove_file(marker_path(&target)).unwrap();
    // the overlay's layers gone
    fs::write(generation_path(&image), "1\n").unwrap();
    o.set_persist(false);
    drop(o);
    marker(&image, &dir, chain, None).write().unwrap();
    let e = DasdImage::open(&image, G, true).unwrap_err().to_string();
    assert!(e.contains("cannot be completed without it"), "{e}");
    fs::remove_file(marker_path(&image)).unwrap();
    drop(DasdImage::open(&image, G, true).expect("discarded: the image as it is"));
    let _ = fs::remove_dir_all(&dir);
}

/// A run marker naming this process's pid that this process did not write (a dead process's
/// pid used again) is refused like another process's; a disowned one too.
#[test]
fn a_run_marker_with_this_pid_is_own_only_when_this_process_wrote_it() {
    let dir = temp_dir("pid");
    let image = dir.join("d.img");
    drop(DasdImage::open(&image, G, true).unwrap());
    let m = Marker { phase: Phase::Run { pid: std::process::id() }, ..marker(&image, &dir, vec![], None) };
    m.write().unwrap();
    assert!(m.is_own_run());
    let text = fs::read(marker_path(&image)).unwrap();
    m.remove().unwrap();
    fs::write(marker_path(&image), &text).unwrap();
    let e = DasdImage::open(&image, G, true).unwrap_err().to_string();
    assert!(e.contains("ended without folding"), "{e}");
    m.write().unwrap();
    drop(DasdImage::open(&image, G, true).expect("written by this process"));
    m.disown();
    assert!(DasdImage::open(&image, G, true).is_err(), "disowned: the run is over");
    let _ = fs::remove_dir_all(&dir);
}

/// A fold marker whose image is gone is refused, and no image is made in its place: neither
/// folded into nor copied as a new image from an empty one.
#[test]
fn a_fold_marker_without_its_image_is_refused() {
    for target in [None, Some("t.img")] {
        let dir = temp_dir("gone");
        let (image, o, chain, _) = overlaid(&dir);
        drop(o);
        let target = target.map(|t| dir.join(t));
        marker(&image, &dir, chain, target.clone()).write().unwrap();
        fs::remove_file(&image).unwrap();
        let e = DasdImage::open(&image, G, true).unwrap_err();
        assert!(e.to_string().contains("is gone"), "{target:?}: {e}");
        assert!(!image.exists(), "{target:?}: not made");
        if let Some(t) = &target {
            let e = DasdImage::open(t, G, true).unwrap_err();
            assert!(e.to_string().contains("is gone"), "{e}");
            assert!(marker_path(t).exists(), "the new image's marker stays");
        }
        assert!(overlay_files(&dir) > 0, "{target:?}: the overlay stays");
        let _ = fs::remove_dir_all(&dir);
    }
}

/// A run resumed from a later checkpoint borrows every layer the overlay's file holds, not only
/// the one its chain names: an earlier checkpoint of the first run stands on another layer of the
/// same file, so a fold at the resumed run's end (new or keep) leaves it, and deletes only the
/// resumed run's own.
#[test]
fn a_resumed_runs_fold_keeps_every_layer_the_file_held() {
    for to_new in [true, false] {
        let dir = temp_dir("ancestor");
        let (image, o, _chain, _want) = overlaid(&dir);
        // the first run's checkpoints: C1 on layer 1, C2 on layer 3
        o.release(&std::collections::BTreeSet::from([1, 3]));
        drop(o);
        let cow = dir.join("cow");
        let o = Overlay::open(&cow, "unit0", &std::collections::BTreeSet::from([3]), &[3], G.sectors, SS).unwrap();
        assert_eq!(o.borrowed(), vec![1, 3], "every layer the file holds");
        let mut img = DasdImage::open(&image, G, false).unwrap();
        o.write(0x40, &sectors(9, 1), &mut |off, buf| img.read_at(off, buf)).unwrap();
        drop(img);
        let chain = o.freeze().unwrap();
        assert_eq!(chain, vec![4]);
        o.set_persist(true);
        let borrowed = o.borrowed();
        drop(o);
        let target = to_new.then(|| dir.join("new/storage/dasd0.img"));
        let m = Marker { borrowed, ..marker(&image, &dir, chain, target) };
        m.write().unwrap();
        drop(DasdImage::open(&image, G, false).unwrap());
        assert!(read_marker(&image).unwrap().is_none(), "folded");
        assert_eq!(generation(&image), if to_new { 1 } else { 2 }, "new: the image untouched");
        assert_eq!(crate::cow::missing_layers(&cow, "unit0", &[1]), None, "C1's layer stays");
        assert_eq!(crate::cow::missing_layers(&cow, "unit0", &[3]), None, "C2's layer stays");
        assert!(crate::cow::missing_layers(&cow, "unit0", &[4]).is_some(), "the resumed run's own went");
        let _ = fs::remove_dir_all(&dir);
    }
}

/// A fold into a qcow2 image that has snapshots of its own writes only the image's active
/// table: each snapshot reads byte for byte as it did, and the file's counts stay right.
#[test]
fn a_fold_into_a_qcow2_image_leaves_its_own_snapshots() {
    let dir = temp_dir("qcow2-snaps");
    let image = dir.join("disk.qcow2");
    drop(crate::dasd::Store::create(&image, G.sectors * SS as u64, crate::dasd::Format::Qcow2).unwrap());
    {
        let mut img = DasdImage::open(&image, G, true).unwrap();
        img.write_at(0x10 * SS as u64, &sectors(0xAA, 0x10)).unwrap();
    }
    let mut q = crate::qcow2::Qcow2::open(&image, true).unwrap();
    let snap = q.snapshot_create("before").unwrap();
    let mut saved = vec![0u8; G.sectors as usize * SS];
    q.read_snapshot(&snap, 0, &mut saved, &mut crate::qcow2::zeros).unwrap();
    drop(q);
    let mut img = DasdImage::open(&image, G, false).unwrap();
    let mut base = |off: u64, buf: &mut [u8]| img.read_at(off, buf);
    let o = Overlay::create(&dir.join("cow"), "unit0", G.sectors, SS).unwrap();
    o.set_persist(true);
    o.write(0x12, &sectors(1, 2), &mut base).unwrap();
    o.write(0x200, &sectors(2, 8), &mut base).unwrap();
    o.write(0x14, &sectors(0, 1), &mut base).unwrap(); // zeros over the image's sector
    let chain = o.freeze().unwrap();
    let mut want = vec![0u8; G.sectors as usize * SS];
    o.read(0, &mut want, &mut base).unwrap();
    drop(o);
    drop(img);
    let generation_then = generation(&image);
    Marker { generation: generation_then, ..marker(&image, &dir, chain, None) }.write().unwrap();
    drop(DasdImage::open(&image, G, true).unwrap());
    assert!(read_marker(&image).unwrap().is_none(), "folded");
    assert_eq!(whole(&image), want, "the image is the disk the overlay showed");
    let mut q = crate::qcow2::Qcow2::open(&image, false).unwrap();
    assert_eq!(q.snapshots().len(), 1, "its snapshot stays");
    let mut after = vec![0u8; G.sectors as usize * SS];
    q.read_snapshot(&snap, 0, &mut after, &mut crate::qcow2::zeros).unwrap();
    assert!(after == saved, "the snapshot reads as it did");
    assert_eq!(q.check().unwrap(), Vec::new(), "the file's counts are right");
    drop(q);
    let t = solstice_host::tool::Tool::QemuImg;
    if t.found() {
        let out = t.command().args(["check", image.to_str().unwrap()]).output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && text.contains("No errors"), "{text}");
    } else {
        eprintln!("no qemu-img on this host: its check is not run");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// A fold at the end of a run resumed from a checkpoint, its overlay still open in the process:
/// the layers the run made go through the open overlay at once (no second lock on its file),
/// the borrowed ones stay, and the note counts what went.
#[test]
fn a_resumed_runs_fold_with_its_overlay_open_removes_its_layers_at_once() {
    let dir = temp_dir("live-fold");
    let (image, o, _chain, _want) = overlaid(&dir);
    o.release(&std::collections::BTreeSet::from([1, 3]));
    drop(o);
    let cow = dir.join("cow");
    let o = Overlay::open(&cow, "unit0", &std::collections::BTreeSet::from([3]), &[3], G.sectors, SS).unwrap();
    let mut img = DasdImage::open(&image, G, false).unwrap();
    o.write(0x40, &sectors(9, 1), &mut |off, buf| img.read_at(off, buf)).unwrap();
    o.freeze().unwrap();
    o.write(0x41, &sectors(8, 1), &mut |off, buf| img.read_at(off, buf)).unwrap();
    let chain = o.freeze().unwrap();
    assert_eq!(chain, vec![5]);
    let mut want = vec![0u8; G.sectors as usize * SS];
    o.read(0, &mut want, &mut |off, buf| img.read_at(off, buf)).unwrap();
    drop(img);
    o.set_persist(true);
    let m = Marker { borrowed: o.borrowed(), ..marker(&image, &dir, chain, None) };
    m.write().unwrap();
    let t = std::time::Instant::now();
    let img = DasdImage::open(&image, G, false).unwrap();
    // no lock is waited for; the bound leaves room for a loaded host
    assert!(t.elapsed() < std::time::Duration::from_millis(1900), "no wait for a lock: {:?}", t.elapsed());
    let note = img.fold_note().unwrap().to_string();
    assert!(note.contains("2 overlay layer(s) and file(s) removed"), "{note}");
    drop(img);
    assert_eq!(whole(&image), want, "folded");
    o.set_persist(false);
    drop(o);
    for (id, stays) in [(1, true), (3, true), (4, false), (5, false)] {
        assert_eq!(crate::cow::missing_layers(&cow, "unit0", &[id]).is_none(), stays, "layer {id}");
    }
    assert!(!cow.join("unit0.qcow2.lock").exists(), "the lock went with the overlay");
    let _ = fs::remove_dir_all(&dir);
}
