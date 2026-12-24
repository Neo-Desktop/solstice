//! Symbol manifests, object-relative targets and their re-resolution, native conditions: on
//! the harness's machine with an object placed in its environment.

use solstice_formats::json::Value;
use solstice_media::symbols::{FunctionTable, PlacedSymbols, PlacedTable, Row};
use solstice_machine_ppcas::machine::Register;

use super::{locate, parse_target, Command as S, Manifest, Manifests};
use crate::debug::families::conditions::parse_condition;
use crate::debug::families::mutation::tests::{fam, writing};
use crate::debug::families::mutation::{Command as M, Guard, PatchSpec};
use crate::debug::families::FamilyCommand;
use crate::debug::tests::{harness_with, registers, stopped, waiting, LOOP, START, WAIT};
use crate::debug::*;
use crate::run::{Ea, Step};
use crate::system::Ipl;

/// `li r5, 7`, the word a patch puts in place of the loop's `add r5, r3, r4`.
const LI_R5_7: u32 = 0x38A0_0007;
const MANIFEST: &str = r#"{"schema": "solstice-debug-symbols-v1", "object": "OBJ", "labels": {"top": "0x0", "third": 8}}"#;

fn sym(c: S) -> Command {
    Command::Family(FamilyCommand::Symbols(c))
}

fn value(r: Result<Reply, DebugError>) -> Value {
    match r {
        Ok(Reply::Value(v)) => v,
        other => panic!("not a value: {other:?}"),
    }
}

/// The object `OBJ` placed at `base` (the loop's 0x14 bytes), with its function table: the
/// image's knowledge of it, as a placement leaves it.
fn place(ipl: &mut Ipl, base: u64) {
    let env = &mut ipl.system.environment;
    env.placement.objects = vec![("OBJ".to_string(), base, 0x14, "test".to_string())];
    let rows = vec![Row { start: base, end: base + 0x14, name: "loopFn".into() }];
    let tables = vec![PlacedTable { real_base: base, real_end: base + 0x14, table: FunctionTable { rows, ..FunctionTable::default() }, load_addr: base, obj_id: "OBJ".into() }];
    env.symbols = Some(PlacedSymbols::new(tables, &[]));
}

fn forms(real: u64) -> Vec<SiteAddr> {
    let low = real & 0xFFFF_FFFF;
    vec![SiteAddr::Effective(0xFFFF_FFFF_0000_0000 | low), SiteAddr::Effective(low), SiteAddr::Effective(0x8000_0000_0000_0000 | low)]
}

fn bp(c: &DebugClient, id: BreakpointId) -> BreakpointInfo {
    let Reply::Breakpoints(all) = c.send(Command::BreakList).unwrap() else { panic!() };
    all.into_iter().find(|b| b.id == id).unwrap()
}

