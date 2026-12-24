//! The run loop's declaration and state: laps of the processor, the one callout, the stop,
//! the operator-input gate, the heartbeat.  The loop itself runs in [`crate::system`], which
//! holds everything a lap touches.

use solstice_machine_ppcas::PowerPcMachine;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::{Add, Sub};

use solstice_machine_ppcas::CalloutWhy;
use solstice_machine_ppcas::machine::{Machine, TrapRecord};

/// Real mode drops the top nibble of an effective address.
pub const REAL_MASK: u64 = 0x0FFF_FFFF_FFFF_FFFF;

/// A count of the instructions the run has executed: where the run stands in it, and a budget,
/// a cap or a position in that count.  It is written as the number it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Step(pub u64);

impl Step {
    /// `more` instructions past here; the end of the count when that would pass it.
    pub fn saturating_add(self, more: Step) -> Step {
        Step(self.0.saturating_add(more.0))
    }

    /// The instructions from `earlier` to here; none when `earlier` is not earlier.
    pub fn saturating_sub(self, earlier: Step) -> Step {
        Step(self.0.saturating_sub(earlier.0))
    }

    /// The instructions from `earlier` to here, modulo 2^64.
    pub fn wrapping_sub(self, earlier: Step) -> Step {
        Step(self.0.wrapping_sub(earlier.0))
    }
}

impl Add for Step {
    type Output = Step;
    fn add(self, more: Step) -> Step {
        Step(self.0 + more.0)
    }
}

impl Sub for Step {
    type Output = Step;
    fn sub(self, earlier: Step) -> Step {
        Step(self.0 - earlier.0)
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl solstice_formats::state::State for Step {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.u64(self.0);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(Step(r.u64()?))
    }
}

/// In a record (`events.jsonl`, a manifest) as the number it is.
impl From<Step> for solstice_formats::json::Value {
    fn from(step: Step) -> Self {
        step.0.into()
    }
}

/// An effective address: the guest's program counter, and an address the system arms in the
/// guest's own address space.  It is written in hex.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ea(pub u64);

impl Ea {
    /// The real address this effective address is in real mode, which drops its top nibble.
    pub fn in_real_mode(self) -> Real {
        Real(self.0 & REAL_MASK)
    }
}

impl fmt::LowerHex for Ea {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::LowerHex::fmt(&self.0, f)
    }
}

impl solstice_formats::state::State for Ea {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.u64(self.0);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(Ea(r.u64()?))
    }
}

/// A real address: a place in main store, where the processor fetched an instruction from or
/// where the service processor wrote a block.  It is written in hex.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Real(pub u64);

impl fmt::LowerHex for Real {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::LowerHex::fmt(&self.0, f)
    }
}

impl solstice_formats::state::State for Real {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.u64(self.0);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(Real(r.u64()?))
    }
}

/// The console-idle policy: how the run loop yields the host while the guest waits.
#[derive(Clone, Debug, PartialEq)]
pub struct ConsoleIdle {
    /// Cap and sleep while a console read is armed.
    pub on: bool,
    /// The lap cap while a read is armed.
    pub chunk: Step,
    /// One idle sleep, in host seconds.
    pub sleep: f64,
    /// Consecutive laps with no progress before a stop.
    pub max_spins: u64,
    /// A lap this long was work.
    pub busy: Step,
    /// Only a lap with an idle request in it sleeps.
    pub idle_request_is_idle: bool,
    /// The bus did something this recently: busy.
    pub bus_window: Step,
    pub bus_window_on: bool,
    /// A streak of this many idle requests holds the laps...
    pub throttle_jumps: u64,
    /// ...to this many instructions.
    pub throttle_chunk: Step,
}

impl Default for ConsoleIdle {
    fn default() -> Self {
        ConsoleIdle {
            on: false,
            chunk: Step(50_000),
            sleep: 0.25,
            max_spins: 600_000,
            busy: Step(2_000),
            idle_request_is_idle: true,
            bus_window: Step(20_000),
            bus_window_on: true,
            throttle_jumps: 0,
            throttle_chunk: Step(10_000),
        }
    }
}

