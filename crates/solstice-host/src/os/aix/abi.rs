//! AIX's structures and numbers (its C library's headers, as IBM i's PASE carries them too: one
//! build runs on both).

// A family's numbers are listed whole; a build (a feature, a CPU) uses some of them.
#![allow(dead_code)]

use std::os::raw::c_int;

pub(crate) const LOCK_EX: c_int = 2;
pub(crate) const LOCK_NB: c_int = 4;
pub(crate) const LOCK_UN: c_int = 8;
/// No SEEK_DATA or SEEK_HOLE: every byte of a file may hold data.
pub(crate) const SEEK_DATA_HOLE: Option<(c_int, c_int)> = None;
pub(crate) const ENXIO: i32 = 6;
pub(crate) const ENOTDIR: i32 = 20;
pub(crate) const EINVAL: i32 = 22;
pub(crate) const ENOLCK: i32 = 49;
pub(crate) const EOPNOTSUPP: i32 = 64;
pub(crate) const ENOSYS: i32 = 109;
pub(crate) const ENOTSUP: i32 = 124;
/// `flock`'s answers for a file system that takes no lock (an NFS mount without its lock
/// service), where any other refusal is another holder's.
pub(crate) const LOCK_UNSUPPORTED: &[i32] = &[ENOLCK, ENOSYS, ENOTSUP, EOPNOTSUPP];

pub(crate) const F_GETFD: c_int = 1;
pub(crate) const F_SETFD: c_int = 2;
pub(crate) const F_GETFL: c_int = 3;
pub(crate) const F_SETFL: c_int = 4;
pub(crate) const FD_CLOEXEC: c_int = 1;
pub(crate) const O_NONBLOCK: c_int = 0x4;
pub(crate) const O_RDWR: c_int = 2;
pub(crate) const O_NOCTTY: c_int = 0x800;

pub(crate) const SIGINT: c_int = 2;
pub(crate) const SIGTERM: c_int = 15;

/// `struct tm`: the nine fields C names, and no offset from UTC.
#[repr(C)]
pub(crate) struct Tm {
    pub(crate) tm_sec: c_int,
    pub(crate) tm_min: c_int,
    pub(crate) tm_hour: c_int,
    pub(crate) tm_mday: c_int,
    pub(crate) tm_mon: c_int,
    pub(crate) tm_year: c_int,
    pub(crate) tm_wday: c_int,
    pub(crate) tm_yday: c_int,
    pub(crate) tm_isdst: c_int,
}

/// Seconds east of UTC of the local time `tm`, which `localtime_r` made of the instant `secs`:
/// AIX's `struct tm` carries no offset, so it is the local civil time read as UTC, less the
/// instant.
pub(crate) fn tm_offset(tm: &Tm, secs: i64) -> i64 {
    let (y, m) = (tm.tm_year as i64 + 1900, tm.tm_mon as i64 + 1);
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + tm.tm_mday as i64 - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    days * 86_400 + tm.tm_hour as i64 * 3600 + tm.tm_min as i64 * 60 + tm.tm_sec as i64 - secs
}

pub(crate) type TcFlag = u32;

/// AIX's termios: 32-bit flags and 16 control characters, the speeds in `c_cflag`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Termios {
    pub(crate) c_iflag: TcFlag,
    pub(crate) c_oflag: TcFlag,
    pub(crate) c_cflag: TcFlag,
    pub(crate) c_lflag: TcFlag,
    pub(crate) c_cc: [u8; 16],
}

pub(crate) const TCSANOW: c_int = 0;
/// `_IOR('t', 104, struct winsize)`: IOC_OUT is bit 30, as BSD has it.
pub(crate) const TIOCGWINSZ: u64 = 0x4008_7468;
// c_iflag
pub(crate) const BRKINT: TcFlag = 0x2;
pub(crate) const INPCK: TcFlag = 0x10;
pub(crate) const ISTRIP: TcFlag = 0x20;
pub(crate) const ICRNL: TcFlag = 0x100;
pub(crate) const IXON: TcFlag = 0x200;
// c_lflag
pub(crate) const ISIG: TcFlag = 0x1;
pub(crate) const ICANON: TcFlag = 0x2;
pub(crate) const ECHO: TcFlag = 0x8;
pub(crate) const IEXTEN: TcFlag = 0x20_0000;
/// `c_lflag` bits the kernel may change by itself, which are no part of a mode: none here.
pub(crate) const LFLAG_NOISE: TcFlag = 0;
// c_cc
pub(crate) const VMIN: usize = 4;
pub(crate) const VTIME: usize = 5;

/// `dlopen`'s mode: resolve every symbol now.
pub(crate) const RTLD_NOW: c_int = 2;

/// Whether the file systems take a name that is not UTF-8: JFS2's names are bytes.
pub(crate) const NON_UTF8_NAMES: bool = true;

/// `struct utsname`: five fields of `_SYS_NMLN` (32) bytes.
#[repr(C)]
pub(crate) struct Utsname {
    pub(crate) sysname: [u8; 32],
    pub(crate) nodename: [u8; 32],
    pub(crate) release: [u8; 32],
    pub(crate) version: [u8; 32],
    pub(crate) machine: [u8; 32],
}
