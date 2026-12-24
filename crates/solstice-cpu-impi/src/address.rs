//! Addresses of the IMPI machine.
//!
//! A virtual address is 48 bits: a 24-bit segment identifier, then a 24-bit offset in the
//! segment. Storage is managed in 512-byte pages; a page in main store occupies one frame. The
//! virtual addresses `8000_0000_0000..8000_FFFF_FFFF` are V=R: they name real storage directly,
//! without translation.

use std::fmt;
use std::ops::{Add, Sub};

/// The bytes in a page, and in the frame that holds it.
pub const PAGE_BYTES: u32 = 512;

const VA_MASK: u64 = (1 << 48) - 1;
const PAGE_MASK: u64 = PAGE_BYTES as u64 - 1;
const VR_SEGMENT_HIGH: u64 = 0x8000;

/// The machine whose architecture the processor follows: the CISC AS/400 (what VLIC was written
/// for: the default, and the only one a machine built from an AS/400 environment declares) or
/// the System/38 (SC21-9037, the IMP manual).  The instruction set is shared; what the
/// architecture decides is the processor's interface to the program around it: the V=R form,
/// the AS/400-only HLIC paths (the bus, the CRE-generation counter) and the S/38's
/// operational-unit tasks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Arch {
    /// The CISC AS/400 as VLIC uses it.
    #[default]
    As400,
    /// The System/38 as SC21-9037-03 describes it.
    S38,
}

/// The S/38's V=R segments: SIDs `0000 0100` through `0000 02FF` (SC21-9037-03 p.2-13, p.8-2:
/// `-011F` on 5381 models 3-5, `-01FF` on models 6-8, `-02FF` on the 5382).  The virtual address
/// is the SID (32 bits) and a 16-bit offset, so V=R address `0000 01ss oooo` is real
/// `ss oooo`: the bits the manual selects for models 6-8 (24-47), carried on through the 02xx
/// SIDs.  (For the 5382 the OCR'd text selects bits 22-47, which would not put SID 0100 at real
/// 0; no 5382 is modelled, so real = the address less `0100 0000` throughout, a choice.)
const S38_VR_FIRST: u64 = 0x0100_0000;
const S38_VR_END: u64 = 0x0300_0000;

impl Arch {
    /// The machine's name, as a stop names it.
    pub const fn name(self) -> &'static str {
        match self {
            Arch::As400 => "AS/400",
            Arch::S38 => "System/38",
        }
    }

    /// The V=R address of `real`.
    pub const fn vr(self, real: RealAddress) -> VirtualAddress {
        match self {
            Arch::As400 => VirtualAddress(VR_SEGMENT_HIGH << 32 | real.0 as u64),
            Arch::S38 => VirtualAddress(S38_VR_FIRST + real.0 as u64),
        }
    }

    /// The real address a V=R address names, or `None` for an address that is translated.
    #[inline]
    pub const fn as_vr(self, va: VirtualAddress) -> Option<RealAddress> {
        match self {
            Arch::As400 if va.0 >> 32 == VR_SEGMENT_HIGH => Some(RealAddress(va.0 as u32)),
            Arch::S38 if va.0 >= S38_VR_FIRST && va.0 < S38_VR_END => Some(RealAddress((va.0 - S38_VR_FIRST) as u32)),
            _ => None,
        }
    }

    /// Whether `va` is V=R (names real storage directly).
    #[inline]
    pub const fn is_vr(self, va: VirtualAddress) -> bool {
        self.as_vr(va).is_some()
    }
}

/// A 48-bit virtual address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VirtualAddress(u64);

impl VirtualAddress {
    /// The address formed by the low 48 bits of `bits` (a base register holds more).
    pub const fn new(bits: u64) -> VirtualAddress {
        VirtualAddress(bits & VA_MASK)
    }

    /// The AS/400's V=R address of `real` ([`Arch::vr`] for either machine's).
    pub const fn vr(real: RealAddress) -> VirtualAddress {
        Arch::As400.vr(real)
    }

