//! The clock: the machine's time model, declared once to the processor.
//!
//! The processor keeps every clock; the host holds no copy of any of them, and reads them from
//! the machine when it wants them.
//!
//! * **The time base** -- retired instructions divided by the declared divisor, plus the ticks
//!   the machine added (an honoured idle request, the host clock, the epoch mirror).
//! * **The time of day** (SPR 1022) -- a base plus the time base scaled to [`TOD_HZ`] units per
//!   simulated second: units of 2^-12 microseconds since [`TOD_EPOCH`], delivered in whole
//!   quanta of [`TOD_QUANTUM`] (bits 12-14 of every reading are clear).
//! * **The decrementer** -- counting retired instructions or time-base ticks, with the
//!   architecture's edge rule or level-sensitive; and **the interval timer** (SPR 1021).
//! * **The idle request** -- answered by a jump of the time base on the step clock, or a host
//!   wait under the host clock, each bounded; the host clock drives the time base at wall rate.
//! * **The epoch mirror** -- the guest's own time-of-day epoch, polled, and its growth moved
//!   into the time base.
//! * **The fast-forwarder refusal** -- the guest's timer fast-forwarder turned away at its
//!   entry, as its own gate turns it away on a machine whose timers only expire when the time
//!   base reaches them.
//!
//! [`ClockDeclaration`] is the policy; [`declare`] declares the time model to the processor and
//! [`declare_policy`] the idle and host-clock policy.

use solstice_machine_ppcas::PowerPcMachine;
use std::fmt;

use solstice_machine_ppcas::machine::Machine;
use solstice_machine::ClockPolicy;
pub use solstice_machine_ppcas::IdleRecognition;

use crate::sys::Civil;

/// Time-of-day units per simulated second: one unit is 2^-12 microseconds.
pub const TOD_HZ: u64 = 4096 * 1_000_000;
/// The low bits every time-of-day reading clears.
pub const TOD_QUANTUM: u64 = 0x8000;
/// Unit zero of the time of day, UTC.
pub const TOD_EPOCH: Moment =
    Moment { civil: Civil { year: 1928, month: 8, day: 23, hour: 12, minute: 3, second: 6 }, micro: 314_752 };
/// A bound that is never reached.
pub const NEVER: u64 = 1 << 62;

/// A date and time to the microsecond, with no zone of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moment {
    pub civil: Civil,
    pub micro: u32,
}

impl Moment {
    /// Microseconds since the Unix epoch, the moment taken as UTC.
    fn micros(&self) -> i128 {
        self.civil.secs() as i128 * 1_000_000 + self.micro as i128
    }

    fn from_micros(us: i128) -> Moment {
        Moment { civil: Civil::at(us.div_euclid(1_000_000) as i64, 0), micro: us.rem_euclid(1_000_000) as u32 }
    }

    /// ISO 8601 with `sep` between the date and the time; the microseconds only when there
    /// are any.
    pub fn iso(&self, sep: char) -> String {
        let s = self.civil.iso().replace('T', &sep.to_string());
        if self.micro == 0 {
            s
        } else {
            format!("{s}.{:06}", self.micro)
        }
    }
}

/// A moment -> time-of-day units since [`TOD_EPOCH`] (before it, negative).
pub fn tod_units(t: Moment) -> i128 {
    (t.micros() - TOD_EPOCH.micros()) * (TOD_HZ / 1_000_000) as i128
}

/// The inverse of [`tod_units`].
pub fn tod_moment(units: i128) -> Moment {
    Moment::from_micros(TOD_EPOCH.micros() + units.div_euclid((TOD_HZ / 1_000_000) as i128))
}

/// A doubleword as a signed integer.
pub fn signed64(v: u64) -> i64 {
    v as i64
}

/// The processor cannot keep the declared time model, or the declaration is not one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockError(pub String);

impl fmt::Display for ClockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ClockError {}

