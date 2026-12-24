//! Binary arithmetic and logic: the shifts, the byte, halfword, word and base register forms,
//! their immediates, and the loads, stores and storage arithmetic of bytes, halfwords and
//! words, SC21-9037-03 ch. 10, and the AS/400 word forms.

use super::types::{ByteReg, Disp, Imm16, Imm32, Imm4, Imm8, Length, Mask, Reg, RegCount, ShiftCount, Storage};
use super::{Insn, Name, Status};

/// A decoded binary instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binary {
    // ---- shifts (RR: the count is I + 1)
    /// `01` SLL: R(r) <<= count + 1.
    Sll { r: Reg, count: ShiftCount },
    /// `02` SRL: R(r) >>= count + 1 (logical).
    Srl { r: Reg, count: ShiftCount },
    /// `03` SLA: R(r) shifted left count + 1 arithmetically, its sign kept; CC 3 on overflow.
    Sla { r: Reg, count: ShiftCount },
    /// `04` SRA: R(r) shifted right count + 1 arithmetically.
    Sra { r: Reg, count: ShiftCount },

    // ---- byte registers
    /// `10` ALBR: r1 += r2 (logical).
    Albr { r1: ByteReg, r2: ByteReg },
    /// `11` SLBR: r1 -= r2 (logical).
    Slbr { r1: ByteReg, r2: ByteReg },
    /// `12` CLBR: compare r1 with r2 (logical).
    Clbr { r1: ByteReg, r2: ByteReg },
    /// `13` TMBR: test r1 under the mask r2.
    Tmbr { r1: ByteReg, r2: ByteReg },
    /// `14` LBR: r1 <- r2.
    Lbr { r1: ByteReg, r2: ByteReg },
    /// `18` NBR: r1 &= r2.
    Nbr { r1: ByteReg, r2: ByteReg },
    /// `19` OBR: r1 |= r2.
    Obr { r1: ByteReg, r2: ByteReg },
    /// `1A` XBR: r1 ^= r2.
    Xbr { r1: ByteReg, r2: ByteReg },

    // ---- base registers
    /// `15` LR: B(b1) <- B(b2).
    Lr { b1: Reg, b2: Reg },
    /// `23` CLAR: compare B(b1) with B(b2), the segment groups first (CC 3 when they differ).
    Clar { b1: Reg, b2: Reg },
    /// `26` ADDRW: B(b) += W(w).
    Addrw { b: Reg, w: Reg },

    // ---- halfword registers
    /// `20` AHR: R(r1) += R(r2) (signed).
    Ahr { r1: Reg, r2: Reg },
    /// `21` SHR: R(r1) -= R(r2) (signed).
    Shr { r1: Reg, r2: Reg },
    /// `22` CHR: compare R(r1) with R(r2) (signed).
    Chr { r1: Reg, r2: Reg },
    /// `24` LHR: R(r1) <- R(r2).
    Lhr { r1: Reg, r2: Reg },
    /// `28` NHR: R(r1) &= R(r2).
    Nhr { r1: Reg, r2: Reg },
    /// `29` OHR: R(r1) |= R(r2).
    Ohr { r1: Reg, r2: Reg },
    /// `2A` XHR: R(r1) ^= R(r2).
    Xhr { r1: Reg, r2: Reg },
    /// `30` ALHR: R(r1) += R(r2) (logical).
    Alhr { r1: Reg, r2: Reg },
    /// `31` SLHR: R(r1) -= R(r2) (logical).
    Slhr { r1: Reg, r2: Reg },
    /// `32` CLHR: compare R(r1) with R(r2) (logical).
    Clhr { r1: Reg, r2: Reg },

    // ---- word registers (AS/400)
    /// `05`: W(w1) += W(w2), CC by the sign (unnamed opcode, meaning from its use).
    AddWordSigned { w1: Reg, w2: Reg },
    /// `06`: compare W(w1) with W(w2), signed (unnamed opcode, meaning from its use).
    CompareWordSigned { w1: Reg, w2: Reg },
    /// `07`: W(w1) -= W(w2), CC by the sign (unnamed opcode, meaning from its use).
    SubtractWordSigned { w1: Reg, w2: Reg },
    /// `16` MWR: W(w1) *= W(w2).
    Mwr { w1: Reg, w2: Reg },
    /// `17` DWR: W(w1) <- W(w1) / W(w2), the quotient.
    Dwr { w1: Reg, w2: Reg },
    /// `27`: W(w1) *= W(w2), CC unchanged (unnamed opcode, tentative).
    MultiplyWord { w1: Reg, w2: Reg },
    /// `1D` OWR: W(w1) |= W(w2) (the S/38's MVMC opcode, which the architected text prints).
    Owr { w1: Reg, w2: Reg },
    /// `2C` NWR: W(w1) &= W(w2) (this crate's name).
    Nwr { w1: Reg, w2: Reg },
    /// `2D` XWR: W(w1) ^= W(w2) (this crate's name).
    Xwr { w1: Reg, w2: Reg },
    /// `33` AWR: W(w1) += W(w2) (logical).
    Awr { w1: Reg, w2: Reg },
    /// `34` SWR: W(w1) -= W(w2) (logical).
    Swr { w1: Reg, w2: Reg },
    /// `35` CWR: compare W(w1) with W(w2) (logical).
    Cwr { w1: Reg, w2: Reg },
    /// `0E xC` CSBBH: R(r) <- its low byte sign-extended (this crate's name).
    Csbbh { r: Reg },
    /// `0E xD` SXW: W(r) <- R(r) sign-extended.
    Sxw { r: Reg },
    /// `0E xE` CSBHB: halfword -> byte, a no-op (this crate's name).
    Csbhb { r: Reg },
    /// `0E xF`: word -> halfword, a no-op (unnamed extender, meaning from its use).
    WordToHalfword { r: Reg },

    // ---- byte register immediates (the byte is instruction byte 2)
    /// `42` CLBRI: compare r with `imm` (logical).
    Clbri { r: ByteReg, imm: Imm8 },
    /// `43` ALBRI: r += `imm` (logical).
    Albri { r: ByteReg, imm: Imm8 },
    /// `44` LBRI: r <- `imm`.
    Lbri { r: ByteReg, imm: Imm8 },
    /// `48` NBRI: r &= `imm`.
    Nbri { r: ByteReg, imm: Imm8 },
    /// `49` OBRI: r |= `imm`.
    Obri { r: ByteReg, imm: Imm8 },
    /// `4A` XBRI: r ^= `imm`.
    Xbri { r: ByteReg, imm: Imm8 },

    // ---- halfword register immediates
    /// `50` AHRI: R(r) += `imm` (signed).
    Ahri { r: Reg, imm: Imm16 },
    /// `52` CHRI: compare R(r) with `imm` (signed).
    Chri { r: Reg, imm: Imm16 },
    /// `54` LHRI: R(r) <- `imm`.
    Lhri { r: Reg, imm: Imm16 },
    /// `58` NHRI: R(r) &= `imm`.
    Nhri { r: Reg, imm: Imm16 },
    /// `59` OHRI: R(r) |= `imm`.
    Ohri { r: Reg, imm: Imm16 },
    /// `5A e0` XHRI: R(r) ^= `imm`.
    Xhri { r: Reg, imm: Imm16 },
    /// `60` ALHRI: R(r) += `imm` (logical).
    Alhri { r: Reg, imm: Imm16 },
    /// `62` CLHRI: compare R(r) with `imm` (logical).
    Clhri { r: Reg, imm: Imm16 },

    // ---- word register immediates (`51 r e i16`, AS/400)
    /// `51 e1` TWI: test a byte of W(r) under a mask.
    Twi { r: Reg, imm: Imm16 },
    /// `51 e2` SLLW: W(r) <<= (imm >> 8) + 1.
    Sllw { r: Reg, imm: Imm16 },
    /// `51 e3` SRLW: W(r) >>= (imm >> 8) + 1.
    Srlw { r: Reg, imm: Imm16 },
    /// `51 e4` AWI: W(r) += `imm` zero-extended (logical).
    Awi { r: Reg, imm: Imm16 },
    /// `51 e5` CWI: compare W(r) with `imm` zero-extended (logical).
    Cwi { r: Reg, imm: Imm16 },
    /// `51 e6` LWI: W(r) <- `imm` sign-extended.
    Lwi { r: Reg, imm: Imm16 },
    /// `51 e7` NWI: W(r) += `imm` sign-extended, CC by the sign.
    Nwi { r: Reg, imm: Imm16 },
    /// `51 e8` CWI2: compare W(r) with `imm` sign-extended (signed).
    Cwi2 { r: Reg, imm: Imm16 },
    /// `51 e9` LWIH: W(r) -= `imm` (logical).
    Lwih { r: Reg, imm: Imm16 },
    /// `51 eA` SLLWR: W(r) <<= R(imm >> 12).
    Sllwr { r: Reg, imm: Imm16 },
    /// `51 eB` SRLWR: W(r) >>= R(imm >> 12) (logical).
    Srlwr { r: Reg, imm: Imm16 },
    /// `51 eC` SLWR: W(r) shifted left arithmetically by R(imm >> 12).
    Slwr { r: Reg, imm: Imm16 },
    /// `51 eD`: W(r) shifted right arithmetically by R(imm >> 12) (unnamed extender, printed
    /// `51.D`).
    Sraw { r: Reg, imm: Imm16 },
    /// `51 eF`: W(r) += `imm` pages (unnamed extender, meaning from its use).
    AddPages { r: Reg, imm: Imm16 },

    // ---- base register adds from storage (`5A`, AS/400)
    /// `5A e1` SETIND: the byte at `op` <- F1 when the CC is in `mask`, else F0.
    Setind { op: Storage, mask: Mask },
    /// `5A e2`: B(b) += the signed word at `op` (unnamed extender, meaning from its use).
    AddWordAt { b: Reg, op: Storage },
    /// `5A e3`: B(b) += the signed halfword at `op` (unnamed extender, meaning from its use).
    AddHalfwordAt { b: Reg, op: Storage },
    /// `5A e4`: B(b) += the signed W(w) (the B2 field names it; `disp` must be 0; unnamed
    /// extender, meaning from its use).
    AddWordRegister { b: Reg, w: Reg, disp: Disp },
    /// `5A e5` SCANZ: scan r + 1 bytes at `op` for a zero byte; r <- its offset.
    Scanz { r: ByteReg, op: Storage },
    /// `5A e6` SETB04I (this crate's name; an unnamed AS/400 extender, meaning from its use):
    /// take a byte interlock, setting bit X'04' of the byte at `op`.  `high` is the high nibble
    /// of the second byte; the licensed internal code only uses 0.
    Setb04i { high: Imm4, op: Storage },

    // ---- loads and stores
    /// `61` SLHCT: shift the halfword at `op` left until a 1 leaves it; r <- the count.
    Slhct { r: ByteReg, op: Storage },
    /// `74` LB: r <- the byte at `op`.
    Lb { r: ByteReg, op: Storage },
    /// `75` LMB: r .. r+n <- the bytes at `op`.
    Lmb { r: ByteReg, n: RegCount, op: Storage },
    /// `76` STB: the byte at `op` <- r.
    Stb { r: ByteReg, op: Storage },
    /// `77` STMB: the bytes at `op` <- r .. r+n.
    Stmb { r: ByteReg, n: RegCount, op: Storage },
    /// `84` LH: R(r) <- the halfword at `op`.
    Lh { r: Reg, op: Storage },
    /// `85` LMH: R(r) .. R(r+n) <- the halfwords at `op`.
    Lmh { r: Reg, n: RegCount, op: Storage },
    /// `86` STH: the halfword at `op` <- R(r).
    Sth { r: Reg, op: Storage },
    /// `87` STMH: the halfwords at `op` <- R(r) .. R(r+n).
    Stmh { r: Reg, n: RegCount, op: Storage },
    /// `88` LW3: W(w) <- the 3 bytes at `op`.
    Lw3 { w: Reg, op: Storage },
    /// `89` STW3: the 3 bytes at `op` <- W(w)'s low 3.
    Stw3 { w: Reg, op: Storage },
    /// `94` L: B(b) <- the 6 bytes at `op`.
    L { b: Reg, op: Storage },
    /// `95` LM: B(b) .. B(b+n) <- the 6-byte addresses at `op`.
    Lm { b: Reg, n: RegCount, op: Storage },
    /// `96` ST: the 6 bytes at `op` <- B(b).
    St { b: Reg, op: Storage },
    /// `97` STM: the 6-byte addresses at `op` <- B(b) .. B(b+n).
    Stm { b: Reg, n: RegCount, op: Storage },

    // ---- register and storage arithmetic
    /// `90` ALH: R(r) += the halfword at `op` (logical).
    Alh { r: Reg, op: Storage },
    /// `92` CLH: compare R(r) with the halfword at `op` (logical).
    Clh { r: Reg, op: Storage },
    /// `71 e0` SLB: r -= the byte at `op` (logical).
    Slb { r: ByteReg, op: Storage },
    /// `71 e1` ALB: r += the byte at `op` (logical).
    Alb { r: ByteReg, op: Storage },
    /// `71 e2` CLB: compare r with the byte at `op` (logical).
    Clb { r: ByteReg, op: Storage },
    /// `79 e0` OB: r |= the byte at `op`; CC 1 if the result is not zero.
    Ob { r: ByteReg, op: Storage },
    /// `79 e1` NB: r &= the byte at `op`; CC as OB.
    Nb { r: ByteReg, op: Storage },
    /// `79 e2` XB: r ^= the byte at `op`; CC as OB.
    Xb { r: ByteReg, op: Storage },
    /// `80 e0` AH: R(r) += the halfword at `op` (signed).
    Ah { r: Reg, op: Storage },
    /// `80 e1` SH: R(r) -= the halfword at `op` (signed).
    Sh { r: Reg, op: Storage },
    /// `80 e2` CH: compare R(r) with the halfword at `op` (signed).
    Ch { r: Reg, op: Storage },
    /// `80 e3` OH: R(r) |= the halfword at `op`.
    Oh { r: Reg, op: Storage },
    /// `80 e4` NH: R(r) &= the halfword at `op`.
    Nh { r: Reg, op: Storage },
    /// `80 e5` XH: R(r) ^= the halfword at `op`.
    Xh { r: Reg, op: Storage },
    /// `80 e6` LMFC: load machine facility control from `area` (a no-op here; `r` unused).
    Lmfc { r: Reg, area: Storage },
    /// `80 e7` STMFC: store machine facility control to `area` (a no-op here; `r` unused).
    Stmfc { r: Reg, area: Storage },
    /// `80 e8` SETCA: the computational attributes' bytes `select` names <- W(w)'s.
    Setca { w: Reg, select: Imm4 },
    /// `80 e9` LCA: W(w) |= the computational attributes' bytes `select` names.
    Lca { w: Reg, select: Imm4 },
    /// `80 eA` LCCB: r <- the condition code as one bit of four (CC 0 = 8 ... CC 3 = 1); the
    /// storage operand is not read.
    Lccb { r: ByteReg, op: Storage },
    /// `91 e0` SLH: R(r) -= the halfword at `op` (logical).
    Slh { r: Reg, op: Storage },
    /// `91 e2` NW: W(w) &= the word at `op`.
    Nw { w: Reg, op: Storage },
    /// `91 e3` OW: W(w) |= the word at `op`.
    Ow { w: Reg, op: Storage },
    /// `91 e4` XW: W(w) ^= the word at `op`.
    Xw { w: Reg, op: Storage },
    /// `91 e5` LHW: W(w) <- the halfword at `op` sign-extended.
    Lhw { w: Reg, op: Storage },
    /// `91 e6` MW: W(w) *= the word at `op`.
    Mw { w: Reg, op: Storage },
    /// `91 e7`: W(w) /= the word at `op`, signed, the quotient (unnamed extender, meaning from its use).
    DivideWord { w: Reg, op: Storage },
    /// `91 e8` LW: W(w) <- the word at `op`.
    Lw { w: Reg, op: Storage },
    /// `91 e9` STW: the word at `op` <- W(w).
    Stw { w: Reg, op: Storage },
    /// `91 eA` CW: compare W(w) with the word at `op` (logical).
    Cw { w: Reg, op: Storage },
    /// `91 eB` CW2: compare W(w) with the word at `op` (signed).
    Cw2 { w: Reg, op: Storage },
    /// `91 eC` AW: W(w) += the word at `op` (logical).
    Aw { w: Reg, op: Storage },
    /// `91 eD` AWN: W(w) += the word at `op` (signed).
    Awn { w: Reg, op: Storage },
    /// `91 eE` SW: W(w) -= the word at `op` (logical).
    Sw { w: Reg, op: Storage },
    /// `91 eF` SWN: W(w) -= the word at `op` (signed).
    Swn { w: Reg, op: Storage },

    // ---- storage immediates
    /// `72` TRIM: R(15) <- the length of the string at `op` without its trailing `byte`s.
    Trim { op: Storage, byte: Imm8 },
    /// `98` NBI: the byte at `op` &= `imm`.
    Nbi { op: Storage, imm: Imm8 },
    /// `99` OBI: the byte at `op` |= `imm`.
    Obi { op: Storage, imm: Imm8 },
    /// `9A` XBI: the byte at `op` ^= `imm`.
    Xbi { op: Storage, imm: Imm8 },
    /// `9B` MVBI: the byte at `op` <- `imm`.
    Mvbi { op: Storage, imm: Imm8 },
    /// `9C` CLBI: compare the byte at `op` with `imm` (logical).
    Clbi { op: Storage, imm: Imm8 },
    /// `9D` TMBI: test the byte at `op` under the mask `imm`.
    Tmbi { op: Storage, imm: Imm8 },
    /// `A0` AHI: the halfword at `op` += `imm` (signed; the CC the sign of the exact sum).
    Ahi { op: Storage, imm: Imm16 },
    /// `A2` CHI: compare the halfword at `op` with `imm` (signed).
    Chi { op: Storage, imm: Imm16 },
    /// `AB` MVHI: the halfword at `op` <- `imm`.
    Mvhi { op: Storage, imm: Imm16 },
    /// `AC` MVBIP: the `len` bytes at `op` <- `fill`.
    Mvbip { op: Storage, fill: Imm8, len: Length },
    /// `B0` ALHI: the halfword at `op` += `imm` (logical).
    Alhi { op: Storage, imm: Imm16 },
    /// `B2` CLHI: compare the halfword at `op` with `imm` (logical).
    Clhi { op: Storage, imm: Imm16 },

    // ---- the fullword immediates and the C library's string forms (`A1 re`, AS/400)
    /// `A1 00` MVWI: the word at `op` <- `imm` sign-extended.
    Mvwi { op: Storage, imm: Imm16 },
    /// `A1 01` AWIS: the word at `op` += `imm` sign-extended, CC by the sign.
    Awis { op: Storage, imm: Imm16 },
    /// `A1 02` CWIS: compare the word at `op` with `imm` sign-extended (signed).
    Cwis { op: Storage, imm: Imm16 },
    /// `A1 03` MVZ: move up to 256 bytes from `op2` to `op1` through a zero byte.
    Mvz { op1: Storage, op2: Storage },
    /// `A1 04` CNT: compare up to 256 bytes of `op1` and `op2` through a zero byte.
    Cnt { op1: Storage, op2: Storage },
    /// `A1 r5` MVCATR: MVCAT of r + 1 bytes from `op2` to `op1`.
    Mvcatr { r: ByteReg, op1: Storage, op2: Storage },
    /// `A1 06` CPTR: compare the pointers at `op1` and `op2` (bytes 8-F).
    Cptr { op1: Storage, op2: Storage },
    /// `A1 rD` IXW: B(b) += (the word at `op` - 1) * `imm` (a 1-based index).
    Ixw { b: Reg, op: Storage, imm: Imm16 },
    /// `A1 rF` LWI32: W(w) <- `imm`.
    Lwi32 { w: Reg, imm: Imm32 },

    // ---- storage-storage
    /// `DC` MHS: the word at `op1` <- the halfword at `op1`+2 * the halfword at `op2`.
    Mhs { op1: Storage, op2: Storage },
    /// `DD` DHS: the word at `op1` / the halfword at `op2`: remainder, quotient.
    Dhs { op1: Storage, op2: Storage },
    /// `EC` MWS: the doubleword at `op1` <- the word at `op1`+4 * the word at `op2`.
    Mws { op1: Storage, op2: Storage },
    /// `ED` DWS: the doubleword at `op1` / the word at `op2`: remainder, quotient.
    Dws { op1: Storage, op2: Storage },
    /// `EC 1` MLWS: the doubleword at `op1` <- the word at `op1`+4 * the word at `op2`, unsigned.
    Mlws { op1: Storage, op2: Storage },
    /// `ED 1` DLWS: the doubleword at `op1` / the word at `op2`, unsigned: remainder, quotient.
    Dlws { op1: Storage, op2: Storage },
    /// `BE e8` SSCA: store the computational attributes at `op1`, set them from `op2` under the
    /// controls at B(controls).
    Ssca { op1: Storage, op2: Storage, controls: Reg },

    // ---- compare and swap: CSH (`7D r1r3 D2(B2)`), and `BE e9-eC r1r3 00 D2(B2)` and the
    // word forms of 79 (AS/400)
    /// `7D` CSH: compare R(r1) with the halfword at `op`: equal, the halfword <- R(r3) (CC 0);
    /// else R(r1) <- the halfword (CC 1).  The halfword must be halfword aligned.
    Csh { r1: Reg, r3: Reg, op: Storage },
    /// `BE e9`: compare r1 with the byte at `op`: equal, the byte <- r3 (CC 0); else r1 <- the
    /// byte (CC 1) (unnamed extender, read as compare and swap byte from its use).
    CompareAndSwapByte { r1: ByteReg, r3: ByteReg, op: Storage },
    /// `BE eA`: BE e9 on R(r1), R(r3) and the halfword at `op` (unnamed extender, tentative).
    CompareAndSwapHalfword { r1: Reg, r3: Reg, op: Storage },
    /// `BE eB`: BE e9 on W(w1), W(w3) and the word at `op` (unnamed extender, tentative).
    CompareAndSwapWord { w1: Reg, w3: Reg, op: Storage },
    /// `BE eC`: BE e9 on B(b1), B(b3) and the doubleword at `op` holding the address
    /// right-aligned (unnamed extender, meaning from its use).
    CompareAndSwapDoubleword { b1: Reg, b3: Reg, op: Storage },
    /// `79 e6`: W(w) *= the word at `op` (unnamed extender, meaning from its use).
    MultiplyWordAt { w: Reg, op: Storage },
    /// `79 e7`: W(w1) /= W(w2), the quotient; w2 in the B2 field (unnamed extender, meaning from its use).
    DivideWordRegister { w1: Reg, w2: Reg },
}

