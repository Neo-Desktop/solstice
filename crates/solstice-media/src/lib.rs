//! **solstice-media** — what a machine is loaded from, read without a machine.
//!
//! * [`lz1`]: the decompressor of the load source's compressed objects.
//! * [`s38_install`]: the System/38's installation diskette, built from the CPF distribution tape.
//! * [`s38_diskette`]: the System/38's diskettes as a machine directory keeps them, raw images by
//!   position and volume.
//! * [`mulic_standin`]: a stand-in for a 9404 B10's model-unique LIC tape, composed.
pub mod lz1;
pub mod profile;
pub mod site_rules;
pub mod medium;
pub mod loadsource;
pub mod symbols;
pub mod v3r2;
pub mod cisc_factory;
pub mod s38_install;
pub mod s38_diskette;
pub mod text_tape;
pub mod mulic_standin;
