//! The 64-byte bus operation block `0D r,7` / `0D r,8` hands the bus, as the bridge reads it, and
//! the big-endian field readers the bridge and the units share.

pub(crate) use solstice_cpu_impi::system::hex;
use solstice_cpu_impi::address::VirtualAddress;

pub(crate) fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

pub(crate) fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

pub(crate) fn be48(b: &[u8]) -> u64 {
    u64::from_be_bytes([0, 0, b[0], b[1], b[2], b[3], b[4], b[5]])
}

/// Port (class) `C0`: the bus transport's messages (the BUIP, an IOP's storage request and
/// STORAGE AVAILABLE, the IOP-originated requests): the bus crate's.
pub(crate) use solstice_bus::wire::BTM_CLASS as TRANSPORT_CLASS;

/// The block's command byte (`+0xC`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BusCommand {
    /// `01`: an IPCF request (the message's real address at `+0x24`).
    Request,
    /// `02` / `42`: a message to a unit (port `+0xD`, unit `+0xE`, 12 bytes at `+0x20`), or a
    /// direct select to a card position.
    Message,
    /// `03`: a transfer between main store and the unit's (the SP's) storage.
    UnitStorage,
    /// `86`: a BCU register operation (a read when the data byte's low nibble is A).
    Bcu,
    /// Anything else (`84`, a BCU register write, among them): nothing to model.
    Other,
}

/// Which command bytes are a message to a unit: OS/400 V2's and V3's bus managers send `02` and
/// `42`; V1's sends `82` too (its first is its message to the service processor at the IPL).
/// As the system declares it, else `V2`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MessageCommands {
    /// `02`, `42` and `82` (V1)
    V1,
    /// `02` and `42` (V2, V3)
    #[default]
    V2,
}

impl BusCommand {
    pub(crate) fn of(byte: u8, messages: MessageCommands) -> BusCommand {
        match byte {
            0x01 => BusCommand::Request,
            0x02 | 0x42 => BusCommand::Message,
            0x82 if messages == MessageCommands::V1 => BusCommand::Message,
            0x03 => BusCommand::UnitStorage,
            0x86 => BusCommand::Bcu,
            _ => BusCommand::Other,
        }
    }
}

/// The operation block's fields.
#[derive(Clone, Copy)]
pub(crate) struct OpBlock<'a>(pub(crate) &'a [u8; 0x40]);

impl OpBlock<'_> {
    /// `+0xC`, as the block carries it.
    pub(crate) fn command_byte(&self) -> u8 {
        self.0[0xC]
    }

    pub(crate) fn command(&self, messages: MessageCommands) -> BusCommand {
        BusCommand::of(self.command_byte(), messages)
    }

    /// `+0xD`: a message's port (class).
    pub(crate) fn port(&self) -> u8 {
        self.0[0xD]
    }

    /// `+0xD` bit 0x80 of a command 03: main store to the unit (read from VLIC's use).
    pub(crate) fn to_unit(self) -> bool {
        self.0[0xD] & 0x80 != 0
    }

    /// `+0xE`: the bus unit a message or a request is for.
    pub(crate) fn unit(&self) -> u8 {
        self.0[0xE]
    }

    /// `+0x12`: the SRQ (virtual) an asynchronous request's op-end goes to.
    pub(crate) fn srq(&self) -> VirtualAddress {
        VirtualAddress::new(be48(&self.0[0x12..0x18]))
    }

    /// `+0x20..+0x2C`: a message's 12 bytes (the function at byte 3).
    pub(crate) fn data(&self) -> [u8; 12] {
        self.0[0x20..0x2C].try_into().unwrap()
    }

    /// `+0x20`: a direct select's card-position mask.
    pub(crate) fn select_mask(&self) -> u16 {
        be16(&self.0[0x20..0x22])
    }

    /// `+0x22`: a BCU operation's data area (virtual).
    pub(crate) fn data_area(&self) -> VirtualAddress {
        VirtualAddress::new(be48(&self.0[0x22..0x28]))
    }

    /// A command 03's main-store address (`+0x20`), length (`+0x26`) and unit-storage address
    /// (`+0x28`).
    pub(crate) fn unit_transfer(&self) -> (VirtualAddress, usize, usize) {
        (VirtualAddress::new(be48(&self.0[0x20..0x26])), be16(&self.0[0x26..0x28]) as usize, be32(&self.0[0x28..0x2C]) as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Command 82 is a message where the system declares V1's commands, and nothing to model
    /// otherwise; 02 and 42 are messages either way.
    #[test]
    fn command_82_is_a_message_where_the_system_declares_it() {
        assert_eq!(BusCommand::of(0x82, MessageCommands::V1), BusCommand::Message);
        assert_eq!(BusCommand::of(0x82, MessageCommands::V2), BusCommand::Other);
        for messages in [MessageCommands::V1, MessageCommands::V2] {
            assert_eq!((BusCommand::of(0x02, messages), BusCommand::of(0x42, messages)), (BusCommand::Message, BusCommand::Message));
            assert_eq!((BusCommand::of(0x01, messages), BusCommand::of(0x86, messages)), (BusCommand::Request, BusCommand::Bcu));
        }
    }
}