/// `text` as a date and time in one of the forms a pinned start takes: `Y-M-DTH:M:S`,
/// `Y-M-D H:M:S`, `Y-M-DTH:M`, `Y-M-D`.
fn pinned(text: &str) -> Option<Civil> {
    let number = |s: &str, max: usize| -> Option<u32> {
        (!s.is_empty() && s.len() <= max && s.bytes().all(|c| c.is_ascii_digit())).then(|| s.parse().ok())?
    };
    let (date, time) = match text.find(['T', ' ']) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    };
    let mut d = date.split('-');
    let (year, month, day) = (d.next()?, d.next()?, d.next()?);
    if d.next().is_some() || year.len() != 4 {
        return None;
    }
    let mut c = Civil { year: number(year, 4)? as i64, month: number(month, 2)?, day: number(day, 2)?, hour: 0, minute: 0, second: 0 };
    if let Some(time) = time {
        let mut t = time.split(':');
        c.hour = number(t.next()?, 2)?;
        c.minute = number(t.next()?, 2)?;
        if let Some(second) = t.next() {
            c.second = number(second, 2)?;
        }
        if t.next().is_some() {
            return None;
        }
    }
    c.valid().then_some(c)
}

/// Where the time of day starts, from the chassis's `clock.tod_start`: (units, why), the units
/// quantised to [`TOD_QUANTUM`].  `host` is the host's clock when the machine is built (`now`,
/// the host's local time), `0x...` raw units (`0x0` is zero), an ISO date and time a pinned
/// start.
pub fn tod_start(spec: &str, now: Moment) -> Result<(u64, String), ClockError> {
    let quantised = |units: i128| (units as u64) & !(TOD_QUANTUM - 1);
    let s = spec.trim();
    let low = s.to_lowercase();
    if low == "host" {
        return Ok((quantised(tod_units(now)), "the host's clock at machine build".to_string()));
    }
    if let Some(hex) = low.strip_prefix("0x") {
        return match u64::from_str_radix(hex, 16) {
            Ok(units) => Ok((units & !(TOD_QUANTUM - 1), "a raw time-of-day value".to_string())),
            Err(_) => Err(ClockError(format!("tod_start '{spec}': {s} is not hexadecimal time-of-day units"))),
        };
    }
    match pinned(s) {
        Some(civil) => Ok((quantised(tod_units(Moment { civil, micro: 0 })), format!("pinned to {s}"))),
        None => Err(ClockError(format!(
            "tod_start '{spec}': want host, an ISO date and time or 0x units"
        ))),
    }
}

/// The host's local date and time, now.
pub fn host_now() -> Moment {
    let now = crate::sys::now();
    Moment { civil: Civil::local(now.floor() as i64), micro: ((now - now.floor()) * 1e6) as u32 }
}

/// How this machine keeps time.
#[derive(Clone, Debug, PartialEq)]
pub struct ClockDeclaration {
    /// Time-base ticks per simulated second.
    pub rate: u64,
    /// How fast the processor may run against the wall.
    pub pacing: Pacing,
    /// Whether the processor recognises the hardware environment's idle loop
    /// (`solstice_cpu_ppcas::idle`), served as the idle request is.
    pub idle_recognition: IdleRecognition,
    /// The time of day at the first instruction, quantised.
    pub tod_base: u64,
    /// Retired instructions per time-base tick.
    pub divisor: u64,
    /// The decrementer counts ticks, not instructions.
    pub decrementer_on_time_base: bool,
    /// A delivery cancels the request until the next write.
    pub decrementer_edge: bool,
    /// The time base follows the host's wall clock.
    pub host_clock: bool,
    /// An idle request jumps the time base to its deadline.
    pub idle_jump: bool,
    /// The largest jump honoured, in ticks.
    pub idle_jump_max: u64,
    /// A jump stops at the deadline the bus owes.
    pub idle_jump_bus_cap: bool,
    /// Jumps handed to the narrator in full.
    pub idle_jumps_narrated: u64,
    /// Under the host clock, an idle request waits.
    pub idle_wait: bool,
    /// The longest one wait, in host seconds.
    pub idle_wait_max: f64,
    /// Poll the guest's epoch and move its growth.
    pub epoch_mirror: bool,
    /// Poll it and move nothing.
    pub epoch_observe: bool,
    /// Where the guest keeps its epoch (effective).
    pub epoch_address: u64,
    /// Moves handed to the narrator in full.
    pub epoch_moves_narrated: u64,
    /// An idle guest receives the completion it is owed.
    pub bus_complete_on_idle: bool,
    /// The guest's timer fast-forwarder returns at entry.
    pub refuse_fast_forward: bool,
}

