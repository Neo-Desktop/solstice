//! Checkpoints driven against the debugger's test machine (no disks: the overlays' own tests
//! are `solstice_devices::cow`'s).

use std::path::PathBuf;

use solstice_formats::json::Value;
use solstice_machine_ppcas::machine::Register;

use super::Command as Cp;
use crate::debug::families::FamilyCommand;
use crate::debug::tests::{harness, registers, stopped, waiting, START, WAIT};
use crate::debug::*;
use crate::run::{Ea, Step};

fn cp(c: Cp) -> Command {
    Command::Family(FamilyCommand::Checkpoint(c))
}

fn value(r: Result<Reply, DebugError>) -> Value {
    match r {
        Ok(Reply::Value(v)) => v,
        other => panic!("not a value: {other:?}"),
    }
}

fn cow_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("solstice-checkpoints-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// What the client sees of the machine: the step, the loop's registers and the PC, the stored word.
fn seen(c: &DebugClient) -> (u64, Vec<u64>, Vec<u8>) {
    let Reply::Status(st) = c.send(Command::Status).unwrap() else { panic!() };
    let regs = registers(c, &[Register::Gpr(3), Register::Gpr(4), Register::Gpr(5), Register::Pc, Register::Lr, Register::Msr]);
    let Reply::Bytes(word) = c.send(Command::ReadReal { real: 0x2000, len: 4 }).unwrap() else { panic!() };
    (st.step, regs, word)
}

/// A checkpoint restored twice runs on to the same machine both times; the breakpoints are
/// kept and armed again; the reply says what was restored and what kept.
#[test]
fn a_checkpoint_restored_twice_runs_on_to_the_same_machine_and_keeps_the_breakpoints() {
    let dir = cow_dir("twice");
    let options = DebugOptions { checkpoint_dir: Some(dir.clone()), ..waiting() };
    let (mut ipl, mdir) = harness("cp-twice", Some(options));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        stopped(c.send(Command::Step { count: 1234 }));
        let saved = value(c.send(cp(Cp::Save { name: "pre".into() })));
        let at = seen(&c);
        assert_eq!(saved.get("saved").and_then(|s| s.get("step")).and_then(Value::as_i64), Some(1234));
        let Reply::Breakpoint(b) = c.send(Command::BreakAdd(BreakpointSpec::at(BreakpointTarget::Effective(START + 8)))).unwrap() else { panic!() };
        let mut after = Vec::new();
        for round in 0..3 {
            if round > 0 {
                let r = value(c.send(cp(Cp::Restore { name: "pre".into() })));
                assert_eq!(seen(&c), at, "round {round}: the machine as saved");
                let stop = r.get("stop").unwrap();
                assert_eq!(stop.get("reason").and_then(Value::as_str), Some("condition"));
                assert_eq!(stop.get("step").and_then(Value::as_i64), Some(1234));
                assert!(r.get("restored").and_then(Value::as_array).is_some_and(|a| a.len() == super::RESTORED.len()));
                assert!(r.get("kept").and_then(Value::as_array).is_some_and(|a| a.iter().any(|k| k.as_str().unwrap().starts_with("breakpoints"))));
                assert_eq!(r.get("checkpoint").and_then(|c| c.get("restores")).and_then(Value::as_i64), Some(round));
                let Reply::Breakpoints(kept) = c.send(Command::BreakList).unwrap() else { panic!() };
                assert_eq!(kept.iter().map(|k| (k.id, k.sites.len())).collect::<Vec<_>>(), [(b.id, 1)], "kept and armed");
            }
            // to the breakpoint, then 5000 more
            let epoch = handle.epoch();
            c.send(Command::Continue).unwrap();
            let (_, hit) = handle.wait_stop(epoch, WAIT).expect("the breakpoint");
            assert_eq!(hit.reason, PauseReason::Breakpoint(b.id), "round {round}");
            stopped(c.send(Command::Step { count: 5000 }));
            after.push((hit.step, seen(&c)));
        }
        assert_eq!(after[1], after[0], "the first restore runs on as the run from the save did");
        assert_eq!(after[2], after[0], "and the second");
        let list = value(c.send(cp(Cp::List)));
        assert_eq!(list.get("current").and_then(Value::as_str), Some("pre"));
        c.send(Command::BreakRemove(b.id)).unwrap();
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(200_000));
    client.join().unwrap();
    let trace = std::fs::read_to_string(crate::session::current(&mdir).unwrap().join("trace.log")).unwrap();
    for line in ["DEBUG| checkpoint.save pre at step 1234", "DEBUG| checkpoint.restore pre: from step", "(condition: checkpoint pre restored)"] {
        assert!(trace.contains(line), "{line}");
    }
    let run = dir.read_dir().unwrap().next().unwrap().unwrap().path();
    assert!(run.join("checkpoints/pre.tar").is_file());
    drop(ipl.system.chassis.debug.take());
    assert!(!run.exists(), "the run's checkpoints go with it");
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(mdir);
}

