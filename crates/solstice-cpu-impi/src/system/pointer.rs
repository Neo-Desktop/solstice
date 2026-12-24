//! Addresses and pointers on the processor: the instructions of [`Pointer`], and the helpers
//! only they use (CAL's arithmetic, the space locator, CSAC, LVT and its variants), and
//! MVCAT's tagged move (`move_with_tags`, MVCATR's too).

use super::observe::Observer;
use crate::decode::types::Cc;
use super::{check, prog, Bus, Fault, SysImpi, M48, R, VR};
use crate::address::{RealAddress, VirtualAddress};
use crate::decode::pointer::Pointer;
use crate::decode::types::{PointerType, Reg, Storage, TypeMask};

/// The segment-group part (bytes 0-2) of an address.
fn sg_of(a: u64) -> u64 {
    a & 0xFFFF_FF00_0000
}

/// The address LVTNU loads for a null pointer (`lvt_n`): segment 0000F6 at offset FFFFFF.
pub(crate) const NULL_ADDRESS: u64 = 0x0000_F6FF_FFFF;

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// The header holding `va`'s space locator: SC21 p.10-80/268/381 say the 16 MB segment
    /// group base + 1D, as on the System/38 (p.9-47); on the AS/400 the base follows LSGB's
    /// reading (`extender_base`): a small
    /// segment (third byte ending in hex 0, nonzero 64 KB index) carries its own header
    /// (a space created in a small segment has its extender and locator there and
    /// nothing at the group base).  The rule (one base for STST, LVT, LSGB and the locator) is
    /// not documented: it is inferred from the licensed internal code's use.
    pub(crate) fn locator_base(&self, va: VirtualAddress) -> VirtualAddress {
        self.extender_base(va)
    }

    /// The 3-byte space locator of `va`'s segment (group) header + 1D (`locator_base`).
    pub(crate) fn space_locator(&mut self, va: VirtualAddress) -> R<u64> {
        let b = self.rd(self.locator_base(va) + 0x1D, 3)?;
        Ok(((b[0] as u64) << 16) | ((b[1] as u64) << 8) | b[2] as u64)
    }

    /// CAL/CALH address arithmetic (SC21 p.10-80): the 3-byte offset plus a signed
    /// displacement stays in 0..=FFFFFF and not below the space locator offset (`space_locator`:
    /// on the AS/400 the small segment's own header in a small-segment group, else sg:00001D).
    pub(crate) fn cal(&mut self, base: VirtualAddress, disp: i64) -> R<VirtualAddress> {
        let sg = base.segment().base();
        let r = (base - sg) as i64 + disp;
        if !(0..=0xFF_FFFF).contains(&r) {
            return prog(0x40, format!("invalid segment group (CAL {base:012X} {disp:+})"));
        }
        let low = self.space_locator(base)? as i64;
        if r < low {
            return prog(0x40, format!("invalid segment group (CAL below the locator {low:06X})"));
        }
        Ok(sg + r as u64)
    }

    /// CSACH / CSAC (SC21 p.10-96, 10-98): B(hi) <- B(lo) + (index - 1) * size, the index a
    /// halfword (AF) or word (BF) at op2, limit (word) and size (halfword) at op1.
    fn csac(&mut self, b: Reg, base: Reg, op1: Storage, op2: Storage, word: bool) -> R<()> {
        let (e1, e2) = (self.ea_of(op1), self.ea_of(op2));
        let (hi, lo) = (b, base);
        // The index operand is NOT boundary-checked on the AS/400 (SC21 p.10-96/98 asks it of the
        // S/38): AS/400 code reads indexes that lie at odd addresses, and the S/38 rule would
        // make those specification exceptions (as for CAL).  The limit/size word stays checked.
        if !e1.is_aligned(4) {
            return prog(0x18, "specification (CSAC/CSACH alignment)".into());
        }
        let limit = self.u32_(e1)?;
        let size = self.u16_(e1 + 4)?;
        let idx = if word { self.u32_(e2)? } else { self.u16_(e2)? };
        let max = if word { 0x0100_0000 } else { 0x8000 };
        if limit == 0 || size == 0 || idx == 0 || idx >= max || idx > limit {
            // the exception names the operands, the bytes around the index (from 8 below it,
            // saturating at address 0) and the base registers
            let (a, b) = (self.rd(VirtualAddress::new(e2.bits().saturating_sub(8)), 24).unwrap_or_default(), self.rd(e1, 8).unwrap_or_default());
            let regs: Vec<String> = (0..16).map(|i| format!("{:012X}", self.cpu.b[i])).collect();
            return prog(0x18, format!("specification (CSAC index {idx:X} limit {limit:X} size {size:X}; op2 at {e1:012X} = {}; op3 at {e2:012X}, bytes -8..+16 = {}; B regs {})", super::hex(&b), super::hex(&a), regs.join(" ")));
        }
        let p = (idx - 1) * size;
        let base = self.cpu.b[lo.index()];
        let o = (base & 0xFF_FFFF) + p;
        if p >= 0x0100_0000 || o > 0xFF_FFFF {
            return prog(0x40, "invalid segment group (CSAC)".into());
        }
        self.cpu.b[hi.index()] = sg_of(base) | o;
        Ok(())
    }

    /// MVCAT's move (SC21 p.10-274): `n` bytes from `a2` to `a1`, the source's tagged whole
    /// quadwords staying tagged; operands not comparably aligned within a quadword: specification.
    pub(crate) fn move_with_tags(&mut self, a1: VirtualAddress, a2: VirtualAddress, n: u64) -> R<()> {
        if a1.bits() & 15 != a2.bits() & 15 {
            // Not comparably aligned: SC21 (S/38, p.10-274) suppresses with a specification
            // exception.  On the AS/400 MVCAT is issued with no alignment test on the data
            // (inferred from the licensed internal code's use), so the IMPI moves such
            // operands as data: no source quadword lands whole on a target quadword, nothing
            // stays tagged.
            return self.move_bytes(a1, a2, n);
        }
        // the source's tagged whole quadwords, read before the move resets them
        let mut tagged = Vec::new();
        let mut k = (16 - (a2.bits() & 15)) & 15;
        while k + 16 <= n {
            let r = self.xlate(a2 + k, 16)?;
            if self.cpu.mem.tag(r) {
                tagged.push(k);
            }
            k += 16;
        }
        self.move_bytes(a1, a2, n)?;
        for k in tagged {
            let r = self.xlate(a1 + k, 16)?;
            self.set_tag(r, true);
        }
        Ok(())
    }

    fn lvt(&mut self, b: Reg, mask: TypeMask, op: Storage) -> R<()> {
        // LVT, LOAD AND VERIFY TAGS (SC21 p.10-252): B(r1) <- bytes A..F of the quadword at
        // D2(B2).  The quadword must be quadword aligned (specification), tagged, have bit 2
        // zero, a type (bits 0-1: 00 system, 01 instruction, 10 space, 11 data) allowed by the mask in
        // the e field (system 8, instruction 4, space 2, data 1; p.10-253), and bytes 8-9 equal to the halfword at segment group + 4; otherwise a
        // verify exception (0x34, p.6-26), suppressed.  CC = the type.
        let (a, ad) = (b, self.ea_of(op));
        if !ad.is_aligned(16) {
            return prog(0x18, "specification (LVT operand not quadword aligned)".into());
        }
        let r = self.xlate(ad, 16)?;
        let q = self.rd(ad, 16)?;
        if !self.cpu.mem.tag(r) || q[0] & 0x20 != 0 {
            return prog(0x34, format!("verify (LVT: untagged, or bit 2 on) at {:012X} real {r:06X} quad {} tagged {}", ad, super::hex(&q), self.cpu.mem.tag(r)));
        }
        let t = q[0] >> 6;
        if !mask.admits(PointerType::from_bits(t)) {
            return prog(0x34, format!("verify (LVT: pointer type {t} not in mask {:X})", mask.bits()));
        }
        let addr = VirtualAddress::new(u64::from_be_bytes([0, 0, q[10], q[11], q[12], q[13], q[14], q[15]]));
        let ext = self.u16_(self.extender_base(addr) + 4)?;
        if ext != u16::from_be_bytes([q[8], q[9]]) as u64 {
            return prog(0x34, "verify (LVT: segment-group extender mismatch)".into());
        }
        self.cpu.b[a.index()] = addr.into();
        self.cpu.cc = Cc::new(t);
        Ok(())
    }

    /// AHSPOI / AHSPO / AFSPO (SC21 p.10-12, 10-10, 10-4): `disp` added to the 3-byte offset of
    /// the space pointer at `op`, which is checked as LVT checks a pointer (alignment, tag, type
    /// space, extender).  An offset that leaves 0..FFFFFE or falls below the space locator is
    /// an invalid segment group address (0x40); otherwise the pointer, still tagged, and B(b)
    /// get the new address.  CC unchanged.
    fn add_space_pointer_offset(&mut self, b: Reg, op: Storage, disp: i64, what: &str) -> R<()> {
        let ad = self.ea_of(op);
        if !ad.is_aligned(16) {
            return prog(0x18, format!("specification ({what} operand not quadword aligned)"));
        }
        let r = self.xlate(ad, 16)?;
        let q = self.rd(ad, 16)?;
        if !self.cpu.mem.tag(r) || q[0] & 0xE0 != 0x80 {
            return prog(0x34, format!("verify ({what}: not a tagged space pointer) at {:012X} quad {} tagged {}", ad, super::hex(&q), self.cpu.mem.tag(r)));
        }
        let addr = VirtualAddress::new(u64::from_be_bytes([0, 0, q[10], q[11], q[12], q[13], q[14], q[15]]));
        let ext = self.u16_(self.extender_base(addr) + 4)?;
        if ext != u16::from_be_bytes([q[8], q[9]]) as u64 {
            return prog(0x34, format!("verify ({what}: segment-group extender mismatch)"));
        }
        let off = (addr.bits() & 0xFF_FFFF) as i64 + disp;
        if !(0..0xFF_FFFF).contains(&off) {
            return prog(0x40, format!("invalid segment group ({what} {addr} {disp:+})"));
        }
        let low = self.space_locator(addr)? as i64;
        if off < low {
            return prog(0x40, format!("invalid segment group ({what} below the locator {low:06X})"));
        }
        let new = (addr.bits() & !0xFF_FFFF) | off as u64;
        self.wr(ad + 13, &new.to_be_bytes()[5..8])?;
        self.set_tag(r, true);
        self.cpu.b[b.index()] = new;
        Ok(())
    }

    /// LVTS: LVT's alignment, tag and extender checks, the type test replaced by
    /// byte 0 & E0 == A0 (the form 45 STSTS makes); B(r1) <- bytes A..F, CC 2.  An AS/400
    /// addition; its semantics from the licensed internal code's use (a failure reads as "not
    /// a token").  The x nibble is not compared.
    fn lvts_inv(&mut self, b: Reg, op: Storage) -> R<()> {
        let (a, ad) = (b, self.ea_of(op));
        if !ad.is_aligned(16) {
            return prog(0x18, "specification (LVTS operand not quadword aligned)".into());
        }
        let r = self.xlate(ad, 16)?;
        let q = self.rd(ad, 16)?;
        if !self.cpu.mem.tag(r) || q[0] & 0xE0 != 0xA0 {
            return prog(0x34, format!("verify (LVTS: not an invocation pointer) at {:012X} quad {} tagged {}", ad, super::hex(&q), self.cpu.mem.tag(r)));
        }
        let addr = VirtualAddress::new(u64::from_be_bytes([0, 0, q[10], q[11], q[12], q[13], q[14], q[15]]));
        let ext = self.u16_(self.extender_base(addr) + 4)?;
        if ext != u16::from_be_bytes([q[8], q[9]]) as u64 {
            return prog(0x34, "verify (LVTS: segment-group extender mismatch)".into());
        }
        self.cpu.b[a.index()] = addr.into();
        self.cpu.cc = Cc::new(2);
        Ok(())
    }

    /// LVTNU (7C): LVT that takes a null pointer, where the extender check stops the run.
    ///
    /// A quadword that holds no pointer -- untagged, whatever its bytes -- loads B(r1) with the
    /// null address 0000F6FFFFFF (no storage) and sets CC 1, with no exception.  A tagged
    /// quadword whose type is not in the mask, or with bit 2 on, takes LVT's verify exception.
    /// Not documented: inferred from the licensed internal code's use (its verify-exception
    /// handler gives an untagged operand of a 7C this very result and returns past the
    /// instruction, and the translated programs test the result against the null address).
    fn lvt_n(&mut self, b: Reg, mask: TypeMask, op: Storage) -> R<()> {
        let ad = self.ea_of(op);
        if ad.is_aligned(16) {
            if let (Ok(q), Ok(r)) = (self.rd(ad, 16), self.xlate(ad, 16)) {
                if !self.cpu.mem.tag(r) {
                    self.cpu.b[b.index()] = NULL_ADDRESS;
                    self.cpu.cc = Cc::new(1);
                    return Ok(());
                }
                if q[0] & 0x20 == 0 {
                    let addr = VirtualAddress::new(u64::from_be_bytes([0, 0, q[10], q[11], q[12], q[13], q[14], q[15]]));
                    let ext = self.u16_(self.extender_base(addr) + 4)?;
                    if ext != u16::from_be_bytes([q[8], q[9]]) as u64 {
                        return check(format!("7C LVTNU at {ad:012X}: the segment-group extender differs"));
                    }
                }
            }
        }
        self.lvt(b, mask, op)?;
        Ok(())
    }

    pub(crate) fn exec_pointer(&mut self, insn: Pointer) -> R<()> {
        match insn {
            Pointer::Lsgb { b } => {
                let a = b;
                // LSGB, segment-group base: keep the 3-byte segment group.  A
                // group whose third byte ends in hex 0 holds small (64 KB) segments, SID
                // xxxx_x001: there the base is the 64 KB segment's (a small segment carries
                // its own header).
                let va = self.cpu.b[a.index()] & M48;
                if (va >> 24) & 0xF == 0 && (va >> 16) & 0xFF != 0 {
                    self.cpu.b[a.index()] = va & !0xFFFF;
                } else {
                    self.cpu.b[a.index()] = va & !0xFF_FFFF;
                }
            }
            Pointer::Ststs { b, x, op } => {
                // STSTS ('Bn, X'xxx'(Bn), X'x'', the format of 65 STST; not in SC21), read as
                // STST storing an invocation pointer to B(r1) in the quadword at op2 (an AS/400
                // addition; its semantics from the licensed internal code's use): an address
                // with no object header, which the verify partner 73 LVTS takes back.  Byte 0 =
                // A0 (space type with bit 2 on, which LVT refuses).  The x nibble (op3) goes
                // into byte 0's low bits (x = 3 makes A3).
                let ad = self.ea_of(op);
                let b0 = 0xA0 | x.value(); // the invocation-pointer image
                self.store_ptr_b0(ad, b0, self.cpu.va(b), "STSTS")?;
            }
            Pointer::Cal { b, base, op } | Pointer::Calh { b, base, op } => {
                // CAL / CALH: B(r1) <- B(r3) + the signed word (4C) / halfword (4D) at D2(B2)
                let (a, e, ea) = (b, base, self.ea_of(op));
                let is_cal = matches!(insn, Pointer::Cal { .. });
                // no fullword boundary on the AS/400 (SC21 p.10-80 asks one of the S/38): AS/400
                // code CALs words at even, not fullword, offsets
                let d = if is_cal {
                    self.u32_(ea)? as u32 as i32 as i64
                } else {
                    self.u16_(ea)? as u16 as i16 as i64
                };
                self.cpu.b[a.index()] = self.cal(self.cpu.va(e), d)?.into();
            }
            Pointer::La { b, op } => {
                let ad = self.ea_of(op);
                self.cpu.b[b.index()] = ad.into();
            }
            Pointer::Calhi { b, base, imm } | Pointer::Calhil { b, base, imm } => {
                // CALHI; 8D B(r1) <- B(r2) + i16 with the immediate SIGNED (FFFF is -1)
                let (a, b) = (b, base);
                let i = imm.signed() as i64;
                self.cpu.b[a.index()] = (self.cpu.b[b.index()] as i64 + i) as u64 & M48;
            }
            Pointer::Lvt { b, mask, op } => self.lvt(b, mask, op)?,
            Pointer::Ahspoi { b, op, imm } => self.add_space_pointer_offset(b, op, i64::from(imm.value() as i16), "AHSPOI")?,
            Pointer::Ahspo { b, op, disp } => {
                let d = self.u16_(self.ea_of(disp))? as u16 as i16;
                self.add_space_pointer_offset(b, op, i64::from(d), "AHSPO")?
            }
            Pointer::Afspo { b, op, disp } => {
                let d = self.u32_(self.ea_of(disp))? as u32 as i32;
                self.add_space_pointer_offset(b, op, i64::from(d), "AFSPO")?
            }
            Pointer::Stst { b, kind, op } => {
                // STST, STORE AND SET TAGS (SC21 p.10-368): the quadword at op2 <- a pointer
                // to B(r1): byte 0 = the leftmost 2 bits of I3 (00 system, 01 instruction, 10
                // space, 11 data pointer) in bits 0-1, bytes 1-7 zero, bytes 8-9 the SID extender
                // (the halfword at the segment group base + 4), bytes A-F = B(r1); op2 quadword
                // aligned; the quadword tagged.  The group base follows LSGB's reading (a small
                // segment's own base in an x0 group).
                let ad = self.ea_of(op);
                self.store_ptr(ad, kind.bits() as u64, self.cpu.va(b), "STST")?;
            }
            Pointer::Calwr { b, base, disp, d2 } => {
                // CALWR: B(r1) <- B(r3) + the signed word W(b), the register form of 4C CAL
                // (RS layout: byte 1 = r1|r3 as CAL's, byte 2's high nibble names the register
                // holding the displacement where CAL has its B2).  An AS/400 addition; its
                // operand roles from the licensed internal code's use (the byte-1-low register
                // holds the space pointer, the byte-2-high register the displacement).  The
                // remaining 12 bits are ignored.
                let (r1, r3, rd) = (b, base, disp);
                if d2.bits() != 0 {
                    return Err(Fault::NotImpl(format!("70 CALWR with low bits {:X}{:02X}", d2.bits() >> 8, d2.bits() & 0xFF)));
                }
                let d = self.w(rd) as u32 as i32 as i64;
                self.cpu.b[r1.index()] = self.cal(self.cpu.va(r3), d)?.into();
            }
            Pointer::Lvts { b, op, .. } => {
                // LVTS ('Bn, X'xxx'(Bn), X'x'', the format of 64 LVT; not in SC21), read as
                // the verify-side partner of 45 STSTS; it takes only the invocation-pointer
                // image (`lvts_inv`)
                return self.lvts_inv(b, op);
            }
            // LVTNU ('Bn,X'xxx'(Bn),p', the format of 64 LVT): LVT's checks, an untagged
            // quadword taken as a null pointer (lvt_n); where LVT's segment-group extender
            // check would fail the run stops rather than guessing.
            Pointer::Lvtnu { b, mask, op } => self.lvt_n(b, mask, op)?,
            Pointer::Caa { first, count, second, d2 } => {
                // CAA ('Wn, Bn, Bn'; this crate's name): compare the quadword alignment of two
                // space addresses, for a move that keeps tags (CC 3: move plain bytes; CC 1/2:
                // move the head up to the boundary, then quadwords; CC 0: quadwords at once).  An
                // AS/400 addition; the register roles from the licensed internal code's use (the
                // operand form 'Wn, Bn, Bn' would put the W in byte 2's high nibble): B(byte 1
                // high) and B(byte 2 high) are compared, W(byte 1 low) <- the bytes from the
                // first to its next quadword boundary (0 if aligned).
                // CC 0 both aligned, 1 the same offset in the quadword, 3 different offsets.
                let (a, w, c) = (first, count, second);
                if d2.bits() != 0 {
                    return Err(Fault::NotImpl(format!("82 CAA with low bits {:X}{:02X}", d2.bits() >> 8, d2.bits() & 0xFF)));
                }
                let (oa, oc) = (self.cpu.b[a.index()] & 15, self.cpu.b[c.index()] & 15);
                self.set_w(w, (16 - oa) & 15);
                self.cpu.cc = Cc::new(if oa != oc { 3 } else if oa == 0 { 0 } else { 1 });
            }
            Pointer::Calx { b, index, size } => {
                // A register CSA (SC21 p.10-94): B(r1) += (R(r2) - 1) * i16
                let (a, b) = (b, index);
                let d = (self.r(b) as i64 - 1) * size.value() as i64;
                self.cpu.b[a.index()] = (self.cpu.b[a.index()] as i64).wrapping_add(d) as u64 & M48;
            }
            Pointer::Calxw { b, index, size } => {
                // by analogy with 8A, with W(r2)
                let (a, b) = (b, index);
                let d = (self.w(b) as i64 - 1) * size.value() as i64;
                self.cpu.b[a.index()] = (self.cpu.b[a.index()] as i64).wrapping_add(d) as u64 & M48;
            }
            Pointer::Lsop { b, base, op } => {
                // LSOP (SC21 p.10-268): B(r1) <- B(r3)'s segment group | (its space locator
                // + the unsigned word at op2); a sum over FFFFFF is an invalid segment group
                let (a, e, ea) = (b, base, self.ea_of(op));
                let base = self.cpu.va(e);
                let sum = self.space_locator(base)? + self.u32_(ea)?;
                if sum > 0xFF_FFFF {
                    return prog(0x40, format!("invalid segment group (LSOP {sum:X})"));
                }
                self.cpu.b[a.index()] = (base.segment().base() + sum).into();
            }
            Pointer::Extag { len, op1, op2 } => {
                // EXTAG, EXTRACT TAGS (SC21 p.10-212): the halfword op1 gets one bit per
                // quadword of op2 (L+1 bytes), leftmost bit first; a partial last quadword and
                // the unused bits are 0; op1's own quadword is untagged (the store resets it).
                // Specification: op1 on a halfword, op2 on a quadword.  A 512-byte page's tags
                // take two EXTAGs into a halfword pair (the manual's own example).
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                if !a1.is_aligned(2) || !a2.is_aligned(16) {
                    return prog(0x18, "specification (EXTAG operand alignment)".into());
                }
                let n = len.count();
                let (mut bits, mut k, mut i) = (0u64, 0u64, 0u32);
                while k + 16 <= n && i < 16 {
                    let r = self.xlate(a2 + k, 16)?;
                    if self.cpu.mem.tag(r) {
                        bits |= 0x8000 >> i;
                    }
                    k += 16;
                    i += 1;
                }
                self.w16(a1, bits)?;
            }
            Pointer::Intag { len, op1, op2 } => {
                // INTAG, INSERT TAGS (SC21 p.10-240): each quadword of op1 (L+1 bytes) is
                // tagged when the corresponding bit of the halfword op2 is 1 (leftmost first)
                // and untagged when 0; a partial last quadword is always untagged.
                // Specification: op1 on a quadword, op2 on a halfword.
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                if !a1.is_aligned(16) || !a2.is_aligned(2) {
                    return prog(0x18, "specification (INTAG operand alignment)".into());
                }
                let bits = self.u16_(a2)?;
                let n = len.count();
                let (mut k, mut i) = (0u64, 0u32);
                while k + 16 <= n && i < 16 {
                    let r = self.xlate(a1 + k, 16)?;
                    self.set_tag(r, bits & (0x8000 >> i) != 0);
                    k += 16;
                    i += 1;
                }
                if k < n {
                    let r = self.xlate(a1 + k, 16)?;
                    self.set_tag(r, false);
                }
            }
            Pointer::Csa { b, op, size } => {
                // CSA (SC21 p.10-94): B1 += (halfword(op2) - 1) * I3; zero = specification
                let b1 = b;
                let (ad, i3) = (self.ea_of(op), size.value() as u64);
                let v = self.u16_(ad)?;
                if v == 0 || i3 == 0 {
                    return prog(0x18, "CSA zero operand".into());
                }
                self.cpu.b[b1.index()] = (self.cpu.b[b1.index()] + (v - 1) * i3) & M48;
            }
            Pointer::Csach { b, base, op1, op2 } => {
                self.csac(b, base, op1, op2, false)?;
            }
            Pointer::Csac { b, base, op1, op2 } => {
                self.csac(b, base, op1, op2, true)?;
            }
            Pointer::Calwi { b, base, imm } => {
                // 'B1 r s i32': B(r) <- B(s) + i32, the 32-bit-immediate twin of CALHIL (8D r1 r2
                // i16).  An AS/400 addition; its semantics from the licensed internal code's
                // use (with s = 0, B0 = the instruction-stream base, it takes a code label's
                // address).
                let (r, s) = (b, base);
                let i = imm.value() as u64;
                if r == Reg::new(0) {
                    return Err(Fault::NotImpl("B1 0s (B0 as the target)".into()));
                }
                self.cpu.b[r.index()] = (self.cpu.b[s.index()] + i) & M48;
            }
            Pointer::Mvast { op1, op2 } => {
                // MVAST, MOVE AND SET TAGS (SC21 p.10-269): the 16-byte op2 to op1, op1
                // tagged; both quadword aligned (specification otherwise).
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                if !a1.is_aligned(16) || !a2.is_aligned(16) {
                    return prog(0x18, "specification (MVAST operand not quadword aligned)".into());
                }
                let d = self.rd(a2, 16)?;
                self.wr(a1, &d)?;
                let r = self.xlate(a1, 16)?;
                self.set_tag(r, true);
            }
            Pointer::Mvcat { len, op1, op2 } => {
                // MVCAT, MOVE CHARACTERS AND TAGS (SC21 p.10-274): an MVC of L+1 bytes that
                // keeps the tags of the whole quadwords (a partial quadword at either end is copied
                // untagged); operands not comparably aligned within a quadword: specification
                // on the S/38, an untagged move here (`move_with_tags`).
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                self.move_with_tags(a1, a2, len.count())?;
            }
            Pointer::St2 { r, op } => {
                // AS/400 e8 (modelled for r1 = 1): store a standard save set in 8-byte slots
                // from D2(B2): B1 +0, B2 +8, B4 +10, B5 +18, B6 +20 (as ST, 6 bytes each), R14
                // +28 (halfword, as STH E), BF +2A (as ST F).  An AS/400 addition; its semantics
                // from the licensed internal code's use (a prologue's register save).
                let a = r;
                if a != Reg::new(1) {
                    return Err(Fault::NotImpl(format!("79 {a:X}8 (only r1 = 1 met)")));
                }
                let ad = self.ea_of(op);
                for (k, r) in [(0u64, 1usize), (8, 2), (0x10, 4), (0x18, 5), (0x20, 6)] {
                    self.w48(ad + k, self.cpu.b[r])?;
                }
                self.w16(ad + 0x28, self.r(Reg::new(0xE)))?;
                self.w48(ad + 0x2A, self.cpu.b[0xF])?;
            }
            Pointer::TagsToHeader { frame, header } | Pointer::TagsFromHeader { frame, header } => {
                // The page's POINTER TAGS and its 8-byte sector header (the layout inferred from
                // pages that hold pointers).
                // Header byte 7: bit 0x20 (I) = the page
                // holds pointers, bits 0x1F (C) = the quadword index of the first one (the
                // "format 1" pointer).  The format 1 pointer's byte 6 (left) / byte 7 (right) =
                // the index of a "format 2" pointer in the upper / lower 256 bytes, 0 = no more
                // pointers there; a format 2 pointer's bytes 6-7 = the 16 tag bits of its half,
                // leftmost bit = its first quadword.  Format 2 = the half's first pointer other
                // than format 1.
                // Operands (from the licensed internal code's use): B(r1) = the frame (V=R),
                // D2(B2) = the 8-byte header.  eB follows the header a WRITE carries being built
                // from the PD entry (+0..+7): it encodes the frame's tags into the header and the
                // page.  eC follows a READ whose header matched the PD entry, only when I is set:
                // it restores the tags.
                let ad = self.ea_of(header);
                let fr = RealAddress::from(self.xlate(self.cpu.va(frame), 1)?.frame());
                if matches!(insn, Pointer::TagsToHeader { .. }) {
                    let tagged: Vec<usize> = (0..32).filter(|&k| self.cpu.mem.tag(fr + 16 * k as u32)).collect();
                    let h7 = self.u8_(ad + 7)? & 0xC0;
                    let Some(&f1) = tagged.first() else {
                        self.w8(ad + 7, h7)?;
                        return Ok(());
                    };
                    self.w8(ad + 7, h7 | 0x20 | f1 as u64)?;
                    let mut links = [0u8; 2];
                    for (half, link) in links.iter_mut().enumerate() {
                        let inh: Vec<usize> = tagged.iter().copied().filter(|&k| k / 16 == half).collect();
                        let Some(&f2) = inh.iter().find(|&&k| k != f1) else { continue };
                        let mask: u16 = inh.iter().fold(0, |m, &k| m | (0x8000 >> (k % 16)));
                        *link = f2 as u8;
                        // into the page, its tags kept (a storage-management field of a pointer)
                        let at = fr + 16 * f2 as u32 + 6;
                        self.put_noted(at, &mask.to_be_bytes());
                        self.set_tag(fr + 16 * f2 as u32, true);
                    }
                    let at = fr + 16 * f1 as u32 + 6;
                    self.put_noted(at, &links);
                    self.set_tag(fr + 16 * f1 as u32, true);
                } else {
                    let h7 = self.u8_(ad + 7)?;
                    let mut on = [false; 32];
                    if h7 & 0x20 != 0 {
                        let f1 = (h7 & 0x1F) as usize;
                        on[f1] = true;
                        let q = &self.cpu.mem.bytes[(fr + 16 * f1 as u32).index()..][..8];
                        let links = [q[6] as usize, q[7] as usize];
                        for (half, &f2) in links.iter().enumerate() {
                            if f2 == 0 || f2 / 16 != half {
                                continue;
                            }
                            let m = self.cpu.mem.u16(fr + 16 * f2 as u32 + 6);
                            for b in 0..16 {
                                if m & (0x8000 >> b) != 0 {
                                    on[16 * half + b] = true;
                                }
                            }
                        }
                    }
                    for (k, &t) in on.iter().enumerate() {
                        self.set_tag(fr + 16 * k as u32, t);
                    }
                }
            }
            Pointer::Tptag { op, .. } => {
                // TEST POINTER TAG, CC 0 when the quadword at D2(B2) is untagged and CC 1
                // when tagged (r1 unused); an AS/400 addition, its semantics from the licensed
                // internal code's use.  The tagged CC value is a guess: the code tells 0 from
                // not 0 only.
                let ad = self.ea_of(op);
                let r = self.xlate(VirtualAddress::new(ad.bits() & !15), 16)?;
                self.cpu.cc = Cc::new(self.cpu.mem.tag(r) as u8);
            }
            Pointer::VrOfWord8 { b, op } => {
                // Not in S/38 Fig.B-2; read as: B(r1) <- the V=R address of the frame word at
                // op2 (the frame word HWA stores, for a copy from the frame), converted to its
                // real address.  83 e7's word is a real address and is taken as it is.
                let ad = self.ea_of(op);
                let w = self.u32_(ad)?;
                self.cpu.b[b.index()] = VR | ((w << self.cpu.frame_word_shift()) & 0xFFFF_FFFF);
            }
            Pointer::VrOfWord7 { b, op } => {
                // Not in S/38 Fig.B-2; read as: B(r1) <- 8000_0000_0000 | the REAL ADDRESS
                // WORD at op2, like e8 (an AS/400 addition; its semantics from the licensed
                // internal code's use, which takes the result as an address).  CC unchanged.
                let ad = self.ea_of(op);
                self.cpu.b[b.index()] = VR | self.u32_(ad)?;
            }
            Pointer::Stsop { b, op } => {
                // STSOP (SC21 p.10-381): the 4-byte (segment-group offset of B(r1) - the
                // space locator at sg:00001D) to op2; underflow is a specification exception
                // (the page's text says sg:000001, its example and LSOP's use 1D: OCR slip)
                let ad = self.ea_of(op);
                let va = self.cpu.va(b);
                let loc = self.space_locator(va)?;
                let off = va - va.segment().base();
                if off < loc {
                    return prog(0x18, format!("specification (STSOP {va:012X} below its space locator {loc:06X})"));
                }
                self.w32(ad, off - loc)?;
            }
            Pointer::PdePointer { b, op } => {
                // Not in S/38 Fig.B-2; an AS/400 addition, its semantics from the licensed
                // internal code's use: the operand must be 8-byte aligned (else exception 18);
                // HWA of B(r)'s address (not resident -> exception 4E); the operand <- [the PD
                // entry's +0x0E halfword][the 6-byte address B(r)], an 8-byte pointer.
                let ad = self.ea_of(op);
                if !ad.is_aligned(8) {
                    return prog(0x18, "83 eB operand not 8-byte aligned".into());
                }
                // The storage operand is translated before the instruction's own work, as the
                // instruction unit latches it before the first microword runs: an operand page
                // not in main store is an address translation exception (12), and the page is
                // brought in and the instruction run again, before B(r)'s HWA can raise 4E.
                self.xlate(ad, 8)?;
                let va = self.cpu.va(b);
                // Segment 000000 is the null segment: no page of it is ever in the page
                // directory, and the licensed internal code hands this instruction the null
                // address on purpose.  The result is [0000][address], untranslated: for the
                // null address eight zero bytes, which the code tests as "unset" (inferred from
                // that use; no manual describes 83 eB).
                if va.bits() >> 24 == 0 {
                    let mut p = [0u8; 8];
                    p[2..].copy_from_slice(&va.bits().to_be_bytes()[2..]);
                    self.wr(ad, &p)?;
                    return Ok(());
                }
                if self.is_vr(va) {
                    return prog(0x4E, "83 eB on a V=R address (HWA CC 3)".into());
                }
                let Some(e) = self.cpu.vat_lookup(va)?.1 else {
                    return prog(0x4E, format!("83 eB: page of {va:012X} not resident"));
                };
                let mut p = [0u8; 8];
                p[..2].copy_from_slice(&self.cpu.mem.bytes[e.address().index() + 0xE..e.address().index() + 0x10]);
                p[2..].copy_from_slice(&va.bits().to_be_bytes()[2..]);
                self.wr(ad, &p)?;
            }
            Pointer::StoreOffset { b, op } => {
                // Not in S/38 Fig.B-2; read as: store B(r1)'s offset FROM ITS LSGB BASE as a
                // word at op2 -- the low 24 bits in a segment group of large segments, the low
                // 16 in a small-segment (x0) group, as 0D eD gives the base (an AS/400 addition;
                // its semantics from the licensed internal code's use, which adds the offset
                // back to an LSGB base, so in a large-segment group it must keep 24 bits).
                let ad = self.ea_of(op);
                let va = self.cpu.b[b.index()] & M48;
                let small = (va >> 24) & 0xF == 0 && (va >> 16) & 0xFF != 0;
                let off = if small { va & 0xFFFF } else { va & 0xFF_FFFF };
                self.w32(ad, off)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{real, NoBus};
    use super::*;

    const PD: u64 = 0x10000;
    const OPW: u64 = 0x8000; // the operand word: a frame's real address

    /// A 1 MB store with its PD at real 0x10000 (pointer at 0x1A) and B0 = V=R 0.
    fn sys(frame: u64) -> SysImpi<NoBus> {
        let mut m = vec![0u8; 1 << 20];
        m[0x1A..0x20].copy_from_slice(&PD.to_be_bytes()[2..]);
        m[OPW as usize..OPW as usize + 4].copy_from_slice(&(frame as u32).to_be_bytes());
        let mut c = SysImpi::from_image(m, crate::system::test_hlic(0x9000, 0x100, 0xA000), NoBus);
        c.cpu.b[0] = VR;
        c
    }

    /// 83 eB on the null segment (000000) stores [0000][address] with no translation and no
    /// exception -- eight zero bytes for the null address -- while an address of a real segment
    /// whose page is not resident still raises 4E.
    #[test]
    fn pde_pointer_on_the_null_segment_is_zero_halfword_and_the_address() {
        let mut c = sys(0);
        let op = 0x2_0000u64;
        c.cpu.b[4] = VR | op;
        c.cpu.mem.bytes[op as usize..op as usize + 8].copy_from_slice(&[0xEE; 8]);
        c.cpu.b[2] = 0;
        c.execute(0x83, &[0x83, 0x2B, 0x40, 0x00]).unwrap(); // 83 eB B2,000(B4)
        assert_eq!(&c.cpu.mem.bytes[op as usize..op as usize + 8], &[0u8; 8]);
        c.cpu.b[2] = 0x8000;
        c.execute(0x83, &[0x83, 0x2B, 0x40, 0x00]).unwrap();
        assert_eq!(&c.cpu.mem.bytes[op as usize..op as usize + 8], &[0, 0, 0, 0, 0, 0, 0x80, 0]);
        c.cpu.b[2] = 0x009A_AB00_0000; // a segment with no page in the directory
        let e = c.execute(0x83, &[0x83, 0x2B, 0x40, 0x00]);
        assert!(matches!(e, Err(Fault::Prog(ref a)) if a.code == 0x4E), "{e:?}");
    }

    /// 83 eB translates its storage operand before B(r)'s HWA: an operand page not in main
    /// store is the address translation exception (12), not 4E, even when B(r)'s page is out
    /// too -- the operand is latched before the instruction's own work, and the 12 brings the
    /// page in for the instruction to run again.  Nothing is stored.
    #[test]
    fn pde_pointer_operand_page_out_is_a_translation_exception_before_4e() {
        let mut c = sys(0);
        c.cpu.b[4] = 0x009A_AC00_0008; // the operand: a page with no PD entry
        c.cpu.b[2] = 0x009A_AC00_0000; // B(r): its segment's header page, out as well
        let e = c.execute(0x83, &[0x83, 0x2B, 0x40, 0x00]); // 83 eB B2,000(B4)
        assert!(matches!(e, Err(Fault::Prog(ref a)) if a.code == 0x12), "{e:?}");
    }

    /// CALH reads the space locator in the small segment's own header, not at SC21's 16 MB
    /// group base.  V=R 80000001xxxx is such a form.
    #[test]
    fn calh_reads_the_locator_of_a_small_segment_in_its_own_header() {
        let mut c = sys(0);
        c.cpu.mem.bytes[0x1001D..0x10020].copy_from_slice(&[0x01, 0x01, 0x00]); // small segment's header
        c.cpu.mem.bytes[0x0001D..0x00020].copy_from_slice(&[0xFF, 0xFF, 0xFF]); // the group base's bytes
        c.cpu.mem.bytes[0x30E68..0x30E6A].copy_from_slice(&0x0030u16.to_be_bytes());
        c.cpu.b[2] = VR | 0x30000;
        let i = [0x4D, 0x77, 0x2E, 0x68]; // CALH 7,7,E68(B2)
        c.cpu.b[7] = VR | 0x1_0340;
        c.execute(0x4D, &i).unwrap();
        assert_eq!(c.cpu.b[7], VR | 0x1_0370);
        // below the small segment's locator: exception 40
        c.cpu.mem.bytes[0x30E68..0x30E6A].copy_from_slice(&(-0x0300i16).to_be_bytes());
        c.cpu.b[7] = VR | 0x1_0340;
        assert!(c.execute(0x4D, &i).is_err());
    }

    /// 45 STSTS's x nibble is byte 0's low bits: `45 2,3,..` = A3 (A0 and 03 on, 50 and 0C
    /// off).
    #[test]
    fn ststs_x_nibble_is_the_type_bytes_low_bits() {
        let mut c = sys(0);
        c.cpu.b[2] = VR | 0x3_0000;
        c.cpu.b[5] = VR | 0x20000;
        c.execute(0x45, &[0x45, 0x23, 0x50, 0x00]).unwrap(); // STSTS 2,3,000(B5)
        assert_eq!(c.cpu.mem.bytes[0x20000], 0xA3);
        assert!(c.cpu.mem.tag(real(0x20000)), "tagged");
    }

    /// CSACH reads an index off its halfword boundary (a computed branch on an odd structure),
    /// where SC21's S/38 takes a specification exception.
    #[test]
    fn csach_index_off_boundary_is_read() {
        let mut c = sys(0);
        c.cpu.mem.bytes[0x20000..0x20006].copy_from_slice(&[0, 0, 0, 5, 0, 6]); // limit 5, size 6
        c.cpu.mem.bytes[0x20101..0x20103].copy_from_slice(&[0, 3]); // index 3 at an odd byte
        c.cpu.b[2] = VR | 0x20000;
        c.cpu.b[3] = VR | 0x20101;
        c.cpu.b[4] = VR | 0x30000;
        c.execute(0xAF, &[0xAF, 0x14, 0x20, 0x00, 0x30, 0x00]).unwrap(); // CSACH B1,000(B2),000(B3),B4
        assert_eq!(c.cpu.b[1], VR | (0x30000 + 12));
        // the limit/size word stays fullword-checked
        c.cpu.b[2] = VR | 0x20002;
        assert!(c.execute(0xAF, &[0xAF, 0x14, 0x20, 0x00, 0x30, 0x00]).is_err(), "op1 boundary");
    }

    /// MVCAT on operands not comparably aligned moves the bytes untagged, where SC21's S/38
    /// takes a specification exception.
    #[test]
    fn mvcat_not_comparably_aligned_moves_untagged() {
        let mut c = sys(0);
        for (i, b) in c.cpu.mem.bytes[0x20000..0x20040].iter_mut().enumerate() {
            *b = i as u8;
        }
        c.cpu.mem.set_tag(real(0x20010), true);
        c.cpu.b[9] = VR | 0x2000E;
        c.cpu.b[8] = VR | 0x30000;
        c.execute(0xB5, &[0xB5, 0x36, 0x80, 0x00, 0x90, 0x00]).unwrap(); // MVCAT 000(B8),000(B9),L36
        assert_eq!(&c.cpu.mem.bytes[0x30000..0x30037], &c.cpu.mem.bytes[0x2000E..0x20045].to_vec()[..]);
        assert!(!c.cpu.mem.tag(real(0x30000)) && !c.cpu.mem.tag(real(0x30010)), "untagged");
    }

    /// 45 STSTS makes the invocation-pointer image
    /// (byte 0 A0, bytes 1-7 zero, 8-9 the extender, A-F the address, tagged); 73 LVTS takes it
    /// back and refuses a plain space pointer (34); LVT refuses the A0 form (bit 2).
    #[test]
    fn ststs_inv_stores_an_invocation_pointer_that_only_lvts_takes() {
        let mut c = sys(0);
        let tok = VR | 0x3_0048;
        c.cpu.b[5] = tok;
        c.cpu.b[6] = VR | 0x20000;
        c.execute(0x45, &[0x45, 0x50, 0x60, 0x00]).unwrap(); // STSTS 5,0,000(B6)
        let q = c.cpu.mem.bytes[0x20000..0x20010].to_vec();
        assert_eq!(q[0], 0xA0, "type byte");
        assert!(q[1..8].iter().all(|&b| b == 0), "bytes 1-7 zero: {q:02X?}");
        let ext = c.u16_(c.extender_base(VirtualAddress::new(tok)) + 4).unwrap() as u16;
        assert_eq!(u16::from_be_bytes([q[8], q[9]]), ext, "extender");
        assert_eq!(&q[10..16], &(tok & M48).to_be_bytes()[2..], "address");
        assert!(c.cpu.mem.tag(real(0x20000)), "tagged");
        c.cpu.b[3] = VR | 0x20000;
        c.cpu.b[7] = 0;
        c.execute(0x73, &[0x73, 0x70, 0x30, 0x00]).unwrap(); // LVTS 7,000(B3)
        assert_eq!(c.cpu.b[7], tok & M48, "LVTS loads the token address");
        // LVT with the space mask refuses it (bit 2 on)
        assert!(c.execute(0x64, &[0x64, 0x74, 0x30, 0x00]).is_err(), "LVT refuses A0");
        // a plain space pointer is not a token
        c.cpu.mem.bytes[0x20000] = 0x80;
        assert!(c.execute(0x73, &[0x73, 0x70, 0x30, 0x00]).is_err(), "LVTS refuses 80");
    }

    /// AHSPOI / AHSPO / AFSPO (SC21 p.10-12, 10-10, 10-4): the displacement moves the space
    /// pointer's offset; B(r1) and the pointer get the new address and the pointer stays tagged;
    /// an untagged quadword is a verify exception, an offset below 0 an invalid segment group.
    #[test]
    fn space_pointer_offsets_move_the_pointer_and_keep_its_tag() {
        let mut c = sys(0);
        let tok = VR | 0x3_0048;
        c.cpu.b[5] = tok;
        c.cpu.b[6] = VR | 0x20000;
        c.execute(0x65, &[0x65, 0x58, 0x60, 0x00]).unwrap(); // STST 5,000(B6),space
        assert_eq!(c.cpu.mem.bytes[0x20000] & 0xE0, 0x80, "a space pointer");
        c.cpu.mem.bytes[0x20100..0x20104].copy_from_slice(&0x10u32.to_be_bytes());
        c.cpu.b[3] = VR | 0x20100;
        c.execute(0xBE, &[0xBE, 0x12, 0x60, 0x00, 0x30, 0x00]).unwrap(); // AFSPO B1,000(B6),000(B3)
        assert_eq!(c.cpu.b[1], (tok & M48) + 0x10, "B1 the new address");
        assert_eq!(&c.cpu.mem.bytes[0x2000A..0x20010], &((tok & M48) + 0x10).to_be_bytes()[2..], "the pointer moved");
        assert!(c.cpu.mem.tag(real(0x20000)), "still tagged");
        c.cpu.mem.bytes[0x20100..0x20102].copy_from_slice(&(-8i16).to_be_bytes());
        c.execute(0xBE, &[0xBE, 0x21, 0x60, 0x00, 0x30, 0x00]).unwrap(); // AHSPO B2,000(B6),000(B3)
        assert_eq!(c.cpu.b[2], (tok & M48) + 8);
        c.execute(0xBE, &[0xBE, 0x40, 0x60, 0x00, 0x00, 0x04]).unwrap(); // AHSPOI B4,000(B6),4
        assert_eq!(c.cpu.b[4], (tok & M48) + 12);
        c.cpu.mem.bytes[0x20100..0x20104].copy_from_slice(&(-0x4_0000i32).to_be_bytes());
        c.execute(0xBE, &[0xBE, 0x12, 0x60, 0x00, 0x30, 0x00]).expect_err("an offset below 0");
        c.cpu.mem.set_tag(real(0x20000), false);
        c.execute(0xBE, &[0xBE, 0x40, 0x60, 0x00, 0x00, 0x04]).expect_err("an untagged quadword: verify");
    }
}
