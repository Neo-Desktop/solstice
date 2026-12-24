//! The system processor as the machine drives it: `solstice_processor::Processor` for
//! [`SysImpi`], with its store, clock and host mailbox.
//!
//! The machine runs it in laps (`run(budget)`); a lap ends at the budget, at the machine's
//! deadline (a callout), on a stop request, or when the processor halts ([`Halt`] is the
//! trap).  What the bus delivers later is posted ([`Posted`], `Processor::post`) and taken after
//! the instruction of its due step.
//!
//! **Time.** The time of day advances 1 µs (4096 TOD
//! units) per instruction, and the processor's wait state (an empty TDQ) skips to the next
//! pending bus event (steps advance); with a timer armed and no bus event pending the run
//! returns `Exit::Idle { deadline }` and the machine's idle service raises the clock to the
//! timer (`ProcessorClock::set_added`) or passes the time until a reference time reaches it.
//! So the clock is not a pure function of the step count; [`TodClock`] answers the trait's
//! questions from the TOD at the last instruction and 4096 units per step after it (at the
//! default rate; [`TodClock::insn`] declares another, `[clock] rate` instructions per guest
//! second).  A reference time the machine reports ([`ProcessorClock::host_time`],
//! [`TodClock::follow`]) bounds the time of day: it never falls below the reference, and the
//! instructions move it at the reference's own pace, never standing still, at most the declared
//! lead and a band past it ([`HostPace`]).

use solstice_processor::{
    Exit, HostMailbox, Loss, Processor, ProcessorClock, RealStore, StoreExtents, Style, TagStore,
    Unmapped,
};

use super::{halt_of, Bus, Halt, InsnClock, Posted, SysImpi, M48, TOD_HZ};
use super::observe::Observer;
use crate::address::{RealAddress, VirtualAddress};

/// Bytes past the end of main store that read as zero (so a structure read near the top of
/// storage cannot index out of the vector; never written, never hashed).
const GUARD: usize = 0x1000;

/// Main store by real address: a flat byte vector, and the pointer tags (SC21 p.9-36): one
/// bit per quadword, the AND of its four word tags.  The minimum model: STST, MVAST and MVCAT
/// set tags; every other store, the processor's or the IOP's, resets them (through
/// [`RealMem::mark`]); `79 eD` tests them.  Paging (`79 eB/eC`) and EXTAG/INTAG do not carry them.
#[derive(Clone)]
pub struct RealMem {
    pub(crate) bytes: Vec<u8>,
    size: u64,
    tags: Vec<u64>,
    /// Some quadword has been tagged (until then stores skip the tag bits).
    any_tag: bool,
}

impl std::fmt::Debug for RealMem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RealMem({} bytes)", self.size)
    }
}

