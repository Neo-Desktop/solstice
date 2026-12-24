//! The interrupt presentation controller, and the external line it gates.
//!
//! One register block per processor at `ICP_BASE`, and the external interrupt line whose
//! delivery is decided by it.
//!
//! **Why this is one module and not two.**  The level-sensitive re-presentation and the
//! priority gate are not external-line rules that happen to live near the controller -- they
//! ARE the controller: deciding the line READS the presented source and the priority, and
//! taking a source WRITES the presented source.  So they live together.
//!
//! **What it is for.**  A source presented and not yet accepted has no event to say when to
//! try again, so the line must be looked at every instruction until the guest reads the
//! controller.  Inside the instruction loop that check costs nothing.
//!
//! The register block is served through the CPU's own MMIO dispatch, and
//! [`Presentation::take`] is what the machine calls to take the line.  The host keeps the
//! provenance (`why` strings), the narration and the reports; every counter below is read back
//! for them.
//!
//! It writes no register and reads no guest memory of its own: the DELIVERY is performed by
//! the machine's model (`MachineModel::external_line`; on the PowerPC AS machine,
//! `Cpu::deliver`, the same call the architected interrupts use).

/// The register block: 32 processors at a 0x100 stride.
pub const BASE: u64 = 0xFFFF_8010_0000;
pub const SIZE: u64 = 0x2000;

/// 32-bit read of the pending source WITHOUT accepting it (XICS `XIRR_POLL`).
pub const XIRR_POLL: u64 = 0x00;
/// 32-bit accept (read) / EOI (write); its high byte is the priority register.
pub const XIRR: u64 = 0x04;
/// The direct-store error status word, read-to-clear.
pub const DSEI_STATUS: u64 = 0x08;
/// The processor's own interrupt register, at `+0xc + (cpu << 8)`.
pub const MFRR: u64 = 0x0C;

/// What the priority register reads as before anything touches it.
///
/// DECLARED: the hypervisor writes 0xff -- the least-favoured priority, "accept anything" --
/// as each processor comes online.
pub const CPPR_AT_RESET: u8 = 0xFF;

/// The controller's state.
#[derive(Debug, Clone)]
pub struct Icp {
    /// The source currently presented, or 0 for none.
    pub xisr: u32,
    /// Current processor priority: a source is presented only while its priority
    /// ([`Icp::SOURCE_PRIORITY`]) is more favoured -- numerically lower -- than this.  0 masks
    /// everything, 0xff presents everything, and accepting a source raises it to the source's
    /// priority until the EOI or a priority store lowers it again.
    pub cppr: u8,
    /// Per-processor interrupt register. Stored and never read back.
    pub mfrr: [u8; 32],
    /// The direct-store error status word, cleared by the read that takes it.
    pub dsei_status: u32,
    /// An external has been accepted through XIRR and its interrupt stack has not yet been
    /// declared drained by the resident handler.
    ///
    /// This is distinct from `xisr`: accepting clears the presented source immediately, but
    /// the handler remains active until its final stack-cursor update.  Producers whose
    /// records are drained by that handler must not publish another record during this
    /// interval.
    pub in_service: bool,
    pub accepts: u64,
    /// The last source an accept took (not saved: named when a held producer stops the run).
    pub last_accepted: u32,
}

impl Default for Icp {
    fn default() -> Self {
        Icp {
            xisr: 0,
            cppr: CPPR_AT_RESET,
            mfrr: [0; 32],
            dsei_status: 0,
            in_service: false,
            last_accepted: 0,
            accepts: 0,
        }
    }
}

impl Icp {
    /// A load from the block. `size` is in bytes.
    ///
    /// The poll at `+0x00` answers the same word as `+0x04` but does NOT accept: answering it
    /// with 0 would make every nested interrupt look spurious, which is why the two offsets
    /// are separate arms rather than one.
    pub fn read(&mut self, offset: u64, size: u32) -> u64 {
        match (offset, size) {
            (XIRR_POLL, 4) => ((self.cppr as u64) << 24) | self.xisr as u64,
            (XIRR, 4) => {
                let v = ((self.cppr as u64) << 24) | self.xisr as u64;
                self.accepts += 1;
                // a source with no interrupt stack opens no in-service interval: nothing ends
                // it but the stack's CURSOR_DRAINED (or a 4-byte EOI the timer's handler never
                // writes)
                self.in_service = self.xisr != 0 && !Icp::stackless(self.xisr);
                if self.xisr != 0 {
                    self.last_accepted = self.xisr;
                    // XICS: the accept raises the priority to the source's own (never lowers a
                    // more favoured one), so nothing of the same priority is presented until
                    // the EOI restores it
                    self.cppr = self.cppr.min(Icp::SOURCE_PRIORITY);
                }
                self.xisr = 0; // the line drops: the source has been taken
                v
            }
            (XIRR, 1) => self.cppr as u64,
            (DSEI_STATUS, 4) => {
                let v = self.dsei_status;
                self.dsei_status = 0; // read-to-clear
                v as u64
            }
            _ => 0,
        }
    }

