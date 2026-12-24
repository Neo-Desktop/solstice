//! The registry against a bare machine: a loop of words in real mode, the observers called at
//! every callout, nothing else of a system.

use solstice_machine_ppcas::PowerPcMachine;
use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use solstice_machine::error::MachineResult;
use solstice_machine_ppcas::machine::Callouts;
use solstice_media::symbols::{FunctionTable, PlacedSymbols, PlacedTable, Row};

const BASE: u64 = 0x1000;
const NOP: u32 = 0x6000_0000;
/// `ld r3,0(r4)`
const LD: u32 = 0xE864_0000;

/// A loop of `n` words at `BASE` (the given ones first, the rest no-ops), the last one a branch
/// back to the first.
fn machine(n: usize, words: &[u32]) -> Machine {
    let mut m = Machine::new(1 << 20);
    let mut all: Vec<u32> = (0..n).map(|i| words.get(i).copied().unwrap_or(NOP)).collect();
    all[n - 1] = 0x4800_0000u32 | ((-(4 * (n as i64 - 1)) as u32) & 0x03FF_FFFC);
    let bytes: Vec<u8> = all.iter().flat_map(|w| w.to_be_bytes()).collect();
    m.write_real(BASE, &bytes, None).unwrap();
    m.write(Register::Pc, BASE);
    m
}

