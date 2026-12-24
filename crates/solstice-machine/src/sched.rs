//! The machine's time: the clock policy the host declares, the idle request's service, and
//! the host clock.
//!
//! **One quantity.**  The processor's time is its steps' worth plus what the machine added
//! (`solstice_processor::ProcessorClock`; PowerPC AS: the time base, `steps / tb_div + tb_skip`,
//! `solstice_cpu_ppcas::clock`), and every clock the guest reads derives from it.  The machine moves
//! time only by raising the added time, never by lowering it, so no clock the guest holds a
//! deadline against ever runs backwards; the arithmetic between steps and time is the
//! processor's clock's, never the machine's.  Three things raise it, each declared by the host:
//!
//! * **The idle request** (a model's `Verdict::Idle`; on the PowerPC AS machine the
//!   reserved-opcode idle word, `solstice_machine_ppcas::services::ESCAPE_IDLE`): "idle
//!   until the time base reaches r3".  On the step clock the machine honours it by
//!   adding the remaining ticks at once (a *jump*); a request already reached is declined, and
//!   one further away than the declared maximum is refused.  With the host clock declared and
//!   the idle wait on, the machine instead WAITS: the host sleeps the request's length (capped
//!   by the declared maximum nap, cut short at the decrementer's and the bus's next deadline)
//!   and the host clock then brings the time base up to the wall.  A keystroke on its way in
//!   skips the wait, and so does a decrementer or bus deadline already reached.
//! * **The host clock**: the time base follows the host's wall clock at the declared rate,
//!   `(now - t0) * rate`, raised whenever the work retired has not covered it.
//! * **The epoch mirror** (off by default): growth of the guest's own time-of-day epoch is
//!   moved into the time base (`crate::sched::EpochMirror`).
//!
//! **The deadline scheduler** ([`Scheduler`]) keeps one deadline for the processor to call out
//! at: the smallest of the machine's periodic work (the service tick, the stall window, the
//! heartbeat), a deadline the host registered, a declared external raise and the bus's own
//! next deadline.  At a deadline the machine works in a fixed order -- the bus (the operator's
//! records handed over before it posts, its events read after), the declared raises, the
//! external line, the epoch poll, the host clock, then the host's periodic work -- and sets
//! the next one.

/// "Nothing due", in steps (`crate::buslink::NEVER`).
pub use crate::buslink::NEVER;

/// A 64-bit value read as two's complement.
#[inline]
pub fn signed64(v: u64) -> i64 {
    v as i64
}

/// The clock policy: everything the host declares about time, once.
#[derive(Clone, Debug)]
pub struct ClockPolicy {
    /// Time-base ticks per simulated second (the declared instruction rate).
    pub rate: u64,
    /// The time base follows the host's wall clock at `rate`.
    pub host_clock: bool,
    /// Honour the idle request (on the step clock: jump; under the host clock: see `idle_wait`).
    pub idle_skip: bool,
    /// Refuse a jump further away than this many ticks.
    pub idle_skip_max: u64,
    /// Under the host clock, WAIT out an idle request instead of jumping.
    pub idle_wait: bool,
    /// The longest single nap, in host seconds.
    pub idle_wait_max: f64,
    /// On the step clock, credit a jump only up to the bus's next deadline.
    pub idle_skip_bus_cap: bool,
    /// Narrate the first this-many jumps, then one in 256.
    pub jump_log: u64,
}

impl Default for ClockPolicy {
    fn default() -> Self {
        ClockPolicy {
            rate: 128_000_000,
            host_clock: false,
            idle_skip: false,
            idle_skip_max: 1 << 34,
            idle_wait: false,
            idle_wait_max: 0.005,
            idle_skip_bus_cap: false,
            jump_log: 64,
        }
    }
}

/// Why an idle request was not honoured: the ledger's names.
pub const DECLINED_REACHED: &str = "deadline already reached";
pub const DECLINED_OVER_MAX: &str = "jump > IDLE_SKIP_MAX";

