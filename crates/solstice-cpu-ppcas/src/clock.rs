//! The processor's clocks: the time base, the decrementer, and the two
//! implementation-specific timers the guest reads as its time of day and its interval
//! timer.
//!
//! Every clock is a pure function of the instruction count.  No host time reaches the
//! guest, which is what makes a run reproducible instruction for instruction.
//!
//! * **Time base**: one tick per `tb_div` instructions retired (1 unless the
//!   machine declares a slower time base), plus any ticks the machine adds when it skips
//!   idle time (`tb_skip`).
//! * **Decrementer**: a 32-bit count that decreases once per tick of its
//!   base and requests an interrupt when its high bit becomes set.  Which base it counts
//!   in is a machine choice: retired instructions, or time-base ticks so that skipped idle
//!   time also brings it closer.
//! * **Time of day** (SPR 1022): the time base scaled to time-of-day units and offset by an
//!   absolute base, delivered in whole quanta of `0x8000` units because the guest masks the
//!   low fifteen bits of every reading.  Time-of-day units are 2^-12 microseconds, so a
//!   declared instruction rate fixes `tod_per_tick`: at 128 M instructions per second
//!   the value is 32.
//! * **System interval timer** (SPR 1021): a countdown in time-of-day units.  Reads
//!   return the remaining count quantised as the time of day is; a count that has run out
//!   reads as zero.  A write of zero (once the guest's flag bits below the quantum are
//!   masked) disarms it.

/// The value the decrementer holds at reset.
pub const DEC_AT_RESET: u64 = 0x7FFF_FFFF;
/// What a disarmed system interval timer reads as.
pub const SIT_DISARMED: u64 = 0x7FFF_FFFF_FFFF_8000;
/// The quantum the time of day and interval timer are delivered in.
pub const TOD_QUANTUM_MASK: u64 = !0x7FFF;

/// What a recorded timer event was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ClockEventKind {
    /// `mtspr DEC`; the value is the count armed.
    DecArmed = 0,
    /// `mtspr SIT` arming the timer; the value is the count in time-of-day units.
    SitArmed = 1,
    /// A decrementer interrupt delivered; the value is the decrementer at that moment.
    DecDelivered = 2,
    /// The first read of an armed interval timer that came back zero: it ran out.
    SitExpired = 3,
    /// `mtspr SIT` that disarmed the timer.
    SitDisarmed = 4,
}

/// One timer event, recorded when the clock trace is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockEvent {
    pub step: u64,
    pub kind: ClockEventKind,
    pub value: u64,
    /// The effective address of the instruction.
    pub pc: u64,
    /// The link register at that moment.
    pub lr: u64,
    pub tod: u64,
}

/// Counters the clock keeps unconditionally; they cost an increment each.
#[derive(Clone, Debug, Default)]
pub struct ClockStats {
    /// Decrementer interrupts that were due but masked by `MSR[EE] = 0`.
    pub dec_masked: u64,
    /// `mtspr DEC` executions.
    pub dec_writes: u64,
    /// `mfspr DEC` executions.
    pub dec_reads: u64,
    /// Decrementer interrupts delivered by the processor itself.
    pub dec_delivered: u64,
    /// `mtspr SIT` executions, arms and disarms alike.
    pub sit_writes: u64,
    /// `mfspr SIT` executions.
    pub sit_reads: u64,
    /// `mfspr SIT` executions that returned zero.
    pub sit_expired: u64,
    /// `mfspr TOD` executions.
    pub tod_reads: u64,
    /// Time-base reads (`mftb` and `mfspr 268`).
    pub tb_reads: u64,
}

/// The clock trace: every timer event, up to a cap.
#[derive(Clone, Debug, Default)]
pub struct ClockTrace {
    pub enabled: bool,
    pub events: Vec<ClockEvent>,
    pub cap: usize,
    /// Events not recorded because the cap was reached.
    pub dropped: u64,
}