/// How fast the processor may run against the wall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pacing {
    /// As fast as the host runs it (the instruction clock: a run that reproduces instruction
    /// for instruction has no wall to keep to).
    Unpaced,
    /// No faster than the declared rate (the host clock, in both environments): the time base
    /// -- instructions at `rate x divisor` a second plus the ticks idle added -- never ahead of
    /// the wall since the IPL's first lap.  When it gets ahead, the run loop sleeps the excess
    /// between laps of at most [`Pacing::LAP`] instructions.  Pacing on the time base, not the
    /// instruction count alone, is what holds: idle adds ticks without instructions, so a count
    /// that is behind the wall after an idle stretch says nothing about the guest's clock, and
    /// work done above the rate would run the guest's clock ahead of the host's.  It never
    /// speeds a run up (the host clock raises the time base to the wall when the host is slow)
    /// and the step clock keeps its meaning.
    DeclaredRate,
}

impl Pacing {
    /// The longest lap under [`Pacing::DeclaredRate`]: 1/200 s at 51.2 M instructions a second.
    pub const LAP: crate::run::Step = crate::run::Step(256_000);
    /// How far the time base may get ahead of the wall before the run loop sleeps, in seconds.
    pub const SLACK: f64 = 0.0005;
    /// The longest one sleep between laps, in seconds.  A longer lead (the wall stepped back) is
    /// slept off in naps of this, the control requests served between them.
    pub const MAX_NAP: f64 = 0.25;

    pub fn describe(self) -> &'static str {
        match self {
            Pacing::Unpaced => "unpaced (as fast as the host runs it)",
            Pacing::DeclaredRate => "paced to the declared rate (the time base never ahead of the wall)",
        }
    }
}

/// Where [`Pacing::DeclaredRate`] measures from: the wall ([`solstice_machine::sched::host_now`])
/// and the time base at the run's start.  The pacing reads the clock the host clock raises the
/// time base to, so a step of it cannot set the two apart: a forward step leaves the time base
/// behind the wall (no sleep) until the host clock's next tick raises it, and a backward step
/// holds the run until the wall is back where it stood (the time base never goes back).
#[derive(Clone, Copy, Debug)]
pub struct PacedFrom {
    /// Host seconds at the start.
    pub host: f64,
    pub steps: crate::run::Step,
    pub time_base: u64,
}

impl PacedFrom {
    /// From now, with `steps` retired and the time base at `time_base`.
    pub fn now(steps: crate::run::Step, time_base: u64) -> PacedFrom {
        PacedFrom { host: solstice_machine::sched::host_now(), steps, time_base }
    }

    /// Seconds of the wall since the start, at host time `now`.
    pub fn wall(&self, now: f64) -> f64 {
        now - self.host
    }

    /// Seconds the time base (at `time_base`, `ticks_per_second`) has advanced since the start.
    pub fn advanced(&self, time_base: u64, ticks_per_second: f64) -> f64 {
        time_base.wrapping_sub(self.time_base) as f64 / ticks_per_second
    }

    /// How far the guest's clock is ahead of the wall at host time `now`, in seconds: the time
    /// base's advance less the wall's.
    pub fn ahead(&self, now: f64, time_base: u64, ticks_per_second: f64) -> f64 {
        self.advanced(time_base, ticks_per_second) - self.wall(now)
    }
}

