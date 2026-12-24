//! What the machine DOES with a classified interrupt: deliver it, service it, or stop.
//!
//! [`crate::classify`] says what an interrupt is and [`crate::deliver`] composes it. This is
//! the third question, and the one that is policy rather than architecture.
//!
//! **The machine delivers; the host vetoes.**  Ordinary page faults -- millions of them, the
//! guest's normal paging -- are decided here and never cross into the host.  A veto returns
//! [`Verdict::Stop`] and the host stops with its dumps and its ledgers intact.  That keeps the
//! hot path in the machine and the operator's diagnostic surface in the host.
//!
//! It computes and returns. It writes no register, reads no memory, and has no side effect.

use solstice_cpu_ppcas::trap::{Interrupt, Trap};

use crate::classify::{classify, Classified, NotDelivered};

/// The stop policies, as the host declares them once at arm time.
#[derive(Debug, Default, Clone)]
pub struct Policy {
    /// Stop on an interrupt with no delivery vector rather than running past it (the host
    /// declares it; a keep-going run clears it).
    pub stop_on_intr: bool,
}

/// Why the machine is stopping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// An interrupt with no delivery vector, and `stop_on_intr`.
    NoVector,
}

/// What the machine should do with this trap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Vector the guest. [`crate::deliver::compose`] says to what.
    Deliver,
    /// Stop the run; the host writes the dump and the reason.
    Stop(StopReason),
    /// Not an architected interrupt: the host services it in place (the bus doorbell, an
    /// environment escape) or refuses it.
    Service(NotDelivered),
}

/// Which interrupts have a delivery vector on this machine.
///
/// Data storage, instruction storage, program, FP-unavailable and system call. Alignment
/// remains a diagnostic stop. Illegal and privileged instructions have a program vector:
/// the guest gets the architected cause and decides how to handle it.
fn has_vector(interrupt: &Interrupt) -> bool {
    matches!(
        interrupt,
        Interrupt::DataStorage { .. }
            | Interrupt::InstructionStorage { .. }
            | Interrupt::Program { .. }
            | Interrupt::FpUnavailable
            | Interrupt::SystemCall
    )
}

/// Decide one trap from its architected classification and the machine's stop policy.
pub fn decide(trap: &Trap, policy: &Policy) -> (Verdict, Option<Classified>) {
    let c = match classify(trap) {
        Ok(c) => c,
        Err(nd) => return (Verdict::Service(nd), None),
    };

    // ---- a vector, or a stop ----------------------------------------------------------
    if has_vector(&c.interrupt) || !policy.stop_on_intr {
        (Verdict::Deliver, Some(c))
    } else {
        (Verdict::Stop(StopReason::NoVector), Some(c))
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Policy { stop_on_intr });

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_ppcas::trap::Access;

    fn pol() -> Policy {
        Policy { stop_on_intr: true }
    }

    fn fault(ea: u64) -> Trap {
        Trap::PageFault { pc: 0x1000, ea, access: Access::Load }
    }

    #[test]
    fn an_ordinary_fault_is_delivered() {
        // Every storage fault is the guest's, near null or not.
        let (v, _) = decide(&fault(0x40), &pol());
        assert_eq!(v, Verdict::Deliver);
        let (v, _) = decide(&fault(0xe000_0000_0000_0040), &pol());
        assert_eq!(v, Verdict::Deliver, "and a high segment's first byte always was");
    }


    #[test]
    fn a_trap_instruction_is_always_delivered_to_the_guest() {
        // A trap IS the guest's exception mechanism, so it is delivered.
        let t = Trap::TrapInstruction { pc: 0x2000 };
        assert_eq!(decide(&t, &pol()).0, Verdict::Deliver);
    }

    #[test]
    fn alignment_has_no_vector_and_stops() {
        let a = Trap::Alignment { pc: 0x4000, ea: 0x1234 };
        assert_eq!(decide(&a, &pol()).0, Verdict::Stop(StopReason::NoVector));
    }

    #[test]
    fn the_vectored_interrupts_are_delivered() {
        for t in [fault(0x9000_0000),
                  Trap::PageFault { pc: 1, ea: 2, access: Access::Fetch },
                  Trap::SegmentFault { pc: 1, ea: 2, access: Access::Fetch },
                  Trap::SegmentFault { pc: 1, ea: 2, access: Access::Store },
                  Trap::FpUnavailable { pc: 0x5000 },
                  Trap::SystemCall { pc: 0x6000, lev: 0 }] {
            assert_eq!(decide(&t, &pol()).0, Verdict::Deliver, "{t:?}");
        }
    }

    #[test]
    fn the_non_interrupts_are_handed_back_for_servicing_not_decided() {
        let ds = Trap::DirectStore { pc: 1, ea: 2, access: Access::Load };
        assert_eq!(decide(&ds, &pol()).0,
                   Verdict::Service(NotDelivered::DirectStore));
        let esc = Trap::Escape { pc: 1, word: 0 };
        assert_eq!(decide(&esc, &pol()).0, Verdict::Service(NotDelivered::Escape));
        let missing = Trap::Unimplemented { pc: 1, word: 0, what: "synthetic unsupported instruction" };
        assert_eq!(decide(&missing, &pol()).0, Verdict::Service(NotDelivered::Unimplemented));
    }

    #[test]
    fn keep_going_clears_stop_on_intr_and_nothing_stops() {
        let p = Policy::default();                    // stop_on_intr false
        assert_eq!(decide(&Trap::Alignment { pc: 1, ea: 2 }, &p).0,
                   Verdict::Deliver);
        assert_eq!(decide(&Trap::Illegal { pc: 1, word: 0 }, &p).0,
                   Verdict::Deliver);
    }
}
