//! The hold/free instructions: GHRF `46`, GHR `56`, FHRF `47`, FHR `57`, SCB `36`, RAHR `0D r,5`
//! and RCB `0D r,6` (SC21-9037 p.9-31..9-35 and 10-213..10-234, 10-321, 10-325, 10-348 for the
//! S/38 machine; the AS/400 layout below is inferred from the licensed internal code's use of it).
//!
//! **What the S/38 manual gives.**  A hold (a lock) on an object is a 16-byte hold record (HR); the
//! object's address hashes to an entry of a 4096-byte hold hash table (HHT) whose nonzero value
//! locates the first HR of a PRIMARY chain (the hash synonyms).  The primary chain carries ONE HR per
//! object: a second hold on an object makes the new HR the head of a SECONDARY chain (flag "head of
//! secondary"), which takes the old head's place on the primary chain and links the older HRs of
//! that object through the secondary field; the head's cumulative hold is the OR of the holds below
//! it.  GHRF grants unless an HR of the object held by another task (or an exclusive hold) meets the
//! request's test bits (chain conflict, 36); when the head's cumulative hold meets the test, the
//! secondary chain must be searched and the instruction is nullified with exception 46 (second
//! chain search): the secondary chain is the VMC's to work -- the chain is marked busy and the
//! TDE checkpoint area passes the work on.  FHRF frees the HR matching object, hold and
//! task when it is the object's head; when the head does not match and a secondary chain exists, it
//! frees NOTHING: busy, checkpoint, exception 46 (10-218); no HR at all: end of chain (38); a
//! monitored match: busy, exception 36.  A freed head of secondary hands the head role to the next
//! HR of its secondary chain.  Hold byte 0 on GHRF only tests (no HR, no count, B1 unchanged on a grant;
//! a conflict loads B1 with the conflicting record as any conflict does, p.10-233).
//!
//! **What differs on the AS/400 (inferred from the licensed internal code's use):**
//! * the HHT and the AHR field are not in the CAT but in registers, loaded before each
//!   GHRF/FHRF: **B(D) = the HHT**, **B(E) = an 8-byte AHR field** (+2 = the AHR address);
//!   offsets in the HR area are 20 bits, 16-aligned, written as 3 bytes (`[b0 b1 b2] &
//!   FFFFF0`), the area base is the AHR address & ~FFFFF;
//! * **an HHT entry is 4 bytes, the first HR's offset in bytes 1..3**; the hash is the S/38's
//!   (bytes 2-3 XOR 4-5), masked to 1024 entries;
//! * **the HRB is two halfwords: test, hold**;
//! * the HR: **+0..5 object, +6..7 TDE id** (TDE+0x94), **+8..A the primary chain offset with the
//!   flags in the low nibble of +A** (08 head of secondary, 04 chain busy, 02 end of chain, 01
//!   monitored), **+B the hold, packed**: the hold halfword's low byte, and when its bit 01 is set
//!   the zone half carries the high byte's numeric half (`pack`/`unpack`: a 12-bit hold value);
//!   **+C..E the secondary chain offset (0 = end)**, **+E..F low 12 bits the cumulative hold**; an
//!   exclusive hold is **00F8**;
//! * the checkpoint area for exceptions 36 and 46: **TDE+C1..C3** = the
//!   HR just before the object's HR on the primary chain (0: it is first) -- except FHRF's 46,
//!   where it is the head of secondary itself; **TDE+C4..C7** = a word `00, offset` of an available HR taken off
//!   the AHR chain (GHRF); **TDE+C8..C9** = the HHT entry's byte offset;
//! * the task's hold count is the word at **TDE+B8** (the S/38's halfword at +96);
//! * RAHR's operand is a word register holding an HR offset; the S/38's was a halfword index.
//!
//! **The V2 layout** (OS/400 V2R1/V2R3, inferred the same way; the S/38's
//! Figure 9-3 with a 12-bit hold): **+0 high nibble the flags**
//! (80 head of secondary, 40 busy, 20 end of chain, 10 monitored = V3's 08/04/02/01 << 4), **+0..1
//! low 12 bits the hold**, +2..7 the object, +8..9 the TDE id, **+A..B / +C..D halfword record
//! indexes** (x16 from the area base) of the primary / secondary chain, +E..F the cumulative hold
//! (low 12 bits; the high nibble kept); HHT entries are halfword indexes (2 bytes); the checkpoint
//! is TDE+C0 (the HHT entry's byte offset), +C2 (an HR index), +C4 (the taken available HR's
//! index); RAHR takes a halfword index; V2R1 counts holds in the halfword at TDE+96 (V2R3 and V3R2:
//! the word at TDE+B8).  Which layout: the machine may declare V2R1 (its hold count is not in
//! the data); otherwise decided once, at the first hold instruction, from the available chain's
//! first record (`hold_layout`).
//!
//! **The S/38 layout** (SC21-9037-03 p.9-31..9-35, Figures 9-2/9-3, and the GHRF example of
//! p.10-234..10-236): the HHT and the AHR are **in the CAT**, the HHT's address at CAT+8A..8F and
//! the first available HR's at CAT+92..97, whatever B(D) and B(E) hold; the HHT has 2048 halfword
//! entries, indexed by **(byte 0 EOR byte 1) : (byte 2 EOR byte 4) of the object, masked 07FF**
//! (Figure 9-2: bytes 3 and 5 do not enter it); the HRB is **two bytes: test, hold**; the HR is
//! **+0 the flags** (80 head of secondary, 40 the VMC's secondary-chain bit, 04 busy, 02 end of
//! chain, 01 monitored), **+1 the hold**, +2..7 the object, +8..9 the TDE id (TDE+94), +A..B /
//! +C..D halfword record indexes, **+E the cumulative hold**, +F unused; the task's hold count is
//! the halfword at TDE+96; the checkpoint is TDE+C2 (the HHT entry's offset), +C4 (the index of
//! the HR before the head of secondary), +C6 (the index of the taken available HR) -- but the
//! VMC's hold code reads them at +C0/+C2/+C4, as V2: those are used.
//!
//! **Model limits (marked):** GHRF/FHRF finish in one execution (condition code 3, continue, is
//! never set, so GHR/FHR only run if the VMC issues them first); the secondary-chain bit that
//! marks a request to free the object is the VMC's to set.