    /// A store into the block.
    pub fn write(&mut self, offset: u64, size: u32, value: u64) {
        if offset == XIRR && size == 1 {
            self.cppr = (value & 0xFF) as u8;
        } else if offset == XIRR && size == 4 {
            self.cppr = ((value >> 24) & 0xFF) as u8; // EOI carries the new priority
            self.in_service = false;
        } else if offset >= MFRR && (offset - MFRR) % 0x100 == 0 {
            let cpu = ((offset - MFRR) >> 8) as usize;
            if cpu < self.mfrr.len() {
                self.mfrr[cpu] = (value & 0xFF) as u8;
            }
        }
    }

    /// The source nibble of the bus controller's system interval timer, which posts no stack
    /// record: the system takes a source-9 interrupt with no handler object behind it as the
    /// timer's, ends it with a CPPR byte store and the timer's own EOI (`0x010448`), and never
    /// touches the interrupt stack.  Under the simulator environment the timer never raises, so
    /// no source 9 is ever presented there.
    pub const STACKLESS_SOURCE: u32 = 9;

    /// The source nibble of the bus exception a direct select to an empty card position ends
    /// in (`solstice_bus::access::BusTimeout`): it posts no stack record either; the system
    /// reads the bus status register for it and ends it with its EOI (`0x010458`).
    pub const BUS_EXCEPTION_SOURCE: u32 = 0xb;

    /// The priority every source of the bus is presented at.
    ///
    /// DECLARED: the system routes the bus's sources with the XIVR stores (`0x010200`,
    /// `0x010220`), and every release writes `{0, 0, cpu, 5, ...}` -- priority 5.  Taken as a
    /// constant: the machine has one processor and those two stores are the only routing.
    /// V4R1's external vector relies on the accept's raise: its deferring arm accepts a source,
    /// keeps it for the task level and returns with `rfid` and EE on, writing no priority, and a
    /// second external presented while one is kept terminates the system.  V4R4 and
    /// V4R5's stub writes priority 0 itself right after the accept.
    pub const SOURCE_PRIORITY: u8 = 5;

    /// Is a source of the bus presented at priority `cppr`?
    pub fn presents(cppr: u8) -> bool {
        Icp::SOURCE_PRIORITY < cppr
    }

    /// Is `xisr` a source with no interrupt stack behind it?
    pub fn stackless(xisr: u32) -> bool {
        matches!(xisr & 0xF, Icp::STACKLESS_SOURCE | Icp::BUS_EXCEPTION_SOURCE)
    }

    /// Did the XIRR read at `+0x04` accept a source? Used by the external line to drop the
    /// presented record.
    pub fn is_accept(offset: u64, size: u32) -> bool {
        offset == XIRR && size == 4
    }
}

/// A source waiting to be presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source {
    pub raised_at: u64,
    pub xisr: u32,
}

/// Why the external line did not vector the guest this instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtHeld {
    /// Nothing queued and nothing presented-and-unaccepted.
    Nothing,
    /// `MSR[EE]` is clear.
    Masked,
    /// The priority register masks the bus's sources: 0 (every priority masked) or no more
    /// favoured than [`Icp::SOURCE_PRIORITY`] (a source accepted and not yet ended).
    CpprZero,
    /// The guest has been shown this source too many times without accepting it.
    Storm { xisr: u32, times: u64 },
}

/// What the external line decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtVerdict {
    /// Vector the guest at 0x500 with this source in the controller.
    Deliver { xisr: u32, represented: bool },
    Held(ExtHeld),
}

/// The external interrupt line.
#[derive(Debug, Clone, Default)]
pub struct ExtLine {
    pub pending: std::collections::VecDeque<Source>,
    /// Level-sensitive: a real controller keeps the line asserted until the XIRR read takes
    /// the source, and vector 0x500's stub has arms that return WITHOUT that read.
    pub level: bool,
    /// `(step, xisr)` of the last delivery, until it is accepted.
    pub presented: Option<(u64, u32)>,
    /// Consecutive re-presentations of the same unaccepted source.
    pub represent_run: u64,
    pub represent_max: u64,
    pub delivered: u64,
    pub masked: u64,
    pub cppr_held: u64,
    pub represented: u64,
}

