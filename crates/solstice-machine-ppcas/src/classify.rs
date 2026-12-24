//! Which architected interrupt a [`Trap`] is, and the state that goes with it.
//!
//! The processor never vectors on its own account (`solstice-cpu-ppcas/src/trap.rs`): a condition
//! that would raise an interrupt on hardware comes back as a `Trap` with the program counter
//! still naming the instruction that raised it.  This module is the first half of what the
//! host then does with it -- the classification.
//!
//! It decides nothing about POLICY.  Whether an interrupt is delivered, serviced in place or
//! stopped on is [`crate::policy`]'s question; this module only says what the interrupt IS.

use solstice_cpu_ppcas::regs::{dsisr, srr1};
use solstice_cpu_ppcas::trap::{Access, Interrupt, Trap};

/// A trap classified as an architected interrupt, with the address to save in `SRR0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Classified {
    pub interrupt: Interrupt,
    /// The value `SRR0` takes.  For a RESTARTABLE interrupt this is the faulting
    /// instruction's own address, so `rfid` re-runs it; for `sc` it is the instruction after.
    pub srr0: u64,
    /// True when `SRR0` names an instruction that has NOT executed.
    pub restartable: bool,
}

/// Why a trap is not an architected interrupt this machine delivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotDelivered {
    /// A direct-store access: the bus answers it in place, it is not a storage interrupt.
    /// (In the architecture a DS address cannot take a page fault, so a DS problem is its own
    /// interrupt -- but in the environment mode this machine declares, the doorbell is
    /// serviced, never vectored.)
    DirectStore,
    /// The environment-escape family (primary opcode 60): emulated, not vectored.
    Escape,
    /// The guest asked the machine to stop.
    Attn,
    /// Host memory the model does not have -- ours, not the guest's.
    Unmapped,
    /// Translation through an SLB entry the model cannot translate through (`L = 1`): ours.
    Slb,
    /// An instruction the model does not implement -- ours.
    Unimplemented,
}