/// Forks of one checkpoint each begin where it stood and go their own way; deleting one
/// leaves the others; a fork of nothing, an unknown name, a bad or a taken name are refused.
#[test]
fn forks_branch_from_one_checkpoint_and_each_refusal_is_said() {
    let dir = cow_dir("forks");
    let options = DebugOptions { checkpoint_dir: Some(dir.clone()), ..waiting() };
    let (mut ipl, mdir) = harness("cp-forks", Some(options));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        assert_eq!(c.send(cp(Cp::Fork { name: "a".into(), from: None })).unwrap_err().kind, "bad-request", "nothing to fork from");
        stopped(c.send(Command::Step { count: 100 }));
        value(c.send(cp(Cp::Save { name: "base".into() })));
        let base = seen(&c);
        for (name, n) in [("a", 300u64), ("b", 700)] {
            let r = value(c.send(cp(Cp::Fork { name: name.into(), from: None })));
            assert_eq!(r.get("forked_from").and_then(Value::as_str), Some("base"));
            assert_eq!(seen(&c), base, "fork {name} begins where base stood");
            stopped(c.send(Command::Step { count: n }));
            value(c.send(cp(Cp::Save { name: format!("{name}-end") })));
            c.send(cp(Cp::Restore { name: "base".into() })).unwrap();
        }
        value(c.send(cp(Cp::Restore { name: "a-end".into() })));
        assert_eq!(seen(&c).0, 400);
        value(c.send(cp(Cp::Restore { name: "b-end".into() })));
        assert_eq!(seen(&c).0, 800, "b's run is its own");
        let list = value(c.send(cp(Cp::List)));
        let names: Vec<(String, Option<String>)> = list
            .get("checkpoints")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .map(|c| (c.get("name").and_then(Value::as_str).unwrap().to_string(), c.get("parent").and_then(Value::as_str).map(str::to_string)))
            .collect();
        let p = |s: &str| Some(s.to_string());
        assert_eq!(names, [("a".into(), p("base")), ("a-end".into(), p("a")), ("b".into(), p("base")), ("b-end".into(), p("b")), ("base".into(), None)]);
        let d = value(c.send(cp(Cp::Delete { name: "a".into() })));
        assert_eq!(d.get("deleted").and_then(Value::as_str), Some("a"));
        value(c.send(cp(Cp::Restore { name: "a-end".into() })));
        assert_eq!(seen(&c).0, 400, "a's own save outlives a");
        // refusals
        let kind = |cmd: Cp| c.send(cp(cmd)).unwrap_err();
        let e = kind(Cp::Restore { name: "nope".into() });
        assert!(e.kind == "bad-request" && e.message.contains("no checkpoint nope (there are: a-end, b, b-end, base)"), "{e:?}");
        assert_eq!(kind(Cp::Delete { name: "a".into() }).kind, "bad-request");
        assert_eq!(kind(Cp::Fork { name: "c".into(), from: Some("a".into()) }).kind, "bad-request");
        assert_eq!(kind(Cp::Save { name: "base".into() }).kind, "bad-request", "taken");
        assert_eq!(kind(Cp::Fork { name: "b".into(), from: None }).kind, "bad-request", "taken");
        for bad in ["", ".hidden", "a/b", "x y", &"n".repeat(65)] {
            assert_eq!(kind(Cp::Save { name: bad.to_string() }).kind, "bad-request", "{bad:?}");
        }
        // running: a save is refused, a listing answered
        c.send(Command::Continue).unwrap();
        assert_eq!(kind(Cp::Save { name: "late".into() }).kind, "not-paused");
        assert!(c.send(cp(Cp::List)).is_ok());
        c.detach().unwrap();
    });
    // a budget the run cannot reach before the client's last requests: a run that ended would
    // leave them unanswered
    let _ = ipl.run(Ea(START), Step(20_000_000));
    client.join().unwrap();
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(mdir);
}

/// Without `[debug] checkpoints` every checkpoint command is refused, saying so; a debugger
/// with read access may list but not save.
#[test]
fn checkpoints_need_the_key_and_a_debugger_that_may_change_the_run() {
    for (tag, options, save_kind) in [
        ("no-dir", waiting(), "refused"),
        ("read-only", DebugOptions { checkpoint_dir: Some(cow_dir("ro")), access: DebugAccess::Read, ..waiting() }, "refused"),
    ] {
        let (mut ipl, mdir) = harness(&format!("cp-{tag}"), Some(options.clone()));
        let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
        let has_dir = options.checkpoint_dir.is_some();
        let client = std::thread::spawn(move || {
            handle.wait_stop(0, WAIT).unwrap();
            let c = handle.attach("test", true).unwrap();
            let e = c.send(cp(Cp::Save { name: "x".into() })).unwrap_err();
            assert_eq!(e.kind, save_kind);
            let needs = if has_dir { "[debug] access = \"checkpoint\"" } else { "[debug] checkpoints = \"DIR\"" };
            assert!(e.message.contains(needs), "{e:?}");
            assert_eq!(c.send(cp(Cp::List)).is_ok(), has_dir);
            for cmd in [Cp::Restore { name: "x".into() }, Cp::Fork { name: "y".into(), from: Some("x".into()) }, Cp::Delete { name: "x".into() }] {
                assert_eq!(c.send(cp(cmd)).unwrap_err().kind, "refused");
            }
            c.detach().unwrap();
        });
        let _ = ipl.run(Ea(START), Step(10_000));
        client.join().unwrap();
        drop(ipl);
        if let Some(d) = options.checkpoint_dir {
            let _ = std::fs::remove_dir_all(d);
        }
        let _ = std::fs::remove_dir_all(mdir);
    }
}

