//! The native debug API: newline-delimited JSON over TCP on its own endpoint (`[debug] api_listen`),
//! authenticated by the session's token, and `solstice debug`, its command-line client.
//!
//! * [`server`] -- the endpoint: the hello, the token, the lines
//! * [`ops`] -- the requests (`attach`, `continue`, `break.add`, a family's `watch.add` ...)
//! * [`args`] -- a request's numbers, registers and conditions
//! * [`cli`] -- `solstice debug MACHINE ...`

pub mod args;
pub mod cli;
pub mod ops;
pub mod server;
#[cfg(test)]
mod refusal_tests;
#[cfg(test)]
pub(crate) mod tests;
