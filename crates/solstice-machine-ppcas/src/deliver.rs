//! The delivery transform: the architecture's interrupt processing.
//!
//! Given a classified interrupt and the machine state it arrives in, this computes the five
//! things an interrupt changes and NOTHING else.  It does not write them; the caller does, so
//! the composition can be checked on its own.
//!
//! The architecture's steps, and where each lands here:
//!
//! 1. SRR0 receives an address that depends on the interrupt -- [`crate::classify`]
//!    decided that; it arrives as `srr0`.
//! 2. SRR1 bits 33:36 and 42:47 receive the interrupt's own status -- [`SRR1_CAUSE`].
//! 3. The rest of SRR1 is a copy of the MSR -- everything outside [`SRR1_CAUSE`].
//! 4. The MSR is set from the per-interrupt table -- [`msr_on_interrupt`].
//! 5. Execution resumes at the interrupt's vector, entered at its E=R form -- [`vector_of`].

use solstice_cpu_ppcas::cpu::{MSR_INTERRUPT_CLEAR, MSR_INTERRUPT_SET};
use solstice_cpu_ppcas::regs::{srr1, vector};
use solstice_cpu_ppcas::trap::Interrupt;

/// SRR1 bits 33:36 and 42:47.  Everything else is copied from the MSR.
/// This is the crate's own [`srr1::STATUS`], re-exported under the name the delivery uses.
/// The field is REPLACED, not ORed: the only MSR bits in range are `VR` (IBM 38) and `POW`
/// (IBM 45), and neither may leak into the cause.
pub const SRR1_CAUSE: u64 = srr1::STATUS;

/// Everything one interrupt changes.  Composed, never written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Delivery {
    pub vector: u64,
    pub srr0: u64,
    pub srr1: u64,
    pub msr: u64,
    /// `Some` only for the interrupts that define it (data storage, alignment).
    pub dar: Option<u64>,
    /// `Some` only for data storage.
    pub dsisr: Option<u64>,
}

/// The architecture's MSR setting on interrupt.  One row serves every interrupt this machine
/// delivers; see [`MSR_INTERRUPT_CLEAR`] for the bit-by-bit reading and what is left alone.
pub fn msr_on_interrupt(msr: u64) -> u64 {
    (msr & !MSR_INTERRUPT_CLEAR) | MSR_INTERRUPT_SET
}

/// The effective address the interrupt enters at: its vector's E=R form ([`vector::entry`]).
pub fn vector_of(interrupt: &Interrupt) -> u64 {
    vector::entry(match interrupt {
        Interrupt::DataStorage { .. } => vector::DSI,
        Interrupt::InstructionStorage { .. } => vector::ISI,
        Interrupt::External => vector::EXTERNAL,
        Interrupt::Alignment { .. } => vector::ALIGNMENT,
        Interrupt::Program { .. } => vector::PROGRAM,
        Interrupt::FpUnavailable => vector::FP_UNAVAILABLE,
        Interrupt::Decrementer => vector::DECREMENTER,
        Interrupt::SystemCall => vector::SYSTEM_CALL,
    })
}

