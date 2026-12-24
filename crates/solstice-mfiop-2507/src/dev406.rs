//! The real-time clock at `406000`, on level 2, and the diskette's status byte at `407011`.
//!
//! The clock's register `r` is at `406001 + 2r` (odd bytes).  Its register file is that of a
//! National MM58167A: counters in BCD, eight registers that hold a time to compare, an
//! interrupt status and its control, a status bit for a read across a change, and a command
//! that restarts the second.  It keeps no year.
//!
//! | register | what |
//! |---|---|
//! | `406001` | thousandths of a second (the high four bits) |
//! | `406003` | tenths (high four bits) and hundredths of a second |
//! | `406005`-`40600F` | seconds, minutes, hours (0-23), the day of the week (1-7), the day of the month, the month |
//! | `406011`-`40601F` | eight registers that hold what is written, under their masks ([`HOLDING`]): the same fields to compare |
//! | `406021` | interrupt status: the events below that came while enabled; a read gives them and drops them |
//! | `406023` | interrupt control: the events that interrupt |
//! | `406029` | bit 0: the counters moved since this byte was last read (a read gives it and drops it) |
//! | `40602B` | a write restarts the second: thousandths to seconds go to 0 |
//! | `40602D` | bit 0 holds what is written (the interrupt on standby power; what it sets going is not modelled) |
//! | `407011` | the diskette's status: a stand-in's choice: no diskette (0); a write changes nothing |
//!
//! The events, by bit of `406021`/`406023`: 1 = the tenth of a second, 2 = the second, 3 = the
//! minute, 4 = the hour, 5 = the day, 6 = the week (the day of the week from 7 to 1), 7 = the
//! month.  Bit 0, the compare with the eight registers, is not modelled: enabling it stops the
//! card.  While a status bit is set the clock requests level 2, and the event sets bit 1 of
//! `403001`.
//!
//! The counters are a [`ClockTime`] the host sets ([`Dev406::set_time`]); they advance with the
//! card's time.  February has 28 days: the chip keeps no year, and the card's program puts the
//! 29th right (it writes 29 February as the 31st, and keeps a flag in `406013` for the day the
//! chip skips).

use crate::{NotModelled, Time};
use solstice_cpu_m68k::Size;

pub const THOUSANDTHS: u32 = 0x40_6001;
pub const HUNDREDTHS: u32 = 0x40_6003;
/// Seconds to the month: six registers two apart.
pub const SECONDS: u32 = 0x40_6005;
pub const STATUS: u32 = 0x40_6021;
pub const ENABLE: u32 = 0x40_6023;
pub const MOVED: u32 = 0x40_6029;
pub const RESTART: u32 = 0x40_602B;
pub const STANDBY: u32 = 0x40_602D;
const DISKETTE: u32 = 0x40_7011;
/// The registers that hold what is written: (address, the bits that hold).
pub const HOLDING: [(u32, u8); 8] = [(0x40_6011, 0xF0), (0x40_6013, 0xFF), (0x40_6015, 0xFF), (0x40_6017, 0xFF), (0x40_6019, 0xFF), (0x40_601B, 0x0F), (0x40_601D, 0xFF), (0x40_601F, 0xFF)];
const COMPARE: u8 = 1 << 0;
const MS_NS: u64 = 1_000_000;
const DAY_MS: u64 = 86_400_000;

/// The clock's counters.  Each field is a number (not BCD), in the counter's range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockTime {
    pub month: u8,
    pub day: u8,
    /// 1-7.
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millis: u16,
}

impl Default for ClockTime {
    /// January 1st, day 1, midnight.
    fn default() -> ClockTime {
        ClockTime { month: 1, day: 1, weekday: 1, hour: 0, minute: 0, second: 0, millis: 0 }
    }
}

