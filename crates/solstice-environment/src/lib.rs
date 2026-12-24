//! **solstice-environment** — the one crate allowed to know which operating-system image is
//! running.
//!
//! An operating-system image is built to be run under an environment: on hardware, the firmware
//! and the service processor stage it and answer it; IBM's own simulator supplied the same
//! answers from the outside.  Whatever the modelled hardware does not yet supply, this crate
//! supplies, at the image's own sites:
//!
//! * [`placement`]: the load source's objects placed where the image's load table says, and the
//!   IPL declaration, the system unit's VPD, main store and the service processor's records
//!   written into the placed image at the layout's addresses;
//! * [`behaviours`]: the behaviours the image leaves to its environment in the simulator-firmware
//!   mode, the roles of the image profile they are answered at, the interface object and the
//!   static-directory gate;
//! * [`interface`]: the service-processor interface's methods, as roles, and what answers at
//!   each (the guest's registers read, the machine's service processor called, the reply
//!   written back);
//! * [`io_declarations`]: the I/O declarations the processor is handed during IPL;
//! * [`models`]: the models a machine presents, and what each model's machine is;
//! * [`patches`]: the declared patches, printed in the banner and applied at their addresses;
//! * [`sites`]: how a site knows its own code -- armed at its instruction's effective addresses
//!   only, never at the real it was placed at, answered only for its own code, and foreign code
//!   at one of its addresses counted, never answered;
//! * [`s38`]: the System/38 toy image kind (`[machine] image = "s38-toy"`): a flat image at real 0,
//!   on the IMPI processor as `Arch::S38`.
//! * [`cisc`]: the CISC image kind (`[machine] image = "cisc-v3r2-tape"`): V3R2's IML hand-over
//!   from the install tape in place of the RISC placement;
//! * [`Environment`]: one placed image's environment, its answers at the sites, and the seam
//!   ([`Effects`]) through which an answer reaches the system -- its trace, its stop, its front
//!   panel, its service processor's clock and store.
//!
//! Everything here is tied to a release's addresses, so it is kept together, visible, and out of
//! the hardware model.  It shrinks as the hardware grows: when the service processor is reached
//! over the bus the way the hardware does it, that answer leaves this crate for the machine.
//! The crate knows the machine (`solstice-machine`) and the media the image comes from; it does
//! not know the system that runs the machine.

pub mod behaviours;
pub mod cisc;
pub mod interface;
pub mod io_declarations;
pub mod models;
pub mod patches;
pub mod placement;
pub mod s38;
pub mod sites;

mod answers;
mod image;

pub use image::{not_on_the_load_source, Effects, Environment, EnvironmentError, Request};
