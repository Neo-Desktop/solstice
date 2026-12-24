//! The S/38's channel as the processor's OU tasks see it (SC21-9037-03 ch.7): the operation
//! blocks an ORE carries, the OU status (BSTAT) the task puts back in the ORE, and the
//! [`Channel`] seam behind which the machine's adapters (the SCA, the console's workstation
//! adapter, ...) carry out a FOB's command.
//!
//! **What is modelled.**  The OU task's own procedure (in `s38.rs`) receives an ORE, hands each
//! operation block to the channel, stores the BSTAT and returns the ORE to the I/O manager.  A
//! FOB completes inside the OU task's step: the I/O resolved address registers, the I/O event
//! stack and handler, the QCT event stack and its SRC (p.7-29..7-41) are not modelled; the
//! channel reads and writes the FOB's data through [`ChannelIo`] at the FOB's data address.

use crate::address::{Step, VirtualAddress};

/// An operation block's type code (byte 0, SC21 p.7-14..7-25).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObType {
    /// `C6` function operation block: a command for the device.
    Fob,
    /// `C1` address operation block: modifies an address register / a FOB data address.
    Aob,
    /// `D3` loop operation block: repeats part of an operation program.
    Lob,
    /// `D4` message operation block: an implicit SENDM or SENDC.
    Mob,
    /// `D7` program operation block: runs an operation program.
    Pob,
}

impl ObType {
    /// The manual's name: FOB, AOB, LOB, MOB, POB.
    pub const fn name(self) -> &'static str {
        match self {
            ObType::Fob => "FOB",
            ObType::Aob => "AOB",
            ObType::Lob => "LOB",
            ObType::Mob => "MOB",
            ObType::Pob => "POB",
        }
    }

    /// The type a block's byte 0 names, `None` for a code the manual does not define.
    pub fn of(code: u8) -> Option<ObType> {
        Some(match code {
            0xC6 => ObType::Fob,
            0xC1 => ObType::Aob,
            0xD3 => ObType::Lob,
            0xD4 => ObType::Mob,
            0xD7 => ObType::Pob,
            _ => return None,
        })
    }
}

/// A 16-byte operation block as the OU task fetched it, and where (byte 0 its type code).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperationBlock {
    pub at: VirtualAddress,
    pub bytes: [u8; 16],
}