/// The idle service's ledger.
#[derive(Clone, Debug, Default)]
pub struct IdleLedger {
    /// The most recent request's time base and deadline, for end-of-run diagnosis.
    pub last_now: u64,
    pub last_r3: u64,
    /// Jumps honoured.
    pub jumps: u64,
    /// Requests declined, by reason, in the order each reason was first seen.
    pub declined: Vec<(&'static str, u64)>,
    /// Ticks the maximum turned away.
    pub refused_ticks: u64,
    /// Jumps that went past a deadline the bus owed, and by how many ticks in total.
    pub past_bus: u64,
    pub past_bus_ticks: u64,
    /// Jumps the bus cap shortened.
    pub bus_capped: u64,
    /// Naps slept, and the host seconds they took, as the host clocks each nap and adds it
    /// afterwards ([`IdleLedger::slept`]) -- a nap a frame cut short counts what it slept,
    /// not what it asked for.
    pub waits: u64,
    pub wait_secs: f64,
    /// Naps cut to the declared maximum.
    pub wait_capped: u64,
    /// Naps skipped because a keystroke was on its way in.
    pub wait_skipped: u64,
    /// Naps cut short for the bus, and skipped with its deadline already reached.
    pub wait_bus_capped: u64,
    pub wait_bus_due: u64,
    /// Naps cut short for the decrementer, and skipped with it already due.
    pub wait_dec_capped: u64,
    pub wait_dec_due: u64,
    /// Consecutive idle requests with no external interrupt raised between them.
    pub streak: u64,
    /// The guest issued an idle request since the host last cleared this.
    pub lap_idle: bool,
}

impl IdleLedger {
    /// The host napped `secs` for a [`IdleAnswer::Wait`] (a nap cut short is shorter than its
    /// answer's `secs`).
    pub fn slept(&mut self, secs: f64) {
        self.wait_secs += secs.max(0.0);
    }

    fn decline(&mut self, why: &'static str) -> u64 {
        if let Some(e) = self.declined.iter_mut().find(|e| e.0 == why) {
            e.1 += 1;
            e.1
        } else {
            self.declined.push((why, 1));
            1
        }
    }

    /// How many requests were declined for `why`.
    pub fn declined_for(&self, why: &str) -> u64 {
        self.declined.iter().find(|e| e.0 == why).map_or(0, |e| e.1)
    }
}

/// What the machine knows at an idle request.
#[derive(Clone, Copy, Debug)]
pub struct IdleRequest {
    pub step: u64,
    /// The time base now.
    pub now: u64,
    /// The time base the guest asks to be idle until: r3, the first argument register.
    pub r3: u64,
    /// A keystroke is on its way in.
    pub keystroke: bool,
    /// Under a decrementer that counts time-base ticks: ticks until it is due (`None` = no
    /// request pending, or the decrementer counts retired instructions).
    pub dec_remaining: Option<i128>,
    /// The step the bus is next due at, when the machine has a bus.
    pub bus_due: Option<i64>,
    /// The time from now to `bus_due`, as the processor's clock counts it
    /// (`ProcessorClock::time_in`, rounded up): what the bus's deadline is in ticks.
    pub bus_ticks: Option<i128>,
}

/// What to do about one idle request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IdleAnswer {
    /// Nothing: not honoured (the ledger counted why).
    Declined,
    /// Refused: over the maximum.  `narrate` = the refusal's number, when it is one of the
    /// first twelve.
    Refused { delta: i64, narrate: Option<u64> },
    /// Add `delta` ticks to the time base.  `owed` = ticks until the bus's deadline, when it
    /// has one; `narrate` = the jump's number, when it is narrated.
    Jump { delta: u64, target: u64, owed: Option<i128>, narrate: Option<u64> },
    /// Sleep `secs` of host time (none when `secs` is `None`: skipped), then tick the host
    /// clock.  `delta` is the nap's length in ticks after the caps, `asked` the request's.
    Wait { secs: Option<f64>, delta: i64, asked: i64, capped: bool, narrate: bool },
}

/// Answer one idle request under `policy`, counting it in `ledger`.  The caller performs the
/// answer: raises the time base, sleeps, ticks the host clock.
pub fn idle_request(policy: &ClockPolicy, ledger: &mut IdleLedger, q: &IdleRequest) -> IdleAnswer {
    ledger.last_now = q.now;
    ledger.last_r3 = q.r3;
    let delta = signed64(q.r3.wrapping_sub(q.now));
    if delta <= 0 {
        ledger.decline(DECLINED_REACHED);
        return IdleAnswer::Declined;
    }
    if delta as u64 > policy.idle_skip_max {
        let n = ledger.decline(DECLINED_OVER_MAX);
        ledger.refused_ticks = ledger.refused_ticks.wrapping_add(delta as u64);
        return IdleAnswer::Refused { delta, narrate: (n <= 12).then_some(n) };
    }
    if policy.host_clock && policy.idle_wait {
        return idle_wait(policy, ledger, q, delta);
    }
    let mut delta = delta;
    let mut owed = None;
    if let Some(o) = q.bus_due.filter(|&d| d < NEVER).and(q.bus_ticks) {
        owed = Some(o);
        if o < delta as i128 {
            ledger.past_bus += 1;
            ledger.past_bus_ticks += (delta as i128 - o.max(0)) as u64;
            if policy.idle_skip_bus_cap {
                delta = o.max(0) as i64;
                ledger.bus_capped += 1;
            }
        }
    }
    let narrate = (ledger.jumps < policy.jump_log || ledger.jumps & 0xFF == 0).then_some(ledger.jumps + 1);
    ledger.jumps += 1;
    ledger.streak += 1;
    IdleAnswer::Jump { delta: delta as u64, target: q.r3, owed, narrate }
}