use super::*;
use crate::decode::types::Cc;
use super::observe::{HoldEvent, HoldOp, HoldOutcome, HoldRequest, Observer};
use crate::decode::hold::Hold;
use crate::decode::types::{Reg, Storage};

const F_HEAD: u64 = 0x08;
const F_BUSY: u64 = 0x04;
const F_EOC: u64 = 0x02;
const F_MON: u64 = 0x01;
const EXCLUSIVE: u64 = 0x00F8;
const OFF: u64 = 0xF_FFF0;

/// The hold halfword packed into the HR's hold byte (+B).
fn pack(h: u64) -> u64 {
    if h & 1 != 0 {
        (h >> 8 & 0xF) << 4 | (h & 0xF)
    } else {
        h & 0xFF
    }
}
/// The HR's hold byte as a 12-bit hold value (what test bits and cumulative holds meet).
const fn unpack(b: u64) -> u64 {
    if b & 1 != 0 {
        (b >> 4) << 8 | (b & 0xF)
    } else {
        b
    }
}

/// Where the object's hold record sits on its primary chain.
struct Found {
    /// The HR before it on the primary chain (None: first).
    prev: Option<VirtualAddress>,
    hr: VirtualAddress,
}

/// Which release's hold record layout the machine has: the V2 record with the hold count in
/// the halfword at TDE+96 (V2R1) or the word at TDE+B8 (V2R3), or the V3 record.  Undecided
/// until the first hold instruction, which decides between V2R3 and V3 from the data; V2R1 is
/// the machine's to declare before that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldLayout {
    Undecided,
    V2R1,
    V2R3,
    V3,
    /// The System/38's (the module doc's S/38 layout): taken whenever the machine is one.
    S38,
}

