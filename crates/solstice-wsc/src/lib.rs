//! **solstice-wsc** -- a twinax workstation controller board.  The controller's own code (load
//! A0300000, 16-bit x86) runs on the emulated 80286 of `solstice-cpu-x86`; this crate is the
//! rest of the board as that code sees it, and the display stations on the board's twinax ports.
//!
//! What the board is, as the controller's code uses it (inferred from that code):
//!
//! | linear | what |
//! |---|---|
//! | 00000-EFFFF | RAM.  The controller's code is loaded at 44000-7FFFF (480 pages of 512 bytes) |
//! | F0000-F00FF | the **bus mailbox**: outbound class F0002, unit F0003, data F0004-F000F, send by writing word F00FC = 0; inbound 16-byte slots 1-3 at F0010/20/30 (class at +3, data from +4), taken in turn, their full flags F00EE+2n; the status word F00FE (high byte: slot n full 0x01/0x02/0x04, 0x08 send done; low byte 0x20 an event) |
//! | F1000-F10FF | the **twinax line device**: status F1000 (0x20 = a chain completed), command F1002 (01 run the chain at F1004, a paragraph, big-endian; 03, 05 other commands, done when F100E bit 0x80 is set) |
//! | F2000-F20FF | the DMA mover: card address (F2004 nibble << 16 \| F2000), length F2002, direction F2005 bit 0; the system address is F0080-F0083; writing F0084 = 0 starts it ([`board::Dma`]) |
//! | F3000-F30FF | interrupt control |
//! | F7000-F7FFF | the board's store (RAM) |
//! | F8000-FFFFF | the board ROM, which is not available: its services are carried out here |
//!
//! **Entries and interrupts.**  The ROM far-calls the load's cold start, 7000:D800 (it ends in
//! RETF), then enters the main entry, 7000:E000.  The code installs INT 35h (the line device) and 37h
//! (the timer).  The bus mailbox's handler, 5000:6000 (an IRET routine, the load's third entry
//! stub), is the ROM's to vector: this board puts it on [`BUS_VECTOR`].
//!
//! **ROM services** the code calls: F000:F274 far copy (a byte count in a word, far source, far
//! destination; the callee pops 10 bytes), F000:EE00 read word n of the card's store (pops 2).  F000:E200 and the abend
//! exits (F364, F3BE, F500, F580, F5C0) end the card: the run stops, naming them.

pub mod board;
pub mod glass;
pub mod line;
pub mod remote;

pub use board::{Dma, Event, Wsc, BUS_VECTOR, LINE_VECTOR, LOAD_PAGES, TIMER_VECTOR};
