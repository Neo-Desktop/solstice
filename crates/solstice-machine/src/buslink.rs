//! The bus link: how the machine drives the I/O bus.  The bus decodes and answers; this is
//! the machine's side of the wire -- the bus's clock, when a tick may post, and the one piece
//! of hypervisor state the machine hands the bus.
//!
//! **The bus counts guest time.**  Every step the bus is handed -- a doorbell, a tick, the
//! busy window -- is the processor's time (`ProcessorClock::time`; PowerPC AS: the time base,
//! `steps / tb_div + tb_skip`) plus the link's own `skew`, so an op-end owed a fixed latency
//! after its doorbell comes due at the same guest time whether the guest spent it computing or
//! idling.  The machine's scheduler runs in retired steps, so a bus deadline is converted back
//! to the first step at which the processor's clock reaches it (`ProcessorClock::step_reaching`,
//! the exact inverse of the clock), and pulled earlier ([`BusLink::rebase`]) whenever the clock
//! jumps ahead of the steps.
//!
//! **The hold rule.**  A tick never posts while the guest is inside the hypervisor (real
//! addresses below [`HYPERVISOR_TOP`]: it may be in the bus's own interrupt handler, reading
//! the ring the post would write) and never while an external interrupt is undelivered.  A
//! WAIT, not a decline: with an interrupt undelivered the delivery re-arms the tick; inside
//! the hypervisor nothing says when the guest leaves, so the tick looks again
//! [`HOST_WAIT_RETRY`] steps later, and that retry step is a floor [`BusLink::rebase`] never
//! pulls a deadline below.
//!
//! **Completion on idle** (declared by the host, off by default).  A guest that idles while
//! the bus owes it a completion is handed the completion at once: the link's clock skips
//! (`skew` grows) to the completion, so no guest time passes for the wait.  Never within
//! [`IDLE_MIN_STEPS`] of the last doorbell, and never with an external undelivered.
//!
//! **The TCE window.**  The bus controller's TCE table address register names the table and
//! its size; the bus programs its units' translation from that store itself
//! (`solstice_bus::access::TceAddress`).  The link keeps the window the bus was given, for the
//! ledger: what was programmed, and how many times.

use solstice_processor::ProcessorClock;

/// "Nothing due", in steps.
pub const NEVER: i64 = 1 << 62;
/// Real addresses below this are the hypervisor's.
pub const HYPERVISOR_TOP: u64 = 0x20_0000;
/// Steps a tick waits before looking again while the guest is inside the hypervisor.
pub const HOST_WAIT_RETRY: i64 = 512;
/// Retired instructions after a doorbell before an idle guest is handed a completion early.
pub const IDLE_MIN_STEPS: u64 = 256;

/// What a tick may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    /// Post what is due.
    Post,
    /// Wait.  `Some(step)`: look again at that step (the guest is in the hypervisor).
    /// `None`: the delivery of the undelivered external re-arms the tick.
    Wait(Option<i64>),
}

/// What an idle guest's owed completion came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Idle {
    /// Nothing owed, or an external undelivered: the ordinary idle path.
    Ordinary,
    /// A completion is owed and may not be answered yet (within [`IDLE_MIN_STEPS`] of the
    /// last doorbell): no nap, no time credited.
    Hold,
    /// A completion is owed and already due, not yet posted: no nap; the next tick posts it.
    Due,
    /// The link's clock skipped to the completion; it is due now.
    Delivered,
}

/// The link's state and its ledger.
#[derive(Clone, Debug)]
pub struct BusLink {
    /// Ticks the link's clock is ahead of the time base (completion on idle only).
    pub skew: u64,
    /// The bus's deadline in ITS clock, as of the last kick.
    pub tb_at: Option<u64>,
    /// The step the bus is due to be ticked at ([`NEVER`] = nothing due).
    pub due: i64,
    /// The retry step of the last hypervisor wait: a floor for [`BusLink::rebase`].
    pub hold_until: i64,
    pub last_store_step: u64,
    /// The TCE window handed to the bus: `(table real, start, size)`.
    pub window: Option<(u64, u32, u32)>,
    /// Declared: complete an owed completion when the guest idles.
    pub complete_on_idle: bool,
    // -- the ledger --
    pub ticks: u64,
    pub host_waits: u64,
    pub raised: u64,
    pub programmed: u64,
    pub idle_completions: u64,
    pub idle_skew_ticks: u64,
    pub idle_held: u64,
    pub idle_declined_ext: u64,
}

