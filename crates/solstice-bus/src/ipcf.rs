//! IPCF — the Inter-Process Communications Facility: connections, and what a
//! connection is FOR.
//!
//! The open block's halfword at `+0x08`, with `+0x0a` beside it, is a **service
//! selector**: it does not match any resource-table entry key, and it
//! partitions a D IPL's five connections exactly the way the devices do —
//!
//! | `+0x08` | `+0x0a` | the connection turned out to serve |
//! |---|---|---|
//! | `0x0004` | `0x0000` | the 6607 disk |
//! | `0x0008` | `0x0000` | the 6320 optical (twice: one per open) |
//! | `0x0005` | `0x0005` | the IOP's own first connection |
//! | `0x0005` | `0x0003` | the workstation controller, opened right after `0x0aa3` |
//!
//! So a connection is routed to a controller HERE, at open time, from the wire,
//! and two devices may share an opcode.  The encoding's own name is not known;
//! the selectors are named, not interpreted.

use crate::wire::DEFAULT_CONN;

/// The open block's `(+0x08, +0x0a)` pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ServiceSelector {
    pub service: u16,
    pub qualifier: u16,
}

impl ServiceSelector {
    pub const fn new(service: u16, qualifier: u16) -> Self {
        ServiceSelector { service, qualifier }
    }
    /// The selectors a D IPL opens.  Named, not interpreted.
    pub const STORAGE_DISK: ServiceSelector = ServiceSelector::new(0x0004, 0x0000);
    /// The disk's selector on V3R6: its `IoHwDevDasdSioa` opens the disk here (unit = the disk's
    /// key) and sends the same storage commands, `0x1100` Read DASD Parameters first.
    pub const STORAGE_DISK_SIOA: ServiceSelector = ServiceSelector::new(0x0002, 0x0000);
    pub const STORAGE_OPTICAL: ServiceSelector = ServiceSelector::new(0x0008, 0x0000);
    pub const IOP_CONTROL: ServiceSelector = ServiceSelector::new(0x0005, 0x0005);
    pub const WORKSTATION: ServiceSelector = ServiceSelector::new(0x0005, 0x0003);

    /// Read it out of an open block.
    pub fn of_block(block: &[u8]) -> Option<ServiceSelector> {
        let g = |o: usize| block.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
        Some(ServiceSelector { service: g(0x08)?, qualifier: g(0x0a)? })
    }
}

/// The open block's `+0x0e` halfword: the UNIT the connection is for, as the high
/// halfword of the unit's Resource Scan Table key (measured on V4R4: a disk unit
/// with key `0x01010000` opens with `0101` there; the IOP's own open carries
/// `ffff`).  `None` when the block is short; `Some(0)` when the field is zero
/// (an open that names no unit).
pub fn unit_of_block(block: &[u8]) -> Option<u16> {
    block.get(open_block::UNIT..open_block::UNIT + 2).map(|b| u16::from_be_bytes([b[0], b[1]]))
}

/// The open block's fixed fields (every open reads `00280100 0001cXXX ...`).
pub mod open_block {
    /// `+0x00` u16: the block length (`0x0028` on every open seen).
    pub const LEN: usize = 0x00;
    /// `+0x02` u16: the command (`0x0100`).
    pub const CMD: usize = 0x02;
    /// `+0x04` u32: the LOCAL connection token the guest chose (`0x0001c002`…).
    pub const LOCAL: usize = 0x04;
    /// `+0x08`/`+0x0a`: the service selector.
    pub const SERVICE: usize = 0x08;
    /// `+0x0e` u16: the unit, as the high halfword of its Resource Scan Table key.
    pub const UNIT: usize = 0x0e;
    pub const QUALIFIER: usize = 0x0a;
    /// `+0x0e` u32: the activation the connection is opened to -- the id this IOP
    /// answered a `0x0aa3` Activate with (`0xffffffff` on the IOP's own control
    /// connection; 0 where no activation is named).
    pub const ACTIVATION: usize = 0x0e;
}

/// The activation an open names when it is opened to the console's: the console's
/// `0x0aa3` Activates (protocol 0) are answered with no id, so the system holds 0 for
/// them.  The service tools open their own twinax connection this way -- the IOP's
/// `0x0005/0x0005` pair naming activation 0, not the IOP's own `0xffffffff` -- and send
/// the workstation controller's commands on it (a station up first).
pub const CONSOLE_ACTIVATION: u32 = 0;

