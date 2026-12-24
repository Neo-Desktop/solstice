//! How a step ends when the instruction did not simply complete, and the interrupts
//! the surrounding machine can ask the processor to take.
//!
//! The processor never vectors on its own account.  A condition that would raise an
//! interrupt on hardware is returned to the caller as a [`Trap`], with the program
//! counter still naming the instruction that raised it; the machine decides what to do
//! (service the access, deliver the interrupt with [`crate::Cpu::deliver`], or stop).
//! This keeps every exceptional event a named value the caller must handle, and lets a
//! host implement policies -- I/O space, environment escapes, diagnostic stops -- outside
//! the interpreter.

/// The kind of storage access an address was being used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// An instruction fetch.
    Fetch,
    /// A data read.
    Load,
    /// A data write.
    Store,
}

/// Why an instruction did not complete.  `pc` is always the instruction's own address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trap {
    /// A real address no memory answers.  The caller may map the page and retry the
    /// step: nothing of the instruction has taken effect.
    Unmapped { pc: u64, ea: u64, real: u64, access: Access },
    /// A direct-store reference (`EA[0:11] = 0x801`): I/O space, which the machine
    /// services (the E=DS override).
    DirectStore { pc: u64, ea: u64, access: Access },
    /// A translated access with no page-table entry: a data or instruction storage
    /// interrupt.
    PageFault { pc: u64, ea: u64, access: Access },
    /// A translated access whose effective address no SLB entry and no segment-table entry
    /// maps: a data or instruction storage interrupt that says the segment table search failed.
    SegmentFault { pc: u64, ea: u64, access: Access },
    /// A protection violation under translation.
    Protection { pc: u64, ea: u64, access: Access },
    /// Instruction fetch from a no-execute or guarded translated page.
    NoExecute { pc: u64, ea: u64 },
    /// An alignment interrupt.
    Alignment { pc: u64, ea: u64 },
    /// `sc` with the given `LEV`.
    SystemCall { pc: u64, lev: u32 },
    /// A `tw` / `td` / `twi` / `tdi` / `txer` whose condition held (the
    /// trap type of program interrupt).
    TrapInstruction { pc: u64 },
    /// An illegal instruction or an invalid instruction form.
    Illegal { pc: u64, word: u32 },
    /// A privileged instruction executed in problem state.
    Privileged { pc: u64, word: u32 },
    /// A floating-point instruction with `MSR[FP] = 0`.
    FpUnavailable { pc: u64 },
    /// A primary opcode 60 word: the environment-escape family the machine interprets.
    Escape { pc: u64, word: u32 },
    /// The `attn` word: the guest asked the machine to stop.
    Attn { pc: u64 },
    /// An instruction this model does not implement.  Loud by design: nothing is
    /// silently treated as a no-op unless the architecture says it is one.
    Unimplemented { pc: u64, word: u32, what: &'static str },
    /// An effective address whose translation through the segment lookaside buffer needs
    /// something this model does not implement (an entry with `L = 1`).  `why` names it.
    Slb { pc: u64, ea: u64, access: Access, why: &'static str },
}

impl Trap {
    /// The address of the instruction that raised the trap.
    pub fn pc(&self) -> u64 {
        match *self {
            Trap::Unmapped { pc, .. }
            | Trap::DirectStore { pc, .. }
            | Trap::PageFault { pc, .. }
            | Trap::SegmentFault { pc, .. }
            | Trap::Protection { pc, .. }
            | Trap::NoExecute { pc, .. }
            | Trap::Alignment { pc, .. }
            | Trap::SystemCall { pc, .. }
            | Trap::TrapInstruction { pc }
            | Trap::Illegal { pc, .. }
            | Trap::Privileged { pc, .. }
            | Trap::FpUnavailable { pc }
            | Trap::Escape { pc, .. }
            | Trap::Attn { pc }
            | Trap::Unimplemented { pc, .. }
            | Trap::Slb { pc, .. } => pc,
        }
    }

    /// A stable, machine-readable name for the variant.
    pub fn kind(&self) -> &'static str {
        match self {
            Trap::Unmapped { .. } => "unmapped",
            Trap::DirectStore { .. } => "direct_store",
            Trap::PageFault { .. } => "page_fault",
            Trap::SegmentFault { .. } => "segment_fault",
            Trap::Protection { .. } => "protection",
            Trap::NoExecute { .. } => "no_execute",
            Trap::Alignment { .. } => "alignment",
            Trap::SystemCall { .. } => "system_call",
            Trap::TrapInstruction { .. } => "trap",
            Trap::Illegal { .. } => "illegal",
            Trap::Privileged { .. } => "privileged",
            Trap::FpUnavailable { .. } => "fp_unavailable",
            Trap::Escape { .. } => "escape",
            Trap::Attn { .. } => "attn",
            Trap::Unimplemented { .. } => "unimplemented",
            Trap::Slb { .. } => "slb",
        }
    }
}

/// An interrupt the machine asks the processor to take.  The caller
/// supplies what `SRR0` receives, because whether that is the faulting instruction or the
/// one after it depends on the interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupt {
    /// Data storage interrupt: `DAR` and `DSISR` are set from the fields.
    DataStorage { dar: u64, dsisr: u64 },
    /// Instruction storage interrupt: the status bits are ORed into `SRR1`.
    InstructionStorage { srr1_status: u64 },
    /// External interrupt.
    External,
    /// Alignment interrupt: `DAR` is set from the field.
    Alignment { dar: u64 },
    /// Program interrupt: the cause bits (see [`crate::regs::srr1`]) are ORed into `SRR1`.
    Program { srr1_status: u64 },
    /// Floating-point unavailable interrupt.
    FpUnavailable,
    /// Decrementer interrupt.
    Decrementer,
    /// System call interrupt.
    SystemCall,
}

/// Why [`crate::Cpu::run`] returned to its caller: the processor-generic exit
/// (`solstice_processor::Exit`) over this processor's [`Trap`].  `Idle` is the hint-spin idle
/// recognised (`crate::idle`) -- serve the idle until the time base reaches `deadline`; the
/// program counter is `pc`, the loop's anchor, whose instruction has NOT executed.
pub type Exit = solstice_processor::Exit<Trap>;
