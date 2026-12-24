//! A raw descriptor's mode.

use super::{ffi, os_error};
use crate::os::abi::{F_GETFL, F_SETFL, O_NONBLOCK};

pub(crate) fn set_nonblocking(fd: i32) -> std::io::Result<()> {
    // SAFETY: fcntl reads no memory of ours.
    unsafe {
        let flags = ffi::fcntl(fd, F_GETFL, 0);
        if flags < 0 || ffi::fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0 {
            return Err(os_error());
        }
    }
    Ok(())
}
