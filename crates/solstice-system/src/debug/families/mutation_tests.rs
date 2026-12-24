//! The debugger's writes against the harness's machine: refused without write access, all or
//! nothing, guarded, audited, tainting the run.

use solstice_formats::json::Value;
use solstice_machine_ppcas::machine::Register;
use solstice_machine_ppcas::PowerPcMachine;

use super::{Command as M, Guard, PatchSpec, WriteSpec};
use crate::debug::families::FamilyCommand;
use crate::debug::tests::{harness, registers, stopped, waiting, START, WAIT};
use crate::debug::*;
use crate::run::{Ea, Step};

/// The harness's options with write access.
pub(crate) fn writing() -> DebugOptions {
    DebugOptions { access: DebugAccess::Write, ..waiting() }
}

pub(crate) fn fam(c: M) -> Command {
    Command::Family(FamilyCommand::Mutation(c))
}

fn write(target: BreakpointTarget, data: &[u8], guard: Guard) -> Command {
    fam(M::MemoryWrite(WriteSpec { target, data: data.to_vec(), guard }))
}

fn value(r: Result<Reply, DebugError>) -> Value {
    match r {
        Ok(Reply::Value(v)) => v,
        other => panic!("not a value: {other:?}"),
    }
}

fn read_real(c: &DebugClient, real: u64, len: u64) -> Vec<u8> {
    match c.send(Command::ReadReal { real, len }) {
        Ok(Reply::Bytes(b)) => b,
        other => panic!("{other:?}"),
    }
}

fn patch(name: &str, target: BreakpointTarget, data: &[u8], guard: Guard) -> PatchSpec {
    PatchSpec { name: name.into(), target, data: data.to_vec(), guard, unguarded: false, reapply: false, source: None }
}

fn trace_of(dir: &std::path::Path) -> String {
    std::fs::read_to_string(crate::session::current(dir).unwrap().join("trace.log")).unwrap()
}