impl RealMem {
    pub fn from_image(mut img: Vec<u8>) -> Self {
        let size = img.len() as u64;
        img.resize(img.len() + GUARD, 0);
        RealMem {
            bytes: img,
            size,
            tags: vec![0; (size / 16 / 64 + 1) as usize],
            any_tag: false,
        }
    }
    /// Main store cleared: every byte zero, no quadword tagged.
    pub fn clear(&mut self) {
        self.bytes.fill(0);
        self.tags.fill(0);
        self.any_tag = false;
    }
    /// Write raw at real `r` (every write to main store goes through here or [`RealMem::mark`]).
    #[inline]
    pub fn put(&mut self, r: RealAddress, data: &[u8]) {
        self.bytes[r.index()..r.index() + data.len()].copy_from_slice(data);
        self.mark(r, data.len() as u64);
    }
    /// Note `[r, r + n)` as written: the tags of its quadwords reset.
    #[inline]
    pub fn mark(&mut self, r: RealAddress, n: u64) {
        if n == 0 {
            return;
        }
        let r = u64::from(r.bits());
        if self.any_tag {
            // a store resets the tags of the quadwords it touches
            for q in r >> 4..=(r + n - 1) >> 4 {
                if let Some(w) = self.tags.get_mut((q >> 6) as usize) {
                    *w &= !(1 << (q & 63));
                }
            }
        }
    }
    /// Set or reset the tag of the quadword at real `r` (STST, MVAST, MVCAT, after their store).
    pub fn set_tag(&mut self, r: RealAddress, on: bool) {
        let q = r.bits() >> 4;
        if let Some(w) = self.tags.get_mut((q >> 6) as usize) {
            if on {
                *w |= 1 << (q & 63);
                self.any_tag = true;
            } else {
                *w &= !(1 << (q & 63));
            }
        }
    }
    /// Whether the quadword at real `r` is tagged.
    #[inline]
    pub fn tag(&self, r: RealAddress) -> bool {
        let q = r.bits() >> 4;
        self.tags.get((q >> 6) as usize).is_some_and(|w| w >> (q & 63) & 1 == 1)
    }
    /// The pointer tags, one bit per quadword, and whether any is set (a snapshot's).
    pub fn tag_words(&self) -> (&[u64], bool) {
        (&self.tags, self.any_tag)
    }
    /// Main store and its tags as a snapshot saved them: the bytes written raw (no tag reset),
    /// the tags as given.
    pub fn restore(&mut self, ram: &[u8], tags: Vec<u64>, any_tag: bool) -> Result<(), solstice_formats::state::StateError> {
        if ram.len() as u64 != self.size || tags.len() != self.tags.len() {
            return Err(solstice_formats::state::StateError(format!("main store {} bytes / {} tag words saved, {} / {} here", ram.len(), tags.len(), self.size, self.tags.len())));
        }
        self.bytes[..ram.len()].copy_from_slice(ram);
        self.tags = tags;
        self.any_tag = any_tag;
        Ok(())
    }
    /// Main store proper (without the guard), to read.
    pub fn ram(&self) -> &[u8] {
        &self.bytes[..self.size as usize]
    }
    #[inline]
    pub fn u16(&self, r: RealAddress) -> u16 {
        let r = r.index();
        u16::from_be_bytes([self.bytes[r], self.bytes[r + 1]])
    }
    #[inline]
    pub fn u24(&self, r: RealAddress) -> u64 {
        let r = r.index();
        (self.bytes[r] as u64) << 16 | (self.bytes[r + 1] as u64) << 8 | self.bytes[r + 2] as u64
    }
    #[inline]
    pub fn u32(&self, r: RealAddress) -> u32 {
        let r = r.index();
        u32::from_be_bytes(self.bytes[r..r + 4].try_into().unwrap())
    }
    #[inline]
    pub fn u48(&self, r: RealAddress) -> u64 {
        let r = r.index();
        let b = &self.bytes[r..r + 6];
        u64::from_be_bytes([0, 0, b[0], b[1], b[2], b[3], b[4], b[5]])
    }
    #[inline]
    pub fn u64(&self, r: RealAddress) -> u64 {
        let r = r.index();
        u64::from_be_bytes(self.bytes[r..r + 8].try_into().unwrap())
    }
}

impl RealStore for RealMem {
    fn ram_size(&self) -> u64 {
        self.size
    }
    fn read(&self, real: u64, into: &mut [u8]) -> Result<(), Unmapped> {
        let end = real
            .checked_add(into.len() as u64)
            .filter(|&e| e <= self.size)
            .ok_or(Unmapped {
                addr: real.max(self.size),
            })?;
        into.copy_from_slice(&self.bytes[real as usize..end as usize]);
        Ok(())
    }
    fn write(&mut self, real: u64, from: &[u8]) -> Result<(), Unmapped> {
        real.checked_add(from.len() as u64)
            .filter(|&e| e <= self.size)
            .ok_or(Unmapped {
                addr: real.max(self.size),
            })?;
        self.put(RealAddress::new(real as u32), from);
        Ok(())
    }
}

impl TagStore for RealMem {
    fn tagged(&self, real: u64) -> bool {
        u32::try_from(real).is_ok_and(|r| self.tag(RealAddress::new(r)))
    }
    fn census(&self) -> (u64, u64) {
        (self.size / 16, self.tags.iter().map(|w| w.count_ones() as u64).sum())
    }
    fn provenance(&self, real: u64) -> (bool, Option<Loss>, Option<(u64, u8)>) {
        (self.tagged(real), None, None)
    }
}