/// The wait: sleep the request's length, cut at the decrementer's and the bus's deadlines and
/// at the declared maximum, unless a keystroke or an already-reached deadline says not to.
fn idle_wait(policy: &ClockPolicy, ledger: &mut IdleLedger, q: &IdleRequest, asked: i64) -> IdleAnswer {
    let mut delta = asked;
    let mut secs = None;
    let mut capped = false;
    let mut narrate = false;
    let dec_due_now = matches!(q.dec_remaining, Some(r) if r <= 0);
    if q.keystroke {
        ledger.wait_skipped += 1;
    } else if dec_due_now {
        ledger.wait_dec_due += 1;
    } else if matches!(q.bus_due, Some(d) if d <= q.step as i64) {
        ledger.wait_bus_due += 1;
    } else {
        if let Some(rem) = q.dec_remaining {
            if rem < delta as i128 {
                delta = rem as i64;
                ledger.wait_dec_capped += 1;
            }
        }
        if let Some(rem_bus) = q.bus_due.and(q.bus_ticks) {
            if 0 < rem_bus && rem_bus < delta as i128 {
                delta = rem_bus as i64;
                ledger.wait_bus_capped += 1;
            }
        }
        let mut want = delta as f64 / policy.rate as f64;
        if want > policy.idle_wait_max {
            want = policy.idle_wait_max;
            ledger.wait_capped += 1;
        }
        capped = want >= policy.idle_wait_max;
        ledger.waits += 1;
        narrate = ledger.waits <= 8 || ledger.waits & 0xFFF == 0;
        secs = Some(want);
    }
    ledger.streak += 1;
    IdleAnswer::Wait { secs, delta, asked, capped, narrate }
}

/// The host clock's ledger: when it started, and what it handed the time base.
#[derive(Clone, Debug, Default)]
pub struct HostClock {
    /// Host seconds ([`host_now`], the wall clock) at the first tick.
    pub t0: Option<f64>,
    /// The seconds the clock had run when its machine was saved: the first tick after the
    /// load anchors `t0` that far back, so the guest's time resumes where it stood.
    pub carry: Option<f64>,
    pub bumps: u64,
    /// Ticks handed to `tb_skip`.
    pub added: u64,
    /// Host seconds and the processor's time at the first report of the host's time
    /// ([`HostClock::host_time`]): the host's time is read on from there.  Taken anew in each
    /// process (not saved): a loaded processor's time already holds what it had run.
    pub origin: Option<(f64, u64)>,
}

impl HostClock {
    /// The host's time at `now` in the processor's time units, `rate` of them a second,
    /// counted from the first report (`time_now`, the processor's time then).
    pub fn host_time(&mut self, now: f64, rate: u64, time_now: u64) -> u64 {
        let (secs, time) = *self.origin.get_or_insert((now, time_now));
        time.wrapping_add(((now - secs).max(0.0) * rate as f64) as u64)
    }

    /// One tick at host time `now` (seconds of the wall clock, [`host_now`]), with `worked`
    /// ticks retired (`steps / tb_div`) and the time base's addend at `tb_skip`: the new
    /// addend, when the wall has moved past what the work covered.  Never lower: a clock that
    /// went backwards would wreck every deadline the guest holds.
    pub fn tick(&mut self, now: f64, rate: u64, worked: u64, tb_skip: u64) -> Option<u64> {
        let Some(t0) = self.t0 else {
            self.t0 = Some(now - self.carry.take().unwrap_or(0.0));
            return None;
        };
        let target = ((now - t0) * rate as f64) as i128;
        let want = target - worked as i128;
        if want <= tb_skip as i128 {
            return None;
        }
        let want = want as u64;
        self.added += want - tb_skip;
        self.bumps += 1;
        Some(want)
    }
}

/// Host seconds since the Unix epoch: the host's wall clock, which the host clock raises the
/// time base to and the run loop's declared-rate pacing measures.  One clock for both, so a
/// step of it (NTP) moves them together and the guest keeps the host's corrections.
pub fn host_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// The epoch mirror (declared by the host; off by default).  The guest keeps a private
/// time-of-day epoch -- a signed doubleword at a declared effective address that its time of
/// day adds to the register -- and advances it when it skips ahead to a timer's expiry.  Polled
/// in translated mode only, the growth is moved into the time base (so a comparison against
/// the raw register sees it); a shrink is the guest re-anchoring and is counted, never undone.
/// `observe` watches and moves nothing.
#[derive(Clone, Debug, Default)]
pub struct EpochMirror {
    pub on: bool,
    pub observe: bool,
    pub ea: u64,
    /// Narrate the first this-many moves, then one in 256.
    pub log: u64,
    /// The epoch at the last poll (`None`: no baseline yet).
    pub last: Option<u64>,
    /// The largest (signed) epoch seen.
    pub peak: u64,
    /// Ticks moved into the time base.
    pub mirrored: u64,
    pub moves: u64,
    pub shrinks: u64,
    pub unreadable: u64,
    /// The step of the last move, for the narration's poll gap.
    pub last_move_step: u64,
}

