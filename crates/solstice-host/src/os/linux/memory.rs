//! Zeroed host memory for a guest's storage: an anonymous private mapping, aligned to a huge
//! page and advised for transparent huge pages (`madvise(MADV_HUGEPAGE)`) before anything touches
//! it.  Where the host's transparent huge pages are off (or `madvise` only), the advice is taken or
//! ignored by the kernel and the mapping is ordinary pages; the bytes are the same either way.

use super::abi::{MADV_HUGEPAGE, MAP_ANONYMOUS, MAP_PRIVATE, PROT_READ, PROT_WRITE};
use std::os::raw::{c_int, c_long, c_void};

extern "C" {
    // `offset` is the plain `mmap` symbol's `off_t`, a C `long`: 64 bits on the 64-bit hosts this
    // crate builds for (`os/unix` refuses a 32-bit one, where it would be 32 and the 64-bit form
    // `mmap64`).  Only 0 is passed.
    fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, offset: c_long) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn madvise(addr: *mut c_void, len: usize, advice: c_int) -> c_int;
}

/// The huge page this aligns to: 2 MB, the size x86-64, AArch64 (4 KB granule) and PowerPC
/// (radix) map a PMD with.  A buffer smaller than one gains nothing and is a `Vec`.
const HUGE: usize = 2 << 20;

pub(crate) enum Buffer {
    Mapped { ptr: *mut u8, len: usize, mapped: usize, advised: bool },
    Heap(Vec<u8>),
}

// SAFETY: the mapping is this value's alone, as a Box<[u8]>'s allocation is; nothing else holds it.
unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}

impl Buffer {
    pub(crate) fn zeroed(len: usize) -> Buffer {
        if len < HUGE {
            return Buffer::Heap(vec![0; len]);
        }
        // Rounded up to the huge page, a multiple of every base page Linux uses (4, 16 or 64 KB), so
        // the tail cut off below starts on a page boundary whatever the kernel's page size.  The
        // round-up is address space only: nothing touches it, so it is never backed.
        let mapped = (len + HUGE - 1) & !(HUGE - 1);
        let total = mapped + HUGE;
        // SAFETY: a fresh anonymous private mapping, no address asked; checked against MAP_FAILED.
        let base = unsafe { mmap(std::ptr::null_mut(), total, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0) };
        if base as isize == -1 {
            return Buffer::Heap(vec![0; len]);
        }
        let base = base as usize;
        let start = (base + HUGE - 1) & !(HUGE - 1);
        // SAFETY: the head and the tail are inside the mapping just made and are nobody's yet.
        unsafe {
            if start > base {
                munmap(base as *mut c_void, start - base);
            }
            let end = start + mapped;
            if base + total > end {
                munmap(end as *mut c_void, base + total - end);
            }
        }
        // SAFETY: advice on the mapping kept; it changes how it is backed, never its bytes.
        let advised = unsafe { madvise(start as *mut c_void, mapped, MADV_HUGEPAGE) } == 0;
        Buffer::Mapped { ptr: start as *mut u8, len, mapped, advised }
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut u8 {
        match self {
            Buffer::Mapped { ptr, .. } => *ptr,
            Buffer::Heap(v) => v.as_mut_ptr(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Buffer::Mapped { len, .. } => *len,
            Buffer::Heap(v) => v.len(),
        }
    }

    pub(crate) fn huge_pages_advised(&self) -> bool {
        matches!(self, Buffer::Mapped { advised: true, .. })
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        if let Buffer::Mapped { ptr, mapped, .. } = *self {
            // SAFETY: the mapping made in `zeroed`, released once.
            unsafe {
                munmap(ptr as *mut c_void, mapped);
            }
        }
    }
}
