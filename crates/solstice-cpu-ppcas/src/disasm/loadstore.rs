//! Fixed-point storage access: the D, DS, DQ and X forms, the byte-reversed, multiple, string
//! and quadword instructions, the reservation pair, and `dcbz`.  Mirrors
//! [`crate::exec::loadstore`].

use super::{Decoded, Form, Operand};
use crate::word::Word;
use Operand::*;

fn gpr(r: usize) -> Operand {
    Gpr(r as u8)
}

/// `D(RA|0)`.
fn disp(d: u64, ra: usize) -> Operand {
    Displacement { d: d as i64, ra: ra as u8, or_zero: true }
}

/// `D(RA)` of an update form, where `RA` is a register even when it is 0.
fn disp_update(d: u64, ra: usize) -> Operand {
    Displacement { d: d as i64, ra: ra as u8, or_zero: false }
}

/// Primary opcodes 32 through 47: the D-form loads and stores and `lmw` / `stmw`.
pub fn dform_fixed_storage(w: Word) -> Decoded {
    let opcd = w.opcd();
    let update = opcd & 1 == 1 && opcd < 46;
    let base = match opcd {
        32 => "lwz",
        33 => "lwzu",
        34 => "lbz",
        35 => "lbzu",
        36 => "stw",
        37 => "stwu",
        38 => "stb",
        39 => "stbu",
        40 => "lhz",
        41 => "lhzu",
        42 => "lha",
        43 => "lhau",
        44 => "sth",
        45 => "sthu",
        46 => "lmw",
        _ => "stmw",
    };
    let ea = if update { disp_update(w.d(), w.ra()) } else { disp(w.d(), w.ra()) };
    let d = Decoded::new(w, Form::D, base, &[gpr(w.rt()), ea]);
    match opcd {
        33 | 35 | 41 | 43 => d
            .illegal_if(w.ra() == 0, "invalid form: RA = 0")
            .illegal_if(w.ra() != 0 && w.ra() == w.rt(), "invalid form: RA = RT"),
        37 | 39 | 45 => d.illegal_if(w.ra() == 0, "invalid form: RA = 0"),
        _ => d,
    }
}

/// Primary opcode 58: `ld`, `ldu`, `lwa`, and the PowerPC AS `lmd`.
pub fn ds58(w: Word) -> Decoded {
    let rt = gpr(w.rt());
    match w.ds_xo() {
        0 => Decoded::new(w, Form::DS, "ld", &[rt, disp(w.ds(), w.ra())]),
        1 => Decoded::new(w, Form::DS, "ldu", &[rt, disp_update(w.ds(), w.ra())])
            .illegal_if(w.ra() == 0, "invalid form: RA = 0")
            .illegal_if(w.ra() != 0 && w.ra() == w.rt(), "invalid form: RA = RT"),
        2 => Decoded::new(w, Form::DS, "lwa", &[rt, disp(w.ds(), w.ra())]),
        _ => Decoded::new(w, Form::DS, "lmd", &[rt, disp(w.ds(), w.ra())]),
    }
}

/// Primary opcode 62: `std`, `stdu`, and the PowerPC AS `stq` and `stmd`.
pub fn ds62(w: Word) -> Decoded {
    let rs = gpr(w.rt());
    match w.ds_xo() {
        0 => Decoded::new(w, Form::DS, "std", &[rs, disp(w.ds(), w.ra())]),
        1 => Decoded::new(w, Form::DS, "stdu", &[rs, disp_update(w.ds(), w.ra())])
            .illegal_if(w.ra() == 0, "invalid form: RA = 0"),
        2 => store_quadword(w),
        _ => Decoded::new(w, Form::DS, "stmd", &[rs, disp(w.ds(), w.ra())]),
    }
}

/// `lq` (DQ form).  An odd `RT` is an invalid form.
pub fn load_quadword(w: Word) -> Decoded {
    Decoded::new(w, Form::DQ, "lq", &[gpr(w.rt()), disp(w.dq(), w.ra()), Code(w.pt())])
        .illegal_if(w.rt() & 1 != 0, "invalid form: odd RT")
}

/// `stq` (DS form).  An odd `RS` is an invalid form.
fn store_quadword(w: Word) -> Decoded {
    Decoded::new(w, Form::DS, "stq", &[gpr(w.rt()), disp(w.ds(), w.ra())])
        .illegal_if(w.rt() & 1 != 0, "invalid form: odd RS")
}

