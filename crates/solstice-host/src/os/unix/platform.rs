//! The platform of a family with no variant but its CPU.

use crate::platform::{Platform, Variant};

pub(crate) fn detect_as(family: crate::platform::Family) -> Platform {
    Platform { family, variant: Variant::Cpu(std::env::consts::ARCH) }
}