/// The clock state.
#[derive(Clone, Debug)]
pub struct Clock {
    /// Time-base ticks added beyond the instruction count (skipped idle time).
    pub tb_skip: u64,
    /// Retired instructions per time-base tick (1 = one tick per instruction).
    /// 0 is read as 1.  Every clock below derives from [`Self::tb`], so they all follow it.
    pub tb_div: u64,
    /// The absolute time of day at step 0, in time-of-day units, already quantised.
    pub tod_base: u64,
    /// Time-of-day units per time-base tick.
    pub tod_per_tick: u64,
    /// The value last written to the decrementer.
    pub dec_value: u64,
    /// The base reading when `dec_value` was written.
    pub dec_armed_at: u64,
    /// The base reading at which the decrementer becomes negative.
    pub dec_expiry: u64,
    /// The interval timer's armed count, or `None` while disarmed.
    pub sit_value: Option<u64>,
    /// The time of day when the interval timer was armed.
    pub sit_armed_tod: u64,
    /// Whether the decrementer counts time-base ticks (`true`) or retired instructions.
    pub dec_counts_time_base: bool,
    /// Whether a decrementer interrupt cancels the request until the next write (the
    /// architecture's edge rule: the interrupt is requested on the transition of bit 0 from 0
    /// to 1, and taking it cancels the request).  `false` re-requests while the count stays
    /// negative.
    pub dec_edge_triggered: bool,
    /// Whether the first zero reading since the timer was armed has been traced.
    sit_zero_noted: bool,
    /// How many times the decrementer was armed with each value.  Which values a guest arms
    /// tells a fixed dispatch quantum from one derived from a calibrated rate.
    pub dec_arm_hist: std::collections::HashMap<u64, u64>,
    pub stats: ClockStats,
    pub trace: ClockTrace,
    /// `mfspr` executions by SPR number, whatever the number.
    pub spr_reads: Box<[u64; 1024]>,
    /// `mtspr` executions by SPR number.
    pub spr_writes: Box<[u64; 1024]>,
}

impl Default for Clock {
    fn default() -> Self {
        Clock {
            tb_skip: 0,
            tb_div: 1,
            tod_base: 0,
            tod_per_tick: 32,
            dec_value: DEC_AT_RESET,
            dec_armed_at: 0,
            dec_expiry: DEC_AT_RESET,
            sit_value: None,
            sit_armed_tod: 0,
            dec_counts_time_base: false,
            dec_edge_triggered: false,
            sit_zero_noted: false,
            dec_arm_hist: std::collections::HashMap::new(),
            stats: ClockStats::default(),
            trace: ClockTrace { enabled: false, events: Vec::new(), cap: 20_000, dropped: 0 },
            spr_reads: Box::new([0; 1024]),
            spr_writes: Box::new([0; 1024]),
        }
    }
}

impl Clock {
    /// The time base after `steps` instructions: `steps / tb_div + tb_skip`.  The one
    /// definition every other clock derives from.
    #[inline(always)]
    pub fn tb(&self, steps: u64) -> u64 {
        let worked = if self.tb_div <= 1 { steps } else { steps / self.tb_div };
        worked.wrapping_add(self.tb_skip)
    }

    /// The time of day after `steps` instructions, quantised.
    #[inline(always)]
    pub fn tod(&self, steps: u64) -> u64 {
        self.tb(steps).wrapping_mul(self.tod_per_tick).wrapping_add(self.tod_base) & TOD_QUANTUM_MASK
    }

    /// The count the decrementer measures against.
    #[inline(always)]
    pub fn dec_base(&self, steps: u64) -> u64 {
        if self.dec_counts_time_base {
            self.tb(steps)
        } else {
            steps
        }
    }

    /// The decrementer's current 32-bit value.
    #[inline(always)]
    pub fn dec(&self, steps: u64) -> u64 {
        self.dec_value.wrapping_sub(self.dec_base(steps).wrapping_sub(self.dec_armed_at)) & 0xFFFF_FFFF
    }

