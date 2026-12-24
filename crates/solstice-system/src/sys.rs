//! The host, as this crate sees it: the calls into the host's system, which `solstice-host`
//! makes, and the calendar arithmetic the run dates its records with.

pub use solstice_host::fs::{copy_sparse, data_extents, lock_exclusive, unlock};
pub use solstice_host::process::{install_stop_signals, interrupt, signal_pending, take_signal, StopSignal};
#[cfg(test)]
pub use solstice_host::term::open_pty;
pub use solstice_host::term::{set_terminal_mode, terminal_mode, window_size, Termios, Tty};
pub use solstice_host::time::local_offset;

/// Seconds since the epoch, now, with its fraction.
pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// A date and a time of day, with no zone of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl Civil {
    /// The date and time `offset` seconds east of UTC at the instant `secs`.
    pub fn at(secs: i64, offset: i64) -> Civil {
        let t = secs + offset;
        let (days, rem) = (t.div_euclid(86_400), t.rem_euclid(86_400));
        // days since 1970-01-01 to a date of the proleptic Gregorian calendar
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        Civil {
            year: yoe + era * 400 + i64::from(month <= 2),
            month,
            day,
            hour: (rem / 3_600) as u32,
            minute: (rem % 3_600 / 60) as u32,
            second: (rem % 60) as u32,
        }
    }

    /// Seconds since the epoch of this date and time taken as UTC.
    pub fn secs(&self) -> i64 {
        let y = self.year - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let mp = (self.month as i64 + 9) % 12;
        let doy = (153 * mp + 2) / 5 + self.day as i64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        (era * 146_097 + doe - 719_468) * 86_400
            + self.hour as i64 * 3_600
            + self.minute as i64 * 60
            + self.second as i64
    }

    /// Whether this is a date the calendar has and a time of day a clock shows, in the years
    /// 1 to 9999.
    pub fn valid(&self) -> bool {
        let leap = self.year % 4 == 0 && (self.year % 100 != 0 || self.year % 400 == 0);
        let days = match self.month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return false,
        };
        (1..=9999).contains(&self.year)
            && (1..=days).contains(&self.day)
            && self.hour < 24
            && self.minute < 60
            && self.second < 60
    }

    /// The host's local date and time at the instant `secs`.
    pub fn local(secs: i64) -> Civil {
        Civil::at(secs, local_offset(secs))
    }

    /// The date and time at `secs` in the zone `tz` seconds east of UTC, or the host's.
    pub fn in_zone(secs: i64, tz: Option<i64>) -> Civil {
        match tz {
            Some(offset) => Civil::at(secs, offset),
            None => Civil::local(secs),
        }
    }

    /// ISO 8601 to the second: `2026-09-27T16:03:07`.
    pub fn iso(&self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// The same with no colons, for a directory's name: `2026-09-27T16-03-07`.
    pub fn stamp(&self) -> String {
        self.iso().replace(':', "-")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instant_is_a_date_and_time_in_a_zone() {
        // 2026-09-27 14:03:07 UTC
        let t = 1_790_517_787;
        assert_eq!(Civil::at(t, 0).iso(), "2026-09-27T14:03:07");
        assert_eq!(Civil::at(t, 7_200).iso(), "2026-09-27T16:03:07");
        assert_eq!(Civil::at(t + 9 * 3_600, 7_200).iso(), "2026-09-28T01:03:07");
        assert_eq!(Civil::at(t, -5 * 3_600).stamp(), "2026-09-27T09-03-07");
        assert_eq!(Civil::at(0, 0).iso(), "1970-01-01T00:00:00");
        assert_eq!(Civil::at(-1, 0).iso(), "1969-12-31T23:59:59");
        assert_eq!(Civil::at(951_782_400, 0).iso(), "2000-02-29T00:00:00");
        assert_eq!(Civil::at(4_107_542_399, 0).iso(), "2100-02-28T23:59:59");
        assert_eq!(Civil::at(4_107_542_400, 0).iso(), "2100-03-01T00:00:00");
        for t in [0, -1, 951_782_400, 1_790_517_787, 4_107_542_399, -1_305_892_614] {
            assert_eq!(Civil::at(t, 0).secs(), t);
            assert!(Civil::at(t, 0).valid());
        }
        let day = |year, month, day| Civil { year, month, day, hour: 0, minute: 0, second: 0 };
        assert!(day(2000, 2, 29).valid() && !day(1900, 2, 29).valid() && !day(2026, 2, 30).valid());
        assert!(!day(2026, 0, 1).valid() && !day(2026, 13, 1).valid() && !day(0, 1, 1).valid() && !day(2026, 4, 31).valid());
    }

    #[test]
    fn now_is_after_the_tests_were_written() {
        assert!(now() > 1_700_000_000.0);
    }
}