impl Binary {
    /// The binary instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Binary> {
        let r = &i.raw;
        let hi = Reg::new(r[1] >> 4);
        let lo = Reg::new(r[1] & 15);
        let e = r[1] & 15;
        let bhi = ByteReg::new(r[1] >> 4);
        let blo = ByteReg::new(r[1] & 15);
        let n = RegCount::new(r[1] & 15);
        let count = ShiftCount::new(r[1] & 15);
        let op23 = || Storage::from_bytes(r[2], r[3]);
        let op45 = || Storage::from_bytes(r[4], r[5]);
        let b2 = Imm8::new(r[2]);
        let i8_1 = Imm8::new(r[1]);
        let i16_23 = Imm16::new(u16::from_be_bytes([r[2], r[3]]));
        let i16_45 = Imm16::new(u16::from_be_bytes([r[4], r[5]]));
        Some(match r[0] {
            0x01 => Binary::Sll { r: hi, count },
            0x02 => Binary::Srl { r: hi, count },
            0x03 => Binary::Sla { r: hi, count },
            0x04 => Binary::Sra { r: hi, count },
            0x05 => Binary::AddWordSigned { w1: hi, w2: lo },
            0x06 => Binary::CompareWordSigned { w1: hi, w2: lo },
            0x07 => Binary::SubtractWordSigned { w1: hi, w2: lo },
            0x0E => match e {
                0xC => Binary::Csbbh { r: hi },
                0xD => Binary::Sxw { r: hi },
                0xE => Binary::Csbhb { r: hi },
                0xF => Binary::WordToHalfword { r: hi },
                _ => return None,
            },
            0x10 => Binary::Albr { r1: bhi, r2: blo },
            0x11 => Binary::Slbr { r1: bhi, r2: blo },
            0x12 => Binary::Clbr { r1: bhi, r2: blo },
            0x13 => Binary::Tmbr { r1: bhi, r2: blo },
            0x14 => Binary::Lbr { r1: bhi, r2: blo },
            0x15 => Binary::Lr { b1: hi, b2: lo },
            0x16 => Binary::Mwr { w1: hi, w2: lo },
            0x17 => Binary::Dwr { w1: hi, w2: lo },
            0x18 => Binary::Nbr { r1: bhi, r2: blo },
            0x19 => Binary::Obr { r1: bhi, r2: blo },
            0x1A => Binary::Xbr { r1: bhi, r2: blo },
            0x1D => Binary::Owr { w1: hi, w2: lo },
            0x20 => Binary::Ahr { r1: hi, r2: lo },
            0x21 => Binary::Shr { r1: hi, r2: lo },
            0x22 => Binary::Chr { r1: hi, r2: lo },
            0x23 => Binary::Clar { b1: hi, b2: lo },
            0x24 => Binary::Lhr { r1: hi, r2: lo },
            0x26 => Binary::Addrw { b: hi, w: lo },
            0x27 => Binary::MultiplyWord { w1: hi, w2: lo },
            0x28 => Binary::Nhr { r1: hi, r2: lo },
            0x29 => Binary::Ohr { r1: hi, r2: lo },
            0x2A => Binary::Xhr { r1: hi, r2: lo },
            0x2C => Binary::Nwr { w1: hi, w2: lo },
            0x2D => Binary::Xwr { w1: hi, w2: lo },
            0x30 => Binary::Alhr { r1: hi, r2: lo },
            0x31 => Binary::Slhr { r1: hi, r2: lo },
            0x32 => Binary::Clhr { r1: hi, r2: lo },
            0x33 => Binary::Awr { w1: hi, w2: lo },
            0x34 => Binary::Swr { w1: hi, w2: lo },
            0x35 => Binary::Cwr { w1: hi, w2: lo },
            0x42 => Binary::Clbri { r: bhi, imm: b2 },
            0x43 => Binary::Albri { r: bhi, imm: b2 },
            0x44 => Binary::Lbri { r: bhi, imm: b2 },
            0x48 => Binary::Nbri { r: bhi, imm: b2 },
            0x49 => Binary::Obri { r: bhi, imm: b2 },
            0x4A => Binary::Xbri { r: bhi, imm: b2 },
            0x50 => Binary::Ahri { r: hi, imm: i16_23 },
            0x51 => match e {
                0x1 => Binary::Twi { r: hi, imm: i16_23 },
                0x2 => Binary::Sllw { r: hi, imm: i16_23 },
                0x3 => Binary::Srlw { r: hi, imm: i16_23 },
                0x4 => Binary::Awi { r: hi, imm: i16_23 },
                0x5 => Binary::Cwi { r: hi, imm: i16_23 },
                0x6 => Binary::Lwi { r: hi, imm: i16_23 },
                0x7 => Binary::Nwi { r: hi, imm: i16_23 },
                0x8 => Binary::Cwi2 { r: hi, imm: i16_23 },
                0x9 => Binary::Lwih { r: hi, imm: i16_23 },
                0xA => Binary::Sllwr { r: hi, imm: i16_23 },
                0xB => Binary::Srlwr { r: hi, imm: i16_23 },
                0xC => Binary::Slwr { r: hi, imm: i16_23 },
                0xD => Binary::Sraw { r: hi, imm: i16_23 },
                0xF => Binary::AddPages { r: hi, imm: i16_23 },
                _ => return None,
            },
            0x52 => Binary::Chri { r: hi, imm: i16_23 },
            0x54 => Binary::Lhri { r: hi, imm: i16_23 },
            0x58 => Binary::Nhri { r: hi, imm: i16_23 },
            0x59 => Binary::Ohri { r: hi, imm: i16_23 },
            0x5A => match e {
                0x0 => Binary::Xhri { r: hi, imm: i16_23 },
                0x1 => Binary::Setind { op: op23(), mask: Mask::new(r[1] >> 4) },
                0x2 => Binary::AddWordAt { b: hi, op: op23() },
                0x3 => Binary::AddHalfwordAt { b: hi, op: op23() },
                0x4 => {
                    let s = op23();
                    Binary::AddWordRegister { b: hi, w: s.base, disp: s.disp }
                }
                0x5 => Binary::Scanz { r: bhi, op: op23() },
                0x6 => Binary::Setb04i { high: Imm4::new(r[1] >> 4), op: op23() },
                _ => return None,
            },
            0x60 => Binary::Alhri { r: hi, imm: i16_23 },
            0x61 => Binary::Slhct { r: bhi, op: op23() },
            0x62 => Binary::Clhri { r: hi, imm: i16_23 },
            0x71 => match e {
                0x0 => Binary::Slb { r: bhi, op: op23() },
                0x1 => Binary::Alb { r: bhi, op: op23() },
                0x2 => Binary::Clb { r: bhi, op: op23() },
                _ => return None,
            },
            0x79 => match e {
                0x0 => Binary::Ob { r: bhi, op: op23() },
                0x1 => Binary::Nb { r: bhi, op: op23() },
                0x2 => Binary::Xb { r: bhi, op: op23() },
                0x6 => Binary::MultiplyWordAt { w: hi, op: op23() },
                0x7 => Binary::DivideWordRegister { w1: hi, w2: Reg::new(r[2] >> 4) },
                _ => return None,
            },
            0x72 => Binary::Trim { op: op23(), byte: i8_1 },
            0x74 => Binary::Lb { r: bhi, op: op23() },
            0x75 => Binary::Lmb { r: bhi, n, op: op23() },
            0x76 => Binary::Stb { r: bhi, op: op23() },
            0x77 => Binary::Stmb { r: bhi, n, op: op23() },
            0x80 => match e {
                0x0 => Binary::Ah { r: hi, op: op23() },
                0x1 => Binary::Sh { r: hi, op: op23() },
                0x2 => Binary::Ch { r: hi, op: op23() },
                0x3 => Binary::Oh { r: hi, op: op23() },
                0x4 => Binary::Nh { r: hi, op: op23() },
                0x5 => Binary::Xh { r: hi, op: op23() },
                0x6 => Binary::Lmfc { r: hi, area: op23() },
                0x7 => Binary::Stmfc { r: hi, area: op23() },
                0x8 => Binary::Setca { w: hi, select: Imm4::new(r[2] >> 4) },
                0x9 => Binary::Lca { w: hi, select: Imm4::new(r[2] >> 4) },
                0xA => Binary::Lccb { r: bhi, op: op23() },
                _ => return None,
            },
            0x84 => Binary::Lh { r: hi, op: op23() },
            0x85 => Binary::Lmh { r: hi, n, op: op23() },
            0x86 => Binary::Sth { r: hi, op: op23() },
            0x87 => Binary::Stmh { r: hi, n, op: op23() },
            0x88 => Binary::Lw3 { w: hi, op: op23() },
            0x89 => Binary::Stw3 { w: hi, op: op23() },
            0x90 => Binary::Alh { r: hi, op: op23() },
            0x91 => match e {
                0x0 => Binary::Slh { r: hi, op: op23() },
                0x2 => Binary::Nw { w: hi, op: op23() },
                0x3 => Binary::Ow { w: hi, op: op23() },
                0x4 => Binary::Xw { w: hi, op: op23() },
                0x5 => Binary::Lhw { w: hi, op: op23() },
                0x6 => Binary::Mw { w: hi, op: op23() },
                0x7 => Binary::DivideWord { w: hi, op: op23() },
                0x8 => Binary::Lw { w: hi, op: op23() },
                0x9 => Binary::Stw { w: hi, op: op23() },
                0xA => Binary::Cw { w: hi, op: op23() },
                0xB => Binary::Cw2 { w: hi, op: op23() },
                0xC => Binary::Aw { w: hi, op: op23() },
                0xD => Binary::Awn { w: hi, op: op23() },
                0xE => Binary::Sw { w: hi, op: op23() },
                0xF => Binary::Swn { w: hi, op: op23() },
                _ => return None,
            },
            0x92 => Binary::Clh { r: hi, op: op23() },
            0x7D => Binary::Csh { r1: hi, r3: lo, op: op23() },
            0x94 => Binary::L { b: hi, op: op23() },
            0x95 => Binary::Lm { b: hi, n, op: op23() },
            0x96 => Binary::St { b: hi, op: op23() },
            0x97 => Binary::Stm { b: hi, n, op: op23() },
            0x98 => Binary::Nbi { op: op23(), imm: i8_1 },
            0x99 => Binary::Obi { op: op23(), imm: i8_1 },
            0x9A => Binary::Xbi { op: op23(), imm: i8_1 },
            0x9B => Binary::Mvbi { op: op23(), imm: i8_1 },
            0x9C => Binary::Clbi { op: op23(), imm: i8_1 },
            0x9D => Binary::Tmbi { op: op23(), imm: i8_1 },
            0xA0 => Binary::Ahi { op: op23(), imm: i16_45 },
            0xA1 => match (r[1] >> 4, e) {
                (0, 0x0) => Binary::Mvwi { op: op23(), imm: i16_45 },
                (0, 0x1) => Binary::Awis { op: op23(), imm: i16_45 },
                (0, 0x2) => Binary::Cwis { op: op23(), imm: i16_45 },
                (_, 0xF) => Binary::Lwi32 { w: hi, imm: Imm32::new(u32::from_be_bytes([r[2], r[3], r[4], r[5]])) },
                (_, 0xD) => Binary::Ixw { b: hi, op: op23(), imm: i16_45 },
                (0, 0x3) => Binary::Mvz { op1: op23(), op2: op45() },
                (_, 0x5) => Binary::Mvcatr { r: bhi, op1: op23(), op2: op45() },
                (0, 0x4) => Binary::Cnt { op1: op23(), op2: op45() },
                (0, 0x6) => Binary::Cptr { op1: op23(), op2: op45() },
                _ => return None,
            },
            0xA2 => Binary::Chi { op: op23(), imm: i16_45 },
            0xAB => Binary::Mvhi { op: op23(), imm: i16_45 },
            0xAC => Binary::Mvbip { op: op23(), fill: Imm8::new(r[4]), len: Length::new(r[1]) },
            0xB0 => Binary::Alhi { op: op23(), imm: i16_45 },
            0xB2 => Binary::Clhi { op: op23(), imm: i16_45 },
            0xBE => match e {
                0x8 => Binary::Ssca { op1: op23(), op2: op45(), controls: hi },
                0x9 => Binary::CompareAndSwapByte { r1: ByteReg::new(r[2] >> 4), r3: ByteReg::new(r[2] & 15), op: op45() },
                0xA => Binary::CompareAndSwapHalfword { r1: Reg::new(r[2] >> 4), r3: Reg::new(r[2] & 15), op: op45() },
                0xB => Binary::CompareAndSwapWord { w1: Reg::new(r[2] >> 4), w3: Reg::new(r[2] & 15), op: op45() },
                0xC => Binary::CompareAndSwapDoubleword { b1: Reg::new(r[2] >> 4), b3: Reg::new(r[2] & 15), op: op45() },
                _ => return None,
            },
            0xDC => Binary::Mhs { op1: op23(), op2: op45() },
            0xDD => Binary::Dhs { op1: op23(), op2: op45() },
            // EC and ED are extended: byte 1's low nibble selects the signed (0) or the
            // logical (1) form; the high nibble is not part of either
            0xEC => match e {
                0x0 => Binary::Mws { op1: op23(), op2: op45() },
                0x1 => Binary::Mlws { op1: op23(), op2: op45() },
                _ => return None,
            },
            0xED => match e {
                0x0 => Binary::Dws { op1: op23(), op2: op45() },
                0x1 => Binary::Dlws { op1: op23(), op2: op45() },
                _ => return None,
            },
            _ => return None,
        })
    }

    /// The name: this crate's name (the S/38's where SC21-9037-03 gives one), or for the
    /// forms it leaves unnamed the dotted opcode.extender (`51.D`) or the opcode alone (`05`).
    /// The status: the S/38's are documented, the AS/400 additions undocumented.
    pub fn name(self) -> Name {
        use Status::*;
        let (mnemonic, status) = match self {
            Binary::Sll { .. } => ("SLL", Documented),
            Binary::Srl { .. } => ("SRL", Documented),
            Binary::Sla { .. } => ("SLA", Documented),
            Binary::Sra { .. } => ("SRA", Documented),
            Binary::Albr { .. } => ("ALBR", Documented),
            Binary::Slbr { .. } => ("SLBR", Documented),
            Binary::Clbr { .. } => ("CLBR", Documented),
            Binary::Tmbr { .. } => ("TMBR", Documented),
            Binary::Lbr { .. } => ("LBR", Documented),
            Binary::Nbr { .. } => ("NBR", Documented),
            Binary::Obr { .. } => ("OBR", Documented),
            Binary::Xbr { .. } => ("XBR", Documented),
            Binary::Lr { .. } => ("LR", Documented),
            Binary::Clar { .. } => ("CLAR", Documented),
            Binary::Addrw { .. } => ("ADDRW", Undocumented),
            Binary::Ahr { .. } => ("AHR", Documented),
            Binary::Shr { .. } => ("SHR", Documented),
            Binary::Chr { .. } => ("CHR", Documented),
            Binary::Lhr { .. } => ("LHR", Documented),
            Binary::Nhr { .. } => ("NHR", Documented),
            Binary::Ohr { .. } => ("OHR", Documented),
            Binary::Xhr { .. } => ("XHR", Documented),
            Binary::Alhr { .. } => ("ALHR", Documented),
            Binary::Slhr { .. } => ("SLHR", Documented),
            Binary::Clhr { .. } => ("CLHR", Documented),
            Binary::AddWordSigned { .. } => ("05", Undocumented),
            Binary::CompareWordSigned { .. } => ("06", Undocumented),
            Binary::SubtractWordSigned { .. } => ("07", Undocumented),
            Binary::Mwr { .. } => ("MWR", Undocumented),
            Binary::Dwr { .. } => ("DWR", Undocumented),
            Binary::MultiplyWord { .. } => ("27", Undocumented),
            Binary::Owr { .. } => ("OWR", Undocumented),
            Binary::Nwr { .. } => ("NWR", Undocumented),
            Binary::Xwr { .. } => ("XWR", Undocumented),
            Binary::Awr { .. } => ("AWR", Undocumented),
            Binary::Swr { .. } => ("SWR", Undocumented),
            Binary::Cwr { .. } => ("CWR", Undocumented),
            Binary::Csbbh { .. } => ("CSBBH", Undocumented),
            Binary::Sxw { .. } => ("SXW", Undocumented),
            Binary::Csbhb { .. } => ("CSBHB", Undocumented),
            Binary::WordToHalfword { .. } => ("0E.F", Undocumented),
            Binary::Clbri { .. } => ("CLBRI", Documented),
            Binary::Albri { .. } => ("ALBRI", Documented),
            Binary::Lbri { .. } => ("LBRI", Documented),
            Binary::Nbri { .. } => ("NBRI", Documented),
            Binary::Obri { .. } => ("OBRI", Documented),
            Binary::Xbri { .. } => ("XBRI", Documented),
            Binary::Ahri { .. } => ("AHRI", Documented),
            Binary::Chri { .. } => ("CHRI", Documented),
            Binary::Lhri { .. } => ("LHRI", Documented),
            Binary::Nhri { .. } => ("NHRI", Documented),
            Binary::Ohri { .. } => ("OHRI", Documented),
            Binary::Xhri { .. } => ("XHRI", Documented),
            Binary::Alhri { .. } => ("ALHRI", Documented),
            Binary::Clhri { .. } => ("CLHRI", Documented),
            Binary::Twi { .. } => ("TWI", Undocumented),
            Binary::Sllw { .. } => ("SLLW", Undocumented),
            Binary::Srlw { .. } => ("SRLW", Undocumented),
            Binary::Awi { .. } => ("AWI", Undocumented),
            Binary::Cwi { .. } => ("CWI", Undocumented),
            Binary::Lwi { .. } => ("LWI", Undocumented),
            Binary::Nwi { .. } => ("NWI", Undocumented),
            Binary::Cwi2 { .. } => ("CWI2", Undocumented),
            Binary::Lwih { .. } => ("LWIH", Undocumented),
            Binary::Sllwr { .. } => ("SLLWR", Undocumented),
            Binary::Srlwr { .. } => ("SRLWR", Undocumented),
            Binary::Slwr { .. } => ("SLWR", Undocumented),
            Binary::Sraw { .. } => ("51.D", Undocumented),
            Binary::AddPages { .. } => ("51.F", Undocumented),
            Binary::Setind { .. } => ("SETIND", Documented),
            Binary::AddWordAt { .. } => ("5A.2", Undocumented),
            Binary::AddHalfwordAt { .. } => ("5A.3", Undocumented),
            Binary::AddWordRegister { .. } => ("5A.4", Undocumented),
            Binary::Scanz { .. } => ("SCANZ", Undocumented),
            Binary::Setb04i { .. } => ("SETB04I", Undocumented),
            Binary::Slhct { .. } => ("SLHCT", Documented),
            Binary::Lb { .. } => ("LB", Documented),
            Binary::Lmb { .. } => ("LMB", Documented),
            Binary::Stb { .. } => ("STB", Documented),
            Binary::Stmb { .. } => ("STMB", Documented),
            Binary::Lh { .. } => ("LH", Documented),
            Binary::Lmh { .. } => ("LMH", Documented),
            Binary::Sth { .. } => ("STH", Documented),
            Binary::Stmh { .. } => ("STMH", Documented),
            Binary::Lw3 { .. } => ("LW3", Undocumented),
            Binary::Stw3 { .. } => ("STW3", Undocumented),
            Binary::L { .. } => ("L", Documented),
            Binary::Lm { .. } => ("LM", Documented),
            Binary::St { .. } => ("ST", Documented),
            Binary::Stm { .. } => ("STM", Documented),
            Binary::Alh { .. } => ("ALH", Documented),
            Binary::Clh { .. } => ("CLH", Documented),
            Binary::Slb { .. } => ("SLB", Documented),
            Binary::Alb { .. } => ("ALB", Documented),
            Binary::Clb { .. } => ("CLB", Documented),
            Binary::Ob { .. } => ("OB", Documented),
            Binary::Nb { .. } => ("NB", Documented),
            Binary::Xb { .. } => ("XB", Documented),
            Binary::Ah { .. } => ("AH", Documented),
            Binary::Sh { .. } => ("SH", Documented),
            Binary::Ch { .. } => ("CH", Documented),
            Binary::Oh { .. } => ("OH", Documented),
            Binary::Nh { .. } => ("NH", Documented),
            Binary::Xh { .. } => ("XH", Documented),
            Binary::Lmfc { .. } => ("LMFC", Undocumented),
            Binary::Stmfc { .. } => ("STMFC", Undocumented),
            Binary::Setca { .. } => ("SETCA", Undocumented),
            Binary::Lca { .. } => ("LCA", Undocumented),
            Binary::Lccb { .. } => ("LCCB", Undocumented),
            Binary::Slh { .. } => ("SLH", Documented),
            Binary::Nw { .. } => ("NW", Undocumented),
            Binary::Ow { .. } => ("OW", Undocumented),
            Binary::Xw { .. } => ("XW", Undocumented),
            Binary::Lhw { .. } => ("LHW", Undocumented),
            Binary::Mw { .. } => ("MW", Undocumented),
            Binary::DivideWord { .. } => ("91.7", Undocumented),
            Binary::Lw { .. } => ("LW", Undocumented),
            Binary::Stw { .. } => ("STW", Undocumented),
            Binary::Cw { .. } => ("CW", Undocumented),
            Binary::Cw2 { .. } => ("CW2", Undocumented),
            Binary::Aw { .. } => ("AW", Undocumented),
            Binary::Awn { .. } => ("AWN", Undocumented),
            Binary::Sw { .. } => ("SW", Undocumented),
            Binary::Swn { .. } => ("SWN", Undocumented),
            Binary::Trim { .. } => ("TRIM", Documented),
            Binary::Nbi { .. } => ("NBI", Documented),
            Binary::Obi { .. } => ("OBI", Documented),
            Binary::Xbi { .. } => ("XBI", Documented),
            Binary::Mvbi { .. } => ("MVBI", Documented),
            Binary::Clbi { .. } => ("CLBI", Documented),
            Binary::Tmbi { .. } => ("TMBI", Documented),
            Binary::Ahi { .. } => ("AHI", Documented),
            Binary::Chi { .. } => ("CHI", Documented),
            Binary::Mvhi { .. } => ("MVHI", Documented),
            Binary::Mvbip { .. } => ("MVBIP", Documented),
            Binary::Alhi { .. } => ("ALHI", Documented),
            Binary::Clhi { .. } => ("CLHI", Documented),
            Binary::Mvwi { .. } => ("MVWI", Undocumented),
            Binary::Awis { .. } => ("AWIS", Undocumented),
            Binary::Cwis { .. } => ("CWIS", Undocumented),
            Binary::Mvz { .. } => ("MVZ", Undocumented),
            Binary::Cnt { .. } => ("CNT", Undocumented),
            Binary::Mvcatr { .. } => ("MVCATR", Undocumented),
            Binary::Cptr { .. } => ("CPTR", Undocumented),
            Binary::Ixw { .. } => ("IXW", Undocumented),
            Binary::Lwi32 { .. } => ("LWI32", Undocumented),
            Binary::Mhs { .. } => ("MHS", Documented),
            Binary::Dhs { .. } => ("DHS", Documented),
            Binary::Mws { .. } => ("MWS", Documented),
            Binary::Dws { .. } => ("DWS", Documented),
            Binary::Mlws { .. } => ("MLWS", Undocumented),
            Binary::Dlws { .. } => ("DLWS", Undocumented),
            Binary::Ssca { .. } => ("SSCA", Documented),
            Binary::Csh { .. } => ("CSH", Documented),
            Binary::CompareAndSwapByte { .. } => ("BE.9", Undocumented),
            Binary::CompareAndSwapHalfword { .. } => ("BE.A", Undocumented),
            Binary::CompareAndSwapWord { .. } => ("BE.B", Undocumented),
            Binary::CompareAndSwapDoubleword { .. } => ("BE.C", Undocumented),
            Binary::MultiplyWordAt { .. } => ("79.6", Undocumented),
            Binary::DivideWordRegister { .. } => ("79.7", Undocumented),
        };
        Name { mnemonic, status }
    }

    /// The operands as text, in the named style; the forms 0E, 26, 33-35, 51, 5A e1, 71, 80, 88,
    /// 89, 91 and A1 have their own shapes (the named listing test below shows each).
    pub fn operands(self) -> String {
        use Binary::*;
        match self {
            Sll { r, count } | Srl { r, count } | Sla { r, count } | Sra { r, count } => format!("R{r},{count}"),
            Albr { r1, r2 } | Slbr { r1, r2 } | Clbr { r1, r2 } | Tmbr { r1, r2 } | Lbr { r1, r2 } | Nbr { r1, r2 } | Obr { r1, r2 } | Xbr { r1, r2 } => {
                format!("{r1},{r2}")
            }
            Lr { b1, b2 } | Clar { b1, b2 } => format!("B{b1},B{b2}"),
            Addrw { b, w } => format!("B{b},W{w}"),
            Ahr { r1, r2 }
            | Shr { r1, r2 }
            | Chr { r1, r2 }
            | Lhr { r1, r2 }
            | Nhr { r1, r2 }
            | Ohr { r1, r2 }
            | Xhr { r1, r2 }
            | Alhr { r1, r2 }
            | Slhr { r1, r2 }
            | Clhr { r1, r2 } => format!("R{r1},R{r2}"),
            AddWordSigned { w1, w2 }
            | CompareWordSigned { w1, w2 }
            | SubtractWordSigned { w1, w2 }
            | Mwr { w1, w2 }
            | Dwr { w1, w2 }
            | MultiplyWord { w1, w2 }
            | Owr { w1, w2 }
            | Nwr { w1, w2 }
            | Xwr { w1, w2 }
            | Awr { w1, w2 }
            | Swr { w1, w2 }
            | Cwr { w1, w2 } => format!("W{w1},W{w2}"),
            Csbbh { r } | Sxw { r } | Csbhb { r } | WordToHalfword { r } => format!("{r}"),
            Clbri { r, imm } | Albri { r, imm } | Lbri { r, imm } | Nbri { r, imm } | Obri { r, imm } | Xbri { r, imm } => {
                format!("{r},{imm}")
            }
            Ahri { r, imm }
            | Chri { r, imm }
            | Lhri { r, imm }
            | Nhri { r, imm }
            | Ohri { r, imm }
            | Xhri { r, imm }
            | Alhri { r, imm }
            | Clhri { r, imm } => format!("R{r},{imm}"),
            Twi { r, imm }
            | Sllw { r, imm }
            | Srlw { r, imm }
            | Awi { r, imm }
            | Cwi { r, imm }
            | Lwi { r, imm }
            | Nwi { r, imm }
            | Cwi2 { r, imm }
            | Lwih { r, imm }
            | Sllwr { r, imm }
            | Srlwr { r, imm }
            | Slwr { r, imm }
            | Sraw { r, imm }
            | AddPages { r, imm } => format!("W{r},{imm}"),
            Setind { op, mask } => format!("{op},{mask}"),
            Setb04i { high, op } => format!("{high},{op}"),
            AddWordAt { b, op } | AddHalfwordAt { b, op } => format!("B{b},{op}"),
            AddWordRegister { b, w, disp } => format!("B{b},W{w},{disp}"),
            Scanz { r, op } | Slhct { r, op } | Lb { r, op } | Stb { r, op } => format!("{r},{op}"),
            Lmb { r, n, op } | Stmb { r, n, op } => format!("{r},{n},{op}"),
            Lh { r, op } | Sth { r, op } | Alh { r, op } | Clh { r, op } => format!("R{r},{op}"),
            Lmh { r, n, op } | Stmh { r, n, op } => format!("R{r},{n},{op}"),
            Lw3 { w, op } | Stw3 { w, op } => format!("{w},{op}"),
            L { b, op } | St { b, op } => format!("B{b},{op}"),
            Lm { b, n, op } | Stm { b, n, op } => format!("B{b},{n},{op}"),
            Slb { r, op } | Alb { r, op } | Clb { r, op } | Ob { r, op } | Nb { r, op } | Xb { r, op } | Lccb { r, op } => {
                format!("{:X},{op}", r.number())
            }
            Ah { r, op } | Sh { r, op } | Ch { r, op } | Oh { r, op } | Nh { r, op } | Xh { r, op } | Slh { r, op } => {
                format!("{r},{op}")
            }
            Lmfc { r, area } | Stmfc { r, area } => format!("{r},{area}"),
            Setca { w, select } | Lca { w, select } => format!("W{w},{select}"),
            Nw { w, op }
            | Ow { w, op }
            | Xw { w, op }
            | Lhw { w, op }
            | Mw { w, op }
            | DivideWord { w, op }
            | Lw { w, op }
            | Stw { w, op }
            | Cw { w, op }
            | Cw2 { w, op }
            | Aw { w, op }
            | Awn { w, op }
            | Sw { w, op }
            | Swn { w, op } => format!("W{w},{op}"),
            Trim { op, byte } => format!("{op},{byte}"),
            Nbi { op, imm } | Obi { op, imm } | Xbi { op, imm } | Mvbi { op, imm } | Clbi { op, imm } | Tmbi { op, imm } => {
                format!("{op},{imm}")
            }
            Ahi { op, imm }
            | Chi { op, imm }
            | Mvhi { op, imm }
            | Alhi { op, imm }
            | Clhi { op, imm }
            | Mvwi { op, imm }
            | Awis { op, imm }
            | Cwis { op, imm } => format!("{op},{imm}"),
            Mvbip { op, fill, len } => format!("{op},{fill},{len}"),
            Mvz { op1, op2 } => format!("{op1},{:04X}", op2.bits()),
            Cnt { op1, op2 } | Cptr { op1, op2 } | Mhs { op1, op2 } | Dhs { op1, op2 } | Mws { op1, op2 } | Dws { op1, op2 } | Mlws { op1, op2 } | Dlws { op1, op2 } => {
                format!("{op1},{op2}")
            }
            Mvcatr { r, op1, op2 } => format!("{op1},{op2},{r}"),
            Ixw { b, op, imm } => format!("B{b},{op},{imm}"),
            Lwi32 { w, imm } => format!("W{w},{imm}"),
            Ssca { op1, op2, controls } => format!("{op1},{op2},x{controls}"),
            CompareAndSwapByte { r1, r3, op } => format!("{r1},{r3},{op}"),
            CompareAndSwapHalfword { r1, r3, op } | Csh { r1, r3, op } => format!("R{r1},R{r3},{op}"),
            CompareAndSwapWord { w1, w3, op } => format!("W{w1},W{w3},{op}"),
            CompareAndSwapDoubleword { b1, b3, op } => format!("B{b1},B{b3},{op}"),
            MultiplyWordAt { w, op } => format!("W{w},{op}"),
            DivideWordRegister { w1, w2 } => format!("W{w1},W{w2}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, ilen};
    use crate::disasm::{text, Style};

    /// Whether opcode `op` with second byte `second` is one of the family's forms.
    fn ours(op: u8, second: u8) -> bool {
        let (r, e) = (second >> 4, second & 15);
        match op {
            0x01..=0x07 | 0x10..=0x1A | 0x1D | 0x20..=0x24 | 0x26..=0x2A | 0x2C | 0x2D | 0x30..=0x35 => true,
            0x42..=0x44 | 0x48..=0x4A | 0x50 | 0x52 | 0x54 | 0x58 | 0x59 | 0x60..=0x62 | 0x72 | 0x74..=0x77 | 0x7D => true,
            0x84..=0x89 | 0x90 | 0x92 | 0x94..=0x9D | 0xA0 | 0xA2 | 0xAB | 0xAC | 0xB0 | 0xB2 | 0xDC | 0xDD => true,
            0xEC | 0xED => e <= 0x1,
            0x0E => e >= 0xC,
            0x51 => e != 0x0 && e != 0xE,
            0x5A => e <= 0x6,
            0x71 => e <= 0x2,
            0x79 => e <= 0x2 || e == 0x6 || e == 0x7,
            0x80 => e <= 0xA,
            0x91 => e != 0x1,
            0xA1 => matches!((r, e), (0, 0..=4) | (0, 6) | (_, 5) | (_, 0xD) | (_, 0xF)),
            0xBE => (0x8..=0xC).contains(&e),
            _ => false,
        }
    }

    /// Every binary form decodes to the family, `Insn::name` names it by the family's mnemonic,
    /// and it prints; no other form decodes to it.
    #[test]
    fn the_binary_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0xA5u8, 0xF3].into_iter().chain(0..16).chain((0..16).map(|e| 0x10 | e)).collect();
        let mut seen = 0;
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Binary::decode(&i) {
                    Some(x) => {
                        seen += 1;
                        assert!(ours(op, second), "{op:02X} {second:02X} is not a binary form");
                        assert_eq!(x.name().mnemonic, i.name().unwrap().mnemonic, "{op:02X} {second:02X}");
                        assert!(!x.name().mnemonic.is_empty());
                        assert!(!x.operands().is_empty(), "{op:02X} {second:02X}");
                    }
                    None => assert!(!ours(op, second), "{op:02X} {second:02X} did not decode"),
                }
            }
        }
        assert!(seen > 2000, "{seen}");
    }

    #[test]
    fn operands_are_the_bytes_the_formats_give() {
        let d = |b: &[u8]| Binary::decode(&decode(b, 0).unwrap());
        assert_eq!(d(&[0x01, 0x53]), Some(Binary::Sll { r: Reg::new(5), count: ShiftCount::new(3) }));
        assert_eq!(d(&[0x43, 0xF0, 0xFF, 0x00]), Some(Binary::Albri { r: ByteReg::new(0xF), imm: Imm8::new(0xFF) }));
        assert_eq!(d(&[0x51, 0xF8, 0xED, 0x97]), Some(Binary::Cwi2 { r: Reg::new(0xF), imm: Imm16::new(0xED97) }));
        assert_eq!(d(&[0x5A, 0x06, 0xD0, 0x00]), Some(Binary::Setb04i { high: Imm4::new(0), op: Storage::from_bytes(0xD0, 0x00) }));
        assert_eq!(d(&[0x5A, 0x31, 0x20, 0x40]), Some(Binary::Setind { op: Storage::from_bytes(0x20, 0x40), mask: Mask::new(3) }));
        assert_eq!(
            d(&[0x5A, 0x84, 0x50, 0x00]),
            Some(Binary::AddWordRegister { b: Reg::new(8), w: Reg::new(5), disp: Disp::new(0) })
        );
        assert_eq!(d(&[0x75, 0x53, 0x20, 0x10]), Some(Binary::Lmb { r: ByteReg::new(5), n: RegCount::new(3), op: Storage::from_bytes(0x20, 0x10) }));
        assert_eq!(d(&[0x80, 0xD8, 0x40, 0x00]), Some(Binary::Setca { w: Reg::new(0xD), select: Imm4::new(4) }));
        assert_eq!(d(&[0x80, 0x1A, 0x00, 0x00]), Some(Binary::Lccb { r: ByteReg::new(1), op: Storage::from_bytes(0, 0) }));
        assert_eq!(d(&[0x72, 0x40, 0x20, 0x10]), Some(Binary::Trim { op: Storage::from_bytes(0x20, 0x10), byte: Imm8::new(0x40) }));
        assert_eq!(
            d(&[0xA1, 0x5F, 0x12, 0x34, 0x56, 0x78]),
            Some(Binary::Lwi32 { w: Reg::new(5), imm: Imm32::new(0x1234_5678) })
        );
        assert_eq!(
            d(&[0xA1, 0xF5, 0xD0, 0x00, 0xE0, 0x00]),
            Some(Binary::Mvcatr { r: ByteReg::new(0xF), op1: Storage::from_bytes(0xD0, 0), op2: Storage::from_bytes(0xE0, 0) })
        );
        assert_eq!(
            d(&[0xAC, 0x0F, 0x50, 0x00, 0x40, 0x00]),
            Some(Binary::Mvbip { op: Storage::from_bytes(0x50, 0), fill: Imm8::new(0x40), len: Length::new(0x0F) })
        );
        assert_eq!(
            d(&[0xBE, 0xF8, 0x20, 0x19, 0x87, 0x34]),
            Some(Binary::Ssca { op1: Storage::from_bytes(0x20, 0x19), op2: Storage::from_bytes(0x87, 0x34), controls: Reg::new(0xF) })
        );
        assert_eq!(d(&[0x0E, 0x14]), None, "0E e4 CPLFR is a float form");
        assert_eq!(d(&[0x51, 0x10, 0, 0]), None, "51 e0 has no body");
        assert_eq!(d(&[0x91, 0x51, 0x20, 0x0C]), None, "91 e1 has no body");
        assert_eq!(d(&[0xA1, 0x13, 0, 0, 0, 0]), None, "A1 13 has no body");
        assert_eq!(
            d(&[0xBE, 0x09, 0xC0, 0x00, 0x20, 0x08]),
            Some(Binary::CompareAndSwapByte { r1: ByteReg::new(0xC), r3: ByteReg::new(0), op: Storage::from_bytes(0x20, 0x08) })
        );
        assert_eq!(
            d(&[0xBE, 0x0C, 0xCB, 0x00, 0x20, 0x08]),
            Some(Binary::CompareAndSwapDoubleword { b1: Reg::new(0xC), b3: Reg::new(0xB), op: Storage::from_bytes(0x20, 0x08) })
        );
        assert_eq!(d(&[0xBE, 0x0C, 0xCB, 0x00, 0x20, 0x08]).unwrap().operands(), "BC,BB,008(B2)");
        assert_eq!(d(&[0xBE, 0x0E, 0x20, 0x00, 0x30, 0x00]), None, "BE eE is a character form");
        assert_eq!(d(&[0x79, 0x50, 0x20, 0x10]), Some(Binary::Ob { r: ByteReg::new(5), op: Storage::from_bytes(0x20, 0x10) }));
        assert_eq!(d(&[0x79, 0x56, 0x20, 0x10]), Some(Binary::MultiplyWordAt { w: Reg::new(5), op: Storage::from_bytes(0x20, 0x10) }));
        assert_eq!(d(&[0x79, 0x57, 0x20, 0x00]), Some(Binary::DivideWordRegister { w1: Reg::new(5), w2: Reg::new(2) }));
        assert_eq!(d(&[0x79, 0x53, 0x20, 0x10]), None, "79 e3 has no body");
        assert_eq!(d(&[0x7D, 0x56, 0x33, 0x30]), Some(Binary::Csh { r1: Reg::new(5), r3: Reg::new(6), op: Storage::from_bytes(0x33, 0x30) }));
        assert_eq!(d(&[0x7D, 0x56, 0x33, 0x30]).unwrap().operands(), "R5,R6,330(B3)");
    }

    /// The named listing's text for the forms with their own shapes.
    #[test]
    fn the_named_listing_prints_the_special_forms() {
        let cases = [
            ("0EFD", "SXW     F"),
            ("51F8ED97", "CWI2    WF,ED97"),
            ("51290100", "LWIH    W2,0100"),
            ("5106FE00", "LWI     W0,FE00"),
            ("51410380", "TWI     W4,0380"),
            ("515AF000", "SLLWR   W5,F000"),
            ("51ECE000", "SLWR    WE,E000"),
            ("5A312040", "SETIND  040(B2),m3"),
            ("71512030", "ALB     5,030(B2)"),
            ("79502010", "OB      5,010(B2)"),
            ("79512010", "NB      5,010(B2)"),
            ("79522010", "XB      5,010(B2)"),
            ("80322040", "CH      3,040(B2)"),
            ("80062040", "LMFC    0,040(B2)"),
            ("80072040", "STMFC   0,040(B2)"),
            ("88522003", "LW3     5,003(B2)"),
            ("89522003", "STW3    5,003(B2)"),
            ("9150200C", "SLH     5,00C(B2)"),
            ("9158200C", "LW      W5,00C(B2)"),
            ("915F200C", "SWN     W5,00C(B2)"),
            ("9155200C", "LHW     W5,00C(B2)"),
            ("A1002010FFFF", "MVWI    010(B2),FFFF"),
            ("A1022010FFFF", "CWIS    010(B2),FFFF"),
            ("A13D20100008", "IXW     B3,010(B2),0008"),
            ("A15F12345678", "LWI32   W5,12345678"),
            ("A103A000B000", "MVZ     000(BA),B000"),
            ("2649", "ADDRW   B4,W9"),
            ("337F", "AWR     W7,WF"),
            ("3412", "SWR     W1,W2"),
            ("352E", "CWR     W2,WE"),
            ("72402010", "TRIM    010(B2),40"),
            ("98FE2010", "NBI     010(B2),FE"),
            ("A0002010FFEA", "AHI     010(B2),FFEA"),
            ("AB0020106000", "MVHI    010(B2),6000"),
            ("AC0F50004000", "MVBIP   000(B5),40,L0F"),
            ("BEF820198734", "SSCA    019(B2),734(B8),xF"),
        ];
        for (hex, want) in cases {
            let b: Vec<u8> = (0..hex.len() / 2).map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap()).collect();
            let i = decode(&b, 0x1000).unwrap();
            assert!(Binary::decode(&i).is_some(), "{hex}");
            assert_eq!(text(&i, Style::Named), want, "{hex}");
        }
    }

    /// `EC` and `ED` are extended by byte 1's low nibble: 0 is the signed form (MWS, DWS), 1
    /// the logical form (MLWS, DLWS), every other extender no form; the high nibble does not
    /// take part.
    #[test]
    fn ec_and_ed_are_selected_by_the_low_nibble_of_byte_1() {
        let d = |b: &[u8]| Binary::decode(&decode(b, 0).unwrap());
        let (o1, o2) = (Storage::from_bytes(0x30, 0x88), Storage::from_bytes(0x30, 0x90));
        for hi in [0x00u8, 0x10, 0xF0] {
            assert_eq!(d(&[0xEC, hi, 0x30, 0x88, 0x30, 0x90]), Some(Binary::Mws { op1: o1, op2: o2 }), "EC {hi:02X}");
            assert_eq!(d(&[0xEC, hi | 1, 0x30, 0x88, 0x30, 0x90]), Some(Binary::Mlws { op1: o1, op2: o2 }), "EC {:02X}", hi | 1);
            assert_eq!(d(&[0xED, hi, 0x30, 0x88, 0x30, 0x90]), Some(Binary::Dws { op1: o1, op2: o2 }), "ED {hi:02X}");
            assert_eq!(d(&[0xED, hi | 1, 0x30, 0x88, 0x30, 0x90]), Some(Binary::Dlws { op1: o1, op2: o2 }), "ED {:02X}", hi | 1);
            for e in 2..16u8 {
                for op in [0xECu8, 0xED] {
                    let b = [op, hi | e, 0x30, 0x88, 0x30, 0x90];
                    assert_eq!(d(&b), None, "{op:02X} {:02X}", hi | e);
                    assert_eq!(decode(&b, 0).unwrap().name(), None, "{op:02X} {:02X} is unnamed", hi | e);
                }
            }
        }
    }

    /// The long forms decode and print with their two storage operands, beside the signed forms.
    #[test]
    fn the_long_forms_decode_and_print() {
        let cases = [
            ("EC0132B032B8", "MLWS    2B0(B3),2B8(B3)", Status::Undocumented),
            ("EC0130883090", "MLWS    088(B3),090(B3)", Status::Undocumented),
            ("EC0132483250", "MLWS    248(B3),250(B3)", Status::Undocumented),
            ("EC013CE83120", "MLWS    CE8(B3),120(B3)", Status::Undocumented),
            ("ED0130B001CC", "DLWS    0B0(B3),1CC(B0)", Status::Undocumented),
            ("ED0130980270", "DLWS    098(B3),270(B0)", Status::Undocumented),
            ("ED013098026C", "DLWS    098(B3),26C(B0)", Status::Undocumented),
            ("ED01309830A0", "DLWS    098(B3),0A0(B3)", Status::Undocumented),
            ("ED0133F033F8", "DLWS    3F0(B3),3F8(B3)", Status::Undocumented),
            // the neighbouring signed forms, unchanged
            ("EC0032D432DC", "MWS     2D4(B3),2DC(B3)", Status::Documented),
            ("ED0032A83138", "DWS     2A8(B3),138(B3)", Status::Documented),
        ];
        for (hex, want, status) in cases {
            let b: Vec<u8> = (0..hex.len() / 2).map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap()).collect();
            let i = decode(&b, 0x1000).unwrap();
            assert_eq!(text(&i, Style::Named), want, "{hex}");
            assert_eq!(i.name().unwrap().status, status, "{hex}");
        }
    }
}
