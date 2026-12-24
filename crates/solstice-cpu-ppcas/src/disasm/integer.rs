//! The fixed-point processor: arithmetic, compares, traps, logic, rotates and shifts.  Mirrors
//! [`crate::exec::integer`].

use super::{illegal, Decoded, Form, Operand};
use crate::word::Word;
use Operand::*;

fn gpr(r: usize) -> Operand {
    Gpr(r as u8)
}

fn signed16(w: Word) -> Operand {
    Signed(w.d() as i64)
}

/// The D-form arithmetic, compare and logical instructions and the word rotates (primary
/// opcodes 7 through 15 and 20 through 29).
pub fn dform_integer(w: Word) -> Decoded {
    let (rt, ra) = (gpr(w.rt()), gpr(w.ra()));
    match w.opcd() {
        7 => Decoded::new(w, Form::D, "mulli", &[rt, ra, signed16(w)]),
        8 => Decoded::new(w, Form::D, "subfic", &[rt, ra, signed16(w)]),
        10 => Decoded::new(w, Form::D, "cmpli", &[CrField(w.bf() as u8), Code(w.l() as u32), ra, Unsigned(w.ui())]),
        11 => Decoded::new(w, Form::D, "cmpi", &[CrField(w.bf() as u8), Code(w.l() as u32), ra, signed16(w)]),
        12 => Decoded::new(w, Form::D, "addic", &[rt, ra, signed16(w)]),
        13 => Decoded::new(w, Form::D, "addic.", &[rt, ra, signed16(w)]),
        14 => Decoded::new(w, Form::D, "addi", &[rt, GprOrZero(w.ra() as u8), signed16(w)]),
        15 => Decoded::new(w, Form::D, "addis", &[rt, GprOrZero(w.ra() as u8), signed16(w)]),
        20 | 21 => {
            let base = if w.opcd() == 20 { "rlwimi" } else { "rlwinm" };
            let ops = [ra, rt, Unsigned(w.sh5() as u64), Unsigned(w.mb5() as u64), Unsigned(w.me5() as u64)];
            Decoded::new(w, Form::M, base, &ops).rc(w.rc())
        }
        23 => {
            let ops = [ra, rt, gpr(w.rb()), Unsigned(w.mb5() as u64), Unsigned(w.me5() as u64)];
            Decoded::new(w, Form::M, "rlwnm", &ops).rc(w.rc())
        }
        24 => Decoded::new(w, Form::D, "ori", &[ra, rt, Unsigned(w.ui())]),
        25 => Decoded::new(w, Form::D, "oris", &[ra, rt, Unsigned(w.ui())]),
        26 => Decoded::new(w, Form::D, "xori", &[ra, rt, Unsigned(w.ui())]),
        27 => Decoded::new(w, Form::D, "xoris", &[ra, rt, Unsigned(w.ui())]),
        28 => Decoded::new(w, Form::D, "andi.", &[ra, rt, Unsigned(w.ui())]),
        29 => Decoded::new(w, Form::D, "andis.", &[ra, rt, Unsigned(w.ui())]),
        _ => illegal(w, Form::D, "primary opcodes 9 and 22 are not PowerPC AS instructions"),
    }
}

/// The doubleword rotates of primary opcode 30: the MD form (`rldicl`, `rldicr`, `rldic`,
/// `rldimi`) and the MDS form (`rldcl`, `rldcr`).
pub fn rotate_doubleword(w: Word) -> Decoded {
    let (ra, rs) = (gpr(w.ra()), gpr(w.rt()));
    let mb = Unsigned(w.mb6() as u64);
    if w.mds_xo() == 8 || w.mds_xo() == 9 {
        let base = if w.mds_xo() == 8 { "rldcl" } else { "rldcr" };
        return Decoded::new(w, Form::MDS, base, &[ra, rs, gpr(w.rb()), mb]).rc(w.rc());
    }
    let sh = Unsigned(w.sh6() as u64);
    let base = match w.md_xo() {
        0 => "rldicl",
        1 => "rldicr",
        2 => "rldic",
        3 => "rldimi",
        _ => return illegal(w, Form::MD, "primary opcode 30 extended opcode is not in the architecture"),
    };
    Decoded::new(w, Form::MD, base, &[ra, rs, sh, mb]).rc(w.rc())
}