impl ExtLine {
    pub fn new(level: bool, represent_max: u64) -> Self {
        ExtLine { level, represent_max, ..Default::default() }
    }

    pub fn raise(&mut self, step: u64, xisr: u32) {
        self.pending.push_back(Source { raised_at: step, xisr: xisr & 0xFF_FFFF });
    }

    /// The source was accepted by an XIRR read: the line drops.
    pub fn accepted(&mut self) {
        self.presented = None;
        self.represent_run = 0;
    }

    /// Decide, at this instruction, whether to vector the guest.
    ///
    /// `icp_installed` is false on a machine with no controller, where the 0x500 stub's XIRR
    /// read has nothing behind it; the re-presentation and priority rules are then both off.
    pub fn decide(&mut self, step: u64, msr_ee: bool, icp: &Icp, icp_installed: bool)
        -> ExtVerdict
    {
        let mut represent = false;
        if self.pending.is_empty() {
            // Nothing queued -- but is a source still PRESENTED and unaccepted?  The guest
            // running with EE on and a source presented must be vectored again.
            let can_represent = self.level
                && icp_installed
                && icp.xisr != 0
                && self.presented.map(|(at, _)| step > at).unwrap_or(false);
            if !can_represent {
                return ExtVerdict::Held(ExtHeld::Nothing);
            }
            represent = true;
        }
        if !msr_ee {
            self.masked += 1;
            return ExtVerdict::Held(ExtHeld::Masked);
        }
        if icp_installed && self.level && !Icp::presents(icp.cppr) {
            // XICS: a priority no more favoured than the source's masks it -- 0 after the
            // V4R4/V4R5 stub's store, the source's own after an accept; the handler restores
            // 0xff when done, and a source raised in between waits here, as on the hardware.
            self.cppr_held += 1;
            return ExtVerdict::Held(ExtHeld::CpprZero);
        }
        let xisr = if represent {
            self.represented += 1;
            self.represent_run += 1;
            if self.represent_run > self.represent_max {
                // A guest that keeps returning without accepting would storm the hardware
                // too.  Never silent.
                return ExtVerdict::Held(ExtHeld::Storm {
                    xisr: icp.xisr,
                    times: self.represent_run,
                });
            }
            icp.xisr
        } else {
            self.represent_run = 0;
            self.pending.pop_front().expect("non-empty").xisr
        };
        self.delivered += 1;
        self.presented = Some((step, xisr));
        ExtVerdict::Deliver { xisr, represented: represent }
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Icp { xisr, cppr, mfrr, dsei_status, in_service, accepts } skip { last_accepted = 0 });
solstice_formats::state_struct!(Source { raised_at, xisr });
solstice_formats::state_struct!(ExtLine { pending, level, presented, represent_run, represent_max, delivered, masked, cppr_held, represented });
solstice_formats::state_struct!(Presentation { icp, line, installed, log, accesses });
solstice_formats::state_struct!(DeliveryRow { step, pc, xisr, why, msr, raised_at, armed });
solstice_formats::state_struct!(DeliveryLedger { rows, unread, last_why, check, vector_lost });

#[cfg(test)]
mod tests {
    use super::*;

    fn line() -> ExtLine {
        ExtLine::new(true, 256)
    }

    #[test]
    fn the_timer_and_the_bus_exception_post_no_stack_record() {
        assert!(Icp::stackless(0x10_0019), "the interval timer, source 9");
        assert!(Icp::stackless(0x10_001b), "the bus time-out, source 0xb");
        assert!(!Icp::stackless(0x10_0010), "a completion, source 0");
    }

    #[test]
    fn the_poll_does_not_accept_but_the_read_does() {
        let mut icp = Icp { xisr: 0x1234, cppr: 0xFF, ..Default::default() };
        assert_eq!(icp.read(XIRR_POLL, 4), 0xFF00_1234);
        assert_eq!(icp.xisr, 0x1234, "the poll must NOT take the source");
        assert_eq!(icp.read(XIRR, 4), 0xFF00_1234);
        assert_eq!(icp.xisr, 0, "the read at +4 takes it and the line drops");
        assert_eq!(icp.accepts, 1);
    }

    #[test]
    fn the_priority_register_is_written_by_byte_and_by_the_eoi_word() {
        let mut icp = Icp::default();
        icp.write(XIRR, 1, 0x00);
        assert_eq!(icp.cppr, 0);
        icp.write(XIRR, 4, 0xFF00_0000);
        assert_eq!(icp.cppr, 0xFF, "the EOI word carries the new priority in its high byte");
    }