/// The machine's time, the time of day and the timers (SC21 p.9-4/9-5).  The machine's time
/// (`time`, bit 51 = 1 µs, from an origin of no meaning) is what passes: the instructions, the
/// wait state and a reference time move it, and nothing the guest does.  The time of day is the
/// guest's reading of it ([`TodClock::tod`]): the machine's time plus `epoch`, which a SETTOD
/// sets.  Interval timer 2 and the task interval timer count intervals and are kept on the
/// machine's time (the time at which each passes zero; interval timer 2 repeats with the
/// doubleword at CAT+0x70), so a SETTOD leaves what is left of them alone; the clock comparator
/// is compared with the time of day and is kept as one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TodClock {
    pub time: u64,
    /// The time of day less the machine's time (wrapping): what the guest's SETTODs made it.
    pub epoch: u64,
    /// The step count at the last update of `time`.
    pub synced: u64,
    /// Interval timer 2: the machine's time at which it passes zero.
    pub it2: Option<u128>,
    pub it2_rep: bool,
    pub task: TaskTimer,
    /// The clock comparator: a time of day.
    pub clkcmp: Option<u128>,
    /// The instruction clock's rate and carry: the TOD units each instruction advances when the
    /// machine's time does not follow the host (the default: 4096, 1 µs).
    pub insn: InsnClock,
    /// The reference time the machine reports ([`ProcessorClock::host_time`]), in TOD units on
    /// the machine's time, when the machine's time follows one ([`TodClock::follow`]): it keeps
    /// within `lead` and the pace's band past it ([`HostPace`]) and never falls below it.  `None`: the instruction clock
    /// alone.
    pub reference: Option<u64>,
    /// Following a reference: the time the wait state's advances to bus events carried the
    /// machine's time past the host's (TOD units, [`TodClock::carry`]) and the host has not yet
    /// paid back; the reference is the host's time plus this.  As the PowerPC AS bus link's
    /// skew: an operation's latency passes in the machine's time whether the processor computes
    /// or waits, and no wall time.  At most [`super::SKEW_MAX`]; each report of the host's time
    /// pays back half the host's move since the last ([`ProcessorClock::host_time`]), so the
    /// machine's time keeps moving, at half the host's pace at least, until it is the host's
    /// again (issue #407: unpaid, it grew by every disk wait and went into the battery clock).
    pub skew: u64,
    /// Following a reference: the host's time at its last report, before the skew.
    pub host: Option<u64>,
    /// How far the wait state carries the machine's time past the reference at most (TOD
    /// units); the machine declares it with the reference.
    pub lead: u64,
    /// How the instructions move the machine's time while it follows the reference
    /// ([`HostPace`]): re-derived at each report, not saved.
    pub pace: HostPace,
}

impl TodClock {
    /// The time of day: the machine's time on the guest's epoch.
    pub fn tod(&self) -> u64 {
        self.time.wrapping_add(self.epoch)
    }

    /// SETTOD: the time of day is `tod` from here.  No time passes: only the epoch moves.
    pub fn set_tod(&mut self, tod: u64) {
        self.epoch = tod.wrapping_sub(self.time);
    }

    /// The machine's time at which the clock comparator is reached (now, when the time of day
    /// is already there), if it is set.
    pub fn clkcmp_due(&self) -> Option<u128> {
        self.clkcmp.map(|c| self.time as u128 + c.saturating_sub(self.tod() as u128))
    }

    /// Follow the reference time the machine reports from here, within `lead` TOD units of it
    /// (and the pace's band past that, [`HostPace`]): the reference starts at the machine's time
    /// now (nothing moves until the first report).
    pub fn follow(&mut self, lead: u64) {
        self.reference = Some(self.time);
        self.lead = lead;
        self.skew = 0;
        self.host = None;
        self.pace = HostPace::default();
    }

    /// Following a reference: the wait state's advance to a bus event carries the machine's
    /// time `units` on, and the reference with it (the skew grows), so the leads the pace keeps
    /// are kept from there.  No wall time passes.  The skew stays within
    /// [`super::SKEW_MAX`]: what would pass it is not carried.
    pub fn carry(&mut self, units: u64) {
        if let Some(h) = self.reference {
            let units = units.min(super::SKEW_MAX.saturating_sub(self.skew));
            self.time = self.time.max(h).wrapping_add(units);
            self.reference = Some(h.wrapping_add(units));
            self.skew = self.skew.wrapping_add(units);
            self.pace.carried();
        }
    }
}

