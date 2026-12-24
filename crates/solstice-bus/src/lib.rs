//! **solstice-bus** — the SPD bus, its IOMMU, its interrupt stack and the IPCF
//! request lifecycle, as a library that knows nothing about disks, displays or
//! a CPU.
//!
//! This crate is the wire and only the wire.  It depends on nothing in the
//! workspace, and `cargo test` exercises the whole of it against a plain
//! byte-vector memory with no CPU anywhere.
//!
//! The rules it exists to enforce, so that the bus is tied to no particular
//! operating-system image or layout:
//!
//! * the only addresses it can name are ones the hardware hands it — a
//!   TCE-translated token, a ring slot inside the base the host programmed, or
//!   a descriptor buffer derived from the first (see [`mem::Real`]); on the CISC
//!   machine's bus, which has no IOMMU, a request descriptor's real address
//!   ([`cisc`]);
//! * every value it asserts rather than derives is a [`declared::Declared`]
//!   carrying its source, printable as one table;
//! * it never calls up: effects leave through [`sink::Outbox`], deadlines
//!   through [`sink::Scheduler`], in guest steps.

pub mod access;
pub mod bus;
pub mod cisc;
pub mod declared;
pub mod ioa;
pub mod iommu;
pub mod ipcf;
pub mod mem;
pub mod ring;
pub mod rrcb;
pub mod sink;
pub mod spunit;
pub mod wire;

pub use bus::{CardIop, Iop, RequestKey, SpdBus};
pub use declared::Declared;
pub use ioa::{Command, Completion, ConsoleEvent, InboundRecord, Ioa, LastResortIoa, Note, Notes, Outcome, Reply, WriteKind};
pub use iommu::{IoAddress, Iommu, IommuFault, Window};
pub use ipcf::{Connection, Connections, ServiceSelector};
pub use mem::{FlatMemory, GuestMemory, MemError, Real};
pub use rrcb::{DataIn, DataSource, Rrcb};
pub use sink::{Decline, Event, Halt, Outbox, Provenance, Scheduler};
pub use spunit::{CeAck, CeAnswer, CeMessageBytes, ServiceProcessorUnit, SpAddress, SpStorageRead, SpTakes, SpUnit};
pub use wire::{Addressee, BusUnit, DirectSelect, Doorbell, Form, VioAddress};
