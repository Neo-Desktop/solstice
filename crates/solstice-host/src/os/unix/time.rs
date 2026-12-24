//! The local time of an instant (`localtime_r`).

use super::ffi;
use crate::os::abi::{tm_offset, Tm};

pub(crate) fn local_offset(secs: i64) -> i64 {
    let t = secs as std::os::raw::c_long;
    // SAFETY: `struct tm` is integers and a pointer, for which all zeroes is a value.
    let mut tm: Tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are to live values of the types localtime_r takes, and it keeps
    // neither.
    if unsafe { ffi::localtime_r(&t, &mut tm) }.is_null() {
        return 0;
    }
    tm_offset(&tm, secs)
}
