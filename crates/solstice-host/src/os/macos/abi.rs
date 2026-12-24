//! Darwin's structures and numbers (its C library's headers), on every CPU it is built for.

// A family's numbers are listed whole; a build (a feature, a CPU) uses some of them.
#![allow(dead_code)]

use std::os::raw::{c_char, c_int, c_long};

pub(crate) const LOCK_EX: c_int = 2;
pub(crate) const LOCK_NB: c_int = 4;
pub(crate) const LOCK_UN: c_int = 8;
/// `lseek`'s SEEK_DATA and SEEK_HOLE: Darwin numbers them the other way round from Linux.
pub(crate) const SEEK_DATA_HOLE: Option<(c_int, c_int)> = Some((4, 3));
pub(crate) const ENXIO: i32 = 6;
pub(crate) const ENOTSUP: i32 = 45;
pub(crate) const ENOLCK: i32 = 77;
pub(crate) const ENOSYS: i32 = 78;
pub(crate) const EOPNOTSUPP: i32 = 102;
/// `flock`'s answers for a file system that takes no lock (an NFS mount without its lock
/// service, a FUSE file system that refuses it), where any other refusal is another holder's.
pub(crate) const LOCK_UNSUPPORTED: &[i32] = &[ENOLCK, ENOSYS, ENOTSUP, EOPNOTSUPP];

pub(crate) const F_GETFL: c_int = 3;
pub(crate) const F_SETFL: c_int = 4;
pub(crate) const O_NONBLOCK: c_int = 0x4;
pub(crate) const O_RDWR: c_int = 2;
pub(crate) const O_NOCTTY: c_int = 0x20000;
/// `open` refuses a symbolic link as the last component.
pub(crate) const O_NOFOLLOW: c_int = 0x100;

pub(crate) const SIGINT: c_int = 2;
pub(crate) const SIGTERM: c_int = 15;

/// `struct tm`.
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
    pub(crate) tm_gmtoff: c_long,
    pub(crate) tm_zone: *const c_char,
}

/// Seconds east of UTC of the local time `tm`, which `localtime_r` made of the instant `secs`.
pub(crate) fn tm_offset(tm: &Tm, _secs: i64) -> i64 {
    tm.tm_gmtoff
}

pub(crate) type TcFlag = u64;

/// Darwin's termios uses 64-bit flags and speeds, and has no `c_line`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Termios {
    pub(crate) c_iflag: TcFlag,
    pub(crate) c_oflag: TcFlag,
    pub(crate) c_cflag: TcFlag,
    pub(crate) c_lflag: TcFlag,
    pub(crate) c_cc: [u8; 20],
    pub(crate) c_ispeed: u64,
    pub(crate) c_ospeed: u64,
}

pub(crate) const TCSANOW: c_int = 0;
pub(crate) const TIOCGWINSZ: u64 = 0x4008_7468;
// c_iflag
pub(crate) const BRKINT: TcFlag = 0x2;
pub(crate) const INPCK: TcFlag = 0x10;
pub(crate) const ISTRIP: TcFlag = 0x20;
pub(crate) const ICRNL: TcFlag = 0x100;
pub(crate) const IXON: TcFlag = 0x200;
// c_lflag
pub(crate) const ECHO: TcFlag = 0x8;
pub(crate) const ISIG: TcFlag = 0x80;
pub(crate) const ICANON: TcFlag = 0x100;
pub(crate) const IEXTEN: TcFlag = 0x400;
/// `c_lflag` bits the kernel may change by itself, which are no part of a mode: PENDIN, set
/// after tcsetattr.
pub(crate) const LFLAG_NOISE: TcFlag = 0x2000_0000;
// c_cc
pub(crate) const VTIME: usize = 17;
pub(crate) const VMIN: usize = 16;

/// `dlopen`'s mode: resolve every symbol now.
pub(crate) const RTLD_NOW: c_int = 2;

/// Whether the file systems take a name that is not UTF-8: APFS and HFS+ refuse one.
pub(crate) const NON_UTF8_NAMES: bool = false;

/// vmnet.framework's `operating_modes_t` (vmnet/vmnet.h).
pub(crate) const VMNET_HOST_MODE: i32 = 1000;
pub(crate) const VMNET_SHARED_MODE: i32 = 1001;
pub(crate) const VMNET_BRIDGED_MODE: i32 = 1002;

/// vmnet.framework's `vmnet_return_t` (vmnet/vmnet.h).
pub(crate) const VMNET_SUCCESS: i32 = 1000;
pub(crate) const VMNET_FAILURE: i32 = 1001;
pub(crate) const VMNET_MEM_FAILURE: i32 = 1002;
pub(crate) const VMNET_INVALID_ARGUMENT: i32 = 1003;
pub(crate) const VMNET_SETUP_INCOMPLETE: i32 = 1004;
pub(crate) const VMNET_INVALID_ACCESS: i32 = 1005;
pub(crate) const VMNET_PACKET_TOO_BIG: i32 = 1006;
pub(crate) const VMNET_BUFFER_EXHAUSTED: i32 = 1007;
pub(crate) const VMNET_TOO_MANY_PACKETS: i32 = 1008;
pub(crate) const VMNET_SHARING_SERVICE_BUSY: i32 = 1009;
pub(crate) const VMNET_NOT_AUTHORIZED: i32 = 1010;