/// An IPL under the overlays reads the load source as its unit does: within the checkpoints'
/// views a sector the overlay holds reads from the overlay, the rest from the image, and the
/// image file is read only.
#[test]
fn the_load_source_is_read_through_the_overlays() {
    let dir = cow_dir("load-source");
    std::fs::create_dir_all(&dir).unwrap();
    let image = dir.join("disk.img");
    let mut bytes = vec![0u8; 64 * 520];
    bytes[520..1040].fill(5);
    std::fs::write(&image, &bytes).unwrap();
    let o = solstice_devices::cow::Overlay::create(&dir.join("disks"), "unit0", 64, 520).unwrap();
    let mut s0 = vec![0u8; 520];
    let hb = crate::dasd::HEADER_BYTES as usize;
    s0[hb..hb + 4].copy_from_slice(&crate::dasd::init_record()[..4]);
    let mut base = |off: u64, buf: &mut [u8]| {
        buf.copy_from_slice(&bytes[off as usize..off as usize + buf.len()]);
        Ok(())
    };
    o.write(0, &s0, &mut base).unwrap();
    o.write(2, &[9u8; 520], &mut base).unwrap();
    let mut cps = super::Checkpoints::default();
    cps.overlays.push((image.clone(), o.clone()));
    let path = image.display().to_string();
    assert!(!crate::dasd::initialized(&path), "the image itself carries no initialization record");
    solstice_media::loadsource::read_through(cps.views(), || {
        assert!(crate::dasd::initialized(&path), "the overlay's sector 0 is the unit's");
        // sectors 0..3 from the middle of sector 0: overlay, image, overlay
        let got = solstice_media::loadsource::read_image(&image, 500, 3 * 520).unwrap();
        assert_eq!(got[..20], s0[500..]);
        assert!(got[20..540].iter().all(|b| *b == 5), "sector 1 from the image");
        assert!(got[540..1060].iter().all(|b| *b == 9), "sector 2 from the overlay");
        assert!(got[1060..].iter().all(|b| *b == 0));
        let end = solstice_media::loadsource::read_image(&image, 63 * 520 + 10, 1000).unwrap();
        assert_eq!(end.len(), 510, "a read at the image's end is short");
    });
    assert!(!crate::dasd::initialized(&path), "outside the views the image again");
    assert_eq!(std::fs::read(&image).unwrap(), bytes, "the image is only read");
    cps.overlays.clear();
    drop(o);
    let _ = std::fs::remove_dir_all(dir);
}

/// The IPL built for a resume reads the load source through the chain the state stands on: its
/// frozen layers over the image, the image only read; a chain the resume would refuse (the
/// image written since, a layer gone) refuses the view too.
#[test]
fn a_resume_reads_the_load_source_through_its_chain_or_refuses_it() {
    let dir = cow_dir("chain-view");
    std::fs::create_dir_all(&dir).unwrap();
    let image = dir.join("disk.img");
    let mut bytes = vec![0u8; 64 * 520];
    bytes[520..1040].fill(5);
    std::fs::write(&image, &bytes).unwrap();
    let disks = dir.join("disks");
    let o = solstice_devices::cow::Overlay::create(&disks, "unit0", 64, 520).unwrap();
    o.write(2, &[9u8; 520], &mut |off, buf| {
        buf.copy_from_slice(&bytes[off as usize..off as usize + buf.len()]);
        Ok(())
    })
    .unwrap();
    let layers = o.freeze().unwrap();
    o.release(&layers.iter().copied().collect());
    drop(o);
    let chain = crate::snapshot::ChainRef {
        image: image.clone(),
        dir: disks.clone(),
        name: "unit0".into(),
        layers: layers.clone(),
        generation: solstice_devices::dasd::generation(&image),
        sectors: 64,
        sector_size: 520,
    };
    let view = super::chain_view(&chain).unwrap();
    solstice_media::loadsource::read_through(vec![view], || {
        let got = solstice_media::loadsource::read_image(&image, 520, 2 * 520).unwrap();
        assert!(got[..520].iter().all(|b| *b == 5), "sector 1 from the image");
        assert!(got[520..].iter().all(|b| *b == 9), "sector 2 from the chain's layer");
    });
    assert_eq!(std::fs::read(&image).unwrap(), bytes, "the image is only read");
    // the image written since the chain was laid over it
    std::fs::write(solstice_devices::dasd::generation_path(&image), format!("{}", chain.generation + 1)).unwrap();
    let why = super::chain_view(&chain).err().unwrap();
    assert!(why.contains("the overlay chain this state stands on was laid over generation"), "{why}");
    std::fs::remove_file(solstice_devices::dasd::generation_path(&image)).unwrap();
    // a layer gone
    let gone = crate::snapshot::ChainRef { layers: vec![layers[0] + 7], ..chain.clone() };
    let why = super::chain_view(&gone).err().unwrap();
    assert!(why.contains("is gone"), "{why}");
    let _ = std::fs::remove_dir_all(dir);
}

