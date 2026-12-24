//! The clock of a card that runs its own code: its processor's instructions against the
//! machine's time ([`solstice_cpu_impi::system::BusIo::time`]).
//!
//! A card's processor has an oscillator of its own: it runs at one rate, the system processor
//! busy or waiting.  The card's code is not run beside the system's instruction for instruction;
//! it stands until the machine looks at the card (after a bus operation, at a look the card
//! asked for) and is then run up to the machine's time: the instructions its rate owes for the
//! time since it last ran.  Between two such looks neither side sees the other, so the order of
//! their instructions within the stretch is nobody's to observe.

use solstice_cpu_impi::system::TOD_HZ;

/// The most of the machine's time a card is run on for in one look, in TOD units: 100 ms.  The
/// looks come every few milliseconds, so only a jump of the machine's time passes it (a wait
/// that the host's clock or the wait state carried on, a machine stopped in its debugger): the
/// rest of the jump is time the card did not run, and is counted ([`CardClock::slipped`]).
pub const CATCH_UP_MAX: u64 = TOD_HZ / 10;

/// A card processor's place on the machine's time line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardClock {
    /// Instructions per second of the machine's time.
    rate: u64,
    /// The machine's time the card has run to; `None` until its first look.
    ran_to: Option<u64>,
    /// Of the instructions run, the part of a TOD unit not yet in `ran_to`: TOD units times
    /// `rate`, below `rate`.
    carry: u64,
    /// The machine's time the card was not run for, in TOD units.
    slipped: u64,
}

impl CardClock {
    /// A clock at `rate` instructions a second, taken within 1 ..= 2^40.
    pub fn at_rate(rate: u64) -> CardClock {
        CardClock { rate: rate.clamp(1, 1 << 40), ran_to: None, carry: 0, slipped: 0 }
    }

    /// Instructions per second of the machine's time.
    pub fn rate(&self) -> u64 {
        self.rate
    }

    /// The machine's time the card has run to (TOD units); `None` before its first look.
    pub fn ran_to(&self) -> Option<u64> {
        self.ran_to
    }

    /// The machine's time the card was not run for (TOD units): jumps past [`CATCH_UP_MAX`].
    pub fn slipped(&self) -> u64 {
        self.slipped
    }

    /// The instructions the card owes at the machine's time `now`: those whose time ends at or
    /// before it.  The first look starts the card's time at `now`; a `now` behind the card's
    /// time owes nothing; one more than [`CATCH_UP_MAX`] ahead moves the card's time up to that
    /// far behind it, the rest counted as slipped.
    pub fn due(&mut self, now: u64) -> u64 {
        let from = *self.ran_to.get_or_insert(now);
        let mut behind = now.saturating_sub(from);
        if behind > CATCH_UP_MAX {
            self.slipped += behind - CATCH_UP_MAX;
            self.ran_to = Some(now - CATCH_UP_MAX);
            behind = CATCH_UP_MAX;
        }
        // n instructions end at (n * TOD_HZ + carry) / rate units on
        ((behind as u128 * self.rate as u128).saturating_sub(self.carry as u128) / TOD_HZ as u128) as u64
    }

    /// The card ran `n` instructions: its time moves on by what they are worth (exactly, the
    /// remainder carried: N instructions are N * TOD_HZ / rate units whatever the rate).
    pub fn ran(&mut self, n: u64) {
        let total = n as u128 * TOD_HZ as u128 + self.carry as u128;
        if let Some(t) = self.ran_to.as_mut() {
            *t = t.wrapping_add((total / self.rate as u128) as u64);
        }
        self.carry = (total % self.rate as u128) as u64;
    }
}

impl solstice_formats::state::State for CardClock {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&(self.rate, self.ran_to, self.carry, self.slipped));
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let (rate, ran_to, carry, slipped): (u64, Option<u64>, u64, u64) = r.get()?;
        let c = CardClock::at_rate(rate);
        Ok(CardClock { ran_to, carry: carry % c.rate, slipped, ..c })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: u64 = TOD_HZ / 1_000_000;

    /// The card owes its rate's instructions for the time passed, the system busy or not: a
    /// millisecond at 2 M a second is 2,000, taken in one look or in many.
    #[test]
    fn a_card_owes_its_rate_s_instructions_for_the_time_passed() {
        let mut c = CardClock::at_rate(2_000_000);
        assert_eq!(c.due(5_000 * US), 0, "the first look starts the card's time");
        assert_eq!(c.due(6_000 * US), 2_000);
        c.ran(2_000);
        assert_eq!(c.due(6_000 * US), 0);
        let mut many = 0;
        for t in (6_000..=7_000).step_by(7) {
            let n = c.due(t * US);
            c.ran(n);
            many += n;
        }
        let n = c.due(7_000 * US);
        assert_eq!(many + n, 2_000);
    }

    /// A rate that does not divide the TOD's units loses nothing over the looks: 300 a second
    /// is 3,000 in ten seconds however the looks fall.
    #[test]
    fn the_remainder_is_carried() {
        let mut c = CardClock::at_rate(300);
        c.due(0);
        let mut ran = 0;
        for k in 1..=10_000u64 {
            let n = c.due(k * (TOD_HZ / 1000));
            c.ran(n);
            ran += n;
        }
        assert_eq!((ran, c.slipped()), (3_000, 0), "ten seconds in looks of 1 ms");
    }

    /// A card that stopped short of what it owed (it sent a message) owes the rest at the next
    /// look; time that goes back owes nothing.
    #[test]
    fn what_was_not_run_is_still_owed() {
        let mut c = CardClock::at_rate(1_000_000);
        c.due(0);
        assert_eq!(c.due(100 * US), 100);
        c.ran(40);
        assert_eq!(c.due(100 * US), 60);
        assert_eq!(c.due(10 * US), 0);
        assert_eq!(c.slipped(), 0);
    }

    /// A jump of the machine's time is not run through: the card runs the last 100 ms of it and
    /// the rest is counted.
    #[test]
    fn a_jump_of_the_machine_s_time_is_counted_not_run() {
        let mut c = CardClock::at_rate(2_000_000);
        c.due(0);
        assert_eq!(c.due(3 * TOD_HZ), 200_000);
        assert_eq!(c.slipped(), 3 * TOD_HZ - CATCH_UP_MAX);
        c.ran(200_000);
        assert_eq!(c.due(3 * TOD_HZ), 0);
    }

    #[test]
    fn the_clock_s_state_is_carried() {
        use solstice_formats::state::{Reader, Writer};
        let mut c = CardClock::at_rate(3);
        c.due(7);
        c.due(7 + TOD_HZ);
        c.ran(2);
        let mut w = Writer::new();
        w.put(&c);
        let bytes = w.into_bytes();
        let back: CardClock = Reader::new(&bytes, "card clock").get().unwrap();
        assert_eq!(back, c);
    }
}