type Seen = Rc<RefCell<Vec<String>>>;
type ArmFn = Box<dyn FnMut(&mut Ctx<'_>)>;

/// Arms what its closure arms and records what it is told; retires an arm after `retire_after`
/// deliveries.
struct Rec {
    arm: Option<ArmFn>,
    seen: Seen,
    retire_after: Option<usize>,
    count: usize,
}

impl Observer for Rec {
    fn name(&self) -> &str {
        "rec"
    }

    fn arm(&mut self, cx: &mut Ctx<'_>) -> Result<(), String> {
        if let Some(mut f) = self.arm.take() {
            f(cx);
        }
        cx.emit("NOTE", "armed");
        Ok(())
    }

    fn execute(&mut self, cx: &mut Ctx<'_>, hit: &Hit) {
        self.count += 1;
        let tag = if hit.leaving { "leave" } else { "hit" };
        self.seen.borrow_mut().push(format!("{tag} {} {} {:#x} {:#x} {}", hit.arm, hit.step, hit.ea, hit.real, hit.delivery));
        if Some(self.count) == self.retire_after {
            cx.retire(hit.arm);
        }
    }

    fn instruction(&mut self, _cx: &mut Ctx<'_>, i: &Insn) {
        self.seen.borrow_mut().push(format!("insn {} {} {:#x} {:08x}", i.arm, i.step, i.real, i.word));
    }

    fn access(&mut self, _cx: &mut Ctx<'_>, a: &Access) {
        self.seen.borrow_mut().push(format!("access {} {} {:#x}", a.arm, a.step, a.ea));
    }

    fn deadline(&mut self, _cx: &mut Ctx<'_>, arm: ArmId, due: u64) {
        self.seen.borrow_mut().push(format!("deadline {arm} {due}"));
    }
}

/// The system's half for a test: the observers at every callout and registered deadline.
struct Sys {
    obs: Observers,
    env: Environment,
    effects: Vec<Effect>,
}

impl Callouts<solstice_machine_ppcas::Cpu, solstice_machine_ppcas::PowerPcAs> for Sys {
    fn callout(&mut self, m: &mut Machine, ea: u64, real: u64, reason: &str, _retired: u64) -> MachineResult<()> {
        let (fx, follow) = self.obs.on_callout(m, &self.env, Ea(ea), Real(real), reason);
        self.effects.extend(fx);
        m.service(ea, real, self)?;
        m.set_hot_prev(follow);
        Ok(())
    }

    fn work(&mut self, m: &mut Machine, mask: u32, ea: u64, real: u64, redirected: bool) -> MachineResult<()> {
        if mask & crate::run::RunLoop::W_SYSTEM != 0 {
            let fx = self.obs.on_deadline(m, &self.env, Ea(ea), Real(real), redirected);
            self.effects.extend(fx);
        }
        Ok(())
    }
}

struct Run {
    m: Machine,
    sys: Sys,
    seen: Seen,
}

fn setup(m: Machine, env: Environment, arm: ArmFn, retire_after: Option<usize>) -> Run {
    let mut m = m;
    let seen: Seen = Rc::new(RefCell::new(Vec::new()));
    let mut obs = Observers::new();
    obs.observe(Box::new(Rec { arm: Some(arm), seen: seen.clone(), retire_after, count: 0 }));
    let fx = obs.install(&mut m, &env, Vec::new()).unwrap();
    Run { m, sys: Sys { obs, env, effects: fx }, seen }
}

impl Run {
    fn go(&mut self, steps: u64) {
        let pc = self.m.read(Register::Pc);
        self.m.run(pc, steps, &mut self.sys).unwrap();
        let rows = self.m.take_deliveries();
        let fx = self.sys.obs.after_lap(&mut self.m, &self.sys.env, &rows);
        self.sys.effects.extend(fx);
    }

    fn lines(&self) -> Vec<String> {
        self.sys.obs.coverage_lines(&self.m)
    }

    fn seen(&self) -> Vec<String> {
        self.seen.borrow().clone()
    }
}

fn run(mut arms: Vec<ExecuteArm>, n: usize, steps: u64, retire_after: Option<usize>) -> Run {
    let mut r = setup(
        machine(n, &[]),
        Environment::default(),
        Box::new(move |cx| {
            for a in arms.drain(..) {
                cx.execute(a);
            }
        }),
        retire_after,
    );
    r.go(steps);
    r
}

#[test]
fn a_budgeted_site_is_delivered_exactly_and_counted_past_it() {
    // a loop of 4 words run 40 steps: the site at BASE+4 executes 10 times
    let r = run(vec![ExecuteArm::new("w").site(Site::Real(BASE + 4)).budget(Budget::Calls(3))], 4, 40, None);
    let seen = r.seen();
    assert_eq!(seen, vec!["hit #1 2 0x1004 0x1004 1", "hit #1 6 0x1004 0x1004 2", "hit #1 10 0x1004 0x1004 3"]);
    assert_eq!(r.sys.effects, vec![Effect::Emit { source: "rec".into(), kind: "NOTE".into(), text: "armed".into() }]);
    assert_eq!(r.lines(), vec!["-- OBSERVER rec #1 execute w: 1 site(s), executed 10, delivered 3, silent 7".to_string()]);
}

#[test]
fn a_followed_range_is_left_and_said_so() {
    // a range of the first two words of a 4-word loop, followed: in at 0, 4; left at 8 (a step
    // is the instruction's own number, counting from 1)
    let r = run(vec![ExecuteArm::new("r").range(Site::Real(BASE), 8).budget(Budget::Calls(1)).follow()], 4, 12, None);
    assert_eq!(r.seen(), vec!["hit #1 1 0x1000 0x1000 1", "hit #1 2 0x1004 0x1004 1", "leave #1 3 0x1008 0x1008 0"]);
    assert_eq!(r.lines()[0], "-- OBSERVER rec #1 execute r: 2 site(s), executed 6, delivered 2, silent 4, left 1");
}

#[test]
fn a_retired_arm_is_quiet_and_keeps_its_count() {
    let r = run(vec![ExecuteArm::new("w").site(Site::Real(BASE)).budget(Budget::Every)], 4, 40, Some(2));
    assert_eq!(r.seen().len(), 2);
    assert_eq!(r.lines()[0], "-- OBSERVER rec #1 execute w: 1 site(s), executed 2, delivered 2, silent 0; retired");
    assert_eq!(r.m.site_hits(BASE), None, "the processor's site went with the last arm holding it");
}

#[test]
fn an_unresolved_symbol_is_said_by_name_and_a_silent_control_voids() {
    let r = run(
        vec![ExecuteArm::new("ctl").site(Site::Real(BASE + 0x800)).control(), ExecuteArm::new("named").site(Site::Symbol("no_such_function".into()))],
        4,
        8,
        None,
    );
    assert!(r.seen().is_empty());
    let lines = r.lines();
    assert_eq!(lines[0], "-- OBSERVER rec #1 execute ctl: 1 site(s), executed 0, delivered 0, silent 0");
    assert_eq!(
        lines[1],
        "-- OBSERVER rec #2 execute named: 0 site(s), executed 0, delivered 0, silent 0; 1 UNRESOLVED: no_such_function; VOID -- the observer's control never fired"
    );
}

#[test]
fn an_ea_site_is_delivered_and_counted() {
    let r = run(vec![ExecuteArm::new("e").site(Site::Ea(BASE + 8)).budget(Budget::Calls(2))], 4, 40, None);
    assert_eq!(r.seen().len(), 2);
    assert_eq!(r.lines()[0], "-- OBSERVER rec #1 execute e: 1 site(s), executed 10, delivered 2, silent 8");
}

/// An `Every` arm is never spent: 1000 executions, 1000 deliveries.
#[test]
fn an_every_arm_delivers_every_execution() {
    let r = run(vec![ExecuteArm::new("e").site(Site::Ea(BASE + 4))], 4, 4000, None);
    assert_eq!(r.seen().len(), 1000);
    assert_eq!(r.lines()[0], "-- OBSERVER rec #1 execute e: 1 site(s), executed 1000, delivered 1000, silent 0");
}

/// R4: the processor counts an execution only at the test its callout was charged to.  The
/// machine's own site at BASE+4 charges its callouts to `hot_real` (the EA test is never
/// reached), a deadline lands on it once (neither test reached), and a followed range makes
/// BASE+8 a `hot_prev_hot` callout (its real test never reached): every arm's count is still
/// every execution of its sites.
#[test]
fn executed_is_exact_when_the_callout_is_charged_to_an_earlier_test() {
    let mut m = machine(4, &[]);
    m.add_callout_address(BASE + 4);
    let mut r = setup(
        m,
        Environment::default(),
        Box::new(|cx| {
            cx.execute(ExecuteArm::new("ea").site(Site::Ea(BASE + 4)).budget(Budget::Calls(1)));
            cx.execute(ExecuteArm::new("range").range(Site::Real(BASE + 4), 8).follow());
        }),
        None,
    );
    // the instruction at BASE+4 on its second pass (steps count from 1)
    r.m.set_deadline(6);
    r.go(40);
    let why = r.m.ledgers().callout_why();
    assert_eq!((why.hot_real, why.deadline, why.hot_prev_hot, why.hot_prev, why.hot_ea), (9, 1, 10, 10, 0));
    let lines = r.lines();
    assert_eq!(lines[0], "-- OBSERVER rec #1 execute ea: 1 site(s), executed 10, delivered 1, silent 9");
    assert_eq!(lines[1], "-- OBSERVER rec #2 execute range: 2 site(s), executed 20, delivered 20, silent 0, left 10");
}

/// R4: a symbol's every effective-address form of one instruction is ONE site: a budget of 2 is
/// 2 deliveries of the instruction, under whichever forms it executed.
#[test]
fn a_budget_counts_per_instruction_not_per_form() {
    let rows = vec![Row { start: BASE, end: BASE + 0x10, name: "loopFn".into() }];
    let tables = vec![PlacedTable { real_base: BASE, real_end: BASE + 0x10, table: FunctionTable { rows, ..Default::default() }, load_addr: BASE, obj_id: "x".into() }];
    let mut env = Environment::default();
    env.symbols = Some(PlacedSymbols::new(tables, &[]));
    let (_, forms) = env.symbols.as_ref().unwrap().forms("loopFn+4").unwrap();
    assert!(forms.len() >= 3, "{forms:x?}");
    let mut r = setup(
        machine(4, &[]),
        env,
        Box::new(|cx| {
            cx.execute(ExecuteArm::new("sym").site(Site::Symbol("loopFn+4".into())).budget(Budget::Calls(2)));
        }),
        None,
    );
    let Run { m, sys, .. } = &mut r;
    for f in [forms[0], forms[1], forms[2], forms[0]] {
        let (fx, _) = sys.obs.on_callout(m, &sys.env, Ea(f), Real(BASE + 4), "hot_ea");
        assert!(fx.is_empty());
    }
    let seen = r.seen();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].ends_with(" 1") && seen[1].ends_with(" 2"));
    assert!(r.lines()[0].starts_with("-- OBSERVER rec #1 execute sym: 1 site(s), "), "{:?}", r.lines());
}