/// What one poll of the epoch found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpochPoll {
    /// Not in translated mode, no change, the first (baseline) reading, or a shrink.
    Nothing,
    /// The epoch did not translate.
    Unreadable,
    /// The epoch grew by `delta`; `mirror` = add it to the time base; `narrate` = `(move,
    /// steps since the last move)` when this move is narrated.
    Grew { epoch: u64, delta: u64, mirror: bool, narrate: Option<(u64, u64)> },
}

impl EpochMirror {
    /// One poll at `step`: `translated` = MSR[IR] and MSR[DR] both on; `read` = the epoch, or
    /// `None` when it did not translate.
    pub fn poll(&mut self, step: u64, translated: bool, read: Option<u64>) -> EpochPoll {
        if !translated {
            return EpochPoll::Nothing;
        }
        let Some(epoch) = read else {
            self.unreadable += 1;
            return EpochPoll::Unreadable;
        };
        let Some(last) = self.last else {
            self.last = Some(epoch);
            return EpochPoll::Nothing;
        };
        if epoch == last {
            return EpochPoll::Nothing;
        }
        let delta = epoch.wrapping_sub(last);
        self.last = Some(epoch);
        if delta >> 63 != 0 {
            self.shrinks += 1;
            return EpochPoll::Nothing;
        }
        if signed64(epoch) > signed64(self.peak) {
            self.peak = epoch;
        }
        self.moves += 1;
        if !self.observe {
            self.mirrored = self.mirrored.wrapping_add(delta);
        }
        let narrate = (self.moves <= self.log || self.moves & 0xFF == 0)
            .then(|| (self.moves, step.wrapping_sub(self.last_move_step)));
        self.last_move_step = step;
        EpochPoll::Grew { epoch, delta, mirror: !self.observe, narrate }
    }
}

/// The host's work at a deadline, as the bits of the mask the scheduler hands it.
pub mod work {
    /// The operator's records are waiting to be handed to the bus (before it posts).
    pub const INPUT: u32 = 1;
    /// The bus left events for the host to read.
    pub const DRAIN: u32 = 2;
    /// A multiple of the heartbeat period.
    pub const HEARTBEAT: u32 = 4;
    /// A multiple of the stall window: sample the program counter.
    pub const STALL: u32 = 8;
    /// A multiple of the epoch poll period.
    pub const EPOCH: u32 = 16;
    /// A deadline the host registered fell due.
    pub const HOST: u32 = 32;
    /// The service tick.
    pub const SERVICE: u32 = 64;
}

/// The candidates for the next deadline, in the order a tie is broken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Candidate {
    /// A declared external raise.
    Raise = 0,
    Heartbeat = 1,
    Stall = 2,
    Service = 3,
    /// A deadline the host registered.
    Host = 4,
    /// The bus's own deadline (taken only when strictly the smallest).
    Bus = 5,
}

/// Why the deadline is what it is: an ordinary scheduled deadline, or -- when the processor
/// does not arm the external line itself -- the next instruction, because a source is queued
/// or presented and unaccepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Why {
    Scheduled = 0,
    Queued = 1,
    Presented = 2,
}

/// A count kept by key in the order each key was first seen (so a report ranking by count
/// breaks ties the way the host's counters do).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FirstSeen(pub Vec<(usize, u64)>);

impl FirstSeen {
    pub fn bump(&mut self, key: usize) {
        match self.0.iter_mut().find(|e| e.0 == key) {
            Some(e) => e.1 += 1,
            None => self.0.push((key, 1)),
        }
    }
}

/// The deadline scheduler: the machine's periodic work and the host's, one deadline for the
/// processor to call out at, and the ledger of which candidate set it.
#[derive(Clone, Debug)]
pub struct Scheduler {
    /// The service tick's period, and the step it is next due.
    pub service_every: u64,
    pub service_at: u64,
    /// The stall window: a deadline at every multiple.
    pub stall_window: u64,
    /// The heartbeat: a deadline at every multiple of `heartbeat_mask + 1`.
    pub heartbeat_mask: u64,
    /// The epoch poll: work at every multiple of `mask + 1`, when declared (no deadline of its
    /// own).
    pub epoch_mask: Option<u64>,
    /// The host's next registered deadline (`NEVER` once taken, until the host declares the next).
    pub system_due: u64,
    /// Declared external raises: `(step, source, provenance)`, in step order.
    pub raises: std::collections::VecDeque<(u64, u32, String)>,
    pub why: FirstSeen,
    pub won: FirstSeen,
}

