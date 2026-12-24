//! AIX or IBM i's PASE: `uname`'s system name says which ("AIX", "OS400").

use super::abi::Utsname;
use crate::platform::{Family, Platform, Variant};

extern "C" {
    fn uname(name: *mut Utsname) -> std::os::raw::c_int;
}

pub(crate) fn detect() -> Platform {
    // SAFETY: `struct utsname` is bytes, for which all zeroes is a value.
    let mut u: Utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `u` is a live `struct utsname` for uname to fill.
    // AIX's uname answers a non-negative number on success, not only 0
    let os400 = unsafe { uname(&mut u) } >= 0 && u.sysname.starts_with(b"OS400\0");
    let cpu = std::env::consts::ARCH;
    Platform { family: Family::Aix, variant: if os400 { Variant::Os400(cpu) } else { Variant::Cpu(cpu) } }
}
