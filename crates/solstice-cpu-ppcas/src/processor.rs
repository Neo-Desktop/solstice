//! This processor as the machine sees it: `solstice_processor::Processor` for [`Cpu`], over the
//! parts it already has.  Every method here is the inherent one it names, called as it is: the
//! trait adds a way to reach the processor, not a behaviour.

use solstice_processor::{HostMailbox, ProcessorClock, RealStore, Style, Unmapped};

use crate::callout::CalloutLink;
use crate::clock::Clock;
use crate::mem::Memory;
use crate::trap::{Exit, Interrupt, Trap};
use crate::Cpu;

impl solstice_processor::Processor for Cpu {
    type Trap = Trap;
    /// An interrupt, and what `SRR0` receives ([`Cpu::deliver`]).
    type Event = (Interrupt, u64);
    type Store = Memory;
    type Tags = crate::tags::TagStore;
    type Clock = Clock;
    type Host = CalloutLink;
    type StateWriter = solstice_formats::state::Writer;
    type StateReader<'a> = solstice_formats::state::Reader<'a>;
    type StateError = solstice_formats::state::StateError;

    #[inline(always)]
    fn run(&mut self, budget: u64) -> Exit {
        Cpu::run(self, budget)
    }

    #[inline(always)]
    fn steps(&self) -> u64 {
        self.steps
    }

    #[inline(always)]
    fn pc(&self) -> u64 {
        self.regs.pc
    }

    #[inline(always)]
    fn set_pc(&mut self, pc: u64) {
        self.regs.pc = pc;
    }

    #[inline(always)]
    fn store(&self) -> &Memory {
        &self.mem
    }

    #[inline(always)]
    fn store_mut(&mut self) -> &mut Memory {
        &mut self.mem
    }

    /// [`Cpu::foreign_wrote`] with the tag store's host source set to `source` for the call.
    #[inline]
    fn foreign_wrote(&mut self, real: u64, len: u64, source: u8) -> u64 {
        let was = self.tags.foreign_source;
        self.tags.foreign_source = source;
        let n = Cpu::foreign_wrote(self, real, len);
        self.tags.foreign_source = was;
        n
    }

    #[inline(always)]
    fn tags(&self) -> &crate::tags::TagStore {
        &self.tags
    }

    #[inline(always)]
    fn clock(&self) -> &Clock {
        &self.clock
    }

    #[inline(always)]
    fn clock_mut(&mut self) -> &mut Clock {
        &mut self.clock
    }

    #[inline(always)]
    fn host(&self) -> &CalloutLink {
        &self.host
    }

    #[inline(always)]
    fn host_mut(&mut self) -> &mut CalloutLink {
        &mut self.host
    }

    /// Delivered at once: when an interrupt is taken is the machine's decision on this
    /// processor (`solstice_machine`'s presentation and policy).
    #[inline]
    fn post(&mut self, (int, srr0): (Interrupt, u64)) {
        self.deliver(int, srr0)
    }

    /// `mmu::probe`, unforced: the translation the processor's own `MSR[IR]` selects.
    fn probe_real(&self, ea: u64) -> Option<u64> {
        crate::mmu::probe(&self.regs, &self.mem, ea, false)
    }

    /// One word, big-endian ([`crate::disasm::text`]).
    fn disassemble(code: &[u8], at: u64, style: Style) -> Option<(String, usize)> {
        let w = code.get(..4)?;
        Some((crate::disasm::text(u32::from_be_bytes([w[0], w[1], w[2], w[3]]), at, style), 4))
    }

    fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        Cpu::save_state(self, w)
    }

    fn load_state(&mut self, r: &mut solstice_formats::state::Reader<'_>) -> Result<(), solstice_formats::state::StateError> {
        Cpu::load_state(self, r)
    }

    fn save_state_at(&self, w: &mut solstice_formats::state::Writer, version: u16) {
        Cpu::save_state_at(self, w, version)
    }

    const STATE_VERSION: u16 = crate::cpu::STATE_VERSION;
    const STATE_VERSIONS_READ: &'static [u16] = crate::cpu::STATE_VERSIONS_READ;

    fn load_state_at(&mut self, r: &mut solstice_formats::state::Reader<'_>, version: u16) -> Result<(), solstice_formats::state::StateError> {
        Cpu::load_state_at(self, r, version)
    }

    /// [`Memory::save_state`].
    fn save_store(&self, w: &mut solstice_formats::state::Writer) {
        self.mem.save_state(w)
    }

    /// [`Memory::load_state`].
    fn load_store(&mut self, r: &mut solstice_formats::state::Reader<'_>) -> Result<(), solstice_formats::state::StateError> {
        self.mem.load_state(r)
    }

    /// [`Memory::saved_extents`].
    fn saved_store(r: &mut solstice_formats::state::Reader<'_>) -> Result<solstice_processor::StoreExtents, solstice_formats::state::StateError> {
        Memory::saved_extents(r)
    }
}