/// While the overlays hold the disks an archival snapshot names each disk's chain (package
/// format 3): the writes so far frozen into a layer that the run's end keeps, as it keeps the
/// checkpoints' layers, while the active layer goes.
#[test]
fn an_archival_snapshot_taken_while_the_disks_are_overlaid_names_their_chains() {
    let dir = cow_dir("snapshot");
    let options = DebugOptions { checkpoint_dir: Some(dir.clone()), ..DebugOptions::loopback() };
    let (mut ipl, mdir) = harness("cp-snapshot", Some(options));
    let o = solstice_devices::cow::Overlay::create(&dir.join("disks"), "unit0", 64, 520).unwrap();
    o.write(3, &[7u8; 520], &mut solstice_devices::qcow2::zeros).unwrap();
    ipl.system.chassis.debug.as_mut().unwrap().checkpoints.overlays.push((dir.join("disk.img"), o.clone()));
    let req = crate::snapshot::Request { kind: crate::snapshot::Kind::Snapshot, reason: "test".into(), stop: false, answer: None };
    ipl.take(req);
    let snapshots = crate::assets::storage(&mdir).join(crate::snapshot::SNAPSHOTS);
    let package = snapshots.read_dir().unwrap().next().expect("a package written").unwrap().path();
    let members = crate::snapshot::read_package(&package, &|n| n == "manifest.json").unwrap();
    let text = String::from_utf8(members.into_iter().find(|(n, _)| n == "manifest.json").unwrap().1.unwrap()).unwrap();
    assert!(text.contains("\"format\": 3"), "{text}");
    let m = crate::snapshot::Manifest::parse(&text).unwrap();
    assert_eq!(m.chains.len(), 1);
    let c = &m.chains[0];
    assert_eq!((c.name.as_str(), c.layers.clone(), c.dir.clone(), c.sectors, c.sector_size), ("unit0", vec![1], dir.join("disks"), 64, 520));
    assert_eq!(m.panel, None, "an archival snapshot carries no panel's record");
    // the run's end (discard): the layer the snapshot names stays, the active layer goes
    o.write(4, &[8u8; 520], &mut solstice_devices::qcow2::zeros).unwrap();
    let config = ipl.system.chassis.config.clone();
    let lines = ipl.system.chassis.debug.as_mut().unwrap().checkpoints.end_run(&DiskWrites::Discard, &config, &mdir);
    assert!(lines.iter().all(Result::is_ok), "{lines:?}");
    drop(o);
    drop(ipl.system.chassis.debug.take());
    let mut names: Vec<String> = dir.join("disks").read_dir().unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["unit0.qcow2", "unit0.qcow2.overlay"], "the overlay's file, for the layer the snapshot names");
    assert_eq!(solstice_devices::cow::missing_layers(&dir.join("disks"), "unit0", &[1]), None);
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(mdir);
}

/// A restore in place takes the same steps after its load as a resume in a new process: the
/// drives' and the panel's views are published as the restored machine has them (a disc loaded
/// and the keylock turned since the save are not what the front panel shows after it), the
/// service processor's selections and what the front panel had seen are the checkpoint's.
#[test]
fn an_in_place_restore_publishes_the_drives_and_the_panel_as_restored() {
    let dir = cow_dir("views");
    let (mut ipl, mdir, mut dbg) = direct("cp-views", &dir);
    let run = |ipl: &mut crate::system::Ipl<'static>, dbg: &mut DebugController, cmd: Cp| {
        let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg, paused: true };
        super::execute(cmd, &mut cx)
    };
    // the machine holds the chassis's service processor, as a run's does: the panel shown is its
    ipl.machine.attach_service_processor(ipl.system.chassis.sp.clone());
    ipl.machine.declare_service_processor_panel(Some(crate::config::Keylock::Manual.code()), Some(crate::config::IplType::A.code()));
    ipl.system.bus_events.panel_seen = crate::bus::PanelSeen::new(3, false);
    let saved = value(run(&mut ipl, &mut dbg, Cp::Save { name: "a".into() }));
    let package = PathBuf::from(saved.get("saved").and_then(|s| s.get("package")).and_then(Value::as_str).unwrap());
    // the package's manifest carries the panel's record
    let members = crate::snapshot::read_package(&package, &|n| n == "manifest.json").unwrap();
    let m = crate::snapshot::Manifest::parse(&String::from_utf8(members[1].1.clone().unwrap()).unwrap()).unwrap();
    assert_eq!((m.kind.as_str(), m.reason.as_str()), ("checkpoint", "a"));
    let carry = m.panel.expect("the panel's record");
    assert_eq!((carry.selections.keylock, carry.selections.ipl_type, carry.seen), (Some(crate::config::Keylock::Manual.code()), Some(0), crate::bus::PanelSeen::new(3, false)));
    // since the save: a disc in the drive, the keylock turned, the IPL type selected, the panel seen further
    let iso = dir.join("disc.iso");
    std::fs::write(&iso, vec![0u8; 4096]).unwrap();
    ipl.system.chassis.drive.media.disc = Some(crate::media::Disc { file: iso.clone(), named: solstice_media::medium::Named::given(&iso.display().to_string()) });
    ipl.system.publish_drives();
    let mut sel = ipl.machine.service_processor_selections().unwrap();
    sel.keylock = Some(crate::config::Keylock::Normal.code());
    sel.ipl_type = Some(1);
    ipl.machine.put_service_processor_selections(sel);
    ipl.system.chassis.show_panel();
    ipl.system.bus_events.panel_seen = crate::bus::PanelSeen::new(9, true);
    let current = |ipl: &crate::system::Ipl| std::fs::read_to_string(ipl.system.chassis.session.dir.join(crate::media::CURRENT)).unwrap();
    let facts = |ipl: &crate::system::Ipl| ipl.system.chassis.feed.current().join("\n");
    assert!(current(&ipl).contains("disc.iso"), "{}", current(&ipl));
    assert!(facts(&ipl).contains("normal"), "{}", facts(&ipl));
    value(run(&mut ipl, &mut dbg, Cp::Restore { name: "a".into() }));
    assert!(current(&ipl).contains("\"path\": null"), "the drive as restored: {}", current(&ipl));
    let f = facts(&ipl);
    assert!(f.contains("manual") && !f.contains("normal"), "the panel as restored: {f}");
    let sel = ipl.machine.service_processor_selections().unwrap();
    assert_eq!((sel.keylock, sel.ipl_type), (Some(crate::config::Keylock::Manual.code()), Some(0)), "the selections the checkpoint kept");
    assert_eq!(ipl.system.bus_events.panel_seen, crate::bus::PanelSeen::new(3, false), "what the front panel had seen at the save");
    drop(dbg);
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(mdir);
}

