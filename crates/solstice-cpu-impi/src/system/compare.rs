//! The address compare facility (SC21-9037 p.9-41..9-43): one compare address, set by SACM and
//! reset by RACM.  An instruction fetched from it, or a fetch or store of the fullword holding
//! it, matches as SACM's compare type asks; a match raises the address compare exception.
//!
//! The facility holds the compare address as a real address.  A V=R address is its own; a
//! virtual one is translated when SACM sets it, and when that fails it is kept and loaded the
//! next time an access translates an address in its page.  IPDE of its frame purges the real
//! address and keeps the virtual one (p.9-43).
//!
//! An instruction-fetch match is taken before the instruction executes, the instruction
//! nullified; the TDE's exception mask bit 9 (TDE+0x15 bit 0x40) masks it, and a masked match
//! sets the bit and lets the instruction run, so that the retried instruction completes
//! (p.9-41/9-42).  A data match is taken after the instruction (the unit of operation)
//! completes, the IAR past it; when no instruction is running it waits for the next one to
//! complete.  Either way the exception is recorded in the CRE's concurrent-exception byte
//! (+0x74 bit 3, 0x10; p.6-4), with the ILC 0, and taken through the exception SVL alongside
//! any program exception of the same instruction.  A match with task dispatching disabled is
//! not recognized: it sets the mask bit and processing goes on (p.10-347 note 5).
//!
//! The I/O accesses compared are the stores the IOPs make into main store; their fetches are
//! not compared.  No console sets a compare, so SACM always sets the mode (CC 0).  The facility
//! is not part of the processor's [`State`](super::state::State): a resume starts with it reset,
//! as an IPL does.

use super::observe::Observer;
use super::{Bus, SysImpi, R};
use crate::address::{Frame, RealAddress, VirtualAddress};

/// The kind of access an access-type compare looks at (SACM immediate bits 12-13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccessKind {
    /// `00`: an instruction fetched from the compare address.
    Instruction,
    /// `01`: a fetch or store of the processor's.
    Processor,
    /// `10`: a store of an I/O unit's.
    Io,
    /// `11`: any of them.
    Any,
}

/// What a compare looks for (SACM immediate bits 12-15, SC21-9037 p.10-346).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompareOn {
    /// Bits 14 and 15 off: a fetch or a store of one kind of access, or of any.
    Access(AccessKind),
    /// Bit 14 on, bit 15 off: a store of any kind (bits 12-13 ignored).
    Store,
    /// Bit 15 on: a store of any kind after which the compare address holds the character
    /// (bits 12-14 ignored).
    Character(u8),
}

impl CompareOn {
    /// The compare type SACM's immediate byte gives, with the first operand's character.
    pub(crate) fn of(imm: u8, character: u8) -> CompareOn {
        if imm & 0x01 != 0 {
            CompareOn::Character(character)
        } else if imm & 0x02 != 0 {
            CompareOn::Store
        } else {
            CompareOn::Access(match (imm >> 2) & 3 {
                0 => AccessKind::Instruction,
                1 => AccessKind::Processor,
                2 => AccessKind::Io,
                _ => AccessKind::Any,
            })
        }
    }
}

/// The compare the facility holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AddressCompare {
    pub(crate) on: CompareOn,
    /// The compare address as SACM gave it.
    pub(crate) va: VirtualAddress,
    /// The real address it translates to, while the facility holds one.
    pub(crate) real: Option<RealAddress>,
}

/// A match the unit of operation running has met, not yet taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Matched {
    #[default]
    None,
    /// A fetch or store the compare type asks for.
    Access,
    /// A store under a character compare: a match when the compare address holds the
    /// character once the unit of operation ends.
    Store,
}

/// Who made an access, for the compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Accessor {
    Processor,
    Io,
}

/// The CRE's concurrent-exception bit for an address compare (+0x74 bit 3), as the exception
/// SVL's exception halfword carries it.
pub(crate) const ADDRESS_COMPARE: u16 = 0x1000;