/// `cmp` and `cmpl`.
pub fn compare(w: Word) -> Decoded {
    let base = if w.xo() == 0 { "cmp" } else { "cmpl" };
    Decoded::new(w, Form::X, base, &[CrField(w.bf() as u8), Code(w.l() as u32), gpr(w.ra()), gpr(w.rb())])
}

/// `twi` and `tdi`.
pub fn trap_immediate(w: Word) -> Decoded {
    let base = if w.opcd() == 2 { "tdi" } else { "twi" };
    Decoded::new(w, Form::D, base, &[Code(w.to()), gpr(w.ra()), signed16(w)])
}

/// `tw` and `td`.
pub fn trap_register(w: Word) -> Decoded {
    let base = if w.xo() == 68 { "td" } else { "tw" };
    Decoded::new(w, Form::X, base, &[Code(w.to()), gpr(w.ra()), gpr(w.rb())])
}

/// The XO-form add and subtract family.
pub fn add_subtract(w: Word) -> Decoded {
    let (rt, ra, rb) = (gpr(w.rt()), gpr(w.ra()), gpr(w.rb()));
    let (base, two) = match w.xo() & 0x1FF {
        266 => ("add", false),
        10 => ("addc", false),
        138 => ("adde", false),
        202 => ("addze", true),
        234 => ("addme", true),
        40 => ("subf", false),
        8 => ("subfc", false),
        136 => ("subfe", false),
        200 => ("subfze", true),
        _ => ("subfme", true),
    };
    let d =
        if two { Decoded::new(w, Form::XO, base, &[rt, ra]) } else { Decoded::new(w, Form::XO, base, &[rt, ra, rb]) };
    d.oe(w.oe()).rc(w.rc())
}

/// `neg`.
pub fn negate(w: Word) -> Decoded {
    Decoded::new(w, Form::XO, "neg", &[gpr(w.rt()), gpr(w.ra())]).oe(w.oe()).rc(w.rc())
}

/// The multiplies.  Only `mullw` and `mulld` have an `OE` field; the high multiplies are
/// dispatched on their `OE = 0` extended opcodes alone.
pub fn multiply(w: Word) -> Decoded {
    let ops = [gpr(w.rt()), gpr(w.ra()), gpr(w.rb())];
    let (base, has_oe) = match w.xo() {
        235 | 747 => ("mullw", true),
        75 => ("mulhw", false),
        11 => ("mulhwu", false),
        233 | 745 => ("mulld", true),
        73 => ("mulhd", false),
        _ => ("mulhdu", false),
    };
    Decoded::new(w, Form::XO, base, &ops).oe(has_oe && w.oe()).rc(w.rc())
}

/// The divides.
pub fn divide(w: Word) -> Decoded {
    let base = match w.xo() & 0x1FF {
        491 => "divw",
        459 => "divwu",
        489 => "divd",
        _ => "divdu",
    };
    Decoded::new(w, Form::XO, base, &[gpr(w.rt()), gpr(w.ra()), gpr(w.rb())]).oe(w.oe()).rc(w.rc())
}

/// The X-form logical instructions.
pub fn logical(w: Word) -> Decoded {
    let base = match w.xo() {
        28 => "and",
        60 => "andc",
        124 => "nor",
        284 => "eqv",
        316 => "xor",
        412 => "orc",
        444 => "or",
        _ => "nand",
    };
    Decoded::new(w, Form::X, base, &[gpr(w.ra()), gpr(w.rt()), gpr(w.rb())]).rc(w.rc())
}

