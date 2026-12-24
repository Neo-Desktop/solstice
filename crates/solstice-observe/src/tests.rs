//! The API against a bare machine: no system, no image.

use solstice_machine_ppcas::PowerPcMachine;
use super::*;

const BASE: u64 = 0x1000;

fn machine() -> Machine {
    let mut m = Machine::new(1 << 20);
    let words: Vec<u8> = [0x3860_0005u32, 0x6000_0000].iter().flat_map(|w| w.to_be_bytes()).collect();
    m.write_real(BASE, &words, None).unwrap();
    m.write_real(0x2000, &0x0102_0304_0506_0708u64.to_be_bytes(), None).unwrap();
    m.write(Register::Pc, BASE);
    m.write(Register::Gpr(3), 0x77);
    m
}

/// An observer that arms what it is built with and records what it is told.
struct Recorder {
    seen: Vec<String>,
}

impl Observer for Recorder {
    fn name(&self) -> &str {
        "recorder"
    }

    fn arm(&mut self, cx: &mut Ctx<'_>) -> Result<(), String> {
        let a = cx.execute(ExecuteArm::new("entry").site(Site::Real(BASE)).budget(Budget::Calls(1)).follow());
        let b = cx.deadline("tick", Deadline::Every { period: 100, first: None });
        self.seen.push(format!("armed {a} {b}"));
        cx.emit("NOTE", "armed");
        Ok(())
    }

    fn execute(&mut self, cx: &mut Ctx<'_>, hit: &Hit) {
        self.seen.push(format!("hit {} at {:#x} r3 {:#x}", hit.arm, hit.real, cx.probe.reg(Register::Gpr(3))));
        cx.retire(hit.arm);
    }
}

#[test]
fn the_probe_reads_the_guest_and_writes_nothing() {
    let m = machine();
    let p = Probe::bare(&m);
    assert_eq!(p.reg(Register::Gpr(3)), 0x77);
    assert_eq!(p.reg(Register::Pc), BASE);
    assert_eq!(p.word_at(BASE), Some(0x3860_0005));
    assert_eq!(p.read_real(0x2000, 8), Some(0x0102_0304_0506_0708u64.to_be_bytes().to_vec()));
    // real mode: an effective address is its real address, and the dump form agrees
    assert_eq!(p.translate(0x2000), Some(0x2000));
    assert_eq!(p.search(0x2000), Some(0x2000));
    assert_eq!(p.read_u64_ea(0x2000), Some(0x0102_0304_0506_0708));
    assert_eq!(p.read_u32_ea(0x2004), Some(0x0506_0708));
    assert_eq!(p.read_real(1 << 40, 4), None, "no storage there");
    assert_eq!(p.steps(), 0);
    assert!(p.symbols().is_none());
    assert_eq!(p.name_ea(BASE), "?");
    assert_eq!(p.name_real(BASE), "");
    // the ledgers, as plain data
    let l = p.ledgers();
    assert_eq!(l.callout_why().total(), 0);
    assert_eq!(l.site(BASE), None);
    assert_eq!(l.last_lq(), (0, 0, 0, false));
    assert_eq!((l.tlb_stats().0, l.tlb_stats().1), (0, 0), "nothing translated through the cache");
}

#[test]
fn requests_are_queued_in_order_and_ids_are_issued_once() {
    let m = machine();
    let mut q = Requests::new();
    let mut r = Recorder { seen: Vec::new() };
    {
        let mut cx = Ctx::new(Probe::bare(&m), &mut q, &NoLedger);
        r.arm(&mut cx).unwrap();
    }
    assert_eq!(r.seen, vec!["armed #1 #2".to_string()]);
    let got = q.take();
    assert_eq!(got.len(), 3);
    assert!(matches!(&got[0], Request::Execute(ArmId(1), a) if a.label == "entry" && a.follow && a.budget == Budget::Calls(1)));
    assert!(matches!(&got[1], Request::Deadline(ArmId(2), l, Deadline::Every { period: 100, first: None }) if l == "tick"));
    assert_eq!(got[2], Request::Emit("NOTE".to_string(), "armed".to_string()));
    assert!(q.is_empty());
    // a callback sees the guest and its request is queued, not applied
    let hit = Hit { arm: ArmId(1), step: 0, ea: BASE, real: BASE, reason: "hot_real", delivery: 1, leaving: false };
    {
        let mut cx = Ctx::new(Probe::bare(&m), &mut q, &NoLedger);
        r.execute(&mut cx, &hit);
        assert!(!cx.serviced(BASE));
        assert_eq!(cx.coverage(ArmId(1)), None);
        let c = cx.execute(ExecuteArm::new("again").site(Site::Ea(BASE)));
        assert_eq!(c, ArmId(3), "ids keep counting across calls");
    }
    assert_eq!(r.seen[1], "hit #1 at 0x1000 r3 0x77");
    let got = q.take();
    assert_eq!(got[0], Request::Retire(ArmId(1)));
}

struct Tasks;

impl ContextNamer for Tasks {
    fn name(&self, probe: &Probe<'_>, context: u64) -> Option<String> {
        (context == 0x77).then(|| format!("task at step {}", probe.steps()))
    }
}

#[test]
fn a_context_is_named_by_the_first_namer_that_knows_it() {
    let m = machine();
    let namers: Vec<Box<dyn ContextNamer>> = vec![Box::new(Tasks)];
    let p = Probe::new(&m, None, &[], &namers);
    assert_eq!(p.context_name(0x77).as_deref(), Some("task at step 0"));
    assert_eq!(p.context_name(0x78), None);
}

#[test]
fn the_arm_builders_say_what_they_hold() {
    let a = ExecuteArm::new("w").range(Site::Symbol("fn".into()), 0x10).site(Site::Ea(4)).control();
    assert_eq!(a.ranges, vec![(Site::Symbol("fn".to_string()), 0x10)]);
    assert!(a.control && !a.follow);
    assert_eq!(a.budget, Budget::Every);
    assert_eq!(Site::Real(0x10).to_string(), "real 0x10");
    assert_eq!(Site::Ea(0x10).to_string(), "EA 0x10");
}
