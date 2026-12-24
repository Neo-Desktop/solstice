//! **solstice-devices** — the units themselves: a DASD image and the 6607 unit over it, an optical
//! drive, a tape drive, a generic 5250 display station and the catalog of the stations it can
//! be, a twinax display station at the cable, later a communications line.
//!
//! This crate does not depend on `solstice-bus` and never will.  A device knows
//! nothing about RRCBs, doorbells, TCE tokens or op-end status words: it is
//! sectors, blocks, a screen, or a line, over host-side backing.  The
//! controller (`solstice-iop`) is what turns a command block into a call on one
//! of these traits and the answer back into DATA-IN bytes.

pub mod cow;
pub mod dasd;
pub mod datastream;
pub mod display;
pub mod display5250;
pub mod ethernet;
pub mod fold;
pub mod optical;
pub mod qcow2;
pub mod stations;
pub mod tape;
pub mod text;
pub mod traits;
pub mod twinax_printer;
pub mod twinax_station;

pub use dasd::{DasdImage, DasdUnit};
pub use display::{aid, read_kind_of, sense, Display, Inbound, ReadKind, Rejection, Rendered, RenderedField};
pub use display5250::Display5250;
pub use ethernet::{EthernetPort, FakePort, Mac, Waker};
pub use optical::Optical6320;
pub use stations::{StationModel, UnknownStation, STATIONS};
pub use tape::{volume_id_of as tape_volume_id_of, Tape6382};
pub use twinax_station::{Frame, TwinaxModel, TwinaxStation, TWINAX_STATIONS};
pub use traits::{
    DiskGeometry, DiskUnit, OpticalGeometry, OpticalUnit, Sectors, SpaceStop, StorageUnit, TapeGeometry, TapeRead,
    TapeSpace, TapeUnit, UnitKind,
};