    pub const fn bits(self) -> u64 {
        self.0
    }

    pub const fn segment(self) -> SegmentId {
        SegmentId((self.0 >> 24) as u32)
    }

    pub const fn page(self) -> VirtualPage {
        VirtualPage(self.0 & !PAGE_MASK)
    }

    /// The byte's offset in its page.
    pub const fn page_offset(self) -> u32 {
        (self.0 & PAGE_MASK) as u32
    }

    /// The real address an AS/400 V=R address names, or `None` for an address that is
    /// translated ([`Arch::as_vr`] for either machine's).
    pub const fn as_vr(self) -> Option<RealAddress> {
        Arch::As400.as_vr(self)
    }

    /// The address `bytes` further on, wrapping within the 48 bits.
    pub const fn offset(self, bytes: u64) -> VirtualAddress {
        VirtualAddress::new(self.0.wrapping_add(bytes))
    }

    /// Whether the address is an AS/400 V=R address ([`Arch::is_vr`] for either machine's).
    pub const fn is_vr(self) -> bool {
        self.as_vr().is_some()
    }

    /// Whether the address is a multiple of `n` bytes (`n` a power of two: 2 halfword, 4 word,
    /// 8 doubleword, 16 quadword).
    pub const fn is_aligned(self, n: u64) -> bool {
        self.0 & (n - 1) == 0
    }
}

/// `va + n`: [`VirtualAddress::offset`], wrapping within the 48 bits.
impl Add<u64> for VirtualAddress {
    type Output = VirtualAddress;
    fn add(self, bytes: u64) -> VirtualAddress {
        self.offset(bytes)
    }
}

/// `va - n`: the address `n` bytes back, wrapping within the 48 bits.
impl Sub<u64> for VirtualAddress {
    type Output = VirtualAddress;
    fn sub(self, bytes: u64) -> VirtualAddress {
        self.offset(bytes.wrapping_neg())
    }
}

/// `a - b`: the bytes from `b` to `a` (as the 64-bit difference of the bits).
impl Sub<VirtualAddress> for VirtualAddress {
    type Output = u64;
    fn sub(self, from: VirtualAddress) -> u64 {
        self.0.wrapping_sub(from.0)
    }
}

impl fmt::Display for VirtualAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:012X}", self.0)
    }
}

/// The address's bits in hex, as the number formats them (`{va:012X}`).
impl fmt::UpperHex for VirtualAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::UpperHex::fmt(&self.0, f)
    }
}

/// The address's bits in hex, as the number formats them (`{va:012x}`).
impl fmt::LowerHex for VirtualAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::LowerHex::fmt(&self.0, f)
    }
}

/// The segment a virtual address lies in: its high 24 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SegmentId(u32);

impl SegmentId {
    /// The segment named by the low 24 bits of `bits`.
    pub const fn new(bits: u32) -> SegmentId {
        SegmentId(bits & 0xFF_FFFF)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    /// The segment's first byte.
    pub const fn base(self) -> VirtualAddress {
        VirtualAddress((self.0 as u64) << 24)
    }
}

impl fmt::Display for SegmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:06X}", self.0)
    }
}

/// A page of virtual storage, named by the address of its first byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VirtualPage(u64);

impl VirtualPage {
    pub const fn address(self) -> VirtualAddress {
        VirtualAddress(self.0)
    }

    pub const fn segment(self) -> SegmentId {
        self.address().segment()
    }
}

impl fmt::Display for VirtualPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.address().fmt(f)
    }
}

/// An address in main store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RealAddress(u32);

