//! Timers and the time of day on the processor: the instructions of [`Clock`].  The clock state
//! (`TodClock`, `TaskTimer`) is the processor's (processor.rs).

use super::observe::{self, Observer};
use super::{prog, Bus, SysImpi, TaskTimer, R};
use crate::decode::clock::Clock;

impl<B: Bus, O: Observer> SysImpi<B, O> {
    pub(crate) fn exec_clock(&mut self, insn: Clock) -> R<()> {
        match insn {
            Clock::Setit { timer, op } => {
                // SETIT (SC21 p.10-352): bits 0-41 only
                let (i, ad) = (timer.value(), self.ea_of(op));
                let d = self.rd(ad, 8)?;
                let v = u64::from_be_bytes(d.try_into().unwrap()) & !0x3F_FFFF;
                match i {
                    0 => {
                        let now = self.cpu.clock.time;
                        let set = TaskTimer::Stopped(v);
                        self.cpu.clock.task = if self.cpu.disp_enabled { set.start(now) } else { set };
                        self.cpu.task_timer_above = self.cpu.clock.task.at_or_above_zero(now);
                    }
                    1 | 2 if v >= 1 << 63 => {
                        // a negative interval: the timer signals as its count passes below zero
                        // (SC21 p.9-5), which a count loaded below zero never does: it is off
                        self.cpu.clock.it2 = None;
                        self.cpu.clock.it2_rep = i == 2;
                    }
                    1 | 2 => {
                        self.cpu.clock.it2 = Some(self.cpu.clock.time as u128 + v as u128);
                        self.cpu.clock.it2_rep = i == 2;
                        self.observer.timer_armed(&view!(self), observe::Timer::IntervalTimer2);
                    }
                    _ => return prog(0x18, format!("SETIT I={i:02X}")),
                }
            }
            Clock::Stit { timer, op } => {
                // STIT
                let (i, ad) = (timer.value(), self.ea_of(op));
                let v = if i == 0 {
                    self.cpu.clock.task.value(self.cpu.clock.time)
                } else {
                    match self.cpu.clock.it2 {
                        Some(t) => (t as i128 - self.cpu.clock.time as i128) as u64,
                        None => u64::MAX,
                    }
                };
                self.wr(ad, &(v & !0x3F_FFFF).to_be_bytes())?;
            }
            Clock::Setcc { op } => {
                let ad = self.ea_of(op);
                // SETCC (SC21 p.10-350): the clock comparator <- the doubleword operand
                // (the bits compared with the TOD clock, 0-41 as SETTOD keeps); when the TOD
                // reaches it the processor SENDCs the counter named at CAT+0x80 (Fig. 2-2;
                // `tick`).
                let d = self.rd(ad, 8)?;
                self.cpu.clock.clkcmp = Some((u64::from_be_bytes(d.try_into().unwrap()) & !0x3F_FFFF) as u128);
                self.observer.timer_armed(&view!(self), observe::Timer::ClockComparator);
            }
            Clock::Stcc { op } => {
                let ad = self.ea_of(op);
                // STCC (SC21 p.10-372): the clock comparator, zeros in the unused bits
                let v = self.cpu.clock.clkcmp.map_or(0, |c| c as u64);
                self.wr(ad, &v.to_be_bytes())?;
            }
            Clock::Settod { op } => {
                let ad = self.ea_of(op);
                // SETTOD: bits 0-41 kept
                let d = self.rd(ad, 8)?;
                self.cpu.clock.set_tod(u64::from_be_bytes(d.try_into().unwrap()) & !0x3F_FFFF);
                // No time passes: the machine's time, the reference it follows and the two
                // interval timers kept on it stay where they are.  VLIC relies on it: it arms
                // interval timer 2 in an IPL, then sets the battery clock's date, years earlier.
                // The clock comparator is a time of day and stays.
            }
            Clock::Sttod { op } => {
                let ad = self.ea_of(op);
                // STTOD: +1 in bit 63 on each use, for uniqueness
                self.cpu.clock.time = self.cpu.clock.time.wrapping_add(1);
                self.wr(ad, &self.cpu.clock.tod().to_be_bytes())?;
            }
            Clock::Stwst { processor, op } => {
                let ad = self.ea_of(op);
                // STWST X'xxx'(Bn), Hn (this crate's name and operands; an AS/400 addition, its
                // semantics from the licensed internal code's use): 'store wait-state time', 8
                // bytes for processor R(r1): one value per processor present, zero past the last
                // (a caller steps R = 0, 1, .. until it reads zero).
                // One processor here: R = 0 gets the TOD time spent with no task to run.
                let n = self.r(processor);
                let v = if n == 0 {
                    let now = self.cpu.wait_mark.map_or(0, |m| self.cpu.clock.time.saturating_sub(m));
                    // never zero for a processor present (zero ends the caller's count)
                    self.cpu.wait_acc.wrapping_add(now).max(1)
                } else {
                    0
                };
                self.wr(ad, &v.to_be_bytes())?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NoBus, VR};
    use super::*;
    use solstice_processor::ProcessorClock;

    const OP: usize = 0x8000; // the doubleword operand, at 000(B0)

    /// A 1 MB store, B0 = V=R 0x8000, the machine's time and the time of day at `tod`.
    fn sys(tod: u64) -> SysImpi<NoBus> {
        let mut c = SysImpi::from_image(vec![0u8; 1 << 20], crate::system::test_hlic(0x9000, 0x100, 0xA000), NoBus);
        c.cpu.b[0] = VR | OP as u64;
        c.cpu.clock.time = tod;
        c
    }

    fn operand(c: &mut SysImpi<NoBus>, v: u64) {
        c.cpu.mem.bytes[OP..OP + 8].copy_from_slice(&v.to_be_bytes());
    }

    /// SETIT 1 / 2 (SC21 p.9-5): an interval of 0 arms interval timer 2 at the time of day now;
    /// a negative one never passes below zero, so it turns the timer off.
    #[test]
    fn a_negative_interval_turns_interval_timer_2_off() {
        let mut c = sys(0x1234_0000_0000);
        operand(&mut c, 0);
        c.execute(0x6A, &[0x6A, 0x01, 0x00, 0x00]).unwrap(); // SETIT 000(B0),01
        assert_eq!(c.cpu.clock.it2, Some(0x1234_0000_0000), "zero: due now");
        operand(&mut c, 0xFF00_0000_0000_0000);
        c.execute(0x6A, &[0x6A, 0x01, 0x00, 0x00]).unwrap();
        assert_eq!(c.cpu.clock.it2, None, "negative: off");
        operand(&mut c, 0x0000_0005_0000_0000);
        c.execute(0x6A, &[0x6A, 0x02, 0x00, 0x00]).unwrap();
        assert_eq!(c.cpu.clock.it2, Some(0x1239_0000_0000), "positive: armed again");
        assert!(c.cpu.clock.it2_rep);
        operand(&mut c, 0x8000_0000_0000_0000);
        c.execute(0x6A, &[0x6A, 0x02, 0x00, 0x00]).unwrap();
        assert_eq!(c.cpu.clock.it2, None);
    }

    /// SETTOD while the machine's time follows a reference that it runs ahead of: the guest's
    /// new time of day counts on from there with the machine's time, which the SETTOD and the
    /// reference's next report (behind it still) leave where it was.
    #[test]
    fn settod_moves_the_epoch_and_not_the_time() {
        let lead = 0x10_0000_0000;
        let mut c = sys(0x5000_0000_0000);
        c.cpu.clock.follow(lead);
        c.cpu.clock.host_time(0x5000_0000_0000);
        c.cpu.clock.time += lead; // the instructions carried it the lead ahead
        operand(&mut c, 0);
        c.execute(0x6D, &[0x6D, 0x04, 0x00, 0x00]).unwrap(); // SETTOD 000(B0)
        assert_eq!(c.cpu.clock.tod(), 0);
        assert_eq!(c.cpu.clock.time, 0x5000_0000_0000 + lead);
        c.cpu.clock.host_time(0x5000_0040_0000);
        assert_eq!(c.cpu.clock.reference, Some(0x5000_0040_0000), "the reference is the machine's");
        assert_eq!(c.cpu.clock.tod(), 0, "the report is behind the machine's time: nothing moves");
        c.cpu.clock.host_time(0x5000_0040_0000 + lead);
        assert_eq!(c.cpu.clock.tod(), 0x40_0000, "the time passed since the SETTOD");
    }

    /// Interval timer 2 and the task interval timer count intervals: a SETTOD, years back as
    /// the licensed internal code's in an IPL, leaves what is left of them; the clock comparator
    /// is a time of day, and is due when the time of day reaches it.
    #[test]
    fn settod_leaves_the_interval_timers_and_moves_the_clock_comparator_s_due_time() {
        let mut c = sys(0x5000_0000_0000);
        let now = c.cpu.clock.time;
        c.cpu.clock.it2 = Some(now as u128 + 0x1000_0000);
        c.cpu.clock.task = TaskTimer::running(0x2000_0000, now);
        c.cpu.clock.clkcmp = Some(0x0000_0001_4000_0000);
        assert_eq!(c.cpu.clock.clkcmp_due(), Some(now as u128), "behind the time of day: due now");
        operand(&mut c, 0x0000_0001_0000_0000);
        c.execute(0x6D, &[0x6D, 0x04, 0x00, 0x00]).unwrap(); // SETTOD 000(B0)
        assert_eq!(c.cpu.clock.it2, Some(now as u128 + 0x1000_0000));
        assert_eq!(c.cpu.clock.task.value(c.cpu.clock.time), 0x2000_0000);
        assert_eq!(c.cpu.clock.clkcmp_due(), Some(now as u128 + 0x4000_0000));
        assert_eq!(c.next_timer(), Some(now as u128 + 0x1000_0000));
    }

    /// The time a bus unit keeps its own clock by ([`crate::system::BusIo::time`]) is the
    /// machine's: a SETTOD, back or forward, leaves it where it was, on the instruction clock
    /// and following a reference.
    #[test]
    fn settod_leaves_the_bus_s_time_where_it_was() {
        use crate::system::BusIo;
        for follows in [false, true] {
            let mut c = sys(0x5000_0000_0000);
            if follows {
                c.cpu.clock.follow(0x10_0000_0000);
            }
            let t0 = c.time();
            c.cpu.clock.time += 0x1234_5678; // time passes
            assert_eq!(c.time(), t0 + 0x1234_5678);
            operand(&mut c, 0x0000_0001_0000_0000);
            c.execute(0x6D, &[0x6D, 0x04, 0x00, 0x00]).unwrap(); // SETTOD 000(B0): years back
            assert_eq!(c.cpu.clock.tod(), 0x0000_0001_0000_0000);
            assert_eq!(c.time(), t0 + 0x1234_5678, "follows {follows}: the date moved, the time did not");
            operand(&mut c, 0xF000_0000_0000_0000);
            c.execute(0x6D, &[0x6D, 0x04, 0x00, 0x00]).unwrap(); // and forward
            c.cpu.clock.time += 4096;
            assert_eq!(c.cpu.clock.tod(), 0xF000_0000_0000_1000);
            assert_eq!(c.time(), t0 + 0x1234_5678 + 4096, "follows {follows}");
        }
    }

    /// A look a bus unit asks for by the machine's time comes at the step the instruction
    /// clock reaches that time at, and never at a step already retired.
    #[test]
    fn a_look_by_time_comes_at_the_step_the_clock_reaches_it() {
        use crate::system::BusIo;
        let mut c = sys(0x5000_0000_0000);
        c.cpu.steps = 700;
        c.cpu.clock.synced = 700;
        let now = c.time();
        c.look_at_time(now + 2_000 * crate::system::TOD_US);
        assert_eq!(c.cpu.bus_look, 2_700, "2 ms at a microsecond a step");
        c.look_at_time(now);
        assert_eq!(c.cpu.bus_look, 701, "a time already here: the next step");
        // (the look comes and is used up: each ask below stands alone)
        c.cpu.bus_look = u64::MAX;
        c.cpu.clock.insn = crate::system::InsnClock::at_rate(4_000_000);
        c.look_at_time(now + 2_000 * crate::system::TOD_US);
        assert_eq!(c.cpu.bus_look, 8_700, "at 4 M instructions a second");
    }

    /// The bus's units share one look: the earliest asked stands, by step or by time, and a
    /// later ask does not postpone it; once it has come, the next ask stands alone.
    #[test]
    fn the_earliest_look_asked_stands_until_it_comes() {
        use crate::system::BusIo;
        let mut c = sys(0x5000_0000_0000);
        c.cpu.steps = 700;
        c.cpu.clock.synced = 700;
        let now = c.time();
        c.look_at(crate::address::Step(5_700));
        c.look_at_time(now + 2_000 * crate::system::TOD_US);
        assert_eq!(c.cpu.bus_look, 2_700, "a unit's 2 ms before another's 5,000 steps");
        c.look_at(crate::address::Step(20_700));
        c.look_at_time(now + 20_000 * crate::system::TOD_US);
        assert_eq!(c.cpu.bus_look, 2_700, "a later ask does not postpone it");
        c.lap_one().unwrap();
        assert_eq!((c.cpu.steps, c.cpu.bus_look), (2_700, u64::MAX), "the wait ran to it, and the bus looked");
        c.look_at(crate::address::Step(9_000));
        assert_eq!(c.cpu.bus_look, 9_000, "the next ask stands alone");
    }

    /// Under the host's reference a look's time, once a wait has set it, does not move later:
    /// not with the naps, not with a unit asking a later look, not with a wake-up that ran a
    /// few instructions while the time of day went on.
    #[test]
    fn a_look_s_time_stays_through_wake_ups_and_later_asks() {
        use crate::system::BusIo;
        let t0 = 0x5000_0000_0000;
        let mut c = sys(t0);
        c.cpu.clock.follow(0x10_0000_0000);
        c.cpu.bus_look = c.cpu.steps + 20_000;
        let due = t0 + 20_000 * crate::system::TOD_US;
        let wait = c.idle_wait();
        assert!(wait.is_none() || wait == Some(due), "{wait:X?}");
        assert_eq!(c.cpu.look_due, Some(due as u128));
        // a timer woke the system 15 ms on; it ran ten instructions and waits again
        c.cpu.clock.host_time(t0 + 15_000 * crate::system::TOD_US);
        c.cpu.steps += 10;
        c.cpu.clock.synced = c.cpu.steps;
        c.look_at(crate::address::Step(c.cpu.steps + 20_000));
        // (the wait may carry the time of day to the deadline itself: then it is reached)
        let wait = c.idle_wait();
        assert!(wait.is_none() || wait == Some(due), "{wait:X?}");
        assert_eq!(c.cpu.look_due, Some(due as u128), "the look comes at its time, not 20 ms after the wake-up");
    }

    /// The wait state with a look the bus asked for, under the host's reference: the wait lasts
    /// until the look's step would come at the instruction rate, the machine's time standing the
    /// lead (1 ms here) past the reference meanwhile; a nap that moves the reference leaves that
    /// deadline where it was, and once the reference is within the lead of it the wait runs to the
    /// look's step -- the time of day is not carried to the far timer past the reference.
    #[test]
    fn a_wait_with_a_bus_look_waits_for_the_look_not_the_timer() {
        let us = crate::system::TOD_US;
        let t0 = 0x5000_0000_0000;
        let mut c = sys(t0);
        c.cpu.clock.follow(1_000 * us);
        c.cpu.clock.clkcmp = Some(t0 as u128 + 60 * 4_096_000_000); // a minute away
        c.cpu.bus_look = c.cpu.steps + 50_000;
        let due = t0 + 50_000 * us;
        assert_eq!(c.idle_wait(), Some(due), "the look's time, 50 ms on");
        assert_eq!(c.cpu.clock.time, t0 + 1_000 * us, "the machine's time stands the lead on");
        c.cpu.clock.host_time(t0 + 20_000 * us); // a nap passed 20 ms
        assert_eq!(c.idle_wait(), Some(due), "the deadline stays");
        assert_eq!(c.cpu.clock.time, t0 + 21_000 * us);
        c.cpu.clock.host_time(due - 1_000 * us);
        assert_eq!(c.idle_wait(), None, "reached: the reference is within the lead of it");
        assert_eq!(c.cpu.clock.time, due);
        let look = c.cpu.bus_look;
        c.lap_one().unwrap();
        assert_eq!(c.cpu.steps, look, "the wait ran to the look's step");
        assert_eq!(c.cpu.bus_look, u64::MAX, "and the bus looked");
        assert!(c.cpu.clock.time < t0 + 4_096_000_000, "the time of day stayed by the reference: {:X}", c.cpu.clock.time);
    }

    /// The lead the instructions took is kept through a wait, not slept off.  A burst of
    /// instructions carries the machine's time to the lead past the reference and holds it
    /// there; a look the bus then asks for 100 µs on is due 100 µs past the lead, and the wait
    /// the machine must sleep is those 100 µs of the reference, whatever the lead.  A look within
    /// the lead is no wait at all.
    #[test]
    fn a_wait_after_a_burst_sleeps_only_past_the_lead() {
        use solstice_processor::ProcessorClock;
        let us = crate::system::TOD_US;
        for lead in [1_000 * us, 10_000 * us] {
            let t0 = 0x5000_0000_0000;
            let mut c = sys(t0);
            c.cpu.clock.follow(lead);
            for _ in 0..20_000 {
                c.cpu.steps += 1; // 20,000 instructions, faster than the reference moves
                c.tick().unwrap();
            }
            let held = c.cpu.clock.time;
            assert!(held > t0 + lead && held <= t0 + lead + crate::system::HostPace::BAND + 20_000, "the burst holds within the lead, the band and a unit a trip: {:X}", held - t0);
            c.cpu.bus_look = c.cpu.steps + 100;
            let due = c.idle_wait().expect("a wait");
            assert_eq!(due, held + 100 * us, "the look's time, 100 µs on");
            let now = c.cpu.clock.time(c.cpu.steps);
            assert_eq!(due - now, 100 * us, "lead {lead:X}: the machine sleeps the look's 100 µs, not the lead");
            c.cpu.clock.host_time(held - lead + 100 * us); // the nap: the reference moved to the lead under the look
            assert_eq!(c.idle_wait(), None, "lead {lead:X}: the look is due");
            assert_eq!(c.cpu.clock.time, due);
            // a look within the lead: due at once
            c.lap_one().unwrap();
            c.cpu.bus_look = c.cpu.steps + 100;
            c.cpu.clock.host_time(c.cpu.clock.time - lead / 2);
            assert_eq!(c.idle_wait(), None, "lead {lead:X}: within the lead, no wait");
        }
    }

    /// With no look and no bus event, a wait's deadline is the timer, as before; following a
    /// reference the machine's time moves the lead past it and the sleep is the rest.  On the
    /// instruction clock (no reference) the wait state does not move the time.
    #[test]
    fn a_wait_for_a_timer_alone_is_bounded_by_the_timer() {
        let us = crate::system::TOD_US;
        let t0 = 0x5000_0000_0000;
        let timer = t0 as u128 + 10_000 * us as u128;
        let mut c = sys(t0);
        c.cpu.clock.it2 = Some(timer);
        assert_eq!(c.idle_wait(), Some(timer as u64), "the instruction clock: the timer");
        assert_eq!(c.cpu.clock.time, t0, "and the time stands");
        c.cpu.clock.follow(1_000 * us);
        assert_eq!(c.idle_wait(), Some(timer as u64), "following the reference: the timer");
        assert_eq!(c.cpu.clock.time, t0 + 1_000 * us, "the time stands the lead on");
    }

    /// A host for the pace's tests: the wall moves `wall` TOD units a step (the engine's speed
    /// against the host's), reported every `every` steps; a nap now and then passes `nap` units
    /// with no step; a report also comes at the step the pace asks for one
    /// (`HostPace::report_due`), as the processor's run asks the machine.  Every trip is checked: the time grows, never below the reference, never
    /// more than the lead, the band and a unit a trip past it.  Returns the notes and the least
    /// time any 1,000 consecutive trips moved.
    fn pace_run(c: &mut SysImpi<NoBus>, speeds: &[(u64, u64)], every: u64, nap_every: u64, nap: u64) -> (crate::system::PaceNotes, u64) {
        use crate::system::HostPace;
        let lead = c.cpu.clock.lead;
        let mut wall = c.cpu.clock.time;
        let mut wall_frac = 0u64; // in 1/1000 units
        let mut since = 0u64;
        let mut window = std::collections::VecDeque::new();
        let mut least = u64::MAX;
        let mut n = 0u64;
        let mut due = c.cpu.clock.pace.report_due(c.cpu.steps);
        for &(steps, wall_milli) in speeds {
            for _ in 0..steps {
                let before = c.cpu.clock.time;
                c.cpu.steps += 1;
                c.tick().unwrap();
                let t = c.cpu.clock.time;
                let h = c.cpu.clock.reference.unwrap();
                assert!(t > before, "the time stood still at step {}", c.cpu.steps);
                since += 1;
                assert!(t >= h && t - h <= lead + HostPace::BAND + HostPace::MAX + since, "lead {:X} at step {}", t - h, c.cpu.steps);
                window.push_back(t);
                if window.len() > 1_000 {
                    least = least.min(t - window.pop_front().unwrap());
                }
                wall_frac += wall_milli;
                wall += wall_frac / 1000;
                wall_frac %= 1000;
                n += 1;
                if n % every == 0 || c.cpu.steps >= due {
                    let was = c.cpu.clock.time;
                    c.cpu.clock.host_time(wall);
                    assert!(c.cpu.clock.time >= was, "a report lowered the time");
                    since = 0;
                    due = c.cpu.clock.pace.report_due(c.cpu.steps);
                }
                if nap_every > 0 && n % nap_every == 0 {
                    let was = c.cpu.clock.time;
                    c.cpu.clock.pace.waited(was + nap);
                    wall += nap;
                    c.cpu.clock.host_time(wall);
                    assert!(c.cpu.clock.time >= was, "a nap lowered the time");
                    assert!(c.cpu.clock.time <= (was + nap).max(wall), "a nap carried the time past its deadline and the reference");
                    since = 0;
                    due = c.cpu.clock.pace.report_due(c.cpu.steps);
                    window.clear();
                }
            }
        }
        let t = c.cpu.clock.time;
        let h = c.cpu.clock.reference.unwrap();
        assert!(t >= h && t.saturating_sub(wall) <= lead + HostPace::BAND + since, "1:1 with the wall: {:X} ahead at the end", t as i64 - wall as i64);
        (c.cpu.clock.pace.notes(), least)
    }

    /// The host pace (`HostPace`): under the reference no trip leaves the machine's time where
    /// it was, and at a steady engine speed, the machine's own reports every 97 to 65,536 steps
    /// and those the pace asks for between, the floor is
    /// never reached after the first interval: any 1,000 trips move the time by at least half
    /// the wall's time for them.  The lead stays within the lead, the band and a unit a trip.
    #[test]
    fn host_pace_never_stands_still_and_tracks_the_wall() {
        let us = crate::system::TOD_US;
        for every in [97, 1_000, 8_192, 65_536] {
            let mut c = sys(0x5000_0000_0000);
            c.cpu.clock.follow(10_000 * us);
            c.cpu.clock.host_time(c.cpu.clock.time);
            // 4.6 M steps a wall second: 890.4 TOD units a step
            let (notes, least) = pace_run(&mut c, &[(3_000_000, 890_435)], every, 0, 0);
            assert!(notes.floor_trips <= 8_192, "every {every}: only the first interval may reach the floor: {notes:?}");
            assert!(least >= 1_000 * (890 / 2), "every {every}: 1,000 trips moved only {least} units");
            let p = c.cpu.clock.pace.per_trip();
            assert!((800..=1_000).contains(&p), "every {every}: the pace is the wall's: {p}");
        }
    }

    /// The engine's speed changing twofold (a loaded host, then a free one) and naps between
    /// bursts: reported every 8,192 steps, no floor after the first interval; every trip moves
    /// the time, and a report or a nap never lowers it.
    #[test]
    fn host_pace_follows_speed_changes_and_naps() {
        let us = crate::system::TOD_US;
        let mut c = sys(0x5000_0000_0000);
        c.cpu.clock.follow(10_000 * us);
        c.cpu.clock.host_time(c.cpu.clock.time);
        let speeds = [(500_000, 890_435), (500_000, 1_780_870), (500_000, 445_217), (500_000, 890_435)];
        let (notes, least) = pace_run(&mut c, &speeds, 8_192, 120_000, 50_000 * us);
        assert!(notes.floor_trips <= 8_192, "{notes:?}");
        assert!(least >= 1_000 * (445 / 2), "1,000 trips moved only {least} units");
    }

    /// A host that stops the emulator for 100 ms in one interval: the report raises the time
    /// (a jump forward, never back); the pace moves at most twofold, and no trip after it stands.
    #[test]
    fn host_pace_after_a_host_stall() {
        let us = crate::system::TOD_US;
        let mut c = sys(0x5000_0000_0000);
        c.cpu.clock.follow(10_000 * us);
        c.cpu.clock.host_time(c.cpu.clock.time);
        pace_run(&mut c, &[(200_000, 890_435)], 8_192, 0, 0);
        let p = c.cpu.clock.pace.per_trip();
        let h = c.cpu.clock.reference.unwrap();
        c.cpu.clock.host_time(h + 100_000 * us); // the stall: the wall moved 100 ms
        for _ in 0..8_192 {
            c.cpu.steps += 1;
            c.tick().unwrap();
        }
        c.cpu.clock.host_time(h + 100_000 * us + 8_192 * 890);
        let q = c.cpu.clock.pace.per_trip();
        assert!(q <= 2 * p && q >= p / 2, "the stall moved the pace {p} -> {q}");
        let (notes, _) = pace_run(&mut c, &[(200_000, 890_435)], 8_192, 0, 0);
        assert!(notes.floor_trips <= 8_192, "{notes:?}");
    }

    /// A system that wakes from a wait starts its work at the pace: the wait carries the time to
    /// the lead past the reference and no further, and the work goes on from there.
    #[test]
    fn a_wake_from_a_wait_runs_at_the_pace() {
        let us = crate::system::TOD_US;
        let t0 = 0x5000_0000_0000;
        let mut c = sys(t0);
        c.cpu.clock.follow(10_000 * us);
        c.cpu.clock.host_time(t0);
        pace_run(&mut c, &[(100_000, 890_435)], 8_192, 0, 0);
        let p = c.cpu.clock.pace.per_trip();
        let h = c.cpu.clock.reference.unwrap();
        c.cpu.clock.time = h; // as after a report that found the time behind
        c.cpu.clock.it2 = Some(h as u128 + 50_000 * us as u128);
        c.cpu.cur = None;
        let due = c.idle_wait().expect("a wait for the timer");
        assert_eq!(c.cpu.clock.time, h + 10_000 * us, "carried to the lead");
        c.cpu.clock.host_time(due - 10_000 * us); // the nap
        assert_eq!(c.idle_wait(), None, "the timer is due");
        c.cpu.clock.it2 = None; // (taken: this machine has no CAT to signal)
        let before = c.cpu.clock.time;
        c.cpu.steps += 1;
        c.tick().unwrap();
        assert_eq!(c.cpu.clock.time - before, p, "the first trip after the wake runs at the pace");
        assert_eq!(c.cpu.clock.pace.per_trip(), p, "the nap's interval kept the pace");
    }

    /// A wait taken with the time past the lead (the work led the reference by more than the
    /// lead): the wait state carries the time no further than the lead past the reference, so
    /// the time stands until the reference is within the lead of it and then moves with the
    /// reference to the deadline -- the wait ends when the reference reaches the deadline less
    /// the lead, as any wait does (section 21's rule), never later and never before its
    /// deadline in machine time.  A report after the deadline carries no further, and a trip
    /// ends the carrying.
    #[test]
    fn a_wait_from_past_the_lead_ends_when_the_reference_is_within_the_lead() {
        let us = crate::system::TOD_US;
        let lead = 10_000 * us;
        let mut c = sys(0x5000_0000_0000);
        c.cpu.clock.follow(lead);
        c.cpu.clock.host_time(c.cpu.clock.time);
        pace_run(&mut c, &[(100_000, 890_435)], 8_192, 0, 0);
        let h = c.cpu.clock.reference.unwrap();
        while c.cpu.clock.time < h + 14_000 * us {
            c.cpu.steps += 1;
            c.tick().unwrap();
        }
        let mut wall = h + 1;
        c.cpu.clock.host_time(wall); // a report just before the wait
        let t = c.cpu.clock.time;
        c.cpu.cur = None;
        c.cpu.clock.it2 = Some(t as u128 + 1_000 * us as u128);
        let mut naps = 0;
        while let Some(due) = c.idle_wait() {
            assert_eq!(due, t + 1_000 * us);
            assert!(c.cpu.clock.time >= t, "never lowered");
            assert!(c.cpu.clock.time <= t.max(wall + lead), "carried past the lead");
            wall += 1_000 * us; // the machine naps the 1 ms it is asked
            c.cpu.clock.host_time(wall);
            naps += 1;
            assert!(naps < 100);
        }
        let due = t + 1_000 * us;
        assert_eq!(c.cpu.clock.time, due, "the wait reaches its deadline");
        assert!(wall + lead >= due && wall + lead < due + 1_000 * us, "it ended once the reference was within the lead of it");
        c.cpu.clock.host_time(wall + 2_000 * us); // a report later in the wait state
        assert_eq!(c.cpu.clock.time, due, "carried no further than the deadline");
        c.cpu.clock.it2 = None; // (taken: this machine has no CAT to signal)
        let before = c.cpu.clock.time;
        c.cpu.steps += 1;
        c.tick().unwrap(); // a trip: it charges its own time, and ends the carrying
        let after = c.cpu.clock.time;
        assert!(after > before);
        c.cpu.clock.host_time(wall + 3_000 * us);
        assert_eq!(c.cpu.clock.time, after, "after a trip only the reference raises it");
    }

    /// Wait-state trips (advances to bus events) inside a served wait charge their own time, and
    /// the reports between them carry none on top: a long wait for a far timer, broken by bus
    /// events every 200 trips' worth of wall, keeps the lead within the lead and the band and
    /// moves the time no faster than the wall.
    #[test]
    fn trips_in_a_wait_are_not_carried_twice() {
        let us = crate::system::TOD_US;
        let (lead, band) = (10_000 * us, crate::system::HostPace::BAND);
        let mut c = sys(0x5000_0000_0000);
        c.cpu.clock.follow(lead);
        c.cpu.clock.host_time(c.cpu.clock.time);
        pace_run(&mut c, &[(50_000, 890_435)], 8_192, 0, 0);
        let mut wall = c.cpu.clock.reference.unwrap();
        c.cpu.clock.host_time(wall);
        let (t0, w0) = (c.cpu.clock.time, wall);
        for _ in 0..2_000 {
            c.cpu.clock.pace.waited(t0 + 60 * 4_096_000_000); // a timer a minute away
            wall += 200 * 890; // a nap the bus cuts short
            c.cpu.clock.host_time(wall);
            for _ in 0..200 {
                c.cpu.steps += 1;
                c.tick().unwrap(); // the wait state's advances to bus events
            }
            wall += 200 * 890;
            c.cpu.clock.host_time(wall);
            let t = c.cpu.clock.time;
            assert!(t <= wall + lead + band, "leads the wall by {:X}", t - wall);
        }
        let t = c.cpu.clock.time;
        assert!(t - t0 <= (wall - w0) + lead + band, "the time ran {:X} past the wall's {:X}", t - t0, wall - w0);
    }

    /// The wait state's carry, against the wall: work runs into the band at the pace, some of it
    /// unreported (the wall moved since the last report), then a wait for a deadline the machine
    /// naps toward in pieces.  The wait ends (`idle_wait` answers no more wait) never before its
    /// deadline in machine time nor before the wall reaches the deadline less the lead and the
    /// band; across the wait the time moves by no more than the wall did (the unreported part
    /// included) plus what `idle_wait`'s own carry raised it to the lead -- no wall interval is
    /// counted twice -- and it never leads the wall by more than the lead and the band.
    #[test]
    fn a_wait_never_ends_early_and_counts_the_wall_once() {
        let us = crate::system::TOD_US;
        let (lead, band) = (10_000 * us, crate::system::HostPace::BAND);
        for (k, (work, stale, wait, piece)) in [
            (20_000u64, 0u64, 3_000 * us, 500 * us),
            (40_000, 2_000 * us, 1_000 * us, 300 * us),
            (2_000, 1_500 * us, 30_000 * us, 7_000 * us),
            (60_000, 0, 50 * us, 1_000 * us),
            (500, 3_000 * us, 20_000 * us, 20_000 * us),
        ]
        .into_iter()
        .enumerate()
        {
            let mut c = sys(0x5000_0000_0000);
            c.cpu.clock.follow(lead);
            c.cpu.clock.host_time(c.cpu.clock.time);
            pace_run(&mut c, &[(50_000, 890_435)], 8_192, 0, 0);
            let mut wall = c.cpu.clock.reference.unwrap();
            for _ in 0..work {
                c.cpu.steps += 1;
                c.tick().unwrap();
            }
            wall += work * 890; // the wall moved with the work...
            c.cpu.clock.host_time(wall - stale); // ...the last report saw all but `stale` of it
            let t0 = c.cpu.clock.time;
            assert!(t0 <= wall + lead + band, "case {k}: the work led the wall by {:X}", t0 - wall);
            c.cpu.cur = None;
            c.cpu.clock.it2 = Some(t0 as u128 + wait as u128);
            let raised = c.cpu.clock.reference.unwrap() + lead; // idle_wait's own carry, at most
            let w0 = wall;
            let mut naps = 0;
            while let Some(due) = c.idle_wait() {
                assert_eq!(due, t0 + wait, "case {k}");
                wall += piece.min(due - c.cpu.clock.time); // the nap the machine takes
                c.cpu.clock.host_time(wall);
                let t = c.cpu.clock.time;
                assert!(t <= due, "case {k}: carried past the deadline");
                assert!(t <= wall + lead + band, "case {k}: leads the wall by {:X}", t - wall);
                assert!(t - t0 <= (wall - w0) + stale + raised.saturating_sub(t0), "case {k}: a wall interval counted twice");
                naps += 1;
                assert!(naps < 10_000, "case {k}: the wait never ended");
            }
            let t = c.cpu.clock.time;
            assert!(t >= t0 + wait, "case {k}: the wait ended before its deadline");
            assert!(wall + lead + band >= t0 + wait, "case {k}: the wait ended {:X} before the wall's deadline less the bound", t0 + wait - wall - lead - band);
        }
    }

    /// The timers are compared with the machine's time at every trip (`fire_timers`), so a
    /// timer past the lead is reached by the trips themselves -- at its time, not before, and
    /// without waiting for the next report, where the time once stood still.
    #[test]
    fn a_timer_past_the_lead_is_reached_without_a_report() {
        let us = crate::system::TOD_US;
        let mut c = sys(0x5000_0000_0000);
        c.cpu.clock.follow(10_000 * us);
        c.cpu.clock.host_time(c.cpu.clock.time);
        pace_run(&mut c, &[(100_000, 890_435)], 8_192, 0, 0);
        let h = c.cpu.clock.reference.unwrap();
        while c.cpu.clock.time < h + 10_000 * us {
            c.cpu.steps += 1;
            c.tick().unwrap();
        }
        let p = c.cpu.clock.pace.per_trip();
        let at = c.cpu.clock.time + 1_000 * us; // 1 ms on, past the lead
        let mut trips = 0;
        while c.cpu.clock.time < at {
            c.cpu.steps += 1;
            c.tick().unwrap();
            trips += 1;
        }
        assert_eq!(trips, (1_000 * us + p - 1) / p, "reached at the pace {p}");
        assert_eq!(c.cpu.clock.reference, Some(h), "with no report");
    }

    /// The instruction clock (no reference) never consults the pace: every trip is the
    /// instruction clock's own advance, exactly as before.
    #[test]
    fn the_instruction_clock_ignores_the_pace() {
        let t0 = 0x5000_0000_0000;
        let mut c = sys(t0);
        c.cpu.clock.insn = crate::system::InsnClock::at_rate(3_000_000);
        let mut model = crate::system::InsnClock::at_rate(3_000_000);
        let mut want = t0;
        for _ in 0..100_000 {
            c.cpu.steps += 1;
            c.tick().unwrap();
            want += model.advance();
            assert_eq!(c.cpu.clock.time, want);
        }
        c.cpu.clock.host_time(t0 + (1 << 40)); // a report with no reference moves nothing
        assert_eq!(c.cpu.clock.time, want);
        assert_eq!(c.cpu.clock.pace, crate::system::HostPace::default(), "the pace untouched");
    }
}