/// **The host pace**: how each trip of the run loop (an instruction, or a wait-state advance to
/// a bus event) moves the machine's time `t` while it follows a reference `h` with lead `L`
/// ([`TodClock::follow`]).
///
/// * `t < h + L + BAND` ([`HostPace::BAND`]): the pace, the reference's own time per trip over
///   the last interval between reports, aimed at bringing `t` to the reference at the next
///   report, and kept within half and twice of what that interval measured (the measure raised
///   at most twofold a report), within 1 ..= [`HostPace::MAX`] TOD units.  So the work is
///   charged the time it takes on the host: the lead over the reference is the wait state's
///   (it carries the time to `h + L` at most, `idle_wait`), and the work spends it back at no
///   less than half its pace;
/// * `t >= h + L + BAND`: the floor, [`HostPace::FLOOR`], one TOD unit (1/4096 µs).  Reached only
///   when the trips run slower than the pace assumed by more than the band over one interval
///   (the host stopped or slowed the emulator); the next report re-derives the pace.
///
/// **Guarantee.** No trip leaves the machine's time where it was (N = 1), and outside the floor
/// every trip advances it by at least half the reference's time per trip measured over the
/// last interval that ran trips.  The time only grows: a report raises it to the reference,
/// never lowers it; while a served wait runs no trip, a report carries it on by the reference's
/// move, to the wait's deadline and to `L` past the reference at most, so a wait lasts its own
/// length and keeps the lead it has up to `L`, and no wall interval is charged both by trips and
/// by a carry.  It
/// leads the reference by at most `L + BAND` plus one unit for each trip since the last report,
/// and never falls below it, so over any long stretch it runs 1:1 with the reference.  In
/// steady work it runs at the reference's observed pace (a fraction of a µs a trip on a fast
/// host) rather than at 1 µs a trip to `h + L` and then standing until the next report.
///
/// **Reports.** The pace holds only if the reference moves less than the band between two
/// reports; the pace asks the machine for a report ([`HostPace::report_due`]) every quarter
/// band of the reference's time at the pace measured (about 9,000 trips at 4.6 M a second), on
/// top of the machine's own (its service tick, its naps).
///
/// Trips, not steps, measure the pace, over an interval of at least [`HostPace::SPAN_MIN`] of
/// them (reports closer than that extend the interval): a wait-state advance to a bus event
/// is one trip however many steps it skips.  An interval in which the machine served a wait (a nap: the reference
/// moved while no trips ran) says nothing of the pace: it keeps the pace it had and the next
/// interval is measured from that report.  Until a first interval is measured the pace is
/// [`HostPace::MAX`] (1 µs).  The instruction clock (no reference) never consults the pace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostPace {
    /// The TOD units a trip advances below the floor.
    per_trip: u64,
    /// The reference, the trips and the step count at the report the interval runs from.
    from: Option<(u64, u64, u64)>,
    /// Trips under the reference so far.
    trips: u64,
    /// The machine served a wait since `from`.
    waited: bool,
    /// The deadline of the wait the processor is in, from a wait the machine served until the
    /// next trip: a report then carries the machine's time on by the reference's own move, to
    /// that deadline at most.
    waiting: Option<u64>,
    /// The reference's time per step the last interval measured (TOD units), raised at most
    /// twofold a report.
    seen: u64,
    /// The steps after a report at which the pace asks the machine for the next
    /// ([`HostPace::report_due`]).
    span: u64,
    /// What the pace did, for the operator's log ([`PaceNotes`]).
    notes: PaceNotes,
}

/// What the host pace did: the floor's trips, the reports and the lead they found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PaceNotes {
    /// Trips at the floor in all, and in the interval running.
    pub floor_trips: u64,
    pub floor_now: u64,
    /// The most trips at the floor in one interval: the longest stretch of them (the floor
    /// lasts until a report, which ends the interval).
    pub floor_longest: u64,
    /// Reports, and the most steps between two.
    pub reports: u64,
    pub interval_max: u64,
    /// The machine's time less the reference at each report, before the report raises it
    /// (TOD units; 0 when behind): the most, and the sum.
    pub lead_max: u64,
    pub lead_sum: u128,
    /// The least and the most pace derived (TOD units a trip; 0: none yet).
    pub pace_min: u64,
    pub pace_max: u64,
}

impl Default for HostPace {
    fn default() -> Self {
        HostPace { per_trip: HostPace::MAX, from: None, trips: 0, waited: false, waiting: None, seen: HostPace::MAX, span: HostPace::SPAN_MAX / 8, notes: PaceNotes::default() }
    }
}

impl HostPace {
    /// The most a trip advances: one instruction's time, [`super::INSN_US`] µs.
    pub const MAX: u64 = super::INSN_US * super::TOD_US;
    /// The least a trip advances: one TOD unit.
    pub const FLOOR: u64 = 1;
    /// How far past the lead the pace holds before the floor: 2^25 TOD units, 8.192 ms -- four
    /// times the reference's move between the reports the pace asks for, so a pace wrong
    /// twofold cannot reach the floor in one interval (a modelling choice; the run's notes
    /// measure the floor).
    pub const BAND: u64 = 1 << 25;

