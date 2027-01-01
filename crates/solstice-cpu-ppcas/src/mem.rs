//! Physical (real) memory.
//!
//! Three kinds of backing store make up the real address space:
//!
//! * one flat RAM at real address 0, either owned here or borrowed from the caller;
//! * any number of caller-owned regions at fixed real addresses (device windows the
//!   machine backs with its own buffers);
//! * sparse 4 KB pages anywhere in the 2^52-byte real range, allocated on demand.
//!
//! Every access is big-endian, as the architecture stores data.  An access that touches
//! an unmapped byte fails before any byte is written, so the instruction that made it can
//! be retried once the caller has mapped the page.
//!
//! This layer knows nothing about translation or tags; it is what the MMU translates
//! into and what the tag store shadows.

use std::collections::HashMap;

/// log2 of the page size.
pub const PAGE_SHIFT: u32 = 12;
/// The real page size (the architecture: 4 KB).
pub const PAGE_SIZE: u64 = 1 << PAGE_SHIFT;
/// The mask that keeps the page number of a real address.
pub const PAGE_MASK: u64 = !(PAGE_SIZE - 1);

/// An access reached a real address that nothing backs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unmapped {
    /// The first unmapped address the access touched.
    pub addr: u64,
}

/// A caller-owned region of real memory.
struct Region {
    lo: u64,
    hi: u64,
    ptr: *mut u8,
}

/// The real address space.
pub struct Memory {
    ram_ptr: *mut u8,
    ram_len: u64,
    ram_owned: Option<Vec<u8>>,
    regions: Vec<Region>,
    pages: HashMap<u64, Box<[u8; PAGE_SIZE as usize]>>,
}

impl Memory {
    /// A memory with `ram_size` bytes of zeroed RAM at real address 0.
    pub fn new(ram_size: u64) -> Memory {
        let mut ram = vec![0u8; ram_size as usize];
        let ptr = ram.as_mut_ptr();
        Memory {
            ram_ptr: ptr,
            ram_len: ram_size,
            ram_owned: Some(ram),
            regions: Vec::new(),
            pages: HashMap::new(),
        }
    }

    /// Use caller-owned memory as the RAM at real address 0.
    ///
    /// # Safety
    /// `ptr` must point at `len` writable bytes that outlive this `Memory` and are neither
    /// resized nor freed while it exists.
    pub unsafe fn attach_ram(&mut self, ptr: *mut u8, len: u64) {
        self.ram_ptr = ptr;
        self.ram_len = len;
        self.ram_owned = None;
    }

    /// Add a caller-owned region covering real `[lo, lo + len)`.
    ///
    /// # Safety
    /// As for [`Memory::attach_ram`].
    pub unsafe fn attach_region(&mut self, lo: u64, ptr: *mut u8, len: u64) {
        self.regions.push(Region { lo, hi: lo + len, ptr });
        self.regions.sort_by_key(|r| r.lo);
    }

    /// The size of the RAM at real address 0.
    #[inline(always)]
    pub fn ram_size(&self) -> u64 {
        self.ram_len
    }

    /// Allocate the sparse page containing `addr`, outside RAM and the regions.
    /// Returns `true` if the page was new.
    pub fn map_page(&mut self, addr: u64) -> bool {
        let page = addr & PAGE_MASK;
        if page < self.ram_len || self.region_of(page).is_some() || self.pages.contains_key(&page) {
            return false;
        }
        self.pages.insert(page, Box::new([0; PAGE_SIZE as usize]));
        true
    }

    #[inline(always)]
    fn region_of(&self, addr: u64) -> Option<&Region> {
        if self.regions.is_empty() {
            return None;
        }
        self.regions.iter().find(|r| r.lo <= addr && addr < r.hi)
    }

    /// Whether some backing store answers `addr`.
    #[inline(always)]
    pub fn is_mapped(&self, addr: u64) -> bool {
        addr < self.ram_len || self.region_of(addr).is_some() || self.pages.contains_key(&(addr & PAGE_MASK))
    }

    /// The real addresses of every sparse page, in ascending order.
    pub fn mapped_pages(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.pages.keys().copied().collect();
        v.sort_unstable();
        v
    }

