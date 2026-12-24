//! Zeroed host memory where the family gives no huge-page advice: the heap's, as before.

pub(crate) struct Buffer(Vec<u8>);

impl Buffer {
    pub(crate) fn zeroed(len: usize) -> Buffer {
        Buffer(vec![0; len])
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn huge_pages_advised(&self) -> bool {
        false
    }
}