/// R3: two arms on one address share the processor's site; retiring one leaves it armed for the
/// other, retiring both retires it, and the processor's budget is the larger.
#[test]
fn a_shared_address_is_retired_with_its_last_arm() {
    let mut r = setup(
        machine(4, &[]),
        Environment::default(),
        Box::new(|cx| {
            cx.execute(ExecuteArm::new("a").site(Site::Real(BASE)).budget(Budget::Calls(1)));
            cx.execute(ExecuteArm::new("b").site(Site::Real(BASE)));
        }),
        None,
    );
    assert_eq!(r.m.site_hits(BASE).map(|s| s.budget), Some(BUDGET_EVERY));
    r.go(8);
    let a = ArmId(1);
    let b = ArmId(2);
    r.sys.obs.retire(&mut r.m, a);
    assert!(r.m.site_hits(BASE).is_some(), "b still holds it");
    r.go(8);
    let lines = r.lines();
    assert_eq!(lines[0], "-- OBSERVER rec #1 execute a: 1 site(s), executed 2, delivered 1, silent 1; retired");
    assert_eq!(lines[1], "-- OBSERVER rec #2 execute b: 1 site(s), executed 4, delivered 4, silent 0");
    r.sys.obs.retire(&mut r.m, b);
    assert!(r.m.site_hits(BASE).is_none());
}