/// `extsb`, `extsh`, `extsw`.
pub fn extend_sign(w: Word) -> Decoded {
    let base = match w.xo() {
        954 => "extsb",
        922 => "extsh",
        _ => "extsw",
    };
    Decoded::new(w, Form::X, base, &[gpr(w.ra()), gpr(w.rt())]).rc(w.rc())
}

/// `cntlzw`, `cntlzd`.
pub fn count_leading_zeros(w: Word) -> Decoded {
    let base = if w.xo() == 26 { "cntlzw" } else { "cntlzd" };
    Decoded::new(w, Form::X, base, &[gpr(w.ra()), gpr(w.rt())]).rc(w.rc())
}

/// `popcntb`, `popcntw`, `popcntd`: executed, though the PowerPC AS architecture does not
/// define them (the interpreter ignores `Rc`).
pub fn population_count(w: Word) -> Decoded {
    let base = match w.xo() {
        122 => "popcntb",
        378 => "popcntw",
        _ => "popcntd",
    };
    Decoded::new(w, Form::X, base, &[gpr(w.ra()), gpr(w.rt())]).noted("not in the PowerPC AS architecture")
}

/// `cmpb`: executed, though the PowerPC AS architecture does not define it.
pub fn compare_bytes(w: Word) -> Decoded {
    Decoded::new(w, Form::X, "cmpb", &[gpr(w.ra()), gpr(w.rt()), gpr(w.rb())])
        .noted("not in the PowerPC AS architecture")
}

/// The shifts.
pub fn shift(w: Word) -> Decoded {
    let (ra, rs) = (gpr(w.ra()), gpr(w.rt()));
    let d = match w.xo() {
        24 => Decoded::new(w, Form::X, "slw", &[ra, rs, gpr(w.rb())]),
        536 => Decoded::new(w, Form::X, "srw", &[ra, rs, gpr(w.rb())]),
        27 => Decoded::new(w, Form::X, "sld", &[ra, rs, gpr(w.rb())]),
        539 => Decoded::new(w, Form::X, "srd", &[ra, rs, gpr(w.rb())]),
        792 => Decoded::new(w, Form::X, "sraw", &[ra, rs, gpr(w.rb())]),
        824 => Decoded::new(w, Form::X, "srawi", &[ra, rs, Unsigned(w.sh5() as u64)]),
        794 => Decoded::new(w, Form::X, "srad", &[ra, rs, gpr(w.rb())]),
        _ => Decoded::new(w, Form::XS, "sradi", &[ra, rs, Unsigned(w.sh6() as u64)]),
    };
    d.rc(w.rc())
}

/// Whether an `FXM` mask names exactly one field, as the one-field forms require.
fn one_field(fxm: u32) -> bool {
    fxm != 0 && fxm & (fxm - 1) == 0
}

/// `mfcr`, and its one-field form `mfcr RT,FXM` (the name the PowerPC AS architecture gives it).
pub fn move_from_cr(w: Word) -> Decoded {
    if w.single_field() {
        Decoded::new(w, Form::XFX, "mfcr", &[gpr(w.rt()), Unsigned(w.fxm() as u64)])
            .noted_if(!one_field(w.fxm()), "one-field form with other than one field: RT is left unchanged")
    } else {
        Decoded::new(w, Form::XFX, "mfcr", &[gpr(w.rt())])
    }
}

/// `mtcrf`, in both forms (the architecture spells the one-field form `mtcrf FXM,RS` too).
pub fn move_to_cr_fields(w: Word) -> Decoded {
    Decoded::new(w, Form::XFX, "mtcrf", &[Unsigned(w.fxm() as u64), gpr(w.rt())]).noted_if(
        w.single_field() && !one_field(w.fxm()),
        "one-field form with other than one field: no field is written",
    )
}

/// `mcrxr`.
pub fn move_to_cr_from_xer(w: Word) -> Decoded {
    Decoded::new(w, Form::X, "mcrxr", &[CrField(w.bf() as u8)])
}