/// A manifest is read or refused with why; labels are found, nearest named, and refused when
/// ambiguous; targets read from text.
#[test]
fn a_manifest_is_read_or_refused_and_its_labels_resolve() {
    let m = Manifest::parse("a.json", MANIFEST).unwrap();
    assert_eq!((m.object.as_str(), m.labels.get("third"), m.sha256.len()), ("OBJ", Some(&8), 64));
    assert_eq!(m.sha256, solstice_formats::sha256::hex_digest(MANIFEST.as_bytes()));
    let hex = Manifest::parse("h.json", r#"{"schema": "solstice-debug-symbols-v1", "object": "OBJ", "labels": {"a": "10", "b": "0x10", "c": 16}}"#).unwrap();
    assert_eq!(hex.labels.values().copied().collect::<Vec<_>>(), [0x10, 0x10, 16], "a string offset is hex, 0x optional");
    for (text, why) in [
        ("[", "not JSON"),
        ("[]", "a JSON object"),
        (r#"{"object": "X", "labels": {}}"#, "no \"schema\""),
        (r#"{"schema": "v0", "object": "X", "labels": {}}"#, "schema \"v0\""),
        (r#"{"schema": "solstice-debug-symbols-v1", "labels": {}}"#, "\"object\""),
        (r#"{"schema": "solstice-debug-symbols-v1", "object": "A B", "labels": {}}"#, "\"object\""),
        (r#"{"schema": "solstice-debug-symbols-v1", "object": "X"}"#, "\"labels\""),
        (r#"{"schema": "solstice-debug-symbols-v1", "object": "X", "labels": {"a": "zz"}}"#, "label a: the offset"),
        (r#"{"schema": "solstice-debug-symbols-v1", "object": "X", "labels": {"a": -1}}"#, "label a: the offset"),
        (r#"{"schema": "solstice-debug-symbols-v1", "object": "X", "labels": {"a+1": 1}}"#, "a label has no"),
    ] {
        let e = Manifest::parse("m.json", text).unwrap_err();
        assert!(e.starts_with("m.json: ") && e.contains(why), "{text}: {e}");
    }
    let mut names = Manifests::default();
    assert!(names.load(m).is_none());
    assert_eq!(names.label("third").unwrap(), Some(("OBJ".to_string(), 8)));
    assert_eq!(names.name_at("obj", 8).as_deref(), Some("third"));
    assert_eq!(names.name_at("OBJ", 0xc).as_deref(), Some("third+0x4"));
    assert_eq!(names.name_at("OTHER", 0), None);
    let other = Manifest::parse("b.json", r#"{"schema": "solstice-debug-symbols-v1", "object": "TWO", "labels": {"third": 1}}"#).unwrap();
    names.load(other);
    assert!(names.label("third").unwrap_err().contains("is in 2 manifests (OBJ, TWO)"));
    assert!(names.load(Manifest::parse("c.json", r#"{"schema": "solstice-debug-symbols-v1", "object": "two", "labels": {}}"#).unwrap()).is_some(), "replaces");
    for (text, t) in [
        ("0x1000", BreakpointTarget::Effective(0x1000)),
        ("ea:4096", BreakpointTarget::Effective(0x4096)),
        ("1000", BreakpointTarget::Effective(0x1000)),
        ("ea:8000000000400200", BreakpointTarget::Effective(0x8000_0000_0040_0200)),
        ("real:00400200", BreakpointTarget::Real(0x0040_0200)),
        ("object:OBJ+10", BreakpointTarget::ObjectOffset { object: "OBJ".into(), offset: 0x10 }),
        ("c000000000400200", BreakpointTarget::Symbol("c000000000400200".into())),
        ("real:0x20", BreakpointTarget::Real(0x20)),
        ("object:OBJ+0x8", BreakpointTarget::ObjectOffset { object: "OBJ".into(), offset: 8 }),
        ("object:OBJ", BreakpointTarget::ObjectOffset { object: "OBJ".into(), offset: 0 }),
        ("handler+0x10", BreakpointTarget::Symbol("handler+0x10".into())),
    ] {
        assert_eq!(parse_target(text).unwrap(), t, "{text}");
    }
    for bad in ["", "0xzz", "real:q", "object:+4"] {
        assert!(parse_target(bad).is_err(), "{bad}");
    }
}

/// The phase-3 acceptance on the harness: a label's breakpoint is pending until its manifest
/// is loaded, then armed at every effective form of the placed instruction; its stop names the
/// object, the offset and the label; the instruction it stands at is replaced under its guard
/// and the replacement executes.  At the next IPL the object is placed elsewhere: the
/// breakpoint resolves there, and the patch, made to follow, is applied there again.
#[test]
fn an_object_breakpoint_follows_its_object_and_a_patch_is_reapplied() {
    let (mut one, dir1) = harness_with("sym-one", Some(writing()), &[(START, &LOOP)]);
    place(&mut one, START);
    one.system.chassis.ipl_number = 1;
    let handle = one.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let Reply::Breakpoint(b) = c.send(Command::BreakAdd(BreakpointSpec::at(BreakpointTarget::Symbol("third".into())))).unwrap() else { panic!() };
        assert!(b.pending.as_deref().unwrap().contains("no label of a loaded manifest, no placed object and no function"), "{b:?}");
        let e = c.send(sym(S::Load { source: "bad.json".into(), text: "{}".into() })).unwrap_err();
        assert_eq!(e.kind, "bad-request");
        let v = value(c.send(sym(S::Load { source: "obj.json".into(), text: MANIFEST.into() })));
        assert_eq!((v.get("armed").unwrap().as_i64(), v.get("pending").unwrap().as_i64()), (Some(1), Some(0)));
        let armed = bp(&c, b.id);
        assert_eq!((armed.sites.clone(), armed.pending.clone()), (forms(START + 8), None));
        let listed = value(c.send(sym(S::List)));
        assert_eq!(listed.as_array().unwrap()[0].get("sha256").unwrap().as_str().unwrap(), solstice_formats::sha256::hex_digest(MANIFEST.as_bytes()));
        let look = value(c.send(sym(S::Lookup(parse_target("OBJ+0x8").unwrap()))));
        assert_eq!((look.get("object").unwrap().as_str(), look.get("offset").unwrap().as_str(), look.get("placed_real").unwrap().as_str()), (Some("OBJ"), Some("8"), Some("1008")));
        // the function's own name resolves the same instruction
        assert_eq!(value(c.send(sym(S::Lookup(parse_target("loopFn+8").unwrap())))).get("placed_real").unwrap().as_str(), Some("1008"));
        assert_eq!(c.send(sym(S::Lookup(parse_target("nothing").unwrap()))).unwrap_err().kind, "unmapped");
        // a label's offset that carries past the end of the address space is refused
        let e = c.send(sym(S::Lookup(parse_target("third+ffffffffffffffff").unwrap()))).unwrap_err();
        assert!(e.to_string().contains("carries past the end of the address space"), "{e}");

        let epoch = handle.epoch();
        c.send(Command::Continue).unwrap();
        let (_, hit) = handle.wait_stop(epoch, WAIT).unwrap();
        assert_eq!((hit.reason.clone(), hit.pc), (PauseReason::Breakpoint(b.id), START + 8));
        assert_eq!((hit.object.as_deref(), hit.offset, hit.location.as_deref()), (Some("OBJ"), Some(8), Some("third")));
        let json = solstice_formats::json::Value::from(hit.to_json()).dump();
        assert!(json.contains("\"object\": \"OBJ\", \"offset\": \"8\", \"location\": \"third\""), "{json}");

        // the instruction the pause stands at, replaced under its guard; a wrong guard first
        let spec = |guard: Guard| PatchSpec {
            name: "li5".into(),
            target: BreakpointTarget::Symbol("third".into()),
            data: LI_R5_7.to_be_bytes().to_vec(),
            guard,
            unguarded: false,
            reapply: true,
            source: Some("li5.bin".into()),
        };
        let e = c.send(fam(M::PatchApply(spec(Guard::Bytes(vec![0; 4]))))).unwrap_err();
        assert_eq!(e.kind, "mismatch", "{e}");
        let v = value(c.send(fam(M::PatchApply(spec(Guard::Bytes(LOOP[2].to_be_bytes().to_vec()))))));
        assert_eq!((v.get("via").unwrap().as_str(), v.get("real").unwrap().as_str()), (Some("ea 0x1008"), Some("1008")));
        let Reply::Instruction(i) = c.send(Command::Instruction { ea: None }).unwrap() else { panic!() };
        assert_eq!(i.disassembly.as_deref(), Some("li r5, 7"));
        let one = stopped(c.send(Command::Step { count: 1 }));
        assert_eq!((one.pc, registers(&c, &[Register::Gpr(5)])[0]), (START + 12, 7), "the replacement executed");
        c.send(Command::BreakEnable { id: b.id, enabled: false }).unwrap();
        let epoch = handle.epoch();
        c.send(Command::Continue).unwrap();
        // the next IPL: its machine pauses at its first instruction
        let (_, first) = handle.wait_stop(epoch, WAIT * 3).expect("the next IPL");
        assert_eq!((first.reason.clone(), first.pc, first.ipl), (PauseReason::Attached, 0x3000, 2));
        assert_eq!((first.object.as_deref(), first.offset, first.location.as_deref()), (Some("OBJ"), Some(0), Some("top")));
        assert_eq!(bp(&c, b.id).sites, forms(0x3008), "resolved where the object is now");
        let list = value(c.send(fam(M::PatchList)));
        let p = &list.as_array().unwrap()[0];
        assert_eq!((p.get("applied").unwrap().as_bool(), p.get("real").unwrap().as_str(), p.get("ipl").unwrap().as_i64()), (Some(true), Some("3008"), Some(2)));
        let Reply::Bytes(old_site) = c.send(Command::ReadReal { real: START + 8, len: 4 }).unwrap() else { panic!() };
        assert_eq!(old_site, LOOP[2].to_be_bytes(), "the old frame holds what the IPL placed");
        c.send(Command::BreakEnable { id: b.id, enabled: true }).unwrap();
        let epoch = handle.epoch();
        c.send(Command::Continue).unwrap();
        let (_, there) = handle.wait_stop(epoch, WAIT).unwrap();
        assert_eq!((there.pc, there.object.as_deref(), there.offset, there.location.as_deref()), (0x3008, Some("OBJ"), Some(8), Some("third")));
        assert_eq!(there.disassembly.as_deref(), Some("li r5, 7"));
        c.detach().unwrap();
    });
    let _ = one.run(Ea(START), Step(100_000));
    // the next IPL: a new machine, the object placed at 0x3000 (its old frame placed afresh)
    let (mut two, dir2) = harness_with("sym-two", None, &[(START, &LOOP), (0x3000, &LOOP)]);
    let mut dbg = one.system.chassis.debug.take().unwrap();
    dbg.pending = Some(PauseReason::Attached);
    two.system.chassis.debug = Some(dbg);
    two.system.chassis.ipl_number = 2;
    place(&mut two, 0x3000);
    let _ = two.run(Ea(0x3000), Step(100_000));
    client.join().unwrap();
    let trace = std::fs::read_to_string(crate::session::current(&dir2).unwrap().join("trace.log")).unwrap();
    assert!(trace.contains("DEBUG| IPL 2: the debugger is installed (write access); 1 breakpoint(s) armed, 0 pending"), "{trace}");
    assert!(trace.contains("DEBUG| MUTATION step 0: patch.reapply li5 third in IPL 2 [ea 0x3008] at real 0x3008 +0x4: old 7ca32214 new 38a00007"), "{trace}");
    let trace1 = std::fs::read_to_string(crate::session::current(&dir1).unwrap().join("trace.log")).unwrap();
    assert!(trace1.contains("DEBUG| symbols.load obj.json: object OBJ, 2 label(s), sha256 "));
    assert!(trace1.contains("patch.apply li5 third [ea 0x1008] 4 byte(s) at real 0x1008 +0x4, guard bytes, from li5.bin: old 7ca32214 new 38a00007"), "{trace1}");
    drop((one, two));
    let _ = std::fs::remove_dir_all(dir1);
    let _ = std::fs::remove_dir_all(dir2);
}

/// A memory guard and the object's identity, evaluated at the hit: the machine pauses only
/// where they hold; a re-resolution on request finds an object loaded since.
#[test]
fn a_native_condition_filters_the_hits() {
    let (mut ipl, dir) = harness_with("sym-cond", Some(waiting()), &[(START, &LOOP)]);
    ipl.system.environment.placement.objects = vec![("OBJ".to_string(), START, 0x14, "test".to_string())];
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        // the word stored by the iteration before is 300: this is the 101st arrival
        let cond = parse_condition("object == NOPE || mem[0x2000] == 0000012c").unwrap();
        let spec = BreakpointSpec { condition: Some(cond), ..BreakpointSpec::at(BreakpointTarget::ObjectOffset { object: "obj".into(), offset: 8 }) };
        let Reply::Breakpoint(b) = c.send(Command::BreakAdd(spec)).unwrap() else { panic!() };
        assert_eq!(b.sites, [SiteAddr::Real(START + 8)], "no function table: the placed real address");
        assert_eq!(b.to_json().get("condition").unwrap().as_str(), Some("object == NOPE || mem[0x2000] == 0000012c"));
        let epoch = handle.epoch();
        c.send(Command::Continue).unwrap();
        let (_, hit) = handle.wait_stop(epoch, WAIT).unwrap();
        assert_eq!((hit.reason.clone(), registers(&c, &[Register::Gpr(3)])[0]), (PauseReason::Breakpoint(b.id), 101));
        assert_eq!((hit.object.as_deref(), hit.offset), (Some("OBJ"), Some(8)), "the frame names it in real mode");
        assert_eq!(bp(&c, b.id).hits, 101);
        c.send(Command::BreakRemove(b.id)).unwrap();
        let cond = parse_condition("object == OBJ && hits == 3 && !(real[0x2000] == 00000000)").unwrap();
        let spec = BreakpointSpec { condition: Some(cond), ..BreakpointSpec::at(BreakpointTarget::Effective(START + 8)) };
        let Reply::Breakpoint(b) = c.send(Command::BreakAdd(spec)).unwrap() else { panic!() };
        let epoch = handle.epoch();
        c.send(Command::Continue).unwrap();
        let (_, hit) = handle.wait_stop(epoch, WAIT).unwrap();
        assert_eq!((hit.reason.clone(), registers(&c, &[Register::Gpr(3)])[0]), (PauseReason::Breakpoint(b.id), 104));
        // a label of no manifest is pending; rearming after the manifest arrives arms it
        let Reply::Breakpoint(p) = c.send(Command::BreakAdd(BreakpointSpec::at(BreakpointTarget::Symbol("top".into())))).unwrap() else { panic!() };
        assert!(p.pending.is_some());
        assert_eq!(value(c.send(sym(S::Rearm))).get("pending").unwrap().as_i64(), Some(1));
        c.send(sym(S::Load { source: "m".into(), text: MANIFEST.into() })).unwrap();
        assert_eq!(bp(&c, p.id).sites, [SiteAddr::Real(START)]);
        let e = c.send(sym(S::Unload { object: "nope".into() })).unwrap_err();
        assert!(e.message.contains("no manifest of object nope"));
        let v = value(c.send(sym(S::Unload { object: "obj".into() })));
        assert_eq!(v.get("pending").unwrap().as_i64(), Some(1));
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(100_000));
    client.join().unwrap();
    let trace = std::fs::read_to_string(crate::session::current(&dir).unwrap().join("trace.log")).unwrap();
    assert!(trace.contains("DEBUG| symbols.unload OBJ (sha256 "));
    assert!(!trace.contains("DEBUG-TAINTED"), "conditions and symbols do not taint");
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// Name resolution picks the object the current IPL placed under the name, and reports a name
/// the directory placed more than once rather than guessing one of them.
#[test]
fn an_ambiguous_object_name_is_reported_not_guessed() {
    let (mut ipl, dir) = harness_with("sym-dup", Some(waiting()), &[(START, &LOOP)]);
    place(&mut ipl, START);
    let names = Manifests::default();
    let env = &mut ipl.system.environment;
    // one object under the name: it resolves at its placed base (the copy the IPL placed)
    let at = locate(&BreakpointTarget::ObjectOffset { object: "obj".into(), offset: 8 }, &names, Some(env)).unwrap();
    assert_eq!(at.object, Some(("OBJ".to_string(), 8)));
    assert_eq!(at.real, START + 8);
    // a second entry for the same name (a base copy beside the applied one): ambiguous
    env.placement.objects.push(("OBJ".to_string(), 0x8000, 0x14, "a second copy".to_string()));
    for target in [
        BreakpointTarget::ObjectOffset { object: "OBJ".into(), offset: 8 },
        BreakpointTarget::Symbol("OBJ+0x8".into()),
    ] {
        let e = locate(&target, &names, Some(env)).unwrap_err();
        assert!(e.contains("placed 2 times") && e.contains("real 0x1000") && e.contains("real 0x8000"), "{e}");
        assert!(e.contains("name it by its real base"), "{e}");
    }
    // a name placed once beside it still resolves
    env.placement.objects.push(("OTHER".to_string(), 0x9000, 0x10, "one".to_string()));
    let at = locate(&BreakpointTarget::ObjectOffset { object: "other".into(), offset: 0 }, &names, Some(env)).unwrap();
    assert_eq!(at.real, 0x9000);
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// A page-table change re-resolves a breakpoint that fell back to a real address: placed with
/// no execution form it arms at the real address; once the image gives the object a form, the
/// next translation-cache flush (the page table changed) arms it at the effective forms.  The
/// check is at the service tick, so a flush with nothing new, and an effective-target
/// breakpoint, cost nothing but the one comparison.
#[test]
fn a_real_fallback_breakpoint_reresolves_when_the_page_table_changes() {
    use crate::debug::controller::Sites;
    let (mut ipl, dir) = harness_with("sym-reres", Some(waiting()), &[(START, &LOOP)]);
    // a placed object with no symbols: an object breakpoint falls back to its real address
    ipl.system.environment.placement.objects = vec![("OBJ".to_string(), START, 0x14, "test".to_string())];
    ipl.system.environment.symbols = None;
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    macro_rules! sites {
        () => {
            Sites { m: Some(&mut ipl.machine), observers: ipl.system.observers.as_deref_mut(), env: Some(&ipl.system.environment) }
        };
    }
    let id = { let mut s = sites!(); dbg.breakpoints.add(BreakpointSpec::at(BreakpointTarget::ObjectOffset { object: "OBJ".into(), offset: 8 }), &mut s).id };
    assert_eq!(dbg.breakpoints.table[&id].sites, vec![SiteAddr::Real(START + 8)], "the real fallback");
    // an effective-target breakpoint is not mapping-sensitive
    let ea = { let mut s = sites!(); dbg.breakpoints.add(BreakpointSpec::at(BreakpointTarget::Effective(START)), &mut s).id };
    // a flush with nothing new: the fallback stands
    ipl.machine.processor_mut().tlb.flush();
    { let mut s = sites!(); dbg.reresolve_on_mapping_change(&mut s); }
    assert_eq!(dbg.breakpoints.table[&id].sites, vec![SiteAddr::Real(START + 8)], "no new form: still the real fallback");
    // the image now gives the object its execution forms
    let rows = vec![Row { start: START, end: START + 0x14, name: "loopFn".into() }];
    let tables = vec![PlacedTable { real_base: START, real_end: START + 0x14, table: FunctionTable { rows, ..FunctionTable::default() }, load_addr: START, obj_id: "OBJ".into() }];
    ipl.system.environment.symbols = Some(PlacedSymbols::new(tables, &[]));
    // without a flush, nothing re-resolves (the mapping has not changed)
    { let mut s = sites!(); dbg.reresolve_on_mapping_change(&mut s); }
    assert_eq!(dbg.breakpoints.table[&id].sites, vec![SiteAddr::Real(START + 8)], "no flush: not re-resolved");
    // a page-table change: the fallback re-resolves to the effective forms
    ipl.machine.processor_mut().tlb.flush();
    { let mut s = sites!(); dbg.reresolve_on_mapping_change(&mut s); }
    assert_eq!(dbg.breakpoints.table[&id].sites, forms(START + 8), "re-resolved to the effective forms");
    assert_eq!(dbg.breakpoints.table[&ea].sites, vec![SiteAddr::Effective(START)], "the effective target is untouched");
    ipl.system.chassis.debug = Some(dbg);
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// The object at an address is named by one rule wherever it is asked: the address's own forms
/// (as a stop record and an object breakpoint name it), never only by the frame the page table
/// maps it to now.  Here the page table maps the object's high form to a frame the image did not
/// place it in (the system paged it): `object-at --ea`, `translate detail` and `object-at --real`
/// of that frame name the object and offset the breakpoint by the object's id resolves to.
#[test]
fn object_at_translate_and_a_stop_record_name_the_same_object() {
    use crate::debug::families::watch::Command as W;
    use solstice_machine_ppcas::cpu::mmu::PTE_V;
    use solstice_machine_ppcas::cpu::regs::{msr, spr};
    const HTAB: u64 = 0x8_0000;
    const FRAME: u64 = 0x5000;
    const HIGH: u64 = 0xFFFF_FFFF_0000_0000 | START;
    let (mut ipl, dir) = harness_with("sym-object-at", Some(crate::debug::tests::waiting()), &[(START, &LOOP)]);
    place(&mut ipl, START);
    {
        // data translation on, through a page table that maps the object's high form to FRAME
        let c = ipl.machine.processor_mut();
        c.regs.spr[spr::SDR1 as usize] = HTAB;
        c.regs.msr |= msr::SF | msr::TAG | msr::DR;
        let avpn = (HIGH >> 12) >> 11;
        let hash = ((HIGH >> 28) & 0xF_FFFF_FFFF) ^ ((HIGH >> 12) & 0xFFFF);
        let p = HTAB + (hash & 0x7FF) * 128;
        c.mem.write_u64(p, (avpn << 7) | PTE_V).unwrap();
        c.mem.write_u64(p + 8, FRAME).unwrap();
    }
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        let (_, first) = handle.wait_stop(0, WAIT).expect("the first instruction waits");
        assert_eq!((first.object.as_deref(), first.offset), (Some("OBJ"), Some(0)), "the stop record");
        let c = handle.attach("test", false).unwrap();
        let w = |cmd: W| value(c.send(Command::Family(crate::debug::families::FamilyCommand::Watch(cmd))));
        let named = |v: &Value| (v.get("object").and_then(|o| o.as_str()).map(str::to_string), v.get("offset").and_then(|o| o.as_str()).map(str::to_string));
        let want = (Some("OBJ".to_string()), Some("8".to_string()));
        // the breakpoint by the object's id arms the high form among the object's forms
        let Reply::Breakpoint(b) = c.send(Command::BreakAdd(BreakpointSpec::at(parse_target("object:OBJ+8").unwrap()))).unwrap() else { panic!() };
        assert!(b.sites.contains(&SiteAddr::Effective(HIGH + 8)), "{b:?}");
        let tr = w(W::Translate { ea: HIGH + 8 });
        assert_eq!(tr.get("walk").and_then(|w| w.get("real")).and_then(|r| r.as_str()), Some("5008"), "the page table's frame: {tr:?}");
        assert_eq!(named(&tr), want, "translate detail: {tr:?}");
        let ea = w(W::ObjectAt { addr: HIGH + 8, real: false });
        assert_eq!((named(&ea), ea.get("frame").and_then(|f| f.as_str())), (want.clone(), Some("5008")), "object-at --ea: {ea:?}");
        let real = w(W::ObjectAt { addr: FRAME + 8, real: true });
        assert_eq!(named(&real), want, "object-at --real of the frame the table maps it to: {real:?}");
        // the low form, unmapped by the table, is named by its form too
        assert_eq!(named(&w(W::ObjectAt { addr: START + 8, real: false })), want);
        // a frame no mapping and no placement names is no object
        assert_eq!(named(&w(W::ObjectAt { addr: 0x6000, real: true })), (None, None));
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(1));
    client.join().unwrap();
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// A numeric object id is a target with its offset, bare: `ID+off` names the object placed
/// under ID, as `object:ID+off` does, and is refused (not kept pending) when no object is
/// placed under it -- it may have been meant as an address.  A bare number is an address.
#[test]
fn a_bare_numeric_object_id_and_offset_names_the_placed_object_or_is_refused() {
    const ID: &str = "12345678";
    assert_eq!(parse_target("12345678+8"), Ok(BreakpointTarget::Symbol("12345678+8".into())));
    assert_eq!(parse_target("1008"), Ok(BreakpointTarget::Effective(0x1008)));
    assert!(parse_target("1000+zz").unwrap_err().contains("not a number"));
    assert!(parse_target("10:00+8").is_err());
    let (mut ipl, dir) = harness_with("sym-numeric", Some(waiting()), &[(START, &LOOP)]);
    let env = &mut ipl.system.environment;
    env.placement.objects = vec![(ID.to_string(), START, 0x14, "test".to_string())];
    let rows = vec![Row { start: START, end: START + 0x14, name: "loopFn".into() }];
    let tables = vec![PlacedTable { real_base: START, real_end: START + 0x14, table: FunctionTable { rows, ..FunctionTable::default() }, load_addr: START, obj_id: ID.into() }];
    env.symbols = Some(PlacedSymbols::new(tables, &[]));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let add = |t: &str| c.send(Command::BreakAdd(BreakpointSpec::at(parse_target(t).unwrap())));
        let Reply::Breakpoint(bare) = add("12345678+8").unwrap() else { panic!() };
        let Reply::Breakpoint(explicit) = add("object:12345678+8").unwrap() else { panic!() };
        assert_eq!((bare.sites.clone(), bare.pending.clone()), (forms(START + 8), None), "{bare:?}");
        assert_eq!(bare.sites, explicit.sites, "bare and explicit agree");
        let look = value(c.send(sym(S::Lookup(parse_target("12345678+8").unwrap()))));
        assert_eq!((look.get("object").unwrap().as_str(), look.get("offset").unwrap().as_str()), (Some(ID), Some("8")));
        // no object placed under the id: refused, where `object:` keeps it pending
        let e = add("87654321+8").unwrap_err();
        assert_eq!(e.kind, "bad-request");
        assert!(e.message.contains("no object 87654321 is placed") && e.message.contains("object:ID+off"), "{e}");
        let Reply::Breakpoint(later) = add("object:87654321+8").unwrap() else { panic!() };
        assert!(later.pending.is_some(), "{later:?}");
        assert_eq!(c.send(sym(S::Lookup(parse_target("87654321+8").unwrap()))).unwrap_err().kind, "unmapped");
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(1));
    client.join().unwrap();
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}