    /// `mtspr DEC`: arm the decrementer with `v` at this step.
    pub fn arm_dec(&mut self, steps: u64, v: u64) {
        self.stats.dec_writes += 1;
        let base = self.dec_base(steps);
        self.dec_value = v & 0xFFFF_FFFF;
        *self.dec_arm_hist.entry(self.dec_value).or_insert(0) += 1;
        self.dec_armed_at = base;
        let signed = if self.dec_value & 0x8000_0000 != 0 {
            self.dec_value as i64 - (1i64 << 32)
        } else {
            self.dec_value as i64
        };
        self.dec_expiry = if signed >= 0 { base.wrapping_add(signed as u64).wrapping_add(1) } else { base };
    }

    /// Whether the decrementer is requesting an interrupt at this step.
    #[inline(always)]
    pub fn dec_requesting(&self, steps: u64) -> bool {
        self.dec_base(steps) >= self.dec_expiry && self.dec(steps) & 0x8000_0000 != 0
    }

    /// The first step count at which [`Clock::dec_requesting`] can be true: below it the
    /// decrementer's base has not reached its expiry, so it is false whatever the value.  Exact
    /// for the step clock and for the time base (`tb = steps / tb_div + tb_skip`, which cannot
    /// wrap below the expiry); `0` when the base is already at or past it.  Valid until the
    /// decrementer is written or the clock's fields change.
    #[inline]
    pub fn dec_quiet_until(&self) -> u64 {
        if !self.dec_counts_time_base {
            return self.dec_expiry;
        }
        if self.dec_expiry <= self.tb_skip {
            return 0;
        }
        let div = if self.tb_div <= 1 { 1 } else { self.tb_div };
        (self.dec_expiry - self.tb_skip).saturating_mul(div)
    }

    /// Record that the decrementer interrupt was delivered.
    pub fn dec_delivered(&mut self) {
        self.stats.dec_delivered += 1;
        if self.dec_edge_triggered {
            self.dec_expiry = u64::MAX;
        }
    }

    /// `mfspr SIT`: the interval timer's remaining count.
    pub fn sit(&mut self, steps: u64) -> u64 {
        self.stats.sit_reads += 1;
        //  COUNTED OUT is the count reaching zero, not the READING reaching zero: the last
        //  quantum of an armed timer still reads as 0 through the mask, and on real hardware
        //  that is not yet the moment an external interrupt arrives on XIRR source 9.
        //  Counting the masked reading instead would over-count by that window, and would not
        //  agree with the host's ledger, which tests the count.
        if matches!(self.sit_remaining(steps), Some(r) if r <= 0) {
            self.stats.sit_expired += 1;
        }
        self.sit_peek(steps)
    }

    /// What `mfspr SIT` would read, counting nothing.  A register peek reads
    /// through here so a peek from outside the processor (the stop dump, a test) never moves the `sit_reads`
    /// ledger it may be checking -- a probe that moved the ledger would be counting itself.
    pub fn sit_peek(&self, steps: u64) -> u64 {
        match self.sit_remaining(steps) {
            None => SIT_DISARMED,
            Some(r) if r <= 0 => 0,
            Some(r) => (r as u64) & TOD_QUANTUM_MASK,
        }
    }

    /// The interval timer's remaining count before quantisation, or `None` while disarmed.
    /// Signed, because a timer that has run out is floored at a read and not wrapped.
    #[inline]
    fn sit_remaining(&self, steps: u64) -> Option<i64> {
        let armed = self.sit_value?;
        let elapsed = self.tod(steps).wrapping_sub(self.sit_armed_tod) as i64;
        Some((armed as i64).wrapping_sub(elapsed))
    }

