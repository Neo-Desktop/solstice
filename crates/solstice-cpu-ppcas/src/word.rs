//! The instruction word and its fields.
//!
//! Every PowerPC AS instruction is one 32-bit word.  The fields are named as the architecture
//! names them: `RT`, `RA`, `RB`, `D`, `DS`, `XO`, and so on.  Bit positions in the documentation
//! are IBM's, with bit 0 the most significant bit of the word; the accessors below turn those
//! into shifts on a little-endian `u32`.
//!
//! [`Word`] is a plain newtype so the interpreter can pass it by value and read fields
//! with named accessors instead of hand-written masks.  Every accessor is `const` and
//! inlined; the decoder pays nothing for the names.

/// One instruction word.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Word(pub u32);

impl Word {
    /// The raw bits.
    #[inline(always)]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// `OPCD`, bits 0:5 -- the primary opcode.
    #[inline(always)]
    pub const fn opcd(self) -> u32 {
        self.0 >> 26
    }

    /// `RT` / `RS` / `FRT` / `FRS` / `BO` / `TO`, bits 6:10, as a register index.
    #[inline(always)]
    pub const fn rt(self) -> usize {
        ((self.0 >> 21) & 31) as usize
    }

    /// `RA` / `FRA` / `BI`, bits 11:15, as a register index.
    #[inline(always)]
    pub const fn ra(self) -> usize {
        ((self.0 >> 16) & 31) as usize
    }

    /// `RB` / `FRB` / `NB` / `SH`, bits 16:20, as a register index.
    #[inline(always)]
    pub const fn rb(self) -> usize {
        ((self.0 >> 11) & 31) as usize
    }

    /// `FRC`, bits 21:25 (A-form floating point).
    #[inline(always)]
    pub const fn frc(self) -> usize {
        ((self.0 >> 6) & 31) as usize
    }

    /// `BO`, bits 6:10 (branch conditional).
    #[inline(always)]
    pub const fn bo(self) -> u32 {
        (self.0 >> 21) & 31
    }

    /// `BI`, bits 11:15 (branch conditional): the CR bit tested.
    #[inline(always)]
    pub const fn bi(self) -> u32 {
        (self.0 >> 16) & 31
    }

    /// `TO`, bits 6:10 (trap instructions).
    #[inline(always)]
    pub const fn to(self) -> u32 {
        (self.0 >> 21) & 31
    }

    /// `BH`, bits 19:20 (`bclr` / `bcctr`): the branch-target hint.
    #[inline(always)]
    pub const fn bh(self) -> u32 {
        (self.0 >> 11) & 3
    }

    /// `SR`, bits 12:15: the segment register of `mtsr` / `mfsr`.
    #[inline(always)]
    pub const fn sr(self) -> u32 {
        (self.0 >> 16) & 0xF
    }

    /// `BF`, bits 6:8: the CR field a compare writes.
    #[inline(always)]
    pub const fn bf(self) -> usize {
        ((self.0 >> 23) & 7) as usize
    }

    /// `BFA`, bits 11:13: the CR field `mcrf` reads.
    #[inline(always)]
    pub const fn bfa(self) -> usize {
        ((self.0 >> 18) & 7) as usize
    }

    /// `L`, bit 10: the 64-bit / 32-bit selector of the compare instructions.
    #[inline(always)]
    pub const fn l(self) -> bool {
        (self.0 >> 21) & 1 != 0
    }

    /// `L`, bit 15: the `mtmsrd` partial-write selector.
    #[inline(always)]
    pub const fn l15(self) -> bool {
        (self.0 >> 16) & 1 != 0
    }

    /// `XO`, bits 21:30: the ten-bit extended opcode of the X, XL, XFX and XFL forms.
    #[inline(always)]
    pub const fn xo(self) -> u32 {
        (self.0 >> 1) & 0x3FF
    }

    /// Bits 25:30: the six-bit extended opcode of the TX form (`txer`).
    #[inline(always)]
    pub const fn xo6(self) -> u32 {
        (self.0 >> 1) & 0x3F
    }

    /// `XO`, bits 26:30: the five-bit extended opcode of the A form.
    #[inline(always)]
    pub const fn xo5(self) -> u32 {
        (self.0 >> 1) & 0x1F
    }

    /// `XO2`, bits 11:20: the second extended-opcode field of `settag`.
    #[inline(always)]
    pub const fn xo2(self) -> u32 {
        (self.0 >> 11) & 0x3FF
    }

