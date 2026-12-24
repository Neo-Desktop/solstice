//! The machine over a processor that is not the PowerPC AS one: a step counter with a script of
//! traps, and a model that asks the machine for what is the machine's.  What the machine does
//! here -- the laps, the scheduler's deadlines, the idle service, the external line, the state
//! file -- it does for any `P: Processor` and `M: MachineModel<P>`.

use std::cell::Cell;
use std::collections::VecDeque;
use std::rc::Rc;

use solstice_formats::state::{File, Parsed, Reader, StateError, Writer};
use solstice_processor::{
    Exit, HostMailbox, Loss, MachineModel, Processor, ProcessorClock, RealStore, StatePart, Style, TagStore, Unmapped,
    Verdict,
};

use crate::error::MachineResult;
use crate::machine::{Callouts, Machine};

/// Bytes at real 0.
#[derive(Default)]
struct Bytes(Vec<u8>);

impl RealStore for Bytes {
    fn ram_size(&self) -> u64 {
        self.0.len() as u64
    }
    fn read(&self, real: u64, into: &mut [u8]) -> Result<(), Unmapped> {
        let s = self.0.get(real as usize..real as usize + into.len()).ok_or(Unmapped { addr: real })?;
        into.copy_from_slice(s);
        Ok(())
    }
    fn write(&mut self, real: u64, from: &[u8]) -> Result<(), Unmapped> {
        let s = self.0.get_mut(real as usize..real as usize + from.len()).ok_or(Unmapped { addr: real })?;
        s.copy_from_slice(from);
        Ok(())
    }
}

/// No tags.
#[derive(Default)]
struct NoTags;

impl TagStore for NoTags {
    fn tagged(&self, _real: u64) -> bool {
        false
    }
    fn census(&self) -> (u64, u64) {
        (0, 0)
    }
    fn provenance(&self, _real: u64) -> (bool, Option<Loss>, Option<(u64, u8)>) {
        (false, None, None)
    }
}

/// A clock of one tick per `div` steps, plus what the machine added.
struct Ticks {
    div: u64,
    added: u64,
    /// The host's time last reported, when the clock follows it itself.
    follows: Option<u64>,
}

impl ProcessorClock for Ticks {
    fn time(&self, steps: u64) -> u64 {
        steps / self.div + self.added
    }
    fn time_of_day(&self, steps: u64) -> u64 {
        self.time(steps) * 10
    }
    fn added(&self) -> u64 {
        self.added
    }
    fn set_added(&mut self, to: u64) {
        self.added = to;
    }
    fn step_reaching(&self, time: i128) -> i64 {
        ((time - self.added as i128) * self.div as i128) as i64
    }
    fn time_in(&self, steps: i128) -> i128 {
        -((-steps).div_euclid(self.div as i128))
    }
    fn timer_due(&self) -> Option<u64> {
        None
    }
    fn host_time(&mut self, now: u64) {
        if self.follows.is_some() {
            self.follows = Some(now);
        }
    }
    fn follows_host(&self) -> bool {
        self.follows.is_some()
    }
}

/// The deadline and the stop.
struct Mail {
    deadline: u64,
    stop: bool,
}

impl HostMailbox for Mail {
    fn deadline(&self) -> u64 {
        self.deadline
    }
    fn lower_deadline(&mut self, at: u64) {
        self.deadline = self.deadline.min(at);
    }
    fn request_stop(&mut self) {
        self.stop = true;
    }
    fn stop_requested(&self) -> bool {
        self.stop
    }
    fn clear_stop(&mut self) {
        self.stop = false;
    }
    fn set_deadline(&mut self, at: u64) {
        self.deadline = at;
    }
    fn reason(&self) -> &'static str {
        "deadline"
    }
}

/// A processor that counts steps, advances its program counter by 2, and traps with the
/// script's code at the script's steps.  An event posted to it is remembered.
struct Tally {
    steps: u64,
    pc: u64,
    store: Bytes,
    tags: NoTags,
    clock: Ticks,
    host: Mail,
    script: VecDeque<(u64, u8)>,
    posted: Vec<u64>,
}

impl Tally {
    fn new(script: &[(u64, u8)]) -> Tally {
        Tally {
            steps: 0,
            pc: 0,
            store: Bytes(vec![0; 256]),
            tags: NoTags,
            clock: Ticks { div: 2, added: 0, follows: None },
            host: Mail { deadline: u64::MAX, stop: false },
            script: script.iter().copied().collect(),
            posted: Vec::new(),
        }
    }
}

