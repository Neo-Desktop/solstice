//! The board's interval timer: a count that runs up to a limit, a control byte, and the level-1
//! interrupt.
//!
//! | register | what |
//! |---|---|
//! | `401012` (word) | the count; it runs up one a [`COUNT_NS`] while the timer runs |
//! | `401015` (byte) | control: bit 0 runs the timer, bit 2 says it reached its limit (dropped by writing it), bit 3 makes that the level-1 interrupt; bits 1 and 4-7 hold what is written |
//! | `40101A` (word) | the limit |
//!
//! At the limit the count starts again from 0 and bit 2 is set.  With bit 3 clear the timer
//! stops there (bit 0 drops); with bit 3 set it runs on and requests level 1 until bit 2 is
//! dropped.  Writing the limit starts the count again from 0, running or not.  A limit at or
//! below a count written after it is that many counts from 0; a limit of 0 is 65,536.

use crate::{NotModelled, Time};
use solstice_cpu_m68k::Size;

pub const COUNT: u32 = 0x40_1012;
pub const CONTROL: u32 = 0x40_1015;
pub const LIMIT: u32 = 0x40_101A;
/// One count, in nanoseconds: 500 kHz.  The card's program checks the timer against the
/// real-time clock ([`crate::dev406`]): it waits 5,000 counts for the clock's hundredths to
/// change and 50,000 for its tenth-of-a-second event, each sure to come only if a count is at
/// least 2 µs.
pub const COUNT_NS: u64 = 2_000;

const RUN: u8 = 1 << 0;
const REACHED: u8 = 1 << 2;
const INTERRUPTS: u8 = 1 << 3;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timer {
    control: u8,
    /// The count when it last stood still or was started, and since when it has run from it.
    count: u16,
    since: Option<Time>,
    limit: u16,
}

impl Timer {
    fn counts_to_limit(&self, from: u16) -> u64 {
        if self.limit > from {
            u64::from(self.limit - from)
        } else if self.limit == 0 {
            0x1_0000 - u64::from(from)
        } else {
            u64::from(self.limit)
        }
    }

    /// The count at `now` (the timer has been brought up to `now` by [`Timer::advance`]).
    fn count_at(&self, now: Time) -> u16 {
        match self.since {
            Some(t) => self.count.wrapping_add((now.since(t) / COUNT_NS) as u16),
            None => self.count,
        }
    }

    /// When the count reaches its limit next.
    pub fn next_event(&self) -> Option<Time> {
        self.since.map(|t| t.after(self.counts_to_limit(self.count) * COUNT_NS))
    }

    /// The limit reached at or before `now`.
    pub fn advance(&mut self, now: Time) {
        while let Some(at) = self.next_event().filter(|&at| at <= now) {
            self.control |= REACHED;
            self.count = 0;
            if self.control & INTERRUPTS != 0 {
                self.since = Some(at);
            } else {
                self.control &= !RUN;
                self.since = None;
            }
        }
    }

    /// The level-1 request.
    pub fn requesting(&self) -> bool {
        self.control & (REACHED | INTERRUPTS) == REACHED | INTERRUPTS
    }

    pub fn read(&mut self, addr: u32, size: Size, now: Time) -> Result<u32, NotModelled> {
        self.advance(now);
        match (addr, size) {
            (COUNT, Size::Word) => Ok(u32::from(self.count_at(now))),
            (CONTROL, Size::Byte) => Ok(u32::from(self.control)),
            (LIMIT, Size::Word) => Ok(u32::from(self.limit)),
            _ => Err(NotModelled),
        }
    }

    pub fn write(&mut self, addr: u32, size: Size, value: u32, now: Time) -> Result<(), NotModelled> {
        self.advance(now);
        let count = self.count_at(now);
        match (addr, size) {
            (COUNT, Size::Word) => {
                self.count = value as u16;
                self.since = self.since.map(|_| now);
            }
            (LIMIT, Size::Word) => {
                // a new limit is counted from 0: the card's program takes the count it reads
                // for the time since it gave the limit
                self.count = 0;
                self.since = self.since.map(|_| now);
                self.limit = value as u16;
            }
            (CONTROL, Size::Byte) => {
                let v = value as u8;
                self.control = (v & !REACHED) | (self.control & REACHED & !v);
                self.count = count;
                self.since = match (v & RUN != 0, self.since) {
                    (true, Some(_)) => Some(now),
                    (true, None) => Some(now),
                    (false, _) => None,
                };
            }
            _ => return Err(NotModelled),
        }
        self.advance(now);
        Ok(())
    }
}