    #[test]
    fn the_accept_raises_the_priority_and_the_next_source_waits_for_the_eoi() {
        let (mut l, mut icp) = (line(), Icp::default());
        l.raise(10, 0x10_0010);
        assert!(matches!(l.decide(11, true, &icp, true), ExtVerdict::Deliver { .. }));
        icp.xisr = 0x10_0010;
        assert_eq!(icp.read(XIRR, 4), 0xFF10_0010, "the accept answers the priority before it");
        l.accepted();
        assert_eq!(icp.cppr, Icp::SOURCE_PRIORITY, "and raises it to the source's");
        // a second source of the bus is held while the first is in hand, EE on or not
        l.raise(20, 0x10_0019);
        assert_eq!(l.decide(21, true, &icp, true), ExtVerdict::Held(ExtHeld::CpprZero));
        // the EOI restores the priority it carries, and the source comes
        icp.write(XIRR, 4, 0xFF10_0010);
        assert!(matches!(l.decide(22, true, &icp, true), ExtVerdict::Deliver { xisr: 0x10_0019, .. }));
        assert!(!Icp::presents(0) && !Icp::presents(Icp::SOURCE_PRIORITY) && Icp::presents(0xFF));
        // an accept never lowers a more favoured priority: 0 stays 0
        let mut masked = Icp { xisr: 0x10_0010, cppr: 0, ..Icp::default() };
        masked.read(XIRR, 4);
        assert_eq!(masked.cppr, 0);
    }

    #[test]
    fn the_dsei_status_is_read_to_clear() {
        let mut icp = Icp { dsei_status: 1, ..Default::default() };
        assert_eq!(icp.read(DSEI_STATUS, 4), 1);
        assert_eq!(icp.read(DSEI_STATUS, 4), 0, "the read clears it");
    }

    #[test]
    fn the_processor_register_is_stored_per_cpu_and_never_read_back() {
        let mut icp = Icp::default();
        icp.write(MFRR + (3 << 8), 1, 0x42);
        assert_eq!(icp.mfrr[3], 0x42);
        assert_eq!(icp.read(MFRR + (3 << 8), 1), 0, "nothing reads it back");
    }

    #[test]
    fn a_queued_source_is_delivered_once_and_then_the_queue_is_empty() {
        let (mut l, mut icp) = (line(), Icp::default());
        l.raise(10, 0x500);
        assert_eq!(l.decide(11, true, &icp, true),
                   ExtVerdict::Deliver { xisr: 0x500, represented: false });
        icp.xisr = 0x500;                       // the machine loads it when it is taken
        // presented and unaccepted: the level-sensitive line offers it again
        assert_eq!(l.decide(12, true, &icp, true),
                   ExtVerdict::Deliver { xisr: 0x500, represented: true });
    }

    #[test]
    fn an_accept_drops_the_line_and_stops_the_re_presentation() {
        let (mut l, mut icp) = (line(), Icp::default());
        l.raise(10, 0x500);
        l.decide(11, true, &icp, true);
        icp.xisr = 0x500;
        icp.read(XIRR, 4);                      // the guest accepts
        l.accepted();
        assert_eq!(l.decide(12, true, &icp, true), ExtVerdict::Held(ExtHeld::Nothing));
    }

    #[test]
    fn the_enable_bit_and_the_priority_register_each_hold_it() {
        let (mut l, icp0) = (line(), Icp::default());
        l.raise(10, 0x500);
        assert_eq!(l.decide(11, false, &icp0, true), ExtVerdict::Held(ExtHeld::Masked));
        assert_eq!(l.masked, 1);
        let icp_masked = Icp { cppr: 0, ..Default::default() };
        assert_eq!(l.decide(11, true, &icp_masked, true), ExtVerdict::Held(ExtHeld::CpprZero));
        assert_eq!(l.cppr_held, 1);
        // and it is still queued: neither hold consumed it
        assert_eq!(l.decide(11, true, &icp0, true),
                   ExtVerdict::Deliver { xisr: 0x500, represented: false });
    }

    #[test]
    fn a_guest_that_never_accepts_storms_and_is_caught() {
        let (mut l, icp) = (ExtLine::new(true, 3), Icp { xisr: 0x500, ..Default::default() });
        l.presented = Some((1, 0x500));
        for step in 2..=4 {
            assert!(matches!(l.decide(step, true, &icp, true),
                             ExtVerdict::Deliver { represented: true, .. }), "step {step}");
        }
        assert_eq!(l.decide(5, true, &icp, true),
                   ExtVerdict::Held(ExtHeld::Storm { xisr: 0x500, times: 4 }));
    }