impl RealAddress {
    pub const fn new(bits: u32) -> RealAddress {
        RealAddress(bits)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    /// The address as an index into main store's bytes.
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    pub const fn frame(self) -> Frame {
        Frame(self.0 / PAGE_BYTES)
    }

    /// The byte's offset in its frame.
    pub const fn page_offset(self) -> u32 {
        self.0 % PAGE_BYTES
    }

    /// The address `bytes` further on.
    pub const fn offset(self, bytes: u32) -> RealAddress {
        RealAddress(self.0.wrapping_add(bytes))
    }
}

/// `r + n`: [`RealAddress::offset`].
impl Add<u32> for RealAddress {
    type Output = RealAddress;
    fn add(self, bytes: u32) -> RealAddress {
        self.offset(bytes)
    }
}

/// `r - n`: the address `n` bytes back.
impl Sub<u32> for RealAddress {
    type Output = RealAddress;
    fn sub(self, bytes: u32) -> RealAddress {
        RealAddress(self.0.wrapping_sub(bytes))
    }
}

/// The address as a number (a map key, a value stored as a field).
impl From<RealAddress> for u64 {
    fn from(r: RealAddress) -> u64 {
        r.0 as u64
    }
}

/// The address as a number (a map key, a value stored as a field).
impl From<VirtualAddress> for u64 {
    fn from(va: VirtualAddress) -> u64 {
        va.0
    }
}

/// A frame's first byte.
impl From<Frame> for RealAddress {
    fn from(frame: Frame) -> RealAddress {
        frame.base()
    }
}

impl fmt::Display for RealAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:06X}", self.0)
    }
}

/// The address's bits in hex, as the number formats them (`{r:06X}`).
impl fmt::UpperHex for RealAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::UpperHex::fmt(&self.0, f)
    }
}

/// The address's bits in hex, as the number formats them (`{r:06x}`).
impl fmt::LowerHex for RealAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::LowerHex::fmt(&self.0, f)
    }
}

/// A frame of main store: the 512 bytes that hold one page, numbered from the start of store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Frame(u32);

impl Frame {
    pub const fn new(number: u32) -> Frame {
        Frame(number)
    }

    pub const fn number(self) -> u32 {
        self.0
    }

    /// The frame's first byte.
    pub const fn base(self) -> RealAddress {
        RealAddress(self.0 * PAGE_BYTES)
    }
}

impl fmt::Display for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // as the page directory names it: by its first byte's real address
        self.base().fmt(f)
    }
}

/// One bit for each frame of main store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameSet {
    words: Vec<u64>,
}

impl FrameSet {
    /// The set's words, one bit a frame (a snapshot's).
    pub fn words(&self) -> &[u64] {
        &self.words
    }

    /// A set from its words; `None` when they are not `frames`'s.
    pub fn from_words(frames: usize, words: Vec<u64>) -> Option<FrameSet> {
        (words.len() == frames / 64 + 2).then_some(FrameSet { words })
    }

    /// None of `frames` frames.
    pub fn new(frames: usize) -> FrameSet {
        FrameSet { words: vec![0; frames / 64 + 2] }
    }

    pub fn contains(&self, frame: Frame) -> bool {
        let n = frame.number() as usize;
        self.words.get(n / 64).is_some_and(|w| w >> (n % 64) & 1 == 1)
    }

    /// `frame` in the set; a frame beyond main store is ignored.
    pub fn insert(&mut self, frame: Frame) {
        let n = frame.number() as usize;
        if let Some(w) = self.words.get_mut(n / 64) {
            *w |= 1 << (n % 64);
        }
    }

    /// `frame` out of the set; whether it was in.
    pub fn remove(&mut self, frame: Frame) -> bool {
        let was = self.contains(frame);
        let n = frame.number() as usize;
        if let Some(w) = self.words.get_mut(n / 64) {
            *w &= !(1 << (n % 64));
        }
        was
    }

    /// `frame` in the set or out of it.
    pub fn set(&mut self, frame: Frame, on: bool) {
        if on {
            self.insert(frame)
        } else {
            self.remove(frame);
        }
    }
}

/// A task dispatching element: a task, named by the real address of its TDE.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tde(pub RealAddress);

impl Tde {
    /// The TDE's real address.
    pub const fn address(self) -> RealAddress {
        self.0
    }
}

/// The TDE's real address as a number (a map key, a record field).
impl From<Tde> for u64 {
    fn from(t: Tde) -> u64 {
        t.0 .0 as u64
    }
}