/// Where a hold record's fields and an HHT entry's link sit, by layout (the module doc's two
/// layouts; `Undecided` reads as V3).  Offsets are from the record's (the entry's) address.
impl HoldLayout {
    const fn v2(self) -> bool {
        matches!(self, HoldLayout::V2R1 | HoldLayout::V2R3)
    }
    /// Halfword record indexes in the links and the HHT (V2 and S/38).
    const fn indexed(self) -> bool {
        matches!(self, HoldLayout::V2R1 | HoldLayout::V2R3 | HoldLayout::S38)
    }
    /// The HR area's header, which no available record lies in: V2R1 0x40 bytes (the records
    /// chained from +40), V2R3 0x100 (from +100); V3 and the S/38: only offset 0, 'empty' in a
    /// hash-table entry, is refused.
    const fn header_len(self) -> u64 {
        match self {
            HoldLayout::V2R1 => 0x40,
            HoldLayout::V2R3 => 0x100,
            _ => 1,
        }
    }
    /// The task's hold count: (offset in the TDE, bytes).
    pub const fn count_at(self) -> (u64, u64) {
        match self {
            HoldLayout::V2R1 | HoldLayout::S38 => (0x96, 2),
            _ => (0xB8, 4),
        }
    }
    /// The byte carrying the flags: V3 +A (low nibble), V2 +0 (high nibble), S/38 +0.
    pub const fn flags_at(self) -> u64 {
        if self.indexed() { 0 } else { 0xA }
    }
    /// The flags in that byte (as V3's 08/04/02/01).
    pub const fn flags_of(self, byte: u64) -> u64 {
        match self {
            HoldLayout::S38 => (byte & 0x80) >> 4 | (byte & 0x07),
            _ if self.v2() => byte >> 4,
            _ => byte & 0x0F,
        }
    }
    /// That byte with its flags replaced by `flags`.
    pub const fn with_flags(self, byte: u64, flags: u64) -> u64 {
        match self {
            HoldLayout::S38 => (byte & 0x78) | (flags & 0x08) << 4 | (flags & 0x07),
            _ if self.v2() => (flags & 0x0F) << 4 | (byte & 0x0F),
            _ => (byte & 0xF0) | (flags & 0x0F),
        }
    }
    /// The primary chain's link: V3 +8..A, V2 and S/38 +A..B.
    pub const fn next_at(self) -> u64 {
        if self.indexed() { 0xA } else { 8 }
    }
    /// The secondary chain's link: +C (both).
    pub const fn sec_at(self) -> u64 {
        0xC
    }
    /// A link's bytes: V3 3 (an offset, `& FFFFF0`), V2 2 (a record index).
    pub const fn link_bytes(self) -> u64 {
        if self.indexed() { 2 } else { 3 }
    }
    /// The offset in the HR area a link's bytes (big-endian) name.
    pub const fn link_of(self, raw: u64) -> u64 {
        if self.indexed() { raw << 4 } else { raw & OFF }
    }
    /// The object: V3 +0..5, V2 and S/38 +2..7.
    pub const fn obj_at(self) -> u64 {
        if self.indexed() { 2 } else { 0 }
    }
    /// The TDE id: V3 +6..7, V2 and S/38 +8..9.
    pub const fn tde_at(self) -> u64 {
        if self.indexed() { 8 } else { 6 }
    }
    /// The hold: V3 the packed byte +B, V2 the low 12 bits of +0..1, S/38 the byte +1.
    pub const fn hold_at(self) -> u64 {
        match self {
            HoldLayout::S38 => 1,
            _ if self.v2() => 0,
            _ => 0xB,
        }
    }
    /// The hold field's bytes.
    pub const fn hold_bytes(self) -> u64 {
        if self.v2() { 2 } else { 1 }
    }
    /// The 12-bit hold the field's bytes (big-endian) carry (the S/38's: 8 bits).
    pub const fn hold_of(self, raw: u64) -> u64 {
        match self {
            HoldLayout::S38 => raw & 0xFF,
            _ if self.v2() => raw & 0x0FFF,
            _ => unpack(raw),
        }
    }
    /// The cumulative hold: the low 12 bits of the halfword +E..F (both).
    pub const fn cum_at(self) -> u64 {
        0xE
    }
    /// The cumulative hold in that halfword (the S/38's: its first byte).
    pub const fn cum_of(self, half: u64) -> u64 {
        match self {
            HoldLayout::S38 => half >> 8,
            _ => half & 0x0FFF,
        }
    }
    /// An HHT entry's bytes: V3 4, V2 and S/38 2.
    pub const fn slot_bytes(self) -> u64 {
        if self.indexed() { 2 } else { 4 }
    }
    /// The first HR's link in an HHT entry: V3 bytes 1..3, V2 and S/38 the entry.
    pub const fn slot_link_at(self) -> u64 {
        if self.indexed() { 0 } else { 1 }
    }
    /// The HHT entry index `object` hashes to (the S/38's hash: bytes 2-3 XOR bytes 4-5 of the
    /// 48-bit address, masked to 1024 entries).
    pub const fn slot_index(object: u64) -> u64 {
        // bytes 2-3 are bits 31..16 of the 48-bit address, bytes 4-5 bits 15..0
        (((object >> 16) & 0xFFFF) ^ (object & 0xFFFF)) & 0x03FF
    }
    /// The S/38's HHT entry index (SC21-9037-03 Figure 9-2, p.9-33): byte 0 EOR byte 1, byte 2
    /// EOR byte 4, masked 07FF.
    pub const fn s38_slot_index(object: u64) -> u64 {
        let (b0, b1, b2, b4) = (object >> 40 & 0xFF, object >> 32 & 0xFF, object >> 24 & 0xFF, object >> 8 & 0xFF);
        ((b0 ^ b1) << 8 | (b2 ^ b4)) & 0x07FF
    }
    /// The address of `object`'s entry in the HHT at `hht`.
    pub fn slot_entry(self, hht: VirtualAddress, object: u64) -> VirtualAddress {
        let index = match self {
            HoldLayout::S38 => Self::s38_slot_index(object),
            _ => Self::slot_index(object),
        };
        hht + self.slot_bytes() * index
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// The V2 layout? Decided at the first hold instruction from the available chain's first
    /// record X: V2 when its TDE id +8..9 is 0, its +A..B
    /// is its own index + 1 and +0..1 carries no flags or hold; V3R2's +A..B ends in a 00 byte.
    fn v2(&self) -> bool {
        self.cpu.hold_layout.v2()
    }
    fn indexed(&self) -> bool {
        self.cpu.hold_layout.indexed()
    }
    fn s38(&self) -> bool {
        self.cpu.hold_layout == HoldLayout::S38
    }

    /// Whether the hold tables are the CAT's: the hash table named at CAT+88..8F and the
    /// first available record at CAT+90..97 (SC21-9037-03, the CAT's fields 88 and 90).  So on
    /// the System/38 and on OS/400 V1 (declared with the S/38's layout); V2 and later name
    /// both in registers at each hold instruction, and their CAT+88 is something else.
    pub(crate) fn hold_tables_in_cat(&self) -> bool {
        self.cpu.arch == Arch::S38 || self.cpu.hold_layout == HoldLayout::S38
    }

    /// (HHT, AHR field): B(D) and B(E); on the S/38 the CAT's (the HHT at CAT+8A, the AHR at
    /// CAT+92, the field taken as CAT+90 so that its +2 is the address).
    fn hold_fields(&self) -> (VirtualAddress, VirtualAddress) {
        if self.hold_tables_in_cat() {
            return (self.va6(real(0x8A)), self.vr(real(0x90)));
        }
        (self.cpu.va(Reg::new(0xD)), self.cpu.va(Reg::new(0xE)))
    }

    /// The HRB's test and hold: two halfwords; the S/38's two bytes (Figure 9-3).
    fn hold_request_block(&mut self, hrb: VirtualAddress) -> R<(u64, u64)> {
        if self.hold_tables_in_cat() {
            return Ok((self.u8_(hrb)?, self.u8_(hrb + 1)?));
        }
        Ok((self.u16_(hrb)?, self.u16_(hrb + 2)?))
    }

    /// (HHT, AHR field, HR area base) for a hold instruction ([`hold_fields`](Self::hold_fields)),
    /// the area base AHR & !0xFFFFF.
    fn hold_ctx(&mut self) -> R<(VirtualAddress, VirtualAddress, VirtualAddress)> {
        if self.cpu.arch == Arch::S38 {
            self.cpu.hold_layout = HoldLayout::S38;
        }
        let (hht, ahrf) = self.hold_fields();
        let ahr = VirtualAddress::new(self.a6(ahrf + 2)?);
        let hra = VirtualAddress::new(ahr.bits() & !0xF_FFFF);
        if self.cpu.hold_layout == HoldLayout::Undecided {
            let idx = (ahr - hra) >> 4;
            let v2 = idx >= 0x10 && self.u16_(ahr + 8)? == 0 && self.u16_(ahr + 0xA)? == idx + 1 && self.u16_(ahr)? == 0;
            self.cpu.hold_layout = if v2 { HoldLayout::V2R3 } else { HoldLayout::V3 };
        }
        Ok((hht, ahrf, hra))
    }

    /// The HHT entry's address for `obj` (S/38 hash: bytes 2-3 XOR bytes 4-5; 4-byte entries,
    /// V2: 2-byte).
    fn hold_slot_of(&mut self, hht: VirtualAddress, obj: u64) -> VirtualAddress {
        self.cpu.hold_layout.slot_entry(hht, obj)
    }

    /// A link field at `va`: V3 a 3-byte offset (`& FFFFF0`), V2 a halfword record index.
    fn link(&mut self, va: VirtualAddress) -> R<u64> {
        let l = self.cpu.hold_layout;
        let raw = if l.link_bytes() == 2 { self.u16_(va)? } else { self.u16_(va)? << 8 | self.u8_(va + 2)? };
        Ok(l.link_of(raw))
    }
    fn slot_first(&mut self, slot: VirtualAddress) -> R<u64> {
        self.link(slot + self.cpu.hold_layout.slot_link_at())
    }
    fn set_slot_first(&mut self, slot: VirtualAddress, off: u64) -> R<()> {
        if self.indexed() {
            return self.w16(slot, (off >> 4) & 0xFFFF);
        }
        self.w8(slot, 0)?;
        self.w16(slot + 1, (off >> 8) & 0xFFFF)?;
        self.w8(slot + 3, off & 0xF0)
    }

    fn hr_flags(&mut self, hr: VirtualAddress) -> R<u64> {
        let l = self.cpu.hold_layout;
        Ok(l.flags_of(self.u8_(hr + l.flags_at())?))
    }
    fn hr_set_flags(&mut self, hr: VirtualAddress, flags: u64) -> R<()> {
        let l = self.cpu.hold_layout;
        let b = self.u8_(hr + l.flags_at())?;
        self.w8(hr + l.flags_at(), l.with_flags(b, flags))
    }
    /// The primary chain's next HR, as an offset in the area.
    fn hr_next_off(&mut self, hr: VirtualAddress) -> R<u64> {
        self.link(hr + self.cpu.hold_layout.next_at())
    }
    fn hr_next(&mut self, hra: VirtualAddress, hr: VirtualAddress) -> R<VirtualAddress> {
        Ok(hra + self.hr_next_off(hr)?)
    }
    /// Write the primary chain offset and the flags (V3: +8..A, the flags in +A's low nibble).
    fn hr_set_link(&mut self, hr: VirtualAddress, off: u64, flags: u64) -> R<()> {
        let at = hr + self.cpu.hold_layout.next_at();
        if self.indexed() {
            self.w16(at, (off >> 4) & 0xFFFF)?;
            return self.hr_set_flags(hr, flags);
        }
        self.w16(at, (off >> 8) & 0xFFFF)?;
        self.w8(at + 2, (off & 0xF0) | (flags & 0x0F))
    }
    fn hr_sec(&mut self, hr: VirtualAddress) -> R<u64> {
        self.link(hr + self.cpu.hold_layout.sec_at())
    }
    /// The HR's object (V3 +0..5, V2 +2..7), TDE id (V3 +6, V2 +8) and 12-bit hold.
    fn hr_obj(&mut self, hr: VirtualAddress) -> R<u64> {
        self.a6(hr + self.cpu.hold_layout.obj_at())
    }
    fn hr_tde(&mut self, hr: VirtualAddress) -> R<u64> {
        self.u16_(hr + self.cpu.hold_layout.tde_at())
    }
    fn hr_hold(&mut self, hr: VirtualAddress) -> R<u64> {
        let l = self.cpu.hold_layout;
        let raw = if l.hold_bytes() == 2 { self.u16_(hr + l.hold_at())? } else { self.u8_(hr + l.hold_at())? };
        Ok(l.hold_of(raw))
    }
    /// A fresh HR's object, TDE id and hold (its links are written after).
    fn hr_fill(&mut self, hr: VirtualAddress, obj: u64, me: u64, hold: u64) -> R<()> {
        let l = self.cpu.hold_layout;
        self.w48(hr + l.obj_at(), obj)?;
        self.w16(hr + l.tde_at(), me)?;
        if self.s38() {
            return self.w8(hr + l.hold_at(), hold & 0xFF);
        }
        if self.v2() {
            let b = self.u16_(hr + l.hold_at())?;
            return self.w16(hr + l.hold_at(), (b & 0xF000) | (hold & 0x0FFF));
        }
        self.w8(hr + l.hold_at(), pack(hold))
    }
    fn hr_cum(&mut self, hr: VirtualAddress) -> R<u64> {
        let l = self.cpu.hold_layout;
        Ok(l.cum_of(self.u16_(hr + l.cum_at())?))
    }
    /// Write +C..F: the secondary chain offset and the cumulative hold.
    fn hr_set_sec(&mut self, hr: VirtualAddress, sec: u64, cum: u64) -> R<()> {
        let l = self.cpu.hold_layout;
        if self.s38() {
            self.w16(hr + l.sec_at(), (sec >> 4) & 0xFFFF)?;
            return self.w8(hr + l.cum_at(), cum & 0xFF);
        }
        if self.v2() {
            self.w16(hr + l.sec_at(), (sec >> 4) & 0xFFFF)?;
            let b = self.u16_(hr + l.cum_at())?;
            return self.w16(hr + l.cum_at(), (b & 0xF000) | (cum & 0x0FFF));
        }
        self.w16(hr + l.sec_at(), (sec >> 8) & 0xFFFF)?;
        self.w16(hr + l.cum_at(), (sec & 0xF0) << 8 | (cum & 0x0FFF))
    }

    /// The object's HR on the primary chain starting at `head`, if any.
    fn hold_find(&mut self, hra: VirtualAddress, head: VirtualAddress, obj: u64) -> R<Option<Found>> {
        let (mut prev, mut hr) = (None, head);
        for _ in 0..0x10000 {
            if self.hr_obj(hr)? == obj {
                return Ok(Some(Found { prev, hr }));
            }
            if self.hr_flags(hr)? & F_EOC != 0 {
                break;
            }
            prev = Some(hr);
            hr = self.hr_next(hra, hr)?;
        }
        Ok(None)
    }

    /// The TDE checkpoint area (+C1..C9) for the VMC's hold exception handler: `c1` a 3-byte HR offset,
    /// `c4` a word (an available HR's offset, GHRF 46 only), the HHT entry's byte offset.
    fn hold_checkpoint(&mut self, c1: u64, c4: Option<u64>, slot_off: u64) -> R<()> {
        let t = self.vr(self.task());
        // the S/38 as V2: TDE+C0 the HHT entry's offset, +C2 the index of the HR before the head
        // of secondary, +C4 the taken available HR's index.  SC21-9037-03 p.10-234 prints
        // C2/C4/C6, but the VMC's hold code reads C0/C2/C4: the consumer's offsets are kept
        if self.indexed() {
            self.w16(t + 0xC0, slot_off)?;
            self.w16(t + 0xC2, (c1 >> 4) & 0xFFFF)?;
            if let Some(c4) = c4 {
                self.w16(t + 0xC4, (c4 >> 4) & 0xFFFF)?;
            }
            return Ok(());
        }
        self.w16(t + 0xC1, (c1 >> 8) & 0xFFFF)?;
        self.w8(t + 0xC3, c1 & 0xF0)?;
        if let Some(c4) = c4 {
            self.w32(t + 0xC4, c4)?;
        }
        self.w16(t + 0xC8, slot_off)
    }

    /// Exceptions 36/46: the chain (its first HR) is marked busy, the checkpoint written, the
    /// operation nullified -- the work passes on to the VMC's handler (SC21-9037 p.10-218).
    fn hold_pass_on<T>(&mut self, code: u8, head: VirtualAddress, c1: u64, c4: Option<u64>, slot_off: u64, why: String) -> R<T> {
        let f = self.hr_flags(head)?;
        self.hr_set_flags(head, f | F_BUSY)?;
        self.hold_checkpoint(c1, c4, slot_off)?;
        self.hold_exc(code, why)
    }

    /// The task's hold count: TDE+B8, a word (the S/38's halfword at TDE+96 moved, V2R1 keeping
    /// it there; the hold exception handler keeps it on its own grants, frees and hand-overs).
    fn hold_count(&mut self, delta: i64) -> R<()> {
        let (at, bytes) = self.cpu.hold_layout.count_at();
        let t = self.vr(self.task() + at as u32);
        if bytes == 2 {
            let n = self.u16_(t)?;
            return self.w16(t, (n as i64 + delta) as u64 & 0xFFFF);
        }
        let n = self.u32_(t)?;
        self.w32(t, (n as i64 + delta) as u64 & M32)
    }

    /// Take the first available HR off the AHR chain (end of chain, 38, when it is the last).
    fn take_available(&mut self, ahrf: VirtualAddress, hra: VirtualAddress) -> R<VirtualAddress> {
        let new = VirtualAddress::new(self.a6(ahrf + 2)?);
        // guard: an available HR never lies in the area header (V2R1: offsets below 0x40, V2R3:
        // below 0x100; any layout: offset 0 is 'empty' in a hash-table entry)
        let off = new.bits() & 0xF_FFFF;
        if off < self.cpu.hold_layout.header_len() {
            return check(format!("hold model: the available-HR chain points into the area header at {new:012X}"));
        }
        if self.hr_flags(new)? & F_EOC != 0 {
            return self.hold_exc(0x38, format!("end of the available hold-record chain at {new:012X}"));
        }
        let next = self.hr_next(hra, new)?;
        self.w48(ahrf + 2, next.into())?;
        Ok(new)
    }

    /// For an observer that [watches holds](Observer::watches_holds): what a GHR/FHR read
    /// before it acted (the AHR read again, as it stands then).
    fn hold_request(&mut self, test: u64, hold: u64, ahrf: VirtualAddress, entry: u64, me: u64) -> Option<HoldRequest> {
        if !self.observer.watches_holds() {
            return None;
        }
        let ahr = VirtualAddress::new(self.a6(ahrf + 2).unwrap_or(0));
        Some(HoldRequest { test: test as u16, hold: hold as u16, ahr, entry, tde_id: me as u16 })
    }

    /// A GHR/FHR executed: the observer is told what it was asked (`request`, when it got that
    /// far), how it ended, and the task's hold count after.
    fn hold_event(&mut self, op: HoldOp, b1: Reg, object: u64, request: Option<HoldRequest>, r: &R<()>) {
        let outcome = match r {
            Ok(()) => HoldOutcome::Ok { cc: self.cpu.cc, register: b1, b1: self.cpu.b[b1.index()] },
            Err(Fault::Prog(a)) => HoldOutcome::Exception { code: a.code, why: &a.why },
            Err(Fault::Nullify) => HoldOutcome::Nullified,
            Err(Fault::NotImpl(m)) => HoldOutcome::NotImplemented(m),
            // a hold instruction never operates the bus, so never waits for it
            Err(Fault::Halt(_)) | Err(Fault::Suspend) => HoldOutcome::Halt,
        };
        let (hht, ahr_field) = self.hold_fields();
        let area = self.cpu.peek(ahr_field + 2, 6).map(|b| VirtualAddress::new(u64::from_be_bytes([0, 0, b[0], b[1], b[2], b[3], b[4], b[5]]) & !0xF_FFFF));
        // the hold count's place (`hold_count`), read as it stands
        let (off, n) = self.cpu.hold_layout.count_at();
        let count = self.cpu.cur.map(u64::from).and_then(|t| {
            let at = t + off;
            let b = self.cpu.mem.bytes.get(at as usize..(at + n) as usize)?;
            Some(b.iter().fold(0u64, |v, x| v << 8 | u64::from(*x)))
        });
        let event = HoldEvent { op, object: VirtualAddress::new(object), hht, ahr_field, area, layout: self.cpu.hold_layout, request, count, outcome };
        self.observer.hold(&view!(self), &event);
    }

    fn my_tde_id(&mut self) -> R<u64> {
        let t = self.task();
        self.u16_(self.vr(t + 0x94))
    }
    fn hold_exc<T>(&mut self, code: u8, why: String) -> R<T> {
        self.cpu.ilc = 0;
        Err(Fault::Prog(Access { code, why, nullify: true, va: None }))
    }

    /// The hold-record instructions of [`Hold`].
    pub(crate) fn exec_hold(&mut self, insn: Hold) -> R<()> {
        match insn {
            Hold::Ghrf { hr, object, hrb } => self.op_ghr(hr, object, hrb, HoldOp::Ghrf),
            Hold::Ghr { hr, object, hrb } => self.op_ghr(hr, object, hrb, HoldOp::Ghr),
            Hold::Fhrf { hr, object, hrb } => self.op_fhr(hr, object, hrb, HoldOp::Fhrf),
            Hold::Fhr { hr, object, hrb } => self.op_fhr(hr, object, hrb, HoldOp::Fhr),
            Hold::Scb { hr, object } => self.op_scb(hr, object),
            Hold::Rahr { hr } => self.op_rahr(hr),
            Hold::Rcb { object } => self.op_rcb(object),
        }
    }

    /// GHRF / GHR (`op`).
    fn op_ghr(&mut self, b1: Reg, r3: Reg, hrb: Storage, op: HoldOp) -> R<()> {
        let object = self.cpu.b[r3.index()] & M48;
        let mut request = None;
        let r = self.op_ghr_body(b1, r3, hrb, op, &mut request);
        if self.observer.watches_holds() {
            self.hold_event(op, b1, object, request, &r);
        }
        r
    }
    fn op_ghr_body(&mut self, b1: Reg, r3: Reg, hrb: Storage, op: HoldOp, request: &mut Option<HoldRequest>) -> R<()> {
        let first = op == HoldOp::Ghrf;
        let (b1, r3, hrb) = (b1, r3, self.ea_of(hrb));
        let obj = self.cpu.b[r3.index()] & M48;
        let (test, hold) = self.hold_request_block(hrb)?;
        let (hht, ahrf, hra) = self.hold_ctx()?;
        let slot = self.hold_slot_of(hht, obj);
        let v = self.slot_first(slot)?;
        let me = self.my_tde_id()?;
        *request = self.hold_request(test, hold, ahrf, v, me);
        let head = hra + v;
        let found = if v != 0 {
            if first && self.hr_flags(head)? & F_BUSY != 0 {
                return self.hold_exc(0x04, format!("hold chain busy at {head:012X}"));
            }
            self.hold_find(hra, head, obj)?
        } else {
            None
        };
        if let Some(Found { prev, hr }) = &found {
            let (prev, hr) = (*prev, *hr);
            let h = self.hr_hold(hr)?;
            if test & h != 0 && (h == EXCLUSIVE || self.hr_tde(hr)? != me) {
                // the conflicting record goes to B1 whatever the hold: a test-only request (hold
                // 0) too -- the VMC's exception handler reads the saved B1 to tell a seize
                // conflict from a lock conflict (SC21-9037-03 p.10-233, Conflicts)
                self.cpu.b[b1.index()] = hr.into();
                let c1 = prev.map_or(0, |p| p - hra);
                return self.hold_pass_on(0x36, head, c1, None, slot - hht, format!("chain conflict: {obj:012X} held {h:03X} at {hr:012X}"));
            }
            if self.hr_flags(hr)? & F_HEAD != 0 && test & self.hr_cum(hr)? != 0 {
                // the secondary chain must be searched: the VMC's work (exception 46)
                let avail = self.take_available(ahrf, hra)?;
                let c1 = prev.map_or(0, |p| p - hra);
                return self.hold_pass_on(0x46, head, c1, Some(avail - hra), slot - hht, format!("second chain search: grant {hold:04X} on {obj:012X}"));
            }
        }
        if hold == 0 {
            self.cpu.cc = Cc::new(0);
            return Ok(());
        }
        let new = self.take_available(ahrf, hra)?;
        self.hr_fill(new, obj, me, hold)?;
        let newoff = new - hra;
        match found {
            None => {
                // first hold on the object: the new HR goes to the front of the primary chain
                self.hr_set_link(new, v, if v == 0 { F_EOC } else { 0 })?;
                self.hr_set_sec(new, 0, 0)?;
            }
            Some(Found { prev, hr: old }) => {
                // the new HR becomes the object's head of secondary, in front of the chain; the
                // old head leaves the primary chain and points back at the new one
                let oflags = self.hr_flags(old)?;
                let cum = self.hr_hold(old)? | self.hr_cum(old)?;
                self.hr_set_sec(new, old - hra, cum)?;
                let onext = self.hr_next_off(old)?;
                match prev {
                    None => self.hr_set_link(new, onext, F_HEAD | (oflags & F_EOC))?,
                    Some(p) => {
                        let pf = self.hr_flags(p)?;
                        self.hr_set_link(p, onext, (pf & !F_EOC) | (oflags & F_EOC))?;
                        self.hr_set_link(new, v, F_HEAD)?;
                    }
                }
                self.hr_set_link(old, newoff, oflags & F_MON)?;
            }
        }
        self.set_slot_first(slot, newoff)?;
        self.hold_count(1)?;
        self.cpu.b[b1.index()] = new.into();
        self.cpu.cc = Cc::new(0);
        Ok(())
    }

    /// FHRF / FHR (`op`).
    fn op_fhr(&mut self, b1: Reg, r3: Reg, hrb: Storage, op: HoldOp) -> R<()> {
        let object = self.cpu.b[r3.index()] & M48;
        let mut request = None;
        let r = self.op_fhr_body(b1, r3, hrb, op, &mut request);
        if self.observer.watches_holds() {
            self.hold_event(op, b1, object, request, &r);
        }
        r
    }
    fn op_fhr_body(&mut self, b1: Reg, r3: Reg, hrb: Storage, op: HoldOp, request: &mut Option<HoldRequest>) -> R<()> {
        let first = op == HoldOp::Fhrf;
        let (b1, r3, hrb) = (b1, r3, self.ea_of(hrb));
        let obj = self.cpu.b[r3.index()] & M48;
        let hold = self.hold_request_block(hrb)?.1;
        let (hht, ahrf, hra) = self.hold_ctx()?;
        let slot = self.hold_slot_of(hht, obj);
        let v = self.slot_first(slot)?;
        let me = self.my_tde_id()?;
        *request = self.hold_request(0, hold, ahrf, v, me);
        if v == 0 {
            return self.hold_exc(0x38, format!("free of {obj:012X}: empty chain"));
        }
        let head = hra + v;
        if first && self.hr_flags(head)? & F_BUSY != 0 {
            return self.hold_exc(0x04, format!("hold chain busy at {head:012X}"));
        }
        let Some(Found { prev, hr }) = self.hold_find(hra, head, obj)? else {
            return self.hold_exc(0x38, format!("free of {obj:012X} hold {hold:04X}: no hold record for the object"));
        };
        let fl = self.hr_flags(hr)?;
        let want = match self.cpu.hold_layout {
            HoldLayout::S38 => hold & 0xFF,
            l if l.v2() => hold & 0x0FFF,
            _ => unpack(pack(hold)),
        };
        if self.hr_hold(hr)? != want || self.hr_tde(hr)? != me {
            if fl & F_HEAD != 0 {
                // the match (if any) is on the secondary chain: nothing is freed here (SC21 10-218)
                return self.hold_pass_on(0x46, head, hr - hra, None, slot - hht, format!("second chain search: free {hold:04X} on {obj:012X}"));
            }
            return self.hold_exc(0x38, format!("free of {obj:012X} hold {hold:04X}: no matching hold record"));
        }
        if fl & F_MON != 0 {
            // the VMC frees it: the checkpoint names the HR before it on the primary chain
            // (0: first, then the HHT entry) -- the S/38's FHRF programming note
            self.cpu.b[b1.index()] = hr.into();
            let c1 = prev.map_or(0, |p| p - hra);
            return self.hold_pass_on(0x36, head, c1, None, slot - hht, format!("free of a monitored hold at {hr:012X}"));
        }
        let next = self.hr_next_off(hr)?;
        // what takes the freed HR's place on the primary chain: the next HR of its secondary
        // chain (the new head of secondary unless it is the last), or the rest of the chain
        let (repl, eoc) = if fl & F_HEAD != 0 {
            let s = hra + self.hr_sec(hr)?;
            let sf = self.hr_flags(s)?;
            let head_bit = if self.hr_sec(s)? != 0 { F_HEAD } else { 0 };
            self.hr_set_link(s, next, (sf & F_MON) | head_bit | (fl & F_EOC))?;
            (s - hra, false)
        } else {
            (next, fl & F_EOC != 0)
        };
        match prev {
            None if eoc => self.set_slot_first(slot, 0)?,
            None => self.set_slot_first(slot, repl)?,
            Some(p) => {
                let pf = self.hr_flags(p)?;
                let off = if eoc { self.hr_next_off(p)? } else { repl };
                self.hr_set_link(p, off, if eoc { pf | F_EOC } else { pf })?;
            }
        }
        // a removed head takes the busy flag with it: the new head is not busy
        self.op_return_hr(hr, ahrf, hra)?;
        self.hold_count(-1)?;
        self.cpu.b[b1.index()] = hr.into();
        self.cpu.cc = Cc::new(0);
        Ok(())
    }

    /// Put `hr` at the front of the available chain (RAHR's body): flags, TDE id, secondary
    /// chain and cumulative hold zero.
    fn op_return_hr(&mut self, hr: VirtualAddress, ahrf: VirtualAddress, hra: VirtualAddress) -> R<()> {
        let ahr = VirtualAddress::new(self.a6(ahrf + 2)?);
        if self.indexed() {
            // +0..1 (flags, hold), +8..9 (TDE id), +C..F zero; +A..B the old AHR's index
            self.w16(hr, 0)?;
            self.w16(hr + 8, 0)?;
            self.w32(hr + 0xC, 0)?;
            self.w16(hr + 0xA, ((ahr - hra) >> 4) & 0xFFFF)?;
            return self.w48(ahrf + 2, hr.into());
        }
        self.w16(hr + 6, 0)?;
        self.w32(hr + 0xC, 0)?;
        self.hr_set_link(hr, ahr - hra, 0)?;
        self.w48(ahrf + 2, hr.into())
    }

    /// SCB `36 r1,r2`: B(r1) <- the first HR of B(r2)'s chain, set busy; CC 1 when empty.
    fn op_scb(&mut self, hr: Reg, object: Reg) -> R<()> {
        let (r1, r2) = (hr, object);
        let obj = self.cpu.b[r2.index()] & M48;
        let (hht, _, hra) = self.hold_ctx()?;
        let v = { let slot = self.hold_slot_of(hht, obj); self.slot_first(slot) }?;
        if v == 0 {
            self.cpu.cc = Cc::new(1);
            return Ok(());
        }
        let head = hra + v;
        let f = self.hr_flags(head)?;
        if f & F_BUSY != 0 {
            return self.hold_exc(0x04, format!("SCB: chain busy at {head:012X}"));
        }
        self.hr_set_flags(head, f | F_BUSY)?;
        self.cpu.b[r1.index()] = head.into();
        self.cpu.cc = Cc::new(0);
        Ok(())
    }

    /// RCB `0D r,6`: reset the busy flag of B(r)'s chain.
    fn op_rcb(&mut self, r: Reg) -> R<()> {
        let obj = self.cpu.b[r.index()] & M48;
        let (hht, _, hra) = self.hold_ctx()?;
        let v = { let slot = self.hold_slot_of(hht, obj); self.slot_first(slot) }?;
        if v == 0 {
            return prog(0x18, format!("RCB: empty chain for {obj:012X}"));
        }
        let head = hra + v;
        let f = self.hr_flags(head)?;
        if f & F_BUSY == 0 {
            return prog(0x18, format!("RCB: chain not busy at {head:012X}"));
        }
        self.hr_set_flags(head, f & !F_BUSY)
    }

    /// RAHR `0D r,5`: return the HR at the offset in W(r) to the available chain (the S/38's
    /// operand was a halfword index; VLIC loads a word offset).
    fn op_rahr(&mut self, r: Reg) -> R<()> {
        let (_, ahrf, hra) = self.hold_ctx()?;
        // V2: a halfword index (SC21 p.10-325)
        let hr = if self.indexed() { hra + ((self.r(r) & 0xFFFF) << 4) } else { hra + (self.w(r) & OFF) };
        self.op_return_hr(hr, ahrf, hra)
    }
}

#[cfg(test)]
mod tests {
    use super::{pack, unpack, HoldLayout};
    use crate::address::VirtualAddress;

