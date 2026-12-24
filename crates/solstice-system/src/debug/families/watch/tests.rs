//! The watch family against the debugger's harness: the loop stores `r5` at real 0x2000 (in
//! real mode, so its effective address is its real one) at its fourth instruction.

use solstice_formats::json::Value;
use solstice_machine_ppcas::machine::Register;
use solstice_machine_ppcas::PowerPcMachine;

use super::*;
use crate::debug::families::FamilyCommand;
use crate::debug::tests::{harness, registers, stopped, waiting, LOOP, START, WAIT};
use crate::debug::{Command as Core, DebugClient, DebugHandle, StopRecord};
use crate::run::{Ea, Step};

fn watch(c: &DebugClient, cmd: Command) -> Result<Reply, DebugError> {
    c.send(Core::Family(FamilyCommand::Watch(cmd)))
}

fn value(r: Result<Reply, DebugError>) -> Value {
    match r {
        Ok(Reply::Value(v)) => v,
        other => panic!("not a value: {other:?}"),
    }
}

fn add(c: &DebugClient, addr: u64, len: u64, real: bool, access: WatchAccess) -> u32 {
    let v = value(watch(c, Command::Add(WatchSpec { addr, len, real, access, condition: None })));
    v.get("id").and_then(|i| i.as_i64()).unwrap() as u32
}

/// Continue and wait for the next pause.
fn cont(c: &DebugClient, h: &DebugHandle) -> StopRecord {
    let epoch = h.epoch();
    assert_eq!(c.send(Core::Continue).unwrap(), Reply::Running);
    h.wait_stop(epoch, WAIT).expect("a pause").1
}

fn hit(rec: &StopRecord) -> WatchpointHit {
    match &rec.reason {
        PauseReason::Watchpoint(w) => (**w).clone(),
        other => panic!("not a watchpoint: {other:?}"),
    }
}

fn trace_of(dir: &std::path::Path) -> String {
    std::fs::read_to_string(crate::session::current(dir).unwrap().join("trace.log")).unwrap()
}