/// The TDE's real address in hex (`{t:06X}`).
impl fmt::UpperHex for Tde {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::UpperHex::fmt(&self.0, f)
    }
}

impl fmt::Display for Tde {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Instructions retired since the processor was built: the machine's time on the instruction
/// clock, and how a run's events are placed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Step(pub u64);

impl Step {
    /// The steps as a number.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// `step + n`: `n` steps later.
impl Add<u64> for Step {
    type Output = Step;
    fn add(self, n: u64) -> Step {
        Step(self.0.saturating_add(n))
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_virtual_address_splits_into_segment_page_and_offset() {
        let va = VirtualAddress::new(0xFFFF_B000_2800_0234);
        assert_eq!(va.to_string(), "B00028000234");
        assert_eq!(va.segment(), SegmentId::new(0xB00028));
        assert_eq!(va.page().to_string(), "B00028000200");
        assert_eq!(va.page_offset(), 0x34);
        assert_eq!(va.as_vr(), None);
        assert_eq!(va.segment().base().to_string(), "B00028000000");
    }

    #[test]
    fn a_vr_address_names_real_storage() {
        let real = RealAddress::new(0x00B0_55C0);
        let va = VirtualAddress::vr(real);
        assert_eq!(va.to_string(), "800000B055C0");
        assert_eq!(va.as_vr(), Some(real));
        assert_eq!(real.frame(), Frame::new(0xB055C0 / 512));
        assert_eq!(real.frame().to_string(), "B05400");
    }

    /// SM1's hand-over names its objects V=R (as SM1's CAT and TDQ do): the prime
    /// TDQ 0000 0100 0358, the init TDE 0000 0100 8E00, its first instruction 0000 0100 93C0.
    #[test]
    fn an_s38_vr_address_is_real_at_its_offset() {
        let s = Arch::S38;
        assert_eq!(s.as_vr(VirtualAddress::new(0x0000_0100_0358)), Some(RealAddress::new(0x358)));
        assert_eq!(s.as_vr(VirtualAddress::new(0x0000_0100_8E00)), Some(RealAddress::new(0x8E00)));
        assert_eq!(s.as_vr(VirtualAddress::new(0x0000_0100_93C0)), Some(RealAddress::new(0x93C0)));
        assert_eq!(s.as_vr(VirtualAddress::new(0x0000_0103_0000)), Some(RealAddress::new(0x3_0000)), "SM1's PD (CAT+1A)");
        assert_eq!(s.as_vr(VirtualAddress::new(0x0000_02FF_FFFF)), Some(RealAddress::new(0x1FF_FFFF)));
        assert_eq!(s.vr(RealAddress::new(0x8E00)).bits(), 0x0000_0100_8E00);
        for v in [0x0000_00D9_0000u64, 0x0000_00FF_FFFF, 0x0000_0300_0000, 0x8000_0000_8E00] {
            assert_eq!(s.as_vr(VirtualAddress::new(v)), None, "{v:012X} is V=V on the S/38");
        }
        assert_eq!(Arch::As400.as_vr(VirtualAddress::new(0x0000_0100_8E00)), None, "and on the AS/400 SID 0100 is V=V");
        assert_eq!(Arch::As400.vr(RealAddress::new(0x8E00)), VirtualAddress::vr(RealAddress::new(0x8E00)));
    }

    #[test]
    fn a_frame_set_holds_its_frames_and_ignores_others() {
        let mut set = FrameSet::new(128);
        set.insert(Frame::new(70));
        set.insert(Frame::new(1_000_000));
        assert!(set.contains(Frame::new(70)));
        assert!(!set.contains(Frame::new(1_000_000)));
        assert!(set.remove(Frame::new(70)));
        assert!(!set.remove(Frame::new(70)));
    }

    #[test]
    fn an_offset_wraps_within_48_bits() {
        assert_eq!(VirtualAddress::new(0xFFFF_FFFF_FFFF).offset(2).bits(), 1);
    }
}