    #[test]
    fn without_a_controller_nothing_is_re_presented() {
        let (mut l, icp) = (line(), Icp { xisr: 0x500, ..Default::default() });
        l.presented = Some((1, 0x500));
        assert_eq!(l.decide(2, true, &icp, false), ExtVerdict::Held(ExtHeld::Nothing),
                   "no ICP: the 0x500 stub's XIRR read has nothing behind it");
    }

    #[test]
    fn a_source_is_not_re_presented_on_the_very_step_it_was_delivered() {
        let (mut l, mut icp) = (line(), Icp::default());
        l.raise(10, 0x500);
        l.decide(11, true, &icp, true);
        icp.xisr = 0x500;
        assert_eq!(l.decide(11, true, &icp, true), ExtVerdict::Held(ExtHeld::Nothing),
                   "step must be STRICTLY greater than the presentation");
    }
}

// ---------------------------------------------------------------------------------------
// The two together, driven the way the machine drives them.
// ---------------------------------------------------------------------------------------

/// How many register accesses are kept whole for the ledger. The report prints the first 24;
/// the TOTAL is counted separately, so a windowed head never reads as the whole traffic.
pub const LOG_KEEP: usize = 64;

/// One access to the register block: `(step, pc real, offset, size, is_store, value)`.
pub type Access = (u64, u64, u64, u32, bool, u64);

/// What [`Presentation::take`] did with the external line this instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// Nothing is owed at all: the caller may stop asking until something raises.
    Idle,
    /// A source IS owed and the line is held -- `MSR[EE]` clear, or the priority register 0.
    /// The instruction runs, and the caller must keep asking.
    ///
    /// This is a SEPARATE answer from [`Taken::Idle`] on purpose: a host that used one
    /// collapsed answer to decide whether to keep asking would go quiet the first time a source
    /// was masked, and the source would never be taken.
    Held,
    /// A source was taken and the caller must vector the guest.  `raised_at` is the step the
    /// source was raised, or `None` for a re-presentation (which has no raise of its own).
    Delivered { xisr: u32, represented: bool, raised_at: Option<u64> },
    /// The guest has been shown this source `times` times without accepting it.  The caller
    /// STOPS: never silent.
    Storm { xisr: u32, times: u64 },
}

/// The controller and the line it gates, with the couplings the machine actually has.
///
/// `ExtLine::decide` takes the controller immutably because deciding does not change it; but
/// TAKING a source does -- setting `icp_xisr` when a fresh source is delivered, and the XIRR
/// read at `+0x04` clearing it again. Keeping both here means the sequence is one object's
/// business and a caller cannot get the order wrong.
#[derive(Debug, Clone, Default)]
pub struct Presentation {
    pub icp: Icp,
    pub line: ExtLine,
    /// False on a machine with no controller: the 0x500 stub's XIRR read has nothing behind
    /// it, and both the re-presentation and the priority rule are off.
    pub installed: bool,
    /// The first [`LOG_KEEP`] register accesses, whole.
    pub log: Vec<Access>,
    /// Every register access, including the ones the log did not keep.
    pub accesses: u64,
}

impl Presentation {
    pub fn new(level: bool, represent_max: u64) -> Self {
        Presentation { line: ExtLine::new(level, represent_max), ..Default::default() }
    }

    pub fn raise(&mut self, step: u64, xisr: u32) {
        self.line.raise(step, xisr);
    }

    /// Is any external source still owed to the guest?
    ///
    /// A source remains outstanding after delivery until the guest accepts it by reading
    /// XIRR.  Callers which gate a producer must include that presented interval: allowing a
    /// second interrupt-stack record to be posted there lets the first handler drain both,
    /// leaving the second interrupt with a free (`0xff`) slot behind it.
    pub fn outstanding(&self) -> bool {
        !self.line.pending.is_empty() || self.icp.xisr != 0
    }

    /// Must a producer whose records this handler drains wait before publishing another one?
    ///
    /// XIRR accept retires the presented source, but it does not finish the interrupt.  The
    /// active handler can still drain newly published stack records until its final
    /// `CURSOR_DRAINED` update.  Treating accept as completion queues a second interrupt for a
    /// record the first handler consumes.
    pub fn producer_blocked(&self) -> bool {
        self.outstanding() || self.icp.in_service
    }

    /// A load from the register block. An accept at `+0x04` also drops the presented record.
    pub fn read(&mut self, offset: u64, size: u32) -> u64 {
        let v = self.icp.read(offset, size);
        if Icp::is_accept(offset, size) {
            self.line.accepted();
        }
        v
    }

    pub fn write(&mut self, offset: u64, size: u32, value: u64) {
        self.icp.write(offset, size, value);
    }