    /// `OE`, bit 21: the overflow-enable of the XO form.
    #[inline(always)]
    pub const fn oe(self) -> bool {
        (self.0 >> 10) & 1 != 0
    }

    /// `Rc`, bit 31: the record bit.
    #[inline(always)]
    pub const fn rc(self) -> bool {
        self.0 & 1 != 0
    }

    /// `AA`, bit 30: absolute branch target.
    #[inline(always)]
    pub const fn aa(self) -> bool {
        self.0 & 2 != 0
    }

    /// `LK`, bit 31: link.
    #[inline(always)]
    pub const fn lk(self) -> bool {
        self.0 & 1 != 0
    }

    /// `D` / `SI`, bits 16:31, sign-extended to 64 bits.
    #[inline(always)]
    pub const fn d(self) -> u64 {
        (self.0 as u16 as i16) as i64 as u64
    }

    /// `UI`, bits 16:31, zero-extended.
    #[inline(always)]
    pub const fn ui(self) -> u64 {
        (self.0 & 0xFFFF) as u64
    }

    /// `DS || 0b00`, bits 16:29 sign-extended (the DS form's doubleword displacement).
    #[inline(always)]
    pub const fn ds(self) -> u64 {
        ((self.0 & 0xFFFC) as u16 as i16) as i64 as u64
    }

    /// `DQ || 0b0000`, bits 16:27 sign-extended (the DQ form's quadword displacement).
    #[inline(always)]
    pub const fn dq(self) -> u64 {
        ((self.0 & 0xFFF0) as u16 as i16) as i64 as u64
    }

    /// The two low bits of a DS-form word, which select the instruction.
    #[inline(always)]
    pub const fn ds_xo(self) -> u32 {
        self.0 & 3
    }

    /// `LI || 0b00`, bits 6:29 sign-extended (the I form's branch displacement).
    #[inline(always)]
    pub const fn li(self) -> u64 {
        sext((self.0 & 0x03FF_FFFC) as u64, 26)
    }

    /// `BD || 0b00`, bits 16:29 sign-extended (the B form's branch displacement).
    #[inline(always)]
    pub const fn bd(self) -> u64 {
        sext((self.0 & 0xFFFC) as u64, 16)
    }

    /// `SH`, bits 16:20: a five-bit shift amount.
    #[inline(always)]
    pub const fn sh5(self) -> u32 {
        (self.0 >> 11) & 31
    }

    /// `sh`, bits 16:20 with the high bit at 30: the six-bit shift of the MD form.
    #[inline(always)]
    pub const fn sh6(self) -> u32 {
        ((self.0 >> 11) & 0x1F) | (((self.0 >> 1) & 1) << 5)
    }

    /// `MB`, bits 21:25 (M form).
    #[inline(always)]
    pub const fn mb5(self) -> u32 {
        (self.0 >> 6) & 31
    }

    /// `ME`, bits 26:30 (M form).
    #[inline(always)]
    pub const fn me5(self) -> u32 {
        (self.0 >> 1) & 31
    }

    /// `mb` / `me`, bits 21:26 with the high bit at 26: the six-bit mask bound of the
    /// MD and MDS forms.
    #[inline(always)]
    pub const fn mb6(self) -> u32 {
        ((self.0 >> 6) & 0x1F) | (((self.0 >> 5) & 1) << 5)
    }

    /// Bits 27:30 of the MD form: which rotate instruction.
    #[inline(always)]
    pub const fn md_xo(self) -> u32 {
        (self.0 >> 2) & 7
    }

    /// Bits 27:30 of the MDS form: which rotate or select instruction.
    #[inline(always)]
    pub const fn mds_xo(self) -> u32 {
        (self.0 >> 1) & 0xF
    }

    /// `spr` / `tbr`, bits 11:20 with the two halves swapped, as the architecture specifies
    /// (`spr[5:9] || spr[0:4]`).
    #[inline(always)]
    pub const fn spr(self) -> u32 {
        ((self.0 >> 16) & 0x1F) | (((self.0 >> 11) & 0x1F) << 5)
    }

    /// `FXM`, bits 12:19: the CR field mask of `mtcrf` / `mfocrf`.
    #[inline(always)]
    pub const fn fxm(self) -> u32 {
        (self.0 >> 12) & 0xFF
    }

    /// Bit 11 of the XFX form: set for the one-field `mfocrf` / `mtocrf` variants.
    #[inline(always)]
    pub const fn single_field(self) -> bool {
        self.0 & 0x0010_0000 != 0
    }