    /// The fewest and the most steps between the reports the pace asks for.
    pub const SPAN_MIN: u64 = 1 << 10;
    pub const SPAN_MAX: u64 = 1 << 16;

    /// The step at which the pace wants the reference reported again (the processor's run asks
    /// the machine for a callout there): a quarter of the band of the reference's time after the
    /// last report at the pace last measured, within [`HostPace::SPAN_MIN`] ..=
    /// [`HostPace::SPAN_MAX`] steps -- so the reference moves at most about a quarter of the band
    /// between reports, and a pace wrong twofold drifts no more than that in one interval.
    /// `steps` is the step count now: a report that did not come (no reference reported) is
    /// asked for a span from here, not at every step.  `u64::MAX` before the first report.
    pub fn report_due(&self, steps: u64) -> u64 {
        match self.from {
            None => u64::MAX,
            Some((_, _, s0)) => {
                let due = s0.saturating_add(self.span);
                if due > steps { due } else { steps.saturating_add(self.span) }
            }
        }
    }

    /// The TOD units a trip advances below the floor.
    pub fn per_trip(&self) -> u64 {
        self.per_trip
    }

    /// What the pace did so far.
    pub fn notes(&self) -> PaceNotes {
        let mut n = self.notes;
        n.floor_longest = n.floor_longest.max(n.floor_now);
        n
    }

    /// One more trip from the machine's time `time`, following reference `h` with `lead`: the
    /// machine's time after it.
    #[inline]
    pub fn advance(&mut self, time: u64, h: u64, lead: u64) -> u64 {
        let d = if time < h.saturating_add(lead).saturating_add(HostPace::BAND) {
            self.per_trip
        } else {
            self.notes.floor_now += 1;
            HostPace::FLOOR
        };
        self.trips += 1;
        // a trip charges its own time: a report after it carries none (the wait state's
        // carry is for the time no trip ran)
        self.waiting = None;
        time.wrapping_add(d).max(h)
    }

    /// A wait for the machine's time `deadline` is served: the interval running says nothing of
    /// the pace, and the machine's time moves with the reference, to the deadline at most, until
    /// the next trip (an instruction, or a wait-state advance to a bus event, which charges its
    /// own time).
    /// The machine's time was carried past the reference by a wait-state advance
    /// ([`TodClock::carry`]): like a wait, the interval running says nothing of the pace.
    pub fn carried(&mut self) {
        self.waited = true;
    }

    pub fn waited(&mut self, deadline: u64) {
        self.waited = true;
        self.waiting = Some(deadline);
    }

    /// The reference reports `h` (it was `was`), the machine's time standing at `time` with
    /// `steps` steps retired: the pace for the next interval, from the one since the last
    /// report; and the machine's time from here: raised to the reference, and in the wait
    /// state carried on by the reference's move since `was`, to the wait's deadline and to `lead`
    /// past the reference at most -- a wait passes the time it lasts whatever lead the work
    /// before it took, up to the lead the wait state itself may take.  The move since `was` may include work before the wait that the last
    /// report did not see (at most a report's span); the deadline bounds what that adds.
    pub fn report(&mut self, was: u64, h: u64, time: u64, steps: u64, lead: u64) -> u64 {
        let n = &mut self.notes;
        n.reports += 1;
        let ahead = time.saturating_sub(h);
        n.lead_max = n.lead_max.max(ahead);
        n.lead_sum += u128::from(ahead);
        n.floor_trips += n.floor_now;
        n.floor_longest = n.floor_longest.max(n.floor_now);
        n.floor_now = 0;
        // the wait's carry: the reference's move, to the wait's deadline and the lead past the
        // reference at most (as far as the wait state itself carries it), never back
        let carried = match self.waiting {
            Some(due) => time.saturating_add(h.saturating_sub(was).min(due.saturating_sub(time))).min(h.saturating_add(lead)).max(time),
            None => time,
        };
        let time = carried.max(h);
        if let Some((h0, t0, _)) = self.from {
            let ds = self.trips.saturating_sub(t0);
            if ds < HostPace::SPAN_MIN && !self.waited {
                // too few trips to measure a pace by (the machine reports at every callout):
                // the interval goes on
                return time;
            }
            n.interval_max = n.interval_max.max(ds);
            if !self.waited {
                // the time the next interval should bring the machine's time to, if it lasts
                // as long as this one did: the reference then
                let dh = h.saturating_sub(h0);
                let aim = h.saturating_add(dh);
                // within half and twice of what the interval saw; an interval the host stalled
                // (a long time per step, once) raises what was seen at most twofold
                let seen = (dh / ds).min(self.seen.saturating_mul(2)).clamp(HostPace::FLOOR, HostPace::MAX);
                self.seen = seen;
                let lo = (seen / 2).max(HostPace::FLOOR);
                let hi = seen.saturating_mul(2).min(HostPace::MAX);
                self.per_trip = (aim.saturating_sub(time) / ds).clamp(lo, hi);
                self.span = (HostPace::BAND / 4 / seen.max(1)).clamp(HostPace::SPAN_MIN, HostPace::SPAN_MAX);
                n.pace_min = if n.pace_min == 0 { self.per_trip } else { n.pace_min.min(self.per_trip) };
                n.pace_max = n.pace_max.max(self.per_trip);
            }
        }
        self.from = Some((h, self.trips, steps));
        self.waited = false;
        time
    }
}