impl Default for BusLink {
    fn default() -> Self {
        BusLink {
            skew: 0,
            tb_at: None,
            due: NEVER,
            hold_until: 0,
            last_store_step: 0,
            window: None,
            complete_on_idle: false,
            ticks: 0,
            host_waits: 0,
            raised: 0,
            programmed: 0,
            idle_completions: 0,
            idle_skew_ticks: 0,
            idle_held: 0,
            idle_declined_ext: 0,
        }
    }
}

impl BusLink {
    /// The bus's clock at step `step`.
    pub fn now<C: ProcessorClock + ?Sized>(&self, clock: &C, step: u64) -> u64 {
        clock.time(step).wrapping_add(self.skew)
    }

    /// The first step at which the bus's clock reaches `deadline` (its clock): the processor's
    /// clock reaching `deadline - skew`.
    fn step_of<C: ProcessorClock + ?Sized>(&self, deadline: u64, clock: &C) -> i64 {
        clock.step_reaching(deadline as i128 - self.skew as i128)
    }

    /// The bus asked to be ticked at `deadline` (its clock), or nothing: convert and record it.
    /// Returns the step the scheduler must look at, if any.
    pub fn kick<C: ProcessorClock + ?Sized>(&mut self, deadline: Option<u64>, clock: &C) -> Option<i64> {
        self.tb_at = deadline;
        match deadline {
            None => {
                self.due = NEVER;
                None
            }
            Some(at) => {
                let s = self.step_of(at, clock);
                self.due = s;
                Some(s)
            }
        }
    }

    /// The time base jumped ahead of the steps: the cached deadline may be due sooner.  Never
    /// later, never below a hypervisor wait's retry step, and nothing while an external is
    /// undelivered (its delivery re-arms the tick).  Returns the earlier step, if it moved.
    pub fn rebase<C: ProcessorClock + ?Sized>(&mut self, ext_pending: bool, clock: &C) -> Option<i64> {
        let at = self.tb_at?;
        if ext_pending {
            return None;
        }
        let s = self.step_of(at, clock).max(self.hold_until);
        if s < self.due {
            self.due = s;
            Some(s)
        } else {
            None
        }
    }

    /// A deadline arrived at `step`, with the guest executing at real `ra`: may the bus post?
    pub fn gate(&mut self, step: u64, ra: u64, ext_pending: bool) -> Gate {
        if ra < HYPERVISOR_TOP || ext_pending {
            self.host_waits += 1;
            if ext_pending {
                self.due = NEVER;
                Gate::Wait(None)
            } else {
                let at = step as i64 + HOST_WAIT_RETRY;
                self.due = at;
                self.hold_until = at;
                Gate::Wait(Some(at))
            }
        } else {
            self.ticks += 1;
            Gate::Post
        }
    }

    /// The guest idles at `step`; the bus owes a completion at `owed` (its clock).  The caller
    /// kicks after [`Idle::Delivered`] and [`Idle::Due`].
    pub fn idle<C: ProcessorClock + ?Sized>(&mut self, step: u64, owed: Option<u64>, ext_pending: bool, clock: &C) -> Idle {
        let Some(owed) = owed else { return Idle::Ordinary };
        if ext_pending {
            self.idle_declined_ext += 1;
            return Idle::Ordinary;
        }
        if (step as i128) - (self.last_store_step as i128) < IDLE_MIN_STEPS as i128 {
            self.idle_held += 1;
            return Idle::Hold;
        }
        let now = self.now(clock, step);
        if owed > now {
            self.skew += owed - now;
            self.idle_completions += 1;
            self.idle_skew_ticks += owed - now;
            Idle::Delivered
        } else {
            self.idle_held += 1;
            Idle::Due
        }
    }