    /// The SPD bus's `CURSOR_DRAINED` write completed the active external handler.
    ///
    /// The resident handler may issue `CURSOR_MORE` while it consumes a batch; only its final
    /// drained update closes the interval.  This is the point at which another record can no
    /// longer be consumed by the interrupt that just ran.
    pub fn stack_drained(&mut self) {
        self.icp.in_service = false;
    }

    /// A load or a store from the CPU's MMIO dispatch, ledgered.  `pc` is the REAL address of
    /// the instruction making the access -- the one that is executing, not the last one the
    /// host was called out for.
    pub fn access(&mut self, step: u64, pc: u64, offset: u64, size: u32, is_store: bool,
                  value: u64) -> u64 {
        let v = if is_store {
            self.write(offset, size, value);
            value
        } else {
            self.read(offset, size)
        };
        self.accesses += 1;
        if self.log.len() < LOG_KEEP {
            self.log.push((step, pc, offset, size, is_store, v));
        }
        v
    }

    /// Is a source waiting that the guest could actually be vectored for?
    ///
    /// This is the CPU's wake-up condition: with it false the interpreter never stops for the
    /// external line.  It has to be recomputed by whatever can change it -- a raise, an
    /// accept, a priority write, a delivery -- and NOT only by the scheduler: the accept is an
    /// MMIO access, which the scheduler never sees.  An arm that survived the accept would wake
    /// the host on every instruction with `MSR[EE]` on.
    pub fn armed(&self) -> bool {
        self.outstanding()
            && !(self.installed && self.line.level && !Icp::presents(self.icp.cppr))
    }

    /// Decide, and load the controller if a FRESH source is taken -- and only for a fresh
    /// one: a re-presentation is the source the controller is already holding.
    pub fn decide(&mut self, step: u64, msr_ee: bool) -> ExtVerdict {
        let v = self.line.decide(step, msr_ee, &self.icp, self.installed);
        if let ExtVerdict::Deliver { xisr, represented: false } = v {
            if self.installed {
                self.icp.xisr = xisr;
            }
        }
        v
    }

    /// Take the external line at this instruction: the one entry point the machine calls.
    ///
    /// The first test is the guard: nothing queued and nothing presented means the line is not
    /// consulted at all, so the `masked` and `cppr_held` counters count instructions run with
    /// something owed.
    pub fn take(&mut self, step: u64, msr_ee: bool) -> Taken {
        if self.line.pending.is_empty() && self.icp.xisr == 0 {
            return Taken::Idle;
        }
        // Peek before deciding: a fresh delivery pops the queue, and the raise step is what
        // the delivery ledger's latency column counts from.
        let raised_at = self.line.pending.front().map(|s| s.raised_at);
        match self.decide(step, msr_ee) {
            ExtVerdict::Deliver { xisr, represented } => Taken::Delivered {
                xisr,
                represented,
                raised_at: if represented { None } else { raised_at },
            },
            ExtVerdict::Held(ExtHeld::Storm { xisr, times }) => Taken::Storm { xisr, times },
            ExtVerdict::Held(_) => Taken::Held,
        }
    }

}

/// One external interrupt the machine vectored: the step, the effective address of the
/// instruction it interrupted (SRR0), the source, its provenance, the MSR it was decided
/// against, the step it was raised (-1 for a re-presentation) and whether the processor's
/// wake-up arm was declared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryRow {
    pub step: u64,
    pub pc: u64,
    pub xisr: u32,
    pub why: String,
    pub msr: u64,
    pub raised_at: i64,
    pub armed: bool,
}

/// The external line's delivery ledger: every delivery in a declared window (the first rows
/// whole, a rolling tail, the middle counted), the rows the host has not read yet, the
/// provenance a re-presentation reuses, and the check that the next instruction after a
/// delivery is the vector.
#[derive(Clone, Debug)]
pub struct DeliveryLedger {
    pub rows: crate::window::Window<DeliveryRow>,
    pub unread: Vec<DeliveryRow>,
    /// The provenance of the last fresh delivery; a re-presentation is named after it.
    pub last_why: String,
    /// `(step, vector)`: the instruction at `step` must be the vector (the step after a
    /// delivery).  Checked only at a callout at exactly that step.
    pub check: Option<(u64, u64)>,
    /// Deliveries whose next instruction was not the vector.
    pub vector_lost: u64,
}

impl Default for DeliveryLedger {
    fn default() -> Self {
        DeliveryLedger {
            rows: crate::window::Window::new(24, 8192),
            unread: Vec::new(),
            last_why: String::new(),
            check: None,
            vector_lost: 0,
        }
    }
}

