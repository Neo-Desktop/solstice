//! solstice-cpu-ppcas: an interpreter for one PowerPC AS processor.
//!
//! PowerPC AS is the 64-bit PowerPC variant with tagged storage that the AS/400 RISC
//! machines implement.  This crate executes its instruction set one word at a time and
//! nothing more: the machine around the processor (memory-mapped devices, direct-store
//! I/O space, the interrupt controller, firmware behaviour) is supplied by the caller
//! through a small number of hooks and by servicing the traps the processor returns.
//!
//! # The reference
//!
//! The semantics follow the PowerPC AS architecture: the user instruction set (registers,
//! the fixed-point, floating-point and branch processors, and what tags active mode adds to
//! them), the virtual environment (storage ordering, cache management, the reservation
//! primitives, the time base) and the operating environment (the machine state register,
//! interrupts, address translation and the page table, the privileged instructions).
//!
//! Where the architecture leaves a result undefined or implementation-dependent, the choice
//! this model makes is stated at the instruction and collected here:
//!
//! | Question | This model |
//! |---|---|
//! | Divide by zero, or the most negative value by -1 | the dividend; `OV` with `OE = 1` |
//! | `mfocrf` with other than one field selected | the target is unchanged |
//! | `mfspr` / `mtspr` of an undefined SPR, privileged | a no-op (0, 4, 5, 6 are illegal on read; 0 on write) |
//! | Writing the time base | ignored; the time base is the instruction count |
//! | Interrupt entry MSR transform | clears `IR`, `DR`, `EE`, `PR`, `FP`, `FE0`, `FE1`, `SE`, `BE`, `PMM`, `RI`, `LE`; sets `SF`; keeps the rest |
//! | Subtract-from-carrying's offset carry | cleared |
//! | The store-conditional reservation | a value compare at the reserved address |
//! | The cache line `dcbz` zeroes | 32 bytes at reset; the machine declares the line it presents (`Cpu::set_dcbz_line`) |
//! | Tag tests | always the tag store's own bit: there is no store-off state and no override |
//! | Tags-active PLS addresses (`EA[0:15] = 0`) | their own virtual address, like every tags-active address: the SLB is not searched |
//! | The segment lookaside buffer | 64 entries; a duplicate ESID answers from the lowest index; an `slbie` of another class leaves the entry valid |
//! | An SLB miss | the segment table at `ASR[0:51]` is searched, whatever `ASR[63]` says; its entry is not written into the SLB |
//! | A miss in both | a data or instruction storage interrupt with DSISR / SRR1 bit 42 set, not a segment interrupt (0x380 / 0x480) |
//! | Large pages (`L = 1`) | no size is modelled: translating through such an entry stops the run |
//! | Every SLB instruction | flushes the whole translation cache |
//! | `slbmfev` / `slbmfee` of an invalid entry | what the entry still holds (V reads 0) |
//! | Instruction fetch from a page whose PP encoding denies all data access | refused with a protection fault |
//! | `sel*`, `txer`, `settag` in tags inactive mode | executed (the architecture makes them illegal) |
//!
//! # Clocks
//!
//! Every clock is a function of the instruction count ([`clock`]), so a run is
//! reproducible instruction for instruction.  The machine may add time-base ticks for
//! idle time it skips.
//!
//! # Layout
//!
//! * [`word`]   -- the instruction word and its fields
//! * [`regs`]   -- the register file and the bit layouts (MSR, XER, SPRs, vectors)
//! * [`mem`]    -- real memory
//! * [`mmu`]    -- effective-to-real translation and the translation cache
//! * [`slb`]    -- the segment lookaside buffer
//! * [`clock`]  -- the time base, decrementer, time of day and interval timer
//! * [`tags`]   -- the tag store: one bit per quadword of real memory
//! * [`trap`]   -- how a step ends, and the interrupts the machine can deliver
//! * [`probes`] -- the instruments
//! * [`host`]   -- when the run loop returns to the machine
//! * [`cpu`]    -- the processor: memory paths, interrupt entry, the step loops
//! * [`exec`]   -- the instructions
//! * [`disasm`] -- the same decode, as a record and as text
//! * [`processor`] -- the processor as the machine sees it (`solstice_processor::Processor`)

pub mod clock;
pub mod cpu;
pub mod disasm;
pub mod exec;
pub mod callout;
pub mod idle;
pub mod mem;
pub mod mmu;
pub mod probes;
pub mod processor;
pub mod regs;
pub mod slb;
pub mod tags;
pub mod trap;
pub mod word;

#[cfg(test)]
mod tests;

pub use cpu::Cpu;
pub use callout::{EaSites, HotSite, BUDGET_ALWAYS, BUDGET_EVERY};
pub use mem::Memory;
pub use regs::Regs;
pub use trap::{Access, Exit, Interrupt, Trap};
pub use word::Word;