/// Below write access every write is refused, naming the access it needs, and the run is not tainted;
/// the lists answer.
#[test]
fn a_write_without_write_access_is_refused_and_does_not_taint() {
    let (mut ipl, dir) = harness("mut-refused", Some(waiting()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        for cmd in [
            fam(M::RegistersWrite(vec![(Register::Gpr(3), 1)])),
            write(BreakpointTarget::Real(0x3000), &[1], Guard::None),
            fam(M::PatchApply(PatchSpec { unguarded: true, ..patch("p", BreakpointTarget::Real(0x3000), &[1], Guard::None) })),
            fam(M::PatchUndo { name: "p".into(), force: true }),
        ] {
            let e = c.send(cmd.clone()).unwrap_err();
            assert_eq!(e.kind, "refused", "{cmd:?}");
            assert!(e.message.contains("[debug] access = \"write\""), "{e}");
        }
        assert_eq!(read_real(&c, 0x3000, 1), [0]);
        let audit = value(c.send(fam(M::Audit)));
        assert_eq!(audit.get("tainted"), Some(&Value::Null));
        assert_eq!(value(c.send(fam(M::PatchList))).as_array().map(<[Value]>::len), Some(0));
        let Reply::Status(st) = c.send(Command::Status).unwrap() else { panic!() };
        assert_eq!(st.tainted, None);
        assert_eq!(registers(&c, &[Register::Gpr(3)]), [0]);
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
    assert!(ipl.system.chassis.debug.as_ref().unwrap().taint_line().is_none());
    assert!(!trace_of(&dir).contains("DEBUG-TAINTED"));
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// A write resolves every page before it writes: a range partly unmapped, by effective or real
/// address, writes nothing; a guard that does not hold writes nothing; a write needs the
/// machine paused.  Each write that lands is a mutation in the trace and the audit, with its old
/// and new bytes; the first taints the run, once; the page's last host write is the debugger's.
#[test]
fn a_guarded_write_is_all_or_nothing_and_audited() {
    const END: u64 = 1 << 20;
    let (mut ipl, dir) = harness("mut-write", Some(writing()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let v = value(c.send(write(BreakpointTarget::Real(0x3000), &[1, 2, 3, 4], Guard::None)));
        assert_eq!((v.get("old").unwrap().as_str(), v.get("new").unwrap().as_str()), (Some("00000000"), Some("01020304")));
        assert_eq!(read_real(&c, 0x3000, 4), [1, 2, 3, 4]);
        // a guard that does not hold: bytes, then a hash
        let e = c.send(write(BreakpointTarget::Effective(0x3000), &[9; 4], Guard::Bytes(vec![0; 4]))).unwrap_err();
        assert_eq!(e.kind, "mismatch");
        assert!(e.message.contains("expected 00000000, found 01020304") && e.message.contains("nothing written"), "{e}");
        let e = c.send(write(BreakpointTarget::Effective(0x3000), &[9; 4], Guard::Sha256("00".repeat(32)))).unwrap_err();
        assert_eq!(e.kind, "mismatch");
        assert_eq!(read_real(&c, 0x3000, 4), [1, 2, 3, 4], "nothing written");
        let sha = solstice_formats::sha256::hex_digest(&[1, 2, 3, 4]);
        c.send(write(BreakpointTarget::Effective(0x3002), &[7, 7], Guard::Bytes(vec![3, 4]))).unwrap();
        let e = c.send(write(BreakpointTarget::Effective(0x3000), &[5; 4], Guard::Sha256(sha.clone()))).unwrap_err();
        assert_eq!(e.kind, "mismatch", "the bytes moved on under the hash");
        let sha = solstice_formats::sha256::hex_digest(&[1, 2, 7, 7]);
        c.send(write(BreakpointTarget::Effective(0x3000), &[5; 4], Guard::Sha256(sha.to_uppercase()))).unwrap();
        assert_eq!(read_real(&c, 0x3000, 4), [5; 4]);
        // partly unmapped: the end of main store, by effective and by real address
        for t in [BreakpointTarget::Effective(END - 2), BreakpointTarget::Real(END - 2)] {
            let e = c.send(write(t.clone(), &[0xAA; 4], Guard::None)).unwrap_err();
            assert_eq!(e.kind, "unmapped", "{t}: {e}");
            assert!(e.message.contains("nothing written"), "{e}");
            assert_eq!(read_real(&c, END - 2, 2), [0, 0], "{t}: nothing written");
        }
        // malformed writes
        for (cmd, why) in [
            (write(BreakpointTarget::Real(0x3000), &[], Guard::None), "1 to"),
            (write(BreakpointTarget::Real(0x3000), &[1, 2], Guard::Bytes(vec![1])), "expected bytes are 1 long"),
            (write(BreakpointTarget::ObjectOffset { object: "NONE".into(), offset: 0 }, &[1], Guard::None), "no object NONE"),
        ] {
            let e = c.send(cmd).unwrap_err();
            assert!(e.message.contains(why), "{e}");
        }
        let audit = value(c.send(fam(M::Audit)));
        let lines: Vec<&str> = audit.get("mutations").unwrap().as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].starts_with("MUTATION step 0: memory.write real 0x3000 [real] 4 byte(s) at real 0x3000 +0x4, guard none: old 00000000 new 01020304"), "{}", lines[0]);
        assert!(lines[2].contains("memory.write ea 0x3000 [ea 0x3000]") && lines[2].contains("guard sha256: old 01020707 new 05050505"), "{}", lines[2]);
        assert!(audit.get("tainted").unwrap().as_str().unwrap().starts_with("memory.write real 0x3000"));
        // a write needs the machine paused
        c.send(Command::Continue).unwrap();
        assert_eq!(c.send(write(BreakpointTarget::Real(0x3000), &[1], Guard::None)).unwrap_err().kind, "not-paused");
        let Reply::Status(st) = c.send(Command::Status).unwrap() else { panic!() };
        assert!(st.tainted.is_some());
        c.detach().unwrap();
    });
    // a budget the client's last requests come well within: a run that has ended answers none
    let _ = ipl.run(Ea(START), Step(20_000_000));
    client.join().unwrap();
    let (_, _, page) = ipl.machine.ledgers().tag_provenance(0x3000);
    assert_eq!(page, Some((0, solstice_processor::loss::DEBUGGER)), "the page's last host write is the debugger's");
    let dbg = ipl.system.chassis.debug.as_ref().unwrap();
    assert!(dbg.taint_line().unwrap().starts_with("DEBUG-TAINTED: 3 debugger mutation(s); the first: memory.write real 0x3000"));
    assert!(dbg.audit_text().unwrap().contains("MUTATION step 0: memory.write ea 0x3002"));
    let trace = trace_of(&dir);
    assert_eq!(trace.matches("DEBUG| DEBUG-TAINTED: register or memory state was changed by the host debugger").count(), 1, "said once");
    assert_eq!(trace.matches("DEBUG| MUTATION step ").count(), 3);
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// Registers are written all or none; a write moving the PC off a breakpoint's pending
/// instruction abandons it, uncounted: the step stays where the pause stood.
#[test]
fn registers_are_written_all_or_none_and_the_pc_moves_cleanly() {
    let (mut ipl, dir) = harness("mut-regs", Some(writing()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let regs = |r: &[(Register, u64)]| fam(M::RegistersWrite(r.to_vec()));
        let e = c.send(regs(&[(Register::Gpr(3), 100), (Register::Spr(22), 1)])).unwrap_err();
        assert!(e.kind == "bad-request" && e.message.contains("a clock's register") && e.message.contains("nothing written"), "{e}");
        assert_eq!(registers(&c, &[Register::Gpr(3)]), [0], "none written");
        assert_eq!(c.send(regs(&[])).unwrap_err().kind, "bad-request");
        let v = value(c.send(regs(&[(Register::Gpr(3), 100), (Register::Ctr, 5)])));
        assert_eq!(v.get("registers").unwrap().get("r3").unwrap().get("new").unwrap().as_str(), Some("64"));
        let one = stopped(c.send(Command::Step { count: 1 }));
        assert_eq!(registers(&c, &[Register::Gpr(3), Register::Ctr]), [101, 5]);
        // at a breakpoint before `add`, the PC moved past it: the add never executes
        let Reply::Breakpoint(b) = c.send(Command::BreakAdd(BreakpointSpec::at(BreakpointTarget::Effective(START + 8)))).unwrap() else { panic!() };
        let epoch = handle.epoch();
        c.send(Command::Continue).unwrap();
        let (_, hit) = handle.wait_stop(epoch, WAIT).unwrap();
        assert_eq!((hit.reason.clone(), hit.step), (PauseReason::Breakpoint(b.id), one.step + 1));
        c.send(regs(&[(Register::Pc, START + 12), (Register::Gpr(5), 0x55)])).unwrap();
        let Reply::Status(st) = c.send(Command::Status).unwrap() else { panic!() };
        assert_eq!((st.step, st.pc), (hit.step, START + 12), "the abandoned instruction is not counted");
        let next = stopped(c.send(Command::Step { count: 1 }));
        assert_eq!((next.step, next.pc), (hit.step + 1, START + 16));
        assert_eq!(read_real(&c, 0x2000, 4), [0, 0, 0, 0x55], "the store ran with the r5 written");
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
    let trace = trace_of(&dir);
    assert!(trace.contains("DEBUG| MUTATION step 0: registers.write r3 0x0 -> 0x64, ctr 0x0 -> 0x5"), "{trace}");
    assert!(trace.contains("registers.write r5 0x0 -> 0x55, pc 0x1008 -> 0x100c"));
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// A patch needs a guard unless applied unguarded; one name is applied once; its undo puts the
/// old bytes back, refused when its bytes changed since unless forced; the list says each.
#[test]
fn a_patch_is_guarded_named_and_undone() {
    let (mut ipl, dir) = harness("mut-patch", Some(writing()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let at = BreakpointTarget::Real(0x3000);
        let e = c.send(fam(M::PatchApply(patch("a", at.clone(), &[1, 2], Guard::None)))).unwrap_err();
        assert!(e.kind == "bad-request" && e.message.contains("guarded by the bytes it replaces"), "{e}");
        assert_eq!(c.send(fam(M::PatchApply(patch(" ", at.clone(), &[1, 2], Guard::None)))).unwrap_err().kind, "bad-request");
        c.send(fam(M::PatchApply(PatchSpec { unguarded: true, ..patch("a", at.clone(), &[1, 2], Guard::None) }))).unwrap();
        let e = c.send(fam(M::PatchApply(PatchSpec { unguarded: true, ..patch("a", at.clone(), &[3], Guard::None) }))).unwrap_err();
        assert!(e.message.contains("is applied; undo it first"), "{e}");
        let b = BreakpointTarget::Effective(0x3010);
        c.send(fam(M::PatchApply(patch("b", b.clone(), &[9, 9], Guard::Bytes(vec![0, 0]))))).unwrap();
        let list = value(c.send(fam(M::PatchList)));
        let names: Vec<(&str, bool, &str)> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p.get("name").unwrap().as_str().unwrap(), p.get("applied").unwrap().as_bool().unwrap(), p.get("guard").unwrap().as_str().unwrap()))
            .collect();
        assert_eq!(names, [("a", true, "unguarded"), ("b", true, "bytes")]);
        c.send(fam(M::PatchUndo { name: "a".into(), force: false })).unwrap();
        assert_eq!(read_real(&c, 0x3000, 2), [0, 0]);
        assert!(c.send(fam(M::PatchUndo { name: "a".into(), force: false })).unwrap_err().message.contains("is not applied (undone)"));
        assert!(c.send(fam(M::PatchUndo { name: "zz".into(), force: false })).unwrap_err().message.contains("no patch zz"));
        // b's bytes changed under it: its undo is refused, unless forced
        c.send(write(b.clone(), &[8], Guard::None)).unwrap();
        let e = c.send(fam(M::PatchUndo { name: "b".into(), force: false })).unwrap_err();
        assert!(e.kind == "mismatch" && e.message.contains("found 0809"), "{e}");
        assert_eq!(read_real(&c, 0x3010, 2), [8, 9]);
        c.send(fam(M::PatchUndo { name: "b".into(), force: true })).unwrap();
        assert_eq!(read_real(&c, 0x3010, 2), [0, 0]);
        // d over c's second byte; c's forced undo writes over d, which is then not applied
        c.send(fam(M::PatchApply(patch("c", BreakpointTarget::Real(0x3020), &[5, 5], Guard::Bytes(vec![0, 0]))))).unwrap();
        c.send(fam(M::PatchApply(patch("d", BreakpointTarget::Real(0x3021), &[6], Guard::Bytes(vec![5]))))).unwrap();
        let undone = value(c.send(fam(M::PatchUndo { name: "c".into(), force: true })));
        assert_eq!(undone.get("overwritten").unwrap().as_array().unwrap(), &[Value::from("d")]);
        assert_eq!(read_real(&c, 0x3020, 2), [0, 0]);
        let d = value(c.send(fam(M::PatchList))).as_array().unwrap().iter().find(|p| p.get("name").unwrap().as_str() == Some("d")).unwrap().clone();
        assert_eq!(d.get("applied").unwrap().as_bool(), Some(false));
        let e = c.send(fam(M::PatchUndo { name: "d".into(), force: false })).unwrap_err();
        assert!(e.message.contains("is not applied (overwritten by the undo of c)"), "{e}");
        // undone, a name applies again
        c.send(fam(M::PatchApply(patch("a", at.clone(), &[4], Guard::Bytes(vec![0]))))).unwrap();
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
    let trace = trace_of(&dir);
    for line in [
        "MUTATION step 0: patch.apply a real 0x3000 [real] 2 byte(s) at real 0x3000 +0x2, guard unguarded: old 0000 new 0102",
        "MUTATION step 0: patch.undo a at real 0x3000 +0x2: old 0102 new 0000",
        "MUTATION step 0: patch.undo b (forced) at real 0x3010 +0x2: old 0809 new 0000",
    ] {
        assert!(trace.contains(line), "{line}");
    }
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// The client's side of a patch from files: the new bytes, and the guard from the expected
/// file or a hash, not both.
#[test]
fn a_patch_is_read_from_its_files() {
    let dir = std::env::temp_dir().join(format!("solstice-debug-patch-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (new, old) = (dir.join("v2.bin"), dir.join("v1.bin"));
    std::fs::write(&new, [1, 2]).unwrap();
    std::fs::write(&old, [3, 4]).unwrap();
    let t = BreakpointTarget::Symbol("handler".into());
    let p = PatchSpec::from_files("h", t.clone(), &new, Some(&old), None).unwrap();
    assert_eq!((p.data.clone(), p.guard.clone()), (vec![1, 2], Guard::Bytes(vec![3, 4])));
    let source = p.source.unwrap();
    assert!(source.ends_with("v1.bin") && source.contains("v2.bin over "), "{source}");
    assert_eq!(PatchSpec::from_files("h", t.clone(), &new, None, Some("ab")).unwrap().guard, Guard::Sha256("ab".into()));
    assert!(PatchSpec::from_files("h", t.clone(), &new, Some(&old), Some("ab")).unwrap_err().contains("one guard"));
    assert!(PatchSpec::from_files("h", t, &dir.join("missing"), None, None).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

/// The native API's requests read into the family's commands; another family's name is not one.
#[test]
fn a_request_reads_into_a_command() {
    use solstice_formats::json::{parse, Object};
    let args = |t: &str| parse(t).unwrap().as_object().cloned().unwrap_or_else(Object::new);
    let c = M::from_request("memory.write", &args(r#"{"target": "real:0x2000", "bytes": "0x0102", "expect": "0000"}"#)).unwrap().unwrap();
    assert_eq!(c, M::MemoryWrite(WriteSpec { target: BreakpointTarget::Real(0x2000), data: vec![1, 2], guard: Guard::Bytes(vec![0, 0]) }));
    let c = M::from_request("registers.write", &args(r#"{"registers": {"r3": "0x10", "pc": 4096, "r4": "10"}}"#)).unwrap().unwrap();
    assert_eq!(c, M::RegistersWrite(vec![(Register::Gpr(3), 0x10), (Register::Pc, 4096), (Register::Gpr(4), 0x10)]), "a value's string is hex, as the records write it");
    let c = M::from_request("patch.apply", &args(r#"{"name": "p", "target": "OBJ+0x10", "bytes": "60000000", "expect_sha256": "ab", "reapply": true}"#)).unwrap().unwrap();
    assert!(matches!(c, M::PatchApply(PatchSpec { reapply: true, guard: Guard::Sha256(_), .. })));
    for (name, a, why) in [
        ("memory.write", r#"{"target": "0x10"}"#, "\"bytes\" is required"),
        ("memory.write", r#"{"target": "0x10", "bytes": "123"}"#, "not bytes in hex"),
        ("memory.write", r#"{"target": "0x10", "bytes": "12", "expect": "12", "expect_sha256": "x"}"#, "one guard"),
        ("registers.write", r#"{"registers": {"r99": 1}}"#, "no register"),
    ] {
        let e = M::from_request(name, &args(a)).unwrap().unwrap_err();
        assert!(e.contains(why), "{name} {a}: {e}");
    }
    assert!(M::from_request("break.add", &Object::new()).is_none());
}

/// A span's write refused at a later part puts the bytes back over the parts written before
/// it: nothing written, the refusal said.
#[test]
fn a_span_write_refused_partway_puts_back_what_it_wrote() {
    let (mut ipl, dir) = harness("mut-span", None);
    let m = &mut ipl.machine;
    m.write_real(0x3000, &[1, 2], None).unwrap();
    let span = super::Span { parts: vec![(0x3000, 0, 2), (0x10_0000, 2, 2)], via: "real".into() };
    let e = super::write_span(m, &span, &[7, 7, 7, 7], &[1, 2, 0, 0]).unwrap_err();
    assert!(e.message.starts_with("real 0x100000: ") && e.message.ends_with("nothing written"), "{e}");
    assert_eq!(m.read_real(0x3000, 2).unwrap(), [1, 2]);
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}