impl ClockDeclaration {
    /// A declaration of `rate` ticks a second with every policy at its default.
    pub fn at_rate(rate: u64) -> ClockDeclaration {
        ClockDeclaration {
            rate,
            pacing: Pacing::Unpaced,
            idle_recognition: IdleRecognition::Off,
            tod_base: 0,
            divisor: 1,
            decrementer_on_time_base: false,
            decrementer_edge: false,
            host_clock: false,
            idle_jump: false,
            idle_jump_max: 1 << 34,
            idle_jump_bus_cap: false,
            idle_jumps_narrated: 64,
            idle_wait: false,
            idle_wait_max: 0.02,
            epoch_mirror: false,
            epoch_observe: false,
            epoch_address: 0,
            epoch_moves_narrated: 64,
            bus_complete_on_idle: false,
            refuse_fast_forward: false,
        }
    }

    /// Time-of-day units per time-base tick.
    pub fn units_per_tick(&self) -> u64 {
        TOD_HZ / self.rate.max(1)
    }
}

/// Declare the time model to the processor: the time-of-day base, the interval timer's
/// registers, the decrementer's rule and count, the rate and the divisor.
pub fn declare(decl: &ClockDeclaration, machine: &mut Machine) -> Result<(), ClockError> {
    if decl.rate == 0 || TOD_HZ % decl.rate != 0 {
        return Err(ClockError(format!(
            "the rate {} does not divide {TOD_HZ} time-of-day units per second",
            decl.rate
        )));
    }
    if decl.divisor < 1 {
        return Err(ClockError(format!("the divisor {} is below one instruction per tick", decl.divisor)));
    }
    machine.set_tod_base(decl.tod_base);
    // the interval timer starts disarmed
    machine.mirror_sit_value(0);
    machine.mirror_sit_armed_tod(0);
    machine.set_dec_edge(decl.decrementer_edge);
    if decl.decrementer_on_time_base {
        machine.configure_clock(Some(true), None);
    }
    machine.configure_clock(None, Some(decl.units_per_tick()));
    if decl.divisor != 1 {
        machine.set_tb_div(decl.divisor);
    }
    Ok(())
}

