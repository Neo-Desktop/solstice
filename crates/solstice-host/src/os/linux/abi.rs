//! Linux's structures and numbers, as its C library lays them out (glibc and musl agree on
//! every one used here but PowerPC's `struct termios`).  The CPU is a variant: Linux on
//! PowerPC numbers the terminal requests and flags as BSD does (asm/ioctls.h, asm/termbits.h)
//! and its control characters its own way, and puts an ioctl's "write" direction at bit 31,
//! not bit 30; Linux elsewhere (x86-64, AArch64) has the generic numbering.  This file is the
//! one place a CPU is matched for its numbers (`simd` matches it for its instructions).

// A family's numbers are listed whole; a build (a feature, a CPU) uses some of them.
#![allow(dead_code)]

use std::os::raw::{c_char, c_int, c_long};

pub(crate) use cpu::*;

pub(crate) const LOCK_EX: c_int = 2;
pub(crate) const LOCK_NB: c_int = 4;
pub(crate) const LOCK_UN: c_int = 8;
/// `lseek`'s SEEK_DATA and SEEK_HOLE.
pub(crate) const SEEK_DATA_HOLE: Option<(c_int, c_int)> = Some((3, 4));

// mmap and madvise (asm-generic/mman-common.h, the same on every CPU Linux is built for here)
pub(crate) const PROT_READ: c_int = 1;
pub(crate) const PROT_WRITE: c_int = 2;
pub(crate) const MAP_PRIVATE: c_int = 2;
pub(crate) const MAP_ANONYMOUS: c_int = 0x20;
pub(crate) const MADV_HUGEPAGE: c_int = 14;

// errno (asm-generic/errno-base.h, asm-generic/errno.h)
pub(crate) const EPERM: i32 = 1;
pub(crate) const ENOENT: i32 = 2;
pub(crate) const EIO: i32 = 5;
pub(crate) const ENXIO: i32 = 6;
pub(crate) const EACCES: i32 = 13;
pub(crate) const EBUSY: i32 = 16;
pub(crate) const EEXIST: i32 = 17;
pub(crate) const ENODEV: i32 = 19;
pub(crate) const EINVAL: i32 = 22;
pub(crate) const ENOTTY: i32 = 25;
pub(crate) const ENOLCK: i32 = 37;
pub(crate) const ENOSYS: i32 = 38;
pub(crate) const EBADFD: i32 = 77;
/// EOPNOTSUPP, which is ENOTSUP on Linux.
pub(crate) const EOPNOTSUPP: i32 = 95;
pub(crate) const EADDRINUSE: i32 = 98;
pub(crate) const ENETDOWN: i32 = 100;
/// `flock`'s answers for a file system that takes no lock (an NFS mount without its lock
/// service, a FUSE file system that refuses it), where any other refusal is another holder's.
pub(crate) const LOCK_UNSUPPORTED: &[i32] = &[ENOLCK, ENOSYS, EOPNOTSUPP];

pub(crate) const F_GETFL: c_int = 3;
pub(crate) const F_SETFL: c_int = 4;
pub(crate) const O_NONBLOCK: c_int = 0o4000;
pub(crate) const O_RDWR: c_int = 2;
pub(crate) const O_NOCTTY: c_int = 0o400;

pub(crate) const SIGINT: c_int = 2;
pub(crate) const SIGTERM: c_int = 15;

pub(crate) const AF_INET: c_int = 2;
pub(crate) const SOCK_DGRAM: c_int = 2;
/// The socket requests that address an interface and bring it up (linux/sockios.h).
pub(crate) const SIOCGIFFLAGS: u64 = 0x8913;
pub(crate) const SIOCSIFFLAGS: u64 = 0x8914;
pub(crate) const SIOCSIFADDR: u64 = 0x8916;
pub(crate) const SIOCSIFNETMASK: u64 = 0x891C;
/// An interface's flags (linux/if.h), as `/sys/class/net/*/flags` reports them too.
pub(crate) const IFF_UP: u16 = 0x0001;
/// The flags the TUN/TAP driver takes, and `/sys/class/net/*/tun_flags` reports
/// (linux/if_tun.h).
pub(crate) const IFF_TAP: u16 = 0x0002;
pub(crate) const IFF_MULTI_QUEUE: u16 = 0x0100;
pub(crate) const IFF_NO_PI: u16 = 0x1000;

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

