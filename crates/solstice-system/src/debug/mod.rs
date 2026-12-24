//! The debugger: one backend on the emulation thread, reached by its frontends' threads.
//!
//! A [`DebugController`] is the run's (the chassis holds it, from power applied until the run
//! ends) and is only ever touched on the emulation thread.  A frontend -- the GDB remote
//! protocol's server, the native JSON API's -- holds a [`DebugHandle`], attaches as the one
//! controlling [`DebugClient`] and sends typed [`Command`]s over a channel; each is answered by
//! a [`Reply`] or a [`DebugError`].  The frontends never touch the machine.
//!
//! The machine pauses between two instructions: at an execute breakpoint (before its
//! instruction), at the controlling client's interrupt, after a step, or before an IPL's first
//! instruction (a client attached with a pause between IPLs).  The interrupt is a shared flag, distinct from the run's stop,
//! read where the processor already calls out: at the service tick (every 4096 instructions at
//! most) and between laps, so a run costs no instruction-loop test for it; the lap ends at the
//! next instruction boundary and the pause is taken there.  A pause is not a stop: no STOP block, no power-off, nothing torn
//! down, no instruction executed and the instruction clock still ([`service`] says what a pause
//! freezes).  Breakpoints are the processor's own callout sites, by effective or real address,
//! armed beside the observers' (and never by writing guest memory); resuming from one executes
//! its instruction without calling out again.
//!
//! * [`protocol`] -- the commands, replies, states, breakpoints and the stop record
//! * [`handle`] -- the client side: attach, send, interrupt, wait for a pause
//! * [`controller`] -- the controller and the execution of the core's commands
//! * [`service`] -- the controller in the run: the callout, the pause loop, the step
//! * [`families`] -- the command families beyond the core's
//! * [`gdb`] -- the GDB remote protocol's server
//! * [`native`] -- the native JSON API's endpoint and the `solstice debug` client
//! * [`numbers`] -- how a client writes a number (addresses hex, counts decimal)
//! * [`options`] -- the machine file's `[debug]` table, validated; [`discovery`] -- the endpoint and token files
//!
//! docs/debugger.md is the user's guide: the `[debug]` table, the endpoints, the requests and the records.

pub mod controller;
pub mod discovery;
pub mod families;
pub mod frontends;
pub mod gdb;
pub mod handle;
pub mod native;
pub mod numbers;
pub mod options;
pub mod protocol;
pub mod service;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod core_tests;
#[cfg(test)]
mod taint_tests;
#[cfg(test)]
mod pause_tests;

pub use controller::{condition_holds, parse_compare, Cx, DebugController, Frontend, DEFAULT_STOP_REGISTERS, READ_MAX};
pub use handle::{DebugClient, DebugHandle};
pub use options::{DebugOptions, DiskWrites};
pub use protocol::*;
