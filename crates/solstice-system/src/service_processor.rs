//! The service processor's behaviour: its battery clock and the power-off it performs.  (Its
//! wire -- the CE messages, their acknowledgements, the DMA to it -- is the `solstice-sp`
//! crate's; the guest reaches it through the interface the environment answers at the sites
//! the placed image declares, `solstice_environment::interface`.)
//!
//! * **The battery clock.**  A real service processor keeps its own battery-backed clock.  This
//!   one is a base plus `tod_offset`, the offset the guest's last time-of-day write
//!   established.  The base is the host's wall clock, and the offset is kept from one IPL to
//!   the next and through standby (`vm::Chassis::battery_offset`) -- unless the declaration pins
//!   the time of day, the user's override: the base is then the machine's own time of day, so
//!   the two clocks are one function of one quantity, and each IPL starts from the pin.
//!   Without `ticks` the clock answers the instant the machine was built.  The time-of-day message payload is seven BCD fields in two
//!   words ([`tod_fields_from_words`]).  The device answers from the clock as it stood when it
//!   was last handed it, so [`Battery`] is asked before every time-of-day message, on either of
//!   the two ways a message reaches the device -- the simulator environment's interface, or the
//!   service processor's unit on the bus -- and hands the device the clock as it stands at that
//!   instant: an IPL anchors the guest's clock on what the read answers.
//! * **The auxiliary byte** of the time-of-day record, which the guest writes and never reads:
//!   `aux` declares what a read answers there -- "" zero, "guest" what the guest last wrote (1
//!   before any write), or a number.
//! * **Power.**  The power-off message removes power: nothing runs after it.  An IPL request
//!   cycles the processor's power and starts the next IPL of the same run
//!   (`Ipl::next_ipl`); the service processor, the displays' listeners and the front panel
//!   stay powered across it.

use std::sync::{Arc, Mutex, MutexGuard};

use solstice_machine_ppcas::machine::{BatteryClock, BatteryClockHandle};
use solstice_sp::ClockFields;

use crate::clock::{host_now, tod_moment, tod_units, Moment};
use crate::run::Step;
use crate::sys::Civil;

pub use solstice_environment::interface::clock_text;

/// A date and time as the service processor's clock carries it: the six civil fields.
pub type Fields = ClockFields;

/// One BCD byte -> its decimal value.
fn bcd(v: u32) -> u32 {
    ((v >> 4) & 0xF) * 10 + (v & 0xF)
}

/// The two payload words of a time-of-day message -> its fields.  The byte at `w8` bits 16-23
/// is the auxiliary byte and is not a field.
pub fn tod_fields_from_words(w4: u32, w8: u32) -> Fields {
    Fields {
        year: bcd((w4 >> 24) & 0xFF) * 100 + bcd((w4 >> 16) & 0xFF), // 4 BCD digits
        month: bcd(w8 & 0xFF),
        day: bcd((w8 >> 8) & 0xFF),
        hour: bcd((w8 >> 24) & 0xFF),
        minute: bcd(w4 & 0xFF),
        second: bcd((w4 >> 8) & 0xFF),
    }
}

/// One second, in time-of-day units.
const TOD_SECOND: i128 = crate::clock::TOD_HZ as i128;

/// The fields of a moment.
pub fn fields(t: Moment) -> Fields {
    let c = t.civil;
    Fields { year: c.year as u32, month: c.month, day: c.day, hour: c.hour, minute: c.minute, second: c.second }
}

/// The service processor's behaviour, one per machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceProcessor {
    /// The battery clock advances with the machine.
    pub ticks: bool,
    /// What a time-of-day read answers in the auxiliary byte: "", "guest", or a number.
    pub aux: String,
    /// The battery clock minus the machine's time of day, in units.
    pub tod_offset: i128,
    /// Time-of-day writes that moved the clock.
    pub clock_writes: u64,
    /// The auxiliary byte the guest's last write carried.
    pub aux_seen: Option<u8>,
    /// The step power was removed.
    pub power_off_at: Option<Step>,
}

impl ServiceProcessor {
    pub fn new(ticks: bool, aux: &str) -> ServiceProcessor {
        ServiceProcessor { ticks, aux: aux.to_string(), tod_offset: 0, clock_writes: 0, aux_seen: None, power_off_at: None }
    }

    // -- the battery clock -------------------------------------------------------------------