/// Classify one trap.  `Err` names the reason it is not a delivered interrupt.
pub fn classify(trap: &Trap) -> Result<Classified, NotDelivered> {
    let restartable = |pc: u64, interrupt: Interrupt| {
        Ok(Classified { interrupt, srr0: pc, restartable: true })
    };
    let storage = |pc, ea, access, instruction_status, data_status| match access {
        Access::Fetch => restartable(pc, Interrupt::InstructionStorage {
            srr1_status: instruction_status,
        }),
        Access::Load | Access::Store => restartable(pc, Interrupt::DataStorage {
            dar: ea,
            dsisr: data_status | if access == Access::Store { dsisr::STORE } else { 0 },
        }),
    };
    match *trap {
        // ---- storage -------------------------------------------------------------------
        Trap::PageFault { pc, ea, access } => storage(pc, ea, access, srr1::ISI_NOPTE, dsisr::NOPTE),
        Trap::Protection { pc, ea, access } => storage(pc, ea, access, srr1::ISI_PROT, dsisr::PROT),
        // The earlier PowerPC AS implementations the machine presents report a failed segment
        // table search as a storage interrupt with its own status bit: the system's vector page
        // has its storage handlers and none at the segment vectors.
        Trap::SegmentFault { pc, ea, access } => storage(pc, ea, access, srr1::ISI_SEGMENT, dsisr::SEGMENT),
        Trap::NoExecute { pc, .. } => restartable(pc, Interrupt::InstructionStorage {
            srr1_status: srr1::ISI_NOEXEC,
        }),
        Trap::Alignment { pc, ea } => restartable(pc, Interrupt::Alignment { dar: ea }),

        // ---- program -------------------------------------------------------------------
        // Four trap kinds collapse into one Program interrupt; the cause is kept, because SRR1
        // is where the architecture puts it.
        Trap::Illegal { pc, .. } => {
            restartable(pc, Interrupt::Program { srr1_status: srr1::PROGRAM_ILLEGAL })
        }
        Trap::Privileged { pc, .. } => {
            restartable(pc, Interrupt::Program { srr1_status: srr1::PROGRAM_PRIV })
        }
        Trap::TrapInstruction { pc } => {
            restartable(pc, Interrupt::Program { srr1_status: srr1::PROGRAM_TRAP })
        }
        Trap::FpUnavailable { pc } => restartable(pc, Interrupt::FpUnavailable),

        // ---- system call ---------------------------------------------------------------
        // NOT restartable: `sc` has executed, and SRR0 names the instruction after it.
        Trap::SystemCall { pc, .. } => Ok(Classified {
            interrupt: Interrupt::SystemCall,
            srr0: pc.wrapping_add(4),
            restartable: false,
        }),

        // ---- not architected interrupts --------------------------------------------------
        Trap::DirectStore { .. } => Err(NotDelivered::DirectStore),
        Trap::Escape { .. } => Err(NotDelivered::Escape),
        Trap::Attn { .. } => Err(NotDelivered::Attn),
        Trap::Unmapped { .. } => Err(NotDelivered::Unmapped),
        Trap::Slb { .. } => Err(NotDelivered::Slb),
        Trap::Unimplemented { .. } => Err(NotDelivered::Unimplemented),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_load_page_fault_is_a_data_storage_interrupt_on_the_faulting_instruction() {
        let c = classify(&Trap::PageFault { pc: 0x1000, ea: 0xDEAD, access: Access::Load })
            .expect("delivered");
        assert_eq!(c.srr0, 0x1000);
        assert!(c.restartable);
        assert_eq!(c.interrupt, Interrupt::DataStorage { dar: 0xDEAD, dsisr: dsisr::NOPTE });
    }

    #[test]
    fn a_store_page_fault_sets_the_store_bit_too() {
        let c = classify(&Trap::PageFault { pc: 0x1000, ea: 0xDEAD, access: Access::Store })
            .unwrap();
        assert_eq!(c.interrupt,
                   Interrupt::DataStorage { dar: 0xDEAD, dsisr: dsisr::NOPTE | dsisr::STORE });
    }

    #[test]
    fn a_protection_store_sets_the_store_status() {
        let c = classify(&Trap::Protection { pc: 0x1000, ea: 0x9000, access: Access::Store }).unwrap();
        assert_eq!(c.interrupt,
                   Interrupt::DataStorage { dar: 0x9000, dsisr: dsisr::PROT | dsisr::STORE });
    }

    #[test]
    fn no_execute_fetch_uses_srr1_bit_35() {
        let c = classify(&Trap::NoExecute { pc: 0x1000, ea: 0x9000 }).unwrap();
        assert_eq!(c.srr0, 0x1000);
        assert!(c.restartable);
        assert_eq!(c.interrupt, Interrupt::InstructionStorage { srr1_status: srr1::ISI_NOEXEC });
        assert_ne!(srr1::ISI_NOEXEC, srr1::ISI_PROT);
    }

    #[test]
    fn a_segment_fault_is_a_storage_interrupt_saying_the_segment_table_search_failed() {
        let c = classify(&Trap::SegmentFault { pc: 0x1000, ea: 0x1_0040, access: Access::Fetch }).unwrap();
        assert_eq!((c.interrupt, c.srr0, c.restartable),
                   (Interrupt::InstructionStorage { srr1_status: srr1::ISI_SEGMENT }, 0x1000, true));
        let c = classify(&Trap::SegmentFault { pc: 0x1000, ea: 0x3000_0010, access: Access::Load }).unwrap();
        assert_eq!(c.interrupt, Interrupt::DataStorage { dar: 0x3000_0010, dsisr: dsisr::SEGMENT });
        let c = classify(&Trap::SegmentFault { pc: 0x1000, ea: 0x3000_0010, access: Access::Store }).unwrap();
        assert_eq!(c.interrupt, Interrupt::DataStorage { dar: 0x3000_0010, dsisr: dsisr::SEGMENT | dsisr::STORE });
        assert_ne!(srr1::ISI_SEGMENT, srr1::ISI_NOPTE, "a segment miss is not a page fault");
    }

    #[test]
    fn a_system_call_saves_the_instruction_after_it() {
        let c = classify(&Trap::SystemCall { pc: 0x2000, lev: 0 }).unwrap();
        assert_eq!(c.srr0, 0x2004);
        assert!(!c.restartable);
    }

    #[test]
    fn the_four_program_kinds_carry_distinct_srr1_causes() {
        let causes = [
            (Trap::Illegal { pc: 0, word: 0 }, srr1::PROGRAM_ILLEGAL),
            (Trap::Privileged { pc: 0, word: 0 }, srr1::PROGRAM_PRIV),
            (Trap::TrapInstruction { pc: 0 }, srr1::PROGRAM_TRAP),
        ];
        for (t, want) in causes {
            match classify(&t).unwrap().interrupt {
                Interrupt::Program { srr1_status } => assert_eq!(srr1_status, want),
                other => panic!("not a program interrupt: {other:?}"),
            }
        }
    }

    #[test]
    fn the_six_non_interrupts_are_named_not_guessed() {
        use NotDelivered::*;
        let cases: [(Trap, NotDelivered); 6] = [
            (Trap::DirectStore { pc: 0, ea: 0, access: Access::Load }, DirectStore),
            (Trap::Escape { pc: 0, word: 0 }, Escape),
            (Trap::Attn { pc: 0 }, Attn),
            (Trap::Unmapped { pc: 0, ea: 0, real: 0, access: Access::Load }, Unmapped),
            (Trap::Slb { pc: 0, ea: 0, access: Access::Load, why: "" }, Slb),
            (Trap::Unimplemented { pc: 0, word: 0, what: "" }, Unimplemented),
        ];
        for (t, want) in cases {
            assert_eq!(classify(&t).unwrap_err(), want, "{t:?}");
        }
    }
}