/// A restore puts back the service processor's store and its write generation as saved, while
/// the disk holds what the run kept since: the store's baseline follows the restore, so the
/// restored store is kept where it differs from the disk's, and a record written after the
/// restore is due at once.
#[test]
fn a_restore_moves_the_service_processor_stores_baseline_to_the_restored_store() {
    let dir = cow_dir("nvbase");
    let (mut ipl, mdir, mut dbg) = direct("cp-nvbase", &dir);
    let run = |ipl: &mut crate::system::Ipl<'static>, dbg: &mut DebugController, cmd: Cp| {
        let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg, paused: true };
        super::execute(cmd, &mut cx)
    };
    ipl.machine.declare_service_processor(None);
    value(run(&mut ipl, &mut dbg, Cp::Save { name: "a".into() }));
    // since the save: the run wrote records and kept them, the disk past the checkpoint's store
    ipl.system.chassis.nv.disk_reflects(5, &[(0x10u32, vec![1u8, 2])].into_iter().collect());
    value(run(&mut ipl, &mut dbg, Cp::Restore { name: "a".into() }));
    let generation = ipl.machine.service_processor_nv_generation();
    let records: crate::chassis::Records = ipl.machine.service_processor_nv().into_iter().collect();
    assert_eq!(ipl.system.chassis.nv.persisted_generation, generation, "the baseline is the restored generation");
    assert!(ipl.system.chassis.nv.changed(&records).is_empty(), "the restored store is what the store holds");
    assert!(ipl.system.chassis.nv.due(generation + 1), "a record written after the restore is kept");
    drop(dbg);
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(mdir);
}

/// A restore keeps the patch table: a patch the restored storage does not hold is no longer
/// applied, one made with `reapply` is written again; the reply says whether the checkpoint
/// was made from a tainted state.
#[test]
fn a_restore_reapplies_the_patches_that_ask_and_says_the_checkpoints_taint() {
    use crate::debug::families::mutation::{Command as M, Guard, PatchSpec};
    let dir = cow_dir("patches");
    let options = DebugOptions { checkpoint_dir: Some(dir.clone()), access: DebugAccess::Write, ..waiting() };
    let (mut ipl, mdir) = harness("cp-patches", Some(options));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let c = handle.attach("test", true).unwrap();
        stopped(c.send(Command::Step { count: 10 }));
        let saved = value(c.send(cp(Cp::Save { name: "clean".into() })));
        assert_eq!(saved.get("saved").and_then(|s| s.get("tainted")), Some(&Value::from(false)));
        let patch = |name: &str, real: u64, reapply: bool| {
            let spec = PatchSpec { name: name.into(), target: BreakpointTarget::Real(real), data: vec![7], guard: Guard::Bytes(vec![0]), unguarded: false, reapply, source: None };
            c.send(Command::Family(FamilyCommand::Mutation(M::PatchApply(spec)))).unwrap();
        };
        patch("keep", 0x3000, true);
        patch("gone", 0x3004, false);
        let saved = value(c.send(cp(Cp::Save { name: "patched".into() })));
        assert!(saved.get("saved").and_then(|s| s.get("taint")).and_then(Value::as_str).is_some_and(|t| t.starts_with("DEBUG-TAINTED")));
        let r = value(c.send(cp(Cp::Restore { name: "clean".into() })));
        assert_eq!(r.get("checkpoint_tainted"), Some(&Value::from(false)));
        assert!(r.get("run_tainted").and_then(Value::as_str).is_some(), "the run stays tainted");
        assert_eq!(r.get("patches_reapplied").and_then(Value::as_array).map(|a| a.len()), Some(1));
        let byte = |real: u64| match c.send(Command::ReadReal { real, len: 1 }).unwrap() {
            Reply::Bytes(b) => b[0],
            other => panic!("{other:?}"),
        };
        assert_eq!((byte(0x3000), byte(0x3004)), (7, 0), "keep written again, gone not");
        let list = value(c.send(Command::Family(FamilyCommand::Mutation(M::PatchList))));
        let applied: Vec<(String, bool)> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p.get("name").and_then(Value::as_str).unwrap().to_string(), p.get("applied") == Some(&Value::from(true))))
            .collect();
        assert_eq!(applied, [("gone".to_string(), false), ("keep".to_string(), true)]);
        let r = value(c.send(cp(Cp::Restore { name: "patched".into() })));
        assert_eq!(r.get("checkpoint_tainted"), Some(&Value::from(true)));
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
    let trace = std::fs::read_to_string(crate::session::current(&mdir).unwrap().join("trace.log")).unwrap();
    assert!(trace.contains("checkpoint.restore patched: the checkpoint was made from a tainted state"));
    // the run stays tainted whatever is restored: the STOP block's line (`Chassis::unplug`)
    assert!(ipl.system.chassis.debug.as_ref().unwrap().taint_line().is_some_and(|t| t.starts_with("DEBUG-TAINTED: 3 debugger mutation(s)")));
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(mdir);
}