/// The activation id an open block names (`open_block::ACTIVATION`); `None` when the block is
/// too short to carry one.
pub fn activation_of_block(block: &[u8]) -> Option<u32> {
    block.get(open_block::ACTIVATION..open_block::ACTIVATION + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// IPCF close, on the default connection: controlled / immediate / complete.
/// The connection retires at the `0x2200` Complete.
pub const CLOSE_CONTROLLED: u16 = 0x2000;
pub const CLOSE_IMMEDIATE: u16 = 0x2100;
pub const CLOSE_COMPLETE: u16 = 0x2200;
pub const OPEN: u16 = 0x0100;

pub fn is_close(cmd: u16) -> bool {
    matches!(cmd, CLOSE_CONTROLLED | CLOSE_IMMEDIATE | CLOSE_COMPLETE)
}

/// One live connection.  The record owns what it learned FROM THE WIRE, and
/// nothing read out of the guest's own objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    /// The id WE assigned and handed back in the open reply blob.
    pub id: u32,
    /// The token the guest chose, from the open block `+0x04`.
    pub local: u32,
    pub selector: ServiceSelector,
    /// The activation the open named (`open_block::ACTIVATION`), on a connection opened to
    /// one ([`Connections::open_to`]); 0 on every other.
    pub activation: u32,
    /// Which controller of the unit serves it (an index into the IOP's list).
    pub ioa: Option<usize>,
    pub opened_at: u64,
    pub closing: Option<u64>,
}

/// Every connection of one bus unit.
#[derive(Debug, Default, Clone)]
pub struct Connections {
    live: Vec<Connection>,
    next_id: u32,
}

impl Connections {
    pub fn new() -> Self {
        Connections { live: Vec::new(), next_id: 1 }
    }

    /// Assign the next id.  The guest accepts a small ascending integer; the
    /// reply blob's first word is the only new information it carries.
    pub fn open(&mut self, local: u32, selector: ServiceSelector, ioa: Option<usize>, step: u64) -> u32 {
        self.open_to(local, selector, 0, ioa, step)
    }

    /// [`Connections::open`] for an open to an activation: the connection keeps the
    /// activation it names (`open_block::ACTIVATION`).
    pub fn open_to(
        &mut self,
        local: u32,
        selector: ServiceSelector,
        activation: u32,
        ioa: Option<usize>,
        step: u64,
    ) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.live.push(Connection { id, local, selector, activation, ioa, opened_at: step, closing: None });
        id
    }

    /// Forget every connection: the system started over with the IOP.  Ids keep ascending,
    /// so a record still naming an old connection finds none.
    pub fn clear(&mut self) {
        self.live.clear();
    }

    pub fn get(&self, id: u32) -> Option<&Connection> {
        self.live.iter().find(|c| c.id == id)
    }
    pub fn by_local(&self, local: u32) -> Option<&Connection> {
        self.live.iter().find(|c| c.local == local)
    }
    pub fn closing(&mut self, id: u32, step: u64) {
        if let Some(c) = self.live.iter_mut().find(|c| c.id == id) {
            c.closing = Some(step);
        }
    }
    pub fn retire(&mut self, id: u32) -> Option<Connection> {
        let i = self.live.iter().position(|c| c.id == id)?;
        Some(self.live.remove(i))
    }
    pub fn iter(&self) -> impl Iterator<Item = &Connection> {
        self.live.iter()
    }
    pub fn len(&self) -> usize {
        self.live.len()
    }
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }
    pub fn is_default(conn: u32) -> bool {
        conn == DEFAULT_CONN
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(ServiceSelector { service, qualifier });
solstice_formats::state_struct!(Connection { id, local, selector, activation, ioa, opened_at, closing });
solstice_formats::state_struct!(Connections { live, next_id });

#[cfg(test)]
mod tests {
    use super::*;

    /// The five open blocks of a D IPL, verbatim.
    const OPENS: [(&str, ServiceSelector); 5] = [
        ("00280100 0001c002 00050005 0004ffff", ServiceSelector::IOP_CONTROL),
        ("00280100 0001c003 00040000 00040000", ServiceSelector::STORAGE_DISK),
        ("00280100 0001c004 00080000 00040000", ServiceSelector::STORAGE_OPTICAL),
        ("00280100 0001c005 00050003 00040000", ServiceSelector::WORKSTATION),
        ("00280100 0001c006 00080000 00040000", ServiceSelector::STORAGE_OPTICAL),
    ];

    fn unhex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect()
    }

    #[test]
    fn an_open_block_names_its_activation_only_when_it_is_long_enough_to() {
        let mut b = unhex(OPENS[0].0);
        b.resize(open_block::ACTIVATION, 0);
        b.extend_from_slice(&0xffff_ffffu32.to_be_bytes());
        assert_eq!(activation_of_block(&b), Some(0xffff_ffff));
        assert_eq!(activation_of_block(&b[..open_block::ACTIVATION + 3]), None, "cut inside the field");
        assert_eq!(activation_of_block(&b[..open_block::ACTIVATION]), None);
    }

    #[test]
    fn the_open_blocks_of_a_d_ipl_select_the_devices_they_serve() {
        for (hex, want) in OPENS {
            let b = unhex(hex);
            assert_eq!(b[open_block::CMD..open_block::CMD + 2], 0x0100u16.to_be_bytes());
            assert_eq!(ServiceSelector::of_block(&b), Some(want), "{hex}");
        }
    }

    #[test]
    fn a_short_block_selects_nothing_rather_than_zero() {
        assert_eq!(ServiceSelector::of_block(&[0u8; 8]), None);
    }

    #[test]
    fn connections_are_assigned_ascending_and_retire_at_the_complete() {
        let mut c = Connections::new();
        let a = c.open(0x1c003, ServiceSelector::STORAGE_DISK, Some(0), 100);
        let b = c.open(0x1c004, ServiceSelector::STORAGE_OPTICAL, Some(0), 200);
        assert_eq!((a, b), (1, 2));
        assert_eq!(c.by_local(0x1c004).unwrap().id, 2);
        c.closing(a, 300);
        assert_eq!(c.get(a).unwrap().closing, Some(300));
        assert_eq!(c.retire(a).unwrap().local, 0x1c003);
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn the_close_sequence_is_recognised() {
        assert!(is_close(CLOSE_CONTROLLED) && is_close(CLOSE_IMMEDIATE) && is_close(CLOSE_COMPLETE));
        assert!(!is_close(OPEN));
        assert!(Connections::is_default(0xffff_ffff));
    }
}