pub(crate) type TcFlag = u32;

/// `struct termios`, as glibc lays it out, and musl but on PowerPC.  glibc on PowerPC too: the
/// kernel's own has the control characters before `c_line` there, but glibc converts.
#[cfg(not(all(target_env = "musl", any(target_arch = "powerpc", target_arch = "powerpc64"))))]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Termios {
    pub(crate) c_iflag: TcFlag,
    pub(crate) c_oflag: TcFlag,
    pub(crate) c_cflag: TcFlag,
    pub(crate) c_lflag: TcFlag,
    pub(crate) c_line: u8,
    pub(crate) c_cc: [u8; 32],
    pub(crate) c_ispeed: u32,
    pub(crate) c_ospeed: u32,
}

/// `struct termios` as musl lays it out on PowerPC (arch/powerpc*/bits/termios.h): the
/// kernel's order, 19 control characters before `c_line`.
#[cfg(all(target_env = "musl", any(target_arch = "powerpc", target_arch = "powerpc64")))]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Termios {
    pub(crate) c_iflag: TcFlag,
    pub(crate) c_oflag: TcFlag,
    pub(crate) c_cflag: TcFlag,
    pub(crate) c_lflag: TcFlag,
    pub(crate) c_cc: [u8; 19],
    pub(crate) c_line: u8,
    pub(crate) c_ispeed: u32,
    pub(crate) c_ospeed: u32,
}

pub(crate) const TCSANOW: c_int = 0;
// c_iflag
pub(crate) const BRKINT: TcFlag = 0o2;
pub(crate) const INPCK: TcFlag = 0o20;
pub(crate) const ISTRIP: TcFlag = 0o40;
// c_lflag
pub(crate) const ECHO: TcFlag = 0o10;
/// `c_lflag` bits the kernel may change by itself, which are no part of a mode: none here.
pub(crate) const LFLAG_NOISE: TcFlag = 0;

#[cfg(not(any(target_arch = "powerpc", target_arch = "powerpc64")))]
mod cpu {
    use super::TcFlag;

    /// The TUN/TAP driver's request to attach a descriptor to an interface: `_IOW('T', 202, int)`.
    pub(crate) const TUNSETIFF: u64 = 0x4004_54CA;
    pub(crate) const TIOCGWINSZ: u64 = 0x5413;
    pub(crate) const ICRNL: TcFlag = 0o400;
    pub(crate) const IXON: TcFlag = 0o2000;
    pub(crate) const ISIG: TcFlag = 0o1;
    pub(crate) const ICANON: TcFlag = 0o2;
    pub(crate) const IEXTEN: TcFlag = 0o100000;
    pub(crate) const VTIME: usize = 5;
    pub(crate) const VMIN: usize = 6;
}

#[cfg(any(target_arch = "powerpc", target_arch = "powerpc64"))]
mod cpu {
    use super::TcFlag;

    /// The TUN/TAP driver's request to attach a descriptor to an interface: `_IOW('T', 202, int)`.
    pub(crate) const TUNSETIFF: u64 = 0x8004_54CA;
    pub(crate) const TIOCGWINSZ: u64 = 0x4008_7468;
    pub(crate) const ICRNL: TcFlag = 0x100;
    pub(crate) const IXON: TcFlag = 0x200;
    pub(crate) const ISIG: TcFlag = 0x80;
    pub(crate) const ICANON: TcFlag = 0x100;
    pub(crate) const IEXTEN: TcFlag = 0x400;
    pub(crate) const VTIME: usize = 7;
    pub(crate) const VMIN: usize = 5;
}

/// `dlopen`'s mode: resolve every symbol now.
pub(crate) const RTLD_NOW: c_int = 2;
/// `prctl`'s request for the thread's timer slack (linux/prctl.h).
pub(crate) const PR_SET_TIMERSLACK: c_int = 29;

/// Whether the file systems take a name that is not UTF-8.
pub(crate) const NON_UTF8_NAMES: bool = true;