/// A checkpoint's package with its state cut short (its sections well formed, the system's one
/// byte short).
fn spoil(package: &std::path::Path) {
    use crate::snapshot::{read_package, write_package, Member};
    let members = read_package(package, &|_| true).unwrap();
    let mut out = Vec::new();
    for (name, data) in members {
        let mut data = data.unwrap();
        if name == "machine.state" {
            let p = solstice_formats::state::Parsed::parse(&data).unwrap();
            let mut f = solstice_formats::state::File::new();
            for s in &p.sections {
                let payload = if s.tag == "SYS_" { s.payload[..s.payload.len() - 1].to_vec() } else { s.payload.to_vec() };
                f.add(&s.tag, s.version, payload).unwrap();
            }
            data = f.to_bytes();
        }
        out.push((name, Member::Bytes(data)));
    }
    write_package(&package.with_extension(""), &out, false).unwrap();
}

/// A restore that fails once it began changing the machine leaves nothing to run: continue,
/// step and save are refused until a restore succeeds, and a client letting go stops the run.
/// A restore is marked in the events and the trace.
#[test]
fn a_restore_that_fails_partway_lets_nothing_run_until_one_succeeds() {
    let dir = cow_dir("broken");
    let options = DebugOptions { checkpoint_dir: Some(dir.clone()), ..waiting() };
    let (mut ipl, mdir) = harness("cp-broken", Some(options));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let c = handle.attach("test", true).unwrap();
        stopped(c.send(Command::Step { count: 5 }));
        value(c.send(cp(Cp::Save { name: "good".into() })));
        stopped(c.send(Command::Step { count: 5 }));
        value(c.send(cp(Cp::Save { name: "bad".into() })));
        let run = value(c.send(cp(Cp::List)));
        let state = PathBuf::from(run.get("dir").and_then(Value::as_str).unwrap()).join("checkpoints/bad.tar");
        spoil(&state);
        let e = c.send(cp(Cp::Restore { name: "bad".into() })).unwrap_err();
        assert_eq!(e.kind, "fault", "{e:?}");
        // a fork of it fails the same way and is not kept
        let e = c.send(cp(Cp::Fork { name: "f".into(), from: Some("bad".into()) })).unwrap_err();
        assert_eq!(e.kind, "fault", "{e:?}");
        let names: Vec<String> = value(c.send(cp(Cp::List))).get("checkpoints").and_then(Value::as_array).unwrap().iter().map(|c| c.get("name").unwrap().as_str().unwrap().to_string()).collect();
        assert_eq!(names, ["bad", "good"], "the failed fork is not listed");
        assert!(!state.with_file_name("f.tar").exists(), "nor its package kept");
        for cmd in [Command::Continue, Command::Step { count: 1 }, cp(Cp::Save { name: "x".into() })] {
            let e = c.send(cmd).unwrap_err();
            assert!(e.kind == "refused" && e.message.contains("restore a checkpoint first"), "{e:?}");
        }
        assert!(c.send(Command::Status).is_ok() && c.send(cp(Cp::List)).is_ok());
        let r = value(c.send(cp(Cp::Restore { name: "good".into() })));
        assert_eq!(r.get("stop").and_then(|s| s.get("step")).and_then(Value::as_i64), Some(5));
        assert_eq!(stopped(c.send(Command::Step { count: 2 })).step, 7, "runs again");
        // broken again, then let go: the run stops
        assert!(c.send(cp(Cp::Restore { name: "bad".into() })).is_err());
        c.detach().unwrap();
    });
    let end = ipl.run(Ea(START), Step(100_000));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    assert!(ipl.system.stopped_by().is_some_and(|s| s.contains("whose state is undefined")), "{:?}", ipl.system.stopped_by());
    assert!(ipl.machine.instructions_retired() < 100, "it did not run on");
    let session = crate::session::current(&mdir).unwrap();
    let events = std::fs::read_to_string(session.join("events.jsonl")).unwrap();
    assert!(events.contains("CHECKPOINT RESTORED: good -- the machine stands at step 5 again (it was at step 10)"), "{events}");
    assert!(events.contains("checkpoint.restore bad FAILED"));
    let trace = std::fs::read_to_string(session.join("trace.log")).unwrap();
    assert!(trace.contains("DEBUG| checkpoint.restore good: from step 10 back to step 5"));
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(mdir);
}