/// A deadline every 10 steps, and a stream over steps [12, 14]: three instructions, then the
/// processor's stream is off again.
#[test]
fn deadlines_and_a_stream_window() {
    let mut r = setup(
        machine(4, &[]),
        Environment::default(),
        Box::new(|cx| {
            cx.deadline("tick", Deadline::Every { period: 10, first: Some(10) });
            cx.stream(StreamArm { label: "w".into(), stream: Stream::All, from: 12, to: 14 });
        }),
        None,
    );
    r.go(40);
    let seen = r.seen();
    let insns: Vec<&String> = seen.iter().filter(|s| s.starts_with("insn")).collect();
    assert_eq!(insns.len(), 3, "{seen:?}");
    assert!(insns[0].starts_with("insn #2 12 ") && insns[2].starts_with("insn #2 14 "), "{insns:?}");
    let ticks: Vec<&String> = seen.iter().filter(|s| s.starts_with("deadline")).collect();
    assert_eq!(ticks, vec!["deadline #1 10", "deadline #1 20", "deadline #1 30", "deadline #1 40"]);
    assert!(r.m.ledgers().callout_why().trace_all <= 3, "{:?}", r.m.ledgers().callout_why());
    let lines = r.lines();
    assert_eq!(lines[1], "-- OBSERVER rec #2 stream w: 1 site(s), executed 3, delivered 3, silent 0; retired");
}

/// Two data watches over one word: each is told every access in it, the second past its cap
/// counts them dropped.
#[test]
fn overlapping_watches_each_see_the_access_and_a_cap_drops() {
    let mut m = machine(4, &[LD]);
    m.write(Register::Gpr(4), 0x2000);
    let mut r = setup(
        m,
        Environment::default(),
        Box::new(|cx| {
            let w = WatchArm { label: "all".into(), lo: 0x2000, len: 8, key: Key::Ea, accesses: Accesses::Loads, from: 0, to: u64::MAX, cap: 100 };
            cx.watch(w.clone());
            cx.watch(WatchArm { label: "capped".into(), lo: 0x2004, len: 4, cap: 2, ..w });
        }),
        None,
    );
    r.go(20);
    let lines = r.lines();
    assert_eq!(lines[0], "-- OBSERVER rec #1 watch all: 1 site(s), executed 5, delivered 5, silent 0, dropped 0 past its cap");
    assert_eq!(lines[1], "-- OBSERVER rec #2 watch capped: 1 site(s), executed 5, delivered 2, silent 0, dropped 3 past its cap");
}