impl Default for Scheduler {
    fn default() -> Self {
        Scheduler {
            service_every: 4096,
            service_at: 0,
            stall_window: 1 << 16,
            heartbeat_mask: 0x3FFFF,
            epoch_mask: None,
            system_due: NEVER as u64,
            raises: std::collections::VecDeque::new(),
            why: FirstSeen::default(),
            won: FirstSeen::default(),
        }
    }
}

impl Scheduler {
    /// The host's work due at `step`, as a mask of [`work`] bits.  A registered deadline is
    /// consumed (the host declares its next one); the service tick is re-armed a period on.
    pub fn system_work(&mut self, step: u64) -> u32 {
        let mut m = 0;
        if step & self.heartbeat_mask == 0 {
            m |= work::HEARTBEAT;
        }
        if self.stall_window != 0 && step % self.stall_window == 0 {
            m |= work::STALL;
        }
        if matches!(self.epoch_mask, Some(k) if step & k == 0) {
            m |= work::EPOCH;
        }
        if step >= self.system_due {
            m |= work::HOST;
            self.system_due = NEVER as u64;
        }
        if step >= self.service_at {
            m |= work::SERVICE;
            self.service_at = step + self.service_every;
        }
        m
    }

    /// The declared raises due at `step`, taken off the list.
    pub fn raises_due(&mut self, step: u64) -> Vec<(u64, u32, String)> {
        let mut out = Vec::new();
        while matches!(self.raises.front(), Some(r) if r.0 <= step) {
            out.extend(self.raises.pop_front());
        }
        out
    }

    /// The next deadline after the work at `step`: the smallest candidate (the first of equals),
    /// the bus's own when strictly smaller, and -- when `ext_poll` says a source is owed that
    /// the processor will not arm for (`Some(queued)`) -- the next instruction.
    pub fn next(&mut self, step: u64, bus_due: Option<i64>, ext_poll: Option<bool>) -> u64 {
        let never = NEVER as u64;
        let cands = [
            (self.raises.front().map_or(never, |r| r.0), Candidate::Raise),
            ((step | self.heartbeat_mask) + 1, Candidate::Heartbeat),
            (step.checked_div(self.stall_window).map_or(never, |windows| (windows + 1) * self.stall_window),
             Candidate::Stall),
            (self.service_at, Candidate::Service),
            (self.system_due, Candidate::Host),
        ];
        let (mut nxt, mut who) = cands[0];
        for &(c, w) in &cands[1..] {
            if c < nxt {
                nxt = c;
                who = w;
            }
        }
        let mut nxt = nxt as i128;
        if let Some(b) = bus_due {
            if (b as i128) < nxt {
                nxt = b as i128;
                who = Candidate::Bus;
            }
        }
        match ext_poll {
            Some(queued) => {
                self.why.bump(if queued { Why::Queued } else { Why::Presented } as usize);
                (step + 1) as i128
            }
            None => {
                self.why.bump(Why::Scheduled as usize);
                self.won.bump(who as usize);
                nxt
            }
        }
        .max(0) as u64
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(ClockPolicy {
    rate, host_clock, idle_skip, idle_skip_max, idle_wait, idle_wait_max, idle_skip_bus_cap, jump_log
});
solstice_formats::state_struct!(IdleLedger {
    last_now, last_r3, jumps, declined, refused_ticks, past_bus, past_bus_ticks, bus_capped, waits, wait_secs,
    wait_capped, wait_skipped, wait_bus_capped, wait_bus_due, wait_dec_capped, wait_dec_due, streak, lap_idle
});
solstice_formats::state_struct!(EpochMirror { on, observe, ea, log, last, peak, mirrored, moves, shrinks, unreadable, last_move_step });
impl solstice_formats::state::State for FirstSeen {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.0);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(FirstSeen(r.get()?))
    }
}
solstice_formats::state_struct!(Scheduler { service_every, service_at, stall_window, heartbeat_mask, epoch_mask, system_due, raises, why, won });