/// `[debug] checkpoints` says at the boot, and the first save says again (its reply and the
/// operator's log), that the disks' writes from the first save on are discarded at the run's
/// end; a later save does not repeat it.  Neither line is one of the run's events.
#[test]
fn the_boot_and_the_first_save_say_the_disks_writes_are_discarded() {
    let dir = cow_dir("notice");
    let options = DebugOptions { checkpoint_dir: Some(dir.clone()), ..waiting() };
    let (mut ipl, mdir) = harness("cp-notice", Some(options));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let first = value(c.send(cp(Cp::Save { name: "a".into() })));
        let note = first.get("disk_writes").and_then(Value::as_str).expect("the first save says it").to_string();
        assert!(note.contains("are DISCARDED when the run ends"), "{note}");
        let second = value(c.send(cp(Cp::Save { name: "b".into() })));
        assert!(second.get("disk_writes").is_none(), "said once");
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
    let session = crate::session::current(&mdir).unwrap();
    let op = std::fs::read_to_string(session.join("operator.log")).unwrap();
    let said: Vec<&str> = op.lines().filter(|l| l.contains("[debug] checkpoints") && l.contains("DISCARDED when the run ends")).collect();
    assert_eq!(said.len(), 2, "the boot and the first save: {op}");
    assert!(said[0].contains("DEBUG"), "{}", said[0]);
    let events = std::fs::read_to_string(session.join("events.jsonl")).unwrap();
    assert!(!events.contains("DISCARDED"), "not an event: {events}");
    drop(ipl);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The family performed directly on the harness's machine (no client), `dir` its
/// `[debug] checkpoints` directory.
fn direct(tag: &str, dir: &std::path::Path) -> (crate::system::Ipl<'static>, PathBuf, Box<DebugController>) {
    let options = DebugOptions { checkpoint_dir: Some(dir.to_path_buf()), api_listen: None, ..DebugOptions::loopback() };
    let (ipl, mdir) = harness(tag, Some(options));
    let dbg = ipl.system.chassis.debug.take().unwrap();
    (ipl, mdir, dbg)
}

/// A restore or a fork of a checkpoint saved in another IPL is refused, as is every command
/// but the listing without a processor; a run keeps at most `CHECKPOINTS_MAX` checkpoints.
#[test]
fn other_ipls_no_processor_and_the_checkpoint_limit_are_refused() {
    let dir = cow_dir("direct");
    let (mut ipl, mdir, mut dbg) = direct("cp-direct", &dir);
    let run = |ipl: &mut crate::system::Ipl<'static>, dbg: &mut DebugController, cmd: Cp| {
        let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg, paused: true };
        super::execute(cmd, &mut cx)
    };
    value(run(&mut ipl, &mut dbg, Cp::Save { name: "a".into() }));
    dbg.ipl += 1;
    let other = format!("checkpoint a was saved in IPL {}; the machine is in IPL {}", dbg.ipl - 1, dbg.ipl);
    for cmd in [Cp::Restore { name: "a".into() }, Cp::Fork { name: "b".into(), from: Some("a".into()) }] {
        let e = run(&mut ipl, &mut dbg, cmd).unwrap_err();
        assert!(e.kind == "refused" && e.message.contains(&other), "{e:?}");
    }
    assert_eq!(dbg.checkpoints.names(), ["a"], "the refused fork is not kept");
    dbg.ipl -= 1;
    {
        let mut cx = Cx { m: None, sys: None, dbg: &mut dbg, paused: false };
        for cmd in [Cp::Save { name: "x".into() }, Cp::Restore { name: "a".into() }, Cp::Fork { name: "y".into(), from: Some("a".into()) }] {
            assert_eq!(super::execute(cmd, &mut cx).unwrap_err().kind, "no-processor");
        }
        assert!(super::execute(Cp::List, &mut cx).is_ok());
    }
    // the limit: the table filled with copies of a's record
    let a = dbg.checkpoints.table["a"].clone();
    for i in 1..super::CHECKPOINTS_MAX {
        dbg.checkpoints.table.insert(format!("c{i}"), super::Checkpoint { name: format!("c{i}"), ..a.clone() });
    }
    for cmd in [Cp::Save { name: "over".into() }, Cp::Fork { name: "over".into(), from: Some("a".into()) }] {
        let e = run(&mut ipl, &mut dbg, cmd).unwrap_err();
        assert!(e.kind == "bad-request" && e.message.contains(&format!("{} checkpoints are kept at most; delete one first", super::CHECKPOINTS_MAX)), "{e:?}");
    }
    value(run(&mut ipl, &mut dbg, Cp::Delete { name: "c1".into() }));
    value(run(&mut ipl, &mut dbg, Cp::Save { name: "over".into() }));
    drop(dbg);
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(mdir);
}

/// The first save's overlays are all or none: a unit refusing its overlay takes them off the
/// units before it, and nothing is left in the directory; an overlay whose files are another's
/// live ones is refused without truncating them.
#[test]
fn a_first_save_that_cannot_overlay_every_disk_overlays_none() {
    use solstice_devices::dasd::{DasdImage, DasdUnit};
    use solstice_devices::{DiskGeometry, DiskUnit, StorageUnit};
    let dir = cow_dir("first-save");
    std::fs::create_dir_all(&dir).unwrap();
    let g = DiskGeometry { sectors: 0x100, sector_size: 520, header_bytes: 8 };
    let unit = |name: &str, through: bool| DasdUnit::on_image("test", DasdImage::open(&dir.join(name), g, false).unwrap()).with_write_through(through);
    let run_dir = dir.join("run");
    let mut units = vec![unit("a.img", true), unit("b.img", false)];
    let e = super::overlay_units(&mut |f| units.iter_mut().for_each(|u| f(u)), &run_dir).unwrap_err();
    assert!(e.contains("has no image it writes through"), "{e}");
    assert!(units[0].describe().contains("image") && !units[0].describe().contains("overlay"), "taken off again: {}", units[0].describe());
    assert!(!run_dir.exists(), "no overlay file left, nor the directories made for them");
    // again, the refusing unit gone: overlaid
    units.pop();
    let made = super::overlay_units(&mut |f| units.iter_mut().for_each(|u| f(u)), &run_dir).unwrap();
    assert_eq!(made.len(), 1);
    let one = solstice_devices::Sectors { headers: vec![0x11; 8], data: vec![0x11; 512] };
    units[0].write(3, &one).unwrap();
    // a second overlaying over the live files: refused, the live layer intact
    let mut other = vec![unit("c.img", true)];
    assert!(super::overlay_units(&mut |f| other.iter_mut().for_each(|u| f(u)), &run_dir).is_err());
    assert_eq!(units[0].read(3, 1).unwrap(), one, "the live overlay was not truncated");
    drop((units, other, made));
    let _ = std::fs::remove_dir_all(dir);
}

