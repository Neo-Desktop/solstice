//! What an observer can ask of the machine: reads of its structures that change nothing.
//!
//! The processor's own walks of these structures are part of executing an instruction: they
//! translate (setting reference bits), and they remember the addresses elements were named by.
//! These do neither, so a report taken in the middle of a run leaves the run as it was.

use crate::address::{Frame, RealAddress, Tde, VirtualAddress};
use crate::system::names::ebcdic;
use crate::system::{hex, real, Cpu, PdTouch, M48};

/// The machine address of the prime task dispatching queue's pointer (in the MCA).
const PRIME_TDQ_POINTER: u64 = 0x52;

/// Which of an object's lists to walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    /// A queue's TDEs (head +2, header flag 0x10).
    Tasks,
    /// A queue's messages (head +0xA, header flag 0x08).
    Messages,
}

impl List {
    /// The list head's offset in the object.
    pub(crate) const fn head(self) -> u64 {
        match self {
            List::Tasks => 0x2,
            List::Messages => 0xA,
        }
    }

    /// The object's byte-0 flag that says the list is not empty.
    pub(crate) const fn flag(self) -> u8 {
        match self {
            List::Tasks => 0x10,
            List::Messages => 0x08,
        }
    }
}

/// Whether an SRQ's descriptor byte 0 makes it a FIFO queue: object type 110 in bits 0-2, where
/// SC21-9037-03 p.5-11 gives an SRQ only 010.  From V3R1 the licensed internal code creates an
/// MI queue that is neither keyed nor LIFO so (V3R1's and V3R2's #PMCRQUE store X'C000' where
/// V2R3's store X'4000'), and the processor keeps such a queue's messages in a ring: First
/// Message Address names the last SRM, the last SRM's next address names the first, and
/// descriptor bit 4 (X'08') is off in the last alone, so a send to the end needs no walk.
/// #PMMTQAT (MATQAT) and #PMMATQM (MATQMSG) find the first message of a type-110 queue so, one
/// link past the address, and walk to the SRM with X'08' off; neither has the case in V2R3.
pub(crate) const fn fifo_srq(descriptor: u8) -> bool {
    descriptor & 0xE0 == 0xC0
}

/// Whether a FIFO SRQ (descriptor byte 0 `queue`) whose First Message Address names an SRM
/// with descriptor byte 0 `named` and next address `next` holds a ring: the SRM named is the
/// last, so X'08' is off, and it names the first (itself when alone), so the address is not
/// zero.  A chain built before Solstice kept the ring has the first SRM named instead: X'08'
/// on, or alone with the zero next address a chain's last SRM gets (`last_message`).
pub(crate) const fn ring_named(queue: u8, named: u8, next: u64) -> bool {
    fifo_srq(queue) && named & 0x08 == 0 && next != 0
}

/// A list that could not be followed to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Broken {
    /// An element's address does not translate (its page is not in main store).
    NotInStore(VirtualAddress),
    /// The list comes back to an element already on it.
    Loop(RealAddress),
}

impl Cpu {
    fn byte(&self, at: RealAddress) -> u8 {
        self.mem.bytes.get(at.index()).copied().unwrap_or(0)
    }

    fn address_at(&self, at: RealAddress) -> VirtualAddress {
        VirtualAddress::new(self.mem.u48(at))
    }

    /// The elements on `object`'s `list`, first to last.
    pub fn queue_elements(&self, object: RealAddress, list: List) -> Result<Vec<RealAddress>, Broken> {
        let mut out = Vec::new();
        if self.byte(object) & list.flag() == 0 {
            return Ok(out);
        }
        let mut link = self.address_at(object.offset(list.head() as u32));
        if list == List::Messages && fifo_srq(self.byte(object)) {
            let named = self.translate(link).ok_or(Broken::NotInStore(link))?;
            let next = self.address_at(named.offset(2));
            if ring_named(self.byte(object), self.byte(named), next.bits()) {
                link = next;
            }
        }
        loop {
            let element = self.translate(link).ok_or(Broken::NotInStore(link))?;
            if out.contains(&element) {
                return Err(Broken::Loop(element));
            }
            out.push(element);
            // descriptor 0x08: not the last
            if self.byte(element) & 0x08 == 0 {
                return Ok(out);
            }
            link = self.address_at(element.offset(2));
        }
    }

    /// The prime task dispatching queue.
    pub fn prime_tdq(&self) -> Option<RealAddress> {
        self.translate(self.address_at(RealAddress::new(PRIME_TDQ_POINTER as u32)))
    }

