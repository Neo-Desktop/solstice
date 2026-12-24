//! **solstice-formats** — the formats the machine's own files are written in, read and written
//! here so that the machine depends on no crate outside this workspace.
//!
//! * [`toml`]: the chassis declaration and the image profile's role table.
//! * [`json`]: the session's event records and the machine directory's stores.
//! * [`sha256`]: the name a cache keeps a derived file under.
//! * [`ebcdic`]: code pages 037 and 500, for the text the system keeps on its media.
//! * [`disc`]: whether a disc image is ISO 9660 or UDF, and its volume identifier.
//! * [`imd`]: an ImageDisk (`.imd`) diskette file, and the raw image the machine reads from it.
//! * [`sna`]: SNA compression, which a System/38 save tape's blocks are written in.
//! * [`qcow2`]: the QEMU copy-on-write disk format a DASD image is written in, and its snapshot table.
//! * [`tar`]: the ustar container a snapshot and a problem package are written in.
//! * [`tape`]: the tape image containers, SIMH's `.tap` and AWSTAPE's `.aws`, and the walk over their records.
//! * [`state`]: `machine.state`, the machine's state as named, versioned, checked sections.

pub mod disc;
pub mod ebcdic;
pub mod imd;
pub mod json;
pub mod qcow2;
pub mod sha256;
pub mod sna;
pub mod state;
pub mod tape;
pub mod tar;
pub mod toml;
