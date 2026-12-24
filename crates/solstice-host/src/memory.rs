//! Large zeroed host memory: the buffer behind a guest's main store.

use crate::os::imp;

/// `len` zeroed bytes, costing host memory only as their pages are touched (as a `vec![0; len]`
/// does).  On Linux a buffer of 2 MB or more is its own mapping, aligned to a huge page and
/// advised for transparent huge pages, so a guest's scattered accesses take fewer host TLB misses
/// where the host allows them; elsewhere, or where the host does not, it is ordinary memory.
pub struct ZeroedBuffer(imp::memory::Buffer);

impl ZeroedBuffer {
    pub fn new(len: usize) -> ZeroedBuffer {
        ZeroedBuffer(imp::memory::Buffer::zeroed(len))
    }

    /// The first byte.  Valid for reads and writes of [`ZeroedBuffer::len`] bytes while the
    /// buffer lives; it never moves.
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.len() == 0
    }

    /// The host took the advice to back this buffer with huge pages (it may still use ordinary
    /// ones, as its transparent huge pages setting says).
    pub fn huge_pages_advised(&self) -> bool {
        self.0.huge_pages_advised()
    }
}
