//! The local time of an instant: `SystemTimeToTzSpecificLocalTime` with the host's zone
//! (`GetDynamicTimeZoneInformation`) as its rules were in that instant's year
//! (`GetTimeZoneInformationForYear`), which give the offset in force at that instant (summer
//! time or not); with the zone's current rules where Windows does not give that year's.
//! `SystemTimeToTzSpecificLocalTimeEx` does the same in one call, but Wine exports it as a stub
//! that ends the process.

use super::abi::*;

/// Days since 1970-01-01 of a date of the proleptic Gregorian calendar, and back.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn secs_of(t: &SystemTime) -> i64 {
    days_from_civil(t.year.into(), t.month.into(), t.day.into()) * 86_400 + i64::from(t.hour) * 3_600 + i64::from(t.minute) * 60 + i64::from(t.second)
}

fn utc_of(secs: i64) -> Option<SystemTime> {
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    if !(1601..=30827).contains(&y) {
        return None;
    }
    Some(SystemTime {
        year: y as u16,
        month: m as u16,
        day: d as u16,
        hour: (rem / 3_600) as u16,
        minute: (rem % 3_600 / 60) as u16,
        second: (rem % 60) as u16,
        ..SystemTime::default()
    })
}

/// The offset by the host's zone's rules of the instant's year; `None` when Windows does not
/// say.
fn offset_in_force(secs: i64) -> Option<i64> {
    let utc = utc_of(secs)?;
    // SAFETY: both structures are integers, `SYSTEMTIME`s and characters, for which all zeroes
    // is a value.
    let (mut dynamic, mut year): (DynamicTimeZoneInformation, TimeZoneInformation) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    // SAFETY: a live `DYNAMIC_TIME_ZONE_INFORMATION` to fill.
    if unsafe { GetDynamicTimeZoneInformation(&mut dynamic) } == TIME_ZONE_ID_INVALID {
        return None;
    }
    // SAFETY: the zone just filled, and a live `TIME_ZONE_INFORMATION` to fill.
    if unsafe { GetTimeZoneInformationForYear(utc.year, &dynamic, &mut year) } == 0 {
        return None;
    }
    let mut local = SystemTime::default();
    // SAFETY: the year's rules just filled and two live SYSTEMTIMEs.
    if unsafe { SystemTimeToTzSpecificLocalTime(&year, &utc, &mut local) } == 0 {
        return None;
    }
    Some(secs_of(&local) - secs_of(&utc))
}

/// The offset by the host's zone's current rules; `None` when Windows does not say.
fn offset_by_current_rules(secs: i64) -> Option<i64> {
    let utc = utc_of(secs)?;
    let mut local = SystemTime::default();
    // SAFETY: both are live SYSTEMTIMEs; a null zone is the host's.
    if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) } == 0 {
        return None;
    }
    Some(secs_of(&local) - secs_of(&utc))
}

pub(crate) fn local_offset(secs: i64) -> i64 {
    offset_in_force(secs).or_else(|| offset_by_current_rules(secs)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_rules_of_the_year_are_found_and_this_years_are_the_current_ones() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        // a past instant and now, each by its own year's rules
        for secs in [now, 946_684_800] {
            let got = super::offset_in_force(secs).expect("Windows gives the zone and its rules");
            assert!(got.abs() <= 14 * 3_600, "{got}");
        }
        assert_eq!(super::offset_in_force(now), super::offset_by_current_rules(now), "this year's rules are the current ones");
    }
}