/// The task interval timer (SC21 p.5-17, p.9-4): loaded from a timed task's time quantum
/// (TDE+24..2B) when the dispatcher runs it, counting down with the machine's time while it runs, its residual
/// stored back into the quantum at the switch; stopped while dispatching is disabled.  Untimed
/// tasks (TDE+0C bit 5 off) leave it alone.  Passing below zero while a timed task runs raises the
/// task interval timer exception (SC21 p.5-17, 6-26; [`SysImpi::note_task_timer`](super::SysImpi)):
/// a timer loaded below zero does not pass it again.  VLIC relies on the timer: it times 1,500 divides with
/// two STITs and divides by the elapsed 1,024-µs ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskTimer {
    /// Not counting: the value as last set or stored.
    Stopped(u64),
    /// Counting down: the TOD at which it passes zero.
    Running { zero_at: u128 },
}

impl Default for TaskTimer {
    fn default() -> Self {
        TaskTimer::Stopped(0)
    }
}

impl TaskTimer {
    /// The timer's value at the machine's time `time`; past zero it goes on down, a large unsigned number (SC21
    /// p.9-5, programming note).
    pub fn value(self, time: u64) -> u64 {
        match self {
            TaskTimer::Stopped(v) => v,
            TaskTimer::Running { zero_at } => (zero_at as i128 - time as i128) as u64,
        }
    }

    /// The timer counting from `v` at the machine's time `time`.
    pub fn running(v: u64, time: u64) -> Self {
        TaskTimer::Running { zero_at: (time as i128 + v as i128) as u128 }
    }

    pub fn start(self, time: u64) -> Self {
        match self {
            TaskTimer::Stopped(v) => TaskTimer::running(v, time),
            running => running,
        }
    }

    pub fn stop(self, time: u64) -> Self {
        TaskTimer::Stopped(self.value(time))
    }

    /// Whether the timer stands at zero or above at the machine's time `time` (its value, an
    /// unsigned doubleword, read as signed: past zero it is a large unsigned number).
    pub fn at_or_above_zero(self, time: u64) -> bool {
        self.value(time) as i64 >= 0
    }

}

impl TodClock {
    /// The TOD units `steps` instructions take at the instruction clock's rate, from no carry
    /// (exact, wrapping as the 64-bit TOD does; 4096 a step at the default rate).
    fn units_from_zero(&self, steps: u64) -> u64 {
        (steps as u128 * TOD_HZ as u128 / self.insn.rate() as u128) as u64
    }
}