    /// The bytes `[addr, addr + len)` when they lie within a single backing store.
    #[inline(always)]
    fn slice(&self, addr: u64, len: usize) -> Option<&[u8]> {
        let end = addr.checked_add(len as u64)?;
        if end <= self.ram_len {
            return Some(unsafe { std::slice::from_raw_parts(self.ram_ptr.add(addr as usize), len) });
        }
        if let Some(r) = self.region_of(addr) {
            if end <= r.hi {
                return Some(unsafe { std::slice::from_raw_parts(r.ptr.add((addr - r.lo) as usize), len) });
            }
            return None;
        }
        if (addr & PAGE_MASK) != ((end - 1) & PAGE_MASK) {
            return None;
        }
        let page = self.pages.get(&(addr & PAGE_MASK))?;
        let off = (addr & !PAGE_MASK) as usize;
        Some(&page[off..off + len])
    }

    #[inline(always)]
    fn slice_mut(&mut self, addr: u64, len: usize) -> Option<&mut [u8]> {
        let end = addr.checked_add(len as u64)?;
        if end <= self.ram_len {
            return Some(unsafe { std::slice::from_raw_parts_mut(self.ram_ptr.add(addr as usize), len) });
        }
        if let Some(r) = self.region_of(addr) {
            if end <= r.hi {
                let (ptr, lo) = (r.ptr, r.lo);
                return Some(unsafe { std::slice::from_raw_parts_mut(ptr.add((addr - lo) as usize), len) });
            }
            return None;
        }
        if (addr & PAGE_MASK) != ((end - 1) & PAGE_MASK) {
            return None;
        }
        let page = self.pages.get_mut(&(addr & PAGE_MASK))?;
        let off = (addr & !PAGE_MASK) as usize;
        Some(&mut page[off..off + len])
    }

    /// Succeeds when every byte of `[addr, addr + len)` is mapped.
    pub fn check(&self, addr: u64, len: u64) -> Result<(), Unmapped> {
        if len == 0 {
            return Ok(());
        }
        let last = addr.wrapping_add(len - 1) & PAGE_MASK;
        let mut page = addr & PAGE_MASK;
        loop {
            if !self.is_mapped(page) {
                return Err(Unmapped { addr: page.max(addr) });
            }
            if page == last {
                return Ok(());
            }
            page = page.wrapping_add(PAGE_SIZE);
        }
    }

    /// Copy `[addr, addr + buf.len())` into `buf`.
    pub fn read(&self, addr: u64, buf: &mut [u8]) -> Result<(), Unmapped> {
        if let Some(s) = self.slice(addr, buf.len()) {
            buf.copy_from_slice(s);
            return Ok(());
        }
        self.check(addr, buf.len() as u64)?;
        for (i, b) in buf.iter_mut().enumerate() {
            let a = addr.wrapping_add(i as u64);
            *b = self.slice(a, 1).ok_or(Unmapped { addr: a })?[0];
        }
        Ok(())
    }

    /// Copy `buf` to `[addr, addr + buf.len())`.  Nothing is written if any byte of the
    /// range is unmapped.
    pub fn write(&mut self, addr: u64, buf: &[u8]) -> Result<(), Unmapped> {
        if let Some(s) = self.slice_mut(addr, buf.len()) {
            s.copy_from_slice(buf);
            return Ok(());
        }
        self.check(addr, buf.len() as u64)?;
        for (i, b) in buf.iter().enumerate() {
            let a = addr.wrapping_add(i as u64);
            self.slice_mut(a, 1).ok_or(Unmapped { addr: a })?[0] = *b;
        }
        Ok(())
    }

    #[inline(always)]
    pub fn read_u8(&self, addr: u64) -> Result<u8, Unmapped> {
        match self.slice(addr, 1) {
            Some(s) => Ok(s[0]),
            None => Err(Unmapped { addr }),
        }
    }

    #[inline(always)]
    pub fn read_u16(&self, addr: u64) -> Result<u16, Unmapped> {
        if let Some(s) = self.slice(addr, 2) {
            return Ok(u16::from_be_bytes([s[0], s[1]]));
        }
        let mut b = [0u8; 2];
        self.read(addr, &mut b)?;
        Ok(u16::from_be_bytes(b))
    }

