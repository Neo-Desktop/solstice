//! The System/38 console as a client sees it.
//!
//! The machine serves its console over a telnet connection by terminal type (`S38-CONSOLE`): not a 5250 stream
//! but the console's own 16 x 64 buffer, its attribute bytes and its AID codes, with the operator panel on the
//! same wire.  This crate is everything a client needs and nothing of how it is shown:
//!
//! - [`core`]: the console itself -- the buffer, the cursor, the fields, the keyboard, and an attention key's
//!   read-modified reply ([`core::Console`]).  No I/O, no clock.
//! - [`native`]: the protocol's record bytes, as the client speaks them.
//! - [`net`]: the telnet connection, records in and out ([`net::connect`], [`net::Sender`]).
//! - [`cells`]: the buffer decoded to drawable cells ([`cells::cells`]), shared by every frontend.
//! - [`Session`]: a console driven by the connection -- the host's records applied, the operator's keys replied.
//!
//! A frontend (the terminal client `s38tn`, a window) draws the console and turns its own keys into [`core::Key`]s.

pub mod cells;
pub mod core;
pub mod native;
pub mod net;
mod session;

pub use cells::{cells, Cell};
pub use crate::core::{Aid, Console, Field, Key, COLS, ROWS, SIZE};
pub use session::Session;