impl ProcessorClock for TodClock {
    fn time(&self, steps: u64) -> u64 {
        if steps >= self.synced {
            self.time.wrapping_add(self.insn.units_in(steps - self.synced) as u64)
        } else {
            self.time.wrapping_sub(self.units_from_zero(self.synced - steps))
        }
    }
    fn time_of_day(&self, steps: u64) -> u64 {
        self.time(steps).wrapping_add(self.epoch)
    }
    fn added(&self) -> u64 {
        self.time.wrapping_sub(self.units_from_zero(self.synced))
    }
    fn set_added(&mut self, to: u64) {
        self.time = to.wrapping_add(self.units_from_zero(self.synced));
    }
    fn step_reaching(&self, time: i128) -> i64 {
        let k = self.insn.steps_reaching(time - self.time as i128);
        (self.synced as i128 + k).clamp(i64::MIN as i128, i64::MAX as i128) as i64
    }
    fn time_in(&self, steps: i128) -> i128 {
        steps * TOD_HZ as i128 / self.insn.rate() as i128
    }
    fn timer_due(&self) -> Option<u64> {
        [self.it2, self.clkcmp_due()].into_iter().flatten().min().map(|t| t.min(u64::MAX as u128) as u64)
    }
    /// While the machine's time follows a reference ([`TodClock::follow`]) the reference is the
    /// only wall it follows: the machine does not raise the added time under it.
    fn follows_host(&self) -> bool {
        self.reference.is_some()
    }
    /// Only while the machine's time follows a reference ([`TodClock::follow`]): the report is the
    /// reference now (never earlier than the last); the machine's time never falls below it, and
    /// in the wait state moves on with it ([`HostPace::report`]).  The skew the carried waits
    /// left is paid back by half the host's move since its last report: the reference then moves
    /// at half the host's pace until it is the host's time again.
    fn host_time(&mut self, now: u64) {
        if self.reference.is_some() {
            if let Some(prev) = self.host {
                let repay = (now.saturating_sub(prev) / 2).min(self.skew);
                self.skew -= repay;
            }
            self.host = Some(now);
            // the reference never goes back (a host clock stepped back reports an earlier
            // time): a wall interval is carried once
            let was = self.reference.unwrap_or(now);
            let now = now.wrapping_add(self.skew).max(was);
            self.time = self.pace.report(was, now, self.time, self.synced, self.lead);
            self.reference = Some(now);
        }
    }
}

/// The host mailbox: the machine's deadline (a callout at that step) and stop request.
#[derive(Clone, Debug)]
pub struct Mailbox {
    pub deadline: u64,
    pub stop: bool,
}

impl Default for Mailbox {
    fn default() -> Self {
        Mailbox {
            deadline: u64::MAX,
            stop: false,
        }
    }
}

impl HostMailbox for Mailbox {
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

impl<B: Bus, O: Observer> Processor for SysImpi<B, O> {
    type Trap = Halt;
    type Event = Posted;
    type Store = RealMem;
    type Tags = RealMem;
    type Clock = TodClock;
    type Host = Mailbox;
    type StateWriter = solstice_formats::state::Writer;
    type StateReader<'a> = solstice_formats::state::Reader<'a>;
    type StateError = solstice_formats::state::StateError;