    /// The call/return elements on `task`'s CRE list, first to last (at most 256: a longer one
    /// is a loop).
    pub fn cre_chain(&self, task: Tde) -> Vec<RealAddress> {
        let tde = task.0;
        let mut out = Vec::new();
        if self.byte(tde.offset(0xC)) & 0x08 == 0 {
            return out;
        }
        let Some(mut cre) = self.translate(self.address_at(tde.offset(0xE))) else { return out };
        while !out.contains(&cre) && out.len() < 256 {
            out.push(cre);
            if self.byte(cre) & 0x08 == 0 {
                break;
            }
            let Some(next) = self.translate(self.address_at(cre.offset(2))) else { break };
            cre = next;
        }
        out
    }

    /// The name in `task`'s TDE (+F2, six EBCDIC characters), or its bytes in brackets when
    /// they are not a name.
    pub fn task_name(&self, task: Tde) -> String {
        let at = task.0.index() + 0xF2;
        let Some(raw) = self.mem.bytes.get(at..at + 6) else { return "?".into() };
        let text = ebcdic(raw);
        let clean = text.trim_matches(|c| c == '\0' || c == ' ');
        if !clean.is_empty() && clean.chars().all(|c| c.is_ascii_alphanumeric() || "#@$_ ".contains(c)) {
            clean.to_string()
        } else {
            format!("[{}]", hex(raw))
        }
    }

    /// The address the SRM at real `srm` was sent or enqueued with, when known.
    pub fn message_address(&self, srm: u64) -> Option<u64> {
        self.msg_va.get(&srm).copied()
    }

    /// The address VLIC gave the TDE at real `tde` by (EQTDE), when known.
    pub fn tde_address(&self, tde: u64) -> Option<u64> {
        self.tde_va.get(&tde).copied()
    }

    /// Whether `frame`'s reference bit is set (set by an access through a virtual address, not
    /// by an I/O transfer into the frame; reset by EPDE).
    pub fn referenced(&self, frame: Frame) -> bool {
        self.refb.contains(frame)
    }

    /// The page the frame holding real `r` holds, as the address of `r`'s byte in it: `None`
    /// for a frame whose entry names a V=R address or nothing, or with no page directory.
    pub fn page_of_frame(&self, r: RealAddress) -> Option<VirtualAddress> {
        let e = self.pd_entry(r.frame())?;
        let va = VirtualAddress::new(self.mem.u48(e.page()));
        (va != VirtualAddress::new(0) && !self.is_vr(va)).then_some(va.page().address() + r.page_offset() as u64)
    }

    /// After a store of `old.len()` bytes at real `r` (the bytes it replaced in `old`): every
    /// page directory entry it covered, as `PdTouch` -- the entry's frame index, the page its VA
    /// field (+8..+E) named before and names now (0 = V=R or nothing), and whether the store
    /// reached the VA field or the hash-chain link (+5..+7).  An observer reads it to follow
    /// pages in and out of frames.
    pub fn pd_touches(&self, r: RealAddress, old: &[u8]) -> Vec<PdTouch> {
        let r = u64::from(r);
        let n = old.len() as u64;
        let Some(pd) = self.page_directory().map(u64::from) else { return Vec::new() };
        let end = pd + 32 * u64::from(self.frames());
        if n == 0 || r >= end || r + n <= pd {
            return Vec::new();
        }
        let first = (r.max(pd) - pd) / 32;
        let last = (((r + n).min(end) - pd) - 1) / 32;
        let page = |v: u64| if self.is_vr(VirtualAddress::new(v)) { 0 } else { v & !0x1FF };
        let mut out = Vec::new();
        for e in first..=last {
            let at = pd + 32 * e;
            let va_field = !(at + 0xE <= r || at + 8 >= r + n);
            let link = !(at + 8 <= r || at + 5 >= r + n);
            let new_va = self.mem.u48(real(at + 8)) & M48;
            let mut was = [0u8; 6];
            for (i, b) in was.iter_mut().enumerate() {
                let a = at + 8 + i as u64;
                *b = if a >= r && a < r + n { old[(a - r) as usize] } else { self.mem.bytes[a as usize] };
            }
            let old_va = u64::from_be_bytes([0, 0, was[0], was[1], was[2], was[3], was[4], was[5]]) & M48;
            out.push(PdTouch { e, at, old_page: page(old_va), new_page: page(new_va), va_field, link });
        }
        out
    }
}
