//! **solstice-lan-iop** -- a LAN I/O processor card as hardware: a 68000
//! ([`solstice_cpu_m68k`]), the card's storage, its boot ROM and its devices.  The card runs
//! its own code: the ROM image is the user's, read at run time, and the system loads the rest
//! as it loads any I/O processor.
//!
//! [`board::Board`] is the card as the processor sees it.  So far it carries the ROM through
//! the first of its power-on tests; the bus adapter's message path and the Ethernet controller
//! are not here yet.

pub mod board;
pub mod i82596;
pub mod line;
pub mod llc2;
pub mod sdlc;

pub use board::{Absent, Attached, Board, RomError, System};