    /// The battery clock at the machine's time of day `machine_tod`, as fields.  The battery
    /// clock keeps a civil date, not a time-of-day value: a date the guest set before the
    /// time-of-day epoch (1928) reads back as that date, with no 64-bit wrap.
    pub fn now(&self, machine_tod: u64) -> Fields {
        fields(tod_moment(machine_tod as i128 + self.tod_offset))
    }

    /// The guest SET the clock (a time-of-day write): keep it as an offset from the machine's
    /// time, so the clock goes on ticking from the value written.  The clock's resolution is the
    /// second: the write carries whole seconds, so it sets the clock to the second and leaves the
    /// sub-second part of what the clock counts from as it is, and a write within a second of
    /// what the clock shows moves nothing.  The system writes its own clock back at every IPL --
    /// a clock it anchored on this one's reading, a second either way of it -- and that must
    /// neither ratchet the offset by the fraction of a second the base stood at nor walk it a
    /// second at a time; an operator's setting two seconds or more away moves it, to the second.
    /// Returns the fields written, or `None` when the payload is not a date (the clock does not
    /// move).
    pub fn set_clock(&mut self, w4: u32, w8: u32, machine_tod: u64) -> Option<Fields> {
        self.aux_seen = Some(((w8 >> 16) & 0xFF) as u8);
        let got = tod_fields_from_words(w4, w8);
        let civil = Civil { year: got.year as i64, month: got.month, day: got.day, hour: got.hour, minute: got.minute, second: got.second };
        if !civil.valid() {
            return None;
        }
        let shown = tod_moment(machine_tod as i128 + self.tod_offset);
        let shown_second = tod_units(Moment { civil: shown.civil, micro: 0 });
        let delta = tod_units(Moment { civil, micro: 0 }) - shown_second;
        // within the clock's resolution -- the second it shows, or the one either side, which
        // is where a reading of it and a write of the reading back can land -- the write is
        // the clock as it stands, and moves nothing
        if delta.abs() <= TOD_SECOND {
            return Some(got);
        }
        self.tod_offset += delta;
        self.clock_writes += 1;
        Some(got)
    }

    /// The auxiliary byte a time-of-day read answers.
    pub fn aux_byte(&self) -> u8 {
        match self.aux.as_str() {
            "" => 0,
            "guest" => self.aux_seen.unwrap_or(1),
            text => integer(text).map_or(0, |n| (n & 0xFF) as u8),
        }
    }

    // -- power ---------------------------------------------------------------------------------

    /// The power-off message: power is removed at `step`; nothing runs after it.
    pub fn power_off(&mut self, step: Step) -> Step {
        self.power_off_at = Some(step);
        step
    }
}

/// The CE message type that writes the battery clock; `0x40` reads it.
pub const CE_TOD_WRITE: u32 = 0x41;

/// The battery clock the system keeps: the service processor's behaviour and the base its
/// clock counts from.  Asked before every time-of-day message the guest sends, on either path to
/// the device ([`BatteryClock`]); what it did is said between laps (`said`).
#[derive(Debug)]
pub struct Battery {
    pub sp: ServiceProcessor,
    /// The clock counts from the host's wall clock (`tod_start = "host"`); otherwise from the
    /// machine's own time of day, `tod_base` plus the time base at `units_per_tick`.
    tracks_wall: bool,
    tod_base: u64,
    units_per_tick: u64,
    /// Lines for the operator's log, taken by the system between laps.
    pub said: Vec<String>,
    /// Time-of-day writes that set the clock since the system last asked: the fields written.
    pub set: Vec<ClockFields>,
}

impl Battery {
    /// `units_per_tick` 0: the clock counts from `tod_base` alone, whatever the time base, when
    /// it does not track the host's.
    pub fn new(sp: ServiceProcessor, tracks_wall: bool, tod_base: u64, units_per_tick: u64) -> Battery {
        Battery { sp, tracks_wall, tod_base, units_per_tick, said: Vec::new(), set: Vec::new() }
    }

    /// Shared between the system and the service processor's unit on the bus.
    pub fn shared(self) -> Arc<Mutex<Battery>> {
        Arc::new(Mutex::new(self))
    }

    /// The battery clock tracks the host's wall clock (a pinned time of day is the user's
    /// override: the clock then advances with the machine's own time).
    pub fn tracks_wall(&self) -> bool {
        self.tracks_wall
    }