impl Processor for Tally {
    type Trap = u8;
    type Event = u64;
    type Store = Bytes;
    type Tags = NoTags;
    type Clock = Ticks;
    type Host = Mail;
    type StateWriter = Writer;
    type StateReader<'a> = Reader<'a>;
    type StateError = StateError;

    fn run(&mut self, budget: u64) -> Exit<u8> {
        let end = self.steps.saturating_add(budget);
        loop {
            if std::mem::take(&mut self.host.stop) {
                return Exit::Stopped;
            }
            if let Some(&(at, code)) = self.script.front() {
                if at == self.steps {
                    self.script.pop_front();
                    return Exit::Trapped(code);
                }
            }
            if self.steps >= self.host.deadline {
                return Exit::Callout { ea: self.pc, real: self.pc };
            }
            if self.steps >= end {
                return Exit::Done;
            }
            self.steps += 1;
            self.pc += 2;
        }
    }
    fn steps(&self) -> u64 {
        self.steps
    }
    fn pc(&self) -> u64 {
        self.pc
    }
    fn set_pc(&mut self, pc: u64) {
        self.pc = pc;
    }
    fn store(&self) -> &Bytes {
        &self.store
    }
    fn store_mut(&mut self) -> &mut Bytes {
        &mut self.store
    }
    fn foreign_wrote(&mut self, _real: u64, _len: u64, _source: u8) -> u64 {
        0
    }
    fn tags(&self) -> &NoTags {
        &self.tags
    }
    fn clock(&self) -> &Ticks {
        &self.clock
    }
    fn clock_mut(&mut self) -> &mut Ticks {
        &mut self.clock
    }
    fn host(&self) -> &Mail {
        &self.host
    }
    fn host_mut(&mut self) -> &mut Mail {
        &mut self.host
    }
    fn post(&mut self, ev: u64) {
        self.posted.push(ev);
    }
    fn probe_real(&self, ea: u64) -> Option<u64> {
        Some(ea)
    }
    fn disassemble(code: &[u8], _at: u64, _style: Style) -> Option<(String, usize)> {
        code.get(..2).map(|h| (format!("{:02x}{:02x}", h[0], h[1]), 2))
    }
    fn save_state(&self, w: &mut Writer) {
        w.u64(self.steps);
        w.u64(self.pc);
        w.u64(self.clock.added);
    }
    fn load_state(&mut self, r: &mut Reader<'_>) -> Result<(), StateError> {
        self.steps = r.u64()?;
        self.pc = r.u64()?;
        self.clock.added = r.u64()?;
        Ok(())
    }
    fn save_store(&self, w: &mut Writer) {
        w.put(&self.store.0);
    }
    fn load_store(&mut self, r: &mut Reader<'_>) -> Result<(), StateError> {
        self.store.0 = r.get()?;
        Ok(())
    }
    fn saved_store(r: &mut Reader<'_>) -> Result<solstice_processor::StoreExtents, StateError> {
        let bytes: Vec<u8> = r.get()?;
        Ok((bytes.len() as u64, Vec::new()))
    }
}

/// Code 1 asks to idle 100 ticks; code 2 is handed back; code 3 is a store to a bus the
/// machine does not have.  The line is open when `open` says so.
#[derive(Default)]
struct Model {
    idled: u64,
    taken: Vec<u64>,
    open: bool,
}

impl MachineModel<Tally> for Model {
    type Record = String;

