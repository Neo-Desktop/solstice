//! **solstice-machine-ppcas** -- the PowerPC AS machine: what is particular to a machine built
//! around the PowerPC AS processor (`solstice-cpu-ppcas`), over the generic machine
//! (`solstice-machine`).
//!
//! `solstice-cpu-ppcas` executes and reports; it never vectors on its own account.  Everything
//! between "the processor raised a condition" and "the guest is running its handler" that is
//! PowerPC is here: [`classify`] says what an interrupt is, [`deliver`] composes it, [`policy`]
//! decides what to do with it, and [`services`] answers in place what the machine answers in
//! place (a direct-store access, a reserved-opcode word).  [`PowerPcAs`] is all of it as the
//! machine's model (`solstice_processor::MachineModel`): the machine asks it at every crossing
//! and performs what it asks for (the bus, the idle service).  **It DECIDES and COMPOSES**: the
//! register writes are the processor's (`Cpu::deliver`, through `Processor::post`) and the
//! narration is the system's.
//!
//! [`machine`] is the machine as the system holds it: [`Machine`], the generic machine over
//! this processor and model, and [`PowerPcMachine`], its PowerPC methods -- the registers by
//! name, the translation probe, the instruments, the clock's PowerPC cells, the interrupt
//! controller's register block.  [`Ledgers`] is the processor's ledgers, read-only.
//!
//! Like the machine, this crate knows no operating-system image.

pub mod classify;
pub mod deliver;
pub mod ledgers;
pub mod machine;
pub mod model;
pub mod policy;
pub mod services;

pub use classify::{classify, Classified, NotDelivered};
pub use deliver::{compose, msr_on_interrupt, vector_of, Delivery};
pub use ledgers::Ledgers;
pub use machine::{Machine, PowerPcMachine, Register};
pub use model::{PowerPcAs, TrapRecord};
pub use policy::{decide, Policy, StopReason, Verdict};
pub use services::{escape_of, DirectStore, DsAccess, Escape, EscapeCensus, Port, PortOp, Route};

/// The processor: the PowerPC AS interpreter.
pub use solstice_cpu_ppcas::Cpu;
/// The processor crate, for the host debugger's diagnostics (its data watch, its page-table walk).
pub use solstice_cpu_ppcas as cpu;
/// The processor's own types a holder of the machine reads: why it called out, an armed
/// site, its idle recognition and the ledger of it.
pub use solstice_cpu_ppcas::callout::CalloutWhy;
pub use solstice_cpu_ppcas::idle::{Abandon, HintSpinLedger, IdleRecognition, Unlearned};
pub use solstice_cpu_ppcas::HotSite;
/// The interrupt vectors, and the E=R form an interrupt enters at.
pub use solstice_cpu_ppcas::regs::vector;

/// The machine's processor and model implement the traits (checked at compile time).
const _: fn() = || {
    fn model<P: solstice_processor::Processor, M: solstice_processor::MachineModel<P>>() {}
    model::<Cpu, PowerPcAs>();
};