impl DeliveryLedger {
    /// Ledger one delivery.  A fresh source carries its raise's provenance (`fresh_why`); a
    /// re-presentation is named after the last fresh one, with how many times it has been shown.
    #[allow(clippy::too_many_arguments)]
    pub fn delivered(&mut self, step: u64, pc: u64, xisr: u32, represented: bool, times: u64,
                     fresh_why: Option<String>, msr: u64, raised_at: i64, armed: bool) {
        let (why, base) = if represented {
            (format!("RE-PRESENTED x{}: {} (level-sensitive; the guest ran with EE on without \
                      accepting it)", times, self.last_why), self.last_why.clone())
        } else {
            let w = fresh_why.unwrap_or_default();
            (w.clone(), w)
        };
        self.last_why = base;
        let row = DeliveryRow { step, pc, xisr, why, msr, raised_at, armed };
        self.unread.push(row.clone());
        self.rows.push(row);
    }

    /// The last delivery, if any.
    pub fn last(&self) -> Option<&DeliveryRow> {
        self.unread.last().or_else(|| self.rows.rows.last())
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    #[test]
    fn a_re_presentation_is_named_after_the_last_fresh_delivery() {
        let mut l = DeliveryLedger::default();
        l.delivered(10, 0x100, 0x9, false, 0, Some("the bus".into()), 0x8000, 7, true);
        l.delivered(20, 0x104, 0x9, true, 2, None, 0x8000, -1, true);
        assert_eq!(l.unread[0].why, "the bus");
        assert_eq!(l.unread[1].why, "RE-PRESENTED x2: the bus (level-sensitive; the guest ran with EE on \
                                     without accepting it)");
        assert_eq!(l.last_why, "the bus", "a re-presentation keeps the fresh provenance");
        l.delivered(30, 0x108, 0xa, false, 0, None, 0, 25, false);
        assert_eq!((l.last_why.as_str(), l.rows.rows.len(), l.last().map(|r| r.step)), ("", 3, Some(30)));
    }
}

#[cfg(test)]
mod pres_tests {
    use super::*;

    #[test]
    fn a_fresh_source_loads_the_controller_and_a_re_presentation_does_not() {
        let mut p = Presentation { installed: true, ..Presentation::new(true, 256) };
        p.raise(10, 0x500);
        assert_eq!(p.decide(11, true), ExtVerdict::Deliver { xisr: 0x500, represented: false });
        assert_eq!(p.icp.xisr, 0x500, "a fresh source is loaded into the controller");
        p.icp.xisr = 0x777;                    // pretend something else moved it
        assert_eq!(p.decide(12, true), ExtVerdict::Deliver { xisr: 0x777, represented: true });
        assert_eq!(p.icp.xisr, 0x777, "a re-presentation must NOT reload it");
    }

    #[test]
    fn the_accept_read_drops_the_line_through_the_wrapper() {
        let mut p = Presentation { installed: true, ..Presentation::new(true, 256) };
        p.raise(10, 0x500);
        p.decide(11, true);
        p.read(XIRR, 4);
        assert_eq!(p.icp.xisr, 0);
        assert!(p.line.presented.is_none());
        assert_eq!(p.decide(12, true), ExtVerdict::Held(ExtHeld::Nothing));
    }

    /// The wake-up condition the CPU reads.  Every clause has its reason beside it in `armed`;
    /// this pins all four together.
    #[test]
    fn the_arm_is_owed_and_not_masked_by_the_priority_register() {
        let mut p = Presentation { installed: true, ..Presentation::new(true, 256) };
        assert!(!p.armed(), "nothing queued and nothing presented");
        p.raise(10, 0x500);
        assert!(p.armed());
        p.write(XIRR, 1, 0);                    // the stub masks every priority
        assert!(!p.armed(), "CPPR 0 holds it: waking the host could do nothing");
        p.write(XIRR, 1, 0xFF);
        assert!(p.armed());
        p.decide(11, true);
        assert!(p.armed(), "presented and unaccepted: the level-sensitive line is still owed");
        p.read(XIRR, 4);                        // the guest accepts
        assert!(!p.armed());
    }

    #[test]
    fn a_delivered_source_is_outstanding_until_xirr_accepts_it() {
        let mut p = Presentation { installed: true, ..Presentation::new(true, 256) };
        p.raise(10, 0x500);
        assert!(p.outstanding(), "queued source");
        p.decide(11, true);
        assert!(p.line.pending.is_empty(), "delivery removes it from the pending queue");
        assert!(p.outstanding(), "the presented XIRR is still owed");
        p.read(XIRR, 4);
        assert!(!p.outstanding(), "the accepting read retires it");
        assert!(p.producer_blocked(), "the handler remains in service until the stack drains");
        p.stack_drained();
        assert!(!p.producer_blocked(), "the drained handshake releases the producer");
    }

