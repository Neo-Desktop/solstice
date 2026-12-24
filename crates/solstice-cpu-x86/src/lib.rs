//! **solstice-cpu-x86** -- the 16-bit x86 of a twinax workstation controller board: an 80286 in
//! real mode.  The controller's licensed internal code is x86 (the 8086 and 80186 instruction set,
//! and one 286 instruction, LIDT, at its cold start); this crate decodes it, disassembles it
//! ([`decode::Text`]) and runs it ([`cpu::Cpu`]) against a [`cpu::Bus`] the board provides.
//!
//! The decoder is one: the disassembler prints what the processor runs.

pub mod cpu;
pub mod decode;

pub use cpu::{Bus, Cpu, Intercept, Stop};
pub use decode::{decode, Insn, Op, Text};

#[cfg(test)]
mod tests;