    /// The hold tables and the request block follow the layout declared, not the architecture
    /// alone: an AS/400 whose system declares the System/38's layout (OS/400 V1) keeps the hold
    /// hash table and the available-record field in the CAT and a two-byte request block; any
    /// other AS/400 takes the tables from B(D)/B(E) and two halfwords.
    #[test]
    fn an_as400_with_the_system_38s_layout_keeps_its_hold_tables_in_the_cat() {
        use crate::system::{real, NoBus, Reg, SysImpi};
        let mut c = SysImpi::from_image(vec![0u8; 1 << 20], crate::system::test_hlic(0x80000, 0x100, 0x90000), NoBus);
        let hht = VirtualAddress::vr(real(0x3000));
        c.cpu.mem.bytes[0x8A..0x90].copy_from_slice(&hht.bits().to_be_bytes()[2..]);
        c.cpu.b[0xD] = VirtualAddress::vr(real(0x5000)).bits();
        c.cpu.b[0xE] = VirtualAddress::vr(real(0x6000)).bits();
        let hrb = VirtualAddress::vr(real(0x7000));
        c.cpu.mem.bytes[0x7000..0x7004].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);

        c.cpu.hold_layout = HoldLayout::V3;
        assert_eq!(c.hold_fields(), (c.cpu.va(Reg::new(0xD)), c.cpu.va(Reg::new(0xE))), "V3: B(D), B(E)");
        assert_eq!(c.hold_request_block(hrb).ok(), Some((0x1234, 0x5678)), "V3: two halfwords");