    fn on_trap(&mut self, cpu: &mut Tally, code: u8, position: &mut Option<(u64, u64)>) -> Verdict<String> {
        *position = Some((cpu.pc, cpu.pc));
        match code {
            1 => {
                cpu.pc += 2;
                Verdict::Idle { until: cpu.clock.time(cpu.steps) + 100 }
            }
            3 => {
                cpu.pc += 2;
                Verdict::BusStore { pc: cpu.pc - 2, origin: cpu.pc - 2, ea: 0x10, value: 1, size: 4 }
            }
            _ => Verdict::HandBack(format!("code {code} at {}", cpu.pc)),
        }
    }
    fn idle_served(&mut self, counted: bool) {
        self.idled += counted as u64;
    }
    fn bus_crossing(&mut self, _cpu: &Tally, pc: u64, _position: &mut Option<(u64, u64)>) -> String {
        format!("bus at {pc}")
    }
    fn line_open(&self, _cpu: &Tally) -> (bool, u64) {
        (self.open, 7)
    }
    fn external_line(&mut self, cpu: &mut Tally, at: u64) {
        self.taken.push(at);
        cpu.post(at);
    }
    fn instrumented(&self, _cpu: &Tally, _ea: u64, _real: u64) -> bool {
        false
    }
    fn guest_u64(&self, _cpu: &Tally, _ea: u64) -> Option<Option<u64>> {
        None
    }
    fn save_part(&self, w: &mut Writer, part: StatePart) {
        match part {
            StatePart::Head => w.u64(self.idled),
            StatePart::AfterLine => w.put(&self.taken),
            StatePart::AfterLink => w.bool(self.open),
        }
    }
    fn load_part(&mut self, r: &mut Reader<'_>, part: StatePart) -> Result<(), StateError> {
        match part {
            StatePart::Head => self.idled = r.u64()?,
            StatePart::AfterLine => self.taken = r.get()?,
            StatePart::AfterLink => self.open = r.bool()?,
        }
        Ok(())
    }
}

/// A system that records the periodic work it is handed, and holds no callout.
#[derive(Default)]
struct Sys {
    work: Vec<(u64, u32)>,
}

impl Callouts<Tally, Model> for Sys {
    fn callout(&mut self, _m: &mut Machine<Tally, Model>, ea: u64, _real: u64, reason: &str, _retired: u64) -> MachineResult<()> {
        panic!("no callout is held (reason {reason} at {ea:#x})");
    }
    fn work(&mut self, m: &mut Machine<Tally, Model>, mask: u32, _ea: u64, _real: u64, _redirected: bool) -> MachineResult<()> {
        self.work.push((m.instructions_retired(), mask));
        Ok(())
    }
}

fn machine(script: &[(u64, u8)], raises: Vec<(u64, u32, String)>) -> Machine<Tally, Model> {
    let mut m = Machine::assemble(Tally::new(script), Model::default(), Rc::new(Cell::new(false)));
    m.declare_clock_policy(crate::ClockPolicy { idle_skip: true, ..Default::default() });
    m.declare_schedule(1000, 0, 1 << 20, None, crate::machine::EXT_VECTOR, raises, false);
    m
}

#[test]
fn panel_function_delivery_uses_the_generic_machine_and_retains_its_refusals() {
    use std::sync::{Arc, Mutex};
    use solstice_sp::{ServiceProcessor, SpDeclaration};

    let mut m = machine(&[], Vec::new());
    assert_eq!(m.deliver_service_processor_function(3), Err("panel service functions require the physical service processor"));
    let sp = Arc::new(Mutex::new(ServiceProcessor::new(SpDeclaration { clock: None })));
    m.attach_service_processor(sp.clone());
    m.declare_service_processor_on_bus();
    assert_eq!(m.deliver_service_processor_function(21), Err("experimental panel_services is not declared"));
    sp.lock().unwrap().declare_panel_services(true);
    assert_eq!(m.deliver_service_processor_function(21), Err("service function delivery requires manual keylock"));
    m.declare_service_processor_panel(Some(solstice_sp::KEYLOCK_MANUAL), Some(3));
    assert_eq!(m.deliver_service_processor_function(255), Err("no SPD bus"));
    assert_eq!(m.service_processor_power_request(), None, "notifications never substitute host IPL or power actions");
}

#[test]
fn a_lap_runs_its_budget_and_the_schedule_hands_the_system_its_work() {
    let mut m = machine(&[], Vec::new());
    let exit = m.run(0x100, 3500, &mut Sys::default()).unwrap();
    assert_eq!((exit.reason, exit.retired, exit.trap), ("done", 3500, None));
    assert_eq!(m.processor().pc(), 0x100 + 2 * 3500);
    let mut sys = Sys::default();
    let mut m = machine(&[], Vec::new());
    m.run(0, 3500, &mut sys).unwrap();
    let service = crate::sched::work::SERVICE;
    assert_eq!(sys.work.iter().map(|w| w.0).collect::<Vec<_>>(), [0, 1000, 2000, 3000], "the service tick, a period apart");
    assert!(sys.work.iter().all(|w| w.1 & service != 0));
    assert_eq!(m.position(), Some((6000, 6000)), "the last crossing: the deadline at step 3000");
}

