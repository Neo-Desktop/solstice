//! The machine layer: the processor's laps, the bus under it, the service processor, the
//! external line, the clock and the scheduler -- over any processor.
//!
//! The machine is generic over its processor (`P: solstice_processor::Processor`) and over what
//! is particular to that processor family's machine (`M: solstice_processor::MachineModel<P>`):
//! what becomes of a trap the processor hands back -- classified, decided, delivered, serviced
//! in place or handed to the system -- how the external line is presented to it, what its
//! instruments hold.  The model decides; this crate performs what is the machine's: the bus,
//! the idle service, the scheduler, the stop.  The PowerPC AS machine's model and its own
//! methods are `solstice-machine-ppcas`'s.
//!
//! **This crate never writes guest state on its own account.**  [`icp`] holds the presentation
//! controller and the external line and decides when the line is taken; the delivery is the
//! model's, the narration the system's.
//!
//! Machine check and platform errors are not here: they stay the system's events.
//!
//! The machine knows no operating-system image: every address it holds is architected or
//! declared to it.  What an image expects of its environment is `solstice-environment`'s;
//! what declares, operates and observes the machine is `solstice-system`'s.

pub mod buslink;
pub mod busbridge;
pub mod error;
pub mod icp;
pub mod machine;
pub mod sched;
pub mod window;

pub use icp::{ExtHeld, ExtLine, ExtVerdict, Icp, Presentation, Source, Taken};
pub use buslink::BusLink;
pub use machine::Machine;
/// A disc change the guest commanded, as [`Machine::take_guest_media`] tells it.
pub use solstice_iop::storage::GuestMedia;
pub use sched::{ClockPolicy, HostClock, IdleAnswer, IdleLedger, IdleRequest};
pub use window::Window;

#[cfg(test)]
mod generic;
