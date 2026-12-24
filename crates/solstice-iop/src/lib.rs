//! **solstice-iop** — the controllers: what a CCIOA command block MEANS, and
//! what the IOP declares about itself.
//!
//! This crate sits between `solstice-bus` (the wire, which knows nothing about
//! disks) and `solstice-devices` (the units, which know nothing about RRCBs).
//! It implements [`solstice_bus::Ioa`]: it is handed a decoded
//! [`solstice_bus::Command`] and a [`solstice_bus::DataIn`] sink, and it answers
//! with an [`solstice_bus::Outcome`].  It cannot name a guest address — there
//! is no constructor for one outside `solstice-bus` — which keeps the
//! controllers independent of any particular image.
//!
//! * [`storage`] — [`StorageIoa`], the 6607 disk and 6320 optical command set.
//!   The `0x0200`/`0x1001` opcode collision is resolved by binding each IPCF
//!   connection to its unit at its first unit-specific command.
//! * [`declarations`] — the payloads the IOP asserts: the `0x0332` Resource
//!   Scan Table GENERATED FROM A [`Topology`], the `0x0330` VPD record, and the
//!   `0x1100` Read-DASD-Parameters record (derived from the unit's geometry).
//!   Every asserted byte is a [`solstice_bus::Declared`] carrying its source,
//!   and [`declarations::declarations`] prints the whole set for the run banner.
//! * [`workstation`] — [`WorkstationIoa`], the 2746 twinax controller: the
//!   station lifecycle, the SNA session table keyed by LSID, and the inbound
//!   queue.  It reads no guest object; an inbound record's addressing (the pool
//!   page its buffer is written into, and the router key) is the bus's to fill.
//! * [`testing`] — fake units implementing the device traits.  Test fixtures
//!   only; no run constructs them.
//!
//! **Two rules are visible in the code.**  A command this crate cannot decode
//! returns [`solstice_bus::Outcome::Halt`] with the code and the block bytes, and
//! so does a value in an undecoded field that no known builder produces.  And a
//! field whose meaning is not decoded is answered as a DECLARED ZERO whose source
//! says "not decoded" — never as an invention.

pub mod acme;
pub mod control;
pub mod declarations;
pub mod lan;
pub mod storage;
pub mod testing;
pub mod workstation;

pub use control::IopControlIoa;
pub use declarations::{
    dasd_parms_record, declarations, optical_parms_record, query_record, vpd_reply,
    DeclarationError, Resource, Topology,
};
pub use storage::{Initialize, Skip, StorageIoa};
pub use workstation::{
    buffer_len, compose_buffer, InboundBuffer, LuKind, LuState, Piu, Station, WorkstationIoa,
};