#[test]
fn an_idle_the_model_asks_for_is_served_by_the_machine_and_a_trap_handed_back_ends_the_run() {
    let mut m = machine(&[(10, 1), (20, 3), (30, 2)], Vec::new());
    let exit = m.run(0, 100, &mut Sys::default()).unwrap();
    assert_eq!(exit.reason, "trap");
    assert_eq!(exit.trap.as_deref(), Some("code 2 at 64"), "the step-30 trap, after the idle and the store stepped past");
    assert_eq!(exit.retired, 30);
    assert_eq!(m.model().idled, 1, "served on the step clock: a jump, counted");
    assert_eq!(m.processor().clock().added(), 100, "the jump is the clock's added time");
    assert_eq!(m.time_base(), 30 / 2 + 100);
    assert_eq!(m.idle_report().jumps, 1);
    assert_eq!(m.position(), Some((64, 64)));
}

#[test]
fn a_raise_is_presented_to_the_model_when_the_line_is_open() {
    let mut m = machine(&[], vec![(50, 0x42, "declared".to_string())]);
    m.declare_interrupt_controller(false, 8, false);
    let exit = m.run(0, 1000, &mut Sys::default()).unwrap();
    assert_eq!((exit.reason, exit.retired), ("done", 1000), "masked: the source waits");
    assert!(m.model().taken.is_empty());
    m.model_mut().open = true;
    let exit = m.run(m.processor().pc(), 1000, &mut Sys::default()).unwrap();
    assert_eq!(exit.reason, "stopped", "a delivery ends the lap");
    // the line is not the processor's to watch (`native` off): with a source owed, the
    // scheduler looks at it every instruction, and the first look after the lap began is step 1001
    assert_eq!(m.model().taken, [2002], "presented at the instruction about to execute");
    assert_eq!((m.processor().posted.clone(), m.instructions_retired()), (vec![2002], 1001));
    let rows = m.take_deliveries();
    assert_eq!((rows.len(), rows[0].xisr, rows[0].msr, rows[0].why.as_str()), (1, 0x42, 7, "declared"));
}

#[test]
fn the_state_file_carries_the_models_parts_where_the_section_puts_them() {
    let mut m = machine(&[(10, 1)], Vec::new());
    m.model_mut().open = true;
    m.write_real(0x20, &[1, 2, 3], None).unwrap();
    m.run(0, 40, &mut Sys::default()).unwrap();
    m.model_mut().taken.push(9);
    let mut f = File::new();
    m.save_state(&mut f).unwrap();
    let bytes = f.to_bytes();
    let p = Parsed::parse(&bytes).unwrap();
    assert_eq!(Machine::<Tally, Model>::saved_storage(&p).unwrap(), (256, Vec::new()));
    let mut back = machine(&[], Vec::new());
    back.load_state(&p).unwrap();
    assert_eq!((back.model().idled, back.model().taken.clone(), back.model().open), (1, vec![9], true));
    assert_eq!((back.instructions_retired(), back.read_real(0x20, 3).unwrap()), (40, vec![1, 2, 3]));
    let mut again = File::new();
    back.save_state(&mut again).unwrap();
    assert_eq!(again.to_bytes(), bytes, "saved again, byte for byte");
}

/// Under the host clock the machine raises a time base the added time paces to the wall; a
/// clock that follows the host's time itself (`ProcessorClock::follows_host`) takes the host's
/// time from `host_time` only, and the time base's raise -- anchored at its own first tick --
/// never moves it: one wall, one anchor.
#[test]
fn the_host_clock_raises_only_a_clock_that_does_not_follow_it() {
    for follows in [false, true] {
        let mut m = machine(&[], Vec::new());
        m.declare_clock_policy(crate::ClockPolicy { host_clock: true, rate: 1_000_000_000, ..Default::default() });
        if follows {
            m.processor_mut().clock_mut().follows = Some(0);
        }
        m.host_clock_tick(); // the first tick anchors
        std::thread::sleep(std::time::Duration::from_millis(20));
        m.host_clock_tick();
        let c = m.processor().clock();
        if follows {
            assert_eq!(c.added(), 0, "the time base's raise did not apply");
            assert!(c.follows.unwrap() >= 20_000_000, "the host's time reached it: {:?}", c.follows);
        } else {
            assert!(c.added() >= 20_000_000, "the time base was raised to the wall: {}", c.added());
            assert_eq!(c.follows, None);
        }
    }
}