    #[inline(always)]
    pub fn read_u32(&self, addr: u64) -> Result<u32, Unmapped> {
        if let Some(s) = self.slice(addr, 4) {
            return Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]));
        }
        let mut b = [0u8; 4];
        self.read(addr, &mut b)?;
        Ok(u32::from_be_bytes(b))
    }

    #[inline(always)]
    pub fn read_u64(&self, addr: u64) -> Result<u64, Unmapped> {
        let mut b = [0u8; 8];
        if let Some(s) = self.slice(addr, 8) {
            b.copy_from_slice(s);
            return Ok(u64::from_be_bytes(b));
        }
        self.read(addr, &mut b)?;
        Ok(u64::from_be_bytes(b))
    }

    /// Read a value of `size` bytes (1, 2, 4 or 8), zero-extended.
    #[inline(always)]
    pub fn read_sized(&self, addr: u64, size: u32) -> Result<u64, Unmapped> {
        match size {
            1 => self.read_u8(addr).map(u64::from),
            2 => self.read_u16(addr).map(u64::from),
            4 => self.read_u32(addr).map(u64::from),
            _ => self.read_u64(addr),
        }
    }

    #[inline(always)]
    pub fn write_u8(&mut self, addr: u64, v: u8) -> Result<(), Unmapped> {
        match self.slice_mut(addr, 1) {
            Some(s) => {
                s[0] = v;
                Ok(())
            }
            None => Err(Unmapped { addr }),
        }
    }

    #[inline(always)]
    pub fn write_u16(&mut self, addr: u64, v: u16) -> Result<(), Unmapped> {
        self.write(addr, &v.to_be_bytes())
    }

    #[inline(always)]
    pub fn write_u32(&mut self, addr: u64, v: u32) -> Result<(), Unmapped> {
        self.write(addr, &v.to_be_bytes())
    }

    #[inline(always)]
    pub fn write_u64(&mut self, addr: u64, v: u64) -> Result<(), Unmapped> {
        self.write(addr, &v.to_be_bytes())
    }

    /// Write the low `size` bytes (1, 2, 4 or 8) of `v`.
    #[inline(always)]
    pub fn write_sized(&mut self, addr: u64, size: u32, v: u64) -> Result<(), Unmapped> {
        match size {
            1 => self.write_u8(addr, v as u8),
            2 => self.write_u16(addr, v as u16),
            4 => self.write_u32(addr, v as u32),
            _ => self.write_u64(addr, v),
        }
    }
}


// -- the state file (`solstice_formats::state`)

use solstice_formats::state::{Reader, StateError, Writer};
use solstice_host::simd::is_zero;

/// `[ptr, ptr + len)` as the state file keeps a buffer: one bit per 4 KB page (set = the page
/// holds a non-zero byte), then each such page's bytes.  An all-zero page costs a bit.
fn save_buffer(w: &mut Writer, buf: &[u8]) {
    let pages = (buf.len() + PAGE_SIZE as usize - 1) / PAGE_SIZE as usize;
    let mut bitmap = vec![0u8; (pages + 7) / 8];
    let chunks: Vec<&[u8]> = buf.chunks(PAGE_SIZE as usize).collect();
    for (i, c) in chunks.iter().enumerate() {
        if !is_zero(c) {
            bitmap[i / 8] |= 1 << (i % 8);
        }
    }
    w.bytes(&bitmap);
    for (i, c) in chunks.iter().enumerate() {
        if bitmap[i / 8] & (1 << (i % 8)) != 0 {
            w.raw(c);
        }
    }
}

/// The buffer read back over `buf`: a page the state holds is copied in; a page it says is zero
/// is cleared only where it is not already, so pages nothing wrote stay untouched host memory.
fn load_buffer(r: &mut Reader, buf: &mut [u8]) -> Result<(), StateError> {
    let pages = (buf.len() + PAGE_SIZE as usize - 1) / PAGE_SIZE as usize;
    let bitmap = r.bytes()?;
    if bitmap.len() != (pages + 7) / 8 {
        return Err(r.error(&format!("a page map of {} bytes for {pages} pages", bitmap.len())));
    }
    for (i, c) in buf.chunks_mut(PAGE_SIZE as usize).enumerate() {
        if bitmap[i / 8] & (1 << (i % 8)) != 0 {
            c.copy_from_slice(r.take(c.len())?);
        } else if !is_zero(c) {
            c.fill(0);
        }
    }
    Ok(())
}