    /// `mtspr SIT`: arm the interval timer with `v` time-of-day units, or disarm it when
    /// `v` is zero below the quantum.
    pub fn arm_sit(&mut self, steps: u64, v: u64) {
        self.stats.sit_writes += 1;
        self.sit_zero_noted = false;
        self.sit_value = if v & TOD_QUANTUM_MASK == 0 { None } else { Some(v) };
        self.sit_armed_tod = self.tod(steps);
    }

    /// Mirror an arming the PROCESSOR did not execute: while the host services `mtspr 1021`
    /// itself the write never reaches [`Self::arm_sit`], so this clock's
    /// timer would answer a native `mfspr 1021` from a timer nobody ever armed.  The host
    /// counted the write in its own ledger, so these do NOT touch `stats`.
    pub fn mirror_sit_value(&mut self, v: u64) {
        self.sit_value = if v == 0 { None } else { Some(v) };
        self.sit_zero_noted = false;
    }

    /// The other half of [`Self::mirror_sit_value`]: the time of day the host armed at, taken
    /// as the host computed it rather than recomputed here, so the two clocks cannot drift
    /// apart over a step count they might not share exactly.
    pub fn mirror_sit_armed_tod(&mut self, tod: u64) {
        self.sit_armed_tod = tod;
    }

    /// Whether a `v` written to the interval timer disarms it.
    #[inline(always)]
    pub fn sit_write_disarms(v: u64) -> bool {
        v & TOD_QUANTUM_MASK == 0
    }

    /// Trace a timer event if the trace is on.  `#[cold]`: the enabled test at the call
    /// site is the hot path.
    #[cold]
    pub fn note(&mut self, kind: ClockEventKind, value: u64, pc: u64, lr: u64, steps: u64) {
        if self.trace.events.len() < self.trace.cap {
            let tod = self.tod(steps);
            self.trace.events.push(ClockEvent { step: steps, kind, value, pc, lr, tod });
        } else {
            self.trace.dropped += 1;
        }
    }

