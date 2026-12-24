//! The user and groups this process runs as, and the password and group databases' names.

use super::ffi;
use std::os::raw::{c_char, c_int};

pub(crate) fn euid() -> u32 {
    // SAFETY: no memory involved.
    unsafe { ffi::geteuid() }
}

pub(crate) fn egid() -> u32 {
    // SAFETY: no memory involved.
    unsafe { ffi::getegid() }
}

pub(crate) fn groups() -> Vec<u32> {
    let mut list = vec![0u32; 256];
    // SAFETY: the list is live and its length is passed.
    let n = unsafe { ffi::getgroups(list.len() as c_int, list.as_mut_ptr()) };
    if n < 0 {
        return Vec::new();
    }
    list.truncate(n as usize);
    list
}

fn name_at(entry: *const *const c_char) -> Option<String> {
    if entry.is_null() {
        return None;
    }
    // SAFETY: a non-null passwd/group entry's first field is its name, a C string.
    unsafe {
        let name = *entry;
        if name.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(name).to_string_lossy().to_string())
    }
}

pub(crate) fn user_name(uid: u32) -> Option<String> {
    // SAFETY: getpwuid returns a static entry or null.
    name_at(unsafe { ffi::getpwuid(uid) })
}

pub(crate) fn group_name(gid: u32) -> Option<String> {
    // SAFETY: getgrgid returns a static entry or null.
    name_at(unsafe { ffi::getgrgid(gid) })
}

pub(crate) fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(std::path::PathBuf::from)
}

pub(crate) fn login() -> Option<String> {
    std::env::var("USER").ok().filter(|u| !u.is_empty())
}

pub(crate) fn host_name() -> Option<String> {
    let mut name = [0 as c_char; 256];
    // SAFETY: the buffer is live and its length passed; one byte is kept for the NUL.
    if unsafe { ffi::gethostname(name.as_mut_ptr(), name.len() - 1) } != 0 {
        return None;
    }
    // SAFETY: gethostname wrote a NUL-terminated name within the buffer, whose last byte is 0.
    let s = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_string_lossy().to_string();
    (!s.is_empty()).then_some(s)
}