/// Whether a streak of idle requests holds a lap to the throttle's chunk
/// ([`ConsoleIdle::throttle_jumps`]), as the lap began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleHold {
    Held,
    Free,
}

/// How this machine's run loop is declared.
#[derive(Clone, Debug, PartialEq)]
pub struct RunDeclaration {
    /// Instructions between service ticks.
    pub service_every: u64,
    /// Instructions between stall samples.
    pub stall_window: u64,
    /// Stall samples kept.
    pub stall_checks: usize,
    /// Instructions between heartbeat deadlines.
    pub heartbeat_every: u64,
    /// Host seconds between heartbeat lines.
    pub heartbeat_seconds: f64,
    /// A callout after every hot instruction.
    pub leave_always: bool,
    /// Instructions between epoch polls (when mirrored).
    pub epoch_poll: u64,
    /// The delivery ledger's rolling tail.
    pub delivery_log_keep: usize,
    /// Count every callout by effective address.
    pub callout_census: bool,
    /// Release operator input at a fixed step...
    pub input_freeze: bool,
    /// ...this many instructions after the read was armed.
    pub input_freeze_steps: Step,
    /// Host seconds a freeze waits for input.
    pub input_freeze_wait: f64,
    pub console_idle: ConsoleIdle,
}

impl Default for RunDeclaration {
    fn default() -> Self {
        RunDeclaration {
            service_every: 4096,
            stall_window: 1 << 16,
            stall_checks: 8,
            heartbeat_every: 0x40000,
            heartbeat_seconds: 5.0,
            leave_always: false,
            epoch_poll: 0x10000,
            delivery_log_keep: 8192,
            callout_census: false,
            input_freeze: false,
            input_freeze_steps: Step(2_000_000),
            input_freeze_wait: 600.0,
            console_idle: ConsoleIdle::default(),
        }
    }
}

/// One heartbeat's data: the window's rate and what grew in it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heartbeat {
    pub steps: Step,
    pub elapsed: f64,
    pub rate: f64,
    pub ram_pages: i64,
    pub traps: i64,
    pub delivered: u64,
    pub rss_mb: Option<u64>,
    pub system_calls: u64,
    pub callouts_per_k: Option<f64>,
    pub walks_per_k: Option<f64>,
    pub tag_loss: usize,
}

/// The class and text of a stop, and how it was asked for.
#[derive(Clone, Debug, Default)]
pub struct Stop {
    /// The stop's one line, once the run is stopping.
    pub text: Option<String>,
    /// Its class, when the one who stopped named it.
    pub class: Option<crate::stops::Class>,
    /// The trap behind the stop.
    pub trap: Option<TrapRecord>,
}

/// The run loop's state, one per machine.  The scheduler's work bits; the epoch poll (16)
/// never reaches the system.
pub struct RunLoop {
    pub decl: RunDeclaration,
    pub stop: Stop,
    /// The pacing's sleeps between laps, and the seconds they slept.
    pub paced_sleeps: u64,
    pub paced_slept: f64,
    /// Laps the loop went on from.
    pub resumes: u64,
    /// The REAL addresses the system armed in the processor's callout filter.  None: the
    /// system's sites are armed at their effective addresses.  A state saved by an engine that
    /// armed the sites' placed reals carries them here and in the processor's filter; the
    /// resume reads them (the state reads back as written) and disarms them.
    pub callouts: BTreeSet<Real>,
    /// The system's own "call out at the next instruction too": the processor's flag is this
    /// or an observer's follow, and the delivery of an external interrupt clears it.
    pub system_prev: bool,
    /// What armed the set, and the callout counters.
    pub ledger: BTreeMap<String, u64>,
    /// The last stall samples (effective addresses).
    pub stall: Vec<Ea>,
    /// Every callout by effective address, when the declaration counts them.
    pub census: Option<BTreeMap<Ea, u64>>,
    pub installed: bool,
    /// A panel has armed a read...
    pub console_read_pending: bool,
    /// ...at this step.
    pub console_read_armed_at: Option<Step>,
    pub console_idle_spins: u64,
    /// Laps that slept while a read was armed.
    pub console_idle_stalls: u64,
    /// Laps that slept on a streak of idle requests.
    pub idle_throttle_sleeps: u64,
    /// The armed step the last freeze released.
    pub freeze_done: Option<Step>,
    pub frozen: bool,
    pub frozen_since: f64,
    /// When the run started, in seconds since the epoch.
    pub t0: Option<f64>,
    /// (steps, RAM pages, traps, host time) at the last heartbeat.
    pub last_mark: (Step, u64, u64, Option<f64>),
    pub last_callouts: u64,
    pub last_walks: u64,
    /// Host time of the last heartbeat line.
    pub heartbeat_last: Option<f64>,
    /// The step a resume began at and the callout counters the state carried to it (they
    /// count the machine's whole life, the saving run's callouts among them): the run's own.
    pub resumed_at: Option<(Step, CalloutWhy)>,
}

