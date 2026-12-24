//! **solstice-cpu-mcs51** -- an MCS-51 microcontroller (the 8031 and 8051): the instruction set
//! with Intel's machine-cycle counts, the internal RAM and special function registers, timers 0
//! and 1, the serial port, the two-level interrupt system and the IDLE and POWER DOWN modes.
//!
//! The chip runs against a [`Ports`] the board provides: its external program memory, its
//! external data memory (`MOVX`) and the pins of its four ports.  A port read by an instruction
//! sees the pins, whose levels the board gives from the chip's latch and what it drives itself;
//! the read-modify-write instructions read the latch, as the chip does.
//!
//! Time is counted in machine cycles (twelve oscillator periods): [`Mcs51::step`] returns the
//! cycles an instruction took, and the timers and the serial port have moved on by as many.

mod cpu;
mod peripherals;

pub use cpu::{Char, Mcs51, Mode, Port, Ports, Stop, Unanswered};
pub use peripherals::Busy;

/// Special function register addresses.
pub mod sfr {
    pub const P0: u8 = 0x80;
    pub const SP: u8 = 0x81;
    pub const DPL: u8 = 0x82;
    pub const DPH: u8 = 0x83;
    pub const PCON: u8 = 0x87;
    pub const TCON: u8 = 0x88;
    pub const TMOD: u8 = 0x89;
    pub const TL0: u8 = 0x8A;
    pub const TL1: u8 = 0x8B;
    pub const TH0: u8 = 0x8C;
    pub const TH1: u8 = 0x8D;
    pub const P1: u8 = 0x90;
    pub const SCON: u8 = 0x98;
    pub const SBUF: u8 = 0x99;
    pub const P2: u8 = 0xA0;
    pub const IE: u8 = 0xA8;
    pub const P3: u8 = 0xB0;
    pub const IP: u8 = 0xB8;
    pub const PSW: u8 = 0xD0;
    pub const ACC: u8 = 0xE0;
    pub const B: u8 = 0xF0;

    /// Whether the 8051 has a register at `addr` (0x80-0xFF).
    pub fn exists(addr: u8) -> bool {
        matches!(addr, 0x80..=0x83 | 0x87..=0x8D | 0x90 | 0x98 | 0x99 | 0xA0 | 0xA8 | 0xB0 | 0xB8 | 0xD0 | 0xE0 | 0xF0)
    }
}