    #[test]
    fn accepting_the_interval_timer_starts_no_in_service_interval() {
        let mut icp = Icp { xisr: 0x10_0009, ..Icp::default() };
        icp.read(XIRR, 4);
        assert!(!icp.in_service);
        icp.xisr = 0x10_0000;
        icp.read(XIRR, 4);
        assert!(icp.in_service);
    }

    #[test]
    fn an_empty_xirr_read_does_not_start_an_in_service_interval() {
        let mut p = Presentation { installed: true, ..Presentation::new(true, 256) };
        assert_eq!(p.read(XIRR, 4), 0xFF00_0000);
        assert!(!p.icp.in_service);
        assert!(!p.producer_blocked());
    }

    /// The priority rule is the CONTROLLER's, so a machine without one is never held by it.
    #[test]
    fn without_a_controller_the_priority_register_does_not_hold_the_arm() {
        let mut p = Presentation::new(true, 256);   // installed: false
        p.raise(10, 0x500);
        p.icp.cppr = 0;
        assert!(p.armed(), "no ICP: there is no priority register to mask with");
    }

    /// `take` is the one entry point, and its first test is the guard: with nothing owed the
    /// line is not consulted, so `masked` stays a count of instructions run with something
    /// owed rather than of instructions.
    #[test]
    fn take_with_nothing_owed_consults_nothing_and_counts_nothing() {
        let mut p = Presentation { installed: true, ..Presentation::new(true, 256) };
        assert_eq!(p.take(5, false), Taken::Idle);
        assert_eq!(p.take(5, true), Taken::Idle);
        assert_eq!((p.line.masked, p.line.cppr_held, p.line.delivered), (0, 0, 0));
    }

    #[test]
    fn take_carries_the_raise_step_of_a_fresh_source_and_none_of_a_re_presentation() {
        let mut p = Presentation { installed: true, ..Presentation::new(true, 256) };
        p.raise(10, 0x500);
        assert_eq!(p.take(11, false), Taken::Held,
                   "MSR[EE] clear is HELD, not idle: a caller that stopped asking here would \
                    never take the source");
        assert_eq!(p.line.masked, 1, "and counted, because something was owed");
        assert_eq!(p.take(12, true),
                   Taken::Delivered { xisr: 0x500, represented: false, raised_at: Some(10) });
        assert_eq!(p.take(13, true),
                   Taken::Delivered { xisr: 0x500, represented: true, raised_at: None },
                   "a re-presentation has no raise of its own");
    }

    #[test]
    fn take_reports_a_storm_rather_than_delivering_for_ever() {
        let mut p = Presentation { installed: true, ..Presentation::new(true, 2) };
        p.raise(1, 0x500);
        p.take(2, true);
        assert!(matches!(p.take(3, true), Taken::Delivered { represented: true, .. }));
        assert!(matches!(p.take(4, true), Taken::Delivered { represented: true, .. }));
        assert_eq!(p.take(5, true), Taken::Storm { xisr: 0x500, times: 3 });
    }

    /// The ledger the report reads: the first accesses whole, and the TOTAL counted apart, so
    /// a windowed head can never be mistaken for the whole traffic.
    #[test]
    fn every_access_is_counted_and_the_first_of_them_kept_whole() {
        let mut p = Presentation { installed: true, ..Presentation::new(true, 256) };
        p.icp.xisr = 0x500;
        assert_eq!(p.access(7, 0x1218, XIRR_POLL, 4, false, 0), 0xFF00_0500);
        p.access(8, 0x1220, XIRR, 1, true, 0x11);
        assert_eq!(p.icp.cppr, 0x11, "a store goes to the register, not only to the log");
        assert_eq!(p.accesses, 2);
        assert_eq!(p.log[0], (7, 0x1218, XIRR_POLL, 4, false, 0xFF00_0500));
        assert_eq!(p.log[1], (8, 0x1220, XIRR, 1, true, 0x11));
        for i in 0..LOG_KEEP as u64 {
            p.access(100 + i, 0, XIRR_POLL, 4, false, 0);
        }
        assert_eq!(p.log.len(), LOG_KEEP);
        assert_eq!(p.accesses, 2 + LOG_KEEP as u64);
    }

    #[test]
    fn a_poll_read_leaves_everything_standing() {
        let mut p = Presentation { installed: true, ..Presentation::new(true, 256) };
        p.raise(10, 0x500);
        p.decide(11, true);
        p.read(XIRR_POLL, 4);
        assert_eq!(p.icp.xisr, 0x500);
        assert!(p.line.presented.is_some(), "a poll is not an accept");
    }
}