/// Declare the idle request's service, the host clock and the epoch mirror.
pub fn declare_policy(decl: &ClockDeclaration, machine: &mut Machine) {
    machine.declare_clock_policy(ClockPolicy {
        rate: decl.rate,
        host_clock: decl.host_clock,
        idle_skip: decl.idle_jump,
        idle_skip_max: decl.idle_jump_max,
        idle_wait: decl.idle_wait,
        idle_wait_max: decl.idle_wait_max,
        idle_skip_bus_cap: decl.idle_jump_bus_cap,
        jump_log: decl.idle_jumps_narrated,
    });
    machine.declare_idle_recognition(decl.idle_recognition);
    machine.declare_epoch_mirror(decl.epoch_mirror, decl.epoch_observe, decl.epoch_address, decl.epoch_moves_narrated);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a paced run did: the guest's seconds of work, its time base's advance and the
    /// wall's, the most the guest got ahead after the step, and the longest sleep.
    struct PacedRun {
        work: f64,
        advanced: f64,
        wall: f64,
        most_ahead: f64,
        longest_nap: f64,
    }

    /// A paced run of `real_end` real seconds against a wall that steps by `step` seconds at
    /// `at`: the host runs a lap of 5 ms of guest work in 1 ms, the host clock ticks on the
    /// wall after each lap, and the pacing sleeps before it, measuring the wall, or the real
    /// (monotonic) seconds when `pace_on_real`.
    fn paced_run(step: f64, at: f64, real_end: f64, pace_on_real: bool) -> PacedRun {
        const RATE: u64 = 1_000_000;
        let wall_at = |real: f64| 1.0e9 + real + if real >= at { step } else { 0.0 };
        let (mut real, mut worked, mut skip) = (0.0, 0u64, 0u64);
        let mut host = solstice_machine::sched::HostClock::default();
        assert_eq!(host.tick(wall_at(real), RATE, worked, skip), None, "the first tick anchors");
        let paced = PacedFrom { host: wall_at(real), steps: crate::run::Step(0), time_base: 0 };
        let mut run = PacedRun { work: 0.0, advanced: 0.0, wall: 0.0, most_ahead: 0.0, longest_nap: 0.0 };
        while real < real_end {
            let now = if pace_on_real { paced.host + real } else { wall_at(real) };
            let ahead = paced.ahead(now, worked + skip, RATE as f64);
            if real > at {
                run.most_ahead = run.most_ahead.max(ahead);
            }
            if ahead > Pacing::SLACK {
                let nap = ahead.min(Pacing::MAX_NAP);
                run.longest_nap = run.longest_nap.max(nap);
                real += nap;
            }
            let before = worked + skip;
            worked += RATE / 200;
            real += 0.001;
            if let Some(to) = host.tick(wall_at(real), RATE, worked, skip) {
                skip = to;
            }
            assert!(worked + skip >= before, "the time base never goes back");
        }
        run.work = worked as f64 / RATE as f64;
        run.advanced = paced.advanced(worked + skip, RATE as f64);
        run.wall = paced.wall(wall_at(real));
        run
    }

    /// A forward step of the wall (NTP) is taken by the guest in one bump of the host clock and
    /// costs the pacing nothing: the run goes on at the rate, on the wall's time.  Paced on a
    /// clock other than the host clock's, the same step keeps the time base ahead of the pacing
    /// for good and the run crawls.
    #[test]
    fn a_forward_step_of_the_wall_moves_the_guest_and_never_holds_the_run() {
        let run = paced_run(3.0, 5.0, 20.0, false);
        assert!((run.advanced - run.wall).abs() < 0.01, "the guest on the wall: {} s against {} s", run.advanced, run.wall);
        assert!((run.wall - 23.0).abs() < 0.01, "the step is the guest's too: {} s", run.wall);
        assert!(run.work > 19.9, "the run kept the rate: {} s of work in 20 s", run.work);
        assert!(run.most_ahead < 0.01, "never held after the step: {} s ahead", run.most_ahead);

        let apart = paced_run(3.0, 5.0, 20.0, true);
        assert!(apart.work < 10.0, "paced on another clock the run crawls: {} s of work in 20 s", apart.work);
    }

    /// A backward step holds the run in naps of at most [`Pacing::MAX_NAP`] until the wall is
    /// back where it stood; the guest is never more than the step ahead, and ends on the wall.
    #[test]
    fn a_backward_step_of_the_wall_holds_the_run_until_the_wall_catches_up() {
        let run = paced_run(-2.0, 5.0, 20.0, false);
        assert!(run.longest_nap <= Pacing::MAX_NAP, "{}", run.longest_nap);
        assert!(run.most_ahead <= 2.0 + 0.01, "{} s ahead", run.most_ahead);
        assert!((run.advanced - run.wall).abs() < 0.01, "back on the wall: {} s against {} s", run.advanced, run.wall);
        assert!((run.wall - 18.0).abs() < 0.01, "{}", run.wall);
    }

    fn moment(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32, micro: u32) -> Moment {
        Moment { civil: Civil { year, month, day, hour, minute, second }, micro }
    }

    #[test]
    fn a_moment_is_units_since_the_epoch_and_back() {
        for (t, units, text) in [
            (TOD_EPOCH, 0i128, "1928-08-23 12:03:06.314752"),
            (moment(2026, 9, 27, 16, 3, 7, 250_000), 12_679_741_443_830_775_808, "2026-09-27 16:03:07.250000"),
            (moment(2000, 2, 29, 0, 0, 0, 0), 9_244_251_806_454_775_808, "2000-02-29 00:00:00"),
            (moment(1900, 1, 1, 0, 0, 0, 0), -3_702_267_028_745_224_192, "1900-01-01 00:00:00"),
            (moment(2071, 1, 1, 0, 0, 0, 999_999), 18_400_915_516_150_771_712, "2071-01-01 00:00:00.999999"),
        ] {
            assert_eq!(tod_units(t), units, "{text}");
            assert_eq!(tod_moment(units), t);
            assert_eq!(t.iso(' '), text);
        }
        assert_eq!(tod_units(moment(1900, 1, 1, 0, 0, 0, 0)) as u64, 0xcc9e_e7c0_b800_0000);
        assert_eq!(signed64(0xcc9e_e7c0_b800_0000), -3_702_267_028_745_224_192);
        assert_eq!(moment(2026, 9, 27, 16, 3, 7, 0).iso('T'), "2026-09-27T16:03:07");
    }

    #[test]
    fn the_time_of_day_starts_where_the_chassis_says() {
        let now = moment(2026, 9, 27, 16, 3, 7, 250_000);
        let start = |spec: &str| tod_start(spec, now);
        assert_eq!(start("0x0"), Ok((0, "a raw time-of-day value".to_string())));
        assert_eq!(start(" Host "), Ok((12_679_741_443_830_775_808, "the host's clock at machine build".to_string())));
        assert_eq!(start("0x1234567890abcdef"), Ok((1_311_768_467_294_879_744, "a raw time-of-day value".to_string())));
        for (spec, units) in [
            ("2026-09-27T16:03:07", 12_679_741_442_806_775_808u64),
            ("2026-09-27 16:03:07", 12_679_741_442_806_775_808),
            ("2026-09-27T16:03", 12_679_741_414_134_775_808),
            ("2026-09-27", 12_679_504_747_254_775_808),
            ("2026-9-7", 12_672_426_859_254_775_808),
        ] {
            assert_eq!(start(spec), Ok((units, format!("pinned to {spec}"))), "{spec}");
            assert_eq!(units & (TOD_QUANTUM - 1), 0);
        }
        for bad in ["", "boot", "0", "zero", "2026-02-30", "soon", "2026-09-27T16", "2026-09-27T16:03:07.5", "26-09-27", "2026-09-27T25:00"] {
            assert_eq!(
                start(bad).unwrap_err().0,
                format!("tod_start '{bad}': want host, an ISO date and time or 0x units")
            );
        }
        assert!(start("0xzz").unwrap_err().0.contains("is not hexadecimal"));
    }

    #[test]
    fn the_time_model_is_declared_to_the_processor() {
        let mut m = Machine::new(1 << 20);
        let mut decl = ClockDeclaration::at_rate(51_200_000);
        decl.tod_base = 0x1234_5678_9abc_8000;
        decl.decrementer_edge = true;
        decl.decrementer_on_time_base = true;
        decl.divisor = 4;
        assert_eq!(decl.units_per_tick(), 80);
        declare(&decl, &mut m).unwrap();
        declare_policy(&decl, &mut m);
        assert_eq!(m.tod_base(), 0x1234_5678_9abc_8000);
        assert_eq!(m.tb_div(), 4);
        assert_eq!(m.tod() & !(TOD_QUANTUM - 1), 0x1234_5678_9abc_8000, "no instruction has run");
        assert_eq!(m.sit_peek(), 0x7FFF_FFFF_FFFF_8000, "the interval timer starts disarmed");

        let mut odd = ClockDeclaration::at_rate(3_000_000_007);
        assert_eq!(
            declare(&odd, &mut m).unwrap_err().0,
            "the rate 3000000007 does not divide 4096000000 time-of-day units per second"
        );
        odd.rate = 51_200_000;
        odd.divisor = 0;
        assert_eq!(declare(&odd, &mut m).unwrap_err().0, "the divisor 0 is below one instruction per tick");
    }
}