/// The TDE's exception mask bit 9: byte +0x15, 0x40.
const MASK_BIT: u8 = 0x40;

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// SACM: the compare at `va` of type `on` replaces any the program set; the address
    /// translated now when it can be (without a fault).
    pub(crate) fn set_address_compare(&mut self, va: VirtualAddress, on: CompareOn) {
        let real = self.cpu.translate(va);
        self.cpu.compare = Some(AddressCompare { on, va, real });
        self.cpu.compare_matched = Matched::None;
    }

    /// RACM: no compare.
    pub(crate) fn reset_address_compare(&mut self) {
        self.cpu.compare = None;
        self.cpu.compare_matched = Matched::None;
    }

    /// An access translated `va` to the frame at `frame`: a compare address waiting in that page
    /// gets its real address.
    #[inline]
    pub(crate) fn compare_translated(&mut self, va: VirtualAddress, frame: Frame) {
        if let Some(ac) = self.cpu.compare.as_mut() {
            if ac.real.is_none() && ac.va.page() == va.page() {
                ac.real = Some(frame.base() + ac.va.page_offset());
            }
        }
    }

    /// IPDE purged the frame `frame`: a compare address in it loses its real address.
    pub(crate) fn compare_purged(&mut self, frame: Frame) {
        if let Some(ac) = self.cpu.compare.as_mut() {
            if ac.real.is_some_and(|r| r.frame() == frame) {
                ac.real = None;
            }
        }
    }

    /// A data access of `n` bytes at real `r` by `by`, a store when `store`: noted when it covers
    /// the fullword holding the compare address and the compare type asks for it.
    #[inline]
    pub(crate) fn compare_access(&mut self, r: RealAddress, n: usize, by: Accessor, store: bool) {
        let Some(ac) = self.cpu.compare else { return };
        let Some(at) = ac.real else { return };
        if n == 0 {
            return;
        }
        let (w, first, last) = (u64::from(at) >> 2, u64::from(r) >> 2, (u64::from(r) + n as u64 - 1) >> 2);
        if w < first || w > last {
            return;
        }
        let matched = match ac.on {
            CompareOn::Access(kind) => {
                let asked = match kind {
                    AccessKind::Instruction => false,
                    AccessKind::Processor => by == Accessor::Processor,
                    AccessKind::Io => by == Accessor::Io,
                    AccessKind::Any => true,
                };
                if asked {
                    Matched::Access
                } else {
                    Matched::None
                }
            }
            CompareOn::Store if store => Matched::Access,
            CompareOn::Character(_) if store => Matched::Store,
            _ => Matched::None,
        };
        if matched != Matched::None && self.cpu.compare_matched != Matched::Access {
            self.cpu.compare_matched = matched;
        }
    }

    /// Whether the instruction of `n` bytes fetched at real `r` is at the compare address of an
    /// instruction compare and the exception is to be taken.  A masked match sets the mask bit
    /// and the instruction runs; so does any match with task dispatching disabled.
    pub(crate) fn compare_fetch(&mut self, r: RealAddress, n: usize) -> bool {
        let Some(ac) = self.cpu.compare else { return false };
        let Some(at) = ac.real else { return false };
        if !matches!(ac.on, CompareOn::Access(AccessKind::Instruction | AccessKind::Any)) {
            return false;
        }
        if at < r || u64::from(at) >= u64::from(r) + n as u64 {
            return false;
        }
        let Some(t) = self.cpu.cur.map(crate::address::Tde::address) else { return false };
        let mask = self.m8(t + 0x15);
        if mask & MASK_BIT == 0 || !self.cpu.disp_enabled {
            self.put_noted(t + 0x15, &[mask | MASK_BIT]);
            return false;
        }
        true
    }

    /// The match the instruction just ended met, taken: the concurrent-exception bit for its
    /// exception SVL, or 0.  With task dispatching disabled the match is dropped and the mask
    /// bit set.
    pub(crate) fn compare_taken(&mut self) -> R<u16> {
        let m = std::mem::take(&mut self.cpu.compare_matched);
        let hit = match (m, self.cpu.compare) {
            (Matched::Access, _) => true,
            (Matched::Store, Some(AddressCompare { on: CompareOn::Character(c), real: Some(at), .. })) => self.m8(at) == c,
            _ => false,
        };
        if !hit {
            return Ok(0);
        }
        if !self.cpu.disp_enabled {
            if let Some(t) = self.cpu.cur.map(crate::address::Tde::address) {
                let mask = self.m8(t + 0x15);
                self.put_noted(t + 0x15, &[mask | MASK_BIT]);
            }
            return Ok(0);
        }
        Ok(ADDRESS_COMPARE)
    }
}