    fn run(&mut self, budget: u64) -> Exit<Halt> {
        if let Some(h) = self.pending_halt.take() {
            return Exit::Trapped(h);
        }
        if self.host.stop {
            self.host.stop = false;
            return Exit::Stopped;
        }
        if self.cpu.clock.reference.is_some() {
            // the host pace asks for the reference often enough to hold its band
            self.host.lower_deadline(self.cpu.clock.pace.report_due(self.cpu.steps));
        }
        let lim = self.cpu.steps.saturating_add(budget);
        while self.cpu.steps < lim {
            if self.cpu.steps >= self.host.deadline {
                // the deadline stands until the machine moves it, as the PowerPC processor's
                // does (its scheduler sets the next one in its service; a callout left standing
                // is taken again at the next step)
                let ea = self.pc();
                let real = self.cpu.translate(VirtualAddress::new(ea)).map_or(0, |r| u64::from(r.bits()));
                return Exit::Callout { ea, real };
            }
            if self.host.stop {
                self.host.stop = false;
                return Exit::Stopped;
            }
            if self.cpu.cur.is_none() && !self.cpu.pending.is_empty() && self.next_due() > self.cpu.steps {
                // the wait state skips to the next bus event: not past the budget (the skip
                // resumes from there; only its landing ticks).  The machine's deadline does not
                // hold the skip: with no instruction retiring, a deadline the bus named as a
                // time converts to a step only a lap or two ahead of the frozen steps, and held
                // to it an op-end comes minutes late.  A deadline the skip passes is served at
                // the landing, before the event is taken.
                // Under a reference time the advance carries the machine's time by the event's
                // latency (`lap_one`, `TodClock::carry`): it is taken whole, past the budget if
                // need be, so a timer due before the event's time is met first
                if self.next_due() > lim && self.cpu.clock.reference.is_none() {
                    self.cpu.steps = self.cpu.steps.max(lim);
                    continue;
                }
            }
            if let Some(deadline) = self.idle_wait() {
                let flow = self.observer.idle(&view!(self));
                if let Err(f) = self.observed(flow, false) {
                    return Exit::Trapped(halt_of(f));
                }
                // the wait state, nothing on the bus: the machine's idle service raises the
                // clock to the timer (or declines, and the next lap serves it here)
                return Exit::Idle { pc: self.pc(), deadline };
            }
            if let Err(f) = self.lap_one() {
                let h = halt_of(f);
                // a last look: a pause is served; the run ends in `h` whatever the observer asks
                self.last_look(&h);
                return Exit::Trapped(h);
            }
        }
        Exit::Done
    }
    fn steps(&self) -> u64 {
        self.cpu.steps
    }
    fn pc(&self) -> u64 {
        SysImpi::pc(self)
    }
    fn set_pc(&mut self, pc: u64) {
        self.cpu.b[0] = (self.cpu.b[0] & 0xFFFF) | (pc & !0xFFFF & M48);
        self.cpu.iar = pc as u16;
    }
    fn store(&self) -> &RealMem {
        &self.cpu.mem
    }
    fn store_mut(&mut self) -> &mut RealMem {
        &mut self.cpu.mem
    }
    fn foreign_wrote(&mut self, real: u64, len: u64, _source: u8) -> u64 {
        // a translation the cache holds may have changed; no quadword is ever tagged
        self.cpu.tlb_wrote(real, len, super::tlb::Flush::Foreign);
        0
    }
    fn tags(&self) -> &RealMem {
        &self.cpu.mem
    }
    fn clock(&self) -> &TodClock {
        &self.cpu.clock
    }
    fn clock_mut(&mut self) -> &mut TodClock {
        &mut self.cpu.clock
    }
    fn host(&self) -> &Mailbox {
        &self.host
    }
    fn host_mut(&mut self) -> &mut Mailbox {
        &mut self.host
    }
    fn post(&mut self, ev: Posted) {
        SysImpi::post(self, ev);
    }
    fn probe_real(&self, ea: u64) -> Option<u64> {
        self.cpu.translate(VirtualAddress::new(ea)).map(|r| u64::from(r.bits()))
    }
    fn disassemble(code: &[u8], at: u64, style: Style) -> Option<(String, usize)> {
        let n = crate::decode::ilen(*code.first()?);
        if code.len() < n {
            return None;
        }
        let insn = crate::decode::decode(&code[..n], at)?;
        let st = match style {
            Style::Simplified => crate::disasm::Style::Named,
            Style::Architected => crate::disasm::Style::Architected,
        };
        Some((crate::disasm::text(&insn, st), n))
    }
    /// Everything but main store, as the `IMPI` section holds it (`super::persist`).
    fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        super::persist::put_without_store(&self.state(), w);
    }
    /// The state over this processor, main store as it stands (its own record follows).
    fn load_state(&mut self, r: &mut solstice_formats::state::Reader<'_>) -> Result<(), solstice_formats::state::StateError> {
        let mut s = super::persist::get_without_store(r)?;
        s.ram = self.cpu.mem.ram().to_vec();
        self.restore(s)
    }
    /// Main store, one run of bytes.
    fn save_store(&self, w: &mut solstice_formats::state::Writer) {
        w.bytes(self.cpu.mem.ram());
    }
    /// The bytes as saved, the pointer tags as the state left them.
    fn load_store(&mut self, r: &mut solstice_formats::state::Reader<'_>) -> Result<(), solstice_formats::state::StateError> {
        let b = r.bytes()?;
        let (tags, any_tag) = self.cpu.mem.tag_words();
        let tags = tags.to_vec();
        self.cpu.mem.restore(b, tags, any_tag)
    }
    fn saved_store(r: &mut solstice_formats::state::Reader<'_>) -> Result<StoreExtents, solstice_formats::state::StateError> {
        Ok((r.bytes()?.len() as u64, Vec::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::TaskTimer;

    #[test]
    fn the_task_timer_counts_down_only_while_it_runs() {
        let t = TaskTimer::Stopped(0x1000);
        assert_eq!(t.value(0x5000), 0x1000, "stopped: no time passes");
        let r = t.start(0x5000);
        assert_eq!(r.value(0x5400), 0xC00);
        assert_eq!(r.stop(0x5400), TaskTimer::Stopped(0xC00));
        assert_eq!(r.value(0x6100), (-0x100i64) as u64, "past zero it goes on down");
    }
}