/// Compose the delivery.  `srr0` comes from [`crate::classify`] for a synchronous interrupt,
/// and is the next instruction to execute for an asynchronous one (external, decrementer),
/// which is simply taken between instructions.
pub fn compose(interrupt: &Interrupt, srr0: u64, msr: u64) -> Delivery {
    let status = match *interrupt {
        Interrupt::InstructionStorage { srr1_status } | Interrupt::Program { srr1_status } => {
            srr1_status
        }
        _ => 0,
    };
    let (dar, dsisr) = match *interrupt {
        Interrupt::DataStorage { dar, dsisr } => (Some(dar), Some(dsisr)),
        Interrupt::Alignment { dar } => (Some(dar), None),
        _ => (None, None),
    };
    Delivery {
        vector: vector_of(interrupt),
        srr0,
        // Steps 2 and 3: the cause field is REPLACED, the rest copied from the MSR.
        srr1: (msr & !SRR1_CAUSE) | (status & SRR1_CAUSE),
        msr: msr_on_interrupt(msr),
        dar,
        dsisr,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_ppcas::regs::{dsisr, msr, srr1};

    /// A live guest MSR: 64-bit mode, tags active, EE, ME, FE0, FE1, IR, DR, RI.
    const LIVE: u64 = 0xc000_0000_0000_9932;

    #[test]
    fn figure_30_clears_what_the_book_lists_and_keeps_what_it_does_not() {
        let out = msr_on_interrupt(LIVE);
        for (name, bit) in [("EE", msr::EE), ("PR", msr::PR), ("FP", msr::FP),
                            ("FE0", msr::FE0), ("SE", msr::SE), ("BE", msr::BE),
                            ("FE1", msr::FE1), ("IR", msr::IR), ("DR", msr::DR),
                            ("PMM", msr::PMM), ("RI", msr::RI), ("LE", msr::LE)] {
            assert_eq!(out & bit, 0, "{name} should be cleared");
        }
        assert_eq!(out & msr::SF, msr::SF, "SF is set to 1");
        // "Bit TA is not altered", and the table leaves ME alone.
        assert_eq!(out & msr::TAG, LIVE & msr::TAG, "TA is not altered");
        assert_eq!(out & msr::ME, LIVE & msr::ME, "ME is not altered");
    }

    #[test]
    fn the_three_bits_this_guest_actually_had_set_are_the_ones_that_change() {
        // A transform that cleared only EE, PR, IR, DR and LE would miss seven bits of the
        // table's row; exactly these of them are SET in the live MSR, so exactly these move.
        let before = LIVE & !(msr::IR | msr::DR | msr::EE | msr::PR | msr::LE);
        let after = msr_on_interrupt(LIVE);
        assert_eq!(before & !after, msr::FE0 | msr::FE1 | msr::RI);
    }

    #[test]
    fn srr1_replaces_the_cause_field_and_copies_the_rest() {
        let d = compose(&Interrupt::InstructionStorage { srr1_status: srr1::ISI_NOPTE },
                        0x1000, LIVE);
        assert_eq!(d.srr1 & !SRR1_CAUSE, LIVE & !SRR1_CAUSE, "the rest is the MSR");
        assert_eq!(d.srr1 & SRR1_CAUSE, srr1::ISI_NOPTE, "the cause field is the cause");
        assert_eq!(d.vector, vector::entry(vector::ISI));
    }

    #[test]
    fn a_cause_bit_outside_the_field_cannot_reach_srr1() {
        // The guard that matters: a status constant must live inside bits 33:36 / 42:47.
        for s in [srr1::ISI_NOPTE, srr1::ISI_NOEXEC, srr1::ISI_PROT, srr1::ISI_SEGMENT, srr1::PROGRAM_FP, srr1::PROGRAM_ILLEGAL,
                  srr1::PROGRAM_PRIV, srr1::PROGRAM_TRAP] {
            assert_eq!(s & !SRR1_CAUSE, 0, "{s:#x} is outside SRR1's cause field");
        }
    }

    #[test]
    fn data_storage_carries_dar_and_dsisr_and_nothing_else_does() {
        let d = compose(&Interrupt::DataStorage { dar: 0xBEEF, dsisr: dsisr::NOPTE }, 0x10, LIVE);
        assert_eq!((d.dar, d.dsisr), (Some(0xBEEF), Some(dsisr::NOPTE)));
        assert_eq!(d.vector, vector::entry(vector::DSI));
        let e = compose(&Interrupt::External, 0x10, LIVE);
        assert_eq!((e.dar, e.dsisr), (None, None));
        assert_eq!(e.vector, vector::entry(vector::EXTERNAL));
        let a = compose(&Interrupt::Alignment { dar: 0xC0DE }, 0x10, LIVE);
        assert_eq!((a.dar, a.dsisr), (Some(0xC0DE), None));
    }

    #[test]
    fn a_segment_table_miss_is_a_storage_interrupt_with_its_status_and_ta_kept() {
        let ti = LIVE & !msr::TAG;
        let i = compose(&Interrupt::InstructionStorage { srr1_status: srr1::ISI_SEGMENT }, 0x1_0040, ti);
        assert_eq!((i.vector, i.srr0, i.dar), (vector::entry(vector::ISI), 0x1_0040, None));
        assert_eq!(i.srr1 & SRR1_CAUSE, srr1::ISI_SEGMENT);
        assert_eq!(i.msr & (msr::IR | msr::DR | msr::TAG), 0, "translation off, tags inactive stays inactive");
        let d = compose(&Interrupt::DataStorage { dar: 0x3000_0010, dsisr: dsisr::SEGMENT }, 0x2000, ti);
        assert_eq!((d.vector, d.dar, d.dsisr), (vector::entry(vector::DSI), Some(0x3000_0010), Some(dsisr::SEGMENT)));
    }

    #[test]
    fn every_interrupt_has_its_figure_31_vector() {
        use Interrupt::*;
        let pairs = [
            (DataStorage { dar: 0, dsisr: 0 }, 0x300), (InstructionStorage { srr1_status: 0 }, 0x400),
            (External, 0x500), (Alignment { dar: 0 }, 0x600), (Program { srr1_status: 0 }, 0x700),
            (FpUnavailable, 0x800), (Decrementer, 0x900), (SystemCall, 0xC00),
        ];
        for (i, want) in pairs {
            assert_eq!(vector_of(&i), vector::entry(want), "{i:?}");
            assert_eq!(vector_of(&i) & !vector::ER, want, "{i:?}: the real address is the offset");
        }
    }
}