    /// `NB`, bits 16:20: the byte count of the immediate string instructions.
    #[inline(always)]
    pub const fn nb(self) -> u32 {
        (self.0 >> 11) & 31
    }

    /// `XBI`, bits 21:24: the XER bit index of the select and `txer` instructions
    /// (the bit tested is `XER[XBI + 32]`).
    #[inline(always)]
    pub const fn xbi(self) -> u32 {
        (self.0 >> 7) & 0xF
    }

    /// `PT`, bits 28:31: the pointer type of `lq`.
    #[inline(always)]
    pub const fn pt(self) -> u32 {
        self.0 & 0xF
    }

    /// `LEV`, bits 20:26: the level of `sc` / `scv`.
    #[inline(always)]
    pub const fn lev(self) -> u32 {
        (self.0 >> 5) & 0x7F
    }

    /// `FLM`, bits 7:14: the field mask of `mtfsf`.
    #[inline(always)]
    pub const fn flm(self) -> u32 {
        (self.0 >> 17) & 0xFF
    }

    /// Bit 6 of `mtfsf`: write every field.
    #[inline(always)]
    pub const fn flm_all(self) -> bool {
        (self.0 >> 25) & 1 != 0
    }

    /// `U`, bits 16:19: the immediate of `mtfsfi`.
    #[inline(always)]
    pub const fn fpscr_imm(self) -> u32 {
        (self.0 >> 12) & 0xF
    }
}

/// Sign-extend the low `bits` bits of `v` to 64 bits.
#[inline(always)]
pub const fn sext(v: u64, bits: u32) -> u64 {
    let sh = 64 - bits;
    (((v << sh) as i64) >> sh) as u64
}

/// The architecture's `MASK(MB, ME)`: ones from bit `mb` through bit `me` inclusive, IBM
/// numbering (bit 0 is the most significant), wrapping when `mb > me`.
#[inline(always)]
pub const fn mask(mb: u32, me: u32) -> u64 {
    let from_mb = u64::MAX >> mb;
    let to_me = u64::MAX << (63 - me);
    if mb <= me {
        from_mb & to_me
    } else {
        from_mb | to_me
    }
}

/// The 64-bit rotate source of the word-rotate instructions: the low 32 bits of `rs`
/// duplicated into both halves, so a 32-bit rotate is a 64-bit rotate of this value
#[inline(always)]
pub const fn word_pair(rs: u64) -> u64 {
    (rs & 0xFFFF_FFFF) | (rs << 32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_matches_the_isa_definition() {
        assert_eq!(mask(0, 63), u64::MAX);
        assert_eq!(mask(63, 63), 1);
        assert_eq!(mask(0, 0), 1 << 63);
        assert_eq!(mask(60, 3), 0xF000_0000_0000_000F, "wraps when mb > me");
        assert_eq!(mask(31 + 32, 32), 0xFFFF_FFFF_8000_0001, "a wrapped word mask");
    }

    #[test]
    fn fields_come_from_the_documented_bit_positions() {
        // stwu r1,-0x40(r1): opcd 37, RS 1, RA 1, D -0x40
        let w = Word(0x9421_FFC0);
        assert_eq!((w.opcd(), w.rt(), w.ra(), w.d()), (37, 1, 1, (-0x40i64) as u64));
        // rldicl r3,r4,61,3: sh6 = 61 (its high bit at word bit 30), mb6 = 3
        let w = Word((30 << 26) | (4 << 21) | (3 << 16) | (29 << 11) | (3 << 6) | (1 << 1));
        assert_eq!((w.opcd(), w.rt(), w.ra()), (30, 4, 3));
        assert_eq!(w.sh6(), 61);
        assert_eq!(w.mb6(), 3);
        assert_eq!(w.md_xo(), 0);
        // mfspr r0,lr: spr field 8 with its halves swapped in the word
        let w = Word(0x7C08_02A6);
        assert_eq!((w.xo(), w.spr()), (339, 8));
        // settag: primary 31, XO2 32, XO 499
        let w = Word(0x7C01_03E6);
        assert_eq!((w.opcd(), w.xo2(), w.xo()), (31, 32, 499));
    }

    #[test]
    fn sign_extension_widths() {
        assert_eq!(sext(0b11111, 5), u64::MAX);
        assert_eq!(sext(0b01111, 5), 15);
        assert_eq!(Word(0x4800_0000 | 0x03FF_FFFC).li(), (-4i64) as u64);
    }
}