impl RunLoop {
    pub const W_INPUT: u32 = 1;
    pub const W_DRAIN: u32 = 2;
    pub const W_HEARTBEAT: u32 = 4;
    pub const W_STALL: u32 = 8;
    pub const W_SYSTEM: u32 = 32;
    pub const W_SERVICE: u32 = 64;

    pub fn new(decl: RunDeclaration) -> RunLoop {
        let census = decl.callout_census.then(BTreeMap::new);
        RunLoop {
            decl,
            stop: Stop::default(),
            paced_sleeps: 0,
            paced_slept: 0.0,
            resumes: 0,
            callouts: BTreeSet::new(),
            system_prev: false,
            ledger: BTreeMap::new(),
            stall: Vec::new(),
            census,
            installed: false,
            console_read_pending: false,
            console_read_armed_at: None,
            console_idle_spins: 0,
            console_idle_stalls: 0,
            idle_throttle_sleeps: 0,
            freeze_done: None,
            frozen: false,
            frozen_since: 0.0,
            t0: None,
            last_mark: (Step(0), 0, 0, None),
            last_callouts: 0,
            last_walks: 0,
            heartbeat_last: None,
            resumed_at: None,
        }
    }

    pub fn count(&mut self, key: &str, n: u64) {
        *self.ledger.entry(key.to_string()).or_insert(0) += n;
    }

    /// THE ONE WAY THE RUN IS STOPPED: `text` is the stop's one line, `class` its class (`None`:
    /// the machine classifies the text).  `halt` asks the processor to stop at the next
    /// instruction boundary; false when the run loop is already leaving.
    pub fn request_stop(&mut self, m: &mut Machine, class: Option<crate::stops::Class>, text: &str, halt: bool) {
        self.stop.text = Some(text.to_string());
        if class.is_some() {
            self.stop.class = class;
        }
        if halt {
            m.request_stop();
        }
    }

    pub fn stopped_by(&self) -> Option<&str> {
        self.stop.text.as_deref()
    }

    /// Rebuild the callout set empty (the processor's filter with it) and its ledger.  An
    /// observer's sites are not the system's and stay.
    pub fn reset_callouts(&mut self, m: &mut Machine) {
        self.disarm_reals(m);
        self.ledger.retain(|k, _| !k.starts_with("hot sites: "));
    }

    /// Disarm every real address the system armed (`callouts`), in the processor's filter too.
    /// An observer's sites stay.
    pub fn disarm_reals(&mut self, m: &mut Machine) {
        self.callouts.clear();
        m.set_callout_addresses(Vec::new());
    }

    /// True (and the heartbeat's clock moved) when a heartbeat line is due at `now`.
    pub fn heartbeat_due(&mut self, now: f64) -> bool {
        match self.heartbeat_last {
            Some(last) if now - last < self.decl.heartbeat_seconds => false,
            _ => {
                self.heartbeat_last = Some(now);
                true
            }
        }
    }