    /// The battery clock less the host's clock at time base `time_base`, in time-of-day units:
    /// the offset the system last set when the clock tracks the host's, else the machine's own
    /// time of day's distance from it.  `None` when the clock does not advance.
    pub fn guest_minus_host(&self, time_base: u64) -> Option<i128> {
        if !(self.sp.ticks && self.tod_base != 0) {
            return None;
        }
        Some(if self.tracks_wall {
            self.sp.tod_offset
        } else {
            self.base(time_base) as i128 + self.sp.tod_offset - tod_units(host_now())
        })
    }

    /// What the clock counts from at time base `time_base`, in time-of-day units.
    fn base(&self, time_base: u64) -> u64 {
        if self.tracks_wall {
            tod_units(host_now()) as u64
        } else {
            self.tod_base.wrapping_add(time_base.wrapping_mul(self.units_per_tick))
        }
    }
}

impl BatteryClock for Battery {
    /// The clock as it stands now, the write's payload taken: `None` leaves the device's clock
    /// as it is -- no battery clock declared, one that does not advance, or a write that is not
    /// a date.
    fn before(&mut self, typ: u32, w4: u32, w8: u32, time_base: u64) -> Option<ClockFields> {
        if !(self.sp.ticks && self.tod_base != 0) {
            return None;
        }
        let tod = self.base(time_base);
        if typ == CE_TOD_WRITE {
            match self.sp.set_clock(w4, w8, tod) {
                None => {
                    self.said.push(format!(
                        "-- SERVICE PROCESSOR: time-of-day write {w4:08X} {w8:08X} is not a date; the battery clock is unchanged (time base {time_base})"
                    ));
                    return None;
                }
                Some(set) => self.set.push(set),
            }
        }
        Some(self.sp.now(tod))
    }
}

/// An offset of the battery clock from what it counts from, in seconds, signed, to the
/// millisecond: "+3.500 s".
pub fn offset_text(offset_units: i128) -> String {
    format!("{:+.3} s", offset_units as f64 / crate::clock::TOD_HZ as f64)
}

/// The battery clock, held while it is used.
pub fn hold(b: &Arc<Mutex<Battery>>) -> MutexGuard<'_, Battery> {
    b.lock().unwrap_or_else(|e| e.into_inner())
}

/// The battery clock as the machine's bus unit asks it.
pub fn handle(b: &Arc<Mutex<Battery>>) -> BatteryClockHandle {
    b.clone()
}