        c.cpu.hold_layout = HoldLayout::S38;
        assert_eq!(c.hold_fields(), (hht, c.vr(real(0x90))), "declared: the CAT's +8A and +90");
        assert_eq!(c.hold_request_block(hrb).ok(), Some((0x12, 0x34)), "declared: two bytes");
    }

    #[test]
    fn the_v3_and_v2_records_put_their_fields_where_the_module_doc_says() {
        // V3R2: +0..5 object, +6..7 TDE id, +8..A next with the flags in +A's low nibble, +B the
        // packed hold, +C..E secondary, +E..F cumulative; 4-byte HHT entries, the link in 1..3
        let v3 = HoldLayout::V3;
        assert_eq!((v3.obj_at(), v3.tde_at(), v3.next_at(), v3.flags_at(), v3.hold_at(), v3.sec_at(), v3.cum_at()), (0, 6, 8, 0xA, 0xB, 0xC, 0xE));
        assert_eq!((v3.link_bytes(), v3.hold_bytes(), v3.slot_bytes(), v3.slot_link_at()), (3, 1, 4, 1));
        assert_eq!(v3.link_of(0x01_2345), 0x01_2340);
        assert_eq!(v3.flags_of(0x4A), 0x0A);
        assert_eq!(v3.with_flags(0x4A, 0x02), 0x42);
        assert_eq!(v3.hold_of(0x53), 0x0503);
        // undecided reads as V3
        assert_eq!(HoldLayout::Undecided.next_at(), 8);
        // V2: +0 the flags (high nibble) and the hold (low 12 bits), +2..7 object, +8..9 TDE id,
        // +A..B / +C..D halfword record indexes, 2-byte HHT entries
        let v2 = HoldLayout::V2R3;
        assert_eq!((v2.obj_at(), v2.tde_at(), v2.next_at(), v2.flags_at(), v2.hold_at(), v2.sec_at(), v2.cum_at()), (2, 8, 0xA, 0, 0, 0xC, 0xE));
        assert_eq!((v2.link_bytes(), v2.hold_bytes(), v2.slot_bytes(), v2.slot_link_at()), (2, 2, 2, 0));
        assert_eq!(v2.link_of(0x0123), 0x1230);
        assert_eq!(v2.flags_of(0x8F), 0x08);
        assert_eq!(v2.with_flags(0x8F, 0x02), 0x2F);
        assert_eq!(v2.hold_of(0x80F8), 0x00F8);
        assert_eq!(v2.cum_of(0xF123), 0x0123);
        // the S/38 hash: 900209002000 -> 0900 ^ 2000 = 2900 -> entry 100 (HHT
        // A0004C001000, entry A0004C001400)
        assert_eq!(HoldLayout::slot_index(0x9002_0900_2000), 0x100);
        assert_eq!(v3.slot_entry(VirtualAddress::new(0xA000_4C00_1000), 0x9002_0900_2000), VirtualAddress::new(0xA000_4C00_1400));
        assert_eq!(v2.slot_entry(VirtualAddress::new(0x1000), 0x9002_0900_2000), VirtualAddress::new(0x1200));
        // the hold count: V2R1 the halfword at TDE+96, the others the word at TDE+B8
        assert_eq!((HoldLayout::V2R1.count_at(), HoldLayout::V2R3.count_at(), v3.count_at(), HoldLayout::Undecided.count_at()), ((0x96, 2), (0xB8, 4), (0xB8, 4), (0xB8, 4)));
        assert!(HoldLayout::V2R1.v2() && HoldLayout::V2R3.v2() && !v3.v2() && !HoldLayout::Undecided.v2());
        // the area header: V2R1's first record is at +40, V2R3's at +100; other layouts refuse
        // only offset 0
        assert_eq!((HoldLayout::V2R1.header_len(), HoldLayout::V2R3.header_len(), v3.header_len(), HoldLayout::S38.header_len()), (0x40, 0x100, 1, 1));
        // the S/38 (Figures 9-2/9-3): +0 flags (80 head, 04 busy, 02 EOC, 01 monitored), +1 the
        // hold, +E the cumulative hold, the hash (byte 0 EOR 1) : (byte 2 EOR 4) & 07FF
        let s = HoldLayout::S38;
        assert_eq!((s.obj_at(), s.tde_at(), s.next_at(), s.flags_at(), s.hold_at(), s.sec_at(), s.cum_at()), (2, 8, 0xA, 0, 1, 0xC, 0xE));
        assert_eq!((s.link_bytes(), s.hold_bytes(), s.slot_bytes(), s.slot_link_at(), s.count_at()), (2, 1, 2, 0, (0x96, 2)));
        assert_eq!((s.flags_of(0x80), s.flags_of(0x47), s.with_flags(0x40, 0x0A)), (0x08, 0x07, 0xC2));
        assert_eq!((s.hold_of(0x84), s.cum_of(0x0500)), (0x84, 0x05));
        assert_eq!(HoldLayout::s38_slot_index(0x0801_1803_0000), 0x118);
        assert_eq!(s.slot_entry(VirtualAddress::new(0x1000), 0x0801_1801_0000), VirtualAddress::new(0x1230));
    }

    #[test]
    fn hold_packing_round_trips_the_12_bit_holds() {
        // holds and tests in use
        assert_eq!(pack(0x000B), 0x0B);
        assert_eq!(unpack(0x0B), 0x000B);
        assert_eq!(pack(0x00F8), 0xF8);
        assert_eq!(unpack(0xF8), 0x00F8);
        // bit 01 set: the zone half carries bits 8..11
        assert_eq!(pack(0x0503), 0x53);
        assert_eq!(unpack(0x53), 0x0503);
    }
}