fn month_days(month: u8) -> u8 {
    match month {
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

fn from_bcd(v: u8) -> u8 {
    (v >> 4) * 10 + (v & 0xF)
}

impl ClockTime {
    fn ms_of_day(&self) -> u64 {
        ((u64::from(self.hour) * 60 + u64::from(self.minute)) * 60 + u64::from(self.second)) * 1000 + u64::from(self.millis)
    }

    fn next_day(&mut self) {
        self.weekday = self.weekday % 7 + 1;
        self.day += 1;
        if self.day > month_days(self.month) {
            self.day = 1;
            self.month = self.month % 12 + 1;
        }
    }

    /// The time `ms` milliseconds later.
    pub fn later(mut self, ms: u64) -> ClockTime {
        let t = self.ms_of_day() + ms;
        for _ in 0..t / DAY_MS {
            self.next_day();
        }
        let t = t % DAY_MS;
        self.millis = (t % 1000) as u16;
        self.second = (t / 1000 % 60) as u8;
        self.minute = (t / 60_000 % 60) as u8;
        self.hour = (t / 3_600_000) as u8;
        self
    }

    /// Milliseconds from this time to the event of interrupt bit `bit` (1-7).
    fn until_event(self, bit: u8) -> u64 {
        let midnight = DAY_MS - self.ms_of_day();
        let ms = u64::from(self.millis);
        let s = u64::from(self.second);
        let m = u64::from(self.minute);
        match bit {
            1 => 100 - ms % 100,
            2 => 1000 - ms,
            3 => (60 - s) * 1000 - ms,
            4 => ((60 - m) * 60 - s) * 1000 - ms,
            5 => midnight,
            6 => midnight + u64::from(7 - self.weekday.min(7)) * DAY_MS,
            _ => midnight + u64::from(month_days(self.month).saturating_sub(self.day)) * DAY_MS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dev406 {
    /// The counters at `at` (`at` is on a millisecond of the counters).
    base: ClockTime,
    at: Time,
    enable: u8,
    status: u8,
    /// The next enabled event.
    due: Option<Time>,
    /// The counters' millisecond when `406029` was last read.
    seen: u64,
    held: [u8; 8],
    standby: u8,
    /// The card's time a millisecond of the counters takes: [`MS_NS`], or that times the card's
    /// rate against the outside time it keeps ([`Dev406::set_pace`]).
    ms: u64,
}

impl Default for Dev406 {
    fn default() -> Dev406 {
        Dev406 { base: ClockTime::default(), at: Time::ZERO, enable: 0, status: 0, due: None, seen: 0, held: [0; 8], standby: 0, ms: MS_NS }
    }
}

impl Dev406 {
    /// The counters' milliseconds since `at` (whole ones), at `now`.
    fn elapsed(&self, now: Time) -> u64 {
        now.since(self.at) / self.ms
    }

    /// The counters keep a time `rate` times slower than the card's own from `now` on: a card
    /// run `rate` seconds per second of the outside time keeps the outside time of day.  The
    /// counters go on from what they show at `now`.  (Configuration, not state: the host sets it
    /// again after a snapshot is loaded.)
    pub fn set_pace(&mut self, rate: u64, now: Time) {
        let t = self.time(now);
        self.ms = MS_NS * rate.max(1);
        self.rebase(t, now);
    }

    /// The counters at `now`.
    pub fn time(&self, now: Time) -> ClockTime {
        self.base.later(self.elapsed(now))
    }

    /// Set the counters at `now` (the host's clock).
    pub fn set_time(&mut self, time: ClockTime, now: Time) {
        self.rebase(time, now);
    }

    /// The counters become `time`, on the counters' millisecond at `now`.
    fn rebase(&mut self, time: ClockTime, now: Time) {
        let into = now.since(self.at) % self.ms;
        self.at = Time::from_ns(now.ns() - into.min(now.ns()));
        self.base = time;
        self.seen = 0;
        self.schedule();
    }

    /// The next enabled event after the counters' time at `at + elapsed`.
    fn schedule_from(&mut self, elapsed: u64) {
        let t = self.base.later(elapsed);
        self.due = (1..8).filter(|b| self.enable >> b & 1 != 0).map(|b| t.until_event(b)).min().map(|d| self.at.after((elapsed + d) * self.ms));
    }

    fn schedule(&mut self) {
        self.schedule_from(0);
    }

    pub fn next_event(&self) -> Option<Time> {
        self.due
    }

    /// The events due at or before `now`: whether one came (the board sets `403001` bit 1).
    pub fn advance(&mut self, now: Time) -> bool {
        let mut came = false;
        while let Some(due) = self.due.filter(|&d| d <= now) {
            let e = self.elapsed(due);
            let before = self.base.later(e - 1);
            self.status |= (1..8u8).filter(|&b| self.enable >> b & 1 != 0 && before.until_event(b) == 1).fold(0, |s, b| s | 1 << b);
            came = true;
            self.schedule_from(e);
        }
        came
    }

    pub fn requesting(&self) -> bool {
        self.status != 0
    }

    pub fn read(&mut self, addr: u32, size: Size, now: Time) -> Result<u32, NotModelled> {
        if size != Size::Byte {
            return Err(NotModelled);
        }
        let t = self.time(now);
        let v = match addr {
            THOUSANDTHS => ((t.millis % 10) as u8) << 4,
            HUNDREDTHS => bcd((t.millis / 10 % 100) as u8),
            a if (SECONDS..SECONDS + 12).contains(&a) && a % 2 == 1 => bcd([t.second, t.minute, t.hour, t.weekday, t.day, t.month][(a - SECONDS) as usize / 2]),
            STATUS => std::mem::take(&mut self.status),
            ENABLE => self.enable,
            MOVED => {
                let e = self.elapsed(now);
                u8::from(std::mem::replace(&mut self.seen, e) != e)
            }
            STANDBY => self.standby,
            DISKETTE => 0,
            a => return HOLDING.iter().position(|h| h.0 == a).map(|k| u32::from(self.held[k])).ok_or(NotModelled),
        };
        Ok(u32::from(v))
    }

    pub fn write(&mut self, addr: u32, size: Size, value: u32, now: Time) -> Result<(), NotModelled> {
        if size != Size::Byte {
            return Err(NotModelled);
        }
        let v = value as u8;
        match addr {
            a if (SECONDS..SECONDS + 12).contains(&a) && a % 2 == 1 => {
                let mut t = self.time(now);
                let n = from_bcd(v);
                match (a - SECONDS) / 2 {
                    0 => t.second = n,
                    1 => t.minute = n,
                    2 => t.hour = n,
                    3 => t.weekday = n,
                    4 => t.day = n,
                    _ => t.month = n,
                }
                self.rebase(t, now);
            }
            RESTART => {
                let t = ClockTime { second: 0, millis: 0, ..self.time(now) };
                self.rebase(t, now);
            }
            ENABLE if v & COMPARE != 0 => return Err(NotModelled),
            ENABLE => {
                self.enable = v;
                let t = self.time(now);
                self.rebase(t, now);
            }
            STANDBY => self.standby = v & 1,
            DISKETTE => {}
            a => {
                let k = HOLDING.iter().position(|h| h.0 == a).ok_or(NotModelled)?;
                self.held[k] = v & HOLDING[k].1;
            }
        }
        Ok(())
    }
}

impl solstice_formats::state::State for ClockTime {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&(self.month, self.day, self.weekday, self.hour));
        w.put(&(self.minute, self.second, self.millis));
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let (month, day, weekday, hour) = r.get()?;
        let (minute, second, millis) = r.get()?;
        Ok(ClockTime { month, day, weekday, hour, minute, second, millis })
    }
}

impl solstice_formats::state::State for Dev406 {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&(self.base, self.at, self.enable, self.status));
        w.put(&(self.due, self.seen, self.held, self.standby));
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let (base, at, enable, status) = r.get()?;
        let (due, seen, held, standby) = r.get()?;
        Ok(Dev406 { base, at, enable, status, due, seen, held, standby, ms: MS_NS })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Time {
        Time::from_ns(n * MS_NS)
    }

    fn rd(d: &mut Dev406, a: u32, t: Time) -> u32 {
        d.read(a, Size::Byte, t).unwrap()
    }

    #[test]
    fn the_time_reads_in_bcd_and_advances_with_the_card() {
        let mut d = Dev406::default();
        // 11 August, a Monday (1), 16:22:58.995
        d.set_time(ClockTime { month: 8, day: 11, weekday: 1, hour: 16, minute: 22, second: 58, millis: 995 }, ms(0));
        let regs = |d: &mut Dev406, t| -> Vec<u32> { (0..6).map(|k| rd(d, SECONDS + 2 * k, t)).collect() };
        assert_eq!(regs(&mut d, ms(0)), [0x58, 0x22, 0x16, 0x01, 0x11, 0x08]);
        assert_eq!((rd(&mut d, THOUSANDTHS, ms(0)), rd(&mut d, HUNDREDTHS, ms(0))), (0x50, 0x99));
        assert_eq!(regs(&mut d, ms(5)), [0x59, 0x22, 0x16, 0x01, 0x11, 0x08]);
        assert_eq!(regs(&mut d, ms(5 + 61_000 + 7 * 3_600_000 + 37 * 60_000)), [0x00, 0x01, 0x00, 0x02, 0x12, 0x08], "past midnight");
        assert_eq!(ClockTime { month: 2, day: 28, weekday: 7, ..ClockTime::default() }.later(DAY_MS), ClockTime { month: 3, day: 1, weekday: 1, ..ClockTime::default() });
        assert_eq!(ClockTime { month: 12, day: 31, ..ClockTime::default() }.later(DAY_MS).month, 1);
    }

    #[test]
    fn the_card_sets_the_time_as_its_program_does() {
        let mut d = Dev406::default();
        let t = ms(3_000);
        d.write(RESTART, Size::Byte, 0xFF, t).unwrap();
        d.write(0x40_600D, Size::Byte, 0x01, t).unwrap();
        for (a, v) in [(0x40_600F, 0x08), (0x40_600D, 0x11), (0x40_600B, 0x01), (0x40_6009, 0x16), (0x40_6007, 0x22), (0x40_6005, 0x58)] {
            d.write(a, Size::Byte, v, t).unwrap();
        }
        assert_eq!(d.time(t), ClockTime { month: 8, day: 11, weekday: 1, hour: 16, minute: 22, second: 58, millis: 0 });
        // a read across a change: the status bit says so once
        assert_eq!(rd(&mut d, MOVED, t), 0);
        assert_eq!(rd(&mut d, MOVED, t.after(400_000)), 0, "within the millisecond");
        assert_eq!(rd(&mut d, MOVED, t.after(1_000_000)), 1);
        assert_eq!(rd(&mut d, MOVED, t.after(1_000_000)), 0);
    }

    #[test]
    fn an_enabled_event_requests_until_the_status_is_read() {
        let mut d = Dev406::default();
        d.set_time(ClockTime { millis: 30, ..ClockTime::default() }, ms(0));
        d.write(ENABLE, Size::Byte, 1 << 1, ms(0)).unwrap();
        assert_eq!(d.next_event(), Some(ms(70)), "the next tenth of a second");
        assert!(!d.advance(ms(69)) && !d.requesting());
        assert!(d.advance(ms(70)));
        d.write(ENABLE, Size::Byte, 0, ms(75)).unwrap();
        assert!(d.requesting(), "the status holds after the enable drops");
        assert_eq!(rd(&mut d, STATUS, ms(80)), 1 << 1);
        assert_eq!(rd(&mut d, STATUS, ms(80)), 0);
        assert!(!d.requesting() && d.next_event().is_none());
        // the second and the tenth come together; the minute later
        d.write(ENABLE, Size::Byte, 0b1110, ms(900)).unwrap();
        assert!(d.advance(ms(1_000)));
        assert_eq!(rd(&mut d, STATUS, ms(1_000)), 0b0110);
        assert!(d.advance(ms(60_000)));
        assert_eq!(rd(&mut d, STATUS, ms(60_000)), 0b1110);
        assert_eq!(d.write(ENABLE, Size::Byte, 1, ms(0)), Err(NotModelled), "the compare");
    }

    #[test]
    fn the_week_and_the_month() {
        let t = ClockTime { month: 4, day: 29, weekday: 6, hour: 23, ..ClockTime::default() };
        assert_eq!(t.until_event(5), 3_600_000);
        assert_eq!(t.until_event(6), 3_600_000 + DAY_MS);
        assert_eq!(t.until_event(7), 3_600_000 + DAY_MS);
        assert_eq!(t.later(t.until_event(7)), ClockTime { month: 5, day: 1, weekday: 1, ..ClockTime::default() });
    }

    #[test]
    fn the_eight_registers_hold_what_is_written_under_their_masks() {
        let mut d = Dev406::default();
        let t0 = Time::from_ns(0);
        for (a, _) in HOLDING {
            d.write(a, Size::Byte, 0x5A, t0).unwrap();
        }
        let back: Vec<u32> = HOLDING.iter().map(|h| d.read(h.0, Size::Byte, t0).unwrap()).collect();
        assert_eq!(back, [0x50, 0x5A, 0x5A, 0x5A, 0x5A, 0x0A, 0x5A, 0x5A]);
        assert_eq!(d.read(0x40_6012, Size::Byte, t0), Err(NotModelled));
        assert_eq!(d.read(0x40_6025, Size::Byte, t0), Err(NotModelled), "the counter reset is not modelled");
        assert_eq!(d.write(0x40_6013, Size::Word, 0, t0), Err(NotModelled));
    }
}