impl Memory {
    /// The RAM, each caller-owned region and each sparse page: their extents, then their bytes.
    pub fn save_state(&self, w: &mut Writer) {
        w.u64(self.ram_len);
        w.count(self.regions.len());
        for r in &self.regions {
            w.u64(r.lo);
            w.u64(r.hi);
        }
        let pages = self.mapped_pages();
        w.count(pages.len());
        // SAFETY: the RAM and every region are valid for their lengths for the life of this
        // Memory (`attach_ram`, `attach_region`), and only this thread touches them.
        save_buffer(w, unsafe { std::slice::from_raw_parts(self.ram_ptr, self.ram_len as usize) });
        for r in &self.regions {
            save_buffer(w, unsafe { std::slice::from_raw_parts(r.ptr, (r.hi - r.lo) as usize) });
        }
        for p in pages {
            w.u64(p);
            w.raw(&self.pages[&p][..]);
        }
    }

    /// The extents a saved memory had: (RAM length, regions as (lo, hi)).  The caller attaches
    /// what is missing before [`Memory::load_state`].
    pub fn saved_extents(r: &mut Reader) -> Result<(u64, Vec<(u64, u64)>), StateError> {
        let ram = r.u64()?;
        let n = r.count()?;
        let mut regions = Vec::with_capacity(n);
        for _ in 0..n {
            regions.push((r.u64()?, r.u64()?));
        }
        Ok((ram, regions))
    }

    /// The memory read back: the RAM and the regions must be the extents saved (refused,
    /// naming the first that differs); the sparse pages become exactly the ones saved.
    pub fn load_state(&mut self, r: &mut Reader) -> Result<(), StateError> {
        let (ram, regions) = Memory::saved_extents(r)?;
        if ram != self.ram_len {
            return Err(r.error(&format!("main store is {ram:#x} bytes in the state, {:#x} here", self.ram_len)));
        }
        let here: Vec<(u64, u64)> = self.regions.iter().map(|g| (g.lo, g.hi)).collect();
        if regions != here {
            return Err(r.error(&format!("storage regions {regions:x?} in the state, {here:x?} here")));
        }
        let n = r.count()?;
        // SAFETY: as in `save_state`.
        load_buffer(r, unsafe { std::slice::from_raw_parts_mut(self.ram_ptr, self.ram_len as usize) })?;
        for g in &self.regions {
            load_buffer(r, unsafe { std::slice::from_raw_parts_mut(g.ptr, (g.hi - g.lo) as usize) })?;
        }
        self.pages.clear();
        for _ in 0..n {
            let p = r.u64()?;
            let mut page = Box::new([0u8; PAGE_SIZE as usize]);
            page.copy_from_slice(r.take(PAGE_SIZE as usize)?);
            self.pages.insert(p, page);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_and_sparse_pages() {
        let mut m = Memory::new(0x4000);
        m.write_u64(0x10, 0x0102_0304_0506_0708).unwrap();
        assert_eq!(m.read_u32(0x14).unwrap(), 0x0506_0708);
        assert_eq!(m.read_u8(0x10).unwrap(), 1);
        assert!(m.read_u8(0x4000).is_err());
        assert!(m.map_page(0x7000_0123));
        assert!(!m.map_page(0x7000_0fff), "the same page is not mapped twice");
        m.write_u16(0x7000_0ffe, 0xBEEF).unwrap();
        assert_eq!(m.read_u16(0x7000_0ffe).unwrap(), 0xBEEF);
        // a write that straddles into an unmapped page fails without writing anything
        assert_eq!(m.write_u32(0x7000_0ffe, 1), Err(Unmapped { addr: 0x7000_1000 }));
        assert_eq!(m.read_u16(0x7000_0ffe).unwrap(), 0xBEEF);
        m.map_page(0x7000_1000);
        m.write_u32(0x7000_0ffe, 0x1122_3344).unwrap();
        assert_eq!(m.read_u32(0x7000_0ffe).unwrap(), 0x1122_3344);
        assert_eq!(m.read_u16(0x7000_1000).unwrap(), 0x3344);
    }

    #[test]
    fn caller_owned_region() {
        let mut backing = vec![0u8; 0x2000];
        let mut m = Memory::new(0x1000);
        unsafe { m.attach_region(0xffff_8010_0000, backing.as_mut_ptr(), 0x2000) };
        m.write_u32(0xffff_8010_0004, 0xff00_0000).unwrap();
        assert_eq!(backing[4], 0xff);
        assert!(m.is_mapped(0xffff_8010_1fff));
        assert!(!m.is_mapped(0xffff_8010_2000));
    }
}
