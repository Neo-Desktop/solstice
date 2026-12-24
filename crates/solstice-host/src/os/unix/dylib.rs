//! The dynamic loader (`dlopen`, `dlsym`).

use super::ffi;
use crate::os::abi::RTLD_NOW;
use std::ffi::{CStr, CString};
use std::os::raw::c_void;

fn loader_error() -> String {
    // SAFETY: dlerror returns null or a NUL-terminated string owned by the loader.
    let e = unsafe { ffi::dlerror() };
    if e.is_null() {
        "unknown error".to_string()
    } else {
        // SAFETY: non-null, NUL-terminated, valid until the next loader call.
        unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
    }
}

pub(crate) fn open(name: &str) -> Result<*mut c_void, String> {
    let c = CString::new(name).map_err(|_| format!("{name:?}: a library's name has no NUL"))?;
    // SAFETY: a NUL-terminated name; the loader runs the library's initialisers.
    let handle = unsafe { ffi::dlopen(c.as_ptr(), RTLD_NOW) };
    if handle.is_null() {
        // glibc's and macOS's loaders name the library; AIX's says "Could not load module ."
        // and its system error, on two lines
        let e = loader_error().lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
        return Err(if e.contains(name) { e } else { format!("{name}: {e}") });
    }
    Ok(handle)
}

/// The ELF and XCOFF way: `lib{base}.so.{major}`, the name a library's soname gives it.
#[allow(dead_code)] // macOS names its own
pub(crate) fn versioned(base: &str, major: u32) -> String {
    format!("lib{base}.so.{major}")
}

pub(crate) fn symbol(handle: *mut c_void, name: &str) -> Option<*mut c_void> {
    let c = CString::new(name).ok()?;
    // SAFETY: an open handle and a NUL-terminated name.
    let p = unsafe { ffi::dlsym(handle, c.as_ptr()) };
    (!p.is_null()).then_some(p)
}
