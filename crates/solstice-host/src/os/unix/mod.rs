//! The calls the Unix families share: the POSIX C library's, with each family's numbers and
//! layouts from its own `abi`.

#[allow(dead_code)] // macOS and AIX draw the panel in the terminal
pub(crate) mod display;
pub(crate) mod dylib;
#[allow(dead_code)] // a family with a TAP driver uses it
pub(crate) mod fd;
pub(crate) mod fs;
pub(crate) mod net;
#[allow(dead_code)] // AIX tells its variant itself
pub(crate) mod platform;
pub(crate) mod process;
pub(crate) mod random;
pub(crate) mod sockets;
pub(crate) mod sysinfo;
pub(crate) mod term;
#[allow(dead_code)] // a family with a say over its timers uses its own
pub(crate) mod thread;
pub(crate) mod time;
#[allow(dead_code)] // macOS ships its tools
pub(crate) mod tools;
pub(crate) mod user;

// The declarations below are a 64-bit host's: lseek's offset and localtime_r's time are a
// `long` there, as they are not everywhere on a 32-bit one.
#[cfg(not(target_pointer_width = "64"))]
compile_error!("solstice-host's Unix calls are declared for a 64-bit host: a 32-bit Unix host is not supported");

/// The C library's functions.  ioctl and fcntl are variadic in C, and declared so: a caller of
/// a variadic function may owe it room on the stack the callee writes into (ppc64's parameter
/// save area), which a call through a fixed prototype leaves out -- the callee's spill then
/// overwrites the caller's frame (the request's buffer, say).
pub(in crate::os) mod ffi {
    use crate::os::abi::{Termios, Tm};
    use std::os::raw::{c_char, c_int, c_long, c_ulong};

    extern "C" {
        pub(crate) fn flock(fd: c_int, operation: c_int) -> c_int;
        pub(crate) fn localtime_r(time: *const c_long, result: *mut Tm) -> *mut Tm;
        pub(crate) fn lseek(fd: c_int, offset: i64, whence: c_int) -> i64;
        pub(crate) fn signal(signum: c_int, handler: usize) -> usize;
        pub(crate) fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        #[allow(dead_code)] // a family with a TAP driver configures its interface over one
        pub(crate) fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
        #[allow(dead_code)] // as `socket`
        pub(crate) fn close(fd: c_int) -> c_int;
        pub(crate) fn read(fd: c_int, buf: *mut std::os::raw::c_void, count: usize) -> isize;
        #[allow(dead_code)] // as `socket`
        pub(crate) fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        pub(crate) fn geteuid() -> u32;
        pub(crate) fn getegid() -> u32;
        pub(crate) fn getgroups(size: c_int, list: *mut u32) -> c_int;
        pub(crate) fn getpwuid(uid: u32) -> *const *const c_char;
        pub(crate) fn getgrgid(gid: u32) -> *const *const c_char;
        pub(crate) fn tcgetattr(fd: c_int, termios: *mut Termios) -> c_int;
        pub(crate) fn tcsetattr(fd: c_int, action: c_int, termios: *const Termios) -> c_int;
        pub(crate) fn kill(pid: c_int, sig: c_int) -> c_int;
        pub(crate) fn gethostname(name: *mut c_char, len: usize) -> c_int;
        pub(crate) fn dlopen(file: *const c_char, mode: c_int) -> *mut std::os::raw::c_void;
        pub(crate) fn dlsym(handle: *mut std::os::raw::c_void, name: *const c_char) -> *mut std::os::raw::c_void;
        pub(crate) fn dlerror() -> *const c_char;
    }

    #[cfg(any(test, feature = "test-support"))]
    extern "C" {
        pub(crate) fn posix_openpt(flags: c_int) -> c_int;
        pub(crate) fn grantpt(fd: c_int) -> c_int;
        pub(crate) fn unlockpt(fd: c_int) -> c_int;
        pub(crate) fn ptsname(fd: c_int) -> *const c_char;
    }
}

pub(in crate::os) fn os_error() -> std::io::Error {
    std::io::Error::last_os_error()
}