impl RealStore for Memory {
    #[inline]
    fn ram_size(&self) -> u64 {
        Memory::ram_size(self)
    }

    #[inline]
    fn read(&self, real: u64, into: &mut [u8]) -> Result<(), Unmapped> {
        Memory::read(self, real, into).map_err(|u| Unmapped { addr: u.addr })
    }

    #[inline]
    fn write(&mut self, real: u64, from: &[u8]) -> Result<(), Unmapped> {
        Memory::write(self, real, from).map_err(|u| Unmapped { addr: u.addr })
    }
}

impl solstice_processor::TagStore for crate::tags::TagStore {
    fn tagged(&self, real: u64) -> bool {
        self.get(real)
    }

    fn census(&self) -> (u64, u64) {
        crate::tags::TagStore::census(self)
    }

    fn provenance(&self, real: u64) -> (bool, Option<solstice_processor::Loss>, Option<(u64, u8)>) {
        crate::tags::TagStore::provenance(self, real)
    }
}

impl ProcessorClock for Clock {
    /// The time base.
    fn time(&self, steps: u64) -> u64 {
        self.tb(steps)
    }

    fn time_of_day(&self, steps: u64) -> u64 {
        self.tod(steps)
    }

    /// The time base's addend, `tb_skip`.
    #[inline(always)]
    fn added(&self) -> u64 {
        self.tb_skip
    }

    #[inline(always)]
    fn set_added(&mut self, to: u64) {
        self.tb_skip = to;
    }

    /// The exact inverse of [`Clock::tb`]: `(time - tb_skip) * tb_div`, clamped to an `i64`.
    #[inline]
    fn step_reaching(&self, time: i128) -> i64 {
        let k = self.tb_div.max(1) as i128;
        let s = (time - self.tb_skip as i128) * k;
        s.clamp(i64::MIN as i128, i64::MAX as i128) as i64
    }

    /// `steps / tb_div`, rounded up (toward zero from below for a negative distance).
    #[inline]
    fn time_in(&self, steps: i128) -> i128 {
        if self.tb_div <= 1 {
            steps
        } else {
            let k = self.tb_div as i128;
            -((-steps).div_euclid(k))
        }
    }

    /// The decrementer's expiry, when it counts time-base ticks and is armed (an expiry at or
    /// past 2^62 is none).
    #[inline]
    fn timer_due(&self) -> Option<u64> {
        (self.dec_counts_time_base && self.dec_expiry < 1 << 62).then_some(self.dec_expiry)
    }
}

impl HostMailbox for CalloutLink {
    #[inline]
    fn deadline(&self) -> u64 {
        self.deadline
    }

    #[inline]
    fn lower_deadline(&mut self, at: u64) {
        if at < self.deadline {
            self.deadline = at;
        }
    }

    #[inline]
    fn request_stop(&mut self) {
        self.stop_requested = true;
    }

    #[inline]
    fn stop_requested(&self) -> bool {
        self.stop_requested
    }

    #[inline]
    fn clear_stop(&mut self) {
        self.stop_requested = false;
    }

    #[inline]
    fn set_deadline(&mut self, at: u64) {
        self.deadline = at;
    }

    #[inline]
    fn reason(&self) -> &'static str {
        self.reason
    }
}

#[cfg(test)]
mod tests {
    use solstice_processor::{loss, HostMailbox, Processor, ProcessorClock, RealStore, Style, TagStore};

    use crate::trap::{Exit, Trap};
    use crate::Cpu;

    fn cpu_with(words: &[u32]) -> Cpu {
        let mut c = Cpu::new(0x10000);
        for (i, w) in words.iter().enumerate() {
            c.mem.write(0x1000 + 4 * i as u64, &w.to_be_bytes()).unwrap();
        }
        c.regs.pc = 0x1000;
        c.host.delivers_ext = true;
        c.host.delivers_dec = true;
        c
    }

    /// A run through the trait is the inherent run: the same exits at the same steps.
    #[test]
    fn the_trait_runs_as_the_processor_does() {
        let words = [0x3860_0001, 0x3880_0002, 0x38A0_0003];
        let (mut a, mut b) = (cpu_with(&words), cpu_with(&words));
        a.host.arm(0x1008);
        b.host.arm(0x1008);
        assert!(matches!(a.run(10), Exit::Callout { ea: 0x1008, .. }));
        assert!(matches!(Processor::run(&mut b, 10), Exit::Callout { ea: 0x1008, .. }));
        assert_eq!((Processor::steps(&b), Processor::pc(&b)), (a.steps, a.regs.pc));
        assert!(matches!(Processor::run(&mut b, 10), Exit::Trapped(Trap::Illegal { pc: 0x100C, .. })));
        assert_eq!(b.regs.gpr[5], 3);
    }

