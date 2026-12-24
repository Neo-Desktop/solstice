//! Random bytes from the host, fit for a secret.

use crate::os::imp;

/// Fill `bytes` from the host's source of random bytes.
pub fn fill(bytes: &mut [u8]) -> std::io::Result<()> {
    imp::random::fill(bytes)
}

/// What the host's source is called, for a message.
pub const SOURCE: &str = imp::random::SOURCE;