    /// Trace the first zero reading of an armed interval timer, once per arm.
    #[cold]
    pub fn note_sit_expired(&mut self, pc: u64, lr: u64, steps: u64) {
        if !self.sit_zero_noted {
            self.sit_zero_noted = true;
            self.note(ClockEventKind::SitExpired, 0, pc, lr, steps);
        }
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_enum!(ClockEventKind { DecArmed, SitArmed, DecDelivered, SitExpired, SitDisarmed });
solstice_formats::state_struct!(ClockEvent { step, kind, value, pc, lr, tod });
solstice_formats::state_struct!(ClockStats { dec_masked, dec_writes, dec_reads, dec_delivered, sit_writes, sit_reads, sit_expired, tod_reads, tb_reads });
solstice_formats::state_struct!(ClockTrace { enabled, events, cap, dropped });

solstice_formats::state_struct!(Clock {
    tb_skip, tb_div, tod_base, tod_per_tick, dec_value, dec_armed_at, dec_expiry, sit_value, sit_armed_tod,
    dec_counts_time_base, dec_edge_triggered, sit_zero_noted, dec_arm_hist, stats, trace, spr_reads, spr_writes
});

#[cfg(test)]
mod tests {
    use super::*;

    /// The time of day is the base plus 32 units per tick, delivered in 0x8000 quanta.
    #[test]
    fn time_of_day_is_base_plus_rate() {
        const BASE: u64 = 0x6A79_5158_B600_0000;
        let mut c = Clock::default();
        assert_eq!(c.tod(0), 0);
        c.tod_base = BASE;
        assert_eq!(c.tod(0), BASE);
        assert_eq!(c.tod(1_048_576), BASE + 33_554_432, "32 units per tick");
        let a = c.tod(1_048_576);
        let b = c.tod(1_048_576 + 4_096_000_000 / 32);
        assert_eq!(b - a, 4_096_000_000, "one simulated second");
    }

    /// `tb_div` = 1 is exactly the one-tick-per-instruction clock (and 0 reads as 1).
    #[test]
    fn tb_div_one_is_the_identity() {
        let mut c = Clock { tb_skip: 7, ..Clock::default() };
        for n in [0u64, 1, 2, 3, 1_000_001, u32::MAX as u64] {
            assert_eq!(c.tb(n), n + 7);
        }
        c.tb_div = 0;
        assert_eq!(c.tb(12_345), 12_352);
    }

    /// `tb_div` = 2: one tick per two instructions, and every derived clock follows -- the
    /// time of day, and a decrementer counting time-base ticks.
    #[test]
    fn tb_div_two_halves_every_derived_clock() {
        let mut c = Clock { tb_div: 2, tb_skip: 100, ..Clock::default() };
        assert_eq!(c.tb(0), 100);
        assert_eq!(c.tb(1), 100, "floor: the second instruction completes the tick");
        assert_eq!(c.tb(2), 101);
        assert_eq!(c.tb(2_000_001), 1_000_100);
        //  the time of day: 32 units per tick at the default ratio, so 16 per instruction
        c.tb_skip = 0;
        assert_eq!(c.tod(2 * 4_096_000_000 / 32), 4_096_000_000, "one simulated second = 2x the instructions");
        //  a DEC counting the time base: armed with 4 at step 10 (tb 5) it is due at tb 10,
        //  i.e. step 20, not step 15
        c.dec_counts_time_base = true;
        c.arm_dec(10, 4);
        assert_eq!(c.dec(12), 3);
        assert!(!c.dec_requesting(19));
        assert!(c.dec_requesting(20));
        //  a DEC counting retired instructions is not the time base and does not follow it
        let mut s = Clock { tb_div: 2, ..Clock::default() };
        s.arm_dec(10, 4);
        assert!(s.dec_requesting(15));
    }

    /// The reference formulas: `tb = steps // k + skip` and
    /// `tod = (base + tb * units) & (2^64 - 1) & ~0x7FFF`, in unbounded integers then masked --
    /// so every term here wraps exactly where those masked.
    #[test]
    fn the_time_base_and_time_of_day_are_the_hosts_formulas() {
        let host = |steps: u64, skip: u64, k: u64, base: u64, units: u64| {
            let worked = if k <= 1 { steps as u128 } else { steps as u128 / k as u128 };
            let tb = (worked + skip as u128) & (u64::MAX as u128);
            let tod = (base as u128 + tb * units as u128) & (u64::MAX as u128) & !0x7FFFu128;
            (tb as u64, tod as u64)
        };
        for &(steps, skip, k, base, units) in &[
            (0u64, 0u64, 1u64, 0u64, 32u64),
            (45_002_753, 39_488_162, 1, 0x6A79_5158_B600_0000, 32),
            (1_450_435_110, 2_088_623_717, 1, 0x8AFE_78D1_FE76_8000, 80),
            (7, 3, 2, 0, 256),
            (u64::MAX - 5, 10, 1, u64::MAX - 0x7FFF, 80),       // both wrap
            (1 << 40, 1 << 33, 3, 0x1234_5678_9ABC_8000, 512),
        ] {
            let c = Clock { tb_skip: skip, tb_div: k, tod_base: base, tod_per_tick: units, ..Clock::default() };
            assert_eq!((c.tb(steps), c.tod(steps)), host(steps, skip, k, base, units),
                       "steps {steps} skip {skip} k {k}");
        }
    }

    /// The low fifteen bits are never delivered, whatever the base.
    #[test]
    fn time_of_day_stays_quantised() {
        let c = Clock { tod_base: 0x6A79_5158_B600_1234, ..Clock::default() };
        for n in 0..4000u64 {
            assert_eq!(c.tod(n) & 0x7FFF, 0);
        }
    }

    /// A decrementer armed with V at step S reads V-1 at S+1, 0 at S+V and requests an
    /// interrupt at S+V+1.
    #[test]
    fn decrementer_counts_down_from_the_arming_step() {
        let mut c = Clock::default();
        c.arm_dec(10, 4);
        assert_eq!(c.dec(11), 3);
        assert_eq!(c.dec(14), 0);
        assert!(!c.dec_requesting(14));
        assert_eq!(c.dec(15), 0xFFFF_FFFF);
        assert!(c.dec_requesting(15));
    }

    /// The interval timer counts in time-of-day units, so the base cancels out of it.
    #[test]
    fn interval_timer_is_unaffected_by_the_base() {
        let mut with = Clock { tod_base: 0x6A79_5158_B600_0000, ..Clock::default() };
        with.arm_sit(0, 0x1_0000_0000);
        let mut without = Clock::default();
        without.arm_sit(0, 0x1_0000_0000);
        assert_eq!(with.sit(5000), without.sit(5000));
        assert_eq!(Clock::default().sit(0), SIT_DISARMED);
    }

    /// An arming mirrored from the host leaves exactly what `arm_sit` would have left, and
    /// does not count a write: the host counted it in its own ledger.
    #[test]
    fn a_mirrored_arming_matches_a_native_one() {
        let (mut native, mut mirrored) = (Clock::default(), Clock::default());
        native.arm_sit(10, 0x1_0000_0000);
        let armed_tod = native.sit_armed_tod;
        mirrored.mirror_sit_value(0x1_0000_0000);
        mirrored.mirror_sit_armed_tod(armed_tod);
        for step in [10u64, 5_000, 1_000_000, 200_000_000] {
            assert_eq!(native.sit_peek(step), mirrored.sit_peek(step), "at step {step}");
        }
        assert_eq!(mirrored.stats.sit_writes, 0, "the host's ledger counted the write");
        //  Zero is how a disarmed timer reads back through `sit_value`, so it must mirror as
        //  a disarm -- an armed count always has bits above the quantum set.
        mirrored.mirror_sit_value(0);
        assert_eq!(mirrored.sit_peek(10), SIT_DISARMED);
    }

    /// `sit_peek` is what a host-side peek reads through, and it must not move the ledger it
    /// is being compared against.
    #[test]
    fn peeking_at_the_interval_timer_counts_nothing() {
        let mut c = Clock::default();
        c.arm_sit(0, 0x8000);
        for step in 0..500u64 {
            c.sit_peek(step);
        }
        assert_eq!(c.stats.sit_reads, 0);
        assert_eq!(c.stats.sit_expired, 0);
        assert_eq!(c.sit(0), 0x8000);
        assert_eq!(c.stats.sit_reads, 1);
    }

    /// COUNTED OUT is the count reaching zero, not the READING reaching zero -- and the two
    /// genuinely differ, because the guest arms the timer with its own flag bits set below the
    /// quantum (`ori r3,r31,2`) while the time of day it is measured against moves only in
    /// whole quanta.  So a count of 2 remains, reads as 0 through the mask, and is not yet the
    /// moment an interrupt would arrive on XIRR source 9.  The host's ledger tests the count;
    /// this one must too, or the two disagree by that window on every armed timer.
    #[test]
    fn a_count_that_reads_zero_has_not_yet_expired() {
        let mut c = Clock::default();
        c.arm_sit(0, 0x8002);                     // a quantum, plus the guest's flag bit
        assert_eq!(c.sit(0), 0x8000, "the reading is quantised");
        assert_eq!(c.sit(1023), 0x8000, "the time of day has not moved a whole quantum yet");
        assert_eq!(c.stats.sit_expired, 0);
        assert_eq!(c.sit(1024), 0, "reads zero: 2 units left, below the quantum");
        assert_eq!(c.stats.sit_expired, 0, "a masked-to-zero reading is NOT an expiry");
        assert_eq!(c.sit(2048), 0, "now the count itself is out");
        assert_eq!(c.stats.sit_expired, 1);
        assert_eq!(c.sit(4096), 0, "floored, not wrapped");
        assert_eq!(c.stats.sit_expired, 2);
    }
}