impl OperationBlock {
    /// Byte 1, the control field.
    pub fn control(&self) -> u8 {
        self.bytes[1]
    }
    /// Control bit 0: the last OB of an operation program (FOB, AOB, LOB, MOB).
    pub fn end_of_program(&self) -> bool {
        self.control() & 0x80 != 0
    }
    /// The 6-byte address at +2 (a FOB's data address, a POB's current OB address).
    pub fn address(&self) -> VirtualAddress {
        let b = &self.bytes;
        VirtualAddress::new(u64::from_be_bytes([0, 0, b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
}

/// A FOB (SC21 p.7-17..7-20): `C6`, control, data address, OU, command, command/response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fob(pub OperationBlock);

impl Fob {
    /// +8: the operational unit number (modifier 2 bits, group 2, device 4; p.7-9).
    pub fn ou(&self) -> u8 {
        self.0.bytes[8]
    }
    /// +9: the command: bits 0-4 device dependent, bit 5 control, 6 read, 7 write.
    pub fn command(&self) -> u8 {
        self.0.bytes[9]
    }
    /// Command bit 6: a transfer from the device into main storage.
    pub fn reads(&self) -> bool {
        self.command() & 0x02 != 0
    }
    /// Command bit 7: a transfer from main storage to the device.
    pub fn writes(&self) -> bool {
        self.command() & 0x01 != 0
    }
    /// Control bit 4: the data address is to be resolved (the FOB has data).
    pub fn sets_data_address(&self) -> bool {
        self.0.control() & 0x08 != 0
    }
    /// Control bit 5: the data address names an ALE stack (page chaining).
    pub fn page_chaining(&self) -> bool {
        self.0.control() & 0x04 != 0
    }
    /// +2..7: the data address.
    pub fn data(&self) -> VirtualAddress {
        self.0.address()
    }
    /// +A..F: the command/response field (device and command dependent; in the second format
    /// +C..F is the FSTAT the device stores).
    pub fn command_response(&self) -> [u8; 6] {
        self.0.bytes[10..16].try_into().expect("6 bytes")
    }
}

/// The OU status the OU task stores at ORE+E (SC21 p.7-12/7-13, 7-42): byte E bit 1
/// operation program error, 4 I/O exception, 5 command reject, 6 I/O error, 7 command
/// complete; byte F the device status (or the operation program error code).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bstat(pub u16);

impl Bstat {
    /// Command complete, no device status.
    pub const COMPLETE: Bstat = Bstat(0x0100);
    /// Command reject.
    pub const REJECT: Bstat = Bstat(0x0400);
    /// An operation program error with code `code` in byte F.
    pub const fn program_error(code: u8) -> Bstat {
        Bstat(0x4000 | code as u16)
    }
    /// Whether the command completed.
    pub fn complete(self) -> bool {
        self.0 & 0x0100 != 0
    }
}

/// How a FOB ended when the channel took it: complete with its OU status, or pending: the
/// device answers later (a Read Modified waits for the operator's AID key), and the machine
/// tells the processor with `SysImpi::channel_event`; the OU task then asks [`Channel::poll`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FobEnd {
    Complete(Bstat),
    Pending,
}

/// Why a channel cannot carry out an operation block: the run stops there (`Halt::NotInArch`),
/// naming it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelStop(pub String);

/// What the processor gives a channel while it carries out an operation block: main storage
/// at the block's addresses (V=R, or a translated address once S/38 translation is modelled),
/// the trace, and the operator log.
pub trait ChannelIo {
    /// The steps retired.
    fn steps(&self) -> Step;
    /// The machine's time, in TOD units (bit 51 = 1 µs, SC21-9037-03 p.9-4) from an origin of no
    /// meaning, which a device that ends a command after a time measures against (the wall's
    /// time under `[clock] source = host`, the instructions' and the wait state's under
    /// `instructions`).  Not the time of day: a SETTOD does not move it.
    fn time(&self) -> u64;
    /// `n` bytes at `va` (a FOB's data), or why not (an address the processor cannot reach).
    fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, ChannelStop>;
    /// `data` into storage at `va` (a read command's transfer).
    fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), ChannelStop>;
    /// Whether the run is traced.
    fn tracing(&self) -> bool;
    /// A line in the trace.
    fn trace(&mut self, text: &str);
    /// A line in the operator log (the machine's events): what a panel or console shows.
    fn operator(&mut self, text: &str);
    /// The OU task's I/O resolved address register `plus` above its data register (QCT+3), as
    /// an AOB last loaded it; `None` when never loaded (SC21 p.7-20, 7-41).
    fn io_rar(&mut self, _plus: u8) -> Option<VirtualAddress> {
        None
    }
    /// End the run's lap after this instruction, so the host takes what the unit did at this
    /// step and not at the lap's end (the system's power off: nothing after it runs).
    fn end_lap(&mut self) {}

    /// The ORE the OU task holds (B(B)), whose operation block this is; `None` outside an OU
    /// task.  A unit whose command answers in the ORE itself writes there.
    fn ore(&mut self) -> Option<VirtualAddress> {
        None
    }
}

/// The channel and its adapters below the OU tasks: the machine's devices.  One method per
/// operation block type the OU task hands down; a FOB is the device's, the others are what the
/// channel does in place (address modification, loops, implicit sends) and are refused until a
/// program needs them.
pub trait Channel {
    /// Carry out FOB `fob` for operational unit `fob.ou()`: its command, with its data at
    /// `fob.data()` through `io`; the OU status for the ORE.
    fn fob(&mut self, fob: &Fob, io: &mut dyn ChannelIo) -> Result<FobEnd, ChannelStop>;
    /// The FOB `fob` left pending: its OU status when the device has ended it, `None` while it
    /// has not.
    fn poll(&mut self, fob: &Fob, _io: &mut dyn ChannelIo) -> Result<Option<Bstat>, ChannelStop> {
        Err(ChannelStop(format!("OU {:02X}: no FOB of this channel is pending", fob.ou())))
    }
    /// Whether a device ended a pending FOB as a side effect of the command just carried out
    /// (a Cancel ends the outstanding read at once), or raised an attention: the OU task then
    /// raises the I/O event before the next instruction, as the hardware's channel would.
    fn take_event(&mut self) -> bool {
        false
    }
    /// Whether the unit starts FOB `fob` now.  A unit that owes the program the status of an
    /// exception takes nothing but the sense that collects it; the OU task leaves its other
    /// OREs queued, in order, until then.
    fn takes(&self, _fob: &Fob) -> bool {
        true
    }
    /// An AOB (`C1`, p.7-21).
    fn aob(&mut self, ob: &OperationBlock, _io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        Err(ChannelStop(format!("AOB at {}: address operation blocks are not modelled", ob.at)))
    }
    /// An LOB (`D3`, p.7-23).
    fn lob(&mut self, ob: &OperationBlock, _io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        Err(ChannelStop(format!("LOB at {}: loop operation blocks are not modelled", ob.at)))
    }
    /// An MOB (`D4`, p.7-24).
    fn mob(&mut self, ob: &OperationBlock, _io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        Err(ChannelStop(format!("MOB at {}: message operation blocks are not modelled", ob.at)))
    }
}