impl solstice_formats::state::State for Timer {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&(self.control, self.count, self.since, self.limit));
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let (control, count, since, limit) = r.get()?;
        Ok(Timer { control, count, since, limit })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After `counts` counts.
    fn at(counts: u64) -> Time {
        Time::from_ns(counts * COUNT_NS)
    }

    #[test]
    fn the_timer_runs_to_its_limit_and_stops_without_interrupts() {
        let mut t = Timer::default();
        t.write(LIMIT, Size::Word, 4, at(0)).unwrap();
        t.write(CONTROL, Size::Byte, RUN as u32, at(0)).unwrap();
        assert_eq!(t.read(COUNT, Size::Word, at(3)), Ok(3));
        assert_eq!(t.next_event(), Some(at(4)));
        assert_eq!(t.read(CONTROL, Size::Byte, at(4)), Ok(u32::from(REACHED)));
        assert_eq!(t.read(COUNT, Size::Word, at(9)), Ok(0));
        assert!(!t.requesting());
        t.write(CONTROL, Size::Byte, u32::from(REACHED), at(9)).unwrap();
        assert_eq!(t.read(CONTROL, Size::Byte, at(9)), Ok(0), "bit 2 dropped by writing it");
    }

    #[test]
    fn with_interrupts_the_timer_runs_on_and_requests_level_1() {
        let mut t = Timer::default();
        t.write(LIMIT, Size::Word, 10, at(0)).unwrap();
        t.write(CONTROL, Size::Byte, 0x09, at(0)).unwrap();
        t.advance(at(10));
        assert!(t.requesting());
        t.write(CONTROL, Size::Byte, 0x0D, at(12)).unwrap();
        assert!(!t.requesting());
        assert_eq!(t.read(COUNT, Size::Word, at(12)), Ok(2), "it ran on from 0");
        assert_eq!(t.next_event(), Some(at(20)));
    }

    /// The card's program keeps its waits in a list and takes the limit it gave less the count
    /// it reads for the time the first one has left: a limit given while the timer runs is
    /// counted from 0, whatever the count had come to.
    #[test]
    fn a_new_limit_is_counted_from_0() {
        let mut t = Timer::default();
        t.write(LIMIT, Size::Word, 10_000, at(0)).unwrap();
        t.write(CONTROL, Size::Byte, 0x09, at(0)).unwrap();
        // the ROM's service, 6,000 counts on: hold, the limit, run
        t.write(CONTROL, Size::Byte, 0x0C, at(6_000)).unwrap();
        t.write(LIMIT, Size::Word, 2_000, at(6_000)).unwrap();
        t.write(CONTROL, Size::Byte, 0x0D, at(6_000)).unwrap();
        assert_eq!(t.read(COUNT, Size::Word, at(6_500)), Ok(500), "not 6,500: less than the limit, as the program's sum needs");
        assert_eq!(t.next_event(), Some(at(8_000)));
        // held with no limit to run to: nothing comes
        t.write(CONTROL, Size::Byte, 0x0C, at(7_000)).unwrap();
        t.write(LIMIT, Size::Word, 0, at(7_000)).unwrap();
        assert_eq!(t.next_event(), None);
    }

    #[test]
    fn a_count_started_below_its_limit_runs_the_difference() {
        let mut t = Timer::default();
        t.write(LIMIT, Size::Word, 5, at(0)).unwrap();
        t.write(COUNT, Size::Word, 4, at(0)).unwrap();
        t.write(CONTROL, Size::Byte, 1, at(0)).unwrap();
        assert_eq!(t.next_event(), Some(at(1)));
        t.write(CONTROL, Size::Byte, 0x0A, at(0)).unwrap();
        assert_eq!(t.read(CONTROL, Size::Byte, at(0)), Ok(0x0A), "the other bits read back");
        assert_eq!(t.read(LIMIT, Size::Byte, at(0)), Err(NotModelled));
    }
}