/// Two machines whose checkpoints directory is the same, their sessions of one name (begun in
/// the same second): each run has a directory of its own, the second `<session>-2`, and a
/// checkpoint of one name in each is two packages, neither replacing the other.
#[test]
fn two_runs_of_one_session_name_in_one_checkpoints_directory_keep_their_own() {
    let dir = cow_dir("shared");
    let (mut a, adir, mut adbg) = direct("cp-shared-a", &dir);
    let (mut b, bdir, mut bdbg) = direct("cp-shared-b", &dir);
    let session = a.system.chassis.session.dir.file_name().unwrap().to_string_lossy().into_owned();
    let same = bdir.join(crate::session::SESSIONS).join(&session);
    std::fs::create_dir_all(&same).unwrap();
    b.system.chassis.session.dir = same;
    let run = |ipl: &mut crate::system::Ipl<'static>, dbg: &mut DebugController, cmd: Cp| {
        let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg, paused: true };
        super::execute(cmd, &mut cx)
    };
    value(run(&mut a, &mut adbg, Cp::Save { name: "a".into() }));
    let first = adbg.checkpoints.table["a"].package.clone();
    let bytes = std::fs::read(&first).unwrap();
    value(run(&mut b, &mut bdbg, Cp::Save { name: "a".into() }));
    let second = bdbg.checkpoints.table["a"].package.clone();
    assert_eq!(adbg.checkpoints.run_dir.as_deref(), Some(dir.join(&session).as_path()));
    assert_eq!(bdbg.checkpoints.run_dir.as_deref(), Some(dir.join(format!("{session}-2")).as_path()));
    assert!(first.starts_with(dir.join(&session)) && second.starts_with(dir.join(format!("{session}-2"))), "{} {}", first.display(), second.display());
    assert_eq!(std::fs::read(&first).unwrap(), bytes, "the first run's package is its own");
    assert!(second.is_file());
    // the run keeps the name it got
    value(run(&mut b, &mut bdbg, Cp::Save { name: "b".into() }));
    assert!(bdbg.checkpoints.table["b"].package.starts_with(dir.join(format!("{session}-2"))));
    drop((adbg, bdbg, a, b));
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(adir);
    let _ = std::fs::remove_dir_all(bdir);
}

/// A first save whose overlays fail removes the run directory it made and nothing else: another
/// run's directory of the same name, its packages and its live overlay files, is left as it was;
/// the next save takes a directory of its own beside it.
#[test]
fn a_failed_first_save_leaves_another_runs_directory_alone() {
    use solstice_devices::dasd::{DasdImage, DasdUnit};
    use solstice_devices::DiskGeometry;
    let dir = cow_dir("taken");
    let images = cow_dir("taken-images");
    std::fs::create_dir_all(&images).unwrap();
    let (ipl, mdir, mut dbg) = direct("cp-taken", &dir);
    let other = dir.join("S");
    for (file, bytes) in [("checkpoints/a.tar", b"package".as_slice()), ("disks/unit0.qcow2", b"live layer".as_slice())] {
        std::fs::create_dir_all(other.join(file).parent().unwrap()).unwrap();
        std::fs::write(other.join(file), bytes).unwrap();
    }
    let untouched = |other: &std::path::Path| {
        assert_eq!(std::fs::read(other.join("checkpoints/a.tar")).unwrap(), b"package");
        assert_eq!(std::fs::read(other.join("disks/unit0.qcow2")).unwrap(), b"live layer");
    };
    let g = DiskGeometry { sectors: 0x100, sector_size: 520, header_bytes: 8 };
    let unit = |name: &str, through: bool| DasdUnit::on_image("test", DasdImage::open(&images.join(name), g, false).unwrap()).with_write_through(through);
    let config = ipl.system.chassis.config.clone();
    let mut refusing = unit("a.img", false);
    let e = super::first_run_dir(&mut dbg.checkpoints, &mut |f| f(&mut refusing), &dir, "S", &DiskWrites::Discard, &config, &mdir).unwrap_err();
    assert!(e.contains("has no image it writes through"), "{e}");
    untouched(&other);
    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["S"], "the failed save's own directory went");
    let mut good = unit("b.img", true);
    let (run_dir, n) = super::first_run_dir(&mut dbg.checkpoints, &mut |f| f(&mut good), &dir, "S", &DiskWrites::Discard, &config, &mdir).unwrap();
    assert_eq!((run_dir.clone(), n), (dir.join("S-2"), Some(1)));
    assert!(run_dir.join("checkpoints").is_dir() && run_dir.join("disks/unit0.qcow2").is_file());
    untouched(&other);
    drop((good, refusing, dbg, ipl));
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(images);
    let _ = std::fs::remove_dir_all(mdir);
}
