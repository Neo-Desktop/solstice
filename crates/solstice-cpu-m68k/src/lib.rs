//! **solstice-cpu-m68k** -- the MC68000 of an I/O processor card.  The licensed internal code of
//! the communications and LAN I/O processors is 68000 code (the 68000 instruction set and the
//! 68000's exception frames: six bytes, fourteen for a bus or address error); this crate decodes
//! it ([`decode::decode`]), disassembles it ([`decode::Text`]) and runs it ([`cpu::Cpu`]) against
//! a [`cpu::Bus`] the card provides.
//!
//! The decoder is one: the disassembler prints what the processor runs.

pub mod cpu;
pub mod decode;

pub use cpu::{Bus, BusError, Cpu, Stop, Vector};
pub use decode::{decode, Cond, Ea, Index, Insn, Op, Size, Text};

#[cfg(test)]
mod tests;
