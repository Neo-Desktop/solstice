//! The native console protocol's record bytes, as a client speaks them.
//!
//! They are the machine's own (`solstice_machine_impi::s38_console::native`): the client is built on the
//! machine's console device ([`crate::core`]), so it takes the wire's definitions from the same place, and the two
//! sides cannot drift apart.
//!
//! - [`SCREEN`], the whole screen: `SCREEN ver rows cols cur_row cur_col flags buffer[rows*cols]`, the flags
//!   [`FLAG_READ`] (a read is out), [`FLAG_LOCKED`] (the keyboard is locked), [`FLAG_ALARM`] (the audible alarm
//!   is on) and [`FLAG_ATTENTION`] (the Attention indicator is lit).
//! - [`WRITE`], a write command the host relays: `WRITE cr[6] stream`.
//! - [`READ`], a read began: `READ cr[..]`; [`READ_END`], it ended: `READ_END how`,
//!   [`BY_CANCEL`] when the read was cancelled.
//! - [`REPLY`], an attention key's reply the client sends: `REPLY aid cursor_row cursor_col fields...`.
//! - [`SYS_REQ`], System Request, a record of its own.

pub use solstice_machine_impi::s38_console::native::{BY_CANCEL, FLAG_ALARM, FLAG_ATTENTION, FLAG_LOCKED, FLAG_READ, READ, READ_END, REPLY, SCREEN, SYS_REQ, TERMINAL_TYPE, VERSION, WRITE};