    /// The window since the last heartbeat: its rate (a WINDOW rate, not cumulative) and what
    /// grew.  Marks the window's end.
    pub fn heartbeat_record(&mut self, m: &mut Machine, steps: Step, now: f64, ram_pages: u64, traps: u64, delivered: u64) -> Heartbeat {
        let (steps0, pages0, traps0, t0) = self.last_mark;
        let rate = match t0 {
            Some(t0) => (steps - steps0).0 as f64 / (now - t0).max(1e-6),
            None => steps.0 as f64 / (now - self.t0.unwrap_or(now)).max(1e-6),
        };
        let mut hb = Heartbeat {
            steps,
            elapsed: now - self.t0.unwrap_or(now),
            rate,
            ram_pages: ram_pages as i64 - pages0 as i64,
            traps: traps as i64 - traps0 as i64,
            delivered,
            ..Heartbeat::default()
        };
        hb.rss_mb = solstice_host::sysinfo::resident_bytes().map(|bytes| bytes >> 20);
        hb.system_calls = m.system_calls().values().map(|r| r.count).sum();
        let window = (steps - steps0).0;
        if window > 0 {
            let co = m.callout_why().total();
            let (_hits, walks, _) = m.tlb_stats();
            hb.callouts_per_k = Some(1000.0 * (co.saturating_sub(self.last_callouts)) as f64 / window as f64);
            hb.walks_per_k = Some(1000.0 * (walks.saturating_sub(self.last_walks)) as f64 / window as f64);
            self.last_callouts = co;
            self.last_walks = walks;
            hb.tag_loss = m.tag_loss_len();
        }
        self.last_mark = (steps, ram_pages, traps, Some(now));
        self.t0.get_or_insert(now);
        hb
    }
}

// -- the state file (`solstice_formats::state`)
impl RunLoop {
    /// The run loop's state: the stop asked for, the system's callout flag, the stall ring,
    /// the console-read gate and its counters, the ledger.  Its declaration and the heartbeat's
    /// marks (taken at host-time intervals, so no two runs share them) are the run's own.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.stop.text);
        w.put(&self.stop.class);
        w.put(&self.stop.trap);
        w.u64(self.resumes);
        w.put(&self.callouts);
        w.bool(self.system_prev);
        w.put(&self.ledger);
        w.put(&self.stall);
        w.put(&self.census);
        w.bool(self.installed);
        w.bool(self.console_read_pending);
        w.put(&self.console_read_armed_at);
        w.u64(self.console_idle_spins);
        w.u64(self.console_idle_stalls);
        w.u64(self.idle_throttle_sleeps);
        w.put(&self.freeze_done);
        w.bool(self.frozen);
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.stop.text = r.get()?;
        self.stop.class = r.get()?;
        self.stop.trap = r.get()?;
        self.resumes = r.u64()?;
        self.callouts = r.get()?;
        self.system_prev = r.bool()?;
        self.ledger = r.get()?;
        self.stall = r.get()?;
        self.census = r.get()?;
        self.installed = r.bool()?;
        self.console_read_pending = r.bool()?;
        self.console_read_armed_at = r.get()?;
        self.console_idle_spins = r.u64()?;
        self.console_idle_stalls = r.u64()?;
        self.idle_throttle_sleeps = r.u64()?;
        self.freeze_done = r.get()?;
        self.frozen = r.bool()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_formats::state::{Reader, Writer};

    #[test]
    fn a_step_and_an_address_are_written_as_the_numbers_they_are() {
        assert_eq!(format!("{} [{:>10}] {:<10}|", Step(42), Step(7), Step(150)), format!("{} [{:>10}] {:<10}|", 42u64, 7u64, 150u64));
        assert_eq!(format!("{:#x} {:#010x} {:x}", Ea(0x40), Real(0x1234), Ea(0xff)), "0x40 0x00001234 ff");
        assert_eq!(Ea(0xc000_0000_0000_1234).in_real_mode(), Real(0x1234));
        assert_eq!(solstice_formats::json::Value::from(Step(41_871_424)), solstice_formats::json::Value::from(41_871_424u64));

        let (mut typed, mut plain) = (Writer::new(), Writer::new());
        typed.put(&(Some(Step(5)), vec![Ea(0x40)], Some(Real(0x1234))));
        plain.put(&(Some(5u64), vec![0x40u64], Some(0x1234u64)));
        let bytes = typed.into_bytes();
        assert_eq!(bytes, plain.into_bytes());
        let back: (Option<Step>, Vec<Ea>, Option<Real>) = Reader::new(&bytes, "test").get().unwrap();
        assert_eq!(back, (Some(Step(5)), vec![Ea(0x40)], Some(Real(0x1234))));
    }
}
