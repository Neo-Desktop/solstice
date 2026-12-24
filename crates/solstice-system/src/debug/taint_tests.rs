//! The taint a debugger's write leaves: the STOP block's line, and a resumed archival snapshot
//! of a tainted run carrying it on.

use solstice_formats::json::{self, Value};

use super::families::mutation::{Command as M, Guard, WriteSpec};
use super::families::FamilyCommand;
use super::tests::*;
use super::*;
use crate::run::{Ea, Step};
use crate::snapshot::{read_package, Kind, Manifest, Request, Resume};

/// The STOP block of the run in `dir`, as events.jsonl records it.
fn stop_block(dir: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(crate::session::current(dir).unwrap().join("events.jsonl")).unwrap();
    let stop = text.lines().filter_map(|l| json::parse(l).ok()).find(|v| v.get("kind").and_then(Value::as_str) == Some("STOP")).expect("a STOP record");
    stop.get("block").and_then(Value::as_array).unwrap().iter().filter_map(Value::as_str).map(str::to_string).collect()
}

/// A run whose machine a debugger wrote: the run is stopped at its budget.
fn tainted_run(name: &str) -> (crate::system::Ipl<'static>, std::path::PathBuf) {
    let (mut ipl, dir) = harness(name, Some(DebugOptions { access: DebugAccess::Write, ..waiting() }));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let write = M::MemoryWrite(WriteSpec { target: BreakpointTarget::Real(0x3000), data: vec![0x5a], guard: Guard::None });
        c.send(Command::Family(FamilyCommand::Mutation(write))).unwrap();
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
    (ipl, dir)
}

/// A debugger's write puts `debug DEBUG-TAINTED: ...` in the STOP block; a run without one
/// has no such line.
#[test]
fn a_tainted_run_says_so_in_its_stop_block() {
    let (ipl, dir) = tainted_run("taint-stop");
    let mut stop = ipl.system.stop_info();
    ipl.system.chassis.end_debug(&mut stop);
    ipl.system.chassis.session.finish(Some(&stop));
    let block = stop_block(&dir);
    let line = block.iter().find(|l| l.contains("DEBUG-TAINTED")).unwrap_or_else(|| panic!("{block:#?}"));
    assert!(line.contains("debug") && line.contains("DEBUG-TAINTED: 1 debugger mutation(s); the first: memory.write real 0x3000"), "{line}");

    let (mut plain, plain_dir) = harness("taint-none", Some(waiting()));
    let handle = plain.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        handle.attach("test", true).unwrap().detach().unwrap();
    });
    let _ = plain.run(Ea(START), Step(10_000));
    client.join().unwrap();
    let mut stop = plain.system.stop_info();
    plain.system.chassis.end_debug(&mut stop);
    plain.system.chassis.session.finish(Some(&stop));
    assert!(!stop_block(&plain_dir).iter().any(|l| l.contains("TAINTED")));
}

/// An archival snapshot of a tainted run names the taint in its manifest; the run resumed from
/// it, with no debugger, carries the taint on: an event at the resume, the STOP block's line,
/// and the manifest of a snapshot of the resumed run.
#[test]
fn a_resumed_snapshot_of_a_tainted_run_is_still_tainted() {
    let (mut old, old_dir) = tainted_run("taint-snap");
    old.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    let snaps = crate::assets::storage(&old_dir).join(crate::snapshot::SNAPSHOTS);
    let package = std::fs::read_dir(snaps).unwrap().next().expect("a snapshot package").unwrap().path();
    let members = read_package(&package, &|n| matches!(n, "manifest.json" | "machine.state")).unwrap();
    let get = |name: &str| members.iter().find(|(n, _)| n == name).and_then(|(_, d)| d.clone()).unwrap();
    let manifest = Manifest::parse(&String::from_utf8(get("manifest.json")).unwrap()).unwrap();
    let line = manifest.debug_tainted.clone().expect("the manifest names the taint");
    assert!(line.starts_with("DEBUG-TAINTED: 1 debugger mutation(s)"), "{line}");
    drop(old);

    let (mut new, new_dir) = harness("taint-resumed", None);
    let resume = Resume::of(&manifest, get("machine.state"));
    assert_eq!(resume.tainted.as_deref(), Some(line.as_str()));
    new.restore(&resume).unwrap();
    let carried = new.system.chassis.taint_line().expect("the resumed run is tainted");
    assert!(carried.starts_with("DEBUG-TAINTED: resumed from a tainted state (1 debugger mutation(s)"), "{carried}");
    let _ = new.run(Ea(START), Step(manifest.step.0 + 1000));
    // a snapshot of the resumed run keeps the taint
    new.take(Request { kind: Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    let snaps = crate::assets::storage(&new_dir).join(crate::snapshot::SNAPSHOTS);
    let package = std::fs::read_dir(snaps).unwrap().next().expect("a snapshot package").unwrap().path();
    let members = read_package(&package, &|n| n == "manifest.json").unwrap();
    let text = members.iter().find(|(n, _)| n == "manifest.json").and_then(|(_, d)| d.clone()).unwrap();
    let again = Manifest::parse(&String::from_utf8(text).unwrap()).unwrap();
    assert_eq!(again.debug_tainted.as_deref(), Some(carried.as_str()));
    let mut stop = new.system.stop_info();
    new.system.chassis.end_debug(&mut stop);
    new.system.chassis.session.finish(Some(&stop));
    let block = stop_block(&new_dir);
    assert!(block.iter().any(|l| l.contains(&carried)), "{block:#?}");
    let events = std::fs::read_to_string(crate::session::current(&new_dir).unwrap().join("events.jsonl")).unwrap();
    assert!(events.contains("The state resumed from is DEBUG-TAINTED"), "{events}");
}