/// The X-form loads.
pub fn xform_load(w: Word) -> Decoded {
    let (base, update) = match w.xo() {
        23 => ("lwzx", false),
        55 => ("lwzux", true),
        87 => ("lbzx", false),
        119 => ("lbzux", true),
        279 => ("lhzx", false),
        311 => ("lhzux", true),
        343 => ("lhax", false),
        375 => ("lhaux", true),
        21 => ("ldx", false),
        53 => ("ldux", true),
        341 => ("lwax", false),
        _ => ("lwaux", true),
    };
    let ra = if update { gpr(w.ra()) } else { GprOrZero(w.ra() as u8) };
    let d = Decoded::new(w, Form::X, base, &[gpr(w.rt()), ra, gpr(w.rb())]);
    if update {
        d.illegal_if(w.ra() == 0, "invalid form: RA = 0")
            .illegal_if(w.ra() != 0 && w.ra() == w.rt(), "invalid form: RA = RT")
    } else {
        d
    }
}

/// The X-form stores.
pub fn xform_store(w: Word) -> Decoded {
    let (base, update) = match w.xo() {
        151 => ("stwx", false),
        183 => ("stwux", true),
        215 => ("stbx", false),
        247 => ("stbux", true),
        407 => ("sthx", false),
        439 => ("sthux", true),
        149 => ("stdx", false),
        _ => ("stdux", true),
    };
    let ra = if update { gpr(w.ra()) } else { GprOrZero(w.ra() as u8) };
    Decoded::new(w, Form::X, base, &[gpr(w.rt()), ra, gpr(w.rb())])
        .illegal_if(update && w.ra() == 0, "invalid form: RA = 0")
}

/// `lhbrx`, `lwbrx`, and `ldbrx` (which the PowerPC AS architecture does not define).
pub fn load_byte_reversed(w: Word) -> Decoded {
    let base = match w.xo() {
        790 => "lhbrx",
        534 => "lwbrx",
        _ => "ldbrx",
    };
    let d = Decoded::new(w, Form::X, base, &[gpr(w.rt()), GprOrZero(w.ra() as u8), gpr(w.rb())]);
    if w.xo() == 532 {
        d.noted("not in the PowerPC AS architecture")
    } else {
        d
    }
}

/// `sthbrx`, `stwbrx`, and `stdbrx` (which the PowerPC AS architecture does not define).
pub fn store_byte_reversed(w: Word) -> Decoded {
    let base = match w.xo() {
        918 => "sthbrx",
        662 => "stwbrx",
        _ => "stdbrx",
    };
    let d = Decoded::new(w, Form::X, base, &[gpr(w.rt()), GprOrZero(w.ra() as u8), gpr(w.rb())]);
    if w.xo() == 660 {
        d.noted("not in the PowerPC AS architecture")
    } else {
        d
    }
}

/// `lwarx`, `ldarx`.
pub fn load_and_reserve(w: Word) -> Decoded {
    let base = if w.xo() == 20 { "lwarx" } else { "ldarx" };
    Decoded::new(w, Form::X, base, &[gpr(w.rt()), GprOrZero(w.ra() as u8), gpr(w.rb())])
}

/// `stwcx.`, `stdcx.`.
pub fn store_conditional(w: Word) -> Decoded {
    let base = if w.xo() == 150 { "stwcx." } else { "stdcx." };
    Decoded::new(w, Form::X, base, &[gpr(w.rt()), GprOrZero(w.ra() as u8), gpr(w.rb())])
}

/// The word string instructions: `lswi`, `lswx`, `stswi`, `stswx`.  `lswi` that would load
/// its own address register is an invalid form; for `lswx` that depends on the count in the
/// XER, which the word does not carry.
pub fn string_word(w: Word) -> Decoded {
    let xo = w.xo();
    let immediate = xo == 597 || xo == 725;
    let base = match xo {
        597 => "lswi",
        533 => "lswx",
        725 => "stswi",
        _ => "stswx",
    };
    let last = if immediate { Unsigned(w.nb() as u64) } else { gpr(w.rb()) };
    let d = Decoded::new(w, Form::X, base, &[gpr(w.rt()), GprOrZero(w.ra() as u8), last]);
    if xo == 597 {
        let nb = if w.nb() == 0 { 32 } else { w.nb() };
        let nr = (nb + 3) / 4;
        let in_range = (0..nr as usize).any(|i| (w.rt() + i) % 32 == w.ra());
        d.illegal_if(in_range, "invalid form: RA is among the registers loaded")
    } else {
        d
    }
}

/// The PowerPC AS doubleword string instructions: `lsdi`, `lsdx`, `stsdi`, `stsdx`.
pub fn string_doubleword(w: Word) -> Decoded {
    let xo = w.xo();
    let immediate = xo == 629 || xo == 757;
    let base = match xo {
        629 => "lsdi",
        565 => "lsdx",
        757 => "stsdi",
        _ => "stsdx",
    };
    let last = if immediate { Unsigned(w.nb() as u64) } else { gpr(w.rb()) };
    Decoded::new(w, Form::X, base, &[gpr(w.rt()), GprOrZero(w.ra() as u8), last])
}

/// `dcbz`.
pub fn data_cache_block_zero(w: Word) -> Decoded {
    Decoded::new(w, Form::X, "dcbz", &[GprOrZero(w.ra() as u8), gpr(w.rb())])
}
