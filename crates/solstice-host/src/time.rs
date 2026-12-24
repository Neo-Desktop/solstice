//! The host's clock zone.

use crate::os::imp;

/// Seconds east of UTC the host's local time is at the instant `secs` (seconds since the epoch).
/// Zero when the C library cannot say.
pub fn local_offset(secs: i64) -> i64 {
    imp::time::local_offset(secs)
}