/// The host clock's anchor is a wall time: it is kept as the seconds the clock had run at the
/// save, and carried into the first tick after the load, which re-anchors it.
impl solstice_formats::state::State for HostClock {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.t0.map(|t0| host_now() - t0).or(self.carry));
        w.u64(self.bumps);
        w.u64(self.added);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(HostClock { t0: None, carry: r.get()?, bumps: r.u64()?, added: r.u64()?, origin: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(step: u64, now: u64, r3: u64) -> IdleRequest {
        IdleRequest { step, now, r3, keystroke: false, dec_remaining: None, bus_due: None, bus_ticks: None }
    }

    /// The bus due at step `due`, one tick per instruction.
    fn bus(q: &mut IdleRequest, due: i64) {
        q.bus_due = Some(due);
        q.bus_ticks = Some(due as i128 - q.step as i128);
    }

    fn step_clock() -> ClockPolicy {
        ClockPolicy { idle_skip: true, ..Default::default() }
    }

    fn wall_clock() -> ClockPolicy {
        ClockPolicy { idle_skip: true, host_clock: true, idle_wait: true, rate: 1_000_000,
                      idle_wait_max: 0.02, ..Default::default() }
    }

    #[test]
    fn a_request_already_reached_is_declined_and_the_deadline_is_signed() {
        let (p, mut l) = (step_clock(), IdleLedger::default());
        assert_eq!(idle_request(&p, &mut l, &req(10, 100, 100)), IdleAnswer::Declined);
        // a deadline in the PAST reads as a huge unsigned value; it is negative
        assert_eq!(idle_request(&p, &mut l, &req(10, 100, 50)), IdleAnswer::Declined);
        assert_eq!(l.declined_for(DECLINED_REACHED), 2);
        assert_eq!((l.jumps, l.streak), (0, 0));
    }

    #[test]
    fn a_jump_over_the_maximum_is_refused_and_the_first_twelve_are_narrated() {
        let p = ClockPolicy { idle_skip_max: 1000, ..step_clock() };
        let mut l = IdleLedger::default();
        for i in 1..=13u64 {
            let a = idle_request(&p, &mut l, &req(0, 0, 1001));
            assert_eq!(a, IdleAnswer::Refused { delta: 1001, narrate: (i <= 12).then_some(i) });
        }
        assert_eq!(l.refused_ticks, 13 * 1001);
        assert_eq!(l.declined, vec![(DECLINED_OVER_MAX, 13)]);
    }

    #[test]
    fn a_jump_is_the_remaining_ticks_and_the_narration_thins_out() {
        let p = ClockPolicy { jump_log: 2, ..step_clock() };
        let mut l = IdleLedger::default();
        let mut narrated = vec![];
        for _ in 0..600 {
            if let IdleAnswer::Jump { delta, target, owed, narrate } = idle_request(&p, &mut l, &req(5, 100, 140)) {
                assert_eq!((delta, target, owed), (40, 140, None));
                if let Some(n) = narrate {
                    narrated.push(n);
                }
            } else {
                panic!("a jump");
            }
        }
        // the first two, then every 256th (counted before this one: jumps & 0xFF == 0)
        assert_eq!(narrated, vec![1, 2, 257, 513]);
        assert_eq!((l.jumps, l.streak), (600, 600));
    }

    #[test]
    fn a_jump_past_the_bus_deadline_is_counted_and_capped_only_when_declared() {
        let mut q = req(1000, 5000, 5100);
        bus(&mut q, 1030);                       // 30 ticks away, the jump asks for 100
        let mut l = IdleLedger::default();
        let a = idle_request(&step_clock(), &mut l, &q);
        assert_eq!(a, IdleAnswer::Jump { delta: 100, target: 5100, owed: Some(30), narrate: Some(1) });
        assert_eq!((l.past_bus, l.past_bus_ticks, l.bus_capped), (1, 70, 0));
        let capped = ClockPolicy { idle_skip_bus_cap: true, ..step_clock() };
        let a = idle_request(&capped, &mut l, &q);
        assert!(matches!(a, IdleAnswer::Jump { delta: 30, .. }));
        assert_eq!(l.bus_capped, 1);
        // a bus deadline already passed credits nothing when capped
        bus(&mut q, 900);
        assert!(matches!(idle_request(&capped, &mut l, &q), IdleAnswer::Jump { delta: 0, owed: Some(-100), .. }));
        // "nothing due" is not a deadline
        bus(&mut q, NEVER);
        assert!(matches!(idle_request(&capped, &mut l, &q), IdleAnswer::Jump { delta: 100, owed: None, .. }));
    }

    #[test]
    fn under_the_host_clock_the_request_is_waited_out_and_capped() {
        let p = wall_clock();
        let mut l = IdleLedger::default();
        // 1,000 ticks at 1 M/s = 1 ms
        let a = idle_request(&p, &mut l, &req(0, 0, 1000));
        assert_eq!(a, IdleAnswer::Wait { secs: Some(0.001), delta: 1000, asked: 1000, capped: false, narrate: true });
        // 1 s is capped at the declared 20 ms
        let a = idle_request(&p, &mut l, &req(0, 0, 1_000_000));
        assert_eq!(a, IdleAnswer::Wait { secs: Some(0.02), delta: 1_000_000, asked: 1_000_000, capped: true, narrate: true });
        assert_eq!((l.waits, l.wait_capped, l.streak, l.jumps), (2, 1, 2, 0));
        // The seconds are what the host slept, not what the answers asked: a nap cut short
        // counts its own length.
        assert_eq!(l.wait_secs, 0.0, "nothing slept yet");
        l.slept(0.001);
        l.slept(0.0005);
        assert!((l.wait_secs - 0.0015).abs() < 1e-12);
    }

    #[test]
    fn the_wait_is_skipped_for_a_keystroke_a_due_decrementer_or_a_due_bus() {
        let p = wall_clock();
        let mut l = IdleLedger::default();
        let mut q = req(50, 0, 1000);
        q.keystroke = true;
        assert!(matches!(idle_request(&p, &mut l, &q), IdleAnswer::Wait { secs: None, .. }));
        q.keystroke = false;
        q.dec_remaining = Some(0);
        assert!(matches!(idle_request(&p, &mut l, &q), IdleAnswer::Wait { secs: None, .. }));
        q.dec_remaining = None;
        bus(&mut q, 50);
        assert!(matches!(idle_request(&p, &mut l, &q), IdleAnswer::Wait { secs: None, .. }));
        assert_eq!((l.wait_skipped, l.wait_dec_due, l.wait_bus_due, l.waits, l.streak), (1, 1, 1, 0, 3));
    }

    #[test]
    fn the_wait_is_cut_at_the_decrementer_then_the_bus_and_keeps_what_was_asked() {
        let p = wall_clock();
        let mut l = IdleLedger::default();
        let mut q = req(50, 0, 1000);
        q.dec_remaining = Some(400);
        bus(&mut q, 50 + 300);
        let a = idle_request(&p, &mut l, &q);
        assert_eq!(a, IdleAnswer::Wait { secs: Some(0.0003), delta: 300, asked: 1000, capped: false, narrate: true });
        assert_eq!((l.wait_dec_capped, l.wait_bus_capped), (1, 1));
    }

    #[test]
    fn the_nap_narration_is_the_first_eight_then_one_in_4096() {
        let p = wall_clock();
        let mut l = IdleLedger::default();
        let mut n = vec![];
        for i in 1..=8200u64 {
            if let IdleAnswer::Wait { narrate: true, .. } = idle_request(&p, &mut l, &req(0, 0, 10)) {
                n.push(i);
            }
        }
        assert_eq!(n, vec![1, 2, 3, 4, 5, 6, 7, 8, 4096, 8192]);
    }

    fn sched() -> Scheduler {
        Scheduler { service_every: 4096, service_at: 0, ..Default::default() }
    }

    /// The host's work at one step: the heartbeat and the stall window at exact multiples, a
    /// registered deadline at or after its step (then consumed), the service tick re-armed a
    /// period on.
    #[test]
    fn the_hosts_work_is_due_at_exact_multiples_and_the_service_tick_rearms() {
        let mut s = sched();
        assert_eq!(s.system_work(0), work::HEARTBEAT | work::STALL | work::SERVICE);
        assert_eq!(s.service_at, 4096);
        assert_eq!(s.system_work(100), 0);
        assert_eq!(s.system_work(4100), work::SERVICE);
        assert_eq!(s.service_at, 8196, "a period after the step it ran at, not after the due step");
        assert_eq!(s.system_work(1 << 16), work::STALL | work::SERVICE);
        assert_eq!(s.system_work((1 << 16) + 7), 0);
        assert_eq!(s.system_work(1 << 18), work::HEARTBEAT | work::STALL | work::SERVICE);
        s.system_due = 300_000;
        assert_eq!(s.system_work(299_999) & work::HOST, 0);
        assert_eq!(s.system_work(300_001) & work::HOST, work::HOST);
        assert_eq!(s.system_due, NEVER as u64, "consumed until the host declares its next");
        s.epoch_mask = Some(0xFFFF);
        assert_eq!(s.system_work(3 << 16) & work::EPOCH, work::EPOCH);
        assert_eq!(s.system_work((3 << 16) + 1) & work::EPOCH, 0);
    }

    /// The next deadline is the smallest candidate, the first of equals, and the ledger names
    /// which, candidate for candidate.
    #[test]
    fn the_next_deadline_is_the_smallest_candidate_and_the_first_of_equals() {
        let mut s = sched();
        s.service_at = 5000;
        assert_eq!(s.next(100, None, None), 5000);
        s.service_at = 1 << 16;                     // ties with the stall window: stall is first
        assert_eq!(s.next(100, None, None), 1 << 16);
        s.service_at = 1 << 20;
        assert_eq!(s.next((1 << 18) - 5, None, None), 1 << 18, "the heartbeat (listed first) and the stall window tie");
        s.system_due = 200;
        assert_eq!(s.next(100, None, None), 200);
        s.raises.push_back((150, 9, "x".into()));
        assert_eq!(s.next(100, None, None), 150);
        assert_eq!(s.won.0, vec![(Candidate::Service as usize, 1), (Candidate::Stall as usize, 1),
                                 (Candidate::Heartbeat as usize, 1), (Candidate::Host as usize, 1),
                                 (Candidate::Raise as usize, 1)]);
        assert_eq!(s.why.0, vec![(Why::Scheduled as usize, 5)]);
    }

    #[test]
    fn the_bus_wins_only_when_strictly_smaller_and_a_past_deadline_is_now() {
        let mut s = sched();
        s.service_at = 5000;
        assert_eq!(s.next(100, Some(5000), None), 5000);
        assert_eq!(s.won.0.last(), Some(&(Candidate::Service as usize, 1)));
        assert_eq!(s.next(100, Some(4999), None), 4999);
        assert_eq!(s.won.0.last(), Some(&(Candidate::Bus as usize, 1)));
        assert_eq!(s.next(100, Some(-40), None), 0, "a deadline in the past is due at once");
        assert_eq!(s.next(100, Some(NEVER), None), 5000, "nothing due on the bus");
    }

    #[test]
    fn an_owed_source_the_processor_does_not_arm_for_is_polled_every_instruction() {
        let mut s = sched();
        s.service_at = 5000;
        assert_eq!(s.next(100, Some(4000), Some(true)), 101);
        assert_eq!(s.next(100, None, Some(false)), 101);
        assert_eq!(s.why.0, vec![(Why::Queued as usize, 1), (Why::Presented as usize, 1)]);
        assert!(s.won.0.is_empty(), "a poll is not a scheduled deadline");
    }

    #[test]
    fn the_declared_raises_come_due_in_step_order() {
        let mut s = sched();
        s.raises.extend([(10, 9, "a".to_string()), (10, 9, "b".to_string()), (30, 9, "c".to_string())]);
        assert!(s.raises_due(9).is_empty());
        assert_eq!(s.raises_due(20).iter().map(|r| r.2.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
        assert_eq!(s.raises.len(), 1);
    }

    /// The epoch poll: outside translated mode nothing is read or counted; an
    /// untranslatable epoch is counted; the first reading is only a baseline; growth is mirrored
    /// (or only watched) and narrated first-N-then-1-in-256; a shrink is counted and kept.
    #[test]
    fn the_epoch_mirror_moves_growth_and_keeps_a_reanchor() {
        let mut e = EpochMirror { on: true, ea: 0xf8, log: 2, ..Default::default() };
        assert_eq!(e.poll(10, false, Some(5)), EpochPoll::Nothing);
        assert_eq!(e.poll(20, true, None), EpochPoll::Unreadable);
        assert_eq!(e.poll(30, true, Some(1000)), EpochPoll::Nothing, "a baseline");
        assert_eq!(e.poll(40, true, Some(1000)), EpochPoll::Nothing);
        assert_eq!(e.poll(50, true, Some(1500)),
                   EpochPoll::Grew { epoch: 1500, delta: 500, mirror: true, narrate: Some((1, 50)) });
        assert_eq!(e.poll(70, true, Some(1600)),
                   EpochPoll::Grew { epoch: 1600, delta: 100, mirror: true, narrate: Some((2, 20)) });
        assert_eq!(e.poll(80, true, Some(1700)),
                   EpochPoll::Grew { epoch: 1700, delta: 100, mirror: true, narrate: None });
        // the guest re-anchors: signed, so a negative epoch is a shrink, not 2^64 of growth
        assert_eq!(e.poll(90, true, Some(-400i64 as u64)), EpochPoll::Nothing);
        assert_eq!((e.moves, e.shrinks, e.unreadable, e.mirrored, e.peak), (3, 1, 1, 700, 1700));
        assert_eq!(e.last, Some(-400i64 as u64));
        let mut w = EpochMirror { on: true, observe: true, log: 64, ..Default::default() };
        w.poll(0, true, Some(0));
        assert!(matches!(w.poll(5, true, Some(9)), EpochPoll::Grew { mirror: false, .. }));
        assert_eq!((w.mirrored, w.moves, w.peak), (0, 1, 9), "observe moves nothing but tracks the peak");
    }

    /// The host clock: the first tick only starts the clock; afterwards the addend is
    /// raised to `(now - t0) * rate - worked`, and never lowered.
    #[test]
    fn the_host_clock_raises_the_time_base_to_the_wall_and_never_lowers_it() {
        let mut h = HostClock::default();
        assert_eq!(h.tick(100.0, 1000, 0, 0), None, "the first tick starts the clock");
        assert_eq!(h.tick(101.0, 1000, 200, 0), Some(800));
        assert_eq!((h.bumps, h.added), (1, 800));
        assert_eq!(h.tick(101.0, 1000, 300, 800), None, "the work is ahead of the wall: never back");
        assert_eq!(h.tick(102.5, 1000, 300, 800), Some(2200));
        assert_eq!((h.bumps, h.added), (2, 2200));
    }
}
