//! What tags active mode adds to the fixed-point processor: the select instructions, `txer`,
//! `settag`, `cmpla`, `mcrxrt` and the decimal assists.  Mirrors [`crate::exec::tags`].
//!
//! The selects and `txer` test `XER[XBI + 32]`; the assembler writes that bit number (32
//! through 47) as the operand, and so does the text here.  `XBI` above 11 names a reserved XER
//! bit and is illegal.

use super::{Decoded, Form, Operand};
use crate::word::{sext, Word};
use Operand::*;

/// The select instructions (MDS form): `selii`, `selir`, `selri`, `selrr`, each with a record
/// form.
pub fn select(w: Word) -> Decoded {
    let form = (w.bits() & 0x6) >> 1;
    let first = if form & 2 != 0 { Gpr(w.rt() as u8) } else { Signed(sext(w.rt() as u64, 5) as i64) };
    let second = if form & 1 != 0 { Gpr(w.rb() as u8) } else { Signed(sext(w.rb() as u64, 5) as i64) };
    let base = ["selii", "selir", "selri", "selrr"][form as usize];
    Decoded::new(w, Form::MDS, base, &[Gpr(w.ra() as u8), first, second, XerBit(32 + w.xbi() as u8)])
        .rc(w.rc())
        .illegal_if(w.xbi() > 11, "reserved XER bit")
}

/// `txer` (TX form): `TO` other than 0 or 1 is an invalid form.
pub fn trap_on_xer(w: Word) -> Decoded {
    let ui = ((w.bits() >> 11) & 0x3FF) as u64;
    Decoded::new(w, Form::TX, "txer", &[Code(w.to()), Unsigned(ui), XerBit(32 + w.xbi() as u8)])
        .illegal_if(w.to() > 1, "invalid form: TO other than 0 or 1")
        .illegal_if(w.xbi() > 11, "reserved XER bit")
}

/// `settag` (XFX form with `XO2 = 32`).
pub fn set_tag(w: Word) -> Decoded {
    Decoded::new(w, Form::XFX, "settag", &[])
        .illegal_if(w.xo2() != 32 || w.rt() != 0 || w.rc(), "invalid form: XO2 other than 32, or reserved bits set")
}

/// `cmpla`.
pub fn compare_logical_addresses(w: Word) -> Decoded {
    Decoded::new(w, Form::X, "cmpla", &[CrField(w.bf() as u8), Gpr(w.ra() as u8), Gpr(w.rb() as u8)])
}

/// `mcrxrt`.
pub fn move_to_cr_from_xer_tgcc(w: Word) -> Decoded {
    Decoded::new(w, Form::X, "mcrxrt", &[CrField(w.bf() as u8)])
}

/// `dsixes`.
pub fn decimal_sixes(w: Word) -> Decoded {
    Decoded::new(w, Form::X, "dsixes", &[Gpr(w.ra() as u8)])
}

/// `dtcs.`: only the record form exists.
pub fn decimal_test_and_clear_sign(w: Word) -> Decoded {
    Decoded::new(w, Form::X, "dtcs.", &[Gpr(w.ra() as u8), Gpr(w.rt() as u8)])
        .illegal_if(!w.rc(), "invalid form: Rc = 0")
}