    /// A device's write through the trait clears the tags it covers under the cause it names,
    /// and leaves the host's own cause as it was.
    #[test]
    fn a_foreign_write_is_charged_to_its_source() {
        let mut c = cpu_with(&[]);
        c.tags.set(0x2000, true);
        c.tags.set(0x2010, true);
        assert!(c.tags().tagged(0x2010));
        assert_eq!(Processor::foreign_wrote(&mut c, 0x2000, 0x20, loss::DMA), 2);
        RealStore::write(c.store_mut(), 0x2000, &[0xAA; 0x20]).unwrap();
        assert!(!c.tags().tagged(0x2000) && !c.tags().tagged(0x2010));
        assert_eq!(c.tags.loss_counts[loss::DMA as usize], 2);
        assert_eq!(c.tags.foreign_source, loss::HOST);
        let mut b = [0; 2];
        RealStore::read(c.store(), 0x201E, &mut b).unwrap();
        assert_eq!(b, [0xAA; 2]);
        assert_eq!(RealStore::read(c.store(), 0x10000, &mut b).unwrap_err().addr, 0x10000);
        assert_eq!(RealStore::ram_size(c.store()), 0x10000);
    }

    /// The clock's time in a step distance: rounded up (a ceiling, also below zero), and the
    /// identity at one tick per instruction (`tb_div` 0 or 1).
    #[test]
    fn time_in_rounds_up_and_is_the_identity_at_one_tick_per_instruction() {
        let mut c = crate::clock::Clock::default();
        for div in [0, 1] {
            c.tb_div = div;
            for s in [-7i128, -1, 0, 1, 5, 12_345] {
                assert_eq!(c.time_in(s), s);
            }
        }
        c.tb_div = 2;
        assert_eq!((c.time_in(5), c.time_in(4), c.time_in(-5), c.time_in(-4)), (3, 2, -2, -2));
        c.tb_div = 3;
        assert_eq!(c.time_in(-1), 0);
    }

    /// The first step at which the time base reaches a deadline: `(deadline - tb_skip) *
    /// tb_div`, in the past or negative when due already, clamped to an `i64`.
    #[test]
    fn step_reaching_is_the_inverse_of_the_time_base() {
        let mut c = crate::clock::Clock::default();
        c.tb_skip = 1_000_000;
        assert_eq!(c.step_reaching(1_006_500), 6500);
        assert_eq!(c.step_reaching(500), -999_500, "due long ago");
        c.tb_div = 2;
        c.tb_skip = 1_000;
        assert_eq!(c.step_reaching(1_250), 500);
        assert_eq!(c.tb(500), 1_250);
        assert_eq!(c.tb(499), 1_249);
        c.tb_div = 1 << 40;
        assert_eq!(c.step_reaching(1 << 40), i64::MAX, "clamped");
    }

    #[test]
    fn the_mailbox_clock_and_disassembly_are_the_processors_own() {
        let mut c = cpu_with(&[]);
        c.host_mut().lower_deadline(500);
        c.host_mut().lower_deadline(900);
        assert_eq!(c.host().deadline(), 500);
        c.host_mut().request_stop();
        assert!(c.host().stop_requested());
        assert!(matches!(Processor::run(&mut c, 10), Exit::Stopped));
        assert!(!c.host().stop_requested());
        c.steps = 12345;
        assert_eq!(c.clock().time(c.steps), c.tb());
        c.clock.tb_div = 3;
        c.clock_mut().set_added(1000);
        assert_eq!(c.clock().added(), c.clock.tb_skip);
        assert_eq!(c.clock().time(c.steps), 12345 / 3 + 1000);
        let at = c.clock().step_reaching(c.clock().time(c.steps) as i128 + 7);
        assert!(c.clock().time(at as u64) >= c.tb() + 7 && c.clock().time(at as u64 - 1) < c.tb() + 7, "the first step to reach it");
        assert_eq!((c.clock().time_in(7), c.clock().time_in(6), c.clock().time_in(-7)), (3, 2, -2));
        assert_eq!(c.clock().timer_due(), None, "the decrementer counts instructions");
        c.clock.dec_counts_time_base = true;
        assert_eq!(c.clock().timer_due(), Some(c.clock.dec_expiry).filter(|&e| e < 1 << 62));
        c.clock.tb_div = 1;
        c.clock.tb_skip = 0;
        assert_eq!(c.clock().time_of_day(c.steps), c.tod());
        for w in [0x3860_0001u32, 0x4E80_0020, 0x7C08_02A6] {
            assert_eq!(
                Cpu::disassemble(&w.to_be_bytes(), 0x1000, Style::Architected),
                Some((crate::disasm::text(w, 0x1000, Style::Architected), 4))
            );
        }
        assert_eq!(Cpu::disassemble(&[0x38, 0x60], 0x1000, Style::Simplified), None);
        assert_eq!(Processor::probe_real(&c, 0x1234), crate::mmu::probe(&c.regs, &c.mem, 0x1234, false));
    }
}