/// A write watchpoint pauses right after the storing instruction: the record names the store,
/// its frame, its word and text, the old and new bytes, the effective and real address; the
/// next instruction has not run.  Continuing pauses at the next store, with the bytes it
/// overwrote.  A read watchpoint on the same word never pauses (the loop only stores); an
/// access watchpoint does; a watchpoint beside the word never does; a removed one stops
/// pausing.  The pauses are not the run's stop: it resumes each time and ends on its budget,
/// with the stop, its class, its STOP block, the machine and the events of the same run
/// without a debugger.
#[test]
fn a_write_watchpoint_names_the_storing_instruction_and_its_bytes() {
    const BUDGET: u64 = 200_000;
    let (mut plain, plain_dir) = harness("watch-plain", None);
    assert_eq!(plain.run(Ea(START), Step(BUDGET)), crate::system::End::Stopped);
    let plain_class = plain.system.stop_class_now();
    let plain_block = plain.system.chassis.session.stop_block(Some(&plain.system))[0].clone();
    let plain_by = plain.system.stopped_by().map(str::to_string);
    let plain_out = (plain.machine.instructions_retired(), plain.machine.read(Register::Gpr(5)), plain.machine.read_real(0x2000, 4).unwrap());
    let plain_events = std::fs::read_to_string(crate::session::current(&plain_dir).unwrap().join("events.jsonl")).unwrap();
    drop(plain);
    let plain_trace = trace_of(&plain_dir);

    let (mut ipl, dir) = harness("watch-hit", Some(waiting()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let read = add(&c, 0x2000, 4, false, WatchAccess::Read);
        let beside = add(&c, 0x2004, 4, true, WatchAccess::Access);
        let write = add(&c, 0x2000, 4, false, WatchAccess::Write);

        let rec = cont(&c, &handle);
        let w = hit(&rec);
        assert_eq!(w.watchpoint, write, "the write watchpoint, not the read one or the one beside");
        assert_eq!((rec.pc, rec.step), (START + 16, 4), "paused after the store, before the branch");
        assert_eq!((w.pc, w.pc_real, w.ea, w.real, w.size, w.store), (START + 12, START + 12, 0x2000, 0x2000, 4, true));
        assert_eq!((w.old, w.new), (0, 3));
        assert_eq!((w.instruction, w.kind, w.accesses), (Some(LOOP[3]), "write", 1));
        assert!(w.disassembly.as_deref().unwrap().starts_with("stw r5"), "{:?}", w.disassembly);
        assert_eq!(w.backtrace.first(), Some(&0), "the link register first");
        assert!(w.address_registers.is_empty(), "stw r5,0x2000(0): no register forms the address");
        assert_eq!(registers(&c, &[Register::Gpr(5)]), [3]);
        let json = Value::from(rec.to_json()).dump();
        for part in ["\"reason\": \"watchpoint\"", "\"after\": \"the accessing instruction has executed\"", "\"old\": \"00000000\"", "\"new\": \"00000003\"", "\"pc\": \"100c\""] {
            assert!(json.contains(part), "{part} in {json}");
        }

        let rec = cont(&c, &handle);
        let w = hit(&rec);
        assert_eq!((rec.pc, rec.step, w.old, w.new), (START + 16, 9, 3, 6), "the next store, with what it overwrote");

        // an access watchpoint takes the store too; the write one removed
        let Ok(Reply::Value(gone)) = watch(&c, Command::Remove(write)) else { panic!() };
        assert_eq!(gone.get("stops").and_then(|v| v.as_i64()), Some(2));
        let any = add(&c, 0x2002, 1, true, WatchAccess::Access);
        let rec = cont(&c, &handle);
        assert_eq!((hit(&rec).watchpoint, rec.step, hit(&rec).kind), (any, 14, "access"));
        assert!(watch(&c, Command::Remove(any)).is_ok());
        assert_eq!(watch(&c, Command::Remove(any)).unwrap_err().kind, "bad-request", "removed once");
        let list = value(watch(&c, Command::List));
        let ids: Vec<i64> = list.as_array().unwrap().iter().map(|w| w.get("id").unwrap().as_i64().unwrap()).collect();
        assert_eq!(ids, vec![i64::from(read), i64::from(beside)]);
        assert_eq!(
            watch(&c, Command::Add(WatchSpec { addr: 0, len: 0, real: false, access: WatchAccess::Write, condition: None })).unwrap_err().kind,
            "bad-request",
            "an empty range is refused"
        );
        // run on with the read and beside watchpoints armed: neither pauses before the budget
        assert_eq!(c.send(Core::Continue).unwrap(), Reply::Running);
        while !handle.gone() && handle.state().name() == "running" {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(handle.gone(), "no pause after the last one: {:?}", handle.last_stop());
    });
    let end = ipl.run(Ea(START), Step(BUDGET));
    ipl.system.chassis.debug.as_mut().unwrap().shutdown();
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    assert_eq!(ipl.system.stopped_by().map(str::to_string), plain_by, "the run's stop is the budget's, as without a debugger");
    assert_eq!(ipl.system.stop_class_now(), plain_class, "the stop class unchanged");
    assert_eq!(ipl.system.chassis.session.stop_block(Some(&ipl.system))[0], plain_block, "the STOP block's stop and class, the budget's");
    assert_eq!((ipl.machine.instructions_retired(), ipl.machine.read(Register::Gpr(5)), ipl.machine.read_real(0x2000, 4).unwrap()), plain_out);
    let events = std::fs::read_to_string(crate::session::current(&dir).unwrap().join("events.jsonl")).unwrap();
    let steps = |t: &str| {
        t.lines()
            .filter_map(|l| solstice_formats::json::parse(l).ok())
            .map(|v| format!("{} {} {}", v.get("step").map(|x| x.dump()).unwrap_or_default(), v.get("kind").map(|x| x.dump()).unwrap_or_default(), v.get("text").map(|x| x.dump()).unwrap_or_default()))
            .collect::<Vec<_>>()
    };
    assert_eq!(steps(&events), steps(&plain_events), "the same events at the same steps");
    drop(ipl);
    let trace = trace_of(&dir);
    assert!(trace.contains("(watchpoint #3: a store of 4 byte(s) at ea 0x2000 real 0x2000 by pc 0x100c, after it executed)"), "{trace}");
    assert!(!trace.contains("== STOP") && !plain_trace.contains("== STOP"), "no STOP block written by a pause (the session writes it once, at its end)");
    let stops = |t: &str| t.lines().filter(|l| l.contains("STOP") && !l.contains("DEBUG|")).map(|l| l.split_once("  ").map_or(l, |x| x.1).trim().to_string()).collect::<Vec<_>>();
    assert_eq!(stops(&trace), stops(&plain_trace), "the run's stop lines, those of the run without a debugger");
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(plain_dir);
}

/// A watch hit during a step ends the step there, after the store; the step's reply is the
/// watchpoint's pause and the run's step budget is untouched.
#[test]
fn a_step_ends_at_a_watch_hit() {
    let (mut ipl, dir) = harness("watch-step", Some(waiting()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let c = handle.attach("test", true).unwrap();
        let id = add(&c, 0x2000, 4, true, WatchAccess::Write);
        let rec = stopped(c.send(Core::Step { count: 100 }));
        assert_eq!((hit(&rec).watchpoint, rec.pc, rec.step), (id, START + 16, 4));
        let rec = stopped(c.send(Core::Step { count: 3 }));
        assert_eq!((rec.reason.clone(), rec.step), (PauseReason::SingleStep, 7), "short of the next store");
        c.detach().unwrap();
    });
    let end = ipl.run(Ea(START), Step(50_000));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    assert_eq!(ipl.system.stopped_by(), Some("step budget (50000) exhausted"));
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// Provenance records the storing instruction of a tracked range; the mapping diagnostics answer
/// in real mode; the trace logs the store and the execution of a traced instruction; with all
/// of it retired the processor holds no debugger range and no site.
#[test]
fn provenance_and_the_mapping_trace_record_the_store() {
    let (mut ipl, dir) = harness("watch-prov", Some(waiting()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let sites_before = ipl.machine.processor().host.hot_ea.len();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let c = handle.attach("test", true).unwrap();
        assert_eq!(watch(&c, Command::Provenance { real: 0x2000, len: 4 }).unwrap_err().kind, "bad-request", "not tracked");
        let tracked = value(watch(&c, Command::ProvenanceTrack { real: 0x2000, len: 8 })).get("id").unwrap().as_i64().unwrap() as u32;
        let ranges = vec![Range { addr: START + 12, len: 4, real: false }, Range { addr: 0x2000, len: 4, real: true }];
        let t = value(watch(&c, Command::TraceStart { ranges, kinds: trace_kind::ALL }));
        assert_eq!(t.get("exec_sites").and_then(|v| v.as_i64()), Some(1));
        let rec = stopped(c.send(Core::Step { count: 10 }));
        assert_eq!(rec.step, 10);
        let p = value(watch(&c, Command::Provenance { real: 0x2000, len: 4 }));
        let last = p.get("doublewords").unwrap().as_array().unwrap()[0].get("last").unwrap().clone();
        assert_eq!((last.get("by").unwrap().as_str(), last.get("pc").unwrap().as_str(), last.get("new").unwrap().as_str()), (Some("store"), Some("100c"), Some("6")));
        let s = value(watch(&c, Command::TraceStatus { take: true }));
        let kinds: Vec<String> = s.get("events").unwrap().as_array().unwrap().iter().map(|e| e.get("kind").unwrap().as_str().unwrap().to_string()).collect();
        assert_eq!(kinds, ["MAP", "FETCH", "EXEC", "STORE", "FETCH", "EXEC", "STORE"], "{s:?}");
        // the diagnostics, in real mode
        let tr = value(watch(&c, Command::Translate { ea: 0x2000 }));
        assert_eq!((tr.get("real").unwrap().as_str(), tr.get("walk").unwrap().get("form").unwrap().as_str()), (Some("2000"), Some("real mode")));
        let ma = value(watch(&c, Command::Mappings { addr: 0x2000, len: 0x2000, real: false }));
        assert_eq!(ma.get("mappings").unwrap().as_array().unwrap().len(), 2);
        let cs = value(watch(&c, Command::CacheStats));
        assert_eq!(cs.get("entries").unwrap().as_i64(), Some(4096));
        value(watch(&c, Command::ObjectAt { addr: 0x2000, real: true }));
        watch(&c, Command::TraceStop).unwrap();
        watch(&c, Command::ProvenanceUntrack(tracked)).unwrap();
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
    assert!(ipl.machine.processor().probes.ea.debug.is_empty() && !ipl.machine.processor().probes.ea.is_armed());
    assert_eq!(ipl.machine.processor().host.hot_ea.len(), sites_before, "the trace's execution site released");
    drop(ipl);
    let trace = trace_of(&dir);
    assert!(trace.contains("DEBUG| TRACE step 4: STORE"), "{trace}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The page table searched backwards: an entry's effective page is rebuilt from its group and
/// its abbreviated page number, primary and secondary alike.
#[test]
fn reverse_mappings_rebuild_the_effective_page() {
    use solstice_machine_ppcas::cpu::mmu::{PTE_H, PTE_V};
    use solstice_machine_ppcas::cpu::regs::spr;
    const HTAB: u64 = 0x10_0000;
    let mut c = solstice_machine_ppcas::Cpu::new(0x40_0000);
    c.regs.spr[spr::SDR1 as usize] = HTAB;
    c.regs.msr |= solstice_machine_ppcas::cpu::regs::msr::TAG; // the tags-active forms below
    let place = |c: &mut solstice_machine_ppcas::Cpu, ea: u64, frame: u64, secondary: bool| {
        let avpn = (ea >> 12) >> 11;
        let hash = ((ea >> 28) & 0xF_FFFF_FFFF) ^ ((ea >> 12) & 0xFFFF);
        let g = (if secondary { !hash } else { hash }) & 0x7FF;
        let p = HTAB + g * 128;
        c.mem.write_u64(p, (avpn << 7) | PTE_V | if secondary { PTE_H } else { 0 }).unwrap();
        c.mem.write_u64(p + 8, frame).unwrap();
    };
    place(&mut c, 0x8000_0000_0040_0000, 0x20_3000, false);
    place(&mut c, 0x0001_0000_1234_5000, 0x20_4000, true);
    place(&mut c, 0x0001_0000_2000_0000, 0x10_0000, false);
    let (lo, hi) = (0x20_3000, 0x20_4000 + 0x1000);
    let got: Vec<(u64, u64)> = reverse_mappings(&c.regs, &c.mem, lo, hi, 16).iter().map(|(ea, f, _)| (*ea, *f)).collect();
    assert_eq!(got.len(), 2, "{got:x?}");
    assert!(got.contains(&(0x8000_0000_0040_0000, lo)) && got.contains(&(0x0001_0000_1234_5000, lo + 0x1000)), "{got:x?}");
}

/// The native API's names reach the family's commands; another family's do not.
#[test]
fn native_ops_name_the_commands() {
    let a = solstice_formats::json::parse(r#"{"ea": "2000", "len": 4, "access": "read"}"#).unwrap();
    let a = a.as_object().unwrap();
    assert_eq!(
        Command::from_op("watch.add", a).unwrap().unwrap(),
        Command::Add(WatchSpec { addr: 0x2000, len: 4, real: false, access: WatchAccess::Read, condition: None })
    );
    assert!(Command::from_op("break.add", a).is_none());
    assert_eq!(Command::from_op("watch.add", &Object::new()).unwrap().unwrap_err().kind, "bad-request");
    assert_eq!(trace_kind::parse("map,store").unwrap(), trace_kind::MAP | trace_kind::STORE);
    assert!(trace_kind::parse("nope").is_err());
}

/// A watchpoint outlives a checkpoint's restore (the processor's state loaded holds none of the
/// debugger's ranges; the restore arms them again): the same store pauses it again.
#[test]
fn a_watchpoint_is_armed_again_after_a_restore() {
    use crate::debug::families::checkpoint::Command as Cp;
    let cow = std::env::temp_dir().join(format!("solstice-watch-cow-{}", std::process::id()));
    let options = crate::debug::DebugOptions { checkpoint_dir: Some(cow.clone()), ..waiting() };
    let (mut ipl, dir) = harness("watch-restore", Some(options));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let c = handle.attach("test", true).unwrap();
        let cp = |cmd: Cp| c.send(Core::Family(FamilyCommand::Checkpoint(cmd)));
        cp(Cp::Save { name: "start".into() }).unwrap();
        let id = add(&c, 0x2000, 4, false, WatchAccess::Write);
        let first = cont(&c, &handle);
        assert_eq!((hit(&first).watchpoint, first.step), (id, 4));
        cp(Cp::Restore { name: "start".into() }).unwrap();
        let again = cont(&c, &handle);
        assert_eq!((hit(&again).watchpoint, again.step, hit(&again).old, hit(&again).new), (id, 4, 0, 3), "the run from the save, paused by the same store");
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(cow);
}

/// A range that wraps past the end of the address space is refused by every command taking
/// one, nothing armed; the same length below the end is taken.
#[test]
fn a_range_that_wraps_is_refused() {
    let (mut ipl, _dir) = harness("watch-wrap", Some(waiting()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let c = handle.attach("test", true).unwrap();
        let top = u64::MAX - 1;
        let wraps = |r: Result<Reply, DebugError>| {
            let e = r.unwrap_err();
            assert!(e.kind == "bad-request" && e.to_string().contains("wraps past the end of the address space"), "{e}");
        };
        let spec = |addr| WatchSpec { addr, len: 4, real: false, access: WatchAccess::Write, condition: None };
        wraps(watch(&c, Command::Add(spec(top))));
        wraps(watch(&c, Command::ProvenanceTrack { real: top, len: 4 }));
        wraps(watch(&c, Command::Provenance { real: top, len: 4 }));
        wraps(watch(&c, Command::TraceStart { ranges: vec![Range { addr: top, len: 4, real: false }], kinds: trace_kind::EXEC }));
        wraps(watch(&c, Command::Mappings { addr: top, len: 4, real: false }));
        wraps(watch(&c, Command::HistorySelect { range: Some(Range { addr: top, len: 4, real: false }), object: None }));
        assert_eq!(value(watch(&c, Command::List)).as_array().unwrap().len(), 0, "nothing armed");
        // the last bytes below the end: taken, the trace's sites up to the end
        add(&c, u64::MAX - 4, 4, false, WatchAccess::Write);
        let t = value(watch(&c, Command::TraceStart { ranges: vec![Range { addr: u64::MAX - 7, len: 7, real: false }], kinds: trace_kind::EXEC }));
        assert_eq!(t.get("exec_sites").and_then(|v| v.as_i64()), Some(2));
        watch(&c, Command::TraceStop).unwrap();
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
}

/// The trace and the mapping history refuse what they cannot serve: a trace of no range or
/// no kind, an exec trace past `EXEC_SITES_MAX` instructions, an effective history range past
/// its page cap, an unknown id to untrack, unselect or remove.
#[test]
fn the_trace_and_the_history_refuse_what_they_cannot_serve() {
    let (mut ipl, _dir) = harness("watch-refusals", Some(waiting()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let c = handle.attach("test", true).unwrap();
        let refused = |r: Result<Reply, DebugError>, why: &str| {
            let e = r.unwrap_err();
            assert!(e.kind == "bad-request" && e.to_string().contains(why), "{e}");
        };
        let range = |len| Range { addr: 0x1000, len, real: false };
        refused(watch(&c, Command::TraceStart { ranges: vec![], kinds: trace_kind::ALL }), "at least one range and one kind");
        refused(watch(&c, Command::TraceStart { ranges: vec![range(4)], kinds: 0 }), "at least one range and one kind");
        let over = (EXEC_SITES_MAX + 1) * 4;
        refused(watch(&c, Command::TraceStart { ranges: vec![range(over)], kinds: trace_kind::EXEC }), &format!("at most {EXEC_SITES_MAX} instructions"));
        // the same range without exec/fetch is taken
        value(watch(&c, Command::TraceStart { ranges: vec![range(over)], kinds: trace_kind::STORE }));
        watch(&c, Command::TraceStop).unwrap();
        refused(watch(&c, Command::HistorySelect { range: Some(range(1025 * 0x1000)), object: None }), "1 byte to 1024 pages");
        refused(watch(&c, Command::HistorySelect { range: Some(range(0)), object: None }), "1 byte to 1024 pages");
        value(watch(&c, Command::HistorySelect { range: Some(range(1024 * 0x1000)), object: None }));
        refused(watch(&c, Command::HistorySelect { range: None, object: Some("NOSUCH".into()) }), "no object NOSUCH is placed");
        refused(watch(&c, Command::HistoryUnselect(999)), "no mapping-history selection #999");
        refused(watch(&c, Command::ProvenanceUntrack(999)), "no tracked range #999");
        refused(watch(&c, Command::Remove(999)), "no watchpoint #999");
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
}
