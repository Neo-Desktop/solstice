//! Pointers in storage: where a pointer's SID extender lives, and STST's tagged 16-byte
//! pointer (SC21-9037-03 p.10-252, p.10-368).  The exception codes are SC21's (p.2-19/2-20:
//! 18 specification, 40 invalid segment group).

use super::*;
use super::observe::Observer;

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// Where a pointer's SID extender lives: the halfword at the object's segment base + 4.
    /// On the AS/400 the base follows LSGB's reading: in a group whose third byte ends in hex 0
    /// a nonzero 64 KB index names a small segment with its own header; otherwise the 16 MB
    /// group base (SC21 p.10-252, 10-368).  The System/38 has no small segments: every segment
    /// group's header is its first 32 bytes, the SID extender at +4 and the space locator at
    /// +1D (SC21-9037-03 p.9-47, "Segment Group Header").  STST builds pointers with it and
    /// LVT/LVTNU verify against it -- one rule, so a pointer we build verifies.
    pub(crate) fn extender_base(&self, va: VirtualAddress) -> VirtualAddress {
        if self.cpu.arch != Arch::S38 && (va.bits() >> 24) & 0xF == 0 && (va.bits() >> 16) & 0xFF != 0 {
            VirtualAddress::new(va.bits() & !0xFFFF)
        } else {
            va.segment().base()
        }
    }

    /// A tagged 16-byte pointer of type `t` (0 system, 1 instruction, 2 space, 3 data) to `va`
    /// at the quadword `at` (STST's layout, SC21 p.10-368; the group base follows LSGB).
    pub(crate) fn store_ptr(&mut self, at: VirtualAddress, t: u64, va: VirtualAddress, what: &str) -> R<()> {
        self.store_ptr_b0(at, ((t & 3) << 6) as u8, va, what)
    }

    /// `store_ptr` with the whole of byte 0 given (type bits 0-1 and the flag bits 2-7).
    pub(crate) fn store_ptr_b0(&mut self, at: VirtualAddress, b0: u8, va: VirtualAddress, what: &str) -> R<()> {
        if at.bits() & 15 != 0 {
            return prog(0x18, format!("specification ({what} operand not quadword aligned)"));
        }
        let ext = self.u16_(self.extender_base(va) + 4)?;
        let mut q = [0u8; 16];
        q[0] = b0;
        q[8..10].copy_from_slice(&(ext as u16).to_be_bytes());
        q[10..16].copy_from_slice(&va.bits().to_be_bytes()[2..]);
        self.wr(at, &q)?;
        let r = self.xlate(at, 16)?;
        self.set_tag(r, true);
        Ok(())
    }
}