    /// Record the TCE window the bus was given; true when it changed.
    pub fn note_window(&mut self, win: (u64, u32, u32)) -> bool {
        if self.window == Some(win) {
            return false;
        }
        self.window = Some(win);
        self.programmed += 1;
        true
    }
}

// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(BusLink {
    skew, tb_at, due, hold_until, last_store_step, window, complete_on_idle, ticks, host_waits, raised, programmed,
    idle_completions, idle_skew_ticks, idle_held, idle_declined_ext
});

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_ppcas::clock::Clock;

    const LATENCY: u64 = 6000;

    fn clock(tb_skip: u64, tb_div: u64) -> Clock {
        let mut c = Clock::default();
        c.tb_skip = tb_skip;
        c.tb_div = tb_div;
        c
    }

    /// A doorbell at `step`: the bus owes an op-end LATENCY ticks later, in its own clock.
    fn doorbell(l: &mut BusLink, c: &Clock, step: u64) -> Option<i64> {
        l.last_store_step = step;
        let now = l.now(c, step);
        l.kick(Some(now + LATENCY), c)
    }

    #[test]
    fn the_bus_is_handed_the_time_base() {
        let l = BusLink::default();
        assert_eq!(l.now(&clock(1_000_000, 1), 500), 1_000_500);
        assert_eq!(l.now(&clock(1_000, 2), 500), 1_250);
    }

    #[test]
    fn a_deadline_comes_back_in_steps() {
        let mut l = BusLink::default();
        let c = clock(1_000_000, 1);
        assert_eq!(doorbell(&mut l, &c, 500), Some(6500));
        assert_eq!(l.due, 6500);
        assert_eq!(l.kick(None, &c), None);
        assert_eq!(l.due, NEVER);
    }

    #[test]
    fn step_clock_runs_are_unchanged() {
        let mut l = BusLink::default();
        let c = clock(0, 1);
        doorbell(&mut l, &c, 12345);
        assert_eq!(l.now(&c, 12345), 12345);
        assert_eq!(l.due, 12345 + 6000);
    }

    #[test]
    fn a_tb_skip_rise_pulls_the_deadline_in() {
        let mut l = BusLink::default();
        let mut c = clock(0, 1);
        doorbell(&mut l, &c, 500);
        assert_eq!(l.due, 6500);
        c.tb_skip = 5000; // the guest napped: time passed, steps did not
        assert_eq!(l.rebase(false, &c), Some(1500));
        assert_eq!(l.due, 1500);
        assert_eq!(l.rebase(false, &c), None, "idempotent");
    }

    #[test]
    fn rebase_never_pushes_a_deadline_later_or_polls_a_pending_external() {
        let mut l = BusLink::default();
        let mut c = clock(0, 1);
        doorbell(&mut l, &c, 500);
        l.due = 800; // someone wants a look sooner (a keystroke kick)
        assert_eq!(l.rebase(false, &c), None);
        assert_eq!(l.due, 800);
        l.due = NEVER; // an external is undelivered; its delivery re-arms the bus
        c.tb_skip = 100_000;
        assert_eq!(l.rebase(true, &c), None);
        assert_eq!(l.due, NEVER);
    }

    #[test]
    fn rebase_respects_a_hypervisor_host_wait() {
        let mut l = BusLink::default();
        let mut c = clock(0, 1);
        doorbell(&mut l, &c, 500); // due at 6500
        c.tb_skip = 10_000; // now overdue by 3,500
        assert_eq!(l.gate(8488, 0x1000, false), Gate::Wait(Some(9000)));
        assert_eq!((l.due, l.hold_until), (9000, 9000));
        assert_eq!(l.rebase(false, &c), None, "not pulled back into the past");
        assert_eq!(l.due, 9000);
    }

    #[test]
    fn rebase_uses_the_cached_deadline() {
        let mut l = BusLink::default();
        let mut c = clock(0, 1);
        doorbell(&mut l, &c, 500);
        c.tb_skip = 1000;
        assert_eq!(l.rebase(false, &c), Some(5500));
    }

    #[test]
    fn the_bus_clock_under_a_divisor() {
        let mut l = BusLink::default();
        let mut c = clock(1_000, 2);
        assert_eq!(l.now(&c, 500), 1_250);
        doorbell(&mut l, &c, 500); // owed at tb 7250: due at (7250 - 1000) * 2
        assert_eq!(l.due, 12_500);
        c.tb_skip = 5_000; // a credit of 4000 ticks = 8000 steps sooner
        assert_eq!(l.rebase(false, &c), Some(4_500));
        assert_eq!(l.now(&c, 900), 5_450);
    }

    #[test]
    fn the_hold_rule_waits_in_the_hypervisor_and_on_an_undelivered_external() {
        let mut l = BusLink::default();
        assert_eq!(l.gate(1000, HYPERVISOR_TOP - 4, false), Gate::Wait(Some(1512)));
        assert_eq!(l.gate(1000, 0x40_0000, true), Gate::Wait(None));
        assert_eq!(l.due, NEVER, "the delivery re-arms it; nothing to poll");
        assert_eq!(l.gate(1000, HYPERVISOR_TOP, false), Gate::Post);
        assert_eq!((l.host_waits, l.ticks), (2, 1));
    }

    #[test]
    fn an_idle_guest_gets_its_owed_completion_now() {
        let mut l = BusLink::default();
        let c = clock(0, 1);
        doorbell(&mut l, &c, 1000);
        assert_eq!(l.idle(2000, Some(7000), false, &c), Idle::Delivered);
        assert_eq!(l.skew, 5000);
        assert_eq!(l.now(&c, 2000), 7000);
        assert_eq!(l.kick(Some(7000), &c), Some(2000), "due now, in steps");
        assert_eq!((l.idle_completions, l.idle_skew_ticks), (1, 5000));
    }

    #[test]
    fn no_early_answer_right_after_a_doorbell_or_with_an_external_undelivered() {
        let mut l = BusLink::default();
        let c = clock(0, 1);
        doorbell(&mut l, &c, 1000);
        assert_eq!(l.idle(1000 + IDLE_MIN_STEPS - 1, Some(7000), false, &c), Idle::Hold);
        assert_eq!(l.skew, 0);
        assert_eq!(l.idle(5000, Some(7000), true, &c), Idle::Ordinary);
        assert_eq!((l.skew, l.idle_declined_ext), (0, 1));
    }

    #[test]
    fn nothing_owed_or_already_due_changes_nothing() {
        let mut l = BusLink::default();
        let c = clock(0, 1);
        assert_eq!(l.idle(5000, None, false, &c), Idle::Ordinary);
        assert_eq!(l.idle(5000, Some(4000), false, &c), Idle::Due);
        assert_eq!(l.skew, 0);
    }

    #[test]
    fn the_skew_only_grows_and_keeps_the_bus_clock_monotonic() {
        let mut l = BusLink::default();
        let c = clock(0, 1);
        assert_eq!(l.idle(2000, Some(7000), false, &c), Idle::Delivered);
        let first = l.now(&c, 2000);
        l.last_store_step = 0;
        assert_eq!(l.idle(2100, Some(first + 3000), false, &c), Idle::Delivered);
        assert_eq!(l.now(&c, 2100), first + 3000);
        assert_eq!(l.skew, 5000 + 2900);
    }

    #[test]
    fn a_window_is_handed_over_once_per_change() {
        let mut l = BusLink::default();
        assert!(l.note_window((0x10_0000, 0, 0x200)));
        assert!(!l.note_window((0x10_0000, 0, 0x200)));
        assert!(l.note_window((0x20_0000, 0, 0x200)));
        assert_eq!(l.programmed, 2);
    }
}