/// An integer as a declaration writes one: decimal, or hexadecimal, octal or binary by its
/// prefix, with a sign.
fn integer(text: &str) -> Option<i64> {
    let t = text.trim();
    let (negative, body) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let lower = body.to_lowercase();
    let n = if let Some(hex) = lower.strip_prefix("0x") {
        i64::from_str_radix(hex, 16).ok()?
    } else if let Some(oct) = lower.strip_prefix("0o") {
        i64::from_str_radix(oct, 8).ok()?
    } else if let Some(bin) = lower.strip_prefix("0b") {
        i64::from_str_radix(bin, 2).ok()?
    } else {
        lower.parse().ok()?
    };
    Some(if negative { -n } else { n })
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(ServiceProcessor { ticks, aux, tod_offset, clock_writes, aux_seen, power_off_at });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::TOD_HZ;

    /// 2026-09-27 16:03:07, in the machine's time-of-day units.
    const MACHINE_TOD: u64 = 12_679_741_442_806_775_808;

    fn at(year: u32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Fields {
        Fields { year, month, day, hour, minute, second }
    }

    #[test]
    fn a_time_of_day_message_is_seven_bcd_fields_in_two_words() {
        assert_eq!(tod_fields_from_words(0x2026_0759, 0x1600_1227), at(2026, 27, 12, 16, 59, 7));
        assert_eq!(tod_fields_from_words(0x1999_0000, 0x0000_0101), at(1999, 1, 1, 0, 0, 0));
        assert_eq!(tod_fields_from_words(0x2026_0703, 0x16ab_2709), at(2026, 9, 27, 16, 3, 7));
        assert_eq!(clock_text(at(2026, 9, 27, 16, 3, 7)), "2026-09-27 16:03:07");
    }

    #[test]
    fn a_date_before_the_time_of_day_epoch_reads_back_as_written() {
        // V1R1 keeps a two-digit year and writes 19YY: the operator's 12/02/26 becomes 1926,
        // before the time-of-day epoch (1928-08-23); the clock answers 1926, not 2069 (#372)
        let mut sp = ServiceProcessor::new(true, "");
        assert_eq!(sp.set_clock(0x1926_0058, 0x0800_0212, MACHINE_TOD), Some(at(1926, 12, 2, 8, 58, 0)));
        assert!(sp.tod_offset < -(MACHINE_TOD as i128), "the clock stands before the epoch");
        assert_eq!(sp.now(MACHINE_TOD), at(1926, 12, 2, 8, 58, 0));
        assert_eq!(sp.now(MACHINE_TOD + TOD_HZ * 90), at(1926, 12, 2, 8, 59, 30));
    }

    #[test]
    fn the_battery_clock_is_the_machines_time_plus_what_the_guest_last_set() {
        let mut sp = ServiceProcessor::new(true, "");
        assert_eq!(sp.now(MACHINE_TOD), at(2026, 9, 27, 16, 3, 7));
        // a payload that is not a date moves nothing, but its auxiliary byte is seen
        assert_eq!(sp.set_clock(0x2026_0759, 0x16AB_1227, MACHINE_TOD), None);
        assert_eq!((sp.tod_offset, sp.clock_writes, sp.aux_seen), (0, 0, Some(0xAB)));
        assert_eq!(sp.set_clock(0x2026_1359, 0x1600_1327, MACHINE_TOD), None);
        assert_eq!(sp.set_clock(0x2026_075A, 0x1600_3102, MACHINE_TOD), None, "the 31st of February");
        assert_eq!(sp.now(MACHINE_TOD + TOD_HZ * 90), at(2026, 9, 27, 16, 4, 37));

        // the guest sets 1999-12-31 23:59:50: the clock goes on ticking from there
        assert_eq!(sp.set_clock(0x1999_5059, 0x2300_3112, MACHINE_TOD), Some(at(1999, 12, 31, 23, 59, 50)));
        assert_eq!(sp.clock_writes, 1);
        assert!(sp.tod_offset < 0);
        // a write of the second the clock already shows moves nothing: the sub-second part of
        // the base stays, so the system writing its own clock back cannot ratchet the offset
        let before = sp.tod_offset;
        let tod = MACHINE_TOD + TOD_HZ * 3 / 10; // the base a fraction of a second on
        let shown = tod_moment(tod as i128 + sp.tod_offset);
        let same = Fields { year: shown.civil.year as u32, month: shown.civil.month, day: shown.civil.day, hour: shown.civil.hour, minute: shown.civil.minute, second: shown.civil.second };
        let (w4, w8) = same.tod_ack_words();
        assert_eq!(sp.set_clock(w4, w8, tod).map(|f| f.second), Some(same.second));
        assert_eq!(sp.tod_offset, before, "the same second: the offset stands");
        let next = Fields { second: same.second + 1, ..same };
        let (w4, w8) = next.tod_ack_words();
        assert_eq!(sp.set_clock(w4, w8, tod).map(|f| f.second), Some(next.second));
        assert_eq!((sp.tod_offset, sp.clock_writes), (before, 1), "the next second, within the clock's resolution: the offset stands");
        let two_on = Fields { second: same.second + 2, ..same };
        let (w4, w8) = two_on.tod_ack_words();
        assert_eq!(sp.set_clock(w4, w8, tod).map(|f| f.second), Some(two_on.second));
        assert_eq!((sp.tod_offset, sp.clock_writes), (before + 2 * TOD_SECOND, 2), "two seconds on: the clock moves, to the second");
        sp.tod_offset = before;
        assert_eq!(sp.now(MACHINE_TOD), at(1999, 12, 31, 23, 59, 50));
        assert_eq!(sp.now(MACHINE_TOD + TOD_HZ * 15), at(2000, 1, 1, 0, 0, 5));
        assert_eq!(sp.power_off(Step(41_871_424)), Step(41_871_424));
        assert_eq!(sp.power_off_at, Some(Step(41_871_424)));
    }

    #[test]
    fn the_auxiliary_byte_is_what_the_declaration_says() {
        let mut sp = ServiceProcessor::new(true, "");
        let mut aux = |text: &str, seen: Option<u8>| {
            sp.aux = text.to_string();
            sp.aux_seen = seen;
            sp.aux_byte()
        };
        assert_eq!(aux("", Some(9)), 0);
        assert_eq!((aux("guest", None), aux("guest", Some(0)), aux("guest", Some(0xAB))), (1, 0, 0xAB));
        assert_eq!((aux("7", None), aux("0x1ff", None), aux("x", None), aux("-1", None), aux("0b101", None)), (7, 255, 0, 255, 5));
    }
}
