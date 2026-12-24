//! What the Unix families' networks share.

/// A Unix host refuses a closed port at once.
pub(crate) const REFUSAL: std::time::Duration = std::time::Duration::ZERO;

/// A family that carries a wire has a network.
#[allow(dead_code)] // AIX carries none
pub(crate) fn no_network() -> Option<String> {
    None
}
